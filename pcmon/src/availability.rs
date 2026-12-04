//! Availability: the single place that decides whether a number may be sent at all.
//!
//! The dashboard distinguishes a real `0 %` from `--`. That distinction only holds if
//! the host refuses to encode an unavailable metric as zero, so every collector returns
//! an [`Availability`] and only [`Availability::Live`] values reach the frame packer.
//! The rules here are the ones the M2 plan requires and the ones the protocol audit
//! proved are needed (`0xFFFF / 0xFFFF` currently passes the firmware's ratio check, so
//! it must never be emitted).

use std::fmt;

/// Which mechanism produced a value. Named on purpose: the M2 rule is that every
/// displayed value names its source, and `src_flags` bits plus the wire log carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `GetSystemTimes` deltas.
    GetSystemTimes,
    /// `GlobalMemoryStatusEx`.
    GlobalMemoryStatusEx,
    /// ADLX performance monitoring (`amdadlx64.dll`).
    Adlx,
    /// DXGI adapter descriptor (capacity / identity only).
    Dxgi,
    /// PDH performance counter - diagnostic or explicitly chosen fallback only.
    Pdh,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Source::GetSystemTimes => "GetSystemTimes",
            Source::GlobalMemoryStatusEx => "GlobalMemoryStatusEx",
            Source::Adlx => "ADLX",
            Source::Dxgi => "DXGI",
            Source::Pdh => "PDH",
        }
    }
}

/// Why a metric is not being shown. Kept as an explicit enum so the wire log and the
/// collector evidence can name the reason instead of showing a blank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// The collector has not produced a sample yet (first tick, or a deliberate warm-up
    /// discard such as the CPU first delta and the first ADLX sample).
    WarmingUp,
    /// The underlying API call failed; carries the OS or ADLX result code.
    ApiFailed(String),
    /// The API answered, but the answer failed a validity rule. Carries which rule.
    Invalid(String),
    /// No adapter matched the required identity, or the identity could not be verified.
    IdentityMismatch(String),
    /// The mechanism is not present on this machine (no ADLX runtime, no PDH counter).
    NotPresent(String),
    /// Sampling is enabled but the interval has not produced a value yet.
    NoSampleYet,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unavailable::WarmingUp => write!(f, "warming-up"),
            Unavailable::ApiFailed(s) => write!(f, "api-failed: {s}"),
            Unavailable::Invalid(s) => write!(f, "invalid: {s}"),
            Unavailable::IdentityMismatch(s) => write!(f, "identity-mismatch: {s}"),
            Unavailable::NotPresent(s) => write!(f, "not-present: {s}"),
            Unavailable::NoSampleYet => write!(f, "no-sample-yet"),
        }
    }
}

/// A metric value: either live with its source, or unavailable with a reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability<T> {
    Live { value: T, source: Source },
    Down(Unavailable),
}

impl<T> Availability<T> {
    pub fn is_live(&self) -> bool {
        matches!(self, Availability::Live { .. })
    }

    pub fn value(&self) -> Option<&T> {
        match self {
            Availability::Live { value, .. } => Some(value),
            Availability::Down(_) => None,
        }
    }

    pub fn source(&self) -> Option<Source> {
        match self {
            Availability::Live { source, .. } => Some(*source),
            Availability::Down(_) => None,
        }
    }

    pub fn reason(&self) -> Option<&Unavailable> {
        match self {
            Availability::Down(r) => Some(r),
            Availability::Live { .. } => None,
        }
    }

    /// Map the value, leaving a downtime reason untouched. Used to convert a raw
    /// reading into a wire-scaled one without losing the failure path.
    pub fn map<U, F: FnOnce(T) -> U>(self, f: F) -> Availability<U> {
        match self {
            Availability::Live { value, source } => Availability::Live {
                value: f(value),
                source,
            },
            Availability::Down(r) => Availability::Down(r),
        }
    }

    /// Downgrade a live value to unavailable while keeping the failure visible.
    pub fn reject(self, why: impl Into<String>) -> Availability<T> {
        Availability::Down(Unavailable::Invalid(why.into()))
    }
}

/// Largest value a u16 TELEM field can carry.
pub const U16_MAX: u32 = 0xFFFF;

/// True for the `0xFFFF` pattern the protocol audit flagged: the firmware's ratio rule
/// `total != 0 && used <= total` accepts `0xFFFF / 0xFFFF`, so neither half of a used /
/// total pair may ever be `0xFFFF`.
pub fn is_sentinel_u16(v: u32) -> bool {
    v == U16_MAX
}

/// Validate a used / total pair for a u16 wire field.
///
/// Rejects: zero total, used > total, either half at the `0xFFFF` sentinel, and either
/// half too large for the field (wrapping a big MiB count into 16 bits would display a
/// plausible-looking wrong number, which is worse than `--`).
pub fn check_used_total(used: u64, total: u64) -> Result<(u16, u16), Unavailable> {
    if total == 0 {
        return Err(Unavailable::Invalid("total == 0".into()));
    }
    if used > total {
        return Err(Unavailable::Invalid(format!(
            "used {used} MiB > total {total} MiB"
        )));
    }
    if used > U16_MAX as u64 || total > U16_MAX as u64 {
        return Err(Unavailable::Invalid(format!(
            "used {used} / total {total} MiB exceeds u16 field"
        )));
    }
    if is_sentinel_u16(used as u32) || is_sentinel_u16(total as u32) {
        return Err(Unavailable::Invalid("0xFFFF sentinel".into()));
    }
    Ok((used as u16, total as u16))
}

/// Encode a percentage as the wire's `x10` u16: 0..100 % maps to 0..1000. The u16
/// range guard is defensive - a percentage above 100 % is rejected outright rather
/// than clamped, because a clamped value would look like a measurement.
pub fn check_pct_x10(pct: f64) -> Result<u16, Unavailable> {
    if !pct.is_finite() {
        return Err(Unavailable::Invalid("non-finite percentage".into()));
    }
    if pct < 0.0 {
        return Err(Unavailable::Invalid(format!("negative percentage {pct}")));
    }
    if pct > 100.0 {
        return Err(Unavailable::Invalid(format!("percentage {pct} > 100")));
    }
    let scaled = (pct * 10.0).round();
    if scaled > U16_MAX as f64 {
        return Err(Unavailable::Invalid(format!(
            "percentage {pct} does not fit x10 u16"
        )));
    }
    Ok(scaled as u16)
}

/// Bytes -> MiB without wrapping, used before [`check_used_total`].
pub fn mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentinel_pair_is_rejected_even_though_firmware_would_accept_it() {
        // The audit finding: 0xFFFF / 0xFFFF passes the device's ratio validity rule,
        // so the host must never emit it.
        assert!(check_used_total(0xFFFF, 0xFFFF).is_err());
        assert!(check_used_total(100, 0xFFFF).is_err());
        assert!(check_used_total(0xFFFF, 200).is_err());
    }

    #[test]
    fn used_greater_than_total_is_rejected() {
        assert!(check_used_total(1000, 999).is_err());
        assert_eq!(check_used_total(999, 999), Ok((999, 999)));
    }

    #[test]
    fn zero_total_is_rejected() {
        assert!(check_used_total(0, 0).is_err());
    }

    #[test]
    fn over_range_is_rejected_not_wrapped() {
        // 16 GiB in MiB is 16384 - fits. 100 GiB does not, and must not wrap to 3584.
        assert_eq!(check_used_total(980, 16304), Ok((980, 16304)));
        let e = check_used_total(mib(7 << 30), mib(100 << 30));
        assert!(matches!(e, Err(Unavailable::Invalid(_))));
    }

    #[test]
    fn real_zero_is_not_unavailable() {
        // A genuine 0 % must still encode, so the dashboard shows "0 %" and not "--".
        assert_eq!(check_pct_x10(0.0), Ok(0));
        assert_eq!(check_pct_x10(61.5), Ok(615));
    }

    #[test]
    fn bad_percentages_are_rejected() {
        assert!(check_pct_x10(-0.1).is_err());
        assert!(check_pct_x10(100.1).is_err());
        assert!(check_pct_x10(f64::NAN).is_err());
        assert!(check_pct_x10(f64::INFINITY).is_err());
        // x10 scale: 100 % -> 1000, not 10000.
        assert_eq!(check_pct_x10(100.0), Ok(1000));
    }

    #[test]
    fn availability_map_keeps_the_failure_reason() {
        let down: Availability<u64> = Availability::Down(Unavailable::NotPresent("no adlx".into()));
        let scaled = down.map(|v| v as u16);
        assert!(!scaled.is_live());
        assert_eq!(
            scaled.reason(),
            Some(&Unavailable::NotPresent("no adlx".into()))
        );

        let live: Availability<u64> = Availability::Live {
            value: 615,
            source: Source::Adlx,
        };
        assert_eq!(live.source(), Some(Source::Adlx));
        assert_eq!(live.map(|v| v as u16).value(), Some(&615u16));
    }

    #[test]
    fn reasons_are_string_formattable_for_the_wire_log() {
        assert_eq!(Unavailable::WarmingUp.to_string(), "warming-up");
        assert_eq!(
            Unavailable::IdentityMismatch("DEV_164E".into()).to_string(),
            "identity-mismatch: DEV_164E"
        );
    }
}
