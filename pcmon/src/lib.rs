//! pcmon - host side of the Flipper Zero PC Monitor link (M2).
//!
//! Layout and responsibilities:
//!
//! * [`proto`]      - the v1 wire format. This module is the single source of truth on
//!   the host side and the file that `flipper/applications_user/*/proto.h` mirrors;
//!   `src/bin/gen_protocol.rs` regenerates / checks that mirror.
//! * [`availability`] - per-metric "live value or why not" plus the validity rules that
//!   decide whether a number may be sent at all (no silent 0, no 0xFFFF sentinel, no
//!   used > total, no wrapped MiB).
//! * [`win`]        - raw Win32 FFI (no crates).
//! * [`collect`]    - one collector per metric, each failing independently.
//! * [`snapshot`]   - the shared, thread-safe telemetry snapshot.
//! * [`transport`]  - COM port ownership, DTR, frame send/receive, reconnect.
//! * [`wirelog`]    - JSONL diagnostic mirror (never acceptance evidence).
//! * [`service`]    - 1 Hz sampling loop wiring collectors -> snapshot -> transport.

pub mod availability;
pub mod collect;
pub mod proto;
pub mod service;
pub mod snapshot;
pub mod transport;
pub mod win;
pub mod wirelog;

/// Crate version, reported in HELLO-adjacent diagnostics and in evidence files.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Escape a string for JSON output.
///
/// This is not cosmetic: the evidence files quote Windows paths and PnP identifiers
/// (`PCI\VEN_1002&DEV_7590&...\6&16604BAA&0&00000009`) and counter paths
/// (`\GPU Adapter Memory(...)`). Writing those raw produces invalid JSON escapes, which
/// silently broke the sample evidence file once backslashes appeared in a note.
/// Control characters are emitted as `\uXXXX`.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A complete JSON string literal, quoted and escaped.
pub fn json_string(s: &str) -> String {
    format!("\"{}\"", json_escape(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backslashes_and_quotes_are_escaped_for_the_evidence_files() {
        // Measured input: the ADLX PnP string of the pinned adapter.
        let pnp = "PCI\\VEN_1002&DEV_7590&SUBSYS_24291458&REV_C0\\6&16604BAA&0&00000009";
        let out = json_string(pnp);
        assert!(out.contains("\\\\VEN"), "backslash must be doubled: {out}");
        // Quote: the inner quote must be escaped, so only the two delimiters are bare.
        assert_eq!(json_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_string("tab\there"), "\"tab\\there\"");
        assert_eq!(
            out.chars().filter(|c| *c == '"').count(),
            2,
            "only the delimiters may be bare: {out}"
        );
    }
}
