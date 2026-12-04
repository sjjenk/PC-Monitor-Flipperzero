"""Throwaway diagnostic #6: is the SCRM/SCRB stream present in a fresh session, and does it
depend on `log level`, on who started the app, or on the reader start order?"""
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import ui_capture as uc  # noqa: E402
import m5_sink_test as m5  # noqa: E402

CLI, MON = "COM3", "COM4"


def cli(*args, timeout=15):
    import subprocess
    r = subprocess.run([sys.executable, str(HERE.parent / "tools" / "flipper_cli.py"), *args,
                        "--port", CLI, "--timeout", str(timeout)],
                       capture_output=True, text=True)
    return (r.stdout + r.stderr).strip().splitlines()


print("ping:", "app up" if m5.request(MON, m5.T_PING, resp=m5.T_PONG) == m5.T_PONG else "APP DOWN")

for tag, prep in (("A: plain reader", None), ("B: after `log level 1`", ("log level", "1"))):
    if prep:
        print("prep:", cli(*prep))
    reader = uc.LogReader(CLI)
    link = m5.SinkLink(MON)
    inj = uc.Injector(link)
    try:
        time.sleep(1.5)
        inj.set(uc.scenarios()["base"])
        time.sleep(4.0)
        lines = reader.tail()
    finally:
        inj.close()
        reader.close()
    tags = {}
    for ln in lines:
        for t in ("SCRM", "SCRB", "SCRE", "UISTACK", "SCRSKIP", "UISTAT", "UITXT"):
            if t in ln:
                tags[t] = tags.get(t, 0) + 1
    print(f"{tag}: log lines={len(lines)} tags={tags}")
    for ln in lines:
        if "SCRM" in ln or "SCRE" in ln or "UISTACK" in ln:
            print("   ", ln[-110:])
    time.sleep(1)
