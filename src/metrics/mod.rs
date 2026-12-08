use serde::{Serialize, Serializer};

use crate::util::Hist;

pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod mem;
pub mod net;
pub mod nvml;
pub mod pdh;
pub mod proc;
pub mod sampler;
pub mod temp;

#[derive(Clone, Debug, Default, Serialize)]
pub struct FrameData {
    pub snap: Snapshot,
    pub hist: HistoryStore,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HistoryStore {
    pub cpu: Hist<60>,
    pub mem: Hist<60>,
    pub gpu: Hist<60>,
    pub net_rx_bps: Hist<60>,
    pub net_tx_bps: Hist<60>,
    pub disk_busy: Hist<60>,
    pub temp: Hist<60>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    pub seq: u64,
    pub ts_qpc_secs: f64,
    pub wall_time: WallTime,
    pub hostname: String,
    pub uptime_s: u64,
    pub stale: bool,
    pub cpu: CpuMetrics,
    pub mem: MemMetrics,
    pub gpu: Option<GpuMetrics>,
    pub net: NetMetrics,
    pub disk: DiskMetrics,
    pub temp: Option<TempMetrics>,
    pub battery: Option<BatteryMetrics>,
    pub procs: Vec<ProcRow>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BatteryMetrics {
    pub percent: u8,
    pub ac_online: bool,
    pub charging: bool,
    pub remaining_secs: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WallTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

fn serialize_per_core<S>(per_core: &[f32; 64], serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    per_core.as_slice().serialize(serializer)
}

#[derive(Clone, Debug, Serialize)]
pub struct CpuMetrics {
    pub total_pct: f32,
    pub utility_pct: Option<f32>,
    pub freq_ghz: Option<f32>,
    pub base_freq_ghz: Option<f32>,
    #[serde(serialize_with = "serialize_per_core")]
    pub per_core: [f32; 64],
    pub core_count: u8,
}

impl Default for CpuMetrics {
    fn default() -> Self {
        Self {
            total_pct: 0.0,
            utility_pct: None,
            freq_ghz: None,
            base_freq_ghz: None,
            per_core: [0.0; 64],
            core_count: 0,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MemMetrics {
    pub phys_used: u64,
    pub phys_total: u64,
    pub avail: u64,
    pub commit: u64,
    pub commit_limit: u64,
    pub private_ws_sum: u64,
    pub working_set_sum: u64,
    pub private_commit_sum: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub enum NvmlStatus {
    Active {
        temp_c: u32,
        power_w: f32,
    },
    Sleeping,
    #[default]
    Unavailable,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuEngineDetail {
    pub eng_type: String,
    pub util_pct: f32,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuAdapterMetrics {
    pub luid: u64,
    pub name: String,
    pub util_3d_pct: f32,
    pub util_max_pct: f32,
    pub engines: Vec<GpuEngineDetail>,
    pub vram_used_bytes: u64,
    pub vram_total_bytes: u64,
    pub nvml: NvmlStatus,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuMetrics {
    pub active_index: usize,
    pub adapters: Vec<GpuAdapterMetrics>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NetInterfaceMetrics {
    pub name: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub link_speed_bps: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NetMetrics {
    pub primary_name: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub link_speed_bps: u64,
    pub util_pct: Option<f32>,
    pub all_interfaces: Vec<NetInterfaceMetrics>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DiskVolumeMetrics {
    pub mount: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DiskMetrics {
    pub busy_pct: f32,
    pub read_bps: f64,
    pub write_bps: f64,
    pub queue_len: f32,
    pub volumes: Vec<DiskVolumeMetrics>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TempMetrics {
    pub cpu_pkg_c: Option<f32>,
    pub gpu_c: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub source: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ProcRow {
    pub name: String,
    pub pid: Option<u32>,
    pub instance_count: u16,
    pub private_ws_bytes: u64,
    pub private_commit_bytes: u64,
    pub cpu_pct: f32,
    pub access_limited: bool,
}

pub trait TempProvider: Send {
    fn sample(&mut self) -> Option<TempMetrics>;
}

/// Generates a deterministic, realistic `FrameData` aligned with `design/mockup.html`
/// for independent UI development and visual verification.
pub fn mock_frame() -> FrameData {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB_F64: f64 = 1024.0 * 1024.0;
    const MIB_F32: f32 = 1024.0 * 1024.0;

    let mut per_core = [0.0f32; 64];
    let sample_32: [f32; 32] = [
        78.0, 64.0, 52.0, 41.0, 92.0, 85.0, 38.0, 29.0, 46.0, 55.0, 61.0, 34.0, 18.0, 24.0, 72.0,
        49.0, 31.0, 22.0, 15.0, 44.0, 68.0, 57.0, 36.0, 19.0, 12.0, 8.0, 42.0, 51.0, 63.0, 37.0,
        28.0, 20.0,
    ];
    per_core[..32].copy_from_slice(&sample_32);

    let phys_total = 32 * GIB;
    let phys_used = ((phys_total as f64) * 0.58) as u64; // 58.0% (~18.56 GiB)
    let avail = phys_total.saturating_sub(phys_used);
    let commit = (29.1 * (GIB as f64)) as u64;
    let commit_limit = (38.6 * (GIB as f64)) as u64;
    let private_ws_sum = (9.6 * (GIB as f64)) as u64;
    let working_set_sum = (20.5 * (GIB as f64)) as u64;
    let private_commit_sum = (21.2 * (GIB as f64)) as u64;

    let primary_net = NetInterfaceMetrics {
        name: "Ethernet".to_string(),
        rx_bps: 12.4 * MIB_F64,
        tx_bps: 1.2 * MIB_F64,
        link_speed_bps: 300_000_000,
    };

    let snap = Snapshot {
        seq: 60,
        ts_qpc_secs: 60.0,
        wall_time: WallTime {
            year: 2026,
            month: 12,
            day: 3,
            weekday: 3,
            hour: 14,
            minute: 32,
            second: 0,
        },
        hostname: "THALATTA".to_string(),
        uptime_s: 3 * 86_400 + 4 * 3_600,
        stale: false,
        cpu: CpuMetrics {
            total_pct: 42.7,
            utility_pct: Some(61.0),
            freq_ghz: Some(3.9),
            base_freq_ghz: Some(2.5),
            per_core,
            core_count: 32,
        },
        mem: MemMetrics {
            phys_used,
            phys_total,
            avail,
            commit,
            commit_limit,
            private_ws_sum,
            working_set_sum,
            private_commit_sum,
        },
        gpu: Some(GpuMetrics {
            active_index: 0,
            adapters: vec![
                GpuAdapterMetrics {
                    luid: 0x0000_0000_0001_2A3B,
                    name: "NVIDIA GeForce RTX 4080 Laptop GPU".to_string(),
                    util_3d_pct: 97.0,
                    util_max_pct: 97.0,
                    engines: vec![
                        GpuEngineDetail {
                            eng_type: "3D".to_string(),
                            util_pct: 97.0,
                        },
                        GpuEngineDetail {
                            eng_type: "Copy".to_string(),
                            util_pct: 18.0,
                        },
                        GpuEngineDetail {
                            eng_type: "VideoDecode".to_string(),
                            util_pct: 4.0,
                        },
                    ],
                    vram_used_bytes: (8.4 * (GIB as f64)) as u64,
                    vram_total_bytes: 16 * GIB,
                    nvml: NvmlStatus::Active {
                        temp_c: 62,
                        power_w: 118.0,
                    },
                },
                GpuAdapterMetrics {
                    luid: 0x0000_0000_0001_5C7D,
                    name: "AMD Radeon(TM) 610M".to_string(),
                    util_3d_pct: 6.0,
                    util_max_pct: 6.0,
                    engines: vec![
                        GpuEngineDetail {
                            eng_type: "3D".to_string(),
                            util_pct: 6.0,
                        },
                        GpuEngineDetail {
                            eng_type: "Copy".to_string(),
                            util_pct: 2.0,
                        },
                    ],
                    vram_used_bytes: 512 * MIB,
                    vram_total_bytes: 2 * GIB,
                    nvml: NvmlStatus::Unavailable,
                },
            ],
        }),
        net: NetMetrics {
            primary_name: primary_net.name.clone(),
            rx_bps: primary_net.rx_bps,
            tx_bps: primary_net.tx_bps,
            link_speed_bps: primary_net.link_speed_bps,
            util_pct: Some(33.0),
            all_interfaces: vec![primary_net],
        },
        disk: DiskMetrics {
            busy_pct: 34.0,
            read_bps: 92.3 * MIB_F64,
            write_bps: 36.2 * MIB_F64,
            queue_len: 0.4,
            volumes: vec![
                DiskVolumeMetrics {
                    mount: "C:".to_string(),
                    used_bytes: 412 * GIB,
                    total_bytes: 512 * GIB,
                    free_bytes: 100 * GIB,
                },
                DiskVolumeMetrics {
                    mount: "D:".to_string(),
                    used_bytes: 680 * GIB,
                    total_bytes: 1024 * GIB,
                    free_bytes: 344 * GIB,
                },
                DiskVolumeMetrics {
                    mount: "G:".to_string(),
                    used_bytes: 1420 * GIB,
                    total_bytes: 2048 * GIB,
                    free_bytes: 628 * GIB,
                },
            ],
        },
        temp: None,
        battery: Some(BatteryMetrics {
            percent: 84,
            ac_online: true,
            charging: false,
            remaining_secs: None,
        }),
        procs: vec![
            ProcRow {
                name: "Code".to_string(),
                pid: None,
                instance_count: 12,
                private_ws_bytes: (3.2 * (GIB as f64)) as u64,
                private_commit_bytes: (4.1 * (GIB as f64)) as u64,
                cpu_pct: 12.0,
                access_limited: false,
            },
            ProcRow {
                name: "chrome".to_string(),
                pid: None,
                instance_count: 18,
                private_ws_bytes: (1.8 * (GIB as f64)) as u64,
                private_commit_bytes: (2.4 * (GIB as f64)) as u64,
                cpu_pct: 6.0,
                access_limited: false,
            },
            ProcRow {
                name: "python".to_string(),
                pid: None,
                instance_count: 2,
                private_ws_bytes: 980 * MIB,
                private_commit_bytes: (1.1 * (GIB as f64)) as u64,
                cpu_pct: 24.0,
                access_limited: false,
            },
            ProcRow {
                name: "msedgewebview2".to_string(),
                pid: None,
                instance_count: 9,
                private_ws_bytes: 412 * MIB,
                private_commit_bytes: 540 * MIB,
                cpu_pct: 1.0,
                access_limited: false,
            },
            ProcRow {
                name: "explorer".to_string(),
                pid: None,
                instance_count: 1,
                private_ws_bytes: 220 * MIB,
                private_commit_bytes: 310 * MIB,
                cpu_pct: 0.0,
                access_limited: false,
            },
        ],
    };

    const CPU_SERIES: [f32; 60] = [
        18.0, 22.0, 20.0, 26.0, 31.0, 28.0, 35.0, 33.0, 30.0, 38.0, 42.0, 40.0, 36.0, 39.0, 44.0,
        41.0, 38.0, 43.0, 47.0, 44.0, 40.0, 42.0, 45.0, 43.0, 39.0, 41.0, 44.0, 42.0, 38.0, 40.0,
        43.0, 41.0, 42.0, 40.0, 43.0, 42.0, 44.0, 41.0, 43.0, 42.0, 45.0, 42.0, 44.0, 43.0, 42.0,
        45.0, 43.0, 42.0, 44.0, 43.0, 42.0, 44.0, 43.0, 42.0, 44.0, 43.0, 42.0, 44.0, 43.0, 42.7,
    ];
    const MEM_SERIES: [f32; 60] = [
        52.0, 52.0, 53.0, 53.0, 54.0, 54.0, 55.0, 55.0, 55.0, 56.0, 56.0, 57.0, 57.0, 57.0, 58.0,
        58.0, 58.0, 57.0, 57.0, 58.0, 58.0, 58.0, 59.0, 59.0, 59.0, 58.0, 58.0, 58.0, 58.0, 59.0,
        59.0, 58.0, 58.0, 57.0, 57.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0,
        58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0,
    ];
    const GPU_SERIES: [f32; 60] = [
        12.0, 10.0, 8.0, 6.0, 5.0, 4.0, 6.0, 9.0, 14.0, 22.0, 35.0, 48.0, 55.0, 61.0, 66.0, 70.0,
        74.0, 78.0, 82.0, 85.0, 88.0, 90.0, 92.0, 94.0, 95.0, 96.0, 97.0, 97.0, 96.0, 95.0, 96.0,
        97.0, 98.0, 97.0, 96.0, 95.0, 96.0, 97.0, 97.0, 98.0, 97.0, 96.0, 97.0, 98.0, 97.0, 96.0,
        97.0, 97.0, 98.0, 97.0, 96.0, 97.0, 98.0, 97.0, 96.0, 97.0, 97.0, 98.0, 97.0, 97.0,
    ];
    const NET_MBPS_SERIES: [f32; 60] = [
        2.0, 3.0, 4.0, 3.0, 2.0, 2.0, 3.0, 5.0, 8.0, 12.0, 18.0, 22.0, 26.0, 24.0, 20.0, 18.0,
        22.0, 28.0, 34.0, 38.0, 32.0, 26.0, 22.0, 18.0, 14.0, 12.0, 10.0, 8.0, 6.0, 5.0, 4.0, 3.0,
        3.0, 4.0, 5.0, 7.0, 9.0, 12.0, 16.0, 20.0, 18.0, 15.0, 12.0, 10.0, 8.0, 7.0, 6.0, 5.0, 4.0,
        3.0, 4.0, 5.0, 7.0, 9.0, 11.0, 12.0, 13.0, 12.0, 12.0, 12.4,
    ];
    const DISK_SERIES: [f32; 60] = [
        4.0, 8.0, 6.0, 3.0, 2.0, 5.0, 12.0, 18.0, 22.0, 16.0, 10.0, 7.0, 5.0, 4.0, 6.0, 9.0, 14.0,
        20.0, 26.0, 30.0, 24.0, 18.0, 14.0, 10.0, 8.0, 6.0, 5.0, 7.0, 11.0, 15.0, 19.0, 23.0, 20.0,
        16.0, 12.0, 9.0, 7.0, 6.0, 8.0, 12.0, 16.0, 20.0, 24.0, 28.0, 26.0, 22.0, 18.0, 14.0, 10.0,
        8.0, 9.0, 12.0, 16.0, 20.0, 24.0, 28.0, 30.0, 32.0, 33.0, 34.0,
    ];
    const TEMP_SERIES: [f32; 60] = [
        58.0, 58.0, 59.0, 59.0, 60.0, 60.0, 61.0, 61.0, 62.0, 62.0, 63.0, 63.0, 64.0, 64.0, 65.0,
        65.0, 66.0, 66.0, 67.0, 67.0, 68.0, 68.0, 69.0, 69.0, 70.0, 70.0, 71.0, 71.0, 72.0, 72.0,
        73.0, 73.0, 74.0, 74.0, 75.0, 75.0, 76.0, 76.0, 77.0, 77.0, 78.0, 78.0, 79.0, 79.0, 79.0,
        80.0, 80.0, 81.0, 81.0, 82.0, 82.0, 82.0, 83.0, 83.0, 83.0, 84.0, 84.0, 84.0, 84.0, 84.0,
    ];

    let mut hist = HistoryStore::default();
    for i in 0..60 {
        hist.cpu.push(CPU_SERIES[i]);
        hist.mem.push(MEM_SERIES[i]);
        hist.gpu.push(GPU_SERIES[i]);
        hist.net_rx_bps.push(NET_MBPS_SERIES[i] * MIB_F32);
        hist.net_tx_bps
            .push((NET_MBPS_SERIES[i] * 0.14 + 0.35) * MIB_F32);
        hist.disk_busy.push(DISK_SERIES[i]);
        hist.temp.push(TEMP_SERIES[i]);
    }

    FrameData { snap, hist }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_frame_serializes_and_matches_contract() {
        let frame = mock_frame();
        assert_eq!(frame.snap.cpu.total_pct, 42.7);
        assert_eq!(frame.snap.cpu.core_count, 32);
        assert_eq!(frame.snap.procs.len(), 5);
        assert_eq!(frame.snap.procs[0].name, "Code");
        assert_eq!(frame.snap.procs[0].instance_count, 12);
        assert_eq!(frame.hist.cpu.len(), 60);
        assert_eq!(frame.hist.mem.len(), 60);
        assert_eq!(frame.hist.gpu.len(), 60);
        assert_eq!(frame.hist.net_rx_bps.len(), 60);
        assert_eq!(frame.hist.disk_busy.len(), 60);
        assert_eq!(frame.hist.temp.len(), 60);

        let json = serde_json::to_string(&frame).expect("serialize mock_frame to JSON");
        assert!(json.contains("\"THALATTA\""));
        assert!(json.contains("\"Code\""));
        assert!(json.contains("\"NVIDIA GeForce RTX 4080 Laptop GPU\""));
    }
}
