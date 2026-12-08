use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use vigil::config::{
    cleanup_old_logs, default_config_path, default_config_toml, load_or_create, start_watcher,
    today_log_file_name, Config, WindowMode, FAST_HZ_MAX, FAST_HZ_MIN, HEIGHT_PX_MAX,
    HEIGHT_PX_MIN, PROC_COUNT_MAX, PROC_COUNT_MIN,
};
use vigil::platform::{autostart, instance, PlatformEvent};

/// Minimal RAII temporary directory so integration tests need no extra dev-dependencies.
struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("vigil-t06-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn default_config_template_matches_default_struct() {
    let parsed: Config =
        toml::from_str(default_config_toml()).expect("default_config_toml must be valid TOML");
    assert_eq!(parsed, Config::default());

    let default_path = default_config_path();
    assert_eq!(
        default_path.file_name().and_then(|s| s.to_str()),
        Some("config.toml")
    );
    assert_eq!(
        default_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str()),
        Some("Vigil")
    );
}

#[test]
fn load_or_create_generates_default_file_and_parent_dirs() {
    let dir = TestTempDir::new("create");
    let cfg_path = dir.path().join("nested").join("Vigil").join("config.toml");
    assert!(!cfg_path.exists());

    let (cfg, err) = load_or_create(&cfg_path).expect("load_or_create should succeed");
    assert!(err.is_none());
    assert_eq!(cfg, Config::default());
    assert!(cfg_path.exists());

    let written = fs::read_to_string(&cfg_path).expect("read created config.toml");
    assert_eq!(written, default_config_toml());
    assert!(written.contains("appbar"));
}

#[test]
fn load_or_create_loads_valid_custom_config_and_handles_utf8_bom() {
    let dir = TestTempDir::new("valid");
    let cfg_path = dir.path().join("config.toml");
    let toml_with_bom = "\u{feff}\
[window]
mode = \"overlay\"
display = \"DISPLAY1\"
height_px = 240
click_through = false

[sampling]
fast_hz = 1.5
slow_hz = 0.25

[proc]
count = 7
aggregate_by_name = false
";
    fs::write(&cfg_path, toml_with_bom).expect("write valid config");

    let (cfg, err) = load_or_create(&cfg_path).expect("load valid config");
    assert!(err.is_none());
    assert_eq!(cfg.window.mode, WindowMode::Overlay);
    assert_eq!(cfg.window.display, "DISPLAY1");
    assert_eq!(cfg.window.height_px, 240);
    assert!(!cfg.window.click_through);
    assert!((cfg.sampling.fast_hz - 1.5).abs() < f32::EPSILON);
    assert!((cfg.sampling.slow_hz - 0.25).abs() < f32::EPSILON);
    assert_eq!(cfg.proc.count, 7);
    assert!(!cfg.proc.aggregate_by_name);
}

#[test]
fn load_or_create_corrupted_toml_never_panics_and_returns_error_message() {
    let dir = TestTempDir::new("corrupt");
    let cfg_path = dir.path().join("config.toml");
    fs::write(
        &cfg_path,
        "[window]\nmode = \"unterminated\nheight_px = ???",
    )
    .expect("write broken TOML");

    let (cfg, err) = load_or_create(&cfg_path).expect("corrupted TOML must not return Err");
    assert_eq!(cfg, Config::default());
    let msg = err.expect("corrupted TOML must return an error message");
    assert!(!msg.trim().is_empty());

    // Also verify invalid UTF-8 bytes fall back safely without panicking.
    fs::write(&cfg_path, [0xFFu8, 0xFE, 0x00, 0x80]).expect("write invalid UTF-8");
    let (cfg2, err2) = load_or_create(&cfg_path).expect("invalid UTF-8 must not return Err");
    assert_eq!(cfg2, Config::default());
    assert!(err2.is_some());
}

#[test]
fn load_or_create_clamps_out_of_range_parameters() {
    let dir = TestTempDir::new("clamp");
    let low_path = dir.path().join("low.toml");
    fs::write(
        &low_path,
        r#"
[window]
height_px = 10

[sampling]
fast_hz = 0.01
slow_hz = -1.0

[proc]
count = 0

[alerts]
cpu_warn = -5.0
cpu_danger = -2.0
"#,
    )
    .expect("write low out-of-range config");

    let (low_cfg, low_err) = load_or_create(&low_path).expect("load low config");
    assert!(low_err.is_none());
    assert_eq!(low_cfg.window.height_px, HEIGHT_PX_MIN);
    assert!((low_cfg.sampling.fast_hz - FAST_HZ_MIN).abs() < f32::EPSILON);
    assert!((low_cfg.sampling.slow_hz - 0.1).abs() < f32::EPSILON);
    assert_eq!(low_cfg.proc.count, PROC_COUNT_MIN);
    assert!((low_cfg.alerts.cpu_warn - 0.0).abs() < f32::EPSILON);
    assert!((low_cfg.alerts.cpu_danger - 0.0).abs() < f32::EPSILON);

    let high_path = dir.path().join("high.toml");
    fs::write(
        &high_path,
        r#"
[window]
height_px = 999

[sampling]
fast_hz = 60.0
slow_hz = 10.0

[proc]
count = 99

[alerts]
cpu_warn = 95.0
cpu_danger = 80.0
"#,
    )
    .expect("write high out-of-range config");

    let (high_cfg, high_err) = load_or_create(&high_path).expect("load high config");
    assert!(high_err.is_none());
    assert_eq!(high_cfg.window.height_px, HEIGHT_PX_MAX);
    assert!((high_cfg.sampling.fast_hz - FAST_HZ_MAX).abs() < f32::EPSILON);
    assert!((high_cfg.sampling.slow_hz - 2.0).abs() < f32::EPSILON);
    assert_eq!(high_cfg.proc.count, PROC_COUNT_MAX);
    assert!((high_cfg.alerts.cpu_warn - 95.0).abs() < f32::EPSILON);
    assert!((high_cfg.alerts.cpu_danger - 95.0).abs() < f32::EPSILON);
}

#[test]
fn parent_dir_watcher_debounces_and_handles_valid_atomic_and_broken_updates() {
    let dir = TestTempDir::new("watcher");
    let cfg_path = dir.path().join("config.toml");
    let (initial, err) = load_or_create(&cfg_path).expect("create initial config");
    assert!(err.is_none());
    assert_eq!(initial.window.height_px, 200);

    let (tx, rx) = mpsc::channel();
    let watcher = start_watcher(cfg_path.clone(), tx).expect("start watcher");

    // Allow the OS watcher thread to finish arming ReadDirectoryChangesW.
    thread::sleep(Duration::from_millis(120));

    // 1. Rapid consecutive writes within the 300 ms debounce window must coalesce into the final state.
    let write_start = Instant::now();
    fs::write(&cfg_path, "[window]\nheight_px = 160\n").expect("first rapid write");
    thread::sleep(Duration::from_millis(50));
    fs::write(
        &cfg_path,
        "[window]\nheight_px = 260\n[sampling]\nfast_hz = 9.0\n",
    )
    .expect("second rapid write");

    let first_event = rx
        .recv_timeout(Duration::from_secs(4))
        .expect("should receive debounced ConfigReloaded event");
    let elapsed = write_start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(250),
        "debounce should wait ~300 ms before emitting reload (elapsed: {elapsed:?})"
    );
    match first_event {
        PlatformEvent::ConfigReloaded(cfg) => {
            assert_eq!(cfg.window.height_px, 260);
            assert!((cfg.sampling.fast_hz - FAST_HZ_MAX).abs() < f32::EPSILON);
        }
        other => panic!("expected ConfigReloaded, got {other:?}"),
    }
    // Verify no duplicate reload event was emitted for the coalesced first write.
    assert!(
        rx.recv_timeout(Duration::from_millis(450)).is_err(),
        "rapid writes should be debounced into a single reload event"
    );

    // 2. Atomic save pattern (write temp file + rename over config.toml).
    let tmp_path = dir.path().join("config.toml.tmp");
    fs::write(
        &tmp_path,
        "[window]\nmode = \"overlay\"\nheight_px = 180\n[proc]\ncount = 8\n",
    )
    .expect("write temp config");
    fs::rename(&tmp_path, &cfg_path).expect("atomic rename over config.toml");

    match rx
        .recv_timeout(Duration::from_secs(4))
        .expect("should receive ConfigReloaded after atomic rename")
    {
        PlatformEvent::ConfigReloaded(cfg) => {
            assert_eq!(cfg.window.mode, WindowMode::Overlay);
            assert_eq!(cfg.window.height_px, 180);
            assert_eq!(cfg.proc.count, 8);
        }
        other => panic!("expected ConfigReloaded after atomic rename, got {other:?}"),
    }

    // 3. Corrupting the config file emits ConfigError (and NOT ConfigReloaded).
    fs::write(&cfg_path, "[window]\nheight_px = \"not_a_number\"\n").expect("write broken config");
    match rx
        .recv_timeout(Duration::from_secs(4))
        .expect("should receive ConfigError for broken TOML")
    {
        PlatformEvent::ConfigError(msg) => {
            assert!(!msg.trim().is_empty());
        }
        other => panic!("expected ConfigError, got {other:?}"),
    }

    // 4. Fixing the config file resumes normal ConfigReloaded events.
    fs::write(&cfg_path, "[window]\nheight_px = 190\n").expect("write fixed config");
    match rx
        .recv_timeout(Duration::from_secs(4))
        .expect("should receive ConfigReloaded after recovery")
    {
        PlatformEvent::ConfigReloaded(cfg) => {
            assert_eq!(cfg.window.height_px, 190);
        }
        other => panic!("expected ConfigReloaded after recovery, got {other:?}"),
    }

    drop(watcher);
}

#[test]
fn autostart_format_run_value_quotes_paths_with_spaces() {
    let spaced = Path::new(r"C:\Program Files\Vigil Monitor\vigil.exe");
    assert_eq!(
        autostart::format_run_value(spaced),
        "\"C:\\Program Files\\Vigil Monitor\\vigil.exe\""
    );

    let simple = Path::new(r"C:\Tools\vigil.exe");
    assert_eq!(
        autostart::format_run_value(simple),
        "\"C:\\Tools\\vigil.exe\""
    );

    let already_quoted = Path::new("\"C:\\Program Files\\Vigil\\vigil.exe\"");
    assert_eq!(
        autostart::format_run_value(already_quoted),
        "\"C:\\Program Files\\Vigil\\vigil.exe\""
    );
}

#[test]
fn single_instance_duplicate_acquire_returns_none_and_releases_on_drop() {
    let first = instance::acquire()
        .expect("first acquire should succeed")
        .expect("first acquire in clean session should own mutex");
    assert_ne!(first.raw_handle(), 0);

    // Acquiring a second time in the same process while `first` is alive must return Ok(None).
    let second = instance::acquire().expect("second acquire should not error");
    assert!(
        second.is_none(),
        "duplicate acquire while first instance is active must return Ok(None)"
    );

    // Dropping the first guard closes the mutex handle so a subsequent acquire succeeds again.
    drop(first);
    let third = instance::acquire()
        .expect("acquire after drop should succeed")
        .expect("mutex should be re-acquirable after prior SingleInstance drop");
    assert_ne!(third.raw_handle(), 0);
}

#[test]
fn log_rotation_keeps_newest_three_and_ignores_unrelated_files() {
    let dir = TestTempDir::new("logs");
    let names = [
        "vigil-2026-12-01.log",
        "vigil-2026-12-02.log",
        "vigil-2026-12-03.log",
        "vigil-2026-12-04.log",
        "vigil-2026-12-05.log",
    ];
    for name in &names {
        fs::write(dir.path().join(name), "log line\n").expect("create log file");
    }
    fs::write(dir.path().join("keep-me.txt"), "unrelated").expect("create unrelated file");

    let removed = cleanup_old_logs(dir.path(), 3).expect("cleanup_old_logs should succeed");
    assert_eq!(removed, 2);

    assert!(!dir.path().join("vigil-2026-12-01.log").exists());
    assert!(!dir.path().join("vigil-2026-12-02.log").exists());
    assert!(dir.path().join("vigil-2026-12-03.log").exists());
    assert!(dir.path().join("vigil-2026-12-04.log").exists());
    assert!(dir.path().join("vigil-2026-12-05.log").exists());
    assert!(dir.path().join("keep-me.txt").exists());

    // Sanity check today_log_file_name format ("vigil-YYYY-MM-DD.log").
    let today = today_log_file_name();
    assert_eq!(today.len(), 20);
    assert!(today.starts_with("vigil-"));
    assert!(today.ends_with(".log"));
}
