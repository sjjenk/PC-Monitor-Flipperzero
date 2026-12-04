"""Throwaway diagnostic #14: print SCRM + UITXT for one injected scenario.

Answers "is RAM available on the device right now" straight from the app's own markers,
without a full capture run.
"""
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import m5_sink_test as m5  # noqa: E402
import ui_capture as u  # noqa: E402

CLI = sys.argv[1] if len(sys.argv) > 1 else "COM3"
MON = sys.argv[2] if len(sys.argv) > 2 else "COM4"
KEY = sys.argv[3] if len(sys.argv) > 3 else "base"

link = m5.SinkLink(MON)
session = u.LogSession(CLI)
inj = u.Injector(link)
try:
    inj.set(u.scenarios()[KEY])
    end, flip = time.monotonic() + 30, False
    ids = set()
    while time.monotonic() < end or not ids:
        done = [c for c in u.captures_in(session.recent()).values() if c.get("complete")]
        new = [c for c in done if c["id"] not in ids]
        if new:
            ids.update(c["id"] for c in new)
        if len(ids) >= 2:
            break
        flip = not flip
        inj.dtr = flip
        time.sleep(1.6)
    for ln in session.recent():
        if "SCRM" in ln or "UITXT" in ln or ln.startswith("[I] PcMonitor] UISTACK"):
            print(ln)
finally:
    inj.close()
    session.close()
    link.close()
