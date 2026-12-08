use std::io::{self, BufRead, Write};

use serde::Serialize;

use vigil::config::Config;
use vigil::metrics::sampler::{SamplerHandle, SamplerSession};
use vigil::metrics::Snapshot;

#[derive(Serialize)]
struct ParityLine<'a> {
    elapsed_ms: f64,
    slow_tick: bool,
    snap: &'a Snapshot,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("Usage: dump_json [--parity | --profile]");
        println!("  (default)   Warm up 2 frames and print one complete Snapshot JSON to stdout.");
        println!("  --parity    Line-driven synchronized sampling mode for scripts/parity.ps1.");
        println!("  --profile   Print per-collector latency breakdown over 6 rounds.");
        return Ok(());
    }

    if args.iter().any(|a| a == "--parity") {
        return run_parity_driver();
    }

    if args.iter().any(|a| a == "--profile") {
        return run_profile();
    }

    let cfg = Config::default();
    let frame = SamplerHandle::sample_once_blocking(&cfg)?;
    let json = serde_json::to_string_pretty(&frame.snap)?;
    println!("{json}");
    Ok(())
}

fn run_parity_driver() -> Result<(), Box<dyn std::error::Error>> {
    let cfg = Config::default();
    let mut session = SamplerSession::new(None)?;

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    writeln!(out, "READY")?;
    out.flush()?;

    let mut line = String::new();
    let mut reader = io::BufReader::new(stdin.lock());

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let cmd = line.trim().trim_start_matches('\u{feff}');
        match cmd {
            "PRIME" => {
                session.prime(&cfg);
                writeln!(out, "PRIMED")?;
                out.flush()?;
            }
            "SAMPLE" => match session.sample_next(&cfg, false) {
                Some(step) => {
                    let payload = ParityLine {
                        elapsed_ms: step.elapsed_ms,
                        slow_tick: step.slow_tick,
                        snap: &step.frame.snap,
                    };
                    serde_json::to_writer(&mut out, &payload)?;
                    writeln!(out)?;
                    out.flush()?;
                }
                None => {
                    writeln!(out, r#"{{"error":"no_sample"}}"#)?;
                    out.flush()?;
                }
            },
            "QUIT" => break,
            _ => {
                writeln!(out, r#"{{"error":"unknown_command"}}"#)?;
                out.flush()?;
            }
        }
    }

    Ok(())
}

fn run_profile() -> Result<(), Box<dyn std::error::Error>> {
    use std::thread;
    use std::time::{Duration, Instant};
    use vigil::metrics::cpu::CpuCollector;
    use vigil::metrics::disk::DiskCollector;
    use vigil::metrics::gpu::GpuCollector;
    use vigil::metrics::mem::MemCollector;
    use vigil::metrics::net::NetCollector;
    use vigil::metrics::pdh::PdhQuery;
    use vigil::metrics::proc::ProcCollector;
    use vigil::util::qpc_now_secs;

    let cfg = Config::default();
    let mut pdh = PdhQuery::new()?;
    let mut cpu = CpuCollector::new(&mut pdh);
    let mem = MemCollector::new();
    let mut gpu = GpuCollector::new(&mut pdh);
    let mut net = NetCollector::new();
    let disk = DiskCollector::new(&mut pdh);
    let mut proc_col = ProcCollector::new(32);

    pdh.collect()?;
    let _ = cpu.sample(&pdh);
    let _ = net.sample(&cfg.net, qpc_now_secs());
    let _ = proc_col.sample(&cfg.proc, qpc_now_secs());

    for round in 1..=6 {
        thread::sleep(Duration::from_secs(1));
        let slow = round % 2 == 1;

        let t0 = Instant::now();
        pdh.collect()?;
        let t_pdh = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let _ = cpu.sample(&pdh);
        let t_cpu = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        let _ = mem.sample();
        let t_mem = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        let _ = gpu.sample(&pdh, cfg.gpu.nvml_policy, slow);
        let t_gpu = t3.elapsed().as_secs_f64() * 1000.0;

        let t4 = Instant::now();
        let _ = net.sample(&cfg.net, qpc_now_secs());
        let t_net = t4.elapsed().as_secs_f64() * 1000.0;

        let t5 = Instant::now();
        let _ = disk.sample(&pdh);
        let t_disk = t5.elapsed().as_secs_f64() * 1000.0;

        let t6 = Instant::now();
        if slow {
            let _ = proc_col.sample(&cfg.proc, qpc_now_secs());
        }
        let t_proc = t6.elapsed().as_secs_f64() * 1000.0;

        let total = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "round={round} slow={slow:<5} total={total:6.2}ms | pdh={t_pdh:5.2} cpu={t_cpu:4.2} mem={t_mem:4.2} gpu={t_gpu:5.2} net={t_net:5.2} disk={t_disk:4.2} proc={t_proc:5.2}"
        );
    }
    Ok(())
}
