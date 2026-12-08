use vigil::config::{AlertsConfig, LayoutPreset, ThemeConfig};
use vigil::metrics::{mock_frame, Snapshot, TempMetrics};
use vigil::ui::format::{
    format_bytes_compact, format_gb_pair, format_rate_compact, format_rate_split, format_uptime,
    normalize_sparkline, AlertTracker, DEFAULT_RATE_MIN_FLOOR_BPS,
};
use vigil::ui::layout::{
    compute_layout, divider_y_range, hit_test, StripLayout, DIVIDER_BOTTOM_Y, DIVIDER_TOP_Y,
    ROW_L1_LABEL_Y, ROW_L2_VALUE_Y, ROW_L3_BAR_BOTTOM_Y, ROW_L3_BAR_TOP_Y, ROW_L4_SPARK_BOTTOM_Y,
    ROW_L4_SPARK_TOP_Y, ROW_L5_SUB_Y,
};
use vigil::ui::theme::{resolve_theme, Rgba, ThemeTokens};
use vigil::ui::{AlertLevel, BlockKind, YAxisScale};

const SEVEN_BLOCKS: [BlockKind; 7] = [
    BlockKind::Clock,
    BlockKind::Cpu,
    BlockKind::Mem,
    BlockKind::Gpu,
    BlockKind::Net,
    BlockKind::Disk,
    BlockKind::Proc,
];

const EIGHT_BLOCKS: [BlockKind; 8] = [
    BlockKind::Clock,
    BlockKind::Cpu,
    BlockKind::Mem,
    BlockKind::Gpu,
    BlockKind::Net,
    BlockKind::Disk,
    BlockKind::Temp,
    BlockKind::Proc,
];

fn assert_layout_invariants(layout: &StripLayout) {
    assert!(!layout.slots.is_empty(), "expected non-empty slots");
    for (idx, slot) in layout.slots.iter().enumerate() {
        assert!(slot.rect.w >= 0.0, "slot {idx} has negative width");
        assert!(slot.rect.h >= 0.0, "slot {idx} has negative height");
        assert!(slot.rect.x >= 0.0, "slot {idx} starts left of 0");
        assert!(slot.rect.y >= 0.0, "slot {idx} starts above 0");
        assert!(
            slot.rect.right() <= layout.width + 1e-4,
            "slot {idx} right {} exceeds width {}",
            slot.rect.right(),
            layout.width
        );
        assert!(
            slot.rect.bottom() <= layout.height + 1e-4,
            "slot {idx} bottom {} exceeds height {}",
            slot.rect.bottom(),
            layout.height
        );
        if idx > 0 {
            let prev = layout.slots[idx - 1];
            assert!(
                slot.rect.x >= prev.rect.right(),
                "slot {idx} ({}) overlaps previous slot right ({})",
                slot.rect.x,
                prev.rect.right()
            );
            if let Some(div_x) = slot.divider_x {
                assert!(
                    div_x >= prev.rect.right() && div_x <= slot.rect.x,
                    "divider {div_x} is outside gap [{}, {}]",
                    prev.rect.right(),
                    slot.rect.x
                );
            }
        } else {
            assert_eq!(slot.divider_x, None, "first slot should not have a divider");
        }
    }
}

#[test]
fn full_layout_1440x200_seven_blocks_exact_pixels() {
    let layout = compute_layout(1440.0, 200.0, LayoutPreset::Full, &SEVEN_BLOCKS);
    assert_layout_invariants(&layout);
    assert_eq!(layout.slots.len(), 7);

    let expected: [(BlockKind, f32, f32, Option<f32>); 7] = [
        (BlockKind::Clock, 24.0, 160.0, None),
        (BlockKind::Cpu, 196.0, 140.0, Some(190.0)),
        (BlockKind::Mem, 348.0, 140.0, Some(342.0)),
        (BlockKind::Gpu, 500.0, 140.0, Some(494.0)),
        (BlockKind::Net, 652.0, 140.0, Some(646.0)),
        (BlockKind::Disk, 804.0, 140.0, Some(798.0)),
        (BlockKind::Proc, 956.0, 460.0, Some(950.0)),
    ];

    for (slot, &(kind, x, w, div_x)) in layout.slots.iter().zip(expected.iter()) {
        assert_eq!(slot.kind, kind);
        assert_eq!(slot.rect.x, x);
        assert_eq!(slot.rect.y, 16.0);
        assert_eq!(slot.rect.w, w);
        assert_eq!(slot.rect.h, 168.0);
        assert_eq!(slot.divider_x, div_x);
    }

    assert_eq!(layout.slots.last().unwrap().rect.right(), 1416.0);
    assert_eq!(divider_y_range(200.0), (24.0, 176.0));
}

#[test]
fn full_layout_1440x200_eight_blocks_exact_pixels() {
    let layout = compute_layout(1440.0, 200.0, LayoutPreset::Full, &EIGHT_BLOCKS);
    assert_layout_invariants(&layout);
    assert_eq!(layout.slots.len(), 8);

    let expected: [(BlockKind, f32, f32, Option<f32>); 8] = [
        (BlockKind::Clock, 24.0, 160.0, None),
        (BlockKind::Cpu, 196.0, 124.0, Some(190.0)),
        (BlockKind::Mem, 332.0, 124.0, Some(326.0)),
        (BlockKind::Gpu, 468.0, 124.0, Some(462.0)),
        (BlockKind::Net, 604.0, 124.0, Some(598.0)),
        (BlockKind::Disk, 740.0, 124.0, Some(734.0)),
        (BlockKind::Temp, 876.0, 112.0, Some(870.0)),
        (BlockKind::Proc, 1000.0, 416.0, Some(994.0)),
    ];

    for (slot, &(kind, x, w, div_x)) in layout.slots.iter().zip(expected.iter()) {
        assert_eq!(slot.kind, kind);
        assert_eq!(slot.rect.x, x);
        assert_eq!(slot.rect.y, 16.0);
        assert_eq!(slot.rect.w, w);
        assert_eq!(slot.rect.h, 168.0);
        assert_eq!(slot.divider_x, div_x);
    }

    assert_eq!(layout.slots.last().unwrap().rect.right(), 1416.0);
}

#[test]
fn layouts_across_resolutions_and_hidden_blocks_have_no_overlap_or_negative_width() {
    let no_gpu = [
        BlockKind::Clock,
        BlockKind::Cpu,
        BlockKind::Mem,
        BlockKind::Net,
        BlockKind::Disk,
        BlockKind::Proc,
    ];

    for &(w, h) in &[(1080.0, 200.0), (1440.0, 200.0), (2160.0, 260.0)] {
        for preset in [
            LayoutPreset::Full,
            LayoutPreset::Minimal,
            LayoutPreset::Stream,
        ] {
            for blocks in [&SEVEN_BLOCKS[..], &EIGHT_BLOCKS[..], &no_gpu[..]] {
                let layout = compute_layout(w, h, preset, blocks);
                assert_layout_invariants(&layout);
                for slot in &layout.slots {
                    assert!(
                        slot.rect.w > 0.0,
                        "expected positive width at {w}x{h} {preset:?}"
                    );
                    assert_eq!(slot.rect.x.fract(), 0.0, "x must snap to integer pixels");
                    assert_eq!(slot.rect.w.fract(), 0.0, "w must snap to integer pixels");
                }
            }
        }
    }
}

#[test]
fn minimal_and_stream_preset_geometry_matches_spec() {
    // Minimal at 1440x200: CLOCK 196 | CPU 262 | MEM 262 | GPU 262 | PROC 338
    let minimal = compute_layout(1440.0, 200.0, LayoutPreset::Minimal, &SEVEN_BLOCKS);
    assert_layout_invariants(&minimal);
    let expected_min = [
        (BlockKind::Clock, 28.0, 196.0),
        (BlockKind::Cpu, 240.0, 262.0),
        (BlockKind::Mem, 518.0, 262.0),
        (BlockKind::Gpu, 796.0, 262.0),
        (BlockKind::Proc, 1074.0, 338.0),
    ];
    assert_eq!(minimal.slots.len(), expected_min.len());
    for (slot, &(kind, x, w)) in minimal.slots.iter().zip(expected_min.iter()) {
        assert_eq!(slot.kind, kind);
        assert_eq!(slot.rect.x, x);
        assert_eq!(slot.rect.y, 20.0);
        assert_eq!(slot.rect.w, w);
        assert_eq!(slot.rect.h, 160.0);
    }

    // Stream at 1440x200: metrics in order + right-aligned CLOCK
    let stream = compute_layout(1440.0, 200.0, LayoutPreset::Stream, &SEVEN_BLOCKS);
    assert_layout_invariants(&stream);
    let kinds: Vec<BlockKind> = stream.slots.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        vec![
            BlockKind::Cpu,
            BlockKind::Mem,
            BlockKind::Gpu,
            BlockKind::Net,
            BlockKind::Disk,
            BlockKind::Clock,
        ]
    );
    let clock_slot = stream.slots.last().unwrap();
    assert_eq!(clock_slot.kind, BlockKind::Clock);
    assert_eq!(clock_slot.rect.right(), 1440.0 - 28.0);
    assert_eq!(clock_slot.divider_x, None);
}

#[test]
fn vertical_row_baseline_constants_match_spec() {
    assert_eq!(ROW_L1_LABEL_Y, 18.0);
    assert_eq!(ROW_L2_VALUE_Y, 34.0);
    assert_eq!(ROW_L3_BAR_TOP_Y, 92.0);
    assert_eq!(ROW_L3_BAR_BOTTOM_Y, 96.0);
    assert_eq!(ROW_L4_SPARK_TOP_Y, 102.0);
    assert_eq!(ROW_L4_SPARK_BOTTOM_Y, 142.0);
    assert_eq!(ROW_L5_SUB_Y, 152.0);
    assert_eq!(DIVIDER_TOP_Y, 24.0);
    assert_eq!(DIVIDER_BOTTOM_Y, 176.0);
}

#[test]
fn hit_test_boundaries_and_gaps() {
    let layout = compute_layout(1440.0, 200.0, LayoutPreset::Full, &SEVEN_BLOCKS);

    // Top-left inclusive & bottom-right just inside CLOCK (24..184, 16..184)
    assert_eq!(hit_test(&layout, 24.0, 16.0), Some(BlockKind::Clock));
    assert_eq!(hit_test(&layout, 183.9, 183.9), Some(BlockKind::Clock));

    // Exclusive right/bottom edges return None
    assert_eq!(hit_test(&layout, 184.0, 100.0), None);
    assert_eq!(hit_test(&layout, 100.0, 184.0), None);

    // Outer margins return None
    assert_eq!(hit_test(&layout, 0.0, 100.0), None);
    assert_eq!(hit_test(&layout, 23.9, 100.0), None);
    assert_eq!(hit_test(&layout, 100.0, 15.9), None);
    assert_eq!(hit_test(&layout, 1416.0, 100.0), None);
    assert_eq!(hit_test(&layout, 1439.0, 100.0), None);

    // Every inter-block divider midpoint lies in the gap and returns None
    for slot in &layout.slots {
        if let Some(div_x) = slot.divider_x {
            assert_eq!(hit_test(&layout, div_x, 100.0), None);
        }
        // Center of each slot hits its own BlockKind
        let cx = slot.rect.x + slot.rect.w * 0.5;
        let cy = slot.rect.y + slot.rect.h * 0.5;
        assert_eq!(hit_test(&layout, cx, cy), Some(slot.kind));
    }

    assert_eq!(hit_test(&layout, f32::NAN, 100.0), None);
}

#[test]
fn format_rate_split_always_keeps_number_within_four_chars() {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let cases: [(f64, &str, &str); 9] = [
        (0.0, "0.0", "KB/s"),
        (512.0, "0.5", "KB/s"),
        (99.9 * KIB, "99.9", "KB/s"),
        (999.0 * KIB, "999", "KB/s"),
        (1.0 * MIB, "1.0", "MB/s"),
        (12.4 * MIB, "12.4", "MB/s"),
        (128.4 * MIB, "128", "MB/s"),
        (1.2 * GIB, "1.2", "GB/s"),
        (128.7 * GIB, "129", "GB/s"),
    ];

    for (bps, exp_num, exp_unit) in cases {
        let (num, unit) = format_rate_split(bps);
        assert!(
            num.len() <= 4,
            "rate {bps} formatted as `{num}` ({unit}), exceeding 4 chars"
        );
        assert_eq!((num.as_str(), unit), (exp_num, exp_unit));
    }

    // Stress sweep across orders of magnitude and rounding boundaries
    for exp in 0..42u32 {
        let base = 2f64.powi(exp as i32);
        for &mult in &[0.99, 0.9995, 1.0, 1.0005, 99.94 / 100.0, 99.96 / 100.0] {
            let (num, _unit) = format_rate_split(base * mult);
            assert!(
                num.len() <= 4,
                "rate {} formatted as `{num}` (> 4 chars)",
                base * mult
            );
        }
    }

    assert_eq!(format_rate_split(f64::NAN), ("--".to_string(), "KB/s"));
    assert_eq!(format_rate_compact(12.4 * MIB), "12.4MB/s");
    assert_eq!(format_rate_compact(128.5 * MIB), "128.5MB/s");
}

#[test]
fn capacity_and_uptime_formatting_matches_mockup() {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;

    assert_eq!(format_bytes_compact((3.2 * GIB as f64) as u64), "3.2GB");
    assert_eq!(format_bytes_compact((1.8 * GIB as f64) as u64), "1.8GB");
    assert_eq!(format_bytes_compact(980 * MIB), "980MB");
    assert_eq!(format_bytes_compact(412 * MIB), "412MB");
    assert_eq!(format_bytes_compact(512 * 1024), "512KB");
    assert_eq!(format_bytes_compact(512), "512B");

    assert_eq!(
        format_gb_pair((18.5 * GIB as f64) as u64, 32 * GIB),
        "18.5/32GB"
    );
    assert_eq!(
        format_gb_pair((8.4 * GIB as f64) as u64, 16 * GIB),
        "8.4/16GB"
    );
    assert_eq!(
        format_gb_pair((29.1 * GIB as f64) as u64, (38.6 * GIB as f64) as u64),
        "29.1/38.6GB"
    );

    assert_eq!(format_uptime(3 * 86_400 + 4 * 3_600), "UP 3d 04h");
    assert_eq!(format_uptime(4 * 3_600 + 5 * 60), "UP 4h 05m");
    assert_eq!(format_uptime(12 * 60), "UP 12m");
}

#[test]
fn sparkline_three_y_axis_scales_behave_correctly() {
    // 1) FixedPct: 56% -> 58% must stay around 0.56..0.58, NOT stretch to 0.0..1.0
    let pct = normalize_sparkline(&[56.0, 57.0, 58.0], YAxisScale::FixedPct);
    assert!((pct[0] - 0.56).abs() < 1e-6);
    assert!((pct[1] - 0.57).abs() < 1e-6);
    assert!((pct[2] - 0.58).abs() < 1e-6);

    // 2) FixedTemp: 30..100 C
    let temp = normalize_sparkline(&[20.0, 30.0, 65.0, 100.0, 120.0], YAxisScale::FixedTemp);
    assert_eq!(temp[0], 0.0);
    assert_eq!(temp[1], 0.0);
    assert!((temp[2] - 0.5).abs() < 1e-6);
    assert_eq!(temp[3], 1.0);
    assert_eq!(temp[4], 1.0);

    // 3) DynamicRate(1MB/s): 10 KB/s must NOT fill the chart
    let low_rate = normalize_sparkline(
        &[10_240.0, 10_240.0],
        YAxisScale::DynamicRate {
            min_floor: DEFAULT_RATE_MIN_FLOOR_BPS,
        },
    );
    assert!(
        low_rate[0] < 0.02,
        "10 KB/s should stay near bottom, got {}",
        low_rate[0]
    );
    assert!((low_rate[0] - (10_240.0 / 1_048_576.0)).abs() < 1e-6);

    // DynamicRate above floor: 10 MB/s peak -> ceiling = 12 MB/s -> normalized peak = 1/1.2 (~0.8333)
    let high_rate = normalize_sparkline(
        &[2_000_000.0, 10_000_000.0],
        YAxisScale::DynamicRate {
            min_floor: DEFAULT_RATE_MIN_FLOOR_BPS,
        },
    );
    assert!((high_rate[0] - (2.0 / 12.0)).abs() < 1e-6);
    assert!((high_rate[1] - (10.0 / 12.0)).abs() < 1e-6);
}

#[test]
fn alert_tracker_disk_sustain_thresholds_and_stale() {
    let alerts_cfg = AlertsConfig::default();
    let mut tracker = AlertTracker::new();

    // Verify mock_frame thresholds (GPU 97% -> Danger; CPU 42.7% / MEM 58% -> Normal)
    let mock = mock_frame();
    let res = tracker.update(&mock.snap, mock.snap.ts_qpc_secs, &alerts_cfg);
    assert_eq!(res.cpu, AlertLevel::Normal);
    assert_eq!(res.mem, AlertLevel::Normal);
    assert_eq!(res.gpu, AlertLevel::Danger);
    assert_eq!(res.disk, AlertLevel::Normal);
    assert!(res.any_danger());
    assert!(!tracker.is_stale());

    // Disk busy > 90%: 0s / 1s / 2s -> Normal, 3s -> Warn, then drops -> Normal
    tracker.reset();
    let mut snap = Snapshot {
        seq: 1,
        ts_qpc_secs: 10.0,
        ..Snapshot::default()
    };
    snap.disk.busy_pct = 95.0;

    let a0 = tracker.update(&snap, 10.0, &alerts_cfg);
    assert_eq!(a0.disk, AlertLevel::Normal);

    snap.seq = 2;
    snap.ts_qpc_secs = 11.0;
    assert_eq!(
        tracker.update(&snap, 11.0, &alerts_cfg).disk,
        AlertLevel::Normal
    );

    snap.seq = 3;
    snap.ts_qpc_secs = 12.0;
    assert_eq!(
        tracker.update(&snap, 12.0, &alerts_cfg).disk,
        AlertLevel::Normal
    );

    snap.seq = 4;
    snap.ts_qpc_secs = 13.0;
    assert_eq!(
        tracker.update(&snap, 13.0, &alerts_cfg).disk,
        AlertLevel::Warn
    );

    // Recovery resets immediately
    snap.seq = 5;
    snap.ts_qpc_secs = 14.0;
    snap.disk.busy_pct = 50.0;
    assert_eq!(
        tracker.update(&snap, 14.0, &alerts_cfg).disk,
        AlertLevel::Normal
    );

    // Temp thresholds
    snap.seq = 6;
    snap.ts_qpc_secs = 15.0;
    snap.temp = Some(TempMetrics {
        cpu_pkg_c: Some(85.0),
        gpu_c: None,
        fan_rpm: None,
        source: "lhm".to_string(),
    });
    assert_eq!(
        tracker.update(&snap, 15.0, &alerts_cfg).temp,
        AlertLevel::Warn
    );

    snap.seq = 7;
    snap.ts_qpc_secs = 16.0;
    snap.temp.as_mut().unwrap().cpu_pkg_c = Some(95.0);
    assert_eq!(
        tracker.update(&snap, 16.0, &alerts_cfg).temp,
        AlertLevel::Danger
    );

    // Stale tracking: <= 15s unchanged is fresh; > 15s unchanged becomes Stale
    assert!(!tracker.update(&snap, 31.0, &alerts_cfg).is_stale());
    let stale_alerts = tracker.update(&snap, 31.1, &alerts_cfg);
    assert!(stale_alerts.is_stale());
    assert!(tracker.is_stale());
    assert_eq!(tracker.level(BlockKind::Cpu), AlertLevel::Stale);
    assert_eq!(tracker.level(BlockKind::Disk), AlertLevel::Stale);
}

#[test]
fn theme_tokens_presets_override_and_night_wcag_aa() {
    assert_eq!(
        Rgba::from_hex("#22D3EE"),
        Some(Rgba(0x22, 0xD3, 0xEE, 0xFF))
    );
    assert_eq!(
        Rgba::from_hex("ff5a3c80"),
        Some(Rgba(0xFF, 0x5A, 0x3C, 0x80))
    );
    assert_eq!(Rgba::from_hex("#XYZ"), None);

    let default_pi = resolve_theme(&ThemeConfig::default(), false);
    assert_eq!(default_pi, ThemeTokens::pi_light());
    assert!(default_pi.is_light);
    assert_eq!(default_pi.bg_base, Rgba::from_hex("#EBE7E4").unwrap());
    assert_eq!(default_pi.bg_raise, Rgba::from_hex("#F4F2F0").unwrap());
    assert_eq!(default_pi.text_primary, Rgba::from_hex("#252F3D").unwrap());
    assert_eq!(default_pi.accent, Rgba::from_hex("#4B607C").unwrap());

    let pi_dark = resolve_theme(
        &ThemeConfig {
            name: "pi-dark".to_string(),
            ..ThemeConfig::default()
        },
        false,
    );
    assert_eq!(pi_dark, ThemeTokens::pi_dark());
    assert!(!pi_dark.is_light);
    assert_eq!(pi_dark.bg_base, Rgba::from_hex("#161D27").unwrap());
    assert_eq!(pi_dark.bg_raise, Rgba::from_hex("#212730").unwrap());
    assert_eq!(pi_dark.accent, Rgba::from_hex("#6A9FCC").unwrap());

    let steel = resolve_theme(
        &ThemeConfig {
            name: "steel".to_string(),
            ..ThemeConfig::default()
        },
        false,
    );
    assert_eq!(steel, ThemeTokens::steel());
    assert_eq!(steel.bg_base, Rgba::from_hex("#07080A").unwrap());
    assert_eq!(steel.bg_raise, Rgba::from_hex("#0C0E11").unwrap());
    assert_eq!(steel.line_hair, Rgba::from_hex("#17191C").unwrap());
    assert_eq!(steel.line_corner, Rgba::from_hex("#2A3036").unwrap());
    assert_eq!(steel.track, Rgba::from_hex("#14161A").unwrap());
    assert_eq!(steel.text_primary, Rgba::from_hex("#E8ECEF").unwrap());
    assert_eq!(steel.text_secondary, Rgba::from_hex("#9AA3AA").unwrap());
    assert_eq!(steel.text_label, Rgba::from_hex("#7A8288").unwrap());
    assert_eq!(steel.accent, Rgba::from_hex("#22D3EE").unwrap());
    assert_eq!(steel.warn, Rgba::from_hex("#F5A524").unwrap());
    assert_eq!(steel.danger, Rgba::from_hex("#FF5A3C").unwrap());
    assert_eq!(steel.magenta, Rgba::from_hex("#F472B6").unwrap());
    assert_eq!(steel.ok, Rgba::from_hex("#3DDC97").unwrap());

    // Custom accent override
    let custom_cfg = ThemeConfig {
        name: "steel".to_string(),
        accent: "#38BDF8".to_string(),
        ..ThemeConfig::default()
    };
    let custom = resolve_theme(&custom_cfg, false);
    assert_eq!(custom.accent, Rgba::from_hex("#38BDF8").unwrap());

    // Night tokens & WCAG AA (>= 4.5:1) verification across all presets
    for preset in [
        "pi-light",
        "pi-dark",
        "steel",
        "mono-amber",
        "high-contrast",
    ] {
        let cfg = ThemeConfig {
            name: preset.to_string(),
            ..ThemeConfig::default()
        };
        let day = resolve_theme(&cfg, false);
        let night = resolve_theme(&cfg, true);

        assert_eq!(night.bg_base, Rgba::from_hex("#050608").unwrap());
        assert_eq!(night.text_primary, Rgba::from_hex("#D5DBDF").unwrap());
        assert_eq!(night.text_secondary, Rgba::from_hex("#8E979E").unwrap());
        if !day.is_light {
            assert_eq!(night.accent, day.accent.scale_brightness(0.85));
        }

        for (label, tokens) in [("day", day), ("night", night)] {
            assert!(
                tokens.text_primary.contrast_ratio(tokens.bg_base) >= 4.5,
                "{preset}/{label} text_primary failed WCAG AA"
            );
            assert!(
                tokens.text_secondary.contrast_ratio(tokens.bg_base) >= 4.5,
                "{preset}/{label} text_secondary failed WCAG AA"
            );
            assert!(
                tokens.text_label.contrast_ratio(tokens.bg_base) >= 4.5,
                "{preset}/{label} text_label failed WCAG AA"
            );
        }
    }
}
