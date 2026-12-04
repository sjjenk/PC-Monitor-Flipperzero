"""Throwaway diagnostic #9: recover the true u8g2 framebuffer layout from a real dump.

The dump is 64 lines x 16 hex bytes emitted by ui_dump_canvas. Two layouts are plausible:
  (b) u8x8 page rows : offset = p*128 + l*16 + x/8, bit = 7-(x%8)
  (c) u8g2 8x8 tiles : offset = p*128 + (x/8)*8 + l,  bit = l (or 7-l)
Score: the firmware draws three FULL-WIDTH horizontal dividers (y=13,33,54), so a correct
decode must contain exactly three rows with all 128 pixels lit, plus the footer/header text
band must be recognisable. Print a candidate per layout and its full-row count.
"""
import json
import re
import sys

path = sys.argv[1] if len(sys.argv) > 1 else "artifacts/screens/ui_capture.json"
label = sys.argv[2] if len(sys.argv) > 2 else "pie_100"
d = json.load(open(path, encoding="utf-8"))
cap = d["captures"][label]
raw = cap["rows"]
if isinstance(raw, dict):
    rows = {int(k): v for k, v in raw.items()}
else:
    rows = {i: v for i, v in enumerate(raw)}
buf = bytearray(1024)
for y, h in rows.items():
    for j in range(16):
        buf[y * 16 + j] = int(h[j * 2:j * 2 + 2], 16)

W, H = 128, 64


def dec(layout, msb):
    px = [[0] * W for _ in range(H)]
    for y in range(H):
        p, l = y // 8, y % 8
        for x in range(W):
            if layout == "b":
                off, bit = p * 128 + l * 16 + x // 8, (7 - x % 8) if msb else x % 8
            elif layout == "c":
                off, bit = p * 128 + (x // 8) * 8 + l, (7 - l) if msb else l
            else:  # "d": row-major rows of 16 B (the pre-fix firmware read)
                off, bit = y * 16 + x // 8, (7 - x % 8) if msb else x % 8
            px[y][x] = (buf[off] >> bit) & 1
    return px


for layout in ("b", "c", "d"):
    for msb in (True, False):
        px = dec(layout, msb)
        full = [y for y in range(H) if sum(px[y]) == W]
        near = [y for y in range(H) if sum(px[y]) > 100]
        print(f"{layout} msb={int(msb)}: full rows={full} rows>100px={near[:6]}")
        if layout == "c":
            print("\n".join("".join("#" if v else "." for v in r) for r in px[:24]))
            print()
