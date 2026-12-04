"""Throwaway diagnostic #4: after the worker-armed capture change, do SCRM/SCRB/SCRE
lines actually reach the console? Injects a TELEM on the protocol port to force a content
change. Prints, asserts nothing.

Run:  python artifacts/dump_probe.py COM3 COM4
"""
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import cdc_loopback_test as g1  # noqa: E402
import serial  # noqa: E402
from flipper_cli import ANSI, open_cli  # noqa: E402

cli_port = sys.argv[1] if len(sys.argv) > 1 else "COM3"
mon_port = sys.argv[2] if len(sys.argv) > 2 else "COM4"

ser = open_cli(cli_port)
buf = b""


def rd(seconds):
    global buf
    end = time.time() + seconds
    while time.time() < end:
        buf += ser.read(512)


rd(0.6)
ser.write(b"log\r\n")
rd(1.0)

host = serial.Serial(mon_port, 9600, timeout=0.1)
host.dtr = True
for i in range(12):
    payload = bytearray(36)
    payload[0] = i
    payload[1] = 42  # cpu_x10 high byte-ish: any non-zero metric
    payload[2] = 0x01
    payload[34] = 0x40  # src_flags high (unused)
    payload[35] = 0x09  # src_flags: GPU_PMLOG | VRAM_DXGI
    host.write(g1.build_frame(g1.T_TELEM, bytes(payload)))
    host.flush()
    time.sleep(0.2)
host.close()
rd(6.0)
ser.close()

text = ANSI.sub("", buf.decode("utf-8", "replace"))
lines = [ln.strip() for ln in text.splitlines() if ln.strip()]
print("bytes", len(buf), "lines", len(lines))
for pat in ("SCRM", "SCRB", "SCRE", "SCRSKIP", "UISTAT", "UITXT c=header"):
    hits = [ln for ln in lines if pat in ln]
    print(f"{pat:16} {len(hits):5}  {hits[0][:130] if hits else ''}")
rows = [ln for ln in lines if "SCRB" in ln]
if rows:
    print("sample rows:", rows[0][:90], "|", rows[-1][:90])
