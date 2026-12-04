"""Throwaway helper during M5b device work: report device/app state. Prints only.

  python artifacts/dev_state.py COM4 COM3
"""
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import cdc_loopback_test as g1  # noqa: E402
import serial  # noqa: E402

mon = sys.argv[1] if len(sys.argv) > 1 else "COM4"
cli = sys.argv[2] if len(sys.argv) > 2 else "COM3"


def ping():
    try:
        ser = serial.Serial(mon, 9600, timeout=0.2)
    except Exception as exc:
        return f"cannot open {mon}: {exc}"
    ser.dtr = True
    buf = b""
    end = time.time() + 3
    while time.time() < end:
        buf += ser.read(512)
    ser.close()
    frames = g1.parse_frames(buf)
    pings = [f[2].hex() for f in frames if f[0] and f[1] == g1.T_PING]
    telems = [f[2].hex() for f in frames if f[0] and f[1] == g1.T_TELEM]
    return f"{len(pings)} PING {pings[:3]} / {len(telems)} TELEM"


def cli_cmd(cmd):
    res = subprocess.run([sys.executable, str(HERE.parent / "tools" / "flipper_cli.py"), cmd,
                          "--port", cli, "--timeout", "6"], capture_output=True, text=True)
    lines = [ln for ln in (res.stdout + res.stderr).splitlines() if ln.strip()]
    return " | ".join(lines[-2:])


print("PING/TELEM :", ping())
print("uptime     :", cli_cmd("uptime"))
