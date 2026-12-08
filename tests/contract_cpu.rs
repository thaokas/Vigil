use std::thread;
use std::time::Duration;

use serde::Deserialize;
use vigil::metrics::cpu::{
    compute_core_pct, compute_cpu_metrics, compute_effective_freq_ghz, CoreTimes, CpuCollector,
};
use vigil::metrics::pdh::PdhQuery;

const FIXTURE_JSON: &str = include_str!("fixtures/cpu_mem.json");

#[derive(Deserialize)]
struct FixtureRoot {
    cpu: CpuFixtures,
}

#[derive(Deserialize)]
struct CpuFixtures {
    single_core_cases: Vec<SingleCoreCase>,
    freq_cases: Vec<FreqCase>,
    snapshot_32_core: Snapshot32CoreCase,
}

#[derive(Deserialize)]
struct SingleCoreCase {
    name: String,
    prev: CoreTimes,
    cur: CoreTimes,
    expected_pct: f32,
}

#[derive(Deserialize)]
struct FreqCase {
    name: String,
    base_mhz: f64,
    perf_pct: f64,
    expected_ghz: f32,
}

#[derive(Deserialize)]
struct Snapshot32CoreCase {
    prev_cores: Vec<CoreTimes>,
    cur_cores: Vec<CoreTimes>,
    utility_pct: f64,
    base_mhz: f64,
    perf_pct: f64,
    expected_core_count: u8,
    expected_total_pct: f32,
    expected_per_core: Vec<f32>,
    expected_utility_pct: f32,
    expected_freq_ghz: f32,
    expected_base_freq_ghz: f32,
}

fn load_fixture() -> CpuFixtures {
    let root: FixtureRoot =
        serde_json::from_str(FIXTURE_JSON).expect("tests/fixtures/cpu_mem.json must be valid JSON");
    root.cpu
}

#[test]
fn single_core_kernel_includes_idle_bounds_wrap_and_zero_delta() {
    let fx = load_fixture();
    assert!(!fx.single_core_cases.is_empty());

    for case in &fx.single_core_cases {
        let got = compute_core_pct(case.prev, case.cur);
        assert!(
            got.is_finite(),
            "case '{}' produced non-finite value: {got}",
            case.name
        );
        assert!(
            (0.0..=100.0).contains(&got),
            "case '{}' out of [0, 100]: {got}",
            case.name
        );
        assert!(
            (got - case.expected_pct).abs() < 1e-4,
            "case '{}': expected {}, got {}",
            case.name,
            case.expected_pct,
            got
        );
    }
}

#[test]
fn effective_frequency_formula_and_perf_fallback() {
    let fx = load_fixture();
    assert!(!fx.freq_cases.is_empty());

    for case in &fx.freq_cases {
        let got = compute_effective_freq_ghz(case.base_mhz, case.perf_pct);
        assert!(
            got.is_finite(),
            "freq case '{}' produced non-finite value: {got}",
            case.name
        );
        assert!(
            (got - case.expected_ghz).abs() < 1e-4,
            "freq case '{}': expected {} GHz, got {} GHz",
            case.name,
            case.expected_ghz,
            got
        );
    }

    // Explicit DoD check: base_mhz=2500, perf_pct=156 -> 3.9 GHz.
    let turbo = compute_effective_freq_ghz(2500.0, 156.0);
    assert!((turbo - 3.9).abs() < 1e-5, "expected 3.9 GHz, got {turbo}");

    // Non-finite or negative inputs must never return NaN/inf.
    for &(base, perf) in &[
        (f64::NAN, 100.0),
        (2500.0, f64::NAN),
        (f64::INFINITY, 100.0),
        (2500.0, f64::INFINITY),
        (-2500.0, 100.0),
        (2500.0, -50.0),
    ] {
        let val = compute_effective_freq_ghz(base, perf);
        assert_eq!(val, 0.0, "expected 0.0 for invalid ({base}, {perf})");
    }

    // Missing perf_pct must fall back to base_freq_ghz.
    let prev = [CoreTimes {
        idle: 100,
        kernel: 200,
        user: 100,
    }];
    let cur = [CoreTimes {
        idle: 150,
        kernel: 300,
        user: 200,
    }];
    let m = compute_cpu_metrics(&prev, &cur, Some(112.5), Some(2500.0), None)
        .expect("valid single-core metrics");
    assert_eq!(m.base_freq_ghz, Some(2.5));
    assert_eq!(m.freq_ghz, Some(2.5));
    assert_eq!(m.utility_pct, Some(112.5));
}

#[test]
fn snapshot_32_core_heatmap_total_and_utility_over_100() {
    let fx = load_fixture();
    let s = &fx.snapshot_32_core;

    assert_eq!(s.prev_cores.len(), 32);
    assert_eq!(s.cur_cores.len(), 32);

    let metrics = compute_cpu_metrics(
        &s.prev_cores,
        &s.cur_cores,
        Some(s.utility_pct),
        Some(s.base_mhz),
        Some(s.perf_pct),
    )
    .expect("32-core metrics should compute");

    assert_eq!(metrics.core_count, s.expected_core_count);
    assert!(
        (metrics.total_pct - s.expected_total_pct).abs() < 1e-4,
        "total_pct mismatch: expected {}, got {}",
        s.expected_total_pct,
        metrics.total_pct
    );

    for (idx, &expected) in s.expected_per_core.iter().enumerate() {
        let got = metrics.per_core[idx];
        assert!(
            (got - expected).abs() < 1e-4,
            "core {idx}: expected {expected}, got {got}"
        );
    }
    for (idx, &unused) in metrics.per_core.iter().enumerate().skip(32) {
        assert_eq!(unused, 0.0, "unused heatmap slot {idx} must stay 0.0");
    }

    // Utility > 100% must be preserved verbatim (never clamped to 100%).
    let util = metrics
        .utility_pct
        .expect("utility_pct should be populated");
    assert!(
        util > 100.0 && (util - s.expected_utility_pct).abs() < 1e-4,
        "utility_pct should preserve >100% value {}, got {}",
        s.expected_utility_pct,
        util
    );

    let freq = metrics.freq_ghz.expect("freq_ghz should be populated");
    assert!(
        (freq - s.expected_freq_ghz).abs() < 1e-4,
        "freq_ghz expected {}, got {}",
        s.expected_freq_ghz,
        freq
    );

    let base_freq = metrics
        .base_freq_ghz
        .expect("base_freq_ghz should be populated");
    assert!(
        (base_freq - s.expected_base_freq_ghz).abs() < 1e-4,
        "base_freq_ghz expected {}, got {}",
        s.expected_base_freq_ghz,
        base_freq
    );
}

#[test]
fn more_than_64_cores_clamps_core_count_and_aggregates_all() {
    let prev = vec![
        CoreTimes {
            idle: 1_000,
            kernel: 2_000,
            user: 1_000,
        };
        72
    ];
    let mut cur = Vec::with_capacity(72);
    for i in 0..72 {
        // First 64 cores at 25% busy; remaining 8 cores at 100% busy.
        if i < 64 {
            cur.push(CoreTimes {
                idle: 1_750,
                kernel: 2_800,
                user: 1_200,
            });
        } else {
            cur.push(CoreTimes {
                idle: 1_000,
                kernel: 2_500,
                user: 1_500,
            });
        }
    }

    let metrics =
        compute_cpu_metrics(&prev, &cur, None, None, None).expect("72-core metrics should compute");

    assert_eq!(metrics.core_count, 64);
    for &core_pct in &metrics.per_core {
        assert!((core_pct - 25.0).abs() < 1e-4);
    }
    // Exact aggregate across all 72 cores: (64 * 25 + 8 * 100) / 72 = 2400 / 72 = 33.3333...
    let expected_total = (64.0 * 25.0 + 8.0 * 100.0) / 72.0;
    assert!(
        (metrics.total_pct - expected_total).abs() < 1e-3,
        "expected {expected_total}, got {}",
        metrics.total_pct
    );
}

#[test]
fn live_collector_discards_first_frame_and_resets_baseline() {
    let mut pdh = PdhQuery::new().expect("PdhQuery::new should succeed on Windows");
    let mut collector = CpuCollector::new(&mut pdh);

    // Frame 1: must establish baseline and return Ok(None).
    pdh.collect().expect("initial pdh.collect");
    let first = collector
        .sample(&pdh)
        .expect("first CpuCollector::sample should not error");
    assert!(
        first.is_none(),
        "first frame must be discarded and return None"
    );

    thread::sleep(Duration::from_millis(60));

    // Frame 2: must produce valid metrics.
    pdh.collect().expect("second pdh.collect");
    let second = collector
        .sample(&pdh)
        .expect("second CpuCollector::sample should not error")
        .expect("second frame must return Some(CpuMetrics)");

    assert!(second.total_pct.is_finite());
    assert!((0.0..=100.0).contains(&second.total_pct));
    assert!(second.core_count > 0 && (second.core_count as usize) <= 64);
    for &v in second.per_core.iter().take(second.core_count as usize) {
        assert!(v.is_finite() && (0.0..=100.0).contains(&v));
    }
    if let Some(u) = second.utility_pct {
        assert!(u.is_finite() && u >= 0.0);
    }
    if let Some(f) = second.freq_ghz {
        assert!(f.is_finite() && f > 0.0);
    }
    if let Some(bf) = second.base_freq_ghz {
        assert!(bf.is_finite() && bf > 0.0);
    }

    // After reset_baseline(), the immediately following frame must be discarded again.
    collector.reset_baseline();
    pdh.collect().expect("post-reset first pdh.collect");
    let after_reset_first = collector
        .sample(&pdh)
        .expect("first sample after reset_baseline should not error");
    assert!(
        after_reset_first.is_none(),
        "first frame after reset_baseline() must return None"
    );

    thread::sleep(Duration::from_millis(60));

    pdh.collect().expect("post-reset second pdh.collect");
    let after_reset_second = collector
        .sample(&pdh)
        .expect("second sample after reset_baseline should not error")
        .expect("second frame after reset_baseline() must return Some(CpuMetrics)");
    assert!(after_reset_second.total_pct.is_finite());
    assert!((0.0..=100.0).contains(&after_reset_second.total_pct));
}
