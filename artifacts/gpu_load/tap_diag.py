"""Throwaway diagnostic: does one CLI tap produce exactly one action? (not shipped)

No log stream is open, so `input send` is parsed. For each key: read the newest fresh PING,
tap once (press + release through the frozen m5.tap helper's CLI route), wait for 2 PINGs,
read again. Prints view/style/actions before and after.
"""
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "tools"))
import cdc_loopback_test as g1  # noqa: E402
import m5_sink_test as m5  # noqa: E402

CLI, MON = sys.argv[1], sys.argv[2]
keys = sys.argv[3].split(",") if len(sys.argv) > 3 else ["down"] * 6
link = m5.SinkLink(MON)


def ping():
    mark = time.monotonic() - 3.0
    for f in reversed(link.snapshot()):
        if f[1] and f[2] == g1.T_PING and len(f[3]) == 4 and f[0] >= mark:
            b = f[3]
            return (b[0], (b[1] >> 4) & 3, b[2], round(f[0] % 1000, 2))
    return None


def tap(key):
    for verb in ("press", "release"):
        subprocess.run([sys.executable, str(HERE.parent.parent / "tools" / "flipper_cli.py"),
                        f"input send {key} {verb}", "--port", CLI, "--timeout", "5"],
                       capture_output=True, text=True)
        time.sleep(0.15)


try:
    time.sleep(2.5)
    for k in keys:
        b = ping()
        t0 = time.monotonic()
        tap(k)
        time.sleep(2.6)
        a = ping()
        print(f"{k:5s} before view/style/actions={b[:3] if b else None} -> after={a[:3] if a else None} "
              f"(+{(a[2] - b[2]) & 255 if a and b else '?'} actions, tap took {time.monotonic() - t0 - 2.6:.1f}s)",
              flush=True)
finally:
    link.close()
