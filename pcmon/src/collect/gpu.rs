//! GPU utilisation collector - **ADLX only**.
//!
//! There is no fallback source by design: if ADLX is absent, the pinned adapter cannot
//! be verified, or the query fails, the metric is unavailable and the dashboard shows
//! `--`. Substituting a different mechanism would show a number whose meaning the user
//! cannot tell apart, which the M2 rules forbid.

use crate::availability::{Availability, Source, Unavailable};
use crate::collect::adlx::Adlx;

pub struct Collector {
    /// The first ADLX sample after `StartPerformanceMetricsTracking` is not trustworthy
    /// (measured in §3A: 14 / 30 / 33 % spikes while PDH stayed near 0.5 %), so it is
    /// discarded exactly like the CPU first delta.
    skip_first: bool,
}

impl Collector {
    pub fn new() -> Self {
        Collector { skip_first: true }
    }

    /// Call after (re)opening ADLX so the warm-up discard restarts.
    pub fn reset(&mut self) {
        self.skip_first = true;
    }

    pub fn sample(&mut self, adlx: &mut Adlx) -> Availability<f64> {
        if !adlx.supports_usage {
            return Availability::Down(Unavailable::NotPresent(
                "ADLX reports GPU usage unsupported on this adapter".into(),
            ));
        }
        if !adlx.info.is_target {
            return Availability::Down(Unavailable::IdentityMismatch(format!(
                "ADLX adapter {} is not the pinned device",
                adlx.info.device_id
            )));
        }
        if self.skip_first {
            self.skip_first = false;
            // Consume the unreliable first reading rather than emitting it.
            let _ = adlx.sample();
            return Availability::Down(Unavailable::WarmingUp);
        }
        match adlx.sample() {
            Err(e) => Availability::Down(Unavailable::ApiFailed(e)),
            Ok(s) => match s.gpu_use_pct {
                None => Availability::Down(Unavailable::NoSampleYet),
                Some(v) if !v.is_finite() => Availability::Down(Unavailable::ApiFailed(format!(
                    "GPUUsage returned {}",
                    crate::collect::adlx::res_name(s.gpu_use_res)
                ))),
                Some(v) => {
                    if !(0.0..=100.0).contains(&v) {
                        return Availability::Down(Unavailable::Invalid(format!(
                            "GPU usage {v}% out of range"
                        )));
                    }
                    Availability::Live {
                        value: v,
                        source: Source::Adlx,
                    }
                }
            },
        }
    }
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sample_is_always_a_warm_up_and_never_a_measurement() {
        let mut c = Collector::new();
        let mut a = match Adlx::open("DEV_7590") {
            Ok(a) => a,
            Err(e) => {
                eprintln!("skipping: {e}");
                return;
            }
        };
        let _ = a.begin(1000);
        assert!(
            matches!(c.sample(&mut a), Availability::Down(Unavailable::WarmingUp)),
            "the discarded first sample must not be reported as a measurement"
        );
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let second = c.sample(&mut a);
        assert!(
            second.is_live() || second.reason().is_some(),
            "second sample produced neither a value nor a reason"
        );
        if second.is_live() {
            assert_eq!(second.source(), Some(Source::Adlx));
        }
        // reset() must re-arm the discard.
        c.reset();
        assert!(matches!(
            c.sample(&mut a),
            Availability::Down(Unavailable::WarmingUp)
        ));
    }
}
