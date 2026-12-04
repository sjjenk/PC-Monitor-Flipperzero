//! System RAM from `GlobalMemoryStatusEx`.
//!
//! `used = total_phys - avail_phys`. The M2 rules: reject `used > total`, reject a pair
//! that cannot fit the u16 wire field instead of wrapping it, and reject the `0xFFFF`
//! pattern the protocol audit flagged.

use crate::availability::{check_used_total, mib, Availability, Source, Unavailable};
use crate::win::{last_error, GlobalMemoryStatusEx, MemoryStatusEx};

/// A RAM reading in bytes plus the percentage the OS itself computed, kept only as a
/// sanity cross-check - never displayed instead of the computed value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RamReading {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub os_memory_load_pct: u32,
}

impl RamReading {
    pub fn used_total_mib(&self) -> (u64, u64) {
        (mib(self.used_bytes), mib(self.total_bytes))
    }

    pub fn pct(&self) -> f64 {
        if self.total_bytes == 0 {
            return -1.0;
        }
        (self.used_bytes as f64 / self.total_bytes as f64) * 100.0
    }
}

/// Read the OS numbers and validate them.
pub fn read() -> Result<RamReading, Unavailable> {
    let mut m = MemoryStatusEx::new();
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return Err(Unavailable::ApiFailed(last_error()));
    }
    if m.total_phys == 0 {
        return Err(Unavailable::Invalid("total_phys == 0".into()));
    }
    if m.avail_phys > m.total_phys {
        return Err(Unavailable::Invalid(format!(
            "avail_phys {} > total_phys {}",
            m.avail_phys, m.total_phys
        )));
    }
    Ok(RamReading {
        total_bytes: m.total_phys,
        used_bytes: m.total_phys - m.avail_phys,
        os_memory_load_pct: m.memory_load,
    })
}

#[derive(Default)]
pub struct MemCollector {
    pub samples: u64,
    pub failures: u64,
}

impl MemCollector {
    pub fn new() -> Self {
        MemCollector::default()
    }

    /// Raw reading, validated but not yet wire-scaled.
    pub fn sample(&mut self) -> Availability<RamReading> {
        match read() {
            Ok(r) => {
                self.samples += 1;
                Availability::Live {
                    value: r,
                    source: Source::GlobalMemoryStatusEx,
                }
            }
            Err(e) => {
                self.failures += 1;
                Availability::Down(e)
            }
        }
    }

    /// The pair that goes into `ram_used_mib` / `ram_total_mib`, or the reason not to
    /// send anything.
    pub fn wire_pair(&self, r: &RamReading) -> Result<(u16, u16), Unavailable> {
        let (used, total) = r.used_total_mib();
        check_used_total(used, total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_is_sane_on_this_machine() {
        let r = read().expect("GlobalMemoryStatusEx must work");
        assert!(r.total_bytes > 0);
        assert!(r.used_bytes <= r.total_bytes);
        assert!((0.0..=100.0).contains(&r.pct()));
    }

    #[test]
    fn used_never_exceeds_total_after_mib_conversion() {
        let r = RamReading {
            total_bytes: 16 * 1024 * 1024 * 1024,
            used_bytes: 8 * 1024 * 1024 * 1024,
            os_memory_load_pct: 50,
        };
        assert_eq!(r.used_total_mib(), (8192, 16384));
        let c = MemCollector::new();
        assert_eq!(c.wire_pair(&r), Ok((8192, 16384)));
    }

    #[test]
    fn a_16_gigabyte_card_fits_the_wire_field_but_a_100_gigabyte_one_does_not() {
        // 16304 MiB is the real RX 9060 XT VRAM figure and must survive; 100 GiB must be
        // rejected instead of wrapping into a plausible-looking number.
        let big = RamReading {
            total_bytes: 100 * 1024 * 1024 * 1024,
            used_bytes: 60 * 1024 * 1024 * 1024,
            os_memory_load_pct: 60,
        };
        let c = MemCollector::new();
        assert!(matches!(
            c.wire_pair(&big),
            Err(Unavailable::Invalid(_))
        ));
    }

    #[test]
    fn os_memory_load_is_a_cross_check_not_the_display_value() {
        // The OS rounds; our used/total is what the dashboard shows.
        let r = read().unwrap();
        let ours = r.pct().round() as i64;
        let theirs = r.os_memory_load_pct as i64;
        assert!(
            (ours - theirs).abs() <= 2,
            "used/total {ours}% disagrees with OS memory load {theirs}%"
        );
    }
}
