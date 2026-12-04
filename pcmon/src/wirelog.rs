//! JSONL wire mirror - **diagnostic only, never acceptance evidence**.
//!
//! The M2 rules are explicit: writing bytes to the port proves nothing about the
//! Flipper. Acceptance comes from device-side proof (rasters and PING bytes). This log
//! exists so a host-side run can be inspected afterwards, and it says so in every file
//! it writes.

use std::io::Write;

pub struct WireLog {
    file: Option<std::fs::File>,
    pub path: String,
    pub records: u64,
}

impl WireLog {
    /// `path` may be `None` for a disabled log; every method is then a no-op.
    pub fn open(path: Option<&str>) -> WireLog {
        let file = path.map(|p| std::fs::File::create(p).ok()).flatten();
        let log = WireLog {
            file,
            path: path.unwrap_or("").to_string(),
            records: 0,
        };
        if log.file.is_some() {
            // First line marks the file as diagnostic, per the M2 evidence rule.
            log.record(
                "note",
                "JSONL wire mirror; diagnostic only, not acceptance evidence",
                "",
            );
        }
        log
    }

    pub fn enabled(&self) -> bool {
        self.file.is_some()
    }

    fn record(&self, kind: &str, note: &str, extra: &str) {
        let file = match self.file.as_ref() {
            Some(f) => f,
            None => return,
        };
        let mut f = file;
        // JSONL means exactly one object per line. A payload containing a raw newline
        // would split the record and make the entire file unparseable - measured on
        // 2026-12-03, when a pretty-printed snapshot was mirrored here. The payload is
        // dropped and the gap is stated instead of hidden.
        let (note, extra) = if extra.contains('\n') {
            (
                format!(
                    "{note} (payload rejected: {} bytes contained a raw newline)",
                    extra.len()
                ),
                String::new(),
            )
        } else {
            (note.to_string(), extra.to_string())
        };
        let line = format!(
            "{{ \"t_ms\": {}, \"kind\": {}, \"note\": {}{} }}\n",
            crate::win::tick_ms(),
            crate::json_string(kind),
            crate::json_string(&note),
            if extra.is_empty() {
                String::new()
            } else {
                format!(", {extra}")
            }
        );
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }

    /// One frame in either direction, hex encoded.
    pub fn frame(&mut self, dir: &str, msg_type: u8, bytes: &[u8]) {
        if !self.enabled() {
            return;
        }
        self.records += 1;
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.record(
            dir,
            &format!("type {msg_type}"),
            &format!("\"len\": {}, \"hex\": \"{hex}\"", bytes.len()),
        );
    }

    /// One snapshot as seen by the sender, so a host-only run still leaves a trace.
    pub fn sample(&mut self, json: &str) {
        if !self.enabled() {
            return;
        }
        self.records += 1;
        self.record("sample", "snapshot", &format!("\"snapshot\": {json}"));
    }

    pub fn event(&mut self, note: &str) {
        if !self.enabled() {
            return;
        }
        self.records += 1;
        self.record("event", note, "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_log_is_a_no_op() {
        let mut l = WireLog::open(None);
        l.frame("tx", 3, &[1, 2, 3]);
        assert_eq!(l.records, 0);
        assert!(!l.enabled());
    }

    #[test]
    fn each_line_is_valid_json_and_marked_diagnostic() {
        let path =
            std::env::temp_dir().join(format!("pcmon_wirelog_test_{}.jsonl", std::process::id()));
        {
            let mut l = WireLog::open(path.to_str());
            l.frame("tx", 3, &[0xf7, 0x50, 0x01]);
            l.event("reconnect");
            // Measured content that used to break the log: backslashes from Windows paths.
            l.event("adapter PCI\\VEN_1002&DEV_7590\\6&16604BAA unavailable");
            assert_eq!(l.records, 3);
        }
        let text = std::fs::read_to_string(&path).expect("log written");
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.len() >= 4, "note + 3 records, got {}", lines.len());
        assert!(
            lines[0].contains("diagnostic only"),
            "first line must be the diagnostic marker"
        );
        for line in &lines {
            assert!(
                line.starts_with("{ ") && line.ends_with(" }"),
                "not a JSON object: {line}"
            );
            assert!(line.contains("\"t_ms\""));
            // A lone backslash inside a JSON string is an invalid escape; every one here
            // must arrive as an escaped pair, so the scan steps over pairs.
            let chars: Vec<char> = line.chars().collect();
            let mut i = 0usize;
            while i < chars.len() {
                if chars[i] == '\\' {
                    assert!(
                        matches!(
                            chars.get(i + 1),
                            Some('\\')
                                | Some('"')
                                | Some('/')
                                | Some('n')
                                | Some('t')
                                | Some('r')
                                | Some('u')
                        ),
                        "invalid escape in: {line}"
                    );
                    i += 2;
                } else {
                    i += 1;
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    /// The snapshot is the one payload big enough to matter, and it used to be written
    /// pretty-printed - which turned the log into non-JSON. One record, one line.
    #[test]
    fn sample_records_stay_on_one_line_each() {
        let path =
            std::env::temp_dir().join(format!("pcmon_wirelog_sample_{}.jsonl", std::process::id()));
        let mut s = crate::snapshot::Snapshot::fresh();
        s.cpu = crate::snapshot::Metric::live(615, crate::availability::Source::GetSystemTimes);
        s.ram = crate::snapshot::Metric::live(
            (14069, 31910),
            crate::availability::Source::GlobalMemoryStatusEx,
        );
        s.gpu_identity = Some("PCI\\VEN_1002&DEV_7590\\6&16604BAA".into());
        s.cross.note = "bound by adapter identity: luid_0x00000000_0x000159E1_phys_0".into();
        let json = s.to_json();
        assert!(
            !json.contains('\n'),
            "snapshot JSON must be single-line: {json}"
        );
        {
            let mut l = WireLog::open(path.to_str());
            l.sample(&json);
            l.sample(&json);
            assert_eq!(l.records, 2);
        }
        let text = std::fs::read_to_string(&path).expect("log written");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "diagnostic marker + 2 samples, got {}: {text}",
            lines.len()
        );
        for line in &lines {
            assert!(
                line.starts_with("{ ") && line.ends_with(" }"),
                "not one object: {line}"
            );
        }
        assert!(
            lines[1].contains("\"snapshot\""),
            "payload missing: {}",
            lines[1]
        );
        assert!(
            lines[1].contains("PCI\\\\VEN_1002"),
            "identity must be escaped: {}",
            lines[1]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_multi_line_payload_is_rejected_and_says_so() {
        let path =
            std::env::temp_dir().join(format!("pcmon_wirelog_reject_{}.jsonl", std::process::id()));
        {
            let mut l = WireLog::open(path.to_str());
            l.sample("{\n  \"pretty\": true\n}");
        }
        let text = std::fs::read_to_string(&path).expect("log written");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the payload must not leak lines: {text}");
        assert!(
            lines[1].contains("payload rejected"),
            "rejection unreported: {}",
            lines[1]
        );
        let _ = std::fs::remove_file(&path);
    }
}
