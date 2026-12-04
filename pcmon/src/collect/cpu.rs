//! CPU utilisation from `GetSystemTimes` deltas.
//!
//! Rules, all of them load-bearing:
//! * the first sample is never a measurement (there is no interval yet);
//! * `kernel` time already includes `idle`, so `total = kernel + user` and
//!   `busy = total - idle`;
//! * a decreasing counter means a counter reset or a reboot - restart the baseline
//!   instead of emitting a nonsense spike;
//! * `total_delta == 0` is "no data yet", not 0 %;
//! * anything outside 0..=100 % is rejected, never clamped.

use crate::availability::{Availability, Source, Unavailable};
use crate::win::{last_error, FileTime, GetSystemTimes};

/// Compute one CPU percentage from two `(idle, total)` snapshots.
///
/// `prev` and `now` are cumulative 64-bit FILETIME ticks.
pub fn delta_pct(prev: (u64, u64), now: (u64, u64)) -> Result<f64, Unavailable> {
    if now.0 < prev.0 || now.1 < prev.1 {
        return Err(Unavailable::Invalid(format!(
            "counter reset (idle {} -> {}, total {} -> {})",
            prev.0, now.0, prev.1, now.1
        )));
    }
    let idle_d = now.0 - prev.0;
    let total_d = now.1 - prev.1;
    if total_d == 0 {
        return Err(Unavailable::Invalid("total delta == 0".into()));
    }
    if idle_d > total_d {
        return Err(Unavailable::Invalid(format!(
            "idle delta {idle_d} > total delta {total_d}"
        )));
    }
    let pct = ((total_d - idle_d) as f64 / total_d as f64) * 100.0;
    if !(0.0..=100.0).contains(&pct) {
        return Err(Unavailable::Invalid(format!(
            "percentage {pct} out of range"
        )));
    }
    Ok(pct)
}

#[derive(Default)]
pub struct CpuCollector {
    prev: Option<(u64, u64)>,
    pub samples: u64,
    pub failures: u64,
}

impl CpuCollector {
    pub fn new() -> Self {
        CpuCollector::default()
    }

    /// Read the cumulative counters. Returns `(idle, total)` where
    /// `total = kernel + user`.
    fn counters() -> Result<(u64, u64), Unavailable> {
        let (mut idle, mut kernel, mut user) = (
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
        );
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return Err(Unavailable::ApiFailed(last_error()));
        }
        let (i, k, u) = (idle.as_u64(), kernel.as_u64(), user.as_u64());
        if i > k {
            return Err(Unavailable::Invalid(format!(
                "idle {i} > kernel {k}: kernel must include idle"
            )));
        }
        Ok((i, k + u))
    }

    pub fn sample(&mut self) -> Availability<f64> {
        let now = match Self::counters() {
            Ok(v) => v,
            Err(e) => {
                self.failures += 1;
                self.prev = None; // next sample must re-baseline
                return Availability::Down(e);
            }
        };
        let prev = match self.prev {
            Some(p) => p,
            None => {
                self.prev = Some(now);
                return Availability::Down(Unavailable::WarmingUp);
            }
        };
        match delta_pct(prev, now) {
            Ok(pct) => {
                self.prev = Some(now);
                self.samples += 1;
                Availability::Live {
                    value: pct,
                    source: Source::GetSystemTimes,
                }
            }
            Err(e) => {
                // A reset re-baselines; a bad ratio keeps the old baseline so a single
                // transient does not turn every later sample into WarmingUp.
                if matches!(e, Unavailable::Invalid(ref m) if m.contains("counter reset")) {
                    self.prev = Some(now);
                }
                self.failures += 1;
                Availability::Down(e)
            }
        }
    }

    /// Drop the baseline, e.g. after the service resumes from a long pause.
    pub fn reset(&mut self) {
        self.prev = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_math_is_exact() {
        // 25 % busy: idle grows 3, total grows 4.
        assert_eq!(delta_pct((0, 0), (3, 4)).unwrap(), 25.0);
        assert_eq!(delta_pct((0, 0), (4, 4)).unwrap(), 0.0);
        assert_eq!(delta_pct((0, 0), (0, 4)).unwrap(), 100.0);
    }

    #[test]
    fn first_sample_and_stall_are_not_measurements() {
        assert!(matches!(
            delta_pct((0, 0), (0, 0)),
            Err(Unavailable::Invalid(_))
        ));
    }

    #[test]
    fn counter_resets_are_rejected() {
        assert!(matches!(
            delta_pct((10, 100), (9, 110)),
            Err(Unavailable::Invalid(_))
        ));
        assert!(matches!(
            delta_pct((10, 100), (11, 99)),
            Err(Unavailable::Invalid(_))
        ));
    }

    #[test]
    fn impossible_idle_is_rejected_not_clamped() {
        assert!(matches!(
            delta_pct((0, 0), (5, 4)),
            Err(Unavailable::Invalid(_))
        ));
    }

    #[test]
    fn wraparound_of_the_low_32_bits_is_survived_by_using_64_bit_ticks() {
        // A real FILETIME pair near the 32-bit boundary must still produce a small delta.
        let prev = (0xFFFF_FFF0u64, 0x1_0000_0000u64);
        let now = (0x1_0000_0010u64, 0x1_0000_0020u64);
        let pct = delta_pct(prev, now).unwrap();
        assert!((0.0..=100.0).contains(&pct));
    }

    #[test]
    fn live_sampling_on_this_machine_produces_a_real_range() {
        let mut c = CpuCollector::new();
        let first = c.sample();
        assert!(
            matches!(first, Availability::Down(Unavailable::WarmingUp)),
            "the first sample must never be a measurement"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        let second = c.sample();
        let pct = second.value().copied();
        assert!(pct.is_some(), "second sample failed: {:?}", second.reason());
        let pct = pct.unwrap();
        assert!((0.0..=100.0).contains(&pct), "out of range: {pct}");
        assert_eq!(second.source(), Some(Source::GetSystemTimes));
    }
}
