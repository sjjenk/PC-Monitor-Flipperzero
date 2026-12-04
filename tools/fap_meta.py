#!/usr/bin/env python3
"""FAP metadata + protocol conformance checker (M5 hardening of the M1 lesson).

Why this exists: firmware 1.5.1 refuses to load a .fap whose embedded api_version is
older than its own -> LoaderStatusErrorOutdatedApp -> "Outdated App" on the Flipper
screen. That stamp is written into the .fapmeta ELF section at link time
(fbt/elfmanifest.py: api_version = SDK version), so it is checkable on the PC long
before anything reaches a device.

.fapmeta layout (ElfManifestBaseHeader + ElfManifestV1 in fbt/elfmanifest.py):
    <IIIh     magic 'HDGR', manifest_version, api_version=(major<<16)|minor, hw_target
    <hI32s?32s  stack_size, app_version=((major&0xFFFF)<<16)|(minor&0xFFFF),
                name[32], has_icon, icon[32]
stack_size is a SIGNED int16, so an app stack above 32767 cannot be expressed.

Usage:
  python tools/fap_meta.py <file.fap> [...] --require-api 88.2 --require-target 7
  python tools/fap_meta.py --device COM3 --fap-path /ext/apps/USB/pc_monitor.fap --require-api 88.2
  python tools/fap_meta.py --check-proto [proto.h ...]
Exit code is non-zero on any mismatch, so this can gate a build.
"""

import argparse
import hashlib
import json
import random
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SPEC_PATH = REPO / "protocol" / "v1" / "protocol.json"
MANIFEST_MAGIC = 0x52474448  # 'HDGR' as a little-endian word
UFBT_STORAGE = Path.home() / ".ufbt" / "current" / "scripts" / "storage.py"


def load_spec():
    with open(SPEC_PATH, encoding="utf-8") as fh:
        return json.load(fh)


def crc8_spec(data: bytes, poly: int = 0x07, init: int = 0x00) -> int:
    crc = init
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ poly) & 0xFF if crc & 0x80 else (crc << 1) & 0xFF
    return crc


# --------------------------------------------------------------- fap metadata --

def decode_fap(blob: bytes):
    """Find every .fapmeta manifest header in blob (tolerates a raw ELF)."""
    needle = struct.pack("<II", MANIFEST_MAGIC, 1)
    found = []
    for i in range(len(blob) - 85):
        if blob[i:i + 8] != needle:
            continue
        api = struct.unpack_from("<I", blob, i + 8)[0]
        target = struct.unpack_from("<h", blob, i + 12)[0]
        stack = struct.unpack_from("<h", blob, i + 14)[0]
        appv = struct.unpack_from("<I", blob, i + 16)[0]
        name = blob[i + 20:i + 52].split(b"\x00")[0].decode("latin1")
        found.append({
            "offset": i,
            "manifest_version": 1,
            "api": f"{api >> 16}.{api & 0xFFFF}",
            "api_raw": api,
            "target": target,
            "stack_size": stack,
            "app_version": f"{(appv >> 16) & 0xFFFF}.{appv & 0xFFFF}",
            "name": name,
            "has_icon": bool(blob[i + 52]),
        })
    return found


def pull_from_device(device: str, flipper_path: str, dest: Path):
    if not UFBT_STORAGE.exists():
        raise SystemExit(f"ufbt storage helper not found: {UFBT_STORAGE}")
    cmd = [sys.executable, str(UFBT_STORAGE), "-p", device, "receive",
           flipper_path, str(dest)]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0 or not dest.exists():
        sys.stderr.write(res.stdout + res.stderr + "\n")
        raise SystemExit(f"could not pull {flipper_path} from {device}")
    return dest


def check_fap_files(paths, require_api, require_target, against):
    ok = True
    digests = {}
    for path in paths:
        blob = path.read_bytes()
        digs = hashlib.sha256(blob).hexdigest()
        digests[str(path)] = digs
        metas = decode_fap(blob)
        if not metas:
            print(f"FAIL {path}: no .fapmeta manifest header found")
            ok = False
            continue
        if len(metas) > 1:
            print(f"WARN {path}: {len(metas)} manifest-like headers, using the first")
        m = metas[0]
        print(f"{path.name}: api={m['api']} target={m['target']} "
              f"stack={m['stack_size']} app_version={m['app_version']} "
              f"icon={m['has_icon']} sha256={digs[:16]}")
        if require_api and m["api"] != require_api:
            print(f"FAIL {path.name}: api={m['api']} but {require_api} required "
                  f"(device firmware API must be >= the FAP's, or the loader shows "
                  f"'Outdated App')")
            ok = False
        if require_target is not None and m["target"] != require_target:
            print(f"FAIL {path.name}: hardware target {m['target']} != {require_target}")
            ok = False
        if not (0 < m["stack_size"] <= 32767):
            print(f"FAIL {path.name}: stack_size {m['stack_size']} not encodable / absurd")
            ok = False
    if against and len(digests) == 2:
        a, b = list(digests.values())
        same = a == b
        print(f"installed-vs-built bytes {'identical' if same else 'DIFFER'} "
              f"({a[:16]} vs {b[:16]})")
        ok = ok and same
    return ok


# --------------------------------------------------------- proto conformance --

def collect_defines(text: str):
    """name -> raw value text, stopping before a trailing comment. Several of the
    protocol sizes are symbolic (PROTO_OVERHEAD is PROTO_HDR_LEN + PROTO_CRC_LEN),
    so they have to be evaluated, not read as literals."""
    env = {}
    for m in re.finditer(r"#define\s+([A-Z_][A-Z0-9_]*)\s+([^/\n]+)", text):
        name, val = m.group(1), m.group(2).strip()
        val = re.sub(r"\b(0[xX]?[0-9A-Fa-f]+|\d+)[uUlU]+\b", r"\1", val)
        env.setdefault(name, val)
    return env


def c_eval(expr: str, env, depth: int = 0) -> int:
    expr = expr.strip().rstrip(",")
    # C integer suffixes: 0xF7u, 64u, 1u << 0 -> plain numbers
    expr = re.sub(r"\b(0[xX][0-9A-Fa-f]+|\d+)[uUlU]+\b", r"\1", expr)
    while expr.startswith("(") and expr.endswith(")"):
        expr = expr[1:-1].strip()
    if re.fullmatch(r"0[xX][0-9A-Fa-f]+|\d+", expr):
        return int(expr, 0)
    if depth > 8:
        raise ValueError(f"cannot evaluate {expr!r} (too deep)")
    for name in sorted(env, key=len, reverse=True):
        if re.search(rf"\b{name}\b", expr):
            expr = re.sub(rf"\b{name}\b", f"({env[name]})", expr)
    if re.search(r"[A-Za-z_]", expr):
        raise ValueError(f"cannot evaluate {expr!r}")
    return int(eval(expr, {"__builtins__": {}}, {}))


def check_proto(files, spec, log):
    problems, texts, digests = [], {}, {}
    for name in files:
        path = Path(name)
        if not path.exists():
            problems.append(f"missing proto.h: {path}")
            continue
        raw = path.read_bytes()
        texts[str(path)] = raw.decode("utf-8")
        digests[str(path)] = hashlib.sha256(raw).hexdigest()
    if len(digests) > 1 and len(set(digests.values())) > 1:
        problems.append("proto.h copies are NOT byte-identical: " +
                        ", ".join(f"{k}={v[:16]}" for k, v in digests.items()))

    frame = spec["frame"]
    want_defines = {
        "PROTO_MAGIC_0": frame["magic"][0],
        "PROTO_MAGIC_1": frame["magic"][1],
        "PROTO_VERSION": frame["version"],
        "PROTO_HDR_LEN": frame["header_len"],
        "PROTO_CRC_LEN": frame["crc_len"],
        "PROTO_OVERHEAD": frame["overhead"],
        "PROTO_MAX_PAYLOAD": frame["max_payload"],
        "PROTO_MAX_FRAME": frame["max_frame"],
        "STATIC_PAYLOAD_LEN": spec["static_payload_len"],
    }
    spec_fields = [(f["name"], f["offset"], f["size"]) for f in spec["telem_fields"]]

    for src, text in texts.items():
        env = collect_defines(text)
        for name, want in want_defines.items():
            m = re.search(rf"#define\s+{name}\s+([^/\n]+)", text)
            if not m:
                problems.append(f"{src}: #define {name} not found")
                continue
            try:
                got = c_eval(m.group(1), env)
            except ValueError as exc:
                problems.append(f"{src}: {name} - {exc}")
                continue
            if got != want:
                problems.append(f"{src}: {name}={got} but spec says {want}")

        fields = [(m.group(1), int(m.group(2)), int(m.group(3)))
                  for m in re.finditer(r"X\((\w+),\s*(\d+),\s*(\d+)\)", text)]
        if fields != spec_fields:
            problems.append(f"{src}: TELEM table differs from spec\n   C   : {fields}\n   spec: {spec_fields}")
        cursor = 0
        for fname, off, size in fields:
            if off != cursor:
                problems.append(f"{src}: field {fname} at {off}, expected {cursor} "
                                f"(implicit padding would desync C and the host)")
            cursor += size
        total = sum(sz for _, _, sz in fields)
        if total != spec["telem_payload_len"]:
            problems.append(f"{src}: TELEM sizes sum to {total}, spec says {spec['telem_payload_len']}")

        for msg in spec["messages"]:
            m = re.search(rf"{msg['c_name']}\s*=\s*([^,\n]+)", text)
            if not m:
                problems.append(f"{src}: {msg['c_name']} not found")
                continue
            try:
                got = c_eval(m.group(1), env)
            except ValueError as exc:
                problems.append(f"{src}: {msg['c_name']} - {exc}")
                continue
            if got != msg["type"]:
                problems.append(f"{src}: {msg['c_name']}={got} != spec {msg['type']}")

        for flag in spec["src_flags"]:
            m = re.search(rf"#define\s+{flag['c_macro']}\s*\(\s*1u\s*<<\s*(\d+)\s*\)", text)
            if not m:
                problems.append(f"{src}: {flag['c_macro']} missing or not '(1u << n)'")
            elif int(m.group(1)) != flag["bit"]:
                problems.append(f"{src}: {flag['c_macro']} bit {m.group(1)} != {flag['bit']}")

        a = spec["asserts"]
        for pat, label in (
            (rf"_Static_assert\(TELEM_PAYLOAD_LEN == {a['telem_payload_len']}u", "TELEM payload 36"),
            (rf"_Static_assert\(TELEM_PAYLOAD_LEN \+ PROTO_OVERHEAD == {a['telem_frame_len']}u", "TELEM frame 43"),
            (rf"_Static_assert\(PROTO_OVERHEAD == {a['overhead']}u", "overhead 7"),
            (rf"_Static_assert\(STATIC_PAYLOAD_LEN \+ PROTO_OVERHEAD == {a['static_frame_len']}u", "STATIC frame 51"),
        ):
            if not re.search(pat, text):
                problems.append(f"{src}: no compile-time assert for {label}")
        log(f"  {src}: {len(fields)} TELEM fields / {len(spec['messages'])} msg types / "
            f"{len(spec['src_flags'])} flags / 4 static asserts, "
            f"sha256={digests.get(src, '?')[:16]}")
    return problems


def check_harness(spec, log):
    """Third source of truth: the G1 harness framing must agree with the spec."""
    sys.path.insert(0, str(REPO / "tools"))
    import cdc_loopback_test as g1
    problems = []
    frame = spec["frame"]
    pairs = [
        ("MAGIC", g1.MAGIC, bytes(frame["magic"])),
        ("VER", g1.VER, frame["version"]),
        ("HDR_LEN", g1.HDR_LEN, frame["header_len"]),
        ("OVERHEAD", g1.OVERHEAD, frame["overhead"]),
        ("MAX_PAYLOAD", g1.MAX_PAYLOAD, frame["max_payload"]),
    ]
    for name, got, want in pairs:
        if got != want:
            problems.append(f"harness {name}={got!r} != spec {want!r}")
    for msg in spec["messages"]:
        attr = {"HELLO": "T_HELLO", "STATIC": "T_STATIC", "TELEM": "T_TELEM",
                "REQ_SCAN": "T_REQSCAN", "PING": "T_PING"}[msg["name"]]
        if getattr(g1, attr) != msg["type"]:
            problems.append(f"harness {attr}={getattr(g1, attr)} != spec {msg['type']}")
    payload = g1.telem_payload(0, random.Random(1))
    if len(payload) != spec["telem_payload_len"]:
        problems.append(f"harness telem_payload() is {len(payload)}B, spec {spec['telem_payload_len']}")
    vector = bytes([spec["messages"][2]["type"]]) + bytes([0x00, 0x24]) + payload
    if g1.crc8(vector) != crc8_spec(vector):
        problems.append("harness crc8() does not match CRC-8 poly 0x07 / init 0x00")
    log(f"  harness framing agrees: {len(payload)}B TELEM, overhead {g1.OVERHEAD}, "
        f"crc8 vector {crc8_spec(vector):#04x}")
    return problems


DEFAULT_PROTOS = [
    str(REPO / "flipper" / "applications_user" / "cdc_probe" / "proto.h"),
    str(REPO / "flipper" / "applications_user" / "pc_monitor" / "proto.h"),
]


def main():
    ap = argparse.ArgumentParser(description="FAP metadata + protocol conformance")
    ap.add_argument("fap", nargs="*", help="local .fap file(s) to decode")
    ap.add_argument("--device", help="COM port to pull the installed .fap from")
    ap.add_argument("--fap-path", help="path of the .fap on the Flipper")
    ap.add_argument("--require-api", help="fail unless api == this, e.g. 88.2")
    ap.add_argument("--require-target", type=int, help="fail unless hw target == this")
    ap.add_argument("--check-proto", action="store_true",
                    help="verify proto.h copies against protocol/v1/protocol.json")
    ap.add_argument("--proto", nargs="*", default=None, help="proto.h files to check")
    ap.add_argument("--keep", help="keep a pulled .fap here instead of a temp file")
    args = ap.parse_args()

    def log(msg):
        print(msg)

    ok = True
    spec = load_spec()

    if args.check_proto:
        protos = args.proto or [p for p in DEFAULT_PROTOS if Path(p).exists()]
        print(f"protocol spec: {SPEC_PATH.relative_to(REPO)}")
        problems = check_proto(protos, spec, log) + check_harness(spec, log)
        for p in problems:
            print(f"FAIL {p}")
        print(f"PROTO {'OK' if not problems else 'MISMATCH'} ({len(protos)} header(s))")
        ok = ok and not problems

    paths = [Path(p) for p in args.fap]
    if args.device and args.fap_path:
        dest = Path(args.keep) if args.keep else Path(tempfile.mkdtemp()) / Path(args.fap_path).name
        pull_from_device(args.device, args.fap_path, dest)
        print(f"pulled {args.fap_path} from {args.device} -> {dest} "
              f"({dest.stat().st_size} bytes)")
        paths.append(dest)

    if paths:
        against = len(paths) == 2
        ok = check_fap_files(paths, args.require_api, args.require_target, against) and ok

    if not paths and not args.check_proto:
        ap.print_help()
        return 2
    print(fap_meta_verdict(ok))
    return 0 if ok else 1


def fap_meta_verdict(ok):
    return "VERDICT: OK" if ok else "VERDICT: FAILED"


if __name__ == "__main__":
    sys.exit(main())
