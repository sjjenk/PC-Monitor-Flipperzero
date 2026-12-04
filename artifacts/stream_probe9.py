"""Throwaway diagnostic #9: what does a fresh CLI log session actually deliver, and does the
app dump when the protocol port carries TELEM? Prints raw tails - asserts nothing."""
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


def show(tag, lines):
    keep = [ln for ln in lines if any(t in ln for t in ("SCRM", "UISTAT", "SCRE", "SCRSKIP"))]
    print(f"{tag}: total={len(lines)} tagged={len(keep)}")
    for ln in keep[-3:]:
        print("   ", ln[:150])
    for ln in lines[-3:]:
        print("  raw:", ln[:150])


reader = uc.LogReader(CLI)
link = uc.m5.SinkLink(MON)
inj = uc.Injector(link)
try:
    inj.set(uc.scenarios()["base"])
    time.sleep(4)
    show("A stream open + TELEM", reader.tail())

    reader.close()
    time.sleep(0.4)
    tap("up")
    time.sleep(0.6)
    reader = uc.LogReader(CLI)
    inj.set(uc.scenarios()["cpu50"])
    time.sleep(4)
    show("B after stream-off tap", reader.tail())
finally:
    inj.close()
    reader.close()
    link.close()
