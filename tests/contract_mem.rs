use serde::Deserialize;
use vigil::metrics::mem::{compute_mem_metrics, MemCollector};

const FIXTURE_JSON: &str = include_str!("fixtures/cpu_mem.json");
const MIB: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct FixtureRoot {
    mem: MemFixtures,
}

#[derive(Deserialize)]
struct MemFixtures {
    measured_four_tier: MeasuredFourTier,
    edge_cases: Vec<MemEdgeCase>,
}

#[derive(Deserialize)]
struct MeasuredFourTier {
    page_size: usize,
    total_phys: u64,
    avail_phys: u64,
    commit_total_pages: usize,
    commit_limit_pages: usize,
    ull_total_page_file_trap: u64,
    expected_phys_used_mib: u64,
    expected_phys_total_mib: u64,
    expected_avail_mib: u64,
    expected_commit_mib: u64,
    expected_commit_limit_mib: u64,
    reference_private_ws_sum_mib: u64,
    reference_working_set_sum_mib: u64,
    reference_private_commit_sum_mib: u64,
}

#[derive(Deserialize)]
struct MemEdgeCase {
    name: String,
    total_phys: u64,
    avail_phys: u64,
    commit_total_pages: usize,
    commit_limit_pages: usize,
    page_size: usize,
    expected_phys_used: u64,
    expected_commit: u64,
    expected_commit_limit: u64,
}

fn load_fixture() -> MemFixtures {
    let root: FixtureRoot =
        serde_json::from_str(FIXTURE_JSON).expect("tests/fixtures/cpu_mem.json must be valid JSON");
    root.mem
}

#[test]
fn four_tier_memory_contract_matches_measured_fixture() {
    let fx = load_fixture();
    let m = &fx.measured_four_tier;

    let mut metrics = compute_mem_metrics(
        m.total_phys,
        m.avail_phys,
        m.commit_total_pages,
        m.commit_limit_pages,
        m.page_size,
    );

    assert_eq!(metrics.phys_used, m.expected_phys_used_mib * MIB);
    assert_eq!(metrics.phys_total, m.expected_phys_total_mib * MIB);
    assert_eq!(metrics.avail, m.expected_avail_mib * MIB);
    assert_eq!(metrics.phys_used + metrics.avail, metrics.phys_total);

    // Commit and commit limit must be derived from GetPerformanceInfo pages * PageSize,
    // never from MEMORYSTATUSEX.ullTotalPageFile.
    assert_eq!(metrics.commit, m.expected_commit_mib * MIB);
    assert_eq!(metrics.commit_limit, m.expected_commit_limit_mib * MIB);
    assert_ne!(metrics.commit_limit, m.ull_total_page_file_trap);

    // Process sums default to 0 until backfilled by sampler from ProcCollector.
    assert_eq!(metrics.private_ws_sum, 0);
    assert_eq!(metrics.working_set_sum, 0);
    assert_eq!(metrics.private_commit_sum, 0);

    // Simulate sampler backfilling the process tiers from the same measurement instant
    // (18,523 phys_used / 20,476 working_set_sum / 21,196 private_commit_sum / 29,129 commit / 38,615 commit_limit MiB).
    metrics.private_ws_sum = m.reference_private_ws_sum_mib * MIB;
    metrics.working_set_sum = m.reference_working_set_sum_mib * MIB;
    metrics.private_commit_sum = m.reference_private_commit_sum_mib * MIB;

    assert_eq!(metrics.phys_used / MIB, 18_523);
    assert_eq!(metrics.commit / MIB, 29_129);
    assert_eq!(metrics.commit_limit / MIB, 38_615);

    assert!(metrics.private_ws_sum < metrics.phys_used);
    assert!(metrics.phys_used < metrics.working_set_sum);
    assert!(metrics.working_set_sum < metrics.private_commit_sum);
    assert!(metrics.private_commit_sum < metrics.commit);
    assert!(metrics.commit < metrics.commit_limit);
}

#[test]
fn memory_edge_cases_saturate_safely() {
    let fx = load_fixture();
    assert!(!fx.edge_cases.is_empty());

    for case in &fx.edge_cases {
        let got = compute_mem_metrics(
            case.total_phys,
            case.avail_phys,
            case.commit_total_pages,
            case.commit_limit_pages,
            case.page_size,
        );
        assert_eq!(
            got.phys_used, case.expected_phys_used,
            "case '{}' phys_used mismatch",
            case.name
        );
        assert_eq!(
            got.commit, case.expected_commit,
            "case '{}' commit mismatch",
            case.name
        );
        assert_eq!(
            got.commit_limit, case.expected_commit_limit,
            "case '{}' commit_limit mismatch",
            case.name
        );
    }

    // Overflow protection when multiplying huge page counts by page_size.
    let saturated = compute_mem_metrics(1024, 512, usize::MAX, usize::MAX, 4096);
    assert_eq!(saturated.phys_used, 512);
    assert_eq!(saturated.commit, u64::MAX);
    assert_eq!(saturated.commit_limit, u64::MAX);
}

#[test]
fn live_mem_collector_reads_os_physical_and_commit_metrics() {
    let collector = MemCollector::new();
    let metrics = collector
        .sample()
        .expect("MemCollector::sample should succeed on Windows");

    assert!(metrics.phys_total > 0, "phys_total must be > 0");
    assert!(
        metrics.phys_used <= metrics.phys_total,
        "phys_used ({}) must not exceed phys_total ({})",
        metrics.phys_used,
        metrics.phys_total
    );
    assert_eq!(
        metrics.phys_used,
        metrics.phys_total.saturating_sub(metrics.avail)
    );
    assert!(metrics.commit > 0, "system commit must be > 0");
    assert!(
        metrics.commit_limit >= metrics.commit,
        "commit_limit ({}) should be >= commit ({})",
        metrics.commit_limit,
        metrics.commit
    );
    assert_eq!(metrics.private_ws_sum, 0);
    assert_eq!(metrics.working_set_sum, 0);
    assert_eq!(metrics.private_commit_sum, 0);
}
