//! The shared telemetry snapshot.
//!
//! One snapshot per tick, published behind a mutex so the sampling thread and (later)
//! the send thread never share a mutable metric. Every field carries its own
//! availability, so a collector failure cannot make another metric look stale or zero.

use crate::availability::{Availability, Source};
use std::sync::{Arc, Mutex};

/// One metric as the snapshot holds it: available or not, value, named source, reason.
#[derive(Debug, Clone, PartialEq)]
pub struct Metric<T> {
    pub available: bool,
    pub value: Option<T>,
    pub source: Option<&'static str>,
    pub reason: Option<String>,
}

impl<T: Clone> Metric<T> {
    pub fn down(reason: Option<String>) -> Self {
        Metric {
            available: false,
            value: None,
            source: None,
            reason,
        }
    }

    pub fn live(value: T, source: Source) -> Self {
        Metric {
            available: true,
            value: Some(value),
            source: Some(source.as_str()),
            reason: None,
        }
    }

    /// The downtime reason, if any. Used by the CLI and the tests so a missing metric
    /// always has something nameable behind it.
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
}

impl<T: Clone> Default for Metric<T> {
    fn default() -> Self {
        Metric::down(Some("not-sampled-yet".into()))
    }
}

/// Adopt an `Availability` into a snapshot field, mapping the value on the way in.
pub fn metric<T: Clone, U: Clone, F: FnOnce(T) -> U>(a: &Availability<T>, map: F) -> Metric<U> {
    match a {
        Availability::Live { value, source } => Metric::live(map(value.clone()), *source),
        Availability::Down(r) => Metric::down(Some(r.to_string())),
    }
}

/// Independent readings that are recorded but never displayed, so the evidence can show
/// the primary numbers were checked against a second mechanism.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CrossCheck {
    pub dxgi_total_mib: Option<u64>,
    pub pdh_used_mib: Option<f64>,
    /// Which PDH `GPU Adapter Memory` instance the cross-check value came from, chosen
    /// by matching its reading against ADLX (the instance name carries the adapter LUID).
    pub pdh_instance: Option<String>,
    /// Absolute difference, in MiB, between the ADLX and PDH VRAM readings.
    pub pdh_delta_mib: Option<f64>,
    pub capacity_agreement_pct: Option<f64>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub sampled_at_ms: u64,
    pub seq: u8,
    /// CPU utilisation, wire-scaled x10.
    pub cpu: Metric<u16>,
    /// RAM used / total in MiB.
    pub ram: Metric<(u16, u16)>,
    /// GPU utilisation, wire-scaled x10.
    pub gpu: Metric<u16>,
    /// VRAM used / total in MiB.
    pub vram: Metric<(u16, u16)>,
    /// Strata state. M2 does not implement the Strata collectors (that is M3), so this
    /// stays 0 = "not measured"; the `SRC_FLAG_STRATA_DOWN` bit on the wire is what
    /// carries "Strata not installed / not running". Keeping the byte at 0 is also what
    /// keeps a fully-down frame byte-identical to the M5 liveness placeholder, which
    /// `tools/m5_sink_test.py::check_placeholder` requires (`payload[1:34]` all zero).
    pub strata_state: u8,
    /// PCI identity of the adapter the GPU/VRAM numbers came from.
    pub gpu_identity: Option<String>,
    pub cross: CrossCheck,
    /// Host uptime in ms, monotonic; used by the stability gate.
    pub host_uptime_ms: u64,
    /// ADLX runtime version as reported by the DLL, for provenance in the evidence.
    pub adlx_version: Option<String>,
}

impl Snapshot {
    pub fn fresh() -> Snapshot {
        Snapshot {
            sampled_at_ms: 0,
            seq: 0,
            cpu: Metric::default(),
            ram: Metric::default(),
            gpu: Metric::default(),
            vram: Metric::default(),
            strata_state: 0,
            gpu_identity: None,
            cross: CrossCheck::default(),
            host_uptime_ms: 0,
            adlx_version: None,
        }
    }

    pub fn live_count(&self) -> usize {
        [
            self.cpu.available,
            self.ram.available,
            self.gpu.available,
            self.vram.available,
        ]
        .iter()
        .filter(|a| **a)
        .count()
    }

    /// True when no metric is available: the frame that goes out is then exactly the
    /// M5 liveness placeholder, which is the honest representation of "nothing measured".
    pub fn all_down(&self) -> bool {
        self.live_count() == 0
    }

    /// One metric as JSON. `value` decides how the inner value is rendered, because a
    /// pair (`used`/`total`) must not be printed with Rust's tuple `Debug` - that writes
    /// `(979, 16304)`, which is not JSON.
    fn metric_json<T>(m: &Metric<T>, value: impl FnOnce(&T) -> String) -> String {
        let v = match &m.value {
            Some(x) => value(x),
            None => "null".to_string(),
        };
        format!(
            "{{ \"available\": {}, \"value\": {v}, \"source\": {}, \"reason\": {} }}",
            m.available,
            match m.source {
                Some(s) => crate::json_string(&format!("{s}")),
                None => "null".to_string(),
            },
            match &m.reason {
                Some(r) => crate::json_string(r),
                None => "null".to_string(),
            }
        )
    }

    /// Compact single-line JSON for the evidence file and the wire log.
    ///
    /// It must stay on one line: `WireLog` writes one JSON object per line, and a
    /// pretty-printed snapshot embedded in such a record splits it across lines, which
    /// makes the whole file unparseable. Measured on 2026-12-03 when the pretty writer
    /// was piped into `artifacts/m2/pcmon_wire.jsonl`.
    pub fn to_json(&self) -> String {
        let opt_u64 = |v: Option<u64>| match v {
            Some(x) => x.to_string(),
            None => "null".to_string(),
        };
        let opt_f64 = |v: Option<f64>| match v {
            Some(x) => format!("{x:.3}"),
            None => "null".to_string(),
        };
        format!(
            "{{ \"sampled_at_ms\": {}, \"seq\": {}, \"strata_state\": {}, \"cpu\": {}, \"ram\": {}, \"gpu\": {}, \"vram\": {}, \"gpu_identity\": {}, \"adlx_version\": {}, \"cross_check\": {{ \"dxgi_total_mib\": {}, \"pdh_used_mib\": {}, \"pdh_instance\": {}, \"pdh_delta_mib\": {}, \"capacity_agreement_pct\": {}, \"note\": {} }}, \"live_metrics\": {} }}",
            self.sampled_at_ms,
            self.seq,
            self.strata_state,
            Self::metric_json(&self.cpu, |v| v.to_string()),
            Self::metric_json(&self.ram, |v| format!("[{}, {}]", v.0, v.1)),
            Self::metric_json(&self.gpu, |v| v.to_string()),
            Self::metric_json(&self.vram, |v| format!("[{}, {}]", v.0, v.1)),
            match &self.gpu_identity {
                Some(s) => crate::json_string(s),
                None => "null".to_string(),
            },
            match &self.adlx_version {
                Some(s) => crate::json_string(s),
                None => "null".to_string(),
            },
            opt_u64(self.cross.dxgi_total_mib),
            opt_f64(self.cross.pdh_used_mib),
            match &self.cross.pdh_instance {
                Some(s) => crate::json_string(s),
                None => "null".to_string(),
            },
            opt_f64(self.cross.pdh_delta_mib),
            opt_f64(self.cross.capacity_agreement_pct),
            crate::json_string(&self.cross.note),
            self.live_count()
        )
    }
}

/// Thread-safe handle shared by the sampler and the sender.
pub type Shared = Arc<Mutex<Snapshot>>;

pub fn shared() -> Shared {
    Arc::new(Mutex::new(Snapshot::fresh()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_metric_field_names_its_source_or_its_reason() {
        let mut s = Snapshot::fresh();
        s.cpu = Metric::live(615, Source::GetSystemTimes);
        s.gpu = Metric::down(Some("not-present: no adlx".into()));
        let j = s.to_json();
        assert!(j.contains("\"source\": \"GetSystemTimes\""), "{j}");
        assert!(j.contains("not-present: no adlx"), "{j}");
        assert!(j.contains("\"available\": false"), "{j}");
    }

    #[test]
    fn adoption_keeps_value_and_source_or_reason() {
        let live: Availability<f64> = Availability::Live {
            value: 12.5,
            source: Source::Adlx,
        };
        assert_eq!(metric(&live, |v| (v * 10.0) as u16).value, Some(125));
        let down: Availability<f64> =
            Availability::Down(crate::availability::Unavailable::WarmingUp);
        let m = metric(&down, |v| v as u16);
        assert!(!m.available);
        assert_eq!(m.reason.as_deref(), Some("warming-up"));
    }

    #[test]
    fn all_down_means_the_frame_is_the_liveness_placeholder() {
        let s = Snapshot::fresh();
        assert!(s.all_down());
        assert_eq!(s.live_count(), 0);
        let mut s2 = s.clone();
        s2.ram = Metric::live((0, 0), Source::GlobalMemoryStatusEx);
        assert!(!s2.all_down());
    }

    #[test]
    fn json_output_uses_json_values_not_rust_debug() {
        // Measured failure: the sample evidence file was unparseable because a pair
        // metric printed as `(979, 16304)` and the PnP identity wrote raw backslashes.
        let mut s = Snapshot::fresh();
        s.vram = Metric::live((979, 16304), Source::Adlx);
        s.ram = Metric::live((14069, 31910), Source::GlobalMemoryStatusEx);
        s.gpu_identity = Some("PCI\\VEN_1002&DEV_7590\\6&16604BAA".into());
        s.cross.note = "bound by capacity match: \\GPU Adapter Memory(x)".into();
        let j = s.to_json();
        assert!(j.contains("\"value\": [979, 16304]"), "{j}");
        assert!(j.contains("\"value\": [14069, 31910]"), "{j}");
        assert!(
            !j.contains("(979, 16304)"),
            "tuple Debug leaked into JSON: {j}"
        );
        // Every backslash inside a JSON string must be doubled.
        assert!(j.contains("PCI\\\\VEN_1002"), "{j}");
        assert!(j.contains("\\\\GPU Adapter Memory"), "{j}");
    }

    #[test]
    fn to_json_stays_on_one_line_for_the_wire_log() {
        // Measured failure: the pretty-printed writer split every sample across lines,
        // so artifacts/m2/pcmon_wire.jsonl stopped being parseable JSONL.
        let mut s = Snapshot::fresh();
        s.ram = Metric::live((14069, 31910), Source::GlobalMemoryStatusEx);
        s.cross.note = "unbound: \\GPU Adapter Memory(luid_x) exposes no Dedicated Size".into();
        let j = s.to_json();
        assert!(!j.contains('\n'), "must be a single line: {j}");
        assert!(j.starts_with("{ ") && j.ends_with(" }"), "{j}");
    }

    #[test]
    fn snapshot_is_shareable_across_threads() {
        let s = shared();
        let s2 = s.clone();
        std::thread::spawn(move || {
            let mut g = s2.lock().unwrap();
            g.seq = 7;
        })
        .join()
        .unwrap();
        assert_eq!(s.lock().unwrap().seq, 7);
    }
}
