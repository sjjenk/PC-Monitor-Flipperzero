"""Throwaway diagnostic #8: confirm that taps land when the `log` stream is NOT running, and
that a stop/start cycle of the log session keeps capturing canvas dumps."""
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import ui_capture as uc  # noqa: E402

CLI, MON = "COM3", "COM4"
all_lines = []


def tap(key):
    for verb in ("press", "release"):
        subprocess.run([sys.executable, str(HERE.parent / "tools" / "flipper_cli.py"),
                        f"input send {key} {verb}", "--port", CLI, "--timeout", "5"],
                       capture_output=True, text=True)
        time.sleep(0.15)


def styles(lines):
    u = [ln.split("style=")[1].split()[0] for ln in lines if "UISTAT" in ln]
    s = [ln.split("style=")[1].split()[0] for ln in lines if "SCRM" in ln]
    v = [ln.split("view=")[1].split()[0] for ln in lines if "SCRM" in ln]
    return f"uistat_style={u[-1] if u else '?'} scrn_styles={s[-4:]} scrn_views={v[-4:]}"


link = uc.m5.SinkLink(MON)
inj = uc.Injector(link)
reader = uc.LogReader(CLI)
try:
    inj.set(uc.scenarios()["base"])
    time.sleep(3)
    all_lines += reader.tail()
    print("A streaming, before taps  :", styles(all_lines))

    print("  stopping log stream")
    reader.close()
    time.sleep(0.5)
    tap("up")
    time.sleep(0.5)
    tap("up")
    time.sleep(0.5)
    tap("right")
    time.sleep(1.0)
    reader = uc.LogReader(CLI)
    time.sleep(3.0)
    all_lines += reader.tail()
    print("B after stream-off taps   :", styles(all_lines))

    reader.close()
    time.sleep(0.5)
    tap("right")
    time.sleep(1.0)
    reader = uc.LogReader(CLI)
    time.sleep(3.0)
    all_lines += reader.tail()
    print("C after one more tap      :", styles(all_lines))
    caps = uc.captures_in(all_lines)
    print("captures seen:", len(caps), sorted(caps)[-8:] if caps else "")
    for k in sorted(caps)[-4:]:
        c = caps[k]
        print(f"   id={k} view={c['view']} style={c['style']} rows={len(c['rows'])} "
              f"complete={c.get('complete')}")
finally:
    inj.close()
    reader.close()
    link.close()
