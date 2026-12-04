"""Throwaway diagnostic #11: choose the exact u8g2 tile mapping by score.

Layout is page-major with 8-pixel VERTICAL columns inside a page (proved by fb_layout_live).
Four candidate sign/orderings remain:
  col = x/8, row-in-page l = y%8, page p = y/8
  off = p*128 + col*8 + f(l),  bit = 1 << g(l)   with f,g in {l, 7-l}
Score = full-width dash dividers (y=13,33,54) + the tall column divider (x=63, y=15..52)
+ "no ink in the header-free rows" sanity. Prints the winner as ASCII.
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
W, H = 128, 64

link = m5.SinkLink(MON)
session = u.LogSession(CLI)
inj = u.Injector(link)
cap, flip = None, False
try:
    inj.set(u.scenarios()["base"])
    end = time.monotonic() + 40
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
print(f"dump {cap['id']} view={cap['view']} style={cap['style']} rows={len(cap['rows'])}")
buf = bytearray(1024)
for y, h in cap["rows"].items():
    for j in range(16):
        buf[y * 16 + j] = h[j]


def dec(f, g):
    px = [[0] * W for _ in range(H)]
    for y in range(H):
        p, l = y // 8, y % 8
        for x in range(W):
            off = p * 128 + (x // 8) * 8 + (l if f == "l" else 7 - l)
            bit = l if g == "l" else 7 - l
            px[y][x] = (buf[off] >> bit) & 1
    return px


for f in ("l", "7-l"):
    for g in ("l", "7-l"):
        px = dec(f, g)
        divs = sum(1 for y in (13, 33, 54) if sum(px[y]) == W)
        col = sum(px[y][63] for y in range(15, 53))
        hdr = sum(sum(px[y][:30]) for y in range(0, 12))
        tall = [x for x in range(W) if sum(px[y][x] for y in range(15, 53)) >= 30]
        print(f"f={f:4} bit={g:4}: dividers {divs}/3, col63 {col}/38, header ink {hdr}, "
              f"tall cols {tall[:8]}")
        art = "\n".join(f"{y:3} " + "".join("#" if v else "." for v in r)
                        for y, r in enumerate(px))
        (HERE / f"fb_f{f}_{g}.txt").write_text(art + "\n", encoding="utf-8")
