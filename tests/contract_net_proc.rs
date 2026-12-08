use vigil::config::{NetConfig, ProcConfig, ProcSortBy};
use vigil::metrics::net::{compute_net_util_pct, NetCollector, RawNetInterface};
use vigil::metrics::proc::{
    build_proc_output, query_live_process_entries, ProcCollector, RawProcEntry, RawProcSample,
};
use vigil::util::qpc_now_secs;

const IF_TYPE_ETHERNET: u32 = 6;
const IF_TYPE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;

fn make_iface(
    luid: u64,
    if_index: u32,
    alias: &str,
    description: &str,
    tx_link_speed_bps: u64,
    in_octets: u64,
    out_octets: u64,
) -> RawNetInterface {
    RawNetInterface {
        luid,
        if_index,
        alias: alias.to_string(),
        description: description.to_string(),
        if_type: IF_TYPE_ETHERNET,
        is_tunnel: false,
        is_filter: false,
        oper_up: true,
        tx_link_speed_bps,
        rx_link_speed_bps: tx_link_speed_bps,
        in_octets,
        out_octets,
    }
}

#[test]
fn net_bits_to_bytes_conversion_and_bandwidth_override() {
    // 1 Gbps physical link = 1_000_000_000 bits/sec = 125_000_000 Bytes/sec.
    // 25_000_000 Bytes/sec rx should be exactly 20.0% utilization.
    let util_phys = compute_net_util_pct(25_000_000.0, 1_000_000.0, 1_000_000_000, 0)
        .expect("physical link speed should yield utilization");
    assert!(
        (util_phys - 20.0).abs() < 1e-4,
        "expected 20.0%, got {util_phys}"
    );

    // Override with 300 Mbps broadband cap = 37_500_000 Bytes/sec.
    // 18_750_000 Bytes/sec rx should be exactly 50.0% utilization (ignoring 1 Gbps link speed).
    let util_bw = compute_net_util_pct(18_750_000.0, 2_000_000.0, 1_000_000_000, 300)
        .expect("bandwidth_mbps override should yield utilization");
    assert!(
        (util_bw - 50.0).abs() < 1e-4,
        "expected 50.0%, got {util_bw}"
    );

    // Exceeding configured broadband cap clamps cleanly at 100.0%.
    let util_clamped = compute_net_util_pct(60_000_000.0, 0.0, 1_000_000_000, 300)
        .expect("clamped utilization should be Some");
    assert_eq!(util_clamped, 100.0);

    // Zero link speed and zero bandwidth cap yields None (UI hides %).
    assert_eq!(compute_net_util_pct(10_000.0, 0.0, 0, 0), None);
}

#[test]
fn net_collector_baseline_delta_wrap_filtering_and_selection() {
    let mut collector = NetCollector::new();
    let cfg_auto = NetConfig {
        interface: "auto".to_string(),
        bandwidth_mbps: 200, // 200 Mbps = 25_000_000 Bytes/sec
    };

    let mut loopback = make_iface(
        1,
        1,
        "Loopback",
        "Software Loopback",
        1_000_000_000,
        100,
        100,
    );
    loopback.if_type = IF_TYPE_LOOPBACK;

    let mut tunnel = make_iface(2, 2, "Clash", "Wintun Tunnel", 10_000_000_000, 1_000, 1_000);
    tunnel.if_type = IF_TYPE_TUNNEL;
    tunnel.is_tunnel = true;

    let hyperv = make_iface(
        3,
        3,
        "vEthernet (WSL)",
        "Hyper-V Virtual Ethernet Adapter",
        10_000_000_000,
        5_000,
        5_000,
    );
    let todesk = make_iface(
        4,
        4,
        "ToDesk",
        "ToDesk Virtual Adapter",
        1_000_000_000,
        0,
        0,
    );
    let bt = make_iface(
        5,
        5,
        "Bluetooth",
        "Bluetooth Device (Personal Area Network)",
        3_000_000,
        0,
        0,
    );
    let mut filter_row = make_iface(
        6,
        6,
        "Ethernet-WFP",
        "Realtek PCIe 2.5GbE - WFP Native MAC Layer LightWeight Filter",
        2_500_000_000,
        999_999,
        999_999,
    );
    filter_row.is_filter = true;

    let eth = make_iface(
        10,
        10,
        "Ethernet",
        "Realtek PCIe 2.5GbE Family Controller",
        2_500_000_000,
        100_000,
        50_000,
    );
    let wifi = make_iface(
        11,
        11,
        "Wi-Fi",
        "Intel Wi-Fi 6E AX210",
        1_200_000_000,
        200_000,
        100_000,
    );

    let frame1 = vec![
        loopback.clone(),
        tunnel.clone(),
        hyperv.clone(),
        todesk.clone(),
        bt.clone(),
        filter_row.clone(),
        eth.clone(),
        wifi.clone(),
    ];

    // First frame only establishes baseline.
    assert!(collector
        .sample_from_raw(&frame1, Some(10), &cfg_auto, 10.0)
        .is_none());

    // Second frame (+2.0s): Ethernet received +25_000_000 B (12_500_000 B/s = 50% of 200 Mbps)
    // and sent +5_000_000 B (2_500_000 B/s). Wi-Fi counter wrapped (cur < prev -> saturates to 0).
    let mut eth2 = eth.clone();
    eth2.in_octets += 25_000_000;
    eth2.out_octets += 5_000_000;

    let mut wifi2 = wifi.clone();
    wifi2.in_octets = 100; // counter reset/wrap
    wifi2.out_octets = 50;

    let mut tunnel2 = tunnel.clone();
    tunnel2.in_octets += 10_000_000;
    tunnel2.out_octets += 2_000_000;

    let frame2 = vec![
        loopback.clone(),
        tunnel2.clone(),
        hyperv.clone(),
        todesk.clone(),
        bt.clone(),
        filter_row.clone(),
        eth2.clone(),
        wifi2.clone(),
    ];

    let snap = collector
        .sample_from_raw(&frame2, Some(10), &cfg_auto, 12.0)
        .expect("second frame must produce NetMetrics");

    assert_eq!(snap.primary_name, "Ethernet");
    assert!((snap.rx_bps - 12_500_000.0).abs() < 1e-3);
    assert!((snap.tx_bps - 2_500_000.0).abs() < 1e-3);
    assert_eq!(snap.link_speed_bps, 2_500_000_000);
    assert!(
        (snap.util_pct.expect("util_pct") - 50.0).abs() < 1e-3,
        "expected 50.0% against 200 Mbps override, got {:?}",
        snap.util_pct
    );

    // Excluded interfaces (Loopback, Tunnel, Hyper-V/WSL, ToDesk, Bluetooth, Filter) must not appear.
    assert_eq!(snap.all_interfaces.len(), 2);
    let wifi_metrics = snap
        .all_interfaces
        .iter()
        .find(|i| i.name == "Wi-Fi")
        .expect("Wi-Fi should be present");
    assert_eq!(
        wifi_metrics.rx_bps, 0.0,
        "wrapped counter must saturate to 0"
    );
    assert_eq!(
        wifi_metrics.tx_bps, 0.0,
        "wrapped counter must saturate to 0"
    );

    // Third frame (+1.0s): Explicitly select the TUN interface (case-insensitive) — must bypass tunnel exclusion.
    let cfg_tun = NetConfig {
        interface: "clash".to_string(),
        bandwidth_mbps: 0,
    };
    let mut tunnel3 = tunnel2.clone();
    tunnel3.in_octets += 5_000_000;
    tunnel3.out_octets += 1_000_000;

    let frame3 = vec![
        loopback, tunnel3, hyperv, todesk, bt, filter_row, eth2, wifi2,
    ];
    let snap_tun = collector
        .sample_from_raw(&frame3, Some(10), &cfg_tun, 13.0)
        .expect("explicit tunnel selection should succeed");

    assert_eq!(snap_tun.primary_name, "Clash");
    assert!((snap_tun.rx_bps - 5_000_000.0).abs() < 1e-3);
    assert!((snap_tun.tx_bps - 1_000_000.0).abs() < 1e-3);

    // Baseline reset discards the next sample to avoid post-resume spikes.
    collector.reset_baseline();
    assert!(collector
        .sample_from_raw(&frame3, Some(10), &cfg_auto, 100.0)
        .is_none());
}

#[test]
fn proc_aggregation_merges_same_name_strips_exe_and_sums_all_processes() {
    let raw = vec![
        RawProcSample {
            pid: 101,
            create_time: 10,
            name: "Code.exe".to_string(),
            private_ws_bytes: 400,
            working_set_bytes: 600,
            private_commit_bytes: 500,
            cpu_pct: 4.5,
            access_limited: false,
        },
        RawProcSample {
            pid: 102,
            create_time: 11,
            name: "code.exe".to_string(),
            private_ws_bytes: 300,
            working_set_bytes: 450,
            private_commit_bytes: 350,
            cpu_pct: 3.0,
            access_limited: false,
        },
        RawProcSample {
            pid: 103,
            create_time: 12,
            name: "CODE.EXE".to_string(),
            private_ws_bytes: 200,
            working_set_bytes: 300,
            private_commit_bytes: 250,
            cpu_pct: 2.5,
            access_limited: false,
        },
        RawProcSample {
            pid: 201,
            create_time: 20,
            name: "chrome.exe".to_string(),
            private_ws_bytes: 500,
            working_set_bytes: 800,
            private_commit_bytes: 1_500,
            cpu_pct: 6.0,
            access_limited: false,
        },
        RawProcSample {
            pid: 301,
            create_time: 30,
            name: "MemCompression".to_string(),
            private_ws_bytes: 150,
            working_set_bytes: 150,
            private_commit_bytes: 150,
            cpu_pct: 0.5,
            access_limited: false,
        },
    ];

    let cfg = ProcConfig {
        count: 2,
        sort_by: ProcSortBy::PrivateWs,
        aggregate_by_name: true,
        strip_exe_suffix: true,
    };

    let out = build_proc_output(&raw, &cfg);

    // Top-N truncated to 2: Code (900) then chrome (500).
    assert_eq!(out.top.len(), 2);
    assert_eq!(out.top[0].name, "Code");
    assert_eq!(out.top[0].pid, None);
    assert_eq!(out.top[0].instance_count, 3);
    assert_eq!(out.top[0].private_ws_bytes, 900);
    assert_eq!(out.top[0].private_commit_bytes, 1_100);
    assert!((out.top[0].cpu_pct - 10.0).abs() < 1e-4);

    assert_eq!(out.top[1].name, "chrome");
    assert_eq!(out.top[1].pid, None);
    assert_eq!(out.top[1].instance_count, 1);
    assert_eq!(out.top[1].private_ws_bytes, 500);

    // Totals must include ALL processes (including MemCompression which was truncated from top).
    assert_eq!(out.private_ws_sum, 400 + 300 + 200 + 500 + 150);
    assert_eq!(out.working_set_sum, 600 + 450 + 300 + 800 + 150);
    assert_eq!(out.private_commit_sum, 500 + 350 + 250 + 1_500 + 150);

    // Switching sort_by to PrivateCommit should put chrome (1500) ahead of Code (1100).
    let cfg_commit = ProcConfig {
        sort_by: ProcSortBy::PrivateCommit,
        ..cfg
    };
    let out_commit = build_proc_output(&raw, &cfg_commit);
    assert_eq!(out_commit.top[0].name, "chrome");
    assert_eq!(out_commit.top[1].name, "Code");
}

#[test]
fn proc_single_pid_mode_and_keep_exe_suffix() {
    let raw = vec![
        RawProcSample {
            pid: 101,
            create_time: 10,
            name: "Code.exe".to_string(),
            private_ws_bytes: 400,
            working_set_bytes: 500,
            private_commit_bytes: 600,
            cpu_pct: 5.0,
            access_limited: false,
        },
        RawProcSample {
            pid: 102,
            create_time: 11,
            name: "Code.exe".to_string(),
            private_ws_bytes: 700,
            working_set_bytes: 800,
            private_commit_bytes: 900,
            cpu_pct: 2.0,
            access_limited: false,
        },
    ];

    let cfg = ProcConfig {
        count: 5,
        sort_by: ProcSortBy::PrivateWs,
        aggregate_by_name: false,
        strip_exe_suffix: false,
    };

    let out = build_proc_output(&raw, &cfg);
    assert_eq!(out.top.len(), 2);
    assert_eq!(out.top[0].name, "Code.exe");
    assert_eq!(out.top[0].pid, Some(102));
    assert_eq!(out.top[0].instance_count, 1);
    assert_eq!(out.top[0].private_ws_bytes, 700);

    assert_eq!(out.top[1].name, "Code.exe");
    assert_eq!(out.top[1].pid, Some(101));
    assert_eq!(out.top[1].instance_count, 1);
    assert_eq!(out.top[1].private_ws_bytes, 400);
}

#[test]
fn proc_pid_reuse_does_not_produce_false_cpu_spike_and_prunes_exited() {
    let mut collector = ProcCollector::new(4);
    let cfg = ProcConfig {
        count: 10,
        sort_by: ProcSortBy::PrivateWs,
        aggregate_by_name: false,
        strip_exe_suffix: true,
    };

    // Frame 1 (t = 10.0s): baseline established, PID 0 (Idle) must be skipped.
    let frame1 = vec![
        RawProcEntry {
            pid: 0,
            create_time: 0,
            name: "System Idle Process".to_string(),
            cpu_time_100ns: 900_000_000,
            private_ws_bytes: 0,
            working_set_bytes: 0,
            private_commit_bytes: 0,
            access_limited: false,
        },
        RawProcEntry {
            pid: 4242,
            create_time: 1_000,
            name: "worker.exe".to_string(),
            cpu_time_100ns: 5_000_000, // 0.5s cumulative
            private_ws_bytes: 100_000,
            working_set_bytes: 120_000,
            private_commit_bytes: 150_000,
            access_limited: false,
        },
        RawProcEntry {
            pid: 9999,
            create_time: 1_001,
            name: "ephemeral.exe".to_string(),
            cpu_time_100ns: 1_000_000,
            private_ws_bytes: 50_000,
            working_set_bytes: 60_000,
            private_commit_bytes: 70_000,
            access_limited: false,
        },
    ];

    let out1 = collector.sample_from_entries(&frame1, &cfg, 10.0);
    assert_eq!(out1.top.len(), 2, "PID 0 Idle must be excluded");
    assert_eq!(out1.top[0].cpu_pct, 0.0, "first frame CPU must be 0.0");
    assert_eq!(collector.tracked_baseline_count(), 2);

    // Frame 2 (t = 11.0s, dt = 1.0s): PID 4242 consumed +10_000_000 (1.0s CPU on 4 cores = 25.0%).
    // PID 9999 exited and must be pruned from tracked baselines.
    let frame2 = vec![RawProcEntry {
        pid: 4242,
        create_time: 1_000,
        name: "worker.exe".to_string(),
        cpu_time_100ns: 15_000_000,
        private_ws_bytes: 100_000,
        working_set_bytes: 120_000,
        private_commit_bytes: 150_000,
        access_limited: false,
    }];
    let out2 = collector.sample_from_entries(&frame2, &cfg, 11.0);
    assert_eq!(out2.top.len(), 1);
    assert!(
        (out2.top[0].cpu_pct - 25.0).abs() < 1e-4,
        "expected 25.0% CPU, got {}",
        out2.top[0].cpu_pct
    );
    assert_eq!(
        collector.tracked_baseline_count(),
        1,
        "exited PID 9999 must be pruned"
    );

    // Frame 3 (t = 12.0s, dt = 1.0s): PID 4242 was RECYCLED by OS with a new create_time = 2_000
    // and much higher cumulative CPU time. Must NOT produce a false CPU spike (expected 0.0%).
    let frame3 = vec![RawProcEntry {
        pid: 4242,
        create_time: 2_000,
        name: "reused.exe".to_string(),
        cpu_time_100ns: 90_000_000,
        private_ws_bytes: 100_000,
        working_set_bytes: 120_000,
        private_commit_bytes: 150_000,
        access_limited: false,
    }];
    let out3 = collector.sample_from_entries(&frame3, &cfg, 12.0);
    assert_eq!(out3.top[0].name, "reused");
    assert_eq!(
        out3.top[0].cpu_pct, 0.0,
        "reused PID with changed create_time must not spike"
    );

    // Frame 4 (t = 13.0s, dt = 1.0s): Same recycled process adds +4_000_000 (0.4s / 4 cores = 10.0%).
    let frame4 = vec![RawProcEntry {
        pid: 4242,
        create_time: 2_000,
        name: "reused.exe".to_string(),
        cpu_time_100ns: 94_000_000,
        private_ws_bytes: 100_000,
        working_set_bytes: 120_000,
        private_commit_bytes: 150_000,
        access_limited: false,
    }];
    let out4 = collector.sample_from_entries(&frame4, &cfg, 13.0);
    assert!(
        (out4.top[0].cpu_pct - 10.0).abs() < 1e-4,
        "expected 10.0% CPU on next tick, got {}",
        out4.top[0].cpu_pct
    );

    // Reset baseline clears state so next frame reports 0.0% CPU.
    collector.reset_baseline();
    let out5 = collector.sample_from_entries(&frame4, &cfg, 14.0);
    assert_eq!(out5.top[0].cpu_pct, 0.0);
}

#[test]
fn live_nt_query_reads_system_memcompression_and_self_without_admin() {
    let entries = query_live_process_entries().expect("NtQuerySystemInformation must succeed");
    let my_pid = std::process::id();

    let has_system = entries
        .iter()
        .any(|e| e.pid == 4 && e.name.eq_ignore_ascii_case("System"));
    let mem_compression = entries.iter().find(|e| {
        e.name.eq_ignore_ascii_case("MemCompression")
            || e.name.eq_ignore_ascii_case("Memory Compression")
    });
    let self_entry = entries.iter().find(|e| e.pid == my_pid);

    assert!(has_system, "expected PID 4 'System' in live process table");
    let mc = mem_compression
        .expect("expected 'MemCompression' / 'Memory Compression' in live process table without admin privileges");
    assert!(
        mc.working_set_bytes > 0,
        "Memory Compression should have > 0 working set"
    );
    let me = self_entry.expect("current test process must be visible");
    assert!(me.private_ws_bytes > 0);
    assert!(me.working_set_bytes >= me.private_ws_bytes);

    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let mut collector = ProcCollector::new(cores);
    let cfg = ProcConfig::default();

    let t1 = qpc_now_secs();
    let scan1 = collector
        .sample(&cfg, t1)
        .expect("live ProcCollector first sample should succeed");
    assert!(!scan1.top.is_empty());
    assert!(scan1.top.len() <= cfg.count);
    assert!(
        scan1.private_ws_sum > 0,
        "private_ws_sum must be > 0, got {}",
        scan1.private_ws_sum
    );
    assert!(
        scan1.working_set_sum >= scan1.private_ws_sum,
        "working_set_sum ({}) must be >= private_ws_sum ({})",
        scan1.working_set_sum,
        scan1.private_ws_sum
    );
    assert!(
        scan1.private_commit_sum > 0,
        "private_commit_sum must be > 0"
    );

    // Second live sample after a short pause confirms CPU delta path runs cleanly without NaN.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let t2 = qpc_now_secs();
    let scan2 = collector
        .sample(&cfg, t2)
        .expect("live ProcCollector second sample should succeed");
    for row in &scan2.top {
        assert!(row.cpu_pct.is_finite() && (0.0..=100.0).contains(&row.cpu_pct));
    }
}

#[test]
fn live_net_collector_smoke_test() {
    let mut collector = NetCollector::new();
    let cfg = NetConfig::default();

    let t1 = qpc_now_secs();
    let first = collector
        .sample(&cfg, t1)
        .expect("first NetCollector::sample must succeed");
    assert!(first.is_none(), "first frame must return Ok(None)");

    std::thread::sleep(std::time::Duration::from_millis(50));
    let t2 = qpc_now_secs();
    let second = collector
        .sample(&cfg, t2)
        .expect("second NetCollector::sample must succeed")
        .expect("second frame must return Some(NetMetrics)");

    assert!(second.rx_bps.is_finite() && second.rx_bps >= 0.0);
    assert!(second.tx_bps.is_finite() && second.tx_bps >= 0.0);
    if let Some(util) = second.util_pct {
        assert!(util.is_finite() && (0.0..=100.0).contains(&util));
    }
}
