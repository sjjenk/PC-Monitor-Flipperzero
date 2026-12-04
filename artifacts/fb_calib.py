"""Throwaway diagnostic #12: MEASURE the framebuffer byte/bit mapping.

Built with UI_FB_CALIB=1, the views paint a known 17-pixel pattern instead of the dashboard,
and ui_snap_canvas dumps the RAW 1024 B. That makes the mapping solvable instead of guessable:
the only mapping whose predicted lit-bit set equals the observed lit-bit set is the real one.
Drawn pattern (x,y):
  (0,0)(1,0)(2,0)(4,0)(0,1)(0,2)(0,4)(0,7)   <- same row group / same column group
  (8,0)(16,0)(0,8)(0,16)(8,8)(24,17)         <- byte/page strides
  (63,63)(127,63)(127,0)                     <- corners
"""
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tools"))
import m5_sink_test as m5  # noqa: E402
import ui_capture as u  # noqa: E402
import time  # noqa: E402

CLI = sys.argv[1] if len(sys.argv) > 1 else "COM3"
MON = sys.argv[2] if len(sys.argv) > 2 else "COM4"
PTS = [(0, 0), (1, 0), (2, 0), (4, 0), (0, 1), (0, 2), (0, 4), (0, 7),
       (8, 0), (16, 0), (0, 8), (0, 16), (8, 8), (24, 17),
       (63, 63), (127, 63), (127, 0)]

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
    sys.exit("no complete dump captured")
buf = bytearray(1024)
for chunk, hb in cap["rows"].items():
    for j in range(16):
        buf[chunk * 16 + j] = hb[j]
print(f"dump {cap['id']} view={cap['view']} style={cap['style']} "
      f"chunks={len(cap['rows'])} nonzero={sum(1 for b in buf if b)}")

observed = {(off, bit) for off, v in enumerate(buf) for bit in range(8) if v & (1 << bit)}
print(f"observed lit bits: {len(observed)} (pattern has {len(PTS)} pixels)")
for off, bit in sorted(observed):
    print(f"  byte {off:4} (chunk {off // 16:2} +{off % 16:2})  bit {bit}  = 0x{buf[off]:02x}")


def predict(kind, ps, ls, f, g):
    """Return the set of (byte,bit) the mapping says the pattern lights."""
    out = set()
    for x, y in PTS:
        p, l, col, xb = y // 8, y % 8, x // 8, x % 8
        if kind == "H":  # one byte = 8 horizontal px of one display line
            off = p * ps + l * ls + col
            bit = 7 - xb if g == "msb" else xb
        elif kind == "V":  # "V": one byte = 8 vertical px of one display column
            off = p * ps + col * ls + (l if f == "l" else 7 - l)
            bit = l if g == "l" else 7 - l
        else:  # "C": page of 128 B, one byte per x column, bit = line in page (the winner)
            off = p * ps + x
            bit = l if g == "l" else 7 - l
        out.add((off, bit))
    return out


hits = []
for kind in ("H", "V", "C"):
    for ps in (128, 256, 64):
        for ls in ((8, 16) if kind != "C" else (1,)):
            for f in (("l", "7-l") if kind == "V" else ("l",)):
                for g in (("msb", "lsb") if kind == "H" else ("l", "7-l")):
                    pred = predict(kind, ps, ls, f, g)
                    if pred == observed:
                        hits.append((kind, ps, ls, f, g))
                    elif len(pred & observed) >= 6:
                        print(f"  near-miss {kind} ps={ps} stride={ls} f={f} g={g}: "
                              f"{len(pred & observed)}/{len(observed)} of observed bits")
print("\nEXACT matches:", hits if hits else "NONE")
