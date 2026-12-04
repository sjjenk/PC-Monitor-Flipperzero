//! gen_protocol - parity gate between `pcmon/src/proto.rs` and the frozen C headers.
//!
//! `flipper/applications_user/pc_monitor/proto.h` declares itself a hand-written mirror
//! of `pcmon/src/proto.rs`. This binary checks that claim. In M2 the headers are frozen
//! (both copies are byte-identical and hash-pinned by `tools/m2_baseline.py`), so there
//! is deliberately no `--write`: the generator role stays with M4, and M2 only needs the
//! divergence detector.
//!
//! Usage:
//!   cargo run --bin gen_protocol -- --check [proto.h ...]
//!   cargo run --bin gen_protocol -- --check --json-out artifacts/m2/protocol_parity.json

use pcmon::proto;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::exit;

struct Gate {
    id: &'static str,
    what: String,
    pass: bool,
    detail: String,
}

/// Parse `#define NAME <expr>` (single line), stripping trailing comments.
fn parse_defines(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("#define ") {
            let mut it = rest.splitn(2, char::is_whitespace);
            let name = it.next().unwrap_or("").trim().to_string();
            let value = it
                .next()
                .unwrap_or("")
                .split("/*")
                .next()
                .unwrap_or("")
                .split("//")
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if !name.is_empty() {
                out.insert(name, value);
            }
        }
    }
    out
}

/// Pull the `X(name, offset, size)` entries out of `TELEM_FIELD_LIST`.
fn parse_field_list(text: &str) -> Vec<(String, usize, usize)> {
    let joined: String = text
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<&str>>()
        .join(" ")
        .replace('\\', " ");
    let mut out = Vec::new();
    let mut idx = 0usize;
    while let Some(found) = joined[idx..].find("X(") {
        let start = idx + found + 2;
        let Some(end) = joined[start..].find(')') else {
            break;
        };
        let inner = &joined[start..start + end];
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() == 3 {
            if let (Ok(off), Ok(size)) = (
                parts[1].trim_end_matches('u').parse::<usize>(),
                parts[2].trim_end_matches('u').parse::<usize>(),
            ) {
                out.push((parts[0].to_string(), off, size));
            }
        }
        idx = start + end;
    }
    out
}

/// Pull `Name = 0xNN` pairs out of an enum block, ignoring comment text.
fn parse_enum(text: &str, tag: &str) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    let Some(at) = text.find(tag) else {
        return out;
    };
    let tail = &text[at..];
    let end = tail.find('}').unwrap_or(tail.len());
    for line in tail[..end].lines() {
        let line = line
            .split("/*")
            .next()
            .unwrap_or("")
            .split("//")
            .next()
            .unwrap_or("");
        for chunk in line.split(',') {
            let c = chunk.trim();
            let Some(eq) = c.find('=') else { continue };
            let name = c[..eq].trim();
            let raw = c[eq + 1..].trim().trim_end_matches('u');
            let v = if let Some(h) = raw.strip_prefix("0x").or(raw.strip_prefix("0X")) {
                u32::from_str_radix(h, 16).ok()
            } else {
                raw.parse::<u32>().ok()
            };
            if !name.is_empty() {
                if let Some(v) = v {
                    out.insert(name.to_string(), v);
                }
            }
        }
    }
    out
}

/// The `== N` literals inside each `_Static_assert`.
fn parse_asserts(text: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let joined = text.replace('\\', " ");
    let mut idx = 0usize;
    while let Some(found) = joined[idx..].find("_Static_assert(") {
        let start = idx + found + "_Static_assert(".len();
        let Some(end) = joined[start..].find(", \"") else {
            break;
        };
        let expr: String = joined[start..start + end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if let Some(eqpos) = expr.find("==") {
            let rhs = expr[eqpos + 2..].trim_end_matches('u');
            if let Ok(v) = rhs.parse::<u32>() {
                out.push((expr[..eqpos].to_string(), v));
            }
        }
        idx = start + end;
    }
    out
}

fn check_header(path: &PathBuf, gates: &mut Vec<Gate>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            gates.push(Gate {
                id: "H0",
                what: format!("read {}", path.display()),
                pass: false,
                detail: e.to_string(),
            });
            return;
        }
    };
    let label = path.display().to_string();
    let d = parse_defines(&text);
    // Header literals are C-style: 0xNN with a u suffix.
    let num = |name: &str| -> Option<u32> {
        let raw = d
            .get(name)?
            .trim()
            .trim_end_matches("ul")
            .trim_end_matches('u')
            .to_string();
        if let Some(hex) = raw.strip_prefix("0x").or(raw.strip_prefix("0X")) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            raw.parse::<u32>().ok()
        }
    };

    let mut g = |id: &'static str, what: String, pass: bool, detail: String| {
        gates.push(Gate {
            id,
            what,
            pass,
            detail,
        })
    };

    g(
        "H1",
        format!("{label}: magic + version"),
        num("PROTO_MAGIC_0") == Some(proto::MAGIC0 as u32)
            && num("PROTO_MAGIC_1") == Some(proto::MAGIC1 as u32)
            && num("PROTO_VERSION") == Some(proto::VERSION as u32),
        format!(
            "header {:02X}{:02X} v{}, rust {:02X}{:02X} v{}",
            num("PROTO_MAGIC_0").unwrap_or(0),
            num("PROTO_MAGIC_1").unwrap_or(0),
            num("PROTO_VERSION").unwrap_or(0),
            proto::MAGIC0,
            proto::MAGIC1,
            proto::VERSION
        ),
    );

    let hdr = num("PROTO_HDR_LEN").unwrap_or(0) as usize;
    let crcl = num("PROTO_CRC_LEN").unwrap_or(0) as usize;
    g(
        "H2",
        format!("{label}: envelope sizes"),
        hdr == proto::HDR_LEN && crcl == proto::CRC_LEN,
        format!(
            "header hdr={hdr} crc={crcl}, rust hdr={} crc={}",
            proto::HDR_LEN,
            proto::CRC_LEN
        ),
    );

    g(
        "H3",
        format!("{label}: max payload"),
        num("PROTO_MAX_PAYLOAD") == Some(proto::MAX_PAYLOAD as u32),
        format!(
            "header {}, rust {}",
            num("PROTO_MAX_PAYLOAD").unwrap_or(0),
            proto::MAX_PAYLOAD
        ),
    );

    let fields = parse_field_list(&text);
    let rust: Vec<(String, usize, usize)> = proto::TELEM_FIELDS
        .iter()
        .map(|(n, o, s)| (n.to_string(), *o, *s))
        .collect();
    g(
        "H4",
        format!("{label}: TELEM field table ({})", fields.len()),
        fields == rust,
        if fields == rust {
            format!("{} fields identical, offsets and sizes match", rust.len())
        } else {
            format!("header {fields:?}\n            rust  {rust:?}")
        },
    );

    let field_sum: usize = fields.iter().map(|(_, _, s)| s).sum();
    g(
        "H5",
        format!("{label}: TELEM payload length"),
        field_sum == proto::TELEM_PAYLOAD_LEN,
        format!(
            "header table sums to {field_sum}, rust constant {}",
            proto::TELEM_PAYLOAD_LEN
        ),
    );

    g(
        "H6",
        format!("{label}: STATIC payload length"),
        num("STATIC_PAYLOAD_LEN") == Some(proto::STATIC_PAYLOAD_LEN as u32),
        format!(
            "header {}, rust {}",
            num("STATIC_PAYLOAD_LEN").unwrap_or(0),
            proto::STATIC_PAYLOAD_LEN
        ),
    );

    let en = parse_enum(&text, "typedef enum");
    let want = [
        ("ProtoTypeHello", proto::msg::HELLO),
        ("ProtoTypeStatic", proto::msg::STATIC),
        ("ProtoTypeTelem", proto::msg::TELEM),
        ("ProtoTypeReqScan", proto::msg::REQ_SCAN),
        ("ProtoTypePing", proto::msg::PING),
    ];
    let bad: Vec<String> = want
        .iter()
        .filter(|(n, v)| en.get(*n) != Some(&(*v as u32)))
        .map(|(n, v)| format!("{n} header={:?} rust={v}", en.get(*n)))
        .collect();
    g(
        "H7",
        format!("{label}: message types"),
        bad.is_empty(),
        bad.join("; "),
    );

    let rust_flags: [(&str, u32); 8] = [
        ("SRC_FLAG_GPU_PMLOG", 0),
        ("SRC_FLAG_GPU_MEMACT", 1),
        ("SRC_FLAG_VRAM_ADL", 2),
        ("SRC_FLAG_VRAM_DXGI", 3),
        ("SRC_FLAG_VRAM_PDH", 4),
        ("SRC_FLAG_MMAP_IO_MASKED", 5),
        ("SRC_FLAG_STRATA_DOWN", 6),
        ("SRC_FLAG_STRATA_NO_KEY", 7),
    ];
    let fbad: Vec<String> = rust_flags
        .iter()
        .filter(|(n, shift)| {
            d.get(*n).map(|s| s.replace(' ', "")) != Some(format!("(1u<<{shift})"))
        })
        .map(|(n, shift)| format!("{n} expected (1u << {shift}) got {:?}", d.get(*n)))
        .collect();
    g(
        "H8",
        format!("{label}: frozen SRC_FLAG bits"),
        fbad.is_empty(),
        fbad.join("; "),
    );

    let asserts = parse_asserts(&text);
    let abad: Vec<String> = asserts
        .iter()
        .filter(|(lhs, rhs)| {
            // Re-evaluate each header assertion against the Rust constants.
            match lhs.as_str() {
                "TELEM_PAYLOAD_LEN" => *rhs != proto::TELEM_PAYLOAD_LEN as u32,
                "TELEM_PAYLOAD_LEN+PROTO_OVERHEAD" => {
                    *rhs != (proto::TELEM_PAYLOAD_LEN + proto::OVERHEAD) as u32
                }
                "PROTO_OVERHEAD" => *rhs != proto::OVERHEAD as u32,
                "STATIC_PAYLOAD_LEN+PROTO_OVERHEAD" => {
                    *rhs != (proto::STATIC_PAYLOAD_LEN + proto::OVERHEAD) as u32
                }
                _ => true,
            }
        })
        .map(|(lhs, rhs)| format!("assert {lhs} == {rhs} does not match the Rust constants"))
        .collect();
    g(
        "H9",
        format!("{label}: _Static_assert literals ({} found)", asserts.len()),
        !asserts.is_empty() && abad.is_empty(),
        if asserts.is_empty() {
            "no _Static_assert found".into()
        } else {
            abad.join("; ")
        },
    );
}

/// Extract `(bit, c_macro)` pairs from the `src_flags_m2.bits` array of protocol.json.
/// The crate has no JSON dependency on purpose, and the block is one entry per line.
fn parse_m2_spec(text: &str) -> Option<(Vec<(u32, String)>, Option<u32>)> {
    let at = text.find("\"src_flags_m2\"")?;
    let block = &text[at..];
    let end = block.find("\"compatibility\"").unwrap_or(block.len());
    let block = &block[..end];
    let mut bits = Vec::new();
    for line in block.lines() {
        let Some(m) = line.find("\"c_macro\": \"SRC_M2_") else {
            continue;
        };
        let name_start = m + "\"c_macro\": \"".len();
        let name_end = line[name_start..].find('"')? + name_start;
        let bit_at = line.find("\"bit\":")? + "\"bit\":".len();
        let digits: String = line[bit_at..]
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        bits.push((digits.parse().ok()?, line[name_start..name_end].to_string()));
    }
    let width = block.find("\"width_bits\":").and_then(|i| {
        let d: String = block[i + "\"width_bits\":".len()..]
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        d.parse().ok()
    });
    Some((bits, width))
}

/// Gates for the additive M2 availability extension: the JSON block must agree with
/// `proto::src_m2`, and the frozen headers must not mention it (they are not modified).
fn check_m2_extension(headers: &[PathBuf], gates: &mut Vec<Gate>) {
    let spec_path = "protocol/v1/protocol.json";
    let text = std::fs::read_to_string(spec_path).unwrap_or_default();
    let want: Vec<(u32, String)> = vec![
        (8, "SRC_M2_CPU_PRESENT".into()),
        (9, "SRC_M2_RAM_PRESENT".into()),
        (10, "SRC_M2_GPU_PRESENT".into()),
        (11, "SRC_M2_VRAM_PRESENT".into()),
        (12, "SRC_M2_GPU_ADLX".into()),
        (13, "SRC_M2_VRAM_ADLX".into()),
    ];
    let rust_mask = want.iter().fold(0u16, |m, (b, _)| m | (1u16 << b));
    let parsed = parse_m2_spec(&text);
    let (bits_ok, width_ok, detail) = match &parsed {
        None => (
            false,
            false,
            "protocol.json has no src_flags_m2 block".to_string(),
        ),
        Some((bits, width)) => (
            *bits == want,
            *width == Some(16),
            format!("spec bits {bits:?}, width_bits {width:?}"),
        ),
    };
    gates.push(Gate {
        id: "M2a",
        what: "protocol.json src_flags_m2 bits 8..13 and macro names".into(),
        pass: bits_ok,
        detail,
    });
    gates.push(Gate {
        id: "M2b",
        what: "protocol.json src_flags_m2 declares a 16-bit field".into(),
        pass: width_ok,
        detail: format!("width_bits {:?}", parsed.as_ref().and_then(|p| p.1)),
    });
    gates.push(Gate {
        id: "M2c",
        what: "proto.rs src_m2 constants equal the spec bits".into(),
        pass: rust_mask == proto::src_m2::ALL
            && proto::src_m2::CPU_PRESENT == 1 << 8
            && proto::src_m2::RAM_PRESENT == 1 << 9
            && proto::src_m2::GPU_PRESENT == 1 << 10
            && proto::src_m2::VRAM_PRESENT == 1 << 11
            && proto::src_m2::GPU_ADLX == 1 << 12
            && proto::src_m2::VRAM_ADLX == 1 << 13,
        detail: format!(
            "rust ALL {:#06x}, spec mask {:#06x}",
            proto::src_m2::ALL,
            rust_mask
        ),
    });
    let touched: Vec<String> = headers
        .iter()
        .filter(|p| {
            std::fs::read_to_string(p)
                .map(|t| t.contains("SRC_M2_"))
                .unwrap_or(true)
        })
        .map(|p| p.display().to_string())
        .collect();
    gates.push(Gate {
        id: "M2d",
        what: "frozen proto.h copies do not define any SRC_M2_ macro".into(),
        pass: touched.is_empty(),
        detail: if touched.is_empty() {
            "headers untouched by the extension".into()
        } else {
            format!("found in {touched:?}")
        },
    });
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let check = args.iter().any(|a| a == "--check");
    let json_out = args
        .iter()
        .position(|a| a == "--json-out")
        .and_then(|i| args.get(i + 1))
        .cloned();

    // Positional args are header paths; the value after --json-out is not one.
    let json_at = args.iter().position(|a| a == "--json-out");
    let mut paths: Vec<PathBuf> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && Some(*i) != json_at.map(|j| j + 1))
        .map(|(_, a)| PathBuf::from(a))
        .collect();
    if paths.is_empty() {
        // Both frozen copies, by default.
        paths.push(PathBuf::from(
            "flipper/applications_user/pc_monitor/proto.h",
        ));
        paths.push(PathBuf::from("flipper/applications_user/cdc_probe/proto.h"));
    }

    let mut gates: Vec<Gate> = Vec::new();
    for p in &paths {
        check_header(p, &mut gates);
    }

    // The two copies must remain byte-identical (fap_meta.py --check-proto enforces the
    // same rule; doing it here too keeps the Rust-side gate self-contained).
    if paths.len() == 2 {
        let a = std::fs::read(&paths[0]);
        let b = std::fs::read(&paths[1]);
        let same = matches!((&a, &b), (Ok(x), Ok(y)) if x == y);
        gates.push(Gate {
            id: "H10",
            what: "proto.h copies byte-identical".into(),
            pass: same,
            detail: if same {
                format!("{} == {}", paths[0].display(), paths[1].display())
            } else {
                "copies differ".into()
            },
        });
    }

    check_m2_extension(&paths, &mut gates);

    let passed = gates.iter().filter(|g| g.pass).count();
    for g in &gates {
        println!(
            "[{}] {} {} - {}",
            if g.pass { "PASS" } else { "FAIL" },
            g.id,
            g.what,
            g.detail
        );
    }
    println!("protocol parity: {}/{} gates", passed, gates.len());

    if let Some(path) = json_out {
        let items: Vec<String> = gates
            .iter()
            .map(|g| {
                format!(
                    "    {{ \"id\": \"{}\", \"what\": \"{}\", \"pass\": {}, \"detail\": \"{}\" }}",
                    g.id,
                    g.what.replace('"', "'"),
                    g.pass,
                    g.detail.replace('"', "'").replace('\n', " ")
                )
            })
            .collect();
        let body = format!(
            "{{\n  \"check\": \"proto_parity\",\n  \"passed\": {},\n  \"total\": {},\n  \"verdict\": {},\n  \"gates\": [\n{}\n  ]\n}}\n",
            passed,
            gates.len(),
            passed == gates.len(),
            items.join(",\n")
        );
        if let Err(e) = std::fs::write(&path, body) {
            println!("json-out failed: {e}");
            exit(2);
        }
        println!("wrote {path}");
    }

    if !check {
        println!("(no --check given: nothing enforced)");
        return;
    }
    if passed != gates.len() {
        exit(1);
    }
}
