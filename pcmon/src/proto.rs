//! Wire protocol v1 - host side.
//!
//! This module is the Rust half of the mirror described at the top of
//! `flipper/applications_user/pc_monitor/proto.h`. That header says it is a
//! hand-written mirror of `pcmon/src/proto.rs`; `src/bin/gen_protocol.rs` checks that
//! the two still agree (gate G3 parity).
//!
//! Frame envelope (big-endian lengths, no struct casting on either side):
//!   `[0] 0xF7 | [1] 0x50 | [2] version | [3] type | [4..5] payload_len_be16`
//!   `[6..] payload | [last] crc8`, frame_len = payload_len + 7.
//!
//! crc8 is CRC-8 (poly 0x07, init 0x00, xorout 0x00, non-reflected) over
//! `version + type + len + payload`, i.e. bytes `[2 .. 5+payload_len]`.

/// Frame envelope constants (`PROTO_*` in proto.h).
pub const MAGIC0: u8 = 0xF7;
pub const MAGIC1: u8 = 0x50;
pub const VERSION: u8 = 0x01;
pub const HDR_LEN: usize = 6;
pub const CRC_LEN: usize = 1;
pub const OVERHEAD: usize = HDR_LEN + CRC_LEN; // == 7
pub const MAX_PAYLOAD: usize = 64;
pub const MAX_FRAME: usize = OVERHEAD + MAX_PAYLOAD; // == 71

/// Message types (`ProtoType` in proto.h).
pub mod msg {
    pub const HELLO: u8 = 0x01; // host -> flipper, payload 0
    pub const STATIC: u8 = 0x02; // host -> flipper, payload 44
    pub const TELEM: u8 = 0x03; // host -> flipper, payload 36
    pub const REQ_SCAN: u8 = 0x04; // flipper -> host, payload 0
    pub const PING: u8 = 0x05; // either direction, payload 4
}

/// TELEM payload field table: `(name, offset, size)` - `TELEM_FIELD_LIST` in proto.h.
/// Offsets are explicit so the generated header and the hand-written header can be
/// compared field by field, and so `fap_meta.py --check-proto` has something exact to
/// match against.
pub const TELEM_FIELDS: &[(&str, usize, usize)] = &[
    ("seq", 0, 1),
    ("cpu_x10", 1, 2),
    ("ram_used_mib", 3, 2),
    ("ram_total_mib", 5, 2),
    ("gpu_gfx_x10", 7, 2),
    ("gpu_memact_x10", 9, 2),
    ("gpu_temp_c16", 11, 2),
    ("vram_used_mib", 13, 2),
    ("vram_total_mib", 15, 2),
    ("strata_state", 17, 1),
    ("tok_s_x10", 18, 2),
    ("strata_ram_ws_mib", 20, 2),
    ("strata_ram_priv_mib", 22, 2),
    ("strata_gpu_x10", 24, 2),
    ("strata_vram_mib", 26, 2),
    ("strata_disk_100mib", 28, 2),
    ("strata_rd_kibs", 30, 2),
    ("strata_wr_kibs", 32, 2),
    ("src_flags", 34, 2),
];

/// Sum of the declared field sizes; must stay 36 (gate G3 `_Static_assert`).
pub const TELEM_PAYLOAD_LEN: usize = 36;
/// STATIC payload: size locked in M1, field layout finalised in M4.
pub const STATIC_PAYLOAD_LEN: usize = 44;
/// PING payload length (layouts are still per-build, see protocol.json).
pub const PING_PAYLOAD_LEN: usize = 4;

/// Named TELEM offsets, generated-style. Kept as constants because the collectors
/// write fields by name and a typo in a literal offset is exactly the class of bug the
/// explicit table exists to prevent.
pub mod off {
    pub const SEQ: usize = 0;
    pub const CPU_X10: usize = 1;
    pub const RAM_USED_MIB: usize = 3;
    pub const RAM_TOTAL_MIB: usize = 5;
    pub const GPU_GFX_X10: usize = 7;
    pub const GPU_MEMACT_X10: usize = 9;
    pub const GPU_TEMP_C16: usize = 11;
    pub const VRAM_USED_MIB: usize = 13;
    pub const VRAM_TOTAL_MIB: usize = 15;
    pub const STRATA_STATE: usize = 17;
    pub const TOK_S_X10: usize = 18;
    pub const STRATA_RAM_WS_MIB: usize = 20;
    pub const STRATA_RAM_PRIV_MIB: usize = 22;
    pub const STRATA_GPU_X10: usize = 24;
    pub const STRATA_VRAM_MIB: usize = 26;
    pub const STRATA_DISK_100MIB: usize = 28;
    pub const STRATA_RD_KIBS: usize = 30;
    pub const STRATA_WR_KIBS: usize = 32;
    pub const SRC_FLAGS: usize = 34;
}

/// TELEM source-flag bits (`SRC_FLAG_*` in proto.h). These are the frozen v1 bits.
pub mod src_flag {
    pub const GPU_PMLOG: u16 = 1 << 0;
    pub const GPU_MEMACT: u16 = 1 << 1;
    pub const VRAM_ADL: u16 = 1 << 2;
    pub const VRAM_DXGI: u16 = 1 << 3;
    pub const VRAM_PDH: u16 = 1 << 4;
    pub const MMAP_IO_MASKED: u16 = 1 << 5;
    pub const STRATA_DOWN: u16 = 1 << 6;
    pub const STRATA_NO_KEY: u16 = 1 << 7;
}

/// M2 availability extension (bits 8..13 of the same 16-bit big-endian field).
///
/// Specified in `protocol/v1/protocol.json` (`src_flags_m2`), audited in
/// `artifacts/m2/proto_width.json`, honoured by `pc_monitor.c` (which defines the same six
/// macros locally because the frozen `proto.h` copies must not change). Direction is
/// host -> Flipper only. The frame layout, payload size, CRC and sequence rules are the
/// v1 ones: this extension only gives meaning to bits the frozen header left unused.
///
/// Rules (the normative text is in `protocol.json`):
/// * a frame with **any** of bits 8..13 set is an *M2 frame*; the four presence bits then
///   say, per metric, whether the value pair in the payload is a measurement. An absent
///   metric's bytes are zero and carry no meaning;
/// * a frame with none of bits 8..13 set is *legacy* and keeps the exact M5/M5b meaning;
/// * bits 12/13 only say the value came from ADLX; presence always governs, so a source
///   bit without its presence bit is a contradiction and the metric is absent;
/// * bits 14..15 are reserved and must be zero.
pub mod src_m2 {
    pub const CPU_PRESENT: u16 = 1 << 8;
    pub const RAM_PRESENT: u16 = 1 << 9;
    pub const GPU_PRESENT: u16 = 1 << 10;
    pub const VRAM_PRESENT: u16 = 1 << 11;
    pub const GPU_ADLX: u16 = 1 << 12;
    pub const VRAM_ADLX: u16 = 1 << 13;
    /// Everything the M2 extension can set below the frozen low byte.
    pub const ALL: u16 =
        CPU_PRESENT | RAM_PRESENT | GPU_PRESENT | VRAM_PRESENT | GPU_ADLX | VRAM_ADLX;
    /// The four per-metric presence bits.
    pub const PRESENCE: u16 = CPU_PRESENT | RAM_PRESENT | GPU_PRESENT | VRAM_PRESENT;
    /// The two source bits (informational).
    pub const SOURCE: u16 = GPU_ADLX | VRAM_ADLX;
    /// Reserved bits above the extension.
    pub const RESERVED: u16 = 0xC000;

    /// True when the frame uses the M2 extension at all.
    pub fn is_m2_frame(flags: u16) -> bool {
        flags & ALL != 0
    }

    /// Every way a flag word contradicts the documented rules. The host never emits any of
    /// these; the list exists so the rules are executable and testable.
    pub fn contradictions(flags: u16) -> Vec<&'static str> {
        use super::src_flag;
        let mut out = Vec::new();
        if flags & GPU_ADLX != 0 && flags & GPU_PRESENT == 0 {
            out.push("GPU_ADLX without GPU_PRESENT");
        }
        if flags & VRAM_ADLX != 0 && flags & VRAM_PRESENT == 0 {
            out.push("VRAM_ADLX without VRAM_PRESENT");
        }
        if is_m2_frame(flags) && flags & src_flag::STRATA_NO_KEY != 0 {
            out.push("STRATA_NO_KEY on an M2 frame (a system metric must not use it)");
        }
        if flags & RESERVED != 0 {
            out.push("reserved bits 14..15 set");
        }
        out
    }
}

/// Which of the four system metrics the dashboard may show, as `pc_monitor.c` decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemAvail {
    pub cpu: bool,
    pub ram: bool,
    pub gpu: bool,
    pub vram: bool,
}

/// Rust mirror of the firmware's system-metric availability rules
/// (`system_pct_avail`, `system_ratio_avail` and their M2 variants in `pc_monitor.c`).
///
/// `fresh` is the firmware's freshness gate (a non-placeholder TELEM younger than
/// `TELEM_STALE_MS`). Legacy frames follow the M5b rules byte for byte; M2 frames add the
/// per-metric presence bit and the `0xFFFF` rejection on top of the same range checks.
/// Nothing here reads a Strata flag.
pub fn system_availability(fresh: bool, t: &Telem) -> SystemAvail {
    let m2 = src_m2::is_m2_frame(t.src_flags);
    let pct = |present: u16, x10: u16| -> bool {
        if !fresh {
            return false;
        }
        if m2 && (t.src_flags & present == 0 || x10 == 0xFFFF) {
            return false;
        }
        x10 <= 1000
    };
    let ratio = |present: u16, used: u16, total: u16| -> bool {
        if !fresh {
            return false;
        }
        if m2 && (t.src_flags & present == 0 || used == 0xFFFF || total == 0xFFFF) {
            return false;
        }
        total != 0 && used <= total
    };
    SystemAvail {
        cpu: pct(src_m2::CPU_PRESENT, t.cpu_x10),
        ram: ratio(src_m2::RAM_PRESENT, t.ram_used_mib, t.ram_total_mib),
        gpu: pct(src_m2::GPU_PRESENT, t.gpu_gfx_x10),
        vram: ratio(src_m2::VRAM_PRESENT, t.vram_used_mib, t.vram_total_mib),
    }
}

/// CRC-8, poly 0x07, init 0x00, non-reflected. Mirrors `proto_crc8()` in proto.h and
/// `crc8()` in `tools/cdc_loopback_test.py`.
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0x00;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Error from [`build_frame`].
#[derive(Debug, PartialEq, Eq)]
pub enum BuildError {
    PayloadTooLong(usize),
}

/// Serialise a frame exactly as the frozen envelope requires.
pub fn build_frame(msg_type: u8, payload: &[u8]) -> Result<Vec<u8>, BuildError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(BuildError::PayloadTooLong(payload.len()));
    }
    let mut out = Vec::with_capacity(OVERHEAD + payload.len());
    out.push(MAGIC0);
    out.push(MAGIC1);
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(VERSION);
    body.push(msg_type);
    body.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    body.extend_from_slice(payload);
    let c = crc8(&body);
    out.extend_from_slice(&body);
    out.push(c);
    Ok(out)
}

/// Why an inbound frame was rejected. Mirrors the reasons the firmware parser records
/// so the host and the device can be compared during hardware gates.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    Short,
    BadMagic,
    BadVersion(u8),
    BadCrc { expected: u8, found: u8 },
    PayloadTooLong(u16),
}

/// A successfully parsed frame.
#[derive(Debug, PartialEq, Eq)]
pub struct Incoming {
    pub msg_type: u8,
    pub payload: Vec<u8>,
}

/// Resyncing stream parser - the host-side twin of the C parser used by the firmware
/// and by `tools/cdc_loopback_test.py::parse_frames`. Consumes every byte it has
/// resolved and leaves a partial tail in `buf`.
pub fn parse_frames(buf: &mut Vec<u8>) -> Vec<Result<Incoming, ParseError>> {
    let mut out = Vec::new();
    let mut consumed = 0usize;
    loop {
        let rest = &buf[consumed..];
        // Resync on the first magic byte.
        let pos = match rest.iter().position(|&b| b == MAGIC0) {
            Some(p) => p,
            None => {
                consumed = buf.len();
                break;
            }
        };
        consumed += pos;
        let rest = &buf[consumed..];
        if rest.len() < HDR_LEN {
            break; // need a header before deciding anything
        }
        if rest[1] != MAGIC1 {
            consumed += 1;
            out.push(Err(ParseError::BadMagic));
            continue;
        }
        let plen = u16::from_be_bytes([rest[4], rest[5]]);
        if plen as usize > MAX_PAYLOAD {
            consumed += 1;
            out.push(Err(ParseError::PayloadTooLong(plen)));
            continue;
        }
        let total = OVERHEAD + plen as usize;
        if rest.len() < total {
            break; // partial frame, wait for more bytes
        }
        if rest[2] != VERSION {
            consumed += 1;
            out.push(Err(ParseError::BadVersion(rest[2])));
            continue;
        }
        let body = &rest[2..6 + plen as usize];
        let found = rest[6 + plen as usize];
        let expected = crc8(body);
        if found != expected {
            consumed += 1;
            out.push(Err(ParseError::BadCrc { expected, found }));
            continue;
        }
        out.push(Ok(Incoming {
            msg_type: rest[3],
            payload: rest[6..6 + plen as usize].to_vec(),
        }));
        consumed += total;
    }
    if consumed > 0 {
        buf.drain(0..consumed);
    }
    out
}

/// 8-bit sequence gap math - MUST stay unsigned modular (proto.h note, spec
/// `seq_rules`). Staleness is never decided from seq.
pub fn seq_delta(now: u8, last: u8) -> u8 {
    now.wrapping_sub(last)
}

#[derive(Debug, PartialEq, Eq)]
pub enum SeqMove {
    Duplicate,
    InOrder,
    Lost(u8),
}

pub fn seq_classify(now: u8, last: u8) -> SeqMove {
    match seq_delta(now, last) {
        0 => SeqMove::Duplicate,
        1 => SeqMove::InOrder,
        d => SeqMove::Lost(d - 1),
    }
}

/// A TELEM payload: every u16 field big-endian at its frozen offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Telem {
    pub seq: u8,
    pub cpu_x10: u16,
    pub ram_used_mib: u16,
    pub ram_total_mib: u16,
    pub gpu_gfx_x10: u16,
    pub gpu_memact_x10: u16,
    pub gpu_temp_c16: u16,
    pub vram_used_mib: u16,
    pub vram_total_mib: u16,
    pub strata_state: u8,
    pub tok_s_x10: u16,
    pub strata_ram_ws_mib: u16,
    pub strata_ram_priv_mib: u16,
    pub strata_gpu_x10: u16,
    pub strata_vram_mib: u16,
    pub strata_disk_100mib: u16,
    pub strata_rd_kibs: u16,
    pub strata_wr_kibs: u16,
    pub src_flags: u16,
}

impl Telem {
    /// The M5 liveness signature: all metric bytes zero AND
    /// `src_flags == SRC_FLAG_STRATA_DOWN`. It keeps sequence accounting alive and is
    /// never a measurement - a display must show it as unavailable, never as 0.
    ///
    /// M2 still emits exactly this when **no** metric is valid, because it is what
    /// accepted gate M5 C3 keys on.
    pub fn placeholder(seq: u8) -> Self {
        Telem {
            seq,
            src_flags: src_flag::STRATA_DOWN,
            ..Telem::default()
        }
    }

    pub fn to_payload(&self) -> Vec<u8> {
        let mut p = vec![0u8; TELEM_PAYLOAD_LEN];
        p[off::SEQ] = self.seq;
        let put =
            |p: &mut Vec<u8>, at: usize, v: u16| p[at..at + 2].copy_from_slice(&v.to_be_bytes());
        put(&mut p, off::CPU_X10, self.cpu_x10);
        put(&mut p, off::RAM_USED_MIB, self.ram_used_mib);
        put(&mut p, off::RAM_TOTAL_MIB, self.ram_total_mib);
        put(&mut p, off::GPU_GFX_X10, self.gpu_gfx_x10);
        put(&mut p, off::GPU_MEMACT_X10, self.gpu_memact_x10);
        put(&mut p, off::GPU_TEMP_C16, self.gpu_temp_c16);
        put(&mut p, off::VRAM_USED_MIB, self.vram_used_mib);
        put(&mut p, off::VRAM_TOTAL_MIB, self.vram_total_mib);
        p[off::STRATA_STATE] = self.strata_state;
        put(&mut p, off::TOK_S_X10, self.tok_s_x10);
        put(&mut p, off::STRATA_RAM_WS_MIB, self.strata_ram_ws_mib);
        put(&mut p, off::STRATA_RAM_PRIV_MIB, self.strata_ram_priv_mib);
        put(&mut p, off::STRATA_GPU_X10, self.strata_gpu_x10);
        put(&mut p, off::STRATA_VRAM_MIB, self.strata_vram_mib);
        put(&mut p, off::STRATA_DISK_100MIB, self.strata_disk_100mib);
        put(&mut p, off::STRATA_RD_KIBS, self.strata_rd_kibs);
        put(&mut p, off::STRATA_WR_KIBS, self.strata_wr_kibs);
        put(&mut p, off::SRC_FLAGS, self.src_flags);
        p
    }

    /// Decode a TELEM payload. Rejects the wrong length rather than padding: a short
    /// buffer here is a host bug and must not become a silent zero.
    pub fn from_payload(p: &[u8]) -> Result<Telem, usize> {
        if p.len() != TELEM_PAYLOAD_LEN {
            return Err(p.len());
        }
        let get = |at: usize| u16::from_be_bytes([p[at], p[at + 1]]);
        Ok(Telem {
            seq: p[off::SEQ],
            cpu_x10: get(off::CPU_X10),
            ram_used_mib: get(off::RAM_USED_MIB),
            ram_total_mib: get(off::RAM_TOTAL_MIB),
            gpu_gfx_x10: get(off::GPU_GFX_X10),
            gpu_memact_x10: get(off::GPU_MEMACT_X10),
            gpu_temp_c16: get(off::GPU_TEMP_C16),
            vram_used_mib: get(off::VRAM_USED_MIB),
            vram_total_mib: get(off::VRAM_TOTAL_MIB),
            strata_state: p[off::STRATA_STATE],
            tok_s_x10: get(off::TOK_S_X10),
            strata_ram_ws_mib: get(off::STRATA_RAM_WS_MIB),
            strata_ram_priv_mib: get(off::STRATA_RAM_PRIV_MIB),
            strata_gpu_x10: get(off::STRATA_GPU_X10),
            strata_vram_mib: get(off::STRATA_VRAM_MIB),
            strata_disk_100mib: get(off::STRATA_DISK_100MIB),
            strata_rd_kibs: get(off::STRATA_RD_KIBS),
            strata_wr_kibs: get(off::STRATA_WR_KIBS),
            src_flags: get(off::SRC_FLAGS),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc8_matches_the_standard_check_value() {
        // CRC-8 (poly 0x07, init 0x00, non-reflected) check value for "123456789".
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc8(b""), 0x00);
    }

    #[test]
    fn field_table_is_exact_and_gapless() {
        let mut covered = vec![false; TELEM_PAYLOAD_LEN];
        let mut sum = 0usize;
        for (name, at, size) in TELEM_FIELDS {
            sum += size;
            assert!(!name.is_empty());
            for cell in &mut covered[*at..*at + *size] {
                assert!(!*cell, "field {name} overlaps another field");
                *cell = true;
            }
        }
        assert_eq!(sum, TELEM_PAYLOAD_LEN, "field sizes must sum to 36");
        assert!(covered.iter().all(|c| *c), "every payload byte is covered");
    }

    #[test]
    fn named_offsets_agree_with_the_table() {
        for (name, at, _) in TELEM_FIELDS {
            let named = match *name {
                "seq" => off::SEQ,
                "cpu_x10" => off::CPU_X10,
                "ram_used_mib" => off::RAM_USED_MIB,
                "ram_total_mib" => off::RAM_TOTAL_MIB,
                "gpu_gfx_x10" => off::GPU_GFX_X10,
                "gpu_memact_x10" => off::GPU_MEMACT_X10,
                "gpu_temp_c16" => off::GPU_TEMP_C16,
                "vram_used_mib" => off::VRAM_USED_MIB,
                "vram_total_mib" => off::VRAM_TOTAL_MIB,
                "strata_state" => off::STRATA_STATE,
                "tok_s_x10" => off::TOK_S_X10,
                "strata_ram_ws_mib" => off::STRATA_RAM_WS_MIB,
                "strata_ram_priv_mib" => off::STRATA_RAM_PRIV_MIB,
                "strata_gpu_x10" => off::STRATA_GPU_X10,
                "strata_vram_mib" => off::STRATA_VRAM_MIB,
                "strata_disk_100mib" => off::STRATA_DISK_100MIB,
                "strata_rd_kibs" => off::STRATA_RD_KIBS,
                "strata_wr_kibs" => off::STRATA_WR_KIBS,
                "src_flags" => off::SRC_FLAGS,
                _ => panic!("offset constant missing for {name}"),
            };
            assert_eq!(named, *at, "offset constant out of sync for {name}");
        }
    }

    #[test]
    fn frame_sizes_match_the_frozen_static_asserts() {
        // Mirrors the four _Static_assert lines in proto.h (gate G3).
        assert_eq!(OVERHEAD, 7);
        assert_eq!(TELEM_PAYLOAD_LEN + OVERHEAD, 43);
        assert_eq!(STATIC_PAYLOAD_LEN + OVERHEAD, 51);
        assert_eq!(MAX_FRAME, 71);
        assert_eq!(
            build_frame(msg::TELEM, &Telem::default().to_payload())
                .unwrap()
                .len(),
            43
        );
        assert_eq!(
            build_frame(msg::STATIC, &[0u8; STATIC_PAYLOAD_LEN])
                .unwrap()
                .len(),
            51
        );
        assert_eq!(build_frame(msg::HELLO, &[]).unwrap().len(), 7);
    }

    #[test]
    fn frame_envelope_layout_is_exact() {
        let f = build_frame(msg::TELEM, &Telem::placeholder(7).to_payload()).unwrap();
        assert_eq!(f[0], 0xF7);
        assert_eq!(f[1], 0x50);
        assert_eq!(f[2], VERSION);
        assert_eq!(f[3], msg::TELEM);
        assert_eq!(u16::from_be_bytes([f[4], f[5]]), 36);
        assert_eq!(f[6 + 34], 0x00); // src_flags high byte
        assert_eq!(f[6 + 35], 0x40); // src_flags low byte == SRC_FLAG_STRATA_DOWN
        assert_eq!(f[f.len() - 1], crc8(&f[2..6 + 36]));
    }

    #[test]
    fn placeholder_is_the_m5_liveness_signature() {
        let p = Telem::placeholder(3).to_payload();
        assert_eq!(p.len(), 36);
        let metric_bytes: Vec<u8> = p
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 0 && *i < 34)
            .map(|(_, b)| *b)
            .collect();
        assert!(metric_bytes.iter().all(|b| *b == 0));
        assert_eq!(u16::from_be_bytes([p[34], p[35]]), src_flag::STRATA_DOWN);
    }

    #[test]
    fn telem_round_trips() {
        let t = Telem {
            seq: 200,
            cpu_x10: 1234,
            ram_used_mib: 16000,
            ram_total_mib: 32768,
            gpu_gfx_x10: 615,
            gpu_memact_x10: 250,
            gpu_temp_c16: 48 + 16,
            vram_used_mib: 980,
            vram_total_mib: 16304,
            strata_state: 1,
            tok_s_x10: 0,
            src_flags: src_flag::STRATA_DOWN | src_m2::CPU_PRESENT | src_m2::GPU_ADLX,
            ..Telem::default()
        };
        assert_eq!(Telem::from_payload(&t.to_payload()).unwrap(), t);
    }

    #[test]
    fn short_telem_payload_is_rejected_not_padded() {
        assert_eq!(Telem::from_payload(&[0u8; 35]), Err(35));
    }

    #[test]
    fn oversized_payload_is_refused() {
        assert_eq!(
            build_frame(msg::STATIC, &vec![0u8; MAX_PAYLOAD + 1]),
            Err(BuildError::PayloadTooLong(65))
        );
    }

    #[test]
    fn seq_gap_math_is_modular_across_the_wrap() {
        assert_eq!(seq_classify(0, 255), SeqMove::InOrder);
        assert_eq!(seq_classify(255, 255), SeqMove::Duplicate);
        assert_eq!(seq_classify(5, 2), SeqMove::Lost(2));
        assert_eq!(seq_classify(2, 254), SeqMove::Lost(3));
    }

    #[test]
    fn parser_round_trips_and_survives_garbage() {
        let mut stream = Vec::new();
        stream.extend(build_frame(msg::HELLO, &[]).unwrap());
        stream.extend(build_frame(msg::TELEM, &Telem::placeholder(1).to_payload()).unwrap());
        stream.extend_from_slice(b"\x00\xff\xf7\x00junk"); // includes a false magic
        stream.extend(build_frame(msg::PING, &[0, 0, 0, 5]).unwrap());
        let mut buf = stream;
        let frames = parse_frames(&mut buf);
        let ok: Vec<u8> = frames
            .iter()
            .filter_map(|f| f.as_ref().ok().map(|i| i.msg_type))
            .collect();
        assert_eq!(ok, vec![msg::HELLO, msg::TELEM, msg::PING]);
        assert!(frames
            .iter()
            .any(|f| matches!(f, Err(ParseError::BadMagic))));
        assert!(buf.is_empty(), "every byte should have been resolved");
    }

    #[test]
    fn parser_detects_crc_corruption_and_resyncs_one_byte_forward() {
        let mut good = build_frame(msg::TELEM, &Telem::placeholder(9).to_payload()).unwrap();
        let n = good.len();
        good[n - 1] ^= 0xA5;
        let mut buf = good.clone();
        buf.extend(build_frame(msg::TELEM, &Telem::placeholder(10).to_payload()).unwrap());
        let frames = parse_frames(&mut buf);
        assert!(frames
            .iter()
            .any(|f| matches!(f, Err(ParseError::BadCrc { .. }))));
        assert_eq!(
            frames
                .iter()
                .filter_map(|f| f.as_ref().ok())
                .filter(|i| i.msg_type == msg::TELEM)
                .count(),
            1,
            "the intact frame must still be recovered"
        );
    }

    #[test]
    fn parser_leaves_a_partial_frame_in_the_buffer() {
        let full = build_frame(msg::TELEM, &Telem::placeholder(4).to_payload()).unwrap();
        let mut buf = full[..20].to_vec();
        let frames = parse_frames(&mut buf);
        assert!(frames.is_empty());
        assert_eq!(buf.len(), 20);
        buf.extend_from_slice(&full[20..]);
        let frames = parse_frames(&mut buf);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].is_ok());
        assert!(buf.is_empty());
    }

    #[test]
    fn m2_bits_live_only_in_the_high_byte() {
        assert_eq!(src_m2::ALL & 0x00FF, 0);
        assert_eq!(src_m2::ALL, 0x3F00);
        // The frozen low byte must stay reachable for legacy frames.
        assert_eq!(src_flag::STRATA_DOWN, 0x0040);
    }

    // ---- Phase 1: src_flags is 16 bits end to end on the wire ---------------------------

    /// A TELEM whose other fields are all distinct non-zero values, so a flag word that
    /// leaks into (or is clobbered by) a neighbour is visible in the comparison.
    fn marked(src_flags: u16) -> Telem {
        Telem {
            seq: 0xA5,
            cpu_x10: 0x0102,
            ram_used_mib: 0x0304,
            ram_total_mib: 0x0506,
            gpu_gfx_x10: 0x0708,
            gpu_memact_x10: 0x090A,
            gpu_temp_c16: 0x0B0C,
            vram_used_mib: 0x0D0E,
            vram_total_mib: 0x0F10,
            strata_state: 0x11,
            tok_s_x10: 0x1213,
            strata_ram_ws_mib: 0x1415,
            strata_ram_priv_mib: 0x1617,
            strata_gpu_x10: 0x1819,
            strata_vram_mib: 0x1A1B,
            strata_disk_100mib: 0x1C1D,
            strata_rd_kibs: 0x1E1F,
            strata_wr_kibs: 0x2021,
            src_flags,
        }
    }

    /// Encode -> frame -> stream parser -> decode, returning everything that was observed.
    fn through_the_wire(t: &Telem) -> (Vec<u8>, Telem) {
        let frame = build_frame(msg::TELEM, &t.to_payload()).unwrap();
        let mut buf = frame.clone();
        let mut got = parse_frames(&mut buf);
        assert_eq!(got.len(), 1, "exactly one frame must come out");
        assert!(buf.is_empty());
        let inc = got.remove(0).expect("frame must parse");
        assert_eq!(inc.msg_type, msg::TELEM);
        (
            frame,
            Telem::from_payload(&inc.payload).expect("36-byte payload"),
        )
    }

    #[test]
    fn each_m2_bit_8_to_13_survives_alone_and_touches_nothing_else() {
        let base = build_frame(msg::TELEM, &marked(0).to_payload()).unwrap();
        for bit in 8..=13u16 {
            let flags = 1u16 << bit;
            let t = marked(flags);
            let (frame, back) = through_the_wire(&t);
            assert_eq!(back, t, "bit {bit} changed another field");
            assert_eq!(back.src_flags, flags, "bit {bit} did not survive");
            // Big-endian: bits 8..13 are the HIGH byte at payload offset 34.
            assert_eq!(frame[6 + 34], (flags >> 8) as u8, "bit {bit} high byte");
            assert_eq!(frame[6 + 35], 0x00, "bit {bit} must not reach the low byte");
            // Versus a zero-flag frame only offset 34 and the CRC byte may differ.
            let diff: Vec<usize> = (0..frame.len()).filter(|i| frame[*i] != base[*i]).collect();
            assert_eq!(
                diff,
                vec![6 + 34, frame.len() - 1],
                "bit {bit} diff {diff:?}"
            );
        }
    }

    #[test]
    fn all_six_m2_bits_together_survive() {
        let t = marked(src_m2::ALL);
        let (frame, back) = through_the_wire(&t);
        assert_eq!(back, t);
        assert_eq!(back.src_flags, 0x3F00);
        assert_eq!((frame[6 + 34], frame[6 + 35]), (0x3F, 0x00));
    }

    #[test]
    fn m2_bits_combined_with_every_low_bit_survive() {
        for low in 0..=0xFFu16 {
            for hi in [src_m2::CPU_PRESENT, src_m2::VRAM_ADLX, src_m2::ALL] {
                let flags = hi | low;
                let t = marked(flags);
                let (frame, back) = through_the_wire(&t);
                assert_eq!(back, t, "flags {flags:#06x}");
                assert_eq!(
                    u16::from_be_bytes([frame[6 + 34], frame[6 + 35]]),
                    flags,
                    "flags {flags:#06x} on the wire"
                );
            }
        }
        // The documented real-world combination: Strata down plus all four present + ADLX.
        let flags = src_flag::STRATA_DOWN | src_m2::ALL;
        assert_eq!(flags, 0x3F40);
        assert_eq!(through_the_wire(&marked(flags)).1.src_flags, 0x3F40);
    }

    #[test]
    fn every_u16_flag_value_round_trips() {
        for flags in 0..=u16::MAX {
            let t = marked(flags);
            assert_eq!(
                Telem::from_payload(&t.to_payload()).unwrap(),
                t,
                "{flags:#06x}"
            );
        }
    }

    #[test]
    fn payload_length_and_frame_offsets_are_exact_for_m2_flags() {
        let t = marked(0x3F40);
        let payload = t.to_payload();
        assert_eq!(payload.len(), 36);
        let frame = build_frame(msg::TELEM, &payload).unwrap();
        assert_eq!(frame.len(), 43);
        assert_eq!(&frame[0..2], &[0xF7, 0x50]);
        assert_eq!(frame[2], VERSION);
        assert_eq!(frame[3], msg::TELEM);
        assert_eq!(u16::from_be_bytes([frame[4], frame[5]]), 36);
        assert_eq!(frame[6], 0xA5, "seq at payload offset 0");
        assert_eq!(
            &frame[6 + 34..6 + 36],
            &[0x3F, 0x40],
            "src_flags is the last field"
        );
        assert_eq!(
            frame[42],
            crc8(&frame[2..42]),
            "CRC covers version..payload"
        );
        // A flag change must change the CRC, i.e. the high byte is inside CRC coverage.
        let other = build_frame(msg::TELEM, &marked(0x0040).to_payload()).unwrap();
        assert_ne!(frame[42], other[42]);
    }

    #[test]
    fn flipping_a_high_flag_bit_in_flight_fails_the_crc() {
        let mut frame = build_frame(msg::TELEM, &marked(0x0F40).to_payload()).unwrap();
        frame[6 + 34] ^= 0x10; // bit 12
        let mut buf = frame;
        let out = parse_frames(&mut buf);
        assert!(out
            .iter()
            .any(|f| matches!(f, Err(ParseError::BadCrc { .. }))));
        assert!(out.iter().all(|f| f.is_err()), "no half-applied frame");
    }

    #[test]
    fn m2_bits_do_not_disturb_the_envelope_across_the_sequence_wrap() {
        let mut stream = Vec::new();
        for i in 0..300u32 {
            let mut t = marked(src_flag::STRATA_DOWN | src_m2::ALL);
            t.seq = (i % 256) as u8;
            let f = build_frame(msg::TELEM, &t.to_payload()).unwrap();
            assert_eq!(f.len(), 43);
            stream.extend(f);
        }
        let mut buf = stream;
        let frames = parse_frames(&mut buf);
        assert!(buf.is_empty());
        let mut last: Option<u8> = None;
        for fr in frames {
            let t = Telem::from_payload(&fr.unwrap().payload).unwrap();
            assert_eq!(t.src_flags, 0x3F40);
            if let Some(prev) = last {
                assert_eq!(
                    seq_classify(t.seq, prev),
                    SeqMove::InOrder,
                    "{prev} -> {}",
                    t.seq
                );
            }
            last = Some(t.seq);
        }
    }

    // ---- extension rules ---------------------------------------------------------------

    #[test]
    fn the_extension_constants_match_the_documented_bit_positions() {
        assert_eq!(src_m2::CPU_PRESENT, 0x0100);
        assert_eq!(src_m2::RAM_PRESENT, 0x0200);
        assert_eq!(src_m2::GPU_PRESENT, 0x0400);
        assert_eq!(src_m2::VRAM_PRESENT, 0x0800);
        assert_eq!(src_m2::GPU_ADLX, 0x1000);
        assert_eq!(src_m2::VRAM_ADLX, 0x2000);
        assert_eq!(src_m2::PRESENCE | src_m2::SOURCE, src_m2::ALL);
        assert_eq!(src_m2::PRESENCE & src_m2::SOURCE, 0);
        assert_eq!(src_m2::ALL & src_m2::RESERVED, 0);
    }

    #[test]
    fn contradictions_are_named() {
        assert!(src_m2::contradictions(src_flag::STRATA_DOWN | src_m2::ALL).is_empty());
        assert!(src_m2::contradictions(0x0040).is_empty());
        assert_eq!(src_m2::contradictions(src_m2::GPU_ADLX).len(), 1);
        assert_eq!(src_m2::contradictions(src_m2::VRAM_ADLX).len(), 1);
        assert_eq!(
            src_m2::contradictions(src_m2::CPU_PRESENT | src_flag::STRATA_NO_KEY).len(),
            1
        );
        assert_eq!(src_m2::contradictions(0x4000).len(), 1);
    }

    #[test]
    fn legacy_frames_keep_the_exact_m5b_availability() {
        // No bit 8..13: presence is not consulted and 0xFFFF is judged by the old rules.
        let legacy = |t: Telem| system_availability(true, &t);
        // The M5b reading of an all-zero non-placeholder frame: 0 % / 0 % shown,
        // pairs with total 0 unavailable.
        assert_eq!(
            legacy(Telem::placeholder(0)),
            SystemAvail {
                cpu: true,
                ram: false,
                gpu: true,
                vram: false
            }
        );
        let sentinel = legacy(Telem {
            ram_used_mib: 0xFFFF,
            ram_total_mib: 0xFFFF,
            cpu_x10: 0xFFFF,
            src_flags: src_flag::STRATA_DOWN,
            ..Telem::default()
        });
        // The old behaviour, preserved: the pair passes, the percentage does not.
        assert!(sentinel.ram && !sentinel.cpu);
        // Stale data is never available, M2 frame or not.
        assert_eq!(
            system_availability(false, &marked(src_m2::ALL)),
            SystemAvail {
                cpu: false,
                ram: false,
                gpu: false,
                vram: false
            }
        );
    }
}
