"""Throwaway diagnostic #15: what does the draw path cost the GUI thread's stack?

Deploys a build, exercises the deepest UI state (style 3 = pies, plus canvas dumps) and
prints every stack number the app reports: UISTACK samples, SCRE watermarks and the
firmware thread table (UITHR). Run it once per build variant, right after a reboot so the
high-water marks start clean.

  python artifacts/stack_cost.py COM3 COM4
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
SECONDS = int(sys.argv[3]) if len(sys.argv) > 3 else 45

link = m5.SinkLink(MON)
session = u.LogSession(CLI)
inj = u.Injector(link)
try:
    inj.set(u.scenarios()["base"])
    for key in ("up", "up"):  # style 1 -> 3: the pie draws
        session.tap(key)
        time.sleep(1.0)
    time.sleep(SECONDS)
    lines = session.tail()
    for ln in lines:
        if any(t in ln for t in ("UISTACK", "SCRE ", "UITHR", "UISTAT")):
            print(ln)
    samples = [int(u.UISTACK.search(l).group(2)) for l in lines if u.UISTACK.search(l)]
    ends = [int(u.SCRE.search(l).group(4)) for l in lines if u.SCRE.search(l)]
    print(f"\nUISTACK samples={len(samples)} min={min(samples) if samples else '-'} "
          f"SCRE={len(ends)} min={min(ends) if ends else '-'}")
finally:
    inj.close()
    session.close()
    link.close()
