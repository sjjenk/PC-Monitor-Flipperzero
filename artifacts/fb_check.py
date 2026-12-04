"""Throwaway diagnostic #13: decode ONE real dashboard dump with the shipped raster().

Fast feedback before a 12-minute capture run: does the measured mapping put the dashboard's
three full-width dividers, the column divider and the text where the layout macros say they
are? Prints ASCII art plus the divider/column report.
"""
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import m5_sink_test as m5  # noqa: E402
import ui_capture as u  # noqa: E402

CLI = sys.argv[1] if len(sys.argv) > 1 else "COM3"
MON = sys.argv[2] if len(sys.argv) > 2 else "COM4"
W, H = u.G["SCR_W"], u.G["SCR_H"]

link = m5.SinkLink(MON)
session = u.LogSession(CLI)
inj = u.Injector(link)
cap, flip = None, False
try:
    inj.set(u.scenarios()["base"])
    end = time.monotonic() + 45
    while time.monotonic() < end and cap is None:
        done = [c for c in u.captures_in(session.recent()).values() if c.get("complete")]
        cap = max(done, key=lambda c: c["id"]) if done else None
        if cap is None:
            flip = not flip
            inj.dtr = flip
            time.sleep(1.6)
finally:
    inj.close()
    session.close()
    link.close()

if cap is None:
    sys.exit("no complete dump")
px = u.raster(cap["rows"])
print(f"dump {cap['id']} view={cap['view']} style={cap['style']} "
      f"ink={sum(sum(r) for r in px)} px")
divs = [y for y in range(H) if sum(px[y]) == W]
print(f"full-width rows: {divs}  (macros: HDR={u.G['HDR_DIVIDER_Y']} "
      f"ROW={u.G['ROW_DIVIDER_Y']} FOOT={u.G['FOOT_DIVIDER_Y']})")
x = u.G["COL_DIVIDER_X"]
band = sum(px[y][x] for y in range(u.G["CELL_Y_TOP"], u.G["CELL_Y_BOT"] + u.G["CELL_H_BOT"]))
print(f"column divider x={x}: {band} px lit in the cell band")
print()
for y, row in enumerate(px):
    print(f"{y:3} {''.join('#' if v else '.' for v in row)}")
