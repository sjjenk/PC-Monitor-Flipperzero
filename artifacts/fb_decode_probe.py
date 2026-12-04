"""Throwaway diagnostic #8: re-decode an existing SCRB capture in both bit orders and
print selected rows, so the raster model (page-major vs row-major, msb vs lsb) can be
pinned from evidence instead of assumption."""
import json
import sys

path = sys.argv[1] if len(sys.argv) > 1 else "artifacts/screens/ui_capture.json"
label = sys.argv[2] if len(sys.argv) > 2 else "s1_style1"
d = json.load(open(path, encoding="utf-8"))
c = d["captures"][label]
raw = c["rows"]
print("rows container", type(raw).__name__, "len", len(raw))
if isinstance(raw, dict):
    rows = {int(k): v for k, v in raw.items()}
else:
    rows = {i: v for i, v in enumerate(raw)}


def art(msb, page):
    out = []
    for y in range(64):
        if page:
            base, shift = (y // 8) * 16, y % 8
        else:
            base, shift = y * 16, 0
        line = ""
        for j in range(16):
            h = rows.get(base + j, "00")
            b = int(h, 16)
            for k in range(8):
                bit = (b >> (7 - k)) if msb else (b >> k)
                line += "#" if (bit & 1) else "."
        out.append(line)
    return out


for name, msb, page in (("msb/page", True, True), ("lsb/page", False, True),
                        ("msb/rowmajor", True, False), ("lsb/rowmajor", False, False)):
    a = art(msb, page)
    print("=====", name)
    for y in (0, 1, 2, 3, 11, 12, 13, 33, 54, 62, 63):
        print(f"{y:3} {a[y]}")
