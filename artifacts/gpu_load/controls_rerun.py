"""Throwaway: re-run ONLY the frozen ui_capture.controls() gate against the live app, with a
5 Hz injector like the real M5b run, to see whether the U9a/U9b failure in the combined M2 run
reproduces on its own. Prints the gate results; writes nothing under artifacts/screens."""
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "tools"))
import m5_sink_test as m5  # noqa: E402
import ui_capture as u  # noqa: E402

CLI, MON = sys.argv[1], sys.argv[2]
link = m5.SinkLink(MON)
session = u.LogSession(CLI)
inj = u.Injector(link)
results = []
try:
    inj.set(u.scenarios()["base"])
    time.sleep(3)
    for _ in range(10):
        p = None
        for f in reversed(link.snapshot()):
            if f[1] and f[2] == 5 and len(f[3]) == 4 and f[0] >= time.monotonic() - 4:
                p = (f[3][0], (f[3][1] >> 4) & 3)
                break
        if p and p[0] == 1:
            break
        session.tap("left")
        time.sleep(1)
    u.controls(results, link, session, p[1] if p else 1)
finally:
    inj.close()
    session.close()
    link.close()
print("RESULT", [(n, o) for n, o, d in results])
