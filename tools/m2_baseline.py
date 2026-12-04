#!/usr/bin/env python3
"""M2 Phase 0 - frozen-file + accepted-gate baseline for the telemetry (M2) work.

Why this exists
---------------
M2 edits `protocol/v1/protocol.json` and `pc_monitor/pc_monitor.c`. The M1 transport
proof (G1), the M5 sink proof and the M5b UI proof are only worth anything if a later
run can show it tested the SAME bytes, so this records sha256 for:

  * every file M2 is forbidden to touch (pinned through m5_sink_test.FROZEN, which is
    the accepted pin list - it is imported, never copied, so the two cannot drift);
  * every file M2 is expected to change, plus the evidence those gates produced;
  * the frozen SUBSET of protocol/v1/protocol.json, so M2 may add keys but can never
    quietly re-define `frame`, `messages`, `telem_fields`, `src_flags` or `asserts`.

It also reads the accepted gate counts out of the existing evidence files instead of
quoting them from memory, and records the host/GPU environment the M2 collectors will
be judged against (WMI's AdapterRAM is recorded with an explicit "unreliable" flag:
this box reports 4.29 GB for a 16 GB card, the classic 32-bit overflow).

Read-only by design. It hashes evidence, it never re-runs or rewrites it.
"""
from __future__ import annotations

import hashlib
import json
import os
import platform
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "tools"))

import cdc_loopback_test as g1  # noqa: E402  (frozen harness: framing source of truth)
import m5_sink_test as m5  # noqa: E402  (FROZEN pin list, imported not duplicated)

try:
    import ui_capture as uic  # noqa: E402  (import is side-effect free: main() is guarded)
except Exception as exc:  # pragma: no cover
    uic = None
    UI_IMPORT_ERROR = repr(exc)
else:
    UI_IMPORT_ERROR = None

OUT = REPO / "artifacts" / "m2" / "frozen_baseline.json"

# The canonical wire keys M2 must never re-define (only ADD sibling keys).
PROTOCOL_FROZEN_KEYS = [
    "spec", "version", "frame", "messages", "telem_payload_len", "telem_fields",
    "static_payload_len", "static_layout_status", "src_flags", "ping_payload_len",
    "seq_rules", "asserts",
]

# role says what a change here would mean, so a drift is self-explaining.
WATCH = {
    "flipper/applications_user/pc_monitor/proto.h":
        "app-side copy of the frozen header: MUST stay byte-identical to the probe copy",
    "flipper/applications_user/pc_monitor/pc_monitor.c":
        "firmware under M2 change (expected to move)",
    "flipper/applications_user/pc_monitor/application.fam":
        "stack size / metadata (expected to stay 4 KiB)",
    "protocol/v1/protocol.json":
        "canonical spec: M2 may only ADD keys; see protocol_frozen_subset_sha256",
    "tools/cdc_loopback_test.py": "G1 harness (also frozen)",
    "tools/m5_sink_test.py": "M5 acceptance harness - never edited to make M2 pass",
    "tools/ui_capture.py": "M5b UI harness - never edited to make M2 pass",
    "tools/fap_meta.py": "protocol conformance checker",
    "tools/flipper_cli.py": "CLI transport used by the harnesses",
    "g1_10k.json": "G1 accepted evidence (also frozen)",
    "g1_final.json": "G1 evidence",
    "g1_full.json": "G1 evidence",
    "g1_regression_10k.json": "G1 regression evidence",
    "m5_sink.json": "M5 accepted evidence",
    "m5_ui.json": "M5b accepted evidence",
    "artifacts/screens/ui_capture.json": "M5b raster gate summary",
    "docs/m5-monitor-app.md": "M5 record",
    "docs/m5b-ui-redesign.md": "M5b record",
    "docs/m1-probe.md": "M1 record",
    "docs/fap-compat.md": "compat record",
}

# Files M2 creates; absent now, they must appear as the work proceeds.
M2_EXPECTED = [
    "artifacts/m2/frozen_baseline.json",
    "artifacts/m2/proto_width.json",
    "docs/m2-protocol-integration.md",
    "docs/m2-verification.md",
    "docs/m2-telemetry-architecture.md",
    "docs/m2-hardware-collectors.md",
    "pcmon/Cargo.toml",
    "third_party/adlx",
]


def log(msg: str) -> None:
    print(msg, flush=True)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def entry_name(c) -> str:
    if isinstance(c, dict):
        return str(c.get("name", c.get("gate", "?")))
    return str(c[0]) if c else "?"


def entry_ok(c) -> bool:
    if isinstance(c, dict):
        return bool(c.get("ok", c.get("pass", False)))
    if isinstance(c, (list, tuple)) and len(c) > 1:
        return bool(c[1])
    return False


def gate_summaries(obj, path="", out=None):
    """Find {checks:[...], passed:n, total:m} blocks anywhere in an evidence file."""
    out = [] if out is None else out
    if isinstance(obj, dict):
        checks = obj.get("checks")
        if isinstance(checks, list) and checks:
            failed = [entry_name(c) for c in checks if not entry_ok(c)]
            out.append({
                "path": path or "(root)",
                "total": len(checks),
                "passed": len(checks) - len(failed),
                "declared_passed": obj.get("passed"),
                "declared_total": obj.get("total"),
                "failed_gates": failed,
            })
        for k, v in obj.items():
            gate_summaries(v, f"{path}/{k}", out)
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            gate_summaries(v, f"{path}[{i}]", out)
    return out


def powershell_json(command: str, timeout: int = 60):
    """Run a PS one-liner that emits JSON; None on any failure (never fatal here)."""
    try:
        r = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-Command", command],
            capture_output=True, text=True, timeout=timeout,
        )
        txt = (r.stdout or "").strip()
        return json.loads(txt) if txt else None
    except Exception as exc:
        return {"_error": repr(exc)}


def as_list(x):
    if x is None:
        return []
    return x if isinstance(x, list) else [x]


def env_block() -> dict:
    def ver(cmd):
        try:
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
            return (r.stdout or r.stderr or "").strip().splitlines()[0] if (r.stdout or r.stderr) else None
        except Exception as exc:
            return f"error: {exc!r}"

    osinfo = as_list(powershell_json(
        "Get-CimInstance Win32_OperatingSystem | "
        "Select Caption,Version,BuildNumber,InstallDate,TotalVisibleMemoryKB,FreePhysicalMemoryKB | ConvertTo-Json"))
    gpus = as_list(powershell_json(
        "Get-CimInstance Win32_VideoController | "
        "Select Name,DeviceID,PnPDeviceID,DriverVersion,DriverDate,AdapterRAM,CurrentHorizontalResolution,"
        "CurrentVerticalResolution | ConvertTo-Json"))
    cpu = as_list(powershell_json(
        "Get-CimInstance Win32_Processor | Select Name,NumberOfCores,NumberOfLogicalProcessors,MaxClockSpeed | ConvertTo-Json"))
    pnp_amd = as_list(powershell_json(
        "Get-PnpDevice -Class Display -Status OK | Select FriendlyName,InstanceId | ConvertTo-Json"))

    ports = []
    try:
        import serial.tools.list_ports as lp
        ports = [{"device": p.device, "description": p.description,
                  "hwid": p.hwid, "serial": p.serial_number} for p in lp.comports()]
    except Exception as exc:
        ports = [{"_error": repr(exc)}]

    screens = REPO / "artifacts" / "screens"
    pngs = list(screens.glob("*.png")) if screens.exists() else []

    return {
        "python": sys.version.replace("\n", " "),
        "platform": platform.platform(),
        "windows": osinfo[0] if osinfo else None,
        "cpu": cpu[0] if cpu else None,
        "gpus_wmi": gpus,
        "gpus_pnp": pnp_amd,
        "wmi_adapter_ram_is_unreliable": True,
        "wmi_adapter_ram_note": ("Win32_VideoController.AdapterRAM is a 32-bit field: this box "
                                 "reports ~4.29 GB for a 16 GB RX 9060 XT. VRAM totals must come "
                                 "from ADLX/DXGI, never from WMI."),
        "rustc": ver(["rustc", "--version"]),
        "cargo": ver(["cargo", "--version"]),
        "ufbt_home_exists": str(Path.home() / ".ufbt").encode() and (Path.home() / ".ufbt").exists(),
        "sdk_expected": "1.5.1 / API 88.2 (enforced by tools/fap_meta.py --require-api/--require-target)",
        "com_ports": ports,
        "artifacts_screens_png_count": len(pngs),
        "artifacts_screens_png_bytes": sum(p.stat().st_size for p in pngs),
        "ui_capture_import_error": UI_IMPORT_ERROR,
    }


def main() -> int:
    ap_name = "--json"
    json_out = None
    for i, a in enumerate(sys.argv):
        if a == ap_name and i + 1 < len(sys.argv):
            json_out = Path(sys.argv[i + 1])
    json_out = json_out or OUT
    json_out.parent.mkdir(parents=True, exist_ok=True)

    frozen = {}
    bad_frozen = []
    for rel, want in m5.FROZEN.items():
        p = REPO / rel
        got = sha256(p) if p.exists() else None
        frozen[rel] = {"sha256": got, "pinned_by": "m5_sink_test.FROZEN", "expected": want,
                       "match": got == want}
        if got != want:
            bad_frozen.append(rel)

    watch = {}
    for rel, role in WATCH.items():
        p = REPO / rel
        if not p.exists():
            watch[rel] = {"sha256": None, "role": role, "exists": False}
            continue
        st = p.stat()
        watch[rel] = {"sha256": sha256(p), "role": role, "exists": True,
                      "bytes": st.st_size, "mtime_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(st.st_mtime))}

    spec_path = REPO / "protocol" / "v1" / "protocol.json"
    spec = json.loads(spec_path.read_text(encoding="utf-8"))
    subset = {k: spec[k] for k in PROTOCOL_FROZEN_KEYS if k in spec}
    missing_keys = [k for k in PROTOCOL_FROZEN_KEYS if k not in spec]
    subset_blob = json.dumps(subset, sort_keys=True, separators=(",", ":")).encode()

    proto_h = {
        "cdc_probe": REPO / "flipper" / "applications_user" / "cdc_probe" / "proto.h",
        "pc_monitor": REPO / "flipper" / "applications_user" / "pc_monitor" / "proto.h",
    }
    ph = {k: (sha256(v) if v.exists() else None) for k, v in proto_h.items()}

    evidence = {}
    for rel in ["g1_10k.json", "g1_final.json", "g1_full.json", "g1_regression_10k.json",
                "m5_sink.json", "m5_ui.json", "artifacts/screens/ui_capture.json"]:
        p = REPO / rel
        if not p.exists():
            evidence[rel] = {"exists": False}
            continue
        try:
            evidence[rel] = {"exists": True, "sha256": sha256(p),
                             "gates": gate_summaries(json.loads(p.read_text(encoding="utf-8")))}
        except Exception as exc:
            evidence[rel] = {"exists": True, "error": repr(exc)}

    m2_state = {rel: (REPO / rel).exists() for rel in M2_EXPECTED}

    out = {
        "generated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "purpose": "M2 Phase 0 baseline: frozen hashes, accepted gate counts, host/GPU environment",
        "repo": str(REPO),
        "git": "not a git work tree - hashes are the only change detector",
        "frozen": frozen,
        "bad_frozen": bad_frozen,
        "proto_h_copies": {"digests": ph, "byte_identical": len({v for v in ph.values() if v}) == 1},
        "protocol_json": {
            "sha256": sha256(spec_path),
            "frozen_keys": PROTOCOL_FROZEN_KEYS,
            "frozen_keys_present": [k for k in PROTOCOL_FROZEN_KEYS if k in spec],
            "missing_frozen_keys": missing_keys,
            "frozen_subset_sha256": hashlib.sha256(subset_blob).hexdigest(),
            "top_level_keys": sorted(spec.keys()),
            "src_flags_bits_in_spec": sorted(int(f["bit"]) for f in spec["src_flags"]),
        },
        "watch": watch,
        "accepted_evidence": evidence,
        "m2_expected_files": m2_state,
        "harness_framing_constants": {
            "magic": list(g1.MAGIC), "version": g1.VER, "hdr_len": g1.HDR_LEN,
            "overhead": g1.OVERHEAD, "max_payload": g1.MAX_PAYLOAD,
            "msg_types": {"HELLO": g1.T_HELLO, "STATIC": g1.T_STATIC, "TELEM": g1.T_TELEM,
                          "REQ_SCAN": g1.T_REQSCAN, "PING": g1.T_PING},
        },
        "env": env_block(),
    }

    log(f"frozen set   : {len(frozen)} files, mismatches={len(bad_frozen)}")
    for rel, info in frozen.items():
        log(f"  {'OK  ' if info['match'] else 'FAIL'} {rel} {str(info['sha256'])[:16]}")
    log(f"proto.h pair : identical={out['proto_h_copies']['byte_identical']} "
        f"{[str(v)[:16] for v in ph.values()]}")
    log(f"protocol.json: {out['protocol_json']['sha256'][:16]} "
        f"frozen-subset={out['protocol_json']['frozen_subset_sha256'][:16]} "
        f"keys={out['protocol_json']['top_level_keys']}")
    log("accepted gates :")
    for rel, info in evidence.items():
        for g in info.get("gates", []):
            log(f"  {rel} {g['path']}: {g['passed']}/{g['total']} failed={g['failed_gates']}")
    log(f"m2 files     : present={sum(1 for v in m2_state.values() if v)}/{len(m2_state)}")

    json_out.write_text(json.dumps(out, indent=2, sort_keys=True), encoding="utf-8")
    log(f"wrote {json_out}")
    if bad_frozen:
        log(f"STOP: frozen files no longer match the accepted pins: {bad_frozen}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
