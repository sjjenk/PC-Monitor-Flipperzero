"""Check which pixel->byte/bit mapping reproduces the calibration dump byte for byte."""
PTS = [(0, 0), (1, 0), (2, 0), (4, 0), (0, 1), (0, 2), (0, 4), (0, 7),
       (8, 0), (16, 0), (0, 8), (0, 16), (8, 8), (24, 17),
       (63, 63), (127, 63), (127, 0)]
OBS = {(0, 0), (0, 1), (0, 2), (0, 4), (0, 7), (1, 0), (2, 0), (4, 0), (8, 0),
       (16, 0), (128, 0), (136, 0), (256, 0), (280, 1), (959, 7), (1023, 7)}


def pred(model):
    out = set()
    for x, y in PTS:
        page, line, grp = y // 8, y % 8, x // 8
        if model == "V1":       # one byte = one column's 8 lines, bit = line, LSB = top
            out.add((page * 128 + x, line))
        elif model == "V2":     # same bytes, bit inverted
            out.add((page * 128 + x, 7 - line))
        elif model == "H1":     # one byte = 8 horizontal px, LSB = leftmost
            out.add((page * 128 + grp * 8 + line, x % 8))
        elif model == "H2":     # one byte = 8 horizontal px, MSB = leftmost
            out.add((page * 128 + grp * 8 + line, 7 - (x % 8)))
        elif model == "F1":     # flat 64 rows x 16 B, MSB = leftmost
            out.add((y * 16 + grp, 7 - (x % 8)))
    return out


for m in ("V1", "V2", "H1", "H2", "F1"):
    p = pred(m)
    print(f"{m}: {'EXACT' if p == OBS else f'{len(p & OBS)}/{len(OBS)} observed, off by {sorted(p ^ OBS)[:6]}'}")
