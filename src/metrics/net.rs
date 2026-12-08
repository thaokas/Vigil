use std::collections::HashMap;
use std::mem::size_of;
use std::net::Ipv4Addr;
use std::ptr;

use thiserror::Error;
use windows::Win32::Foundation::NO_ERROR;
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetBestInterfaceEx, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL,
    MIB_IF_ROW2, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, TUNNEL_TYPE_NONE};
use windows::Win32::Networking::WinSock::{AF_INET, IN_ADDR, IN_ADDR_0, SOCKADDR, SOCKADDR_IN};

use crate::config::NetConfig;
use crate::metrics::{NetInterfaceMetrics, NetMetrics};
use crate::util::saturating_delta_u64;

/// Bit 1 (`0x02`) of `MIB_IF_ROW2.InterfaceAndOperStatusFlags._bitfield` is `FilterInterface`.
const MIB_IF_FLAG_FILTER_INTERFACE: u8 = 0x02;

/// Substrings (matched case-insensitively against description and alias) of virtual/non-primary
/// adapters excluded during automatic selection.
const EXCLUDED_KEYWORDS: &[&str] = &["hyper-v", "wsl", "vethernet", "todesk", "bluetooth"];

#[derive(Debug, Error)]
pub enum NetError {
    #[error("GetIfTable2 failed with Win32 error code {code}")]
    GetIfTable2 { code: u32 },
}

/// Snapshot of a single network interface row from `GetIfTable2`.
///
/// Exposed for deterministic unit tests covering filtering, primary selection,
/// and bits/sec vs Bytes/sec utilization math.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawNetInterface {
    pub luid: u64,
    pub if_index: u32,
    pub alias: String,
    pub description: String,
    pub if_type: u32,
    pub is_tunnel: bool,
    pub is_filter: bool,
    pub oper_up: bool,
    /// Transmit link speed in **bits/sec** (0 if unknown).
    pub tx_link_speed_bps: u64,
    /// Receive link speed in **bits/sec** (0 if unknown).
    pub rx_link_speed_bps: u64,
    pub in_octets: u64,
    pub out_octets: u64,
}

impl RawNetInterface {
    /// Display name prefers the human-friendly interface alias (e.g., `"Ethernet"`),
    /// falling back to the adapter description when alias is empty.
    fn display_name(&self) -> String {
        if !self.alias.trim().is_empty() {
            self.alias.clone()
        } else {
            self.description.clone()
        }
    }

    /// Effective physical link speed in **bits/sec** (0 if unavailable).
    fn effective_link_speed_bps(&self) -> u64 {
        let tx = sanitize_link_speed(self.tx_link_speed_bps);
        if tx > 0 {
            tx
        } else {
            sanitize_link_speed(self.rx_link_speed_bps)
        }
    }
}

/// Network throughput & primary-interface collector backed by `GetIfTable2` + `GetBestInterfaceEx`.
#[derive(Debug, Default)]
pub struct NetCollector {
    prev_counters: HashMap<u64, (u64, u64)>,
    last_ts: Option<f64>,
}

impl NetCollector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears the stored baseline so the next [`sample`](Self::sample) call re-establishes
    /// counters without emitting a post-sleep / post-pause spike.
    pub fn reset_baseline(&mut self) {
        self.prev_counters.clear();
        self.last_ts = None;
    }

    /// Samples network interfaces via `GetIfTable2` and selects the primary uplink.
    ///
    /// Returns `Ok(None)` on the first frame (or after [`reset_baseline`](Self::reset_baseline))
    /// while establishing the counter baseline.
    pub fn sample(
        &mut self,
        cfg: &NetConfig,
        now_qpc: f64,
    ) -> Result<Option<NetMetrics>, NetError> {
        let raw = query_if_table2()?;
        let explicit = explicit_interface_name(cfg);
        let best_if_index = if explicit.is_none() {
            query_best_interface_ipv4(Ipv4Addr::new(1, 1, 1, 1))
        } else {
            None
        };
        Ok(self.sample_from_raw(&raw, best_if_index, cfg, now_qpc))
    }

    /// Pure state-transition core of [`sample`](Self::sample), suitable for deterministic tests.
    pub fn sample_from_raw(
        &mut self,
        raw: &[RawNetInterface],
        best_if_index: Option<u32>,
        cfg: &NetConfig,
        now_qpc: f64,
    ) -> Option<NetMetrics> {
        let Some(prev_ts) = self.last_ts else {
            self.record_baseline(raw, now_qpc);
            return None;
        };

        let dt = now_qpc - prev_ts;
        if !dt.is_finite() || dt <= 0.0 {
            self.record_baseline(raw, now_qpc);
            return None;
        }

        let explicit = explicit_interface_name(cfg);

        struct Evaluated<'a> {
            raw: &'a RawNetInterface,
            metrics: NetInterfaceMetrics,
            explicit_match_rank: Option<u8>,
        }

        let mut evaluated: Vec<Evaluated<'_>> = Vec::new();
        for iface in raw {
            if !iface.oper_up || iface.is_filter {
                continue;
            }

            let explicit_rank = explicit.and_then(|target| match_interface_rank(iface, target));
            let is_explicit_match = explicit_rank.is_some();

            // Always exclude software loopback unless explicitly matched by name.
            if iface.if_type == IF_TYPE_SOFTWARE_LOOPBACK && !is_explicit_match {
                continue;
            }
            // Exclude tunnels unless explicitly selected via cfg.interface.
            if iface.is_tunnel && !is_explicit_match {
                continue;
            }
            // Exclude virtual/auxiliary adapters unless explicitly selected via cfg.interface.
            if !is_explicit_match && has_excluded_keyword(iface) {
                continue;
            }

            let (rx_bps, tx_bps) = match self.prev_counters.get(&iface.luid) {
                Some(&(prev_in, prev_out)) => (
                    saturating_delta_u64(iface.in_octets, prev_in) as f64 / dt,
                    saturating_delta_u64(iface.out_octets, prev_out) as f64 / dt,
                ),
                None => (0.0, 0.0),
            };

            let link_speed_bps = iface.effective_link_speed_bps();
            evaluated.push(Evaluated {
                raw: iface,
                metrics: NetInterfaceMetrics {
                    name: iface.display_name(),
                    rx_bps,
                    tx_bps,
                    link_speed_bps,
                },
                explicit_match_rank: explicit_rank,
            });
        }

        self.record_baseline(raw, now_qpc);

        if evaluated.is_empty() {
            return Some(NetMetrics::default());
        }

        // Primary selection order:
        // 1. Explicit cfg.interface match (lower rank = tighter match; tie-break by throughput then link speed)
        // 2. GetBestInterfaceEx(1.1.1.1) match on InterfaceIndex
        // 3. Fallback: highest total rate (rx + tx), tie-broken by highest physical link speed
        let primary_idx = if explicit.is_some() {
            evaluated
                .iter()
                .enumerate()
                .filter_map(|(i, e)| e.explicit_match_rank.map(|rank| (i, rank, e)))
                .min_by(|(_, ra, ea), (_, rb, eb)| {
                    ra.cmp(rb)
                        .then_with(|| {
                            let ta = ea.metrics.rx_bps + ea.metrics.tx_bps;
                            let tb = eb.metrics.rx_bps + eb.metrics.tx_bps;
                            tb.total_cmp(&ta)
                        })
                        .then_with(|| eb.metrics.link_speed_bps.cmp(&ea.metrics.link_speed_bps))
                })
                .map(|(i, _, _)| i)
        } else {
            None
        }
        .or_else(|| {
            best_if_index
                .and_then(|best_idx| evaluated.iter().position(|e| e.raw.if_index == best_idx))
        })
        .unwrap_or_else(|| {
            evaluated
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| {
                    let ta = a.metrics.rx_bps + a.metrics.tx_bps;
                    let tb = b.metrics.rx_bps + b.metrics.tx_bps;
                    ta.total_cmp(&tb)
                        .then_with(|| a.metrics.link_speed_bps.cmp(&b.metrics.link_speed_bps))
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        });

        let primary = evaluated[primary_idx].metrics.clone();
        let util_pct = compute_net_util_pct(
            primary.rx_bps,
            primary.tx_bps,
            primary.link_speed_bps,
            cfg.bandwidth_mbps,
        );
        let all_interfaces = evaluated.into_iter().map(|e| e.metrics).collect();

        Some(NetMetrics {
            primary_name: primary.name,
            rx_bps: primary.rx_bps,
            tx_bps: primary.tx_bps,
            link_speed_bps: primary.link_speed_bps,
            util_pct,
            all_interfaces,
        })
    }

    fn record_baseline(&mut self, raw: &[RawNetInterface], now_qpc: f64) {
        self.prev_counters.clear();
        self.prev_counters.reserve(raw.len());
        for iface in raw {
            self.prev_counters
                .insert(iface.luid, (iface.in_octets, iface.out_octets));
        }
        self.last_ts = Some(now_qpc);
    }
}

/// Computes network link/bandwidth utilization percentage (`0.0..=100.0`).
///
/// - `rx_bps` and `tx_bps` are in **Bytes/sec**.
/// - `link_speed_bps` is in **bits/sec** (from `MIB_IF_ROW2.TransmitLinkSpeed`), divided by 8
///   to align with Bytes/sec.
/// - When `bandwidth_mbps > 0`, overrides the physical link speed with
///   `bandwidth_mbps * 1_000_000 / 8` Bytes/sec.
pub fn compute_net_util_pct(
    rx_bps: f64,
    tx_bps: f64,
    link_speed_bps: u64,
    bandwidth_mbps: u64,
) -> Option<f32> {
    let cap_bytes_per_sec = if bandwidth_mbps > 0 {
        (bandwidth_mbps as f64) * 1_000_000.0 / 8.0
    } else if link_speed_bps > 0 {
        (link_speed_bps as f64) / 8.0
    } else {
        return None;
    };

    if !cap_bytes_per_sec.is_finite() || cap_bytes_per_sec <= 0.0 {
        return None;
    }

    let peak_bps = rx_bps.max(tx_bps).max(0.0);
    if !peak_bps.is_finite() {
        return None;
    }

    let pct = (peak_bps / cap_bytes_per_sec) * 100.0;
    Some(pct.clamp(0.0, 100.0) as f32)
}

fn explicit_interface_name(cfg: &NetConfig) -> Option<&str> {
    let trimmed = cfg.interface.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(trimmed)
    }
}

/// Match rank: 0 = exact alias, 1 = exact description, 2 = substring alias, 3 = substring description.
fn match_interface_rank(iface: &RawNetInterface, target: &str) -> Option<u8> {
    if iface.alias.eq_ignore_ascii_case(target) {
        return Some(0);
    }
    if iface.description.eq_ignore_ascii_case(target) {
        return Some(1);
    }
    let target_lower = target.to_lowercase();
    if iface.alias.to_lowercase().contains(&target_lower) {
        return Some(2);
    }
    if iface.description.to_lowercase().contains(&target_lower) {
        return Some(3);
    }
    None
}

fn has_excluded_keyword(iface: &RawNetInterface) -> bool {
    let desc_lower = iface.description.to_ascii_lowercase();
    let alias_lower = iface.alias.to_ascii_lowercase();
    EXCLUDED_KEYWORDS
        .iter()
        .any(|kw| desc_lower.contains(kw) || alias_lower.contains(kw))
}

#[inline]
fn sanitize_link_speed(speed_bps: u64) -> u64 {
    if speed_bps == u64::MAX {
        0
    } else {
        speed_bps
    }
}

fn decode_utf16_nul(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

struct MibIfTable2Guard(*mut MIB_IF_TABLE2);

impl Drop for MibIfTable2Guard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `GetIfTable2` and is freed exactly once.
            unsafe {
                FreeMibTable(self.0.cast());
            }
            self.0 = ptr::null_mut();
        }
    }
}

fn query_if_table2() -> Result<Vec<RawNetInterface>, NetError> {
    let mut table_ptr: *mut MIB_IF_TABLE2 = ptr::null_mut();
    // SAFETY: `table_ptr` is a valid out-pointer for `GetIfTable2`.
    let err = unsafe { GetIfTable2(&mut table_ptr) };
    if err != NO_ERROR {
        return Err(NetError::GetIfTable2 { code: err.0 });
    }
    if table_ptr.is_null() {
        return Ok(Vec::new());
    }

    let _guard = MibIfTable2Guard(table_ptr);

    // SAFETY: `table_ptr` is non-null and points to a valid `MIB_IF_TABLE2` allocated by
    // `GetIfTable2`. `Table` is a C flexible array of length `NumEntries`.
    let rows: &[MIB_IF_ROW2] = unsafe {
        let count = (*table_ptr).NumEntries as usize;
        if count == 0 {
            &[]
        } else {
            let first = ptr::addr_of!((*table_ptr).Table).cast::<MIB_IF_ROW2>();
            std::slice::from_raw_parts(first, count)
        }
    };

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        // SAFETY: `NET_LUID_LH` is a C union whose `Value` field covers the full 64-bit LUID.
        let luid = unsafe { row.InterfaceLuid.Value };
        let is_tunnel = row.Type == IF_TYPE_TUNNEL || row.TunnelType != TUNNEL_TYPE_NONE;
        let is_filter =
            (row.InterfaceAndOperStatusFlags._bitfield & MIB_IF_FLAG_FILTER_INTERFACE) != 0;

        out.push(RawNetInterface {
            luid,
            if_index: row.InterfaceIndex,
            alias: decode_utf16_nul(&row.Alias),
            description: decode_utf16_nul(&row.Description),
            if_type: row.Type,
            is_tunnel,
            is_filter,
            oper_up: row.OperStatus == IfOperStatusUp,
            tx_link_speed_bps: row.TransmitLinkSpeed,
            rx_link_speed_bps: row.ReceiveLinkSpeed,
            in_octets: row.InOctets,
            out_octets: row.OutOctets,
        });
    }
    Ok(out)
}

fn query_best_interface_ipv4(dst: Ipv4Addr) -> Option<u32> {
    // Network byte order representation of the IPv4 destination address.
    let addr_be = u32::from_ne_bytes(dst.octets());
    let sock_in = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_port: 0,
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 { S_addr: addr_be },
        },
        sin_zero: [0; 8],
    };
    const _: () = assert!(size_of::<SOCKADDR_IN>() == size_of::<SOCKADDR>());

    let mut best_if_index: u32 = 0;
    // SAFETY: `sock_in` is a valid `SOCKADDR_IN` with the same layout/size as `SOCKADDR`,
    // and `best_if_index` is a valid writable `u32`.
    let code = unsafe {
        GetBestInterfaceEx(
            (&sock_in as *const SOCKADDR_IN).cast::<SOCKADDR>(),
            &mut best_if_index,
        )
    };
    if code == NO_ERROR.0 {
        Some(best_if_index)
    } else {
        None
    }
}
