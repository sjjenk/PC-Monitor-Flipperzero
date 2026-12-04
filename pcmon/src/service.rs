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
use crate::collect::{
    adlx::Adlx, cpu::CpuCollector, dxgi, dxgi::Adapter, gpu, mem::MemCollector, pdh, vram,
};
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
    /// Metrics the operator switched off (`cpu`, `ram`, `gpu`, `vram`). They are still
    /// collected but reported unavailable with the reason `operator-disabled`, which is how
    /// hardware gate C6 produces one genuinely absent metric through the real host path.
    pub disable: Vec<String>,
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
            disable: Vec::new(),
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

/// A percentage x10 may go on the wire only in `0..=1000`; `0xFFFF` is never a measurement.
fn check_pct_wire(x10: u16) -> bool {
    x10 <= 1000 && !crate::availability::is_sentinel_u16(x10 as u32)
}

/// Wire name of the reason recorded for a metric the operator switched off (`--disable`).
pub const OPERATOR_DISABLED: &str = "operator-disabled";

fn pair(
    av: &Availability<vram::Reading>,
    source: crate::availability::Source,
) -> Metric<(u16, u16)> {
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
    /// True from a failed send until the port is reopened: the port was lost, not just absent
    /// at start. Used to count a genuine reconnect and to retry every tick.
    dropped: bool,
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
                            for p in counters
                                .usage_paths
                                .iter()
                                .chain(counters.size_paths.iter())
                            {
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
            dropped: false,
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

    /// Whether the port is currently open (test and diagnostics hook).
    pub fn link_open(&self) -> bool {
        self.link.is_some()
    }

    /// One sampling pass. Never fails: each metric carries its own outcome.
    pub fn tick(&mut self) -> Snapshot {
        self.ticks += 1;
        self.ensure_adlx();

        use crate::availability::Source;
        // CPU and RAM do not depend on ADLX at all.
        let cpu_av = self.cpu.sample();
        let mem_av = self.mem.sample();

        let no_adlx = || {
            Availability::<f64>::Down(Unavailable::NotPresent(
                self.adlx_error
                    .clone()
                    .unwrap_or_else(|| "ADLX not open".into()),
            ))
        };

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
                self.adlx_error
                    .clone()
                    .unwrap_or_else(|| "ADLX not open".into()),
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
                            None => {
                                self.pdh_note = format!(
                                    "unbound: ADLX capacity unavailable; instances {}",
                                    usage
                                        .iter()
                                        .map(|(_, i, _)| i.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            }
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
            Availability::Live { value, .. } => {
                match check_used_total(value.used_total_mib().0, value.used_total_mib().1) {
                    Ok(p) => Metric::live(p, mem_source),
                    Err(e) => Metric::down(Some(e.to_string())),
                }
            }
            Availability::Down(r) => Metric::down(Some(r.to_string())),
        };

        s.gpu = scaled(&gpu_av, Source::Adlx, |v| check_pct_x10(*v));
        s.vram = pair(&vram_av, Source::Adlx);

        for name in &self.cfg.disable {
            match name.as_str() {
                "cpu" => s.cpu = Metric::down(Some(OPERATOR_DISABLED.into())),
                "ram" => s.ram = Metric::down(Some(OPERATOR_DISABLED.into())),
                "gpu" => s.gpu = Metric::down(Some(OPERATOR_DISABLED.into())),
                "vram" => s.vram = Metric::down(Some(OPERATOR_DISABLED.into())),
                _ => {}
            }
        }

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

    /// Build the TELEM payload for a snapshot (protocol `src_flags_m2`).
    ///
    /// Each metric is judged on its own: its presence bit (`src_m2::*_PRESENT`) is set only
    /// when the snapshot marks it available, holds a value, **and** the value passes the
    /// wire validity rules again here (defence in depth - a bad number from upstream becomes
    /// "absent", never a frame). An absent metric's bytes stay zero. The ADLX source bits
    /// are set only for a metric whose source is ADLX and whose presence bit is set; CPU and
    /// RAM have no source bit. One metric's presence is never inferred from another's.
    ///
    /// `SRC_FLAG_STRATA_DOWN` stays set (no Strata telemetry exists in M2) and
    /// `SRC_FLAG_STRATA_NO_KEY` is never used for a system metric. All `strata_*` fields stay
    /// zero, so the Strata screen cannot become populated from system data.
    ///
    /// When **no** metric is valid the frame is **byte-identical** to the M5 liveness
    /// placeholder, which `tools/m5_sink_test.py::check_placeholder` requires
    /// (`payload[1:34]` all zero, `src_flags == SRC_FLAG_STRATA_DOWN`).
    pub fn telem_from(s: &Snapshot) -> Telem {
        use crate::availability::Source;
        use proto::src_m2;

        let adlx = Source::Adlx.as_str();
        let mut t = Telem::placeholder(s.seq);
        let mut flags = proto::src_flag::STRATA_DOWN;

        if s.cpu.available {
            if let Some(v) = s.cpu.value {
                if check_pct_wire(v) {
                    t.cpu_x10 = v;
                    flags |= src_m2::CPU_PRESENT;
                }
            }
        }
        if s.ram.available {
            if let Some((u, tt)) = s.ram.value {
                if check_used_total(u as u64, tt as u64).is_ok() {
                    t.ram_used_mib = u;
                    t.ram_total_mib = tt;
                    flags |= src_m2::RAM_PRESENT;
                }
            }
        }
        if s.gpu.available {
            if let Some(v) = s.gpu.value {
                if check_pct_wire(v) {
                    t.gpu_gfx_x10 = v;
                    flags |= src_m2::GPU_PRESENT;
                    if s.gpu.source == Some(adlx) {
                        flags |= src_m2::GPU_ADLX;
                    }
                }
            }
        }
        if s.vram.available {
            if let Some((u, tt)) = s.vram.value {
                if check_used_total(u as u64, tt as u64).is_ok() {
                    t.vram_used_mib = u;
                    t.vram_total_mib = tt;
                    flags |= src_m2::VRAM_PRESENT;
                    if s.vram.source == Some(adlx) {
                        flags |= src_m2::VRAM_ADLX;
                    }
                }
            }
        }

        if flags & src_m2::PRESENCE == 0 {
            // Nothing valid: the unchanged liveness placeholder.
            return Telem::placeholder(s.seq);
        }
        t.strata_state = s.strata_state;
        t.src_flags = flags;
        t
    }

    /// One link step: (re)open the port if needed, send this tick's TELEM, then drain what the
    /// Flipper sent back into the wire log. Returns whether a TELEM went out. Safe to call with
    /// no port configured or no device attached: it just returns false and keeps the error.
    pub fn pump_link(&mut self, s: &Snapshot) -> bool {
        let went = self.publish(s);
        if went {
            self.dropped = false;
        }
        // A read error means the device went away even if a write was still accepted by the
        // driver: drop the handle so the next tick reopens it instead of writing into the void.
        if self
            .link
            .as_ref()
            .map(|l| l.read_error.is_some())
            .unwrap_or(false)
        {
            self.link = None;
            self.dropped = true;
            self.log.event("read failed, port will be reopened");
            return went;
        }
        if let Some(l) = self.link.as_mut() {
            for f in l.poll() {
                // Log the frame the Flipper actually sent (re-framed byte-exact from the
                // CRC-verified payload), not an empty record: the device's own PING bytes are
                // the hardware-receipt evidence.
                match &f {
                    Ok(i) => {
                        let bytes = proto::build_frame(i.msg_type, &i.payload).unwrap_or_default();
                        self.log.frame("rx", i.msg_type, &bytes);
                    }
                    Err(e) => self.log.event(&format!("rx parse error: {e:?}")),
                }
            }
        }
        went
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
                self.log.frame(
                    "tx",
                    proto::msg::TELEM,
                    &proto::build_frame(proto::msg::TELEM, &telem.to_payload())
                        .expect("36-byte TELEM"),
                );
                true
            }
            Err(e) => {
                self.link_error = Some(e);
                // Drop the port so the next tick tries to reopen it; sampling continues.
                if let Some(mut l) = self.link.take() {
                    l.read_error = None;
                }
                self.dropped = true;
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
            // A configured port is serviced EVERY tick, open or not. The previous code only
            // entered this branch while a link existed, so after one failed send (USB
            // unplugged) publish() dropped the link and nothing ever called ensure_link()
            // again: the companion kept sampling but never reconnected (hardware gate C13,
            // artifacts/m2/final_20261204/live_unplug_attempt2_FAIL_*).
            if self.cfg.com.is_some() {
                let was_dropped = self.dropped;
                if self.pump_link(&s) {
                    sent += 1;
                    if was_dropped {
                        reconnects += 1;
                    }
                } else {
                    send_failures += 1;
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
        assert!(
            second.cpu.available,
            "CPU must be live on the second tick: {:?}",
            second.cpu.reason()
        );
        assert!(
            second.ram.available,
            "RAM must be live: {:?}",
            second.ram.reason()
        );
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
        assert_eq!(
            t,
            Telem::placeholder(9),
            "must be the documented placeholder exactly"
        );
        assert_eq!(t.src_flags, proto::src_flag::STRATA_DOWN);
        assert_eq!(t.strata_state, 0);
        // Byte-exact against the M5 harness invariant (payload[1:34] all zero).
        let payload = t.to_payload();
        assert!(payload[1..34].iter().all(|b| *b == 0), "{}", hex(&payload));
    }

    #[test]
    fn a_partially_live_frame_is_never_mistaken_for_the_placeholder() {
        // Supersedes the pre-presence-bit version of this test, which asserted that a live
        // 0 % CPU encoded exactly like the placeholder (the documented trade-off while the
        // presence bits were not emitted). The intent - a partial frame is never the
        // placeholder - is kept and now also holds for a real 0 %.
        let mut s = Snapshot::fresh();
        s.cpu = Metric::live(0, crate::availability::Source::GetSystemTimes);
        let t = Service::telem_from(&s);
        assert_eq!(t.cpu_x10, 0);
        assert_eq!(
            t.src_flags,
            proto::src_flag::STRATA_DOWN | proto::src_m2::CPU_PRESENT
        );
        assert_ne!(t.to_payload(), Telem::placeholder(t.seq).to_payload());
        s.gpu = Metric::live(615, crate::availability::Source::Adlx);
        let t2 = Service::telem_from(&s);
        assert_eq!(t2.gpu_gfx_x10, 615);
        assert_ne!(t2.to_payload(), Telem::placeholder(t2.seq).to_payload());
    }

    // ---- M2 presence-bit encoding (Phase 3) --------------------------------------------

    use crate::availability::Source;
    use proto::{src_flag, src_m2};

    /// All four metrics live: CPU 12.5 %, RAM 14069/31910, GPU 61.5 %, VRAM 980/16304;
    /// CPU and RAM from Win32, GPU and VRAM from ADLX.
    fn full() -> Snapshot {
        let mut s = Snapshot::fresh();
        s.seq = 17;
        s.cpu = Metric::live(125, Source::GetSystemTimes);
        s.ram = Metric::live((14069, 31910), Source::GlobalMemoryStatusEx);
        s.gpu = Metric::live(615, Source::Adlx);
        s.vram = Metric::live((980, 16304), Source::Adlx);
        s
    }

    const ALL_FLAGS: u16 = src_flag::STRATA_DOWN | src_m2::ALL;

    /// Everything a frame must keep true regardless of which metrics are present.
    fn assert_system_only(t: &Telem) {
        assert_eq!(
            t.src_flags & src_flag::STRATA_NO_KEY,
            0,
            "NO_KEY must never mark a system metric"
        );
        assert_ne!(
            t.src_flags & src_flag::STRATA_DOWN,
            0,
            "Strata stays down in M2"
        );
        assert_eq!(t.src_flags & src_m2::RESERVED, 0);
        assert!(
            src_m2::contradictions(t.src_flags).is_empty(),
            "{:#06x}",
            t.src_flags
        );
        for (name, v) in [
            ("tok_s_x10", t.tok_s_x10),
            ("strata_ram_ws_mib", t.strata_ram_ws_mib),
            ("strata_ram_priv_mib", t.strata_ram_priv_mib),
            ("strata_gpu_x10", t.strata_gpu_x10),
            ("strata_vram_mib", t.strata_vram_mib),
            ("strata_disk_100mib", t.strata_disk_100mib),
            ("strata_rd_kibs", t.strata_rd_kibs),
            ("strata_wr_kibs", t.strata_wr_kibs),
            ("gpu_memact_x10", t.gpu_memact_x10),
            ("gpu_temp_c16", t.gpu_temp_c16),
        ] {
            assert_eq!(v, 0, "{name} must stay zero");
        }
    }

    #[test]
    fn t1_all_four_metrics_present() {
        let t = Service::telem_from(&full());
        assert_eq!(t.src_flags, ALL_FLAGS);
        assert_eq!(t.src_flags, 0x3F40);
        assert_eq!(
            (t.cpu_x10, t.ram_used_mib, t.ram_total_mib),
            (125, 14069, 31910)
        );
        assert_eq!(
            (t.gpu_gfx_x10, t.vram_used_mib, t.vram_total_mib),
            (615, 980, 16304)
        );
        assert_eq!(t.seq, 17);
        assert_system_only(&t);
        let a = proto::system_availability(true, &t);
        assert_eq!(
            a,
            proto::SystemAvail {
                cpu: true,
                ram: true,
                gpu: true,
                vram: true
            }
        );
    }

    /// One metric absent, the other three untouched and still available.
    fn one_absent(which: &str) -> Telem {
        let mut s = full();
        match which {
            "cpu" => s.cpu = Metric::down(Some("warming-up".into())),
            "ram" => s.ram = Metric::down(Some("api-failed".into())),
            "gpu" => s.gpu = Metric::down(Some("not-present: no adlx".into())),
            "vram" => s.vram = Metric::down(Some("identity-mismatch".into())),
            _ => unreachable!(),
        }
        Service::telem_from(&s)
    }

    #[test]
    fn t2_cpu_absent_others_present() {
        let t = one_absent("cpu");
        assert_eq!(t.src_flags, ALL_FLAGS & !src_m2::CPU_PRESENT);
        assert_eq!(t.cpu_x10, 0);
        assert_eq!(
            proto::system_availability(true, &t),
            proto::SystemAvail {
                cpu: false,
                ram: true,
                gpu: true,
                vram: true
            }
        );
        assert_system_only(&t);
    }

    #[test]
    fn t3_ram_absent_others_present() {
        let t = one_absent("ram");
        assert_eq!(t.src_flags, ALL_FLAGS & !src_m2::RAM_PRESENT);
        assert_eq!((t.ram_used_mib, t.ram_total_mib), (0, 0));
        assert_eq!(
            proto::system_availability(true, &t),
            proto::SystemAvail {
                cpu: true,
                ram: false,
                gpu: true,
                vram: true
            }
        );
        assert_system_only(&t);
    }

    #[test]
    fn t4_gpu_absent_others_present_and_no_adlx_source_bit() {
        let t = one_absent("gpu");
        // The GPU source bit goes with the GPU presence bit; the VRAM one is independent.
        assert_eq!(
            t.src_flags,
            ALL_FLAGS & !(src_m2::GPU_PRESENT | src_m2::GPU_ADLX)
        );
        assert_eq!(t.src_flags & src_m2::VRAM_ADLX, src_m2::VRAM_ADLX);
        assert_eq!(t.gpu_gfx_x10, 0);
        assert_eq!(
            proto::system_availability(true, &t),
            proto::SystemAvail {
                cpu: true,
                ram: true,
                gpu: false,
                vram: true
            }
        );
        assert_system_only(&t);
    }

    #[test]
    fn t5_vram_absent_others_present_and_no_adlx_source_bit() {
        let t = one_absent("vram");
        assert_eq!(
            t.src_flags,
            ALL_FLAGS & !(src_m2::VRAM_PRESENT | src_m2::VRAM_ADLX)
        );
        assert_eq!(t.src_flags & src_m2::GPU_ADLX, src_m2::GPU_ADLX);
        assert_eq!((t.vram_used_mib, t.vram_total_mib), (0, 0));
        assert_eq!(
            proto::system_availability(true, &t),
            proto::SystemAvail {
                cpu: true,
                ram: true,
                gpu: true,
                vram: false
            }
        );
        assert_system_only(&t);
    }

    #[test]
    fn t6_multiple_absent_leave_the_rest_live() {
        let mut s = full();
        s.cpu = Metric::down(Some("warming-up".into()));
        s.gpu = Metric::down(Some("not-present".into()));
        let t = Service::telem_from(&s);
        assert_eq!(
            t.src_flags,
            src_flag::STRATA_DOWN | src_m2::RAM_PRESENT | src_m2::VRAM_PRESENT | src_m2::VRAM_ADLX
        );
        assert_eq!(
            proto::system_availability(true, &t),
            proto::SystemAvail {
                cpu: false,
                ram: true,
                gpu: false,
                vram: true
            }
        );
        // The frame is not the placeholder: two real metrics are in it.
        assert_ne!(t.to_payload(), Telem::placeholder(t.seq).to_payload());
        assert_system_only(&t);
    }

    #[test]
    fn t7_all_absent_is_exactly_the_placeholder() {
        let mut s = Snapshot::fresh();
        s.seq = 3;
        let t = Service::telem_from(&s);
        assert_eq!(t, Telem::placeholder(3));
        assert_eq!(t.src_flags, 0x0040);
        assert!(t.to_payload()[1..34].iter().all(|b| *b == 0));
        // Snapshot says "available" but every value is invalid -> still the placeholder.
        let mut bad = Snapshot::fresh();
        bad.seq = 3;
        bad.cpu = Metric::live(0xFFFF, Source::GetSystemTimes);
        bad.ram = Metric::live((5, 4), Source::GlobalMemoryStatusEx);
        bad.gpu = Metric::live(1001, Source::Adlx);
        bad.vram = Metric::live((0xFFFF, 0xFFFF), Source::Adlx);
        assert_eq!(Service::telem_from(&bad), Telem::placeholder(3));
    }

    #[test]
    fn t8_a_valid_zero_percent_cpu_is_present_not_unavailable() {
        let mut s = Snapshot::fresh();
        s.cpu = Metric::live(0, Source::GetSystemTimes);
        let t = Service::telem_from(&s);
        assert_eq!(t.cpu_x10, 0);
        assert_ne!(t.src_flags & src_m2::CPU_PRESENT, 0);
        let a = proto::system_availability(true, &t);
        assert!(a.cpu, "0 % must display as 0, not --");
        assert!(
            !a.ram && !a.gpu && !a.vram,
            "no other metric may be implied"
        );
        // It differs from an all-absent frame by the presence bit.
        assert_ne!(
            t.to_payload(),
            Service::telem_from(&Snapshot::fresh()).to_payload()
        );
    }

    #[test]
    fn t9_a_valid_zero_percent_gpu_is_present_and_adlx_sourced() {
        let mut s = Snapshot::fresh();
        s.gpu = Metric::live(0, Source::Adlx);
        let t = Service::telem_from(&s);
        assert_eq!(t.gpu_gfx_x10, 0);
        assert_eq!(
            t.src_flags,
            src_flag::STRATA_DOWN | src_m2::GPU_PRESENT | src_m2::GPU_ADLX
        );
        let a = proto::system_availability(true, &t);
        assert!(a.gpu && !a.cpu && !a.ram && !a.vram);
    }

    #[test]
    fn t10_used_greater_than_total_is_rejected() {
        let mut s = full();
        s.ram = Metric::live((32000, 31910), Source::GlobalMemoryStatusEx);
        s.vram = Metric::live((16305, 16304), Source::Adlx);
        let t = Service::telem_from(&s);
        assert_eq!(
            t.src_flags & (src_m2::RAM_PRESENT | src_m2::VRAM_PRESENT | src_m2::VRAM_ADLX),
            0
        );
        assert_eq!(
            (
                t.ram_used_mib,
                t.ram_total_mib,
                t.vram_used_mib,
                t.vram_total_mib
            ),
            (0, 0, 0, 0)
        );
        // CPU and GPU are untouched by the bad pairs.
        assert_ne!(t.src_flags & src_m2::CPU_PRESENT, 0);
        assert_ne!(t.src_flags & src_m2::GPU_PRESENT, 0);
    }

    #[test]
    fn t11_zero_total_is_rejected() {
        let mut s = full();
        s.ram = Metric::live((0, 0), Source::GlobalMemoryStatusEx);
        s.vram = Metric::live((0, 0), Source::Adlx);
        let t = Service::telem_from(&s);
        assert_eq!(
            t.src_flags & (src_m2::RAM_PRESENT | src_m2::VRAM_PRESENT),
            0
        );
        assert_eq!(t.src_flags & src_m2::VRAM_ADLX, 0);
    }

    #[test]
    fn t12_the_ffff_sentinel_is_never_a_measurement() {
        let mut s = full();
        s.cpu = Metric::live(0xFFFF, Source::GetSystemTimes);
        s.ram = Metric::live((0xFFFF, 0xFFFF), Source::GlobalMemoryStatusEx);
        s.vram = Metric::live((100, 0xFFFF), Source::Adlx);
        s.gpu = Metric::live(0xFFFF, Source::Adlx);
        assert_eq!(
            Service::telem_from(&s),
            Telem::placeholder(17),
            "every metric was a sentinel"
        );
        // Firmware mirror: even a forged frame with presence set is rejected.
        let forged = Telem {
            cpu_x10: 0xFFFF,
            ram_used_mib: 0xFFFF,
            ram_total_mib: 0xFFFF,
            gpu_gfx_x10: 0xFFFF,
            vram_used_mib: 0xFFFF,
            vram_total_mib: 0xFFFF,
            src_flags: ALL_FLAGS,
            ..Telem::default()
        };
        assert_eq!(
            proto::system_availability(true, &forged),
            proto::SystemAvail {
                cpu: false,
                ram: false,
                gpu: false,
                vram: false
            }
        );
    }

    #[test]
    fn t13_values_above_the_supported_limits_are_rejected() {
        // 100 GiB cannot ride a u16 MiB field: refused, not wrapped.
        assert!(check_used_total(
            crate::availability::mib(7 << 30),
            crate::availability::mib(100 << 30)
        )
        .is_err());
        assert!(check_used_total(70_000, 80_000).is_err());
        assert!(check_pct_x10(100.1).is_err());
        let mut s = full();
        s.gpu = Metric::live(1001, Source::Adlx); // 100.1 %
        s.cpu = Metric::live(1001, Source::GetSystemTimes);
        let t = Service::telem_from(&s);
        assert_eq!(
            t.src_flags & (src_m2::CPU_PRESENT | src_m2::GPU_PRESENT | src_m2::GPU_ADLX),
            0
        );
        // The limits themselves are valid.
        s.gpu = Metric::live(1000, Source::Adlx);
        assert_ne!(Service::telem_from(&s).src_flags & src_m2::GPU_PRESENT, 0);
        assert_eq!(check_used_total(65534, 65534), Ok((65534, 65534)));
    }

    #[test]
    fn t14_legacy_frames_keep_the_exact_m5_m5b_interpretation() {
        // The M5b harness fixture (ui_capture.telem_bytes): Strata healthy-ish, no bit 8..13.
        let legacy_ok = Telem {
            cpu_x10: 420,
            ram_used_mib: 12698,
            ram_total_mib: 32768,
            gpu_gfx_x10: 380,
            vram_used_mib: 12697,
            vram_total_mib: 16384,
            strata_state: 1,
            src_flags: 0x0009, // GPU_PMLOG | VRAM_DXGI: the old harness "ok" flags
            ..Telem::default()
        };
        assert!(!src_m2::is_m2_frame(legacy_ok.src_flags));
        assert_eq!(
            proto::system_availability(true, &legacy_ok),
            proto::SystemAvail {
                cpu: true,
                ram: true,
                gpu: true,
                vram: true
            }
        );
        // Legacy zero is a displayed 0 % (M5b U5b), exactly as before.
        let legacy_zero = Telem {
            src_flags: src_flag::STRATA_DOWN,
            gpu_gfx_x10: 0,
            ..legacy_ok
        };
        let a = proto::system_availability(true, &legacy_zero);
        assert!(a.cpu && a.gpu);
        // Strata-down and no-key legacy frames never touch system availability.
        for flags in [src_flag::STRATA_DOWN, src_flag::STRATA_NO_KEY, 0] {
            let t = Telem {
                src_flags: flags,
                ..legacy_ok
            };
            assert_eq!(
                proto::system_availability(true, &t),
                proto::SystemAvail {
                    cpu: true,
                    ram: true,
                    gpu: true,
                    vram: true
                },
                "flags {flags:#06x}"
            );
        }
        // And the placeholder the host sends when nothing is valid is still byte-exact.
        assert_eq!(
            Service::telem_from(&Snapshot::fresh()).to_payload(),
            Telem::placeholder(0).to_payload()
        );
    }

    #[test]
    fn t15_contradictory_source_and_presence_bits_follow_the_documented_rules() {
        // Rule: bits 12/13 never grant availability; presence governs.
        let base = Telem {
            gpu_gfx_x10: 500,
            vram_used_mib: 100,
            vram_total_mib: 200,
            ..Telem::default()
        };
        let adlx_only = Telem {
            src_flags: src_flag::STRATA_DOWN | src_m2::GPU_ADLX | src_m2::VRAM_ADLX,
            ..base
        };
        assert_eq!(src_m2::contradictions(adlx_only.src_flags).len(), 2);
        assert_eq!(
            proto::system_availability(true, &adlx_only),
            proto::SystemAvail {
                cpu: false,
                ram: false,
                gpu: false,
                vram: false
            },
            "a source bit must not make the metric available"
        );
        // Presence without a source bit is legal (source bits are informational).
        let present_only = Telem {
            src_flags: src_flag::STRATA_DOWN | src_m2::GPU_PRESENT | src_m2::VRAM_PRESENT,
            ..base
        };
        assert!(src_m2::contradictions(present_only.src_flags).is_empty());
        assert!(proto::system_availability(true, &present_only).gpu);
        assert!(proto::system_availability(true, &present_only).vram);
        // One presence bit never implies another.
        let cpu_only = Telem {
            src_flags: src_flag::STRATA_DOWN | src_m2::CPU_PRESENT,
            ..base
        };
        let a = proto::system_availability(true, &cpu_only);
        assert!(a.cpu && !a.ram && !a.gpu && !a.vram);
        // Reserved bits and NO_KEY on an M2 frame are contradictions named by the rules.
        assert!(!src_m2::contradictions(0xC000 | src_m2::CPU_PRESENT).is_empty());
        assert!(!src_m2::contradictions(src_flag::STRATA_NO_KEY | src_m2::CPU_PRESENT).is_empty());
        // The host never produces one of these, whatever the snapshot says.
        let mut s = full();
        s.gpu = Metric::live(615, Source::Pdh); // not ADLX -> present, but no source bit
        let t = Service::telem_from(&s);
        assert_ne!(t.src_flags & src_m2::GPU_PRESENT, 0);
        assert_eq!(
            t.src_flags & src_m2::GPU_ADLX,
            0,
            "source bit only for a genuinely ADLX metric"
        );
        assert!(src_m2::contradictions(t.src_flags).is_empty());
        for which in ["cpu", "ram", "gpu", "vram"] {
            assert!(src_m2::contradictions(one_absent(which).src_flags).is_empty());
        }
    }

    #[test]
    fn t16_sequence_wrap_and_crc_stay_correct_for_m2_frames() {
        let mut s = full();
        let mut frames = Vec::new();
        for i in 0..520u32 {
            s.seq = (i % 256) as u8;
            let mut t = Service::telem_from(&s);
            t.seq = s.seq;
            frames.extend(proto::build_frame(proto::msg::TELEM, &t.to_payload()).unwrap());
        }
        let mut buf = frames;
        let parsed = proto::parse_frames(&mut buf);
        assert!(buf.is_empty());
        assert_eq!(parsed.len(), 520);
        let mut last: Option<u8> = None;
        for p in parsed {
            let inc = p.expect("CRC must verify");
            let t = Telem::from_payload(&inc.payload).unwrap();
            assert_eq!(t.src_flags, ALL_FLAGS);
            if let Some(prev) = last {
                assert_eq!(proto::seq_classify(t.seq, prev), proto::SeqMove::InOrder);
            }
            last = Some(t.seq);
        }
    }

    #[test]
    fn t17_frame_size_and_field_offsets_are_unchanged() {
        let t = Service::telem_from(&full());
        let payload = t.to_payload();
        assert_eq!(payload.len(), proto::TELEM_PAYLOAD_LEN);
        let f = proto::build_frame(proto::msg::TELEM, &payload).unwrap();
        assert_eq!(f.len(), 43);
        assert_eq!(u16::from_be_bytes([f[4], f[5]]), 36);
        let at = |off: usize| u16::from_be_bytes([f[6 + off], f[6 + off + 1]]);
        assert_eq!(at(proto::off::CPU_X10), 125);
        assert_eq!(at(proto::off::RAM_USED_MIB), 14069);
        assert_eq!(at(proto::off::RAM_TOTAL_MIB), 31910);
        assert_eq!(at(proto::off::GPU_GFX_X10), 615);
        assert_eq!(at(proto::off::VRAM_USED_MIB), 980);
        assert_eq!(at(proto::off::VRAM_TOTAL_MIB), 16304);
        assert_eq!(at(proto::off::SRC_FLAGS), 0x3F40);
        assert_eq!(f[6 + proto::off::STRATA_STATE], 0);
        assert_eq!(*f.last().unwrap(), proto::crc8(&f[2..6 + 36]));
    }

    #[test]
    fn a_configured_but_absent_port_is_retried_every_tick_and_never_panics() {
        // Hardware gate C13 regression: after a lost port the loop must keep trying to reopen
        // it. With the port permanently absent every tick must (a) not panic, (b) report the
        // send as not delivered, (c) leave the open error visible, (d) leave the link closed.
        let mut svc = Service::new(Config {
            com: Some("COM99".into()),
            duration_ms: Some(0),
            pdh_cross_check: false,
            ..Config::default()
        });
        assert!(!svc.link_open());
        let s = full();
        for i in 0..3 {
            svc.link_error = None;
            assert!(
                !svc.pump_link(&s),
                "tick {i}: nothing can be delivered to an absent port"
            );
            assert!(!svc.link_open());
            let e = svc
                .link_error
                .clone()
                .expect("the open attempt must have been retried");
            assert!(
                e.contains("COM99"),
                "tick {i}: error should name the port: {e}"
            );
        }
    }

    #[test]
    fn no_port_configured_means_pump_link_is_never_asked_to_open_anything() {
        let mut svc = Service::new(Config {
            com: None,
            duration_ms: Some(0),
            pdh_cross_check: false,
            ..Config::default()
        });
        assert!(!svc.pump_link(&full()));
        assert!(
            svc.link_error.is_none(),
            "host-only runs must not invent a link error"
        );
    }

    #[test]
    fn operator_disabled_metrics_are_absent_and_say_why() {
        let mut svc = Service::new(Config {
            com: None,
            duration_ms: Some(0),
            pdh_cross_check: false,
            disable: vec!["cpu".into(), "vram".into()],
            ..Config::default()
        });
        svc.tick();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let s = svc.tick();
        for m in [&s.cpu.reason, &s.vram.reason] {
            assert_eq!(m.as_deref(), Some(OPERATOR_DISABLED));
        }
        assert!(!s.cpu.available && !s.vram.available);
        let t = Service::telem_from(&s);
        assert_eq!(
            t.src_flags & (src_m2::CPU_PRESENT | src_m2::VRAM_PRESENT | src_m2::VRAM_ADLX),
            0
        );
        // The other two stay independent of the disabled ones.
        assert_eq!(s.ram.available, t.src_flags & src_m2::RAM_PRESENT != 0);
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
        assert!(
            j.contains("\\\\GPU Adapter Memory"),
            "counter path not escaped: {j}"
        );
        let chars: Vec<char> = j.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == '\\' {
                assert!(
                    matches!(
                        chars.get(i + 1),
                        Some('\\') | Some('"') | Some('n') | Some('t') | Some('r') | Some('u')
                    ),
                    "invalid escape in: {j}"
                );
                i += 2;
            } else {
                i += 1;
            }
        }
    }
}
