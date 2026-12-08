use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use thiserror::Error;
use windows::core::PWSTR;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{
    ComputerNameDnsHostname, GetComputerNameExW, GetLocalTime, GetSystemInfo, GetTickCount64,
    SYSTEM_INFO,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use crate::config::{Config, FAST_HZ_MAX, FAST_HZ_MIN, SLOW_HZ_MAX, SLOW_HZ_MIN};
use crate::metrics::cpu::CpuCollector;
use crate::metrics::disk::{query_fixed_volumes, DiskCollector};
use crate::metrics::gpu::GpuCollector;
use crate::metrics::mem::MemCollector;
use crate::metrics::net::NetCollector;
use crate::metrics::pdh::{PdhError, PdhQuery};
use crate::metrics::proc::ProcCollector;
use crate::metrics::{
    BatteryMetrics, CpuMetrics, DiskMetrics, DiskVolumeMetrics, FrameData, GpuMetrics,
    HistoryStore, MemMetrics, NetMetrics, ProcRow, Snapshot, TempMetrics, TempProvider, WallTime,
};
use crate::util::qpc_now_secs;

/// Single-round budget warning threshold in milliseconds (PRODUCT_PLAN §5.8 / T11 §3.2).
pub const ROUND_BUDGET_WARN_MS: f64 = 20.0;
/// Duration without a valid published snapshot before marking `snap.stale = true`.
pub const STALE_TIMEOUT_SECS: f64 = 15.0;
/// Initial warmup interval between prime frame and first valid frame in blocking/startup mode.
pub const INITIAL_WARMUP_MS: u64 = 250;

#[derive(Debug, Error)]
pub enum SamplerError {
    #[error("PDH query initialization failed: {0}")]
    PdhInit(#[from] PdhError),
    #[error("failed to collect initial valid snapshot: {0}")]
    InitialSampleFailed(String),
}

/// Result of a single sampling round along with its measured wall execution time.
#[derive(Clone, Debug)]
pub struct SampleStep {
    pub frame: FrameData,
    pub elapsed_ms: f64,
    pub slow_tick: bool,
}

enum CpuStatus {
    Valid,
    Priming,
    Failed,
}

struct PdhBundle {
    pdh: PdhQuery,
    cpu: CpuCollector,
    gpu: GpuCollector,
    disk: DiskCollector,
}

impl PdhBundle {
    fn try_new() -> Result<Self, PdhError> {
        let mut pdh = PdhQuery::new()?;
        let cpu = CpuCollector::new(&mut pdh);
        let gpu = GpuCollector::new(&mut pdh);
        let disk = DiskCollector::new(&mut pdh);
        Ok(Self {
            pdh,
            cpu,
            gpu,
            disk,
        })
    }
}

/// Stateful single-threaded sampling engine owning the single shared [`PdhQuery`] and all
/// metric collectors.
///
/// Reused by [`SamplerHandle`]'s background worker, [`SamplerHandle::sample_once_blocking`],
/// and CLI/parity tools so all paths execute identical collection and aggregation logic.
pub struct SamplerSession {
    pdh_bundle: Option<PdhBundle>,
    mem: MemCollector,
    net: NetCollector,
    proc: ProcCollector,
    temp_provider: Option<Box<dyn TempProvider>>,
    hostname: String,

    seq: u64,
    tick_count: u64,
    hist: HistoryStore,

    last_cpu: CpuMetrics,
    last_mem: MemMetrics,
    last_gpu: Option<GpuMetrics>,
    last_net: NetMetrics,
    last_disk: DiskMetrics,
    last_volumes: Vec<DiskVolumeMetrics>,
    volume_slow_ticks: u64,
    last_battery: Option<BatteryMetrics>,
    last_procs: Vec<ProcRow>,
    last_proc_mem_sums: (u64, u64, u64),
    last_temp: Option<TempMetrics>,
}

impl SamplerSession {
    /// Creates a new sampling session, opening a single [`PdhQuery`] for CPU/GPU/DISK counters.
    ///
    /// Returns `Err(SamplerError::PdhInit(_))` if `PdhOpenQueryW` fails.
    pub fn new(temp_provider: Option<Box<dyn TempProvider>>) -> Result<Self, SamplerError> {
        let pdh_bundle = PdhBundle::try_new()?;
        Ok(Self::from_bundle(Some(pdh_bundle), temp_provider))
    }

    /// Creates a new sampling session that degrades gracefully even if `PdhOpenQueryW` fails.
    fn new_degraded(temp_provider: Option<Box<dyn TempProvider>>) -> Self {
        let pdh_bundle = match PdhBundle::try_new() {
            Ok(bundle) => Some(bundle),
            Err(err) => {
                log::error!("PDH query initialization failed; running in degraded mode: {err}");
                None
            }
        };
        Self::from_bundle(pdh_bundle, temp_provider)
    }

    fn from_bundle(
        pdh_bundle: Option<PdhBundle>,
        temp_provider: Option<Box<dyn TempProvider>>,
    ) -> Self {
        let logical_cores = detected_logical_cores();
        Self {
            pdh_bundle,
            mem: MemCollector::new(),
            net: NetCollector::new(),
            proc: ProcCollector::new(logical_cores),
            temp_provider,
            hostname: query_hostname(),
            seq: 0,
            tick_count: 0,
            hist: HistoryStore::default(),
            last_cpu: CpuMetrics::default(),
            last_mem: MemMetrics::default(),
            last_gpu: None,
            last_net: NetMetrics::default(),
            last_disk: DiskMetrics::default(),
            last_volumes: Vec::new(),
            volume_slow_ticks: 0,
            last_battery: None,
            last_procs: Vec::new(),
            last_proc_mem_sums: (0, 0, 0),
            last_temp: None,
        }
    }

    /// Resets differential baselines for CPU, NET, and PROC collectors.
    pub fn reset_baseline(&mut self) {
        if let Some(bundle) = self.pdh_bundle.as_mut() {
            bundle.cpu.reset_baseline();
        }
        self.net.reset_baseline();
        self.proc.reset_baseline();
        self.tick_count = 0;
    }

    /// Executes a baseline-priming round and discards its output (does not advance `seq` or `hist`).
    pub fn prime(&mut self, cfg: &Config) {
        let now_qpc = qpc_now_secs();
        if let Some(bundle) = self.pdh_bundle.as_mut() {
            if let Err(err) = bundle.pdh.collect() {
                log::warn!("PDH prime collect failed: {err}");
            }
            if let Err(err) = bundle.cpu.sample(&bundle.pdh) {
                log::warn!("CPU prime sample failed: {err}");
            }
        }
        if let Err(err) = self.net.sample(&cfg.net, now_qpc) {
            log::warn!("NET prime sample failed: {err}");
        }
        if let Err(err) = self.proc.sample(&cfg.proc, now_qpc) {
            log::warn!("PROC prime sample failed: {err}");
        }
    }

    /// Resets all differential baselines and immediately runs a discarded priming frame.
    pub fn reset_and_prime(&mut self, cfg: &Config) {
        self.reset_baseline();
        self.prime(cfg);
    }

    /// Executes one full sampling round using the configured fast/slow cadence.
    ///
    /// Returns `Ok(Some(SampleStep))` when a valid snapshot is produced, or `Ok(None)` when the
    /// frame was still priming or all core collectors failed. Never panics.
    pub fn sample_next(&mut self, cfg: &Config, force_slow: bool) -> Option<SampleStep> {
        let slow_stride = compute_slow_stride(cfg.sampling.fast_hz, cfg.sampling.slow_hz);
        let slow_tick = force_slow || self.tick_count.is_multiple_of(slow_stride);

        let t0 = Instant::now();

        // Retry PDH initialization lazily on slow ticks if initial open failed in degraded mode.
        if self.pdh_bundle.is_none() && slow_tick {
            if let Ok(mut bundle) = PdhBundle::try_new() {
                let _ = bundle.pdh.collect();
                let _ = bundle.cpu.sample(&bundle.pdh);
                log::info!("PDH query recovered after previous initialization failure");
                self.pdh_bundle = Some(bundle);
            }
        }

        // 1. Single PDH collect for CPU + GPU + DISK counters.
        let mut pdh_ok = false;
        if let Some(bundle) = self.pdh_bundle.as_ref() {
            match bundle.pdh.collect() {
                Ok(()) => pdh_ok = true,
                Err(err) => {
                    log::warn!("PDH collect failed: {err}");
                }
            }
        }

        let now_qpc = qpc_now_secs();

        // 2. CPU (NtQuerySystemInformation + PDH Utility/Freq/Perf).
        let cpu_status = if let Some(bundle) = self.pdh_bundle.as_mut() {
            match bundle.cpu.sample(&bundle.pdh) {
                Ok(Some(m)) => {
                    self.last_cpu = sanitize_cpu(m);
                    CpuStatus::Valid
                }
                Ok(None) => CpuStatus::Priming,
                Err(err) => {
                    log::warn!("CPU sample failed: {err}");
                    CpuStatus::Failed
                }
            }
        } else {
            CpuStatus::Failed
        };

        // 3. Physical + commit memory.
        let mem_ok = match self.mem.sample() {
            Ok(m) => {
                self.last_mem = m;
                true
            }
            Err(err) => {
                log::warn!("MEM sample failed: {err}");
                false
            }
        };

        // 4. GPU (PDH wildcard arrays every fast tick; NVML only when slow_tick && policy allows).
        if pdh_ok {
            if let Some(bundle) = self.pdh_bundle.as_mut() {
                self.last_gpu = bundle
                    .gpu
                    .sample(&bundle.pdh, cfg.gpu.nvml_policy, slow_tick)
                    .map(sanitize_gpu);
            }
        }

        // 5. Network (GetIfTable2 + GetBestInterfaceEx).
        match self.net.sample(&cfg.net, now_qpc) {
            Ok(Some(m)) => self.last_net = sanitize_net(m),
            Ok(None) => {}
            Err(err) => {
                log::warn!("NET sample failed: {err}");
            }
        }

        // 6. Disk (PDH _Total counters).
        if pdh_ok {
            if let Some(bundle) = self.pdh_bundle.as_ref() {
                self.last_disk = sanitize_disk(bundle.disk.sample(&bundle.pdh));
            }
        }

        // 7. Slow channel: Process scan, battery status, fixed-volume space (~30 s), optional TempProvider.
        if slow_tick {
            match self.proc.sample(&cfg.proc, now_qpc) {
                Ok(out) => {
                    self.last_procs = out.top.into_iter().map(sanitize_proc_row).collect();
                    self.last_proc_mem_sums = (
                        out.private_ws_sum,
                        out.working_set_sum,
                        out.private_commit_sum,
                    );
                }
                Err(err) => {
                    log::warn!("PROC sample failed: {err}");
                }
            }

            // Refresh drive free space on first slow tick and every 15 slow ticks (~30 s).
            if self.volume_slow_ticks.is_multiple_of(15) {
                self.last_volumes = query_fixed_volumes();
            }
            self.volume_slow_ticks = self.volume_slow_ticks.wrapping_add(1);

            self.last_battery = query_battery_status();

            if let Some(provider) = self.temp_provider.as_mut() {
                self.last_temp = provider.sample().map(sanitize_temp);
            }
        }

        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if elapsed_ms > ROUND_BUDGET_WARN_MS {
            log::warn!(
                "sampler round took {elapsed_ms:.2} ms (budget {ROUND_BUDGET_WARN_MS:.1} ms)"
            );
        }

        match cpu_status {
            CpuStatus::Priming => return None,
            CpuStatus::Valid => {}
            CpuStatus::Failed => {
                if !mem_ok {
                    return None;
                }
            }
        }

        // Backfill process-level memory sums into MemMetrics.
        let mut mem = self.last_mem.clone();
        mem.private_ws_sum = self.last_proc_mem_sums.0;
        mem.working_set_sum = self.last_proc_mem_sums.1;
        mem.private_commit_sum = self.last_proc_mem_sums.2;

        // 8. Clock & uptime.
        let wall_time = read_wall_time();
        let uptime_s = read_uptime_secs();

        self.seq = self.seq.saturating_add(1);
        self.tick_count = self.tick_count.wrapping_add(1);

        let mut disk = self.last_disk.clone();
        disk.volumes = self.last_volumes.clone();

        let snap = Snapshot {
            seq: self.seq,
            ts_qpc_secs: now_qpc,
            wall_time,
            hostname: self.hostname.clone(),
            uptime_s,
            stale: false,
            cpu: self.last_cpu.clone(),
            mem,
            gpu: self.last_gpu.clone(),
            net: self.last_net.clone(),
            disk,
            temp: self.last_temp.clone(),
            battery: self.last_battery,
            procs: self.last_procs.clone(),
        };

        push_history(&mut self.hist, &snap);

        Some(SampleStep {
            frame: FrameData {
                snap,
                hist: self.hist.clone(),
            },
            elapsed_ms,
            slow_tick,
        })
    }
}

struct ControlState {
    paused: bool,
    stop: bool,
    reset_requested: bool,
    reset_generation: u64,
}

struct SamplerControl {
    state: Mutex<ControlState>,
    cv: Condvar,
    /// Fast-path flag mirrored with `state.stop`.
    stopping: AtomicBool,
}

impl SamplerControl {
    fn new() -> Self {
        Self {
            state: Mutex::new(ControlState {
                paused: false,
                stop: false,
                reset_requested: false,
                reset_generation: 0,
            }),
            cv: Condvar::new(),
            stopping: AtomicBool::new(false),
        }
    }
}

/// Handle to the dedicated low-priority background sampling thread.
///
/// Publishes immutable [`FrameData`] snapshots through a lock-free [`ArcSwap`].
pub struct SamplerHandle {
    shared: Arc<ArcSwap<FrameData>>,
    control: Arc<SamplerControl>,
    worker: Option<JoinHandle<()>>,
}

impl SamplerHandle {
    /// Starts the dedicated background sampler thread at `THREAD_PRIORITY_BELOW_NORMAL`.
    ///
    /// `on_new_frame` is invoked whenever a new [`FrameData`] snapshot (or stale-state transition)
    /// is published so the UI thread can redraw strictly on demand.
    pub fn start(
        cfg: Arc<ArcSwap<Config>>,
        temp_provider: Option<Box<dyn TempProvider>>,
        on_new_frame: Box<dyn Fn() + Send + 'static>,
    ) -> Self {
        let shared = Arc::new(ArcSwap::from_pointee(FrameData::default()));
        let control = Arc::new(SamplerControl::new());

        let shared_bg = Arc::clone(&shared);
        let control_bg = Arc::clone(&control);

        let worker = match thread::Builder::new()
            .name("vigil-sampler".to_string())
            .spawn(move || {
                sampler_thread_main(cfg, shared_bg, control_bg, temp_provider, on_new_frame);
            }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                log::error!("failed to spawn vigil-sampler thread: {err}");
                None
            }
        };

        Self {
            shared,
            control,
            worker,
        }
    }

    /// Returns the latest published [`FrameData`] snapshot without locking.
    pub fn latest(&self) -> Arc<FrameData> {
        self.shared.load_full()
    }

    /// Suspends (`paused = true`) or resumes (`paused = false`) the background sampling thread.
    ///
    /// While paused, the sampler thread blocks on a [`Condvar`] (0% CPU). On resume, all
    /// differential baselines are reset and the first post-resume priming frame is discarded.
    pub fn set_paused(&self, paused: bool) {
        let mut state = self.control.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.paused != paused {
            state.paused = paused;
            if !paused {
                state.reset_requested = true;
                state.reset_generation = state.reset_generation.wrapping_add(1);
            }
            self.control.cv.notify_all();
        }
    }

    /// Triggers a baseline reset after system sleep/wake or display resume.
    ///
    /// Resets CPU/NET/PROC differential baselines and discards the first priming frame to prevent
    /// post-wake spikes.
    pub fn notify_power_resume(&self) {
        let mut state = self.control.state.lock().unwrap_or_else(|e| e.into_inner());
        state.reset_requested = true;
        state.reset_generation = state.reset_generation.wrapping_add(1);
        self.control.cv.notify_all();
    }

    /// Synchronously primes 2 frames and returns the first valid [`FrameData`] snapshot.
    ///
    /// Used for startup warm-up and `--dump-json` CLI output.
    pub fn sample_once_blocking(cfg: &Config) -> Result<FrameData, SamplerError> {
        let mut session = SamplerSession::new(None)?;
        session.prime(cfg);
        thread::sleep(Duration::from_millis(INITIAL_WARMUP_MS));

        match session.sample_next(cfg, true) {
            Some(step) => Ok(step.frame),
            None => {
                // Retry once after a short delay in case a transient counter needed an extra tick.
                thread::sleep(Duration::from_millis(INITIAL_WARMUP_MS));
                session
                    .sample_next(cfg, true)
                    .map(|step| step.frame)
                    .ok_or_else(|| {
                        SamplerError::InitialSampleFailed(
                            "collectors did not yield a valid snapshot after warm-up".to_string(),
                        )
                    })
            }
        }
    }

    /// Gracefully stops the background sampler thread and waits for it to exit.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.control.stopping.store(true, Ordering::Release);
        {
            let mut state = self.control.state.lock().unwrap_or_else(|e| e.into_inner());
            state.stop = true;
            state.paused = false;
            self.control.cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SamplerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn sampler_thread_main(
    cfg: Arc<ArcSwap<Config>>,
    shared: Arc<ArcSwap<FrameData>>,
    control: Arc<SamplerControl>,
    temp_provider: Option<Box<dyn TempProvider>>,
    on_new_frame: Box<dyn Fn() + Send + 'static>,
) {
    set_below_normal_priority();

    let mut session = SamplerSession::new_degraded(temp_provider);
    let initial_cfg = cfg.load();
    session.prime(&initial_cfg);

    let initial_interval = fast_interval_from_hz(initial_cfg.sampling.fast_hz);
    let first_wait = Duration::from_millis(INITIAL_WARMUP_MS).min(initial_interval);
    let mut next_deadline = Instant::now() + first_wait;
    let mut last_valid_qpc = qpc_now_secs();
    let mut stale_published = false;

    loop {
        // Phase 1: check stop / pause / reset and wait until next_deadline.
        let gen_before = {
            let mut state = control.state.lock().unwrap_or_else(|e| e.into_inner());

            if state.stop {
                break;
            }

            if state.paused {
                while state.paused && !state.stop {
                    state = control.cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                if state.stop {
                    break;
                }
                // Resuming from pause: clear pending reset flag so we reset once cleanly.
                state.reset_requested = false;
                drop(state);

                let cur_cfg = cfg.load();
                session.reset_and_prime(&cur_cfg);
                last_valid_qpc = qpc_now_secs();
                stale_published = false;
                next_deadline = Instant::now() + fast_interval_from_hz(cur_cfg.sampling.fast_hz);
                continue;
            }

            if state.reset_requested {
                state.reset_requested = false;
                drop(state);

                let cur_cfg = cfg.load();
                session.reset_and_prime(&cur_cfg);
                last_valid_qpc = qpc_now_secs();
                stale_published = false;
                next_deadline = Instant::now() + fast_interval_from_hz(cur_cfg.sampling.fast_hz);
                continue;
            }

            // Sleep interruptibly until next_deadline.
            let mut interrupted = false;
            loop {
                if state.stop || state.paused || state.reset_requested {
                    interrupted = true;
                    break;
                }
                let now = Instant::now();
                if now >= next_deadline {
                    break;
                }
                let wait = next_deadline.saturating_duration_since(now);
                let (guard, wait_res) = control
                    .cv
                    .wait_timeout(state, wait)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                if state.stop || state.paused || state.reset_requested {
                    interrupted = true;
                    break;
                }
                if wait_res.timed_out() {
                    break;
                }
            }

            if state.stop {
                break;
            }
            if interrupted {
                continue;
            }

            state.reset_generation
        };

        // Phase 2: execute one sampling round.
        let cur_cfg = cfg.load();
        let step = session.sample_next(&cur_cfg, false);

        // Phase 3: verify no pause / reset / stop happened mid-collection before publishing.
        {
            let state = control.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.stop {
                break;
            }
            if state.paused || state.reset_requested || state.reset_generation != gen_before {
                continue;
            }
        }

        // Phase 4: publish valid frame or mark stale if > 15 s elapsed without valid snapshot.
        match step {
            Some(s) => {
                last_valid_qpc = s.frame.snap.ts_qpc_secs;
                stale_published = false;
                shared.store(Arc::new(s.frame));
                on_new_frame();
            }
            None => {
                let now_qpc = qpc_now_secs();
                if is_stale_elapsed(last_valid_qpc, now_qpc, STALE_TIMEOUT_SECS) && !stale_published
                {
                    let mut stale_frame = (*shared.load_full()).clone();
                    stale_frame.snap.stale = true;
                    shared.store(Arc::new(stale_frame));
                    stale_published = true;
                    on_new_frame();
                }
            }
        }

        // Drift-free pacing for next round without burst catch-up.
        let fast_interval = fast_interval_from_hz(cur_cfg.sampling.fast_hz);
        let now = Instant::now();
        let candidate = next_deadline + fast_interval;
        next_deadline = if candidate <= now {
            now + fast_interval
        } else {
            candidate
        };
    }
}

fn set_below_normal_priority() {
    // SAFETY: `GetCurrentThread` returns a valid pseudo-handle for the current thread.
    let res = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    if let Err(err) = res {
        log::warn!("SetThreadPriority(THREAD_PRIORITY_BELOW_NORMAL) failed: {err}");
    }
}

/// Computes the fast-channel sampling period from `fast_hz` (clamped to `[0.2, 2.0]` Hz).
pub fn fast_interval_from_hz(fast_hz: f32) -> Duration {
    let hz = if fast_hz.is_finite() {
        fast_hz.clamp(FAST_HZ_MIN, FAST_HZ_MAX)
    } else {
        1.0
    };
    let ms = (1000.0 / (hz as f64)).round().max(1.0) as u64;
    Duration::from_millis(ms)
}

/// Computes how many fast ticks elapse per slow tick (default `1.0 / 0.5 = 2`).
pub fn compute_slow_stride(fast_hz: f32, slow_hz: f32) -> u64 {
    let fast = if fast_hz.is_finite() {
        fast_hz.clamp(FAST_HZ_MIN, FAST_HZ_MAX)
    } else {
        1.0
    };
    let slow = if slow_hz.is_finite() {
        slow_hz.clamp(SLOW_HZ_MIN, SLOW_HZ_MAX)
    } else {
        0.5
    };
    ((fast / slow).round() as u64).max(1)
}

/// Returns `true` when elapsed monotonic time since the last valid snapshot exceeds `timeout_secs`.
pub fn is_stale_elapsed(last_valid_qpc: f64, now_qpc: f64, timeout_secs: f64) -> bool {
    if !last_valid_qpc.is_finite() || !now_qpc.is_finite() || !timeout_secs.is_finite() {
        return false;
    }
    now_qpc > last_valid_qpc && (now_qpc - last_valid_qpc) > timeout_secs
}

fn push_history(hist: &mut HistoryStore, snap: &Snapshot) {
    hist.cpu.push(sanitize_f32(snap.cpu.total_pct, 0.0));

    let mem_pct = if snap.mem.phys_total > 0 {
        ((snap.mem.phys_used as f64 / snap.mem.phys_total as f64) * 100.0).clamp(0.0, 100.0) as f32
    } else {
        0.0
    };
    hist.mem.push(mem_pct);

    if let Some(gpu) = snap.gpu.as_ref() {
        if let Some(active) = gpu
            .adapters
            .get(gpu.active_index)
            .or_else(|| gpu.adapters.first())
        {
            hist.gpu.push(sanitize_f32(active.util_3d_pct, 0.0));
        }
    }

    let rx_bps = if snap.net.rx_bps.is_finite() {
        snap.net.rx_bps.max(0.0) as f32
    } else {
        0.0
    };
    hist.net_rx_bps.push(rx_bps);

    let tx_bps = if snap.net.tx_bps.is_finite() {
        snap.net.tx_bps.max(0.0) as f32
    } else {
        0.0
    };
    hist.net_tx_bps.push(tx_bps);

    hist.disk_busy.push(sanitize_f32(snap.disk.busy_pct, 0.0));

    if let Some(temp) = snap.temp.as_ref() {
        if let Some(c) = temp.cpu_pkg_c.or(temp.gpu_c) {
            if c.is_finite() {
                hist.temp.push(c);
            }
        }
    }
}

fn read_wall_time() -> WallTime {
    // SAFETY: `GetLocalTime` is always safe and returns local wall-clock time.
    let st = unsafe { GetLocalTime() };
    WallTime {
        year: st.wYear,
        month: st.wMonth as u8,
        day: st.wDay as u8,
        weekday: st.wDayOfWeek as u8,
        hour: st.wHour as u8,
        minute: st.wMinute as u8,
        second: st.wSecond as u8,
    }
}

fn read_uptime_secs() -> u64 {
    // SAFETY: `GetTickCount64` has no preconditions and returns milliseconds since boot.
    let ms = unsafe { GetTickCount64() };
    ms / 1000
}

/// Queries system battery status via `GetSystemPowerStatus`.
/// Returns `None` on desktop machines without a battery (`BatteryFlag & 128 != 0` or unknown `%`).
fn query_battery_status() -> Option<BatteryMetrics> {
    let mut sps = SYSTEM_POWER_STATUS::default();
    // SAFETY: `sps` is a valid out-pointer.
    if unsafe { GetSystemPowerStatus(&mut sps) }.is_err() {
        return None;
    }
    // 128 = No system battery; 255 = Unknown status / percentage.
    if (sps.BatteryFlag & 128) != 0 || sps.BatteryLifePercent > 100 {
        return None;
    }
    let ac_online = sps.ACLineStatus == 1;
    let charging = (sps.BatteryFlag & 8) != 0;
    let remaining_secs = if sps.BatteryLifeTime != u32::MAX && sps.BatteryLifeTime > 0 && !ac_online
    {
        Some(sps.BatteryLifeTime)
    } else {
        None
    };
    Some(BatteryMetrics {
        percent: sps.BatteryLifePercent,
        ac_online,
        charging,
        remaining_secs,
    })
}

fn detected_logical_cores() -> u32 {
    let mut info = SYSTEM_INFO::default();
    // SAFETY: `info` is a valid mutable out pointer.
    unsafe { GetSystemInfo(&mut info) };
    info.dwNumberOfProcessors.max(1)
}

fn query_hostname() -> String {
    let mut size: u32 = 0;
    // SAFETY: First call with `None` buffer queries required UTF-16 length including NUL.
    let _ = unsafe { GetComputerNameExW(ComputerNameDnsHostname, None, &mut size) };
    if size > 0 {
        let mut buf = vec![0u16; size as usize];
        let mut actual = size;
        // SAFETY: `buf` has capacity `actual` UTF-16 code units.
        let ok = unsafe {
            GetComputerNameExW(
                ComputerNameDnsHostname,
                Some(PWSTR::from_raw(buf.as_mut_ptr())),
                &mut actual,
            )
        };
        if ok.is_ok() {
            let len = (actual as usize).min(buf.len());
            let name = String::from_utf16_lossy(&buf[..len]);
            let trimmed = name.trim_matches('\0').trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }

    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "UNKNOWN".to_string())
}

#[inline]
fn sanitize_f32(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

#[inline]
fn sanitize_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

fn sanitize_cpu(mut m: CpuMetrics) -> CpuMetrics {
    m.total_pct = sanitize_f32(m.total_pct, 0.0).clamp(0.0, 100.0);
    m.utility_pct = m.utility_pct.filter(|v| v.is_finite()).map(|v| v.max(0.0));
    m.freq_ghz = m.freq_ghz.filter(|v| v.is_finite() && *v >= 0.0);
    m.base_freq_ghz = m.base_freq_ghz.filter(|v| v.is_finite() && *v >= 0.0);
    for core in &mut m.per_core {
        *core = sanitize_f32(*core, 0.0).clamp(0.0, 100.0);
    }
    m
}

fn sanitize_gpu(mut g: GpuMetrics) -> GpuMetrics {
    for adapter in &mut g.adapters {
        adapter.util_3d_pct = sanitize_f32(adapter.util_3d_pct, 0.0).clamp(0.0, 100.0);
        adapter.util_max_pct = sanitize_f32(adapter.util_max_pct, 0.0).clamp(0.0, 100.0);
        for eng in &mut adapter.engines {
            eng.util_pct = sanitize_f32(eng.util_pct, 0.0).clamp(0.0, 100.0);
        }
        if let crate::metrics::NvmlStatus::Active { power_w, .. } = &mut adapter.nvml {
            *power_w = sanitize_f32(*power_w, 0.0).max(0.0);
        }
    }
    g
}

fn sanitize_net(mut n: NetMetrics) -> NetMetrics {
    n.rx_bps = sanitize_f64(n.rx_bps, 0.0).max(0.0);
    n.tx_bps = sanitize_f64(n.tx_bps, 0.0).max(0.0);
    n.util_pct = n
        .util_pct
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 100.0));
    for iface in &mut n.all_interfaces {
        iface.rx_bps = sanitize_f64(iface.rx_bps, 0.0).max(0.0);
        iface.tx_bps = sanitize_f64(iface.tx_bps, 0.0).max(0.0);
    }
    n
}

fn sanitize_disk(mut d: DiskMetrics) -> DiskMetrics {
    d.busy_pct = sanitize_f32(d.busy_pct, 0.0).clamp(0.0, 100.0);
    d.read_bps = sanitize_f64(d.read_bps, 0.0).max(0.0);
    d.write_bps = sanitize_f64(d.write_bps, 0.0).max(0.0);
    d.queue_len = sanitize_f32(d.queue_len, 0.0).max(0.0);
    d
}

fn sanitize_proc_row(mut r: ProcRow) -> ProcRow {
    r.cpu_pct = sanitize_f32(r.cpu_pct, 0.0).clamp(0.0, 100.0);
    r
}

fn sanitize_temp(mut t: TempMetrics) -> TempMetrics {
    t.cpu_pkg_c = t.cpu_pkg_c.filter(|v| v.is_finite());
    t.gpu_c = t.gpu_c.filter(|v| v.is_finite());
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct MockTempProvider {
        calls: Arc<AtomicU64>,
    }

    impl TempProvider for MockTempProvider {
        fn sample(&mut self) -> Option<TempMetrics> {
            let n = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
            Some(TempMetrics {
                cpu_pkg_c: Some(55.0 + (n as f32) * 0.5),
                gpu_c: Some(48.0),
                fan_rpm: Some(1800),
                source: "mock".to_string(),
            })
        }
    }

    fn wait_for_seq(handle: &SamplerHandle, target_seq: u64, timeout: Duration) -> Arc<FrameData> {
        let deadline = Instant::now() + timeout;
        loop {
            let frame = handle.latest();
            if frame.snap.seq >= target_seq {
                return frame;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for seq >= {target_seq} (last seq = {})",
                frame.snap.seq
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn helpers_compute_intervals_strides_and_staleness() {
        assert_eq!(fast_interval_from_hz(1.0), Duration::from_secs(1));
        assert_eq!(fast_interval_from_hz(2.0), Duration::from_millis(500));
        assert_eq!(fast_interval_from_hz(10.0), Duration::from_millis(500));
        assert_eq!(fast_interval_from_hz(0.01), Duration::from_secs(5));
        assert_eq!(fast_interval_from_hz(f32::NAN), Duration::from_secs(1));

        assert_eq!(compute_slow_stride(1.0, 0.5), 2);
        assert_eq!(compute_slow_stride(2.0, 0.5), 4);
        assert_eq!(compute_slow_stride(1.0, 1.0), 1);
        assert_eq!(compute_slow_stride(0.5, 2.0), 1);

        assert!(!is_stale_elapsed(100.0, 114.9, STALE_TIMEOUT_SECS));
        assert!(!is_stale_elapsed(100.0, 115.0, STALE_TIMEOUT_SECS));
        assert!(is_stale_elapsed(100.0, 115.1, STALE_TIMEOUT_SECS));
        assert!(!is_stale_elapsed(100.0, 99.0, STALE_TIMEOUT_SECS));
    }

    #[test]
    fn sample_once_blocking_produces_valid_complete_snapshot() {
        let cfg = Config::default();
        let frame =
            SamplerHandle::sample_once_blocking(&cfg).expect("sample_once_blocking must succeed");
        let snap = &frame.snap;

        assert_eq!(snap.seq, 1);
        assert!(!snap.stale);
        assert!(snap.ts_qpc_secs > 0.0 && snap.ts_qpc_secs.is_finite());
        assert!(snap.wall_time.year >= 2020);
        assert!(!snap.hostname.is_empty());
        assert!(snap.uptime_s > 0);

        assert!((0.0..=100.0).contains(&snap.cpu.total_pct));
        assert!(snap.cpu.core_count > 0);
        assert!(snap.mem.phys_total > 0);
        assert!(snap.mem.phys_used <= snap.mem.phys_total);
        assert!(snap.mem.private_ws_sum > 0);
        assert!(snap.mem.working_set_sum >= snap.mem.private_ws_sum);
        assert!(snap.net.rx_bps.is_finite() && snap.net.rx_bps >= 0.0);
        assert!(snap.net.tx_bps.is_finite() && snap.net.tx_bps >= 0.0);
        assert!((0.0..=100.0).contains(&snap.disk.busy_pct));
        assert!(!snap.procs.is_empty());

        assert_eq!(frame.hist.cpu.len(), 1);
        assert_eq!(frame.hist.mem.len(), 1);
        assert_eq!(frame.hist.net_rx_bps.len(), 1);
        assert_eq!(frame.hist.disk_busy.len(), 1);

        let json = serde_json::to_string(&snap).expect("Snapshot must serialize to valid JSON");
        assert!(!json.contains("NaN"));
    }

    #[test]
    fn set_paused_stops_seq_growth_and_resumes_cleanly() {
        let mut cfg = Config::default();
        cfg.sampling.fast_hz = 2.0;
        cfg.sampling.slow_hz = 1.0;
        let cfg_arc = Arc::new(ArcSwap::from_pointee(cfg));

        let callbacks = Arc::new(AtomicU64::new(0));
        let cb_clone = Arc::clone(&callbacks);
        let temp_calls = Arc::new(AtomicU64::new(0));
        let temp_provider = MockTempProvider {
            calls: Arc::clone(&temp_calls),
        };

        let handle = SamplerHandle::start(
            cfg_arc,
            Some(Box::new(temp_provider)),
            Box::new(move || {
                cb_clone.fetch_add(1, Ordering::Relaxed);
            }),
        );

        let first = wait_for_seq(&handle, 2, Duration::from_secs(4));
        assert!(first.snap.temp.is_some());
        assert!(temp_calls.load(Ordering::Relaxed) >= 1);

        // Pause sampler and confirm seq & callbacks stop advancing.
        handle.set_paused(true);
        thread::sleep(Duration::from_millis(80));
        let seq_paused = handle.latest().snap.seq;
        let cb_paused = callbacks.load(Ordering::Relaxed);

        thread::sleep(Duration::from_millis(1250));
        assert_eq!(
            handle.latest().snap.seq,
            seq_paused,
            "seq must not advance while sampler is paused"
        );
        assert_eq!(
            callbacks.load(Ordering::Relaxed),
            cb_paused,
            "on_new_frame must not fire while sampler is paused"
        );

        // Unpause and confirm sampling resumes cleanly without spikes.
        handle.set_paused(false);
        let resumed = wait_for_seq(&handle, seq_paused + 1, Duration::from_secs(3));
        assert!(!resumed.snap.stale);
        assert!((0.0..=100.0).contains(&resumed.snap.cpu.total_pct));
        assert!(resumed.snap.net.rx_bps.is_finite() && resumed.snap.net.rx_bps >= 0.0);
        assert!((0.0..=100.0).contains(&resumed.snap.disk.busy_pct));

        handle.stop();
    }

    #[test]
    fn notify_power_resume_discards_first_frame_and_avoids_spikes() {
        let mut cfg = Config::default();
        cfg.sampling.fast_hz = 2.0; // 500 ms interval
        cfg.sampling.slow_hz = 1.0;
        let cfg_arc = Arc::new(ArcSwap::from_pointee(cfg));

        let handle = SamplerHandle::start(cfg_arc, None, Box::new(|| {}));

        let before = wait_for_seq(&handle, 1, Duration::from_secs(3));
        let seq_before = before.snap.seq;
        let ts_before = before.snap.ts_qpc_secs;

        // Trigger power resume: thread immediately resets baselines and discards the prime frame,
        // then waits one full fast interval (500 ms) before publishing seq_before + 1.
        handle.notify_power_resume();
        thread::sleep(Duration::from_millis(120));
        assert_eq!(
            handle.latest().snap.seq,
            seq_before,
            "priming frame after notify_power_resume must be discarded, not published"
        );

        let after = wait_for_seq(&handle, seq_before + 1, Duration::from_secs(3));
        assert_eq!(after.snap.seq, seq_before + 1);
        assert!(after.snap.ts_qpc_secs > ts_before);
        assert!(!after.snap.stale);
        assert!((0.0..=100.0).contains(&after.snap.cpu.total_pct));
        for &c in &after.snap.cpu.per_core[..(after.snap.cpu.core_count as usize)] {
            assert!((0.0..=100.0).contains(&c), "per-core spike detected: {c}");
        }
        assert!(after.snap.net.rx_bps.is_finite() && after.snap.net.rx_bps >= 0.0);
        assert!(after.snap.net.tx_bps.is_finite() && after.snap.net.tx_bps >= 0.0);
        assert!((0.0..=100.0).contains(&after.snap.disk.busy_pct));
        for p in &after.snap.procs {
            assert!(
                (0.0..=100.0).contains(&p.cpu_pct),
                "process CPU spike detected on {}: {}",
                p.name,
                p.cpu_pct
            );
        }

        handle.stop();
    }
}
