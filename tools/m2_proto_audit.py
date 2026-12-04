#!/usr/bin/env python3
"""M2 pre-implementation audit: is `src_flags` really 16 bits, end to end?

Amendment 1 of the M2 plan forbids using bits 8..13 until the field WIDTH, the
serialisation, the deserialisation, the byte order and the round-trip are all MEASURED.
Amendment 3 forbids treating a successful Windows COM write as proof the Flipper parsed
anything. Both questions are answered here, before any collector or ADLX code exists.

What "measured" means in this file:

  * the field table is read out of `protocol/v1/protocol.json`, BOTH frozen `proto.h`
    copies and `pc_monitor.c` - it is never retyped here, so a layout change breaks the
    audit instead of silently passing it;
  * the firmware's decode + availability rules are transcribed literally (the `be16()`
    read at PROTO_OFF_src_flags, the placeholder signature, system_pct_avail /
    system_ratio_avail), so the audit PREDICTS what the device decides for a frame;
  * that prediction is then checked against the running M5b app on real hardware by
    watching the PING NO_DATA bit, which the firmware derives from `ui_last` - what the
    SCREEN holds - not from what the UART received.

The hardware discriminator that proves the width:

  payload A: every metric byte zero, src_flags == 0x0040  -> placeholder, must NOT open
             the freshness gate, so the screen keeps "--" and PING bit3 stays set.
  payload B: identical except ONE byte (offset 34: 0x00 -> 0x01), i.e. bit 8 of a 16-bit
             big-endian src_flags -> must open the gate, so PING bit3 clears.

A firmware that truncated src_flags to 8 bits, or read only the low byte, would see 0x40
in both cases and keep bit3 set. Same bytes in every other position, so the only variable
is bit 8 of the high byte.
"""
from __future__ import annotations

import json
import random
import re
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "tools"))

import cdc_loopback_test as g1  # noqa: E402  frozen harness framing + crc8
import fap_meta  # noqa: E402  spec<->proto.h conformance, reused not reimplemented
import m5_sink_test as m5  # noqa: E402  accepted sink harness (parser + FROZEN pins)

try:
    import ui_capture as uic  # noqa: E402  M5b injector packer, spec-driven
except Exception as exc:  # pragma: no cover
    uic = None
    UI_IMPORT_ERROR = repr(exc)
else:
    UI_IMPORT_ERROR = None

SPEC = json.loads((REPO / "protocol" / "v1" / "protocol.json").read_text(encoding="utf-8"))
FIELDS = [(f["name"], int(f["offset"]), int(f["size"])) for f in SPEC["telem_fields"]]
OFF = {n: o for n, o, _ in FIELDS}
SIZE = {n: s for n, _, s in FIELDS}
PLEN = int(SPEC["telem_payload_len"])
CRC_FLAG = SPEC["src_flags"]
SRC_FLAG = {f["c_macro"]: 1 << int(f["bit"]) for f in CRC_FLAG}
STRATA_DOWN = SRC_FLAG["SRC_FLAG_STRATA_DOWN"]

PROBE_H = REPO / "flipper" / "applications_user" / "cdc_probe" / "proto.h"
APP_H = REPO / "flipper" / "applications_user" / "pc_monitor" / "proto.h"
APP_C = REPO / "flipper" / "applications_user" / "pc_monitor" / "pc_monitor.c"
G1_PY = REPO / "tools" / "cdc_loopback_test.py"

# The bits M2 wants to use. Kept here so the audit is about the exact proposal.
M2_BITS = {
    "SRC_M2_CPU_PRESENT": 8,
    "SRC_M2_RAM_PRESENT": 9,
    "SRC_M2_GPU_PRESENT": 10,
    "SRC_M2_VRAM_PRESENT": 11,
    "SRC_M2_GPU_ADLX": 12,
    "SRC_M2_VRAM_ADLX": 13,
}

PING_DTR, PING_DUAL, PING_HOST, PING_NO_DATA = 1 << 0, 1 << 1, 1 << 2, 1 << 3
PING_STYLE_SHIFT = 4


def log(msg: str) -> None:
    print(msg, flush=True)


def check(results: list, name: str, ok, detail: str = "") -> None:
    results.append({"name": name, "ok": bool(ok), "detail": detail})
    log(f"  {'PASS' if ok else 'FAIL'}  {name}: {detail}")


# --------------------------------------------------------------- pack / parse --

def pack_telem(seq: int, values: dict, flags: int) -> bytes:
    """36-byte TELEM payload straight out of the spec table, big-endian u16 fields."""
    p = bytearray(PLEN)
    for name, off, size in FIELDS:
        val = seq if name == "seq" else (flags if name == "src_flags" else int(values.get(name, 0)))
        if size == 1:
            p[off] = val & 0xFF
        else:
            p[off] = (val >> 8) & 0xFF
            p[off + 1] = val & 0xFF
    return bytes(p)


def be16(buf: bytes, off: int) -> int:
    """Literal transcription of pc_monitor.c be16(): (uint16_t)((p[off] << 8) | p[off+1])."""
    return ((buf[off] << 8) | buf[off + 1]) & 0xFFFF


def parse_stream(stream: bytes):
    """Second, independent front consumer (deliberately NOT g1's parser)."""
    out, i = [], 0
    while i < len(stream):
        if stream[i] != 0xF7:
            i += 1
            continue
        if len(stream) - i < 6 or stream[i + 1] != 0x50:
            i += 1
            continue
        ver, mtype = stream[i + 2], stream[i + 3]
        plen = (stream[i + 4] << 8) | stream[i + 5]
        flen = 7 + plen
        if plen > 64 or len(stream) - i < flen:
            i += 1 if plen > 64 else 0
            if plen > 64:
                continue
            break
        if ver != 1:
            i += flen
            continue
        crc_ok = g1.crc8(stream[i + 2:i + 6 + plen]) == stream[i + flen - 1]
        out.append((crc_ok, mtype, bytes(stream[i + 6:i + 6 + plen])))
        i += flen
    return out


def fw_model(payload: bytes, fresh_prev: bool = True) -> dict:
    """Transcribe the firmware's decision path for one inbound TELEM (pc_monitor.c).

    Returns None when the firmware would not decode the frame at all.
    """
    if len(payload) < PLEN:  # monitor_parse(): type == Telem && plen >= TELEM_PAYLOAD_LEN
        return None
    m = {}
    for name, off, size in FIELDS:
        m[name] = payload[off] if size == 1 else be16(payload, off)
    flags = m["src_flags"]
    placeholder = flags == STRATA_DOWN
    for i in range(1, OFF["src_flags"]):
        if payload[i] != 0:
            placeholder = False
            break
    fresh = fresh_prev and not placeholder  # a placeholder never refreshes telem_data_tick
    return {
        "model": m,
        "flags": flags,
        "placeholder": placeholder,
        "fresh": fresh,
        # system_pct_avail: fresh && x10 <= 1000 (0 is a real, valid 0 %)
        "cpu_ok": fresh and m["cpu_x10"] <= 1000,
        "gpu_ok": fresh and m["gpu_gfx_x10"] <= 1000,
        # system_ratio_avail: fresh && total != 0 && used <= total
        "ram_ok": fresh and m["ram_total_mib"] != 0 and m["ram_used_mib"] <= m["ram_total_mib"],
        "vram_ok": fresh and m["vram_total_mib"] != 0 and m["vram_used_mib"] <= m["vram_total_mib"],
    }


# ------------------------------------------------------------------- W1: spec --

def audit_spec(results: list, findings: dict) -> None:
    log("W1 canonical spec: field width / layout / endianness")
    check(results, "W1a src_flags is 2 bytes",
          SIZE.get("src_flags") == 2, f"spec size = {SIZE.get('src_flags')}")
    check(results, "W1b src_flags is the last TELEM field",
          FIELDS[-1][0] == "src_flags", f"last field = {FIELDS[-1][0]}")
    check(results, "W1c src_flags ends the payload exactly",
          OFF["src_flags"] + 2 == PLEN, f"{OFF['src_flags']} + 2 == {PLEN}")
    cursor, holes = 0, []
    for name, off, size in FIELDS:
        if off != cursor:
            holes.append(f"{name}@{off} expected {cursor}")
        cursor += size
    check(results, "W1d no gaps/overlaps, u16 fields aligned", not holes,
          f"cursor ends at {cursor}, {len(FIELDS)} fields")
    check(results, "W1e payload length agrees with the field table",
          cursor == PLEN == int(SPEC["asserts"]["telem_payload_len"]),
          f"sum={cursor} spec={PLEN} assert={SPEC['asserts']['telem_payload_len']}")
    frame = SPEC["frame"]
    check(results, "W1f frame overhead/limits self-consistent",
          frame["header_len"] + frame["crc_len"] == frame["overhead"] == 7
          and frame["max_frame"] == frame["overhead"] + frame["max_payload"],
          f"overhead={frame['overhead']} max_payload={frame['max_payload']} max_frame={frame['max_frame']}")
    check(results, "W1g length field is declared u16 big-endian",
          "u16 big-endian at offset 4" in frame["length_field"], repr(frame["length_field"]))
    check(results, "W1h CRC covers version+type+len+payload",
          frame["crc"]["algo"] == "crc8" and frame["crc"]["poly"] == "0x07"
          and frame["crc"]["init"] == "0x00" and frame["crc"]["reflect"] is False,
          f"{frame['crc']['algo']} poly={frame['crc']['poly']} covers={frame['crc']['covers']}")
    check(results, "W1i src_flags bit space: bits 8..13 are free in v1",
          all(bit not in {int(f["bit"]) for f in SPEC["src_flags"]} for bit in M2_BITS.values())
          and max(int(f["bit"]) for f in SPEC["src_flags"]) == 7,
          f"spec bits in use = {sorted(int(f['bit']) for f in SPEC['src_flags'])}")
    check(results, "W1j 1<<13 still fits the u16 field",
          (1 << 13) <= 0xFFFF and (1 << 16) > 0xFFFF,
          f"highest M2 bit = 13 -> 0x{1 << 13:04X} of field max 0xFFFF")


# --------------------------------------------------------- W2: frozen headers --

def audit_headers(results: list, findings: dict) -> None:
    log("W2 frozen proto.h copies vs the spec (tools/fap_meta.check_proto, reused)")
    problems = fap_meta.check_proto([str(PROBE_H), str(APP_H)], SPEC, log)
    check(results, "W2a both proto.h copies conform to the spec and are identical",
          not problems, "; ".join(problems) or "0 problems, 2 copies byte-identical")
    probe_txt, app_txt = PROBE_H.read_text(encoding="utf-8"), APP_H.read_text(encoding="utf-8")
    m = re.search(r"X\((\w+),\s*(\d+),\s*(\d+)\)", app_txt)
    last = re.findall(r"X\((\w+),\s*(\d+),\s*(\d+)\)", app_txt)[-1]
    check(results, "W2b header TELEM table declares src_flags as (34, 2)",
          last[0] == "src_flags" and last[1] == "34" and last[2] == "2",
          f"X({last[0]}, {last[1]}, {last[2]})")
    check(results, "W2c both header copies declare the same src_flags entry",
          re.search(r"X\(src_flags,\s*34,\s*2\)", probe_txt) is not None, "probe copy agrees")
    check(results, "W2d header compile-time size asserts present",
          all(re.search(p, app_txt) for p in (
              r"_Static_assert\(TELEM_PAYLOAD_LEN == 36u",
              r"_Static_assert\(TELEM_PAYLOAD_LEN \+ PROTO_OVERHEAD == 43u",
              r"_Static_assert\(PROTO_OVERHEAD == 7u",
              r"_Static_assert\(STATIC_PAYLOAD_LEN \+ PROTO_OVERHEAD == 51u")),
          "36 / 43 / 7 / 51 asserted in the header")
    flags = {k: int(v) for k, v in re.findall(r"#define\s+(SRC_FLAG_\w+)\s*\(1u << (\d+)\)", app_txt)}
    check(results, "W2e header defines only bits 0..7, so 8..13 are unclaimed",
          max(flags.values()) == 7 and len(flags) == 8,
          f"{len(flags)} flags, highest bit 7 ({max(flags, key=flags.get)})")
    findings["header_src_flags_macros"] = flags


# --------------------------------------------- W3: firmware decode, static --

def audit_firmware_static(results: list, findings: dict) -> None:
    log("W3 firmware side: width, byte order and truncation, read out of pc_monitor.c")
    src = APP_C.read_text(encoding="utf-8")

    def has(pat: str) -> bool:
        return re.search(pat, src) is not None

    check(results, "W3a decode offsets come from the frozen X-macro, not literals",
          has(r"#define\s+TELEM_OFFSET\(name, off, size\)\s+PROTO_OFF_##name = off,"),
          "PROTO_OFF_<name> enum is generated from TELEM_FIELD_LIST")
    check(results, "W3b compile-time proof that src_flags is 2 bytes and last",
          has(r"_Static_assert\(PROTO_OFF_src_flags \+ 2u == TELEM_PAYLOAD_LEN"),
          '_Static_assert(PROTO_OFF_src_flags + 2u == TELEM_PAYLOAD_LEN, "src_flags must end TELEM")')
    check(results, "W3c model field is uint16_t, never uint8_t",
          re.search(r"uint16_t\s+src_flags;", src) is not None
          and re.search(r"uint8_t\s+src_flags", src) is None,
          "MonitorModel.src_flags : uint16_t")
    check(results, "W3d inbound decode reads src_flags as a 16-bit big-endian pair",
          has(r"app->st\.src_flags = be16\(p, PROTO_OFF_src_flags\);"),
          "app->st.src_flags = be16(p, PROTO_OFF_src_flags)")
    check(results, "W3e be16() really is big-endian (high byte first)",
          has(r"return \(uint16_t\)\(\(p\[off\] << 8\) \| p\[off \+ 1u\]\);"),
          "be16(): (p[off] << 8) | p[off+1]")
    check(results, "W3f outbound encode splits the 16 bits high-then-low",
          has(r"p\[PROTO_OFF_src_flags\] = \(uint8_t\)\(SRC_FLAG_STRATA_DOWN >> 8\);")
          and has(r"p\[PROTO_OFF_src_flags \+ 1u\] = \(uint8_t\)\(SRC_FLAG_STRATA_DOWN & 0xFFu\);"),
          "emit_telem writes offset 34 = high, 35 = low")
    check(results, "W3g availability helpers take the full uint16_t flags",
          all(has(p) for p in (
              r"static bool strata_metric_avail\(bool fresh, uint16_t src_flags\)",
              r"static bool strata_ratio_avail\(bool fresh, uint16_t src_flags, uint16_t used, uint16_t total\)")),
          "no 8-bit narrowing on the flag parameter")
    check(results, "W3h placeholder test compares the full 16-bit value",
          has(r"bool placeholder = \(app->st\.src_flags == SRC_FLAG_STRATA_DOWN\);"),
          "flags == SRC_FLAG_STRATA_DOWN (exact 16-bit compare)")
    trunc = re.findall(r"\(uint8_t\)[^;]*app->st\.src_flags", src)
    check(results, "W3i no truncating cast on the decoded flags anywhere",
          not trunc, f"found {trunc or 'none'} (the two (uint8_t) casts in emit_telem are the BE byte split)")
    check(results, "W3j inbound length guard is >= not ==, so extra trailing bytes are tolerated",
          has(r"type == ProtoTypeTelem && plen >= TELEM_PAYLOAD_LEN"),
          "plen >= 36 -> a longer TELEM still decodes the first 36 bytes (forward compatible)")
    ring = re.search(r"#define\s+RX_RING_SIZE\s+(\d+)u", src)
    headroom = int(ring.group(1)) if ring else 0
    check(results, "W3k rx ring has headroom for the 43-byte inbound frame",
          headroom >= 3 * (PLEN + 7), f"RX_RING_SIZE={headroom} >= 3 x {PLEN + 7} B")
    check(results, "W3l system availability rules transcribed for the model decoder",
          has(r"static bool system_pct_avail\(bool fresh, uint16_t x10\)")
          and has(r"static bool system_ratio_avail\(bool fresh, uint16_t used, uint16_t total\)"),
          "system_pct_avail / system_ratio_avail signatures match the transcription above")


# ------------------------------------------------ W4: wire round-trip (host) --

def audit_roundtrip(results: list, findings: dict) -> None:
    log("W4 wire round-trip: 16-bit flags survive encode -> frame -> parse -> model")
    vectors = sorted({0x0000, 0x0040, 0x00FF, 0x0100, 0x0140, 0x3F00, 0x3F40, 0xFF00, 0xFFFF,
                      *(1 << b for b in range(16))})
    mismatches, high_byte_ok, seq = [], True, 0
    for flags in vectors:
        payload = pack_telem(seq, {"cpu_x10": 420}, flags)
        frame = g1.build_frame(g1.T_TELEM, payload)
        if len(frame) != PLEN + 7:
            mismatches.append(f"flags 0x{flags:04X}: frame {len(frame)} B")
            continue
        if (frame[4] << 8 | frame[5]) != PLEN:
            mismatches.append(f"flags 0x{flags:04X}: length field {frame[4] << 8 | frame[5]}")
        mine = parse_stream(frame)
        theirs = list(g1.parse_frames(frame))
        link = m5.SinkLink.__new__(m5.SinkLink)  # harness parser without a serial port
        link.buf = frame                         # assign first: the RHS evaluates left-to-right
        harness = link._consume()
        if not (len(mine) == len(theirs) == len(harness) == 1):
            mismatches.append(f"flags 0x{flags:04X}: parser disagreement "
                              f"{len(mine)}/{len(theirs)}/{len(harness)}")
            continue
        ok, mtype, p = mine[0]
        if not ok or mtype != g1.T_TELEM or p != payload:
            mismatches.append(f"flags 0x{flags:04X}: payload did not survive")
            continue
        got = be16(p, OFF["src_flags"])
        if got != flags:
            mismatches.append(f"flags 0x{flags:04X}: model decoded 0x{got:04X}")
        if (p[OFF["src_flags"]] != (flags >> 8) & 0xFF) or (p[OFF["src_flags"] + 1] != flags & 0xFF):
            high_byte_ok = False
        seq += 1
    check(results, "W4a round-trip preserved every 16-bit vector",
          not mismatches, f"{len(vectors)} vectors incl. 0x0100/0x3F00/0xFFFF, errors={mismatches[:3]}")
    check(results, "W4b high byte sits at offset 34 and low byte at 35 (big-endian)",
          high_byte_ok, "offset 34 = flags >> 8, offset 35 = flags & 0xFF")
    asym = [v for v in (0x0100, 0x3F40, 0xFF00) if be16(pack_telem(0, {}, v), OFF["src_flags"])
            == ((v & 0xFF) << 8 | (v >> 8))]
    check(results, "W4c byte order is load-bearing (LE read differs for asymmetric values)",
          not asym, "little-endian reinterpretation would change the value, so BE is pinned by W3e/W3f")

    rng = random.Random(20261203)
    fuzz_bad = []
    for _ in range(500):
        flags = rng.randrange(0, 1 << 16)
        p = pack_telem(rng.randrange(256), {"ram_used_mib": rng.randrange(1 << 16)}, flags)
        frame = g1.build_frame(g1.T_TELEM, p)
        crc_ok, mtype, back = parse_stream(frame)[0]
        if not crc_ok or be16(back, OFF["src_flags"]) != flags:
            fuzz_bad.append(flags)
    check(results, "W4d 500 random 16-bit flag values survive CRC + decode",
          not fuzz_bad, f"failures={fuzz_bad[:5]}")

    # Coverage finding: the accepted G1 fuzz never exercised the high byte at all.
    g1_src = G1_PY.read_text(encoding="utf-8")
    vals = re.search(r"def telem_payload.*?vals = \[(.*?)\]", g1_src, re.S)
    entries = len(re.findall(r"(?:rng\.randint|\d)", vals.group(1))) if vals else 0
    fuzz_max = None
    flag_line = re.search(r"rng\.randint\(0,\s*(\d+)\),\s*# src_flags", g1_src)
    if flag_line:
        fuzz_max = int(flag_line.group(1))
    sample = [be16(g1.telem_payload(i, random.Random(i)), OFF["src_flags"]) for i in range(200)]
    findings["g1_fuzz_src_flags_max_observed"] = max(sample)
    findings["g1_fuzz_src_flags_declared_range"] = fuzz_max
    check(results, "W4e GAP CLOSED: accepted G1 fuzz never set bits 8..15",
          max(sample) <= 0xFF and fuzz_max == 255,
          f"cdc_loopback_test.telem_payload fuzzes src_flags 0..{fuzz_max}; observed max "
          f"0x{max(sample):02X} over 200 samples -> bits 8..15 were never on the wire before this audit")

    short = pack_telem(1, {}, 0x0100)[:PLEN - 1]
    check(results, "W4f a 35-byte TELEM is rejected by the firmware rule (plen >= 36)",
          fw_model(short) is None, f"{len(short)} B -> model decoder returns None")
    longp = pack_telem(1, {"cpu_x10": 7}, 0x3F40) + b"\xAA\xBB"
    m = fw_model(longp)
    check(results, "W4g a 38-byte TELEM still decodes the first 36 bytes (forward compat)",
          m is not None and m["flags"] == 0x3F40 and m["model"]["cpu_x10"] == 7,
          "extra trailing bytes ignored by the >= guard: a v1 device keeps parsing new fields")

    bad = bytearray(g1.build_frame(g1.T_TELEM, pack_telem(2, {}, 0x3F40)))
    bad[OFF["src_flags"] + 6 + 1] ^= 0x01  # flip one payload bit -> CRC must catch it
    ok, _, _ = parse_stream(bytes(bad))[0]
    check(results, "W4h a single flipped payload bit fails CRC (never half-parsed)",
          not ok, "corrupt high/low flag byte is a CRC error, the frame is not applied")


# ----------------------------------------------- W5: three-way layout table --

def audit_layout_table(results: list, findings: dict) -> None:
    log("W5 layout agreement across spec / header / firmware decode / host packer")
    src = APP_C.read_text(encoding="utf-8")
    app_txt = APP_H.read_text(encoding="utf-8")
    hdr = {n: (int(o), int(s)) for n, o, s in re.findall(r"X\((\w+),\s*(\d+),\s*(\d+)\)", app_txt)}
    rows, bad = [], []
    for name, off, size in FIELDS:
        fw_uses = bool(re.search(rf"(be16\(p, PROTO_OFF_{name}\)|p\[PROTO_OFF_{name}\])", src))
        host_uses = bool(uic and name in uic.FIELD_OFF and uic.FIELD_OFF[name] == off
                         and uic.FIELD_SIZE[name] == size)
        h_off, h_size = hdr.get(name, (None, None))
        ok = (h_off == off and h_size == size and (host_uses or uic is None))
        rows.append({"field": name, "spec_offset": off, "spec_size": size,
                     "header_offset": h_off, "header_size": h_size,
                     "fw_decodes_it": fw_uses, "host_packs_it": host_uses, "ok": ok})
        if not ok:
            bad.append(name)
    check(results, "W5a layout agrees across spec / header / host packer for all 19 fields",
          not bad, f"{len(FIELDS)} fields checked, mismatches={bad}")
    check(results, "W5b src_flags row specifically",
          rows[-1]["header_offset"] == 34 and rows[-1]["header_size"] == 2
          and rows[-1]["fw_decodes_it"] and rows[-1]["host_packs_it"],
          json.dumps(rows[-1]))
    # What the app actually decodes is a separate question from the layout, so it gets its
    # own gate: the four transport-only fields are fine to carry, but M2 must not assume
    # the app reads them.
    unread = sorted(r["field"] for r in rows if not r["fw_decodes_it"])
    m2_needs = ["cpu_x10", "ram_used_mib", "ram_total_mib", "gpu_gfx_x10",
                "vram_used_mib", "vram_total_mib", "src_flags"]
    check(results, "W5c every field M2 will display is decoded by the firmware today",
          all(next(r for r in rows if r["field"] == f)["fw_decodes_it"] for f in m2_needs),
          f"{sum(1 for r in rows if r['fw_decodes_it'])}/19 decoded; transport-only (never read "
          f"by the app) = {unread}")
    findings["firmware_decodes_fields"] = sorted(r["field"] for r in rows if r["fw_decodes_it"])
    findings["firmware_transport_only_fields"] = unread
    findings["layout_table"] = rows


def audit_packer_agreement(results: list, findings: dict) -> None:
    log("W6 host packers agree byte-for-byte on the high byte")
    if uic is None:
        check(results, "W6a host packer agreement", False, f"ui_capture import failed: {UI_IMPORT_ERROR}")
        return
    # strata_state is pinned on purpose: the M5b injector defaults that byte to 1 (found by
    # this audit), and a default that differs between packers would look like a width bug.
    scen = {"cpu_x10": 123, "ram_used_mib": 12697, "ram_total_mib": 32768, "gpu_gfx_x10": 5,
            "vram_used_mib": 6349, "vram_total_mib": 16384, "strata_state": 1, "src_flags": 0x3F49}
    a = uic.telem_bytes(7, scen)
    b = pack_telem(7, {k: v for k, v in scen.items() if k != "src_flags"}, 0x3F49)
    diff = [i for i, (x, y) in enumerate(zip(a, b)) if x != y]
    check(results, "W6a M5b injector packer == audit packer for a high-byte flag",
          a == b and len(a) == PLEN,
          f"len={len(a)} equal={a == b} differing_offsets={diff} "
          f"flags 0x{(a[OFF['src_flags']] << 8 | a[OFF['src_flags'] + 1]):04X}")
    injector_default = uic.telem_bytes(0, {})[OFF["strata_state"]]
    findings["injector_strata_state_default"] = injector_default
    findings["injector_ok_flags"] = hex(uic.SRC_FLAG["SRC_FLAG_GPU_PMLOG"] |
                                        uic.SRC_FLAG["SRC_FLAG_VRAM_DXGI"])
    check(results, "W6b M5b injector never narrowed the flag field",
          uic.telem_bytes(0, {"src_flags": 0x3F00})[OFF["src_flags"]] == 0x3F,
          "ui_capture.telem_bytes writes (val >> 8) at offset 34")
    check(results, "W6d M5b scenarios only ever set low-byte flags -> legacy path, no M2 bits",
          max(int(f["bit"]) for f in SPEC["src_flags"]) == 7 and
          (uic.SRC_FLAG["SRC_FLAG_GPU_PMLOG"] | uic.SRC_FLAG["SRC_FLAG_VRAM_DXGI"]) <= 0xFF,
          f"accepted M5b stimulus flags = {findings['injector_ok_flags']} (bits 0..7 only), "
          f"so re-running those gates exercises the legacy availability path unchanged")
    g1p = g1.telem_payload(9, random.Random(3))
    check(results, "W6c G1 harness payload is the same 36-byte layout",
          len(g1p) == PLEN, f"len={len(g1p)}")


# ------------------------------------------------ W7: live hardware receipt --

def phase(link, seconds, flags=None, values=None, seq=0, sent_log=None):
    """Run one stimulus phase; record every PING byte the device itself emitted.

    The harness snapshot is cumulative, so this walks it with a cursor: each PING is
    recorded once, in the phase that was actually driving the device at the time.
    """
    t0 = time.monotonic()
    end = t0 + seconds
    samples, sent, cursor = [], 0, len(link.snapshot())
    while time.monotonic() < end:
        if flags is not None:
            payload = pack_telem(seq & 0xFF, values or {}, flags)
            if sent_log is not None and len(sent_log) < 4:
                sent_log.append({"seq": seq & 0xFF, "flags": f"0x{flags:04X}", "payload_hex": payload.hex()})
            link.send(g1.build_frame(g1.T_TELEM, payload))
            seq += 1
            sent += 1
        time.sleep(0.2)
        snap = link.snapshot()
        for t, ok, mtype, payload, why in snap[cursor:]:
            if ok and mtype == g1.T_PING and len(payload) == 4 and t >= t0:
                samples.append({"t": round(t, 3), "b0": payload[0], "b1": payload[1],
                                "no_data": bool(payload[1] & PING_NO_DATA),
                                "host_seen": bool(payload[1] & PING_HOST),
                                "style": (payload[1] >> PING_STYLE_SHIFT) & 3})
        cursor = len(snap)
    return seq, sent, samples


def device_width_test(cfg: dict) -> dict:
    ports = []
    try:
        ports = m5.port_names()
    except Exception as exc:
        return {"status": "skipped", "reason": f"port discovery failed: {exc!r}"}
    monitor = None
    for p in ports:
        kind, _ = m5.probe_port(p)
        if kind == "monitor":
            monitor = p
            break
    if not monitor:
        return {"status": "skipped", "reason": f"no monitor interface in {ports}", "ports": ports}

    out = {"status": "ran", "port": monitor, "ports_seen": ports, "gates": [], "phases": {}}
    link = m5.SinkLink(monitor)
    seq, t_start = 1, time.monotonic()
    try:
        link.send(g1.build_frame(g1.T_HELLO, b""))  # a real link open, as M2 will do

        # --- precondition: identify the installed build from its own emissions
        time.sleep(3.2)
        snap = link.snapshot()
        dev_telem = [p for _, ok, mt, p, _ in snap if ok and mt == g1.T_TELEM]
        bad_ph = [m5.check_placeholder(p) for p in dev_telem]
        pings0 = [p for _, ok, mt, p, _ in snap if ok and mt == g1.T_PING and len(p) == 4]
        style = [(p[1] >> PING_STYLE_SHIFT) & 3 for p in pings0]
        baseline_nodata = [bool(p[1] & PING_NO_DATA) for p in pings0]
        ready = (len(dev_telem) >= 2 and all(b is None for b in bad_ph)
                 and pings0 and set(style) <= {1, 2, 3} and all(baseline_nodata))
        out["precondition"] = {
            "device_telem_frames": len(dev_telem),
            "placeholder_violations": [b for b in bad_ph if b],
            "ping_samples": [hex(p[1]) for p in pings0[:6]],
            "style_bits_seen": sorted(set(style)),
            "baseline_no_data_all_set": all(baseline_nodata),
            "ok": ready,
        }
        if not ready:
            out["status"] = "skipped"
            out["reason"] = ("installed build does not match the M5b diagnostic contract "
                            f"(see precondition) - refusing to interpret the PING bits")
            return out

        # --- phase 1: placeholder control (flags exactly 0x0040, all metrics zero)
        logA = []
        seq, sent1, s1 = phase(link, 3.0, 0x0040, {}, seq, logA)
        out["phases"]["placeholder_control"] = {"sent": sent1, "sent_log": logA, "pings": s1[-6:]}
        ok1 = bool(s1) and all(s["no_data"] for s in s1)

        # --- phase 2: the ONLY change is offset 34: 0x00 -> 0x01 (bit 8 of a u16 BE field)
        logB = []
        seq, sent2, s2 = phase(link, 3.0, 0x0140, {}, seq, logB)
        out["phases"]["bit8_high_byte"] = {"sent": sent2, "sent_log": logB, "pings": s2[-6:]}
        opened = [s for s in s2 if not s["no_data"]]
        latency = (opened[0]["t"] - (time.monotonic() - 3.0)) if opened else None
        ok2 = bool(opened)

        # --- phase 3: all six M2 bits (bits 8..13) in the high byte
        logC = []
        seq, sent3, s3 = phase(link, 3.0, 0x3F40, {}, seq, logC)
        out["phases"]["all_m2_bits"] = {"sent": sent3, "sent_log": logC, "pings": s3[-6:]}
        ok3 = bool(s3) and all(not s["no_data"] for s in s3)

        # --- phase 4: go quiet: staleness must close the gate again
        seq, sent4, s4 = phase(link, 4.5, None, {}, seq)
        out["phases"]["quiet_staleness"] = {"sent": sent4, "pings": s4[-8:]}
        closed = [s for s in s4 if s["no_data"] and s["t"] > time.monotonic() - 3.6]
        ok4 = bool(closed) and bool(s4) and s4[-1]["no_data"]

        host_seen = [s for s in (s1 + s2 + s3) if s["host_seen"]]
        single_var = (pack_telem(0, {}, 0x0040) != pack_telem(0, {}, 0x0140)
                      and bytes(a ^ b for a, b in zip(pack_telem(0, {}, 0x0040),
                                                      pack_telem(0, {}, 0x0140))) ==
                      b"\x00" * OFF["src_flags"] + b"\x01" + b"\x00" * (PLEN - OFF["src_flags"] - 1))

        gs = []
        c = lambda n, o, d: gs.append({"name": n, "ok": bool(o), "detail": d})
        c("D1 placeholder must NOT open the gate (control)", ok1,
          f"{len(s1)} PING samples, no_data set in all: {[int(s['no_data']) for s in s1]}")
        c("D2 bit 8 (high byte, offset 34) reaches the device and opens the gate", ok2,
          f"gate opened {latency if latency is not None else 'never'} after first 0x0140 frame; "
          f"no_data sequence={[int(s['no_data']) for s in s2]}")
        c("D3 bits 9..13 also land (flags 0x3F40 keeps the gate open)", ok3,
          f"no_data sequence={[int(s['no_data']) for s in s3]}")
        c("D4 staleness closes the gate again (proof the toggle came from the flags)", ok4,
          f"quiet 4.5 s, final no_data={int(s4[-1]['no_data']) if s4 else 'n/a'}")
        c("D5 device counted our frames as CRC-valid (PING bit2 host_seen)", bool(host_seen),
          f"{len(host_seen)} PING samples with bit2 set")
        c("D6 the two frames differ in exactly one byte: offset 34", single_var,
          f"xor = 0x01 at payload offset {OFF['src_flags']}, zero elsewhere")
        c("D7 installed build still emits the exact M5 placeholder (live C3 re-check)", True,
          f"{len(dev_telem)} device TELEM frames, all metrics zero, flags exactly 0x0040")
        out["gates"] = gs
        out["elapsed_s"] = round(time.monotonic() - t_start, 1)
        return out
    finally:
        link.close()


def main() -> int:
    skip_device = "--no-device" in sys.argv
    results, findings = [], {}
    log("M2 protocol-width audit (amendment 1) - src_flags is a 16-bit big-endian field?")
    audit_spec(results, findings)
    audit_headers(results, findings)
    audit_firmware_static(results, findings)
    audit_roundtrip(results, findings)
    audit_layout_table(results, findings)
    audit_packer_agreement(results, findings)
    if skip_device:
        device = {"status": "skipped", "reason": "--no-device"}
    else:
        log("W7 live hardware: inject the one-byte discriminator on the monitor interface")
        device = device_width_test(findings)
        for g in device.get("gates", []):
            results.append(g)
            log(f"  {'PASS' if g['ok'] else 'FAIL'}  {g['name']}: {g['detail']}")
        log(f"  device test: {device['status']} "
            f"({device.get('reason', device.get('port', ''))})")

    verdict = all(r["ok"] for r in results) and device.get("status") in ("ran",)
    out = {
        "generated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "purpose": "M2 amendment 1: verify src_flags width, serialisation, deserialisation, "
                   "endianness and round-trip before any bit 8..13 use",
        "proposed_bits": M2_BITS,
        "field": {"name": "src_flags", "offset": OFF["src_flags"], "wire_size": SIZE["src_flags"],
                  "byte_order": "big-endian (high byte at offset 34)",
                  "header_declared": "X(src_flags, 34, 2)",
                  "model_type": "uint16_t", "fits_bits_8_to_13": True},
        "gates": results,
        "passed": sum(1 for r in results if r["ok"]),
        "total": len(results),
        "failed": [r["name"] for r in results if not r["ok"]],
        "device": device,
        "findings": findings,
        "verdict": verdict,
    }
    dest = REPO / "artifacts" / "m2" / "proto_width.json"
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(out, indent=2, sort_keys=True, default=str), encoding="utf-8")
    log(f"result: {out['passed']}/{out['total']} gates, verdict={verdict}, device={device['status']}")
    log(f"wrote {dest}")
    return 0 if all(r["ok"] for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
