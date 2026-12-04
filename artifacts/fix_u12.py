"""Throwaway #16: re-derive the U12 gate from the saved stream and repair the JSON evidence.

The U12 gate read UISTAT groups 5/6 (cap + worker stack) instead of 4/5 (dumps used + cap),
so it passed for the wrong reason and printed "dumps=800/3368". The run's own stream is kept
in artifacts/screens/ui_log.txt, so the correct numbers are re-derived here instead of
running the device again.

SUPERSEDED: the gate was fixed in tools/ui_capture.py and a full hardware run was repeated on
12/3 with the corrected harness, so the current artifacts/screens/ui_capture.json records the
numbers natively. Kept as provenance for the pre-fix records only.
"""
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import ui_capture as u  # noqa: E402

ROOT = HERE.parent
lines = (ROOT / "artifacts" / "screens" / "ui_log.txt").read_text(encoding="utf-8").splitlines()
last = None
for ln in lines:
    m = u.UISTAT.search(ln)
    if m:
        last = m
if last is None:
    raise SystemExit("no UISTAT line in the saved stream")
used, cap, wmark = int(last.group(4)), int(last.group(5)), int(last.group(6))
detail = (f"app reported {used}/{cap} dumps used, worker stack high-water {wmark} B "
          "(re-derived offline from artifacts/screens/ui_log.txt after fixing the UISTAT "
          "field indices this gate read)")
ok = used < cap
print(f"U12 corrected: {'PASS' if ok else 'FAIL'}  {detail}")

NOTE = ("U12 was re-derived offline from the saved stream after the gate's UISTAT field "
        "indices were fixed (it had compared the cap against the worker stack number)")

for rel in ("artifacts/screens/ui_capture.json", "m5_ui.json"):
    path = ROOT / rel
    data = json.loads(path.read_text(encoding="utf-8"))
    payload = data["ui_capture"] if "ui_capture" in data else data
    for entry in payload["checks"]:
        if entry["name"].startswith("U12 "):
            entry["ok"], entry["detail"] = ok, detail
    payload["extra"]["dump_budget"] = [used, cap]
    payload["extra"]["worker_stack_wmark"] = wmark
    payload["extra"]["u12_provenance"] = NOTE
    payload["passed"] = sum(1 for c in payload["checks"] if c["ok"])
    payload["total"] = len(payload["checks"])
    path.write_text(json.dumps(data, indent=2), encoding="utf-8")
    print(f"patched {rel}: {payload['passed']}/{payload['total']}")
