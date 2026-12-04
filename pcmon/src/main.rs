//! pcmon - host collector for the Flipper PC Monitor dashboard.
//!
//! Two commands:
//! * `sample` - bounded host-only run, no port, writes a JSON summary. This is what the
//!   M2 collector gate uses for its host-side half.
//! * `run` - the service: open the monitor port, send HELLO then TELEM at the configured
//!   rate, reopen the port when the Flipper app restarts, keep sampling regardless.
//!
//! Options:
//!   --com COM4 --baud 9600 --interval 1000 --duration 30000
//!   --json-out artifacts/m2/host_snapshot.json --wire-log artifacts/m2/pcmon_wire.jsonl
//!   --device DEV_7590 --device-id 0x7590
//!   --pdh-instance luid_0x00000000_0x000159e1_phys_0 --no-pdh
//!   --disable cpu,ram,gpu,vram   (report those metrics unavailable: hardware gate C6)
//!
//! `--json-out` is required for evidence runs: the M2 harness rule is that no tool may
//! write an accepted evidence path by default.

use pcmon::service::{Config, Service};
use std::process::exit;

struct Opts {
    cmd: String,
    cfg: Config,
    json_out: Option<String>,
}

fn parse() -> Result<Opts, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        return Err("usage: pcmon sample|run [--com COM4] [--baud 9600] [--interval 1000] [--duration 30000] [--json-out PATH] [--wire-log PATH] [--device DEV_7590] [--device-id 0x7590] [--pdh-instance luid_...] [--no-pdh] [--disable cpu,ram,gpu,vram]".into());
    }
    let cmd = args[0].clone();
    if cmd != "sample" && cmd != "run" {
        return Err(format!("unknown command `{cmd}` (expected sample or run)"));
    }
    let mut cfg = Config::default();
    if cmd == "sample" {
        cfg.com = None;
        cfg.duration_ms = Some(10_000);
    }
    let mut json_out = None;
    let mut i = 1usize;
    let get = |i: usize| -> Result<String, String> {
        args.get(i + 1)
            .cloned()
            .ok_or_else(|| format!("{} needs a value", args[i]))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--com" => {
                let v = get(i)?;
                cfg.com = Some(v);
                i += 2;
            }
            "--baud" => {
                cfg.baud = get(i)?.parse().map_err(|_| "baud must be a number")?;
                i += 2;
            }
            "--interval" => {
                cfg.interval_ms = get(i)?.parse().map_err(|_| "interval must be ms")?;
                i += 2;
            }
            "--duration" => {
                cfg.duration_ms = Some(get(i)?.parse().map_err(|_| "duration must be ms")?);
                i += 2;
            }
            "--json-out" => {
                json_out = Some(get(i)?);
                i += 2;
            }
            "--wire-log" => {
                cfg.wire_log = Some(get(i)?);
                i += 2;
            }
            "--device" => {
                cfg.want_device = get(i)?;
                i += 2;
            }
            "--device-id" => {
                let raw = get(i)?;
                let digits = raw.trim_start_matches("0x").trim_start_matches("0X");
                cfg.want_device_id =
                    u32::from_str_radix(digits, 16).map_err(|_| "device-id must be hex")?;
                i += 2;
            }
            "--no-pdh" => {
                cfg.pdh_cross_check = false;
                i += 1;
            }
            "--pdh-instance" => {
                cfg.pdh_instance = Some(get(i)?);
                i += 2;
            }
            "--disable" => {
                // Comma list of cpu,ram,gpu,vram: reported unavailable ("operator-disabled").
                for name in get(i)?.split(',') {
                    let n = name.trim().to_ascii_lowercase();
                    if !["cpu", "ram", "gpu", "vram"].contains(&n.as_str()) {
                        return Err(format!(
                            "--disable: `{n}` is not one of cpu, ram, gpu, vram"
                        ));
                    }
                    if !cfg.disable.contains(&n) {
                        cfg.disable.push(n);
                    }
                }
                i += 2;
            }
            other => return Err(format!("unrecognised option `{other}`")),
        }
    }
    if cfg.interval_ms == 0 {
        return Err("interval must be > 0".into());
    }
    Ok(Opts { cmd, cfg, json_out })
}

fn main() {
    let opts = match parse() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            exit(2);
        }
    };

    let mut svc = Service::new(opts.cfg.clone());
    println!(
        "pcmon {} - ADLX {}, DXGI {}, PDH {}",
        opts.cmd,
        match &svc.adlx_error {
            None => "open".to_string(),
            Some(e) => format!("unavailable ({e})"),
        },
        match &svc.dxgi_error {
            None => "matched".to_string(),
            Some(e) => format!("unavailable ({e})"),
        },
        match &svc.pdh_error {
            None => "cross-check active".to_string(),
            Some(e) => format!("off ({e})"),
        }
    );
    if let Some(port) = &opts.cfg.com {
        match &svc.link_error {
            None => println!("port {port} open at {} baud, HELLO sent", opts.cfg.baud),
            Some(e) => println!("port {port} unavailable: {e} - sampling anyway"),
        }
    }

    let summary = svc.run();
    println!(
        "ticks {} - sent {} - send failures {} - reconnects {}",
        summary.ticks, summary.sent, summary.send_failures, summary.reconnects
    );
    let s = &summary.snapshot;
    println!(
        "final: cpu {} | ram {} | gpu {} | vram {}",
        s.cpu
            .value
            .map(|v| format!("{}.%", v as f64 / 10.0))
            .unwrap_or_else(|| format!("-- ({})", s.cpu.reason.as_deref().unwrap_or("?"))),
        s.ram
            .value
            .map(|(u, t)| format!("{u}/{t} MiB"))
            .unwrap_or_else(|| format!("-- ({})", s.ram.reason.as_deref().unwrap_or("?"))),
        s.gpu
            .value
            .map(|v| format!("{}.%", v as f64 / 10.0))
            .unwrap_or_else(|| format!("-- ({})", s.gpu.reason.as_deref().unwrap_or("?"))),
        s.vram
            .value
            .map(|(u, t)| format!("{u}/{t} MiB"))
            .unwrap_or_else(|| format!("-- ({})", s.vram.reason.as_deref().unwrap_or("?"))),
    );
    if let (Some(a), Some(d)) = (s.vram.value, s.cross.dxgi_total_mib) {
        println!(
            "capacity: ADLX {} MiB, DXGI {} MiB, agreement {}%",
            a.1,
            d,
            s.cross
                .capacity_agreement_pct
                .map(|p| format!("{p:.3}"))
                .unwrap_or_else(|| "n/a".into())
        );
    }
    if let Some(p) = s.cross.pdh_used_mib {
        println!(
            "VRAM cross-check: ADLX {} MiB vs PDH dedicated usage {:.1} MiB",
            s.vram.value.map(|(u, _)| u).unwrap_or(0),
            p
        );
    }
    if let Some(id) = &s.gpu_identity {
        println!("adapter: {id}");
    }

    if let Some(path) = &opts.json_out {
        match std::fs::write(path, summary.to_json()) {
            Ok(()) => println!("wrote {path}"),
            Err(e) => {
                eprintln!("could not write {path}: {e}");
                exit(2);
            }
        }
    }

    // A host-only sample run is only useful if at least the CPU and RAM metrics made it
    // through; ADLX-dependent metrics may legitimately be down.
    let live = summary.snapshot.live_count();
    if live < 2 {
        eprintln!("only {live}/4 metrics live - check ADLX and the CPU/RAM collectors");
        exit(1);
    }
}
