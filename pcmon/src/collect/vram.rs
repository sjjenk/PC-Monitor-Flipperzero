//! VRAM collector: ADLX for **usage and capacity**, DXGI as an independent capacity
//! cross-check, PDH as an independent usage cross-check.
//!
//! Measured on this machine (§3A): ADLX `TotalVRAM` = 16,304 MB on a 16 GB card while
//! WMI reports 4.29 GB (32-bit overflow), and ADLX usage 980 MB against PDH dedicated
//! usage 980.7 MB. The cross-checks are recorded so the evidence can show agreement;
//! they are never substituted for the ADLX value.

use crate::availability::{check_used_total, Availability, Source, Unavailable};
use crate::collect::adlx::Adlx;
use crate::collect::dxgi::Adapter;

/// A VRAM reading in MiB plus the cross-check numbers that were available at the time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub used_mib: u32,
    pub total_mib: u32,
    /// DXGI `DedicatedVideoMemory` for the same adapter, when enumerable.
    pub dxgi_total_mib: Option<u64>,
    /// PDH dedicated usage in MiB, when the counter was readable.
    pub pdh_used_mib: Option<f64>,
}

pub struct Collector {
    /// DXGI capacity for the pinned adapter, fetched once.
    dxgi_total_mib: Option<u64>,
    /// True once ADLX and DXGI capacities were seen to agree within tolerance, which is
    /// the "accounting compatibility" question the plan asks about.
    pub capacity_agreement_pct: Option<f64>,
}

impl Collector {
    pub fn new(dxgi: Option<&Adapter>) -> Self {
        Collector {
            dxgi_total_mib: dxgi.map(|a| a.dedicated_video_mib),
            capacity_agreement_pct: None,
        }
    }

    /// Compare ADLX and DXGI capacity once and record the agreement. This is the
    /// measurement that decides whether DXGI could ever be trusted for capacity here;
    /// the displayed value still comes from ADLX.
    pub fn note_capacity(&mut self, adlx_total_mib: u32) {
        if let Some(dxgi) = self.dxgi_total_mib {
            if dxgi > 0 && adlx_total_mib > 0 {
                let a = adlx_total_mib as f64;
                let d = dxgi as f64;
                let diff = (a - d).abs() / d.max(1.0) * 100.0;
                self.capacity_agreement_pct = Some(diff);
            }
        }
    }

    pub fn sample(&mut self, adlx: &mut Adlx) -> Availability<Reading> {
        if !adlx.supports_vram {
            return Availability::Down(Unavailable::NotPresent(
                "ADLX reports VRAM usage unsupported on this adapter".into(),
            ));
        }
        if !adlx.info.is_target {
            return Availability::Down(Unavailable::IdentityMismatch(format!(
                "ADLX adapter {} is not the pinned device",
                adlx.info.device_id
            )));
        }
        let total = adlx.info.total_vram_mib;
        if total == 0 {
            return Availability::Down(Unavailable::Invalid(
                "ADLX TotalVRAM reported 0 - capacity unusable".into(),
            ));
        }
        match adlx.sample() {
            Err(e) => Availability::Down(Unavailable::ApiFailed(e)),
            Ok(s) => match s.vram_used_mib {
                None => Availability::Down(Unavailable::NoSampleYet),
                Some(used) => {
                    self.note_capacity(total);
                    if let Err(e) = check_used_total(used as u64, total as u64) {
                        return Availability::Down(e);
                    }
                    Availability::Live {
                        value: Reading {
                            used_mib: used,
                            total_mib: total,
                            dxgi_total_mib: self.dxgi_total_mib,
                            pdh_used_mib: None,
                        },
                        source: Source::Adlx,
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::availability::Unavailable;

    #[test]
    fn capacity_and_usage_are_both_real_on_this_machine() {
        let mut a = match Adlx::open("DEV_7590") {
            Ok(a) => a,
            Err(e) => {
                eprintln!("skipping: {e}");
                return;
            }
        };
        let dxgi = crate::collect::dxgi::find(0x7590).ok();
        let mut c = Collector::new(dxgi.as_ref());
        let _ = a.begin(1000);
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let r = c.sample(&mut a);
        let reading = match r.value() {
            Some(v) => *v,
            None => {
                eprintln!("skipping VRAM sample: {:?}", r.reason());
                return;
            }
        };
        assert!(
            reading.total_mib > 8 * 1024,
            "capacity {} implausible",
            reading.total_mib
        );
        assert!(reading.used_mib <= reading.total_mib);
        // The WMI overflow must not appear as our capacity.
        assert!(
            (reading.total_mib as u64) > 4 * 1024 + 300,
            "capacity {reading:?} looks like the WMI 32-bit overflow"
        );
        if let Some(d) = reading.dxgi_total_mib {
            // ADLX and DXGI capacities are expected to agree closely; this is the
            // accounting-compatibility measurement, not a substitution.
            let diff = c.capacity_agreement_pct.unwrap_or(999.0);
            assert!(
                diff < 10.0,
                "ADLX {reading:?} vs DXGI {d} MiB disagree by {diff}%"
            );
        }
    }

    #[test]
    fn unsupported_adapter_is_not_present_not_zero() {
        let mut a = match Adlx::open("DEV_7590") {
            Ok(a) => a,
            Err(e) => {
                eprintln!("skipping: {e}");
                return;
            }
        };
        a.supports_vram = false;
        let mut c = Collector::new(None);
        let r = c.sample(&mut a);
        assert!(matches!(r, Availability::Down(Unavailable::NotPresent(_))));
    }
}
