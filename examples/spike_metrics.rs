use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

use vigil::metrics::pdh::{
    parse_gpu_adapter_luid, parse_gpu_engine_instance, PdhQuery, WildcardItem,
};

const PATH_CPU_FREQ: &str = r"\Processor Information(_Total)\Processor Frequency";
const PATH_CPU_PERF: &str = r"\Processor Information(_Total)\% Processor Performance";
const PATH_CPU_UTIL: &str = r"\Processor Information(_Total)\% Processor Utility";
const PATH_GPU_ENGINE: &str = r"\GPU Engine(*)\Utilization Percentage";
const PATH_GPU_MEM: &str = r"\GPU Adapter Memory(*)\Dedicated Usage";

const ROUNDS: usize = 5;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("=== VIGIL Spike S3: PDH Single-Query & Wildcard Array Probe ===");

    let mut pdh = PdhQuery::new()?;

    let h_cpu_freq = pdh.add_english_counter(PATH_CPU_FREQ)?;
    let h_cpu_perf = pdh.add_english_counter(PATH_CPU_PERF)?;
    let h_cpu_util = pdh.add_english_counter(PATH_CPU_UTIL)?;
    let h_gpu_eng = pdh.add_english_counter(PATH_GPU_ENGINE)?;
    let h_gpu_mem = pdh.add_english_counter(PATH_GPU_MEM)?;

    // Initial collect to establish PDH baseline for rate/percentage counters.
    let prime_start = Instant::now();
    pdh.collect()?;
    println!(
        "Baseline primed in {:.3} ms. Sampling {} rounds (interval = 1s)...\n",
        prime_start.elapsed().as_secs_f64() * 1000.0,
        ROUNDS
    );

    let mut round_totals_ms = Vec::with_capacity(ROUNDS);

    for round in 1..=ROUNDS {
        thread::sleep(SAMPLE_INTERVAL);

        let t0 = Instant::now();
        pdh.collect()?;
        let collect_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t_wild = Instant::now();
        let gpu_engines = pdh.get_wildcard_array(h_gpu_eng)?;
        let gpu_mem = pdh.get_wildcard_array(h_gpu_mem)?;
        let wildcard_ms = t_wild.elapsed().as_secs_f64() * 1000.0;

        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        round_totals_ms.push(total_ms);

        let base_mhz = pdh.get_f64(h_cpu_freq)?;
        let perf_pct = pdh.get_f64(h_cpu_perf)?;
        let util_pct = pdh.get_f64(h_cpu_util)?;

        let eff_ghz = match (base_mhz, perf_pct) {
            (Some(base), Some(perf)) => Some(base * (perf / 100.0) / 1000.0),
            (Some(base), None) => Some(base / 1000.0),
            _ => None,
        };

        println!("--- Round {round}/{ROUNDS} ---");
        println!(
            "  Timing : collect={collect_ms:.3} ms | wildcard={wildcard_ms:.3} ms | total={total_ms:.3} ms {}",
            if total_ms < 5.0 { "[OK < 5 ms]" } else { "[WARN >= 5 ms]" }
        );
        println!(
            "  CPU    : BaseFreq={} MHz | %Perf={} % | EffectiveFreq={} GHz | %Utility={} %",
            fmt_opt(base_mhz, 1),
            fmt_opt(perf_pct, 2),
            fmt_opt(eff_ghz, 3),
            fmt_opt(util_pct, 2),
        );

        print_gpu_memory(&gpu_mem, round == 1);
        print_gpu_engines(&gpu_engines, round == 1);
        println!();
    }

    let min_ms = round_totals_ms
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min);
    let max_ms = round_totals_ms
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let avg_ms = round_totals_ms.iter().sum::<f64>() / (round_totals_ms.len() as f64);

    println!("=== Summary ===");
    println!(
        "  collect + wildcard timing: min={min_ms:.3} ms | avg={avg_ms:.3} ms | max={max_ms:.3} ms"
    );

    Ok(())
}

fn fmt_opt(val: Option<f64>, prec: usize) -> String {
    match val {
        Some(v) => format!("{v:.prec$}"),
        None => "--".to_string(),
    }
}

fn print_gpu_memory(items: &[WildcardItem], show_raw: bool) {
    let mut by_luid: BTreeMap<u64, f64> = BTreeMap::new();
    let mut unparsed = Vec::new();

    for item in items {
        match parse_gpu_adapter_luid(&item.instance_name) {
            Some(luid) => {
                by_luid
                    .entry(luid)
                    .and_modify(|v| *v = v.max(item.value))
                    .or_insert(item.value);
            }
            None => unparsed.push(item.instance_name.as_str()),
        }
    }

    println!(
        "  GPU Mem: {} raw items -> {} LUIDs (unparsed: {})",
        items.len(),
        by_luid.len(),
        unparsed.len()
    );
    if show_raw {
        for item in items {
            println!(
                "    [raw mem] {} = {:.1} MiB",
                item.instance_name,
                item.value / (1024.0 * 1024.0)
            );
        }
    }
    for (luid, bytes) in &by_luid {
        println!(
            "    LUID 0x{luid:016X}: Dedicated Usage = {:.1} MiB ({:.0} B)",
            bytes / (1024.0 * 1024.0),
            bytes
        );
    }
    if !unparsed.is_empty() {
        println!("    [unparsed mem instances]: {:?}", unparsed);
    }
}

fn print_gpu_engines(items: &[WildcardItem], show_raw: bool) {
    // Stage 1: sum across PIDs for the same physical engine (luid, phys, eng, eng_type), clamped to 100%.
    let mut engine_sum: BTreeMap<(u64, u32, u32, String), f64> = BTreeMap::new();
    let mut unparsed = Vec::new();

    for item in items {
        match parse_gpu_engine_instance(&item.instance_name) {
            Some(key) => {
                let entry = engine_sum
                    .entry((key.luid, key.phys, key.eng, key.eng_type))
                    .or_insert(0.0);
                *entry = (*entry + item.value).min(100.0);
            }
            None => unparsed.push(item.instance_name.as_str()),
        }
    }

    // Stage 2: group by LUID -> per eng_type max, plus adapter overall max.
    let mut by_luid: BTreeMap<u64, BTreeMap<String, f64>> = BTreeMap::new();
    for ((luid, _phys, _eng, eng_type), val) in engine_sum {
        by_luid
            .entry(luid)
            .or_default()
            .entry(eng_type)
            .and_modify(|v| *v = v.max(val))
            .or_insert(val);
    }

    println!(
        "  GPU Eng: {} raw items -> {} LUIDs (unparsed: {})",
        items.len(),
        by_luid.len(),
        unparsed.len()
    );
    if show_raw {
        for item in items.iter().take(6) {
            println!("    [raw eng] {} = {:.2}%", item.instance_name, item.value);
        }
        if items.len() > 6 {
            println!(
                "    ... ({} more raw GPU engine instances)",
                items.len() - 6
            );
        }
    }
    for (luid, engines) in &by_luid {
        let max_pct = engines.values().copied().fold(0.0_f64, f64::max);
        let summary: Vec<String> = engines
            .iter()
            .filter(|(k, v)| k.eq_ignore_ascii_case("3D") || **v > 0.01)
            .map(|(k, v)| format!("{k}={v:.1}%"))
            .collect();
        let all_types: Vec<&str> = engines.keys().map(String::as_str).collect();
        println!(
            "    LUID 0x{luid:016X}: max={max_pct:.1}% | active=[{}] | types={:?}",
            summary.join(", "),
            all_types
        );
    }
    if !unparsed.is_empty() {
        println!(
            "    [unparsed eng instances (first 5)]: {:?}",
            &unparsed[..unparsed.len().min(5)]
        );
    }
}
