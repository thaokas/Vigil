use crate::config::AlertsConfig;
use crate::metrics::Snapshot;
use crate::ui::{AlertLevel, BlockKind, YAxisScale};

const KIB_F64: f64 = 1024.0;
const MIB_F64: f64 = 1024.0 * 1024.0;
const GIB_F64: f64 = 1024.0 * 1024.0 * 1024.0;
const TIB_F64: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;

const KIB_U64: u64 = 1024;
const MIB_U64: u64 = 1024 * 1024;
const GIB_U64: u64 = 1024 * 1024 * 1024;
const TIB_U64: u64 = 1024 * 1024 * 1024 * 1024;

/// Default minimum Y-axis floor (1 MiB/s) for `YAxisScale::DynamicRate`.
pub const DEFAULT_RATE_MIN_FLOOR_BPS: f32 = 1_048_576.0;

/// Thresholds used by `AlertTracker` in addition to `[alerts]`.
pub const DISK_WARN_BUSY_PCT: f32 = 90.0;
pub const DISK_WARN_SUSTAIN_SECS: f64 = 3.0;
pub const NET_WARN_UTIL_PCT: f32 = 80.0;
pub const STALE_TIMEOUT_SECS: f64 = 15.0;

/// Formats a byte-per-second rate into `(number, unit)` with adaptive units so the
/// numeric part is guaranteed to be at most 4 characters long (preventing `NET` L2 overflow).
///
/// - `< 1024 B/s` -> `("0.x", "KB/s")`
/// - `< 1 MiB/s` -> `("12.4"` / `"999"`, `"KB/s")`
/// - `< 1 GiB/s` -> `("12.4"` / `"128"`, `"MB/s")`
/// - `>= 1 GiB/s` -> `("1.2"`, `"GB/s")` (promotes to `"TB/s"` at `>= 1 TiB/s`)
pub fn format_rate_split(bps: f64) -> (String, &'static str) {
    if !bps.is_finite() {
        return ("--".to_string(), "KB/s");
    }
    if bps <= 0.0 {
        return ("0.0".to_string(), "KB/s");
    }

    if bps < MIB_F64 {
        let kb = bps / KIB_F64;
        if kb.round() >= 1024.0 {
            return ("1.0".to_string(), "MB/s");
        }
        return (format_number_max4(kb), "KB/s");
    }

    if bps < GIB_F64 {
        let mb = bps / MIB_F64;
        if mb.round() >= 1024.0 {
            return ("1.0".to_string(), "GB/s");
        }
        return (format_number_max4(mb), "MB/s");
    }

    if bps < TIB_F64 {
        let gb = bps / GIB_F64;
        if gb.round() >= 1024.0 {
            return ("1.0".to_string(), "TB/s");
        }
        return (format_number_max4(gb), "GB/s");
    }

    let tb = (bps / TIB_F64).min(9999.0);
    (format_number_max4(tb), "TB/s")
}

/// Formats a positive finite number into a string of at most 4 characters:
/// 1 decimal place below `99.95` (`"0.0"`..`"99.9"`), integer otherwise (`"100"`..`"9999"`).
fn format_number_max4(val: f64) -> String {
    if val < 99.95 {
        format!("{val:.1}")
    } else {
        format!("{:.0}", val.min(9999.0))
    }
}

/// Formats a byte-per-second rate compactly with 1 decimal place for sub-info lines
/// (e.g., `"1.2MB/s"`, `"128.5MB/s"`).
pub fn format_rate_compact(bps: f64) -> String {
    if !bps.is_finite() {
        return "--".to_string();
    }
    if bps <= 0.0 {
        return "0.0KB/s".to_string();
    }
    if bps < MIB_F64 {
        let kb = bps / KIB_F64;
        if kb >= 1023.95 {
            "1.0MB/s".to_string()
        } else {
            format!("{kb:.1}KB/s")
        }
    } else if bps < GIB_F64 {
        let mb = bps / MIB_F64;
        if mb >= 1023.95 {
            "1.0GB/s".to_string()
        } else {
            format!("{mb:.1}MB/s")
        }
    } else if bps < TIB_F64 {
        let gb = bps / GIB_F64;
        if gb >= 1023.95 {
            "1.0TB/s".to_string()
        } else {
            format!("{gb:.1}GB/s")
        }
    } else {
        format!("{:.1}TB/s", bps / TIB_F64)
    }
}

/// Compact byte-size formatter for process tables (e.g., `"3.2GB"`, `"980MB"`, `"512KB"`).
pub fn format_bytes_compact(bytes: u64) -> String {
    if bytes < KIB_U64 {
        return format!("{bytes}B");
    }
    if bytes < MIB_U64 {
        let kb = (bytes as f64 / KIB_F64).round() as u64;
        if kb >= 1024 {
            return "1MB".to_string();
        }
        return format!("{kb}KB");
    }
    if bytes < GIB_U64 {
        let mb = (bytes as f64 / MIB_F64).round() as u64;
        if mb >= 1024 {
            return "1.0GB".to_string();
        }
        return format!("{mb}MB");
    }
    if bytes < TIB_U64 {
        let gb = bytes as f64 / GIB_F64;
        if gb >= 1023.95 {
            return "1.0TB".to_string();
        }
        return format!("{gb:.1}GB");
    }
    format!("{:.1}TB", bytes as f64 / TIB_F64)
}

/// Formats a `used / total` capacity pair in GiB (e.g., `"18.5/32GB"`, `"8.4/16GB"`,
/// `"29.1/38.6GB"`), omitting `.0` on whole-number totals.
pub fn format_gb_pair(used: u64, total: u64) -> String {
    let used_gb = used as f64 / GIB_F64;
    let total_gb = total as f64 / GIB_F64;

    let total_str = if (total_gb - total_gb.round()).abs() < 0.05 {
        format!("{:.0}", total_gb)
    } else {
        format!("{total_gb:.1}")
    };

    format!("{used_gb:.1}/{total_str}GB")
}

/// Formats uptime seconds (e.g., `"UP 3d 04h"`, `"UP 4h 05m"`, `"UP 12m"`).
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;

    if days > 0 {
        format!("UP {days}d {hours:02}h")
    } else if hours > 0 {
        format!("UP {hours}h {mins:02}m")
    } else {
        format!("UP {mins}m")
    }
}

/// Per-block evaluated alert levels produced by [`AlertTracker`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockAlerts {
    pub clock: AlertLevel,
    pub cpu: AlertLevel,
    pub mem: AlertLevel,
    pub gpu: AlertLevel,
    pub net: AlertLevel,
    pub disk: AlertLevel,
    pub temp: AlertLevel,
    pub proc: AlertLevel,
}

impl BlockAlerts {
    /// Returns the alert level for a given [`BlockKind`].
    pub const fn get(&self, kind: BlockKind) -> AlertLevel {
        match kind {
            BlockKind::Clock => self.clock,
            BlockKind::Cpu => self.cpu,
            BlockKind::Mem => self.mem,
            BlockKind::Gpu => self.gpu,
            BlockKind::Net => self.net,
            BlockKind::Disk => self.disk,
            BlockKind::Temp => self.temp,
            BlockKind::Proc => self.proc,
        }
    }

    /// Returns `true` if any block is currently in `AlertLevel::Danger`.
    pub const fn any_danger(&self) -> bool {
        matches!(self.cpu, AlertLevel::Danger)
            || matches!(self.mem, AlertLevel::Danger)
            || matches!(self.gpu, AlertLevel::Danger)
            || matches!(self.net, AlertLevel::Danger)
            || matches!(self.disk, AlertLevel::Danger)
            || matches!(self.temp, AlertLevel::Danger)
            || matches!(self.proc, AlertLevel::Danger)
            || matches!(self.clock, AlertLevel::Danger)
    }

    /// Returns `true` if all blocks are in `AlertLevel::Stale`.
    pub const fn is_stale(&self) -> bool {
        matches!(self.cpu, AlertLevel::Stale)
    }

    const fn all_stale() -> Self {
        Self {
            clock: AlertLevel::Stale,
            cpu: AlertLevel::Stale,
            mem: AlertLevel::Stale,
            gpu: AlertLevel::Stale,
            net: AlertLevel::Stale,
            disk: AlertLevel::Stale,
            temp: AlertLevel::Stale,
            proc: AlertLevel::Stale,
        }
    }
}

/// Stateful alert evaluator tracking sustained disk busy spikes (`> 90%` for `>= 3 s`)
/// and snapshot staleness (`> 15 s` without `ts_qpc_secs` / `seq` updates).
#[derive(Clone, Debug, Default)]
pub struct AlertTracker {
    disk_high_since: Option<f64>,
    last_seq: Option<u64>,
    last_snap_ts: Option<f64>,
    last_change_qpc: Option<f64>,
    current: BlockAlerts,
    stale: bool,
}

impl AlertTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears sustained timers and stale history (e.g., after power resume).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Updates internal timers from `snap` at current monotonic clock `now_qpc_secs`
    /// and evaluates all block alert levels according to `alerts`.
    pub fn update(
        &mut self,
        snap: &Snapshot,
        now_qpc_secs: f64,
        alerts: &AlertsConfig,
    ) -> BlockAlerts {
        let now = if now_qpc_secs.is_finite() {
            now_qpc_secs
        } else {
            0.0
        };

        let snap_changed = self.last_seq != Some(snap.seq)
            || self
                .last_snap_ts
                .map(|prev| (prev - snap.ts_qpc_secs).abs() > 1e-9)
                .unwrap_or(true);

        if snap_changed {
            self.last_seq = Some(snap.seq);
            self.last_snap_ts = Some(snap.ts_qpc_secs);
            self.last_change_qpc = Some(now);
        }

        let age_from_snap = if snap.ts_qpc_secs.is_finite() && now >= snap.ts_qpc_secs {
            now - snap.ts_qpc_secs
        } else {
            0.0
        };
        let age_from_change = self
            .last_change_qpc
            .map(|t| if now >= t { now - t } else { 0.0 })
            .unwrap_or(0.0);

        let is_stale = snap.stale
            || age_from_snap > STALE_TIMEOUT_SECS
            || age_from_change > STALE_TIMEOUT_SECS;

        self.stale = is_stale;

        if is_stale {
            self.current = BlockAlerts::all_stale();
            return self.current;
        }

        let cpu = eval_threshold(snap.cpu.total_pct, alerts.cpu_warn, alerts.cpu_danger);

        let mem_pct = if snap.mem.phys_total > 0 {
            (snap.mem.phys_used as f64 / snap.mem.phys_total as f64 * 100.0) as f32
        } else {
            0.0
        };
        let mem = eval_threshold(mem_pct, alerts.mem_warn, alerts.mem_danger);

        let gpu = snap
            .gpu
            .as_ref()
            .and_then(|g| {
                g.adapters
                    .get(g.active_index)
                    .or_else(|| g.adapters.first())
            })
            .map(|adapter| {
                let util = adapter.util_3d_pct.max(adapter.util_max_pct);
                eval_threshold(util, alerts.gpu_warn, alerts.gpu_danger)
            })
            .unwrap_or(AlertLevel::Normal);

        let net = match snap.net.util_pct {
            Some(pct) if pct.is_finite() && pct >= NET_WARN_UTIL_PCT => AlertLevel::Warn,
            _ => AlertLevel::Normal,
        };

        let disk = self.eval_disk_busy(snap.disk.busy_pct, now);

        let temp = snap
            .temp
            .as_ref()
            .and_then(|t| t.cpu_pkg_c.or(t.gpu_c))
            .map(|c| eval_threshold(c, alerts.temp_warn, alerts.temp_danger))
            .unwrap_or(AlertLevel::Normal);

        self.current = BlockAlerts {
            clock: AlertLevel::Normal,
            cpu,
            mem,
            gpu,
            net,
            disk,
            temp,
            proc: AlertLevel::Normal,
        };
        self.current
    }

    /// Returns the most recently evaluated [`AlertLevel`] for `kind`.
    pub fn level(&self, kind: BlockKind) -> AlertLevel {
        self.current.get(kind)
    }

    /// Returns the full most recently evaluated [`BlockAlerts`].
    pub fn alerts(&self) -> BlockAlerts {
        self.current
    }

    /// Returns whether the tracker currently considers data stale (`> 15 s` without update).
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    fn eval_disk_busy(&mut self, busy_pct: f32, now_qpc_secs: f64) -> AlertLevel {
        if busy_pct.is_finite() && busy_pct > DISK_WARN_BUSY_PCT {
            let since = match self.disk_high_since {
                Some(t) if now_qpc_secs >= t => t,
                _ => {
                    self.disk_high_since = Some(now_qpc_secs);
                    now_qpc_secs
                }
            };
            if (now_qpc_secs - since) + 1e-6 >= DISK_WARN_SUSTAIN_SECS {
                AlertLevel::Warn
            } else {
                AlertLevel::Normal
            }
        } else {
            self.disk_high_since = None;
            AlertLevel::Normal
        }
    }
}

fn eval_threshold(value: f32, warn: f32, danger: f32) -> AlertLevel {
    if !value.is_finite() {
        return AlertLevel::Normal;
    }
    if value >= danger {
        AlertLevel::Danger
    } else if value >= warn {
        AlertLevel::Warn
    } else {
        AlertLevel::Normal
    }
}

/// Normalizes a sparkline value series into `0.0..=1.0` according to `scale`:
///
/// - [`YAxisScale::FixedPct`]: fixed `0.0..=100.0` (so `56%..58%` maps to `0.56..0.58`,
///   not `0.0..1.0`).
/// - [`YAxisScale::FixedTemp`]: fixed `30.0..=100.0` °C.
/// - [`YAxisScale::DynamicRate`]: `0.0..=max(min_floor, 1.2 * window_max)`, falling back
///   to [`DEFAULT_RATE_MIN_FLOOR_BPS`] (`1_048_576.0` B/s) if `min_floor <= 0.0` or non-finite.
pub fn normalize_sparkline(values: &[f32], scale: YAxisScale) -> Vec<f32> {
    if values.is_empty() {
        return Vec::new();
    }

    match scale {
        YAxisScale::FixedPct => values
            .iter()
            .map(|&v| normalize_clamped(v, 0.0, 100.0))
            .collect(),
        YAxisScale::FixedTemp => values
            .iter()
            .map(|&v| normalize_clamped(v, 30.0, 100.0))
            .collect(),
        YAxisScale::DynamicRate { min_floor } => {
            let floor = if min_floor.is_finite() && min_floor > 0.0 {
                min_floor
            } else {
                DEFAULT_RATE_MIN_FLOOR_BPS
            };
            let window_max = values
                .iter()
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0)
                .fold(0.0f32, f32::max);
            let upper = floor.max(window_max * 1.2);
            values
                .iter()
                .map(|&v| normalize_clamped(v, 0.0, upper))
                .collect()
        }
    }
}

fn normalize_clamped(value: f32, min: f32, max: f32) -> f32 {
    if !value.is_finite() || max <= min {
        return if value.is_infinite() && value.is_sign_positive() {
            1.0
        } else {
            0.0
        };
    }
    ((value.clamp(min, max) - min) / (max - min)).clamp(0.0, 1.0)
}
