"""Throwaway diagnostic #7: do CLI taps reach the app while `log` is streaming?

Reads the app's own UISTAT style field and the SCRM style markers before/after taps. The
UISTAT line is emitted by the worker every 10 s and prints ui_last.style, which is the
authoritative copy of the display style inside the app."""
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import ui_capture as uc  # noqa: E402

CLI, MON = "COM3", "COM4"


def tap(key):
    for verb in ("press", "release"):
        subprocess.run([sys.executable, str(HERE.parent / "tools" / "flipper_cli.py"),
                        f"input send {key} {verb}", "--port", CLI, "--timeout", "5"],
                       capture_output=True, text=True)
        time.sleep(0.15)


reader = uc.LogReader(CLI)
link = uc.m5.SinkLink(MON)
inj = uc.Injector(link)
try:
    inj.set(uc.scenarios()["base"])
    time.sleep(3)

    def styles():
        uistat = [ln for ln in reader.tail() if "UISTAT" in ln]
        scrm = [ln.split("style=")[1].split()[0] for ln in reader.tail() if "SCRM" in ln]
        return (uistat[-1].split("style=")[1].split()[0] if uistat else "?", scrm[-4:])

    print("before taps :", styles())
    tap("up")
    time.sleep(2.0)
    print("after  tap 1:", styles())
    tap("up")
    time.sleep(2.0)
    print("after  tap 2:", styles())
    tap("right")
    time.sleep(2.0)
    print("after  right:", styles())
    lines = reader.tail()
    print("total log lines:", len(lines))
    for ln in [l for l in lines if "UISTAT" in l][-4:]:
        print("   ", ln[-120:])
finally:
    inj.close()
    reader.close()
