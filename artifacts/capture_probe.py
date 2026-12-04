"""Throwaway diagnostic #5: run the capture machinery for a few steps with full tracebacks
so the early-exit in the real run can be localised."""
import sys
import time
import traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import ui_capture as uc  # noqa: E402

print("defines:", len(uc.G))
scen = uc.scenarios()
print("scenarios:", sorted(scen))

link = uc.m5.SinkLink("COM4")
reader = uc.LogReader("COM3")
inj = uc.Injector(link)
try:
    inj.set(scen["base"])
    time.sleep(3)
    lines = reader.tail()
    print("log lines:", len(lines))
    caps = uc.captures_in(lines)
    print("captures:", {k: (v["view"], v["style"], len(v["rows"]), v.get("complete"))
                        for k, v in caps.items()})
    for style, view in ((2, 1), (3, 1)):
        while True:
            uc.tap_cli("COM3", "up")
            time.sleep(0.4)
            c = uc.newest_match(reader.tail(), view, style)
            if c:
                print("got capture for", view, style, "->", c["state"])
                break
        time.sleep(2.0)
        inj.set(scen["cpu50"])
        time.sleep(2.0)
        c = uc.wait_capture(reader, view, style, {"cpu": (1, 500)}, timeout=12.0)
        print("wait_capture:", c and (c["id"], c["state"]))
finally:
    inj.close()
    reader.close()
print("done")
