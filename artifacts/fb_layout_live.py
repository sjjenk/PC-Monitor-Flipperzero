"""Throwaway diagnostic #10: pin the u8g2 framebuffer byte layout from ONE live dump.

ui_dump_canvas walks canvas_get_buffer() with an assumed layout, and the rasters it produced
look sheared. Candidates:
  (b) page rows   : off = p*128 + l*16 + x/8   (one byte = 8 horizontal px)  <- current fw
  (c) u8g2 tiles  : off = p*128 + (x/8)*8 + l  (one byte = 8 vertical px)
  (d) flat rows   : off = y*16 + x/8           (the original, pre-fix fw read)
The dashboard draws three FULL-WIDTH horizontal dividers (y=13, 33, 54) and one full-height
column divider, so the correct layout is the one that finds them. Uses the proven
ui_capture plumbing (LogSession + SinkLink + Injector) rather than new serial code.
"""
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import cdc_loopback_test as g1  # noqa: E402
import m5_sink_test as m5  # noqa: E402
import ui_capture as u  # noqa: E402

CLI = sys.argv[1] if len(sys.argv) > 1 else "COM3"
MON = sys.argv[2] if len(sys.argv) > 2 else "COM4"

link = m5.SinkLink(MON)
session = u.LogSession(CLI)
inj = u.Injector(link)
try:
    inj.set(u.scenarios()["base"])
    cap, end = None, time.monotonic() + 30
    while time.monotonic() < end and cap is None:
        done = [c for c in u.captures_in(session.recent()).values() if c.get("complete")]
        cap = max(done, key=lambda c: c["id"]) if done else None
        if cap is None:
            inj.dtr = not (time.monotonic() % 4 < 2)
            time.sleep(1.0)
finally:
    inj.close()
    session.close()
    link.close()

if cap is None:
    sys.exit("no complete dump")
print(f"dump {cap['id']} view={cap['view']} style={cap['style']} rows={len(cap['rows'])}")
buf = bytearray(1024)
for y, h in cap["rows"].items():
    for j in range(16):
        buf[y * 16 + j] = h[j]

W, H = 128, 64


def dec(kind, msb):
    px = [[0] * W for _ in range(H)]
    for y in range(H):
        p, l = y // 8, y % 8
        for x in range(W):
            if kind == "b":
                off, bit = p * 128 + l * 16 + x // 8, (7 - x % 8) if msb else x % 8
            elif kind == "c":
                off, bit = p * 128 + (x // 8) * 8 + l, (7 - l) if msb else l
            elif kind == "e":
                off, bit = p * 128 + (x // 8) * 8 + (7 - l), (7 - x % 8) if msb else x % 8
            else:
                off, bit = y * 16 + x // 8, (7 - x % 8) if msb else x % 8
            px[y][x] = (buf[off] >> bit) & 1
    return px


best = None
for kind in ("b", "c", "d", "e"):
    for msb in (True, False):
        px = dec(kind, msb)
        full = [y for y in range(H) if sum(px[y]) == W]
        col = [x for x in range(W) if sum(px[y][x] for y in range(15, 53)) >= 30]
        print(f"{kind} msb={int(msb)}: full rows={full} tall cols={col[:6]}")
        if best is None or len(full) > len(best[0]):
            best = (full, kind, msb, px)
full, kind, msb, px = best
print(f"\nBEST: layout={kind} msb={msb} full rows={full}\n")
for y in range(H):
    print(f"{y:3} {''.join('#' if v else '.' for v in px[y])}")
