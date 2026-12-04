//! The 1 Hz service: collectors -> snapshot -> transport.
//!
//! Design rules enforced here:
//! * every collector is sampled independently and a failure of one never stops the
//!   others (`tick` collects all four even when two are already down);
//! * ADLX is opened **once** per process (it is a process-global singleton) and retried
//!   with backoff if absent, so a machine without the AMD runtime still produces CPU and
//!   RAM at 1 Hz;
//! * the port is optional and reopens itself: the Flipper's monitor interface only
//!   exists while the app is running;
//! * collection continues while disconnected.

use crate::availability::{check_pct_x10, check_used_total, Availability, Unavailable};
use crate::collect::{adlx::Adlx, cpu::CpuCollector, dxgi, dxgi::Adapter, gpu, mem::MemCollector, pdh, vram};
use crate::proto::{self, Telem};
use crate::snapshot::{self, Metric, Shared, Snapshot};
use crate::transport::Link;
use crate::win::tick_ms;
use crate::wirelog::WireLog;

#[derive(Debug, Clone)]
pub struct Config {
    /// `None` means "sample but do not send" (host-only runs).
    pub com: Option<String>,
    pub baud: u32,
    pub interval_ms: u64,
    /// `None` means run until interrupted.
    pub duration_ms: Option<u64>,
    pub wire_log: Option<String>,
    /// PCI identity to pin, as it appears in ADLX `PNPString`.
    pub want_device: String,
    /// Same device id as DXGI reports numerically.
    pub want_device_id: u32,
    pub pdh_cross_check: bool,
    /// Force the PDH `GPU Adapter Memory` instance to bind the cross-check to, e.g.
    /// `luid_0x00000000_0x000159e1_phys_0`. Needed when DXGI cannot supply a LUID.
    pub pdh_instance: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            com: None,
            // Matches the accepted M5/M5b harnesses, which open the port at 9600.
            baud: 9600,
            interval_ms: 1000,
            duration_ms: None,
            wire_log: None,
            want_device: "DEV_7590".into(),
            want_device_id: 0x7590,
            pdh_cross_check: true,
            pdh_instance: None,
        }
    }
}

/// Turn an `Availability` plus a wire-scaling check into a snapshot field. A value that
/// fails the scaling check becomes unavailable with the reason - never a clamped number.
fn scaled<T, F>(av: &Availability<T>, source: crate::availability::Source, f: F) -> Metric<u16>
where
    F: FnOnce(&T) -> Result<u16, Unavailable>,
{
    match av {
        Availability::Live { value, .. } => match f(value) {
            Ok(v) => Metric::live(v, source),
            Err(e) => Metric::down(Some(e.to_string())),
        },
        Availability::Down(r) => Metric::down(Some(r.to_string())),
    }
}

fn pair(av: &Availability<vram::Reading>, source: crate::availability::Source) -> Metric<(u16, u16)> {
    match av {
        Availability::Live { value, .. } => {
            match check_used_total(value.used_mib as u64, value.total_mib as u64) {
                Ok(p) => Metric::live(p, source),
                Err(e) => Metric::down(Some(e.to_string())),
            }
        }
        Availability::Down(r) => Metric::down(Some(r.to_string())),
    }
}

pub struct Service {
    cfg: Config,
    cpu: CpuCollector,
    mem: MemCollector,
    gpu: gpu::Collector,
    vram: vram::Collector,
    adlx: Option<Adlx>,
    pub adlx_error: Option<String>,
    adlx_retry_after_ms: u64,
    dxgi: Option<Adapter>,
    pub dxgi_error: Option<String>,
    pdh: Option<pdh::Query>,
    /// The `Dedicated Usage` counter path bound to the pinned adapter, when one is bound.
    pdh_bound: Option<String>,
    /// How the binding was decided (identity, capacity match, or why it is ambiguous).
    pub pdh_note: String,
    pub pdh_last_mib: Option<f64>,
    pub pdh_error: Option<String>,
    link: Option<Link>,
    pub link_error: Option<String>,
    log: WireLog,
    pub snapshot: Snapshot,
    pub shared: Shared,
    pub ticks: u64,
}

impl Service {
    pub fn new(cfg: Config) -> Service {
        let log = WireLog::open(cfg.wire_log.as_deref());
        // DXGI identity first: it is what lets ADLX and PDH be tied to the same adapter.
        let (dxgi, dxgi_error) = match dxgi::find(cfg.want_device_id) {
            Ok(a) => (Some(a), None),
            Err(e) => (None, Some(e)),
        };
        let vram_collector = vram::Collector::new(dxgi.as_ref());

        // ADLX: one instance for the whole process, pinned by PCI identity.
        let (adlx, adlx_error) = match Adlx::open(&cfg.want_device) {
            Ok(mut a) => {
                let _ = a.begin(1000);
                (Some(a), None)
            }
            Err(e) => (None, Some(e)),
        };

        // PDH cross-check. Bound to the pinned adapter when an identity is available
        // (an explicit --pdh-instance, or a DXGI LUID where DXGI works). Without an
        // identity, every adapter instance is collected and the binding is attempted per
        // tick from the ADLX dedicated-size match; an ambiguous match is reported, never
        // guessed.
        let (pdh_q, pdh_bound, pdh_note, pdh_error) = if cfg.pdh_cross_check {
            let identity = cfg
                .pdh_instance
                .clone()
                .or_else(|| dxgi.as_ref().map(|a| a.luid.pdh_instance()));
            match pdh::AdapterCounters::discover(identity.as_deref()) {
                Err(e) => (None, None, String::new(), Some(e)),
                Ok(counters) => {
                    let bound = if counters.usage_paths.len() == 1 {
                        counters.usage_paths[0].clone()
                    } else {
                        String::new()
                    };
                    let note = counters.note.clone();
                    match pdh::Query::open() {
                        Err(e) => (None, None, note, Some(e)),
                        Ok(mut q) => {
                            let mut added = 0usize;
                            let mut add_errs = Vec::new();
                            for p in counters.usage_paths.iter().chain(counters.size_paths.iter()) {
                                match q.add(p) {
                                    Ok(_) => added += 1,
                                    Err(e) => add_errs.push(e),
                                }
                            }
                            if added == 0 {
                                (None, None, note, Some(add_errs.join("; ")))
                            } else {
                                let err = if add_errs.is_empty() {
                                    None
                                } else {
                                    Some(add_errs.join("; "))
                                };
                                (
                                    Some(q),
                                    if bound.is_empty() { None } else { Some(bound) },
                                    note,
                                    err,
                                )
                            }
                        }
                    }
                }
            }
        } else {
            (
                None,
                None,
                "PDH cross-check disabled by configuration".into(),
                None,
            )
        };

        let mut svc = Service {
            cfg,
            cpu: CpuCollector::new(),
            mem: MemCollector::new(),
            gpu: gpu::Collector::new(),
            vram: vram_collector,
            adlx,
            adlx_error,
            adlx_retry_after_ms: 0,
            dxgi,
            dxgi_error,
            pdh: pdh_q,
            pdh_bound,
            pdh_note,
            pdh_last_mib: None,
            pdh_error,
            link: None,
            link_error: None,
            log,
            snapshot: Snapshot::fresh(),
            shared: snapshot::shared(),
            ticks: 0,
        };
        if let Some(port) = svc.cfg.com.clone() {
            match Link::open(&port, svc.cfg.baud) {
                Ok(l) => {
                    svc.log.event(&format!("port {port} open, HELLO sent"));
                    svc.link = Some(l);
                }
                Err(e) => svc.link_error = Some(e),
            }
        }
        svc
    }

    /// Re-open ADLX if it was missing, at most once every 30 s.
    fn ensure_adlx(&mut self) {
        if self.adlx.is_some() {
            return;
        }
        let now = tick_ms();
        if now < self.adlx_retry_after_ms {
            return;
        }
        self.adlx_retry_after_ms = now + 30_000;
        match Adlx::open(&self.cfg.want_device) {
            Ok(mut a) => {
                let _ = a.begin(1000);
                self.gpu.reset();
                self.adlx_error = None;
                self.adlx = Some(a);
                self.log.event("ADLX opened");
            }
            Err(e) => self.adlx_error = Some(e),
        }
    }

    fn ensure_link(&mut self) {
        if self.link.is_some() {
            return;
        }
        let port = match self.cfg.com.clone() {
            Some(p) => p,
            None => return,
        };
        match Link::open(&port, self.cfg.baud) {
            Ok(l) => {
                self.link = Some(l);
                self.link_error = None;
                self.log.event(&format!("port {port} reopened, HELLO sent"));
            }
            Err(e) => self.link_error = Some(e),
        }
    }

    /// One sampling pass. Never fails: each metric carries its own outcome.
    pub fn tick(&mut self) -> Snapshot {
        self.ticks += 1;
        self.ensure_adlx();

        use crate::availability::Source;
        // CPU and RAM do not depend on ADLX at all.
        let cpu_av = self.cpu.sample();
        let mem_av = self.mem.sample();

        let no_adlx = || Availability::<f64>::Down(Unavailable::NotPresent(
            self.adlx_error
                .clone()
                .unwrap_or_else(|| "ADLX not open".into()),
        ));

        let gpu_av = match self.adlx.as_mut() {
            Some(a) => self.gpu.sample(a),
            None => no_adlx(),
        };

        let vram_av = match self.adlx.as_mut() {
            Some(a) => {
                let av = self.vram.sample(a);
                av
            }
            None => Availability::<vram::Reading>::Down(Unavailable::NotPresent(
                self.adlx_error.clone().unwrap_or_else(|| "ADLX not open".into()),
            )),
        };

        // PDH cross-check, independent of everything above. The query is taken out of
        // self so the ADLX capacity used for binding can be read while collecting.
        if let Some(mut q) = self.pdh.take() {
            const MIB: f64 = 1024.0 * 1024.0;
            let usage_tail = format!("\\{}", pdh::DEDICATED_USAGE);
            let size_tail = format!("\\{}", pdh::DEDICATED_SIZE);
            match q.collect() {
                Err(e) => self.pdh_error = Some(e),
                Ok(()) => {
                    let mut usage: Vec<(String, String, Result<f64, String>)> = Vec::new();
                    let mut sizes: Vec<(String, f64)> = Vec::new();
                    for (path, result) in q.values() {
                        let instance = pdh::instance_of_path(&path).unwrap_or("?").to_string();
                        if path.ends_with(&usage_tail) {
                            usage.push((path, instance, result));
                        } else if path.ends_with(&size_tail) {
                            if let Ok(v) = result {
                                sizes.push((instance, v / MIB));
                            }
                        }
                    }

                    // Bind by capacity when no adapter identity was available. A unique
                    // dedicated-size match against ADLX is evidence; several matches is
                    // ambiguity and must be reported, not resolved by guessing.
                    if self.pdh_bound.is_none() {
                        match self.adlx.as_ref().map(|a| a.info.total_vram_mib as f64) {
                            None => self.pdh_note = format!(
                                "unbound: ADLX capacity unavailable; instances {}",
                                usage.iter().map(|(_, i, _)| i.as_str()).collect::<Vec<_>>().join(", ")
                            ),
                            Some(total) => {
                                let hits: Vec<&(String, f64)> = sizes
                                    .iter()
                                    .filter(|(_, mib)| (mib - total).abs() / total <= 0.01)
                                    .collect();
                                match hits.len() {
                                    1 => {
                                        if let Some((path, instance, _)) = usage.iter().find(|(_, i, _)| {
                                            i.eq_ignore_ascii_case(&hits[0].0)
                                        }) {
                                            self.pdh_bound = Some(path.clone());
                                            self.pdh_note = format!(
                                                "bound by capacity match: {instance} (PDH dedicated \
                                                 size {:.0} MiB vs ADLX {:.0} MiB)",
                                                hits[0].1, total
                                            );
                                        }
                                    }
                                    0 => self.pdh_note = if sizes.is_empty() {
                                        // Measured here: the GPU Adapter Memory object has
                                        // no capacity counter, so capacity cannot bind
                                        // anything and saying so is the whole result.
                                        format!(
                                            "unbound: PDH offers no capacity counter to match \
                                             against ADLX's {:.0} MiB",
                                            total
                                        )
                                    } else {
                                        format!(
                                            "unbound: no PDH instance within 1% of ADLX {:.0} MiB (sizes: {})",
                                            total,
                                            sizes.iter().map(|(i, m)| format!("{i}={m:.0}")).collect::<Vec<_>>().join(", ")
                                        )
                                    },
                                    n => self.pdh_note = format!(
                                        "unbound: {n} PDH instances within 1% of ADLX {:.0} MiB, not guessing",
                                        total
                                    ),
                                }
                            }
                        }
                    }

                    match self.pdh_bound.clone() {
                        Some(path) => match usage.iter().find(|(p, _, _)| *p == path) {
                            Some((_, _, Ok(v))) => {
                                // Measured unit for this counter on this machine is bytes.
                                self.pdh_last_mib = Some(v / MIB);
                                self.pdh_error = None;
                            }
                            Some((_, _, Err(e))) => self.pdh_error = Some(e.clone()),
                            None => self.pdh_error = Some(format!("{path}: missing from query")),
                        },
                        // Nothing bound: report every reading, claim none of them.
                        None => {
                            self.pdh_last_mib = None;
                            self.pdh_error = Some(format!(
                                "unbound readings: {}",
                                usage
                                    .iter()
                                    .map(|(_, i, r)| format!(
                                        "{i}={}",
                                        r.as_ref()
                                            .map(|x| format!("{:.1} MiB", x / MIB))
                                            .unwrap_or_else(|e| e.clone())
                                    ))
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            ));
                        }
                    }
                }
            }
            self.pdh = Some(q);
        }

        let mut s = Snapshot::fresh();
        s.sampled_at_ms = tick_ms();
        s.host_uptime_ms = s.sampled_at_ms;
        s.seq = self.link.as_ref().map(|l| l.seq).unwrap_or(0);
        // Strata collectors are M3; the byte stays "not measured" and the
        // SRC_FLAG_STRATA_DOWN bit carries the fact that Strata is not running.
        s.strata_state = 0;

        let cpu_source = cpu_av.source().unwrap_or(Source::GetSystemTimes);
        s.cpu = scaled(&cpu_av, cpu_source, |v| check_pct_x10(*v));

        let mem_source = mem_av.source().unwrap_or(Source::GlobalMemoryStatusEx);
        s.ram = match &mem_av {
            Availability::Live { value, .. } => match check_used_total(
                value.used_total_mib().0,
                value.used_total_mib().1,
            ) {
                Ok(p) => Metric::live(p, mem_source),
                Err(e) => Metric::down(Some(e.to_string())),
            },
            Availability::Down(r) => Metric::down(Some(r.to_string())),
        };

        s.gpu = scaled(&gpu_av, Source::Adlx, |v| check_pct_x10(*v));
        s.vram = pair(&vram_av, Source::Adlx);

        if let Some(a) = self.adlx.as_ref() {
            s.gpu_identity = Some(a.info.pnp.clone());
            s.adlx_version = Some(format!(
                "{}.{}.{}.{}",
                (a.full_version >> 48) & 0xFFFF,
                (a.full_version >> 32) & 0xFFFF,
                (a.full_version >> 16) & 0xFFFF,
                a.full_version & 0xFFFF
            ));
        }
        s.cross.dxgi_total_mib = self.dxgi.as_ref().map(|a| a.dedicated_video_mib);
        s.cross.pdh_used_mib = self.pdh_last_mib;
        s.cross.pdh_instance = self
            .pdh_bound
            .as_deref()
            .and_then(pdh::instance_of_path)
            .map(str::to_string);
        s.cross.pdh_delta_mib = match (self.pdh_last_mib, s.vram.value) {
            (Some(p), Some((used, _))) => Some((p - used as f64).abs()),
            _ => None,
        };
        s.cross.capacity_agreement_pct = self.vram.capacity_agreement_pct;
        // Spelled out rather than Debug-formatted, and no dangling labels: this string
        // lands inside a JSON field, and `Some("...")` nesting or an empty
        // "pdh binding:" made the evidence hard to read.
        let mut parts: Vec<String> = Vec::new();
        if let Some(e) = &self.dxgi_error {
            parts.push(format!("dxgi unavailable: {e}"));
        }
        if let Some(e) = &self.pdh_error {
            parts.push(format!("pdh: {e}"));
        }
        if let Some(e) = &self.adlx_error {
            parts.push(format!("adlx unavailable: {e}"));
        }
        if !self.pdh_note.is_empty() {
            parts.push(format!("pdh binding: {}", self.pdh_note));
        }
        let head = match (&self.dxgi_error, &self.pdh_error, &self.adlx_error) {
            (None, None, None) => {
                "ADLX primary; DXGI capacity and PDH dedicated usage recorded as independent cross-checks"
            }
            _ => "cross-checks partial",
        };
        s.cross.note = if parts.is_empty() {
            head.to_string()
        } else {
            format!("{head}: {}", parts.join(" | "))
        };

        self.snapshot = s.clone();
        if let Ok(mut g) = self.shared.lock() {
            *g = s.clone();
        }
        self.log.sample(&s.to_json());
        s
    }

    /// Build the TELEM payload for a snapshot.
    ///
    /// The M2 presence bits (`src_m2::*`) are deliberately **not** set yet: the firmware
    /// parser that honours them lands in the protocol change that follows this crate.
    /// Until then an unavailable metric is encoded as 0, which the firmware's own range
    /// rules already render as `--`.
    ///
    /// When nothing is available the frame must be **byte-identical** to the M5 liveness
    /// placeholder, because that is the shape the protocol defines as "producer's own
    /// frame, never a measurement" and the shape `tools/m5_sink_test.py::check_placeholder`
    /// asserts (`payload[1:34]` all zero, `src_flags == SRC_FLAG_STRATA_DOWN`). So the
    /// strata byte is left at 0 rather than copied in.
    pub fn telem_from(s: &Snapshot) -> Telem {
        if s.all_down() {
            return Telem::placeholder(s.seq);
        }
        let mut t = Telem::placeholder(s.seq);
        t.strata_state = s.strata_state;
        if let Some(v) = s.cpu.value {
            t.cpu_x10 = v;
        }
        if let Some((u, tt)) = s.ram.value {
            t.ram_used_mib = u;
            t.ram_total_mib = tt;
        }
        if let Some(v) = s.gpu.value {
            t.gpu_gfx_x10 = v;
        }
        if let Some((u, tt)) = s.vram.value {
            t.vram_used_mib = u;
            t.vram_total_mib = tt;
        }
        t
    }

    /// Send the current snapshot if a port is open. Returns whether it went out.
    pub fn publish(&mut self, s: &Snapshot) -> bool {
        self.ensure_link();
        let link = match self.link.as_mut() {
            Some(l) => l,
            None => return false,
        };
        let mut telem = Service::telem_from(s);
        match link.send_telem(&mut telem) {
            Ok(()) => {
                self.log.frame("tx", proto::msg::TELEM, &proto::build_frame(proto::msg::TELEM, &telem.to_payload()).expect("36-byte TELEM"));
                true
            }
            Err(e) => {
                self.link_error = Some(e);
                // Drop the port so the next tick tries to reopen it; sampling continues.
                if let Some(mut l) = self.link.take() {
                    l.read_error = None;
                }
                self.log.event("send failed, port will be reopened");
                false
            }
        }
    }

    /// Run the loop. `duration_ms` from the config bounds the run.
    pub fn run(&mut self) -> Summary {
        let start = tick_ms();
        let mut next = start;
        let mut sent = 0u64;
        let mut send_failures = 0u64;
        let mut reconnects = 0u64;
        loop {
            let s = self.tick();
            if self.link.is_some() {
                if self.publish(&s) {
                    sent += 1;
                } else {
                    send_failures += 1;
                    reconnects += 1;
                }
                if let Some(l) = self.link.as_mut() {
                    for f in l.poll() {
                        self.log.frame("rx", f.as_ref().map(|i| i.msg_type).unwrap_or(0), &[]);
                    }
                }
            }
            if let Some(d) = self.cfg.duration_ms {
                if tick_ms().saturating_sub(start) >= d {
                    break;
                }
            }
            next += self.cfg.interval_ms;
            let now = tick_ms();
            if next > now {
                std::thread::sleep(std::time::Duration::from_millis(next - now));
            } else {
                next = now; // we fell behind; rebase instead of bursting
            }
        }
        Summary {
            ticks: self.ticks,
            sent,
            send_failures,
            reconnects,
            snapshot: self.snapshot.clone(),
            link_error: self.link_error.clone(),
            adlx_error: self.adlx_error.clone(),
            pdh_error: self.pdh_error.clone(),
            dxgi_error: self.dxgi_error.clone(),
        }
    }
}

/// What a bounded run produced.
#[derive(Debug, Clone)]
pub struct Summary {
    pub ticks: u64,
    pub sent: u64,
    pub send_failures: u64,
    pub reconnects: u64,
    pub snapshot: Snapshot,
    pub link_error: Option<String>,
    pub adlx_error: Option<String>,
    pub pdh_error: Option<String>,
    pub dxgi_error: Option<String>,
}

impl Summary {
    pub fn to_json(&self) -> String {
        let opt = |v: &Option<String>| match v {
            Some(s) => crate::json_string(s),
            None => "null".to_string(),
        };
        format!(
            "{{\n  \"ticks\": {},\n  \"sent\": {},\n  \"send_failures\": {},\n  \"reconnects\": {},\n  \"errors\": {{ \"link\": {}, \"adlx\": {}, \"pdh\": {}, \"dxgi\": {} }},\n  \"final_snapshot\": {}\n}}",
            self.ticks,
            self.sent,
            self.send_failures,
            self.reconnects,
            opt(&self.link_error),
            opt(&self.adlx_error),
            opt(&self.pdh_error),
            opt(&self.dxgi_error),
            self.snapshot.to_json()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_reports_every_metric_independently_and_never_panics() {
        let mut svc = Service::new(Config {
            com: None,
            duration_ms: Some(0),
            wire_log: None,
            pdh_cross_check: false,
            ..Config::default()
        });
        // Two ticks so the CPU first-sample rule is exercised.
        let first = svc.tick();
        assert!(first.cpu.reason().is_some() || first.cpu.available);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let second = svc.tick();
        assert!(second.cpu.available, "CPU must be live on the second tick: {:?}", second.cpu.reason());
        assert!(second.ram.available, "RAM must be live: {:?}", second.ram.reason());
        // GPU/VRAM may be down, but then they must carry a reason, never a zero.
        if !second.gpu.available {
            assert!(second.gpu.reason().is_some());
            assert_eq!(second.gpu.value, None);
        }
        assert!(second.gpu_identity.is_some() || second.gpu.reason().is_some());
        assert!(svc.ticks >= 2);
    }

    #[test]
    fn a_fully_down_snapshot_encodes_as_the_liveness_placeholder() {
        let mut s = Snapshot::fresh();
        s.seq = 9;
        let t = Service::telem_from(&s);
        assert_eq!(t, Telem::placeholder(9), "must be the documented placeholder exactly");
        assert_eq!(t.src_flags, proto::src_flag::STRATA_DOWN);
        assert_eq!(t.strata_state, 0);
        // Byte-exact against the M5 harness invariant (payload[1:34] all zero).
        let payload = t.to_payload();
        assert!(payload[1..34].iter().all(|b| *b == 0), "{}", hex(&payload));
    }

    #[test]
    fn a_partially_live_frame_is_never_mistaken_for_the_placeholder() {
        let mut s = Snapshot::fresh();
        s.cpu = Metric::live(0, crate::availability::Source::GetSystemTimes);
        let t = Service::telem_from(&s);
        // A real 0 % and an unavailable metric both encode 0 until the presence bits are
        // emitted; the point of this test is to keep that trade-off visible.
        assert_eq!(t.cpu_x10, 0);
        assert_eq!(t.src_flags, proto::src_flag::STRATA_DOWN);
        // Once any metric carries a number, the payload must differ from the placeholder.
        s.gpu = Metric::live(615, crate::availability::Source::Adlx);
        let t2 = Service::telem_from(&s);
        assert_eq!(t2.gpu_gfx_x10, 615);
        assert_ne!(t2.to_payload(), Telem::placeholder(t2.seq).to_payload());
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn summary_json_is_well_formed_enough_for_the_evidence_file() {
        let mut snap = Snapshot::fresh();
        snap.vram = Metric::live((979, 16304), crate::availability::Source::Adlx);
        snap.gpu_identity = Some("PCI\\VEN_1002&DEV_7590\\6&16604BAA".into());
        let s = Summary {
            ticks: 3,
            sent: 0,
            send_failures: 0,
            reconnects: 0,
            snapshot: snap,
            link_error: Some("CreateFileW failed".into()),
            adlx_error: None,
            pdh_error: Some("\\GPU Adapter Memory(luid_x)\\Dedicated Usage: no data".into()),
            dxgi_error: None,
        };
        let j = s.to_json();
        assert!(j.contains("\"ticks\": 3"));
        assert!(j.contains("CreateFileW failed"));
        assert!(j.matches('"').count() % 2 == 0, "unbalanced quotes in {j}");
        // Measured failure: pair metrics and Windows paths produced invalid JSON, so the
        // evidence file could not be parsed afterwards. Values are arrays and every
        // backslash is an escape pair.
        assert!(j.contains("\"value\": [979, 16304]"), "{j}");
        assert!(j.contains("PCI\\\\VEN_1002"), "identity not escaped: {j}");
        assert!(j.contains("\\\\GPU Adapter Memory"), "counter path not escaped: {j}");
        let chars: Vec<char> = j.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == '\\' {
                assert!(
                    matches!(chars.get(i + 1), Some('\\') | Some('"') | Some('n') | Some('t') | Some('r') | Some('u')),
                    "invalid escape in: {j}"
                );
                i += 2;
            } else {
                i += 1;
            }
        }
    }
}
