"""Throwaway redeploy helper for M5b device work (the app owns the screen, ufbt launch
cannot pick a port with two CDC interfaces). Exit -> copy -> start, with retries.

  python artifacts/redeploy.py COM3 COM4
"""
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import cdc_loopback_test as g1  # noqa: E402
import serial  # noqa: E402

CLI = sys.argv[1] if len(sys.argv) > 1 else "COM3"
MON = sys.argv[2] if len(sys.argv) > 2 else "COM4"
FAP = str(HERE.parent / "flipper" / "applications_user" / "pc_monitor" / "dist" /
          "pc_monitor.fap")
REMOTE = "/ext/apps/USB/pc_monitor.fap"
STORAGE_PY = Path.home() / ".ufbt" / "current" / "scripts" / "storage.py"


def cli(cmd, timeout=6):
    res = subprocess.run([sys.executable, str(HERE.parent / "tools" / "flipper_cli.py"), cmd,
                          "--port", CLI, "--timeout", str(timeout)],
                         capture_output=True, text=True)
    return (res.stdout + res.stderr)


def app_running():
    try:
        ser = serial.Serial(MON, 9600, timeout=0.2)
    except Exception:
        return False
    ser.dtr = True
    buf = b""
    end = time.time() + 2.5
    while time.time() < end:
        buf += ser.read(512)
    ser.close()
    return any(f[0] and f[1] == g1.T_PING for f in g1.parse_frames(buf))


def tap(key):
    for verb in ("press", "release"):
        cli(f"input send {key} {verb}")
        time.sleep(0.3)


def kill_stale_cli():
    """`loader open` starts the app, which re-enumerates the USB CDC ports. The CLI child then
    blocks on the dead handle instead of exiting, and its COM4 leak starves the next tool run
    ('Access is denied'). Kill leftovers before touching a port."""
    try:
        out = subprocess.run(
            ["wmic", "process", "where", "name='python.exe'", "get",
             "ProcessId,CommandLine", "/format:list"],
            capture_output=True, text=True, timeout=25).stdout
    except Exception:
        return
    for block in out.replace("\r", "").split("\n\n"):
        if "flipper_cli.py" in block:
            pid = [l.split("=", 1)[1] for l in block.splitlines() if l.startswith("ProcessId=")]
            if pid:
                subprocess.run(["taskkill", "/PID", pid[0], "/F"],
                               capture_output=True, text=True)


kill_stale_cli()
print("app running at start:", app_running())
for attempt in range(6):
    if not app_running():
        break
    print(f"  exit attempt {attempt + 1}")
    tap("back")
    time.sleep(2)
print("app running after exit:", app_running())

ok = False
for attempt in range(6):
    res = subprocess.run([sys.executable, str(STORAGE_PY), "-p", CLI, "send", FAP, REMOTE],
                         capture_output=True, text=True)
    tail = (res.stdout + res.stderr).strip().splitlines()[-1:] 
    print("  copy:", tail, "" if res.returncode == 0 else f"(rc {res.returncode})")
    if res.returncode == 0:
        ok = True
        break
    time.sleep(3)
print("copy ok:", ok)

for attempt in range(6):
    out = cli(f"loader open {REMOTE}", timeout=12)
    if "Loader is locked" not in out:
        print("  started:", out.strip().splitlines()[-1:])
        break
    time.sleep(2)
time.sleep(3)
kill_stale_cli()
time.sleep(1)
print("app running after start:", app_running())

# The `loader open` child can outlive the command (the app re-enumerates the CDC port under it),
# which would keep COM3/COM4 busy for the next tool. Reap it and leave no handles behind.
kill_stale_cli()
sys.stdout.flush()
import os
os._exit(0)
