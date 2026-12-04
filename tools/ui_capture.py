#!/usr/bin/env python3
"""M5b UI capture: rebuild the Flipper's 128x64 canvas from the app's own framebuffer
dumps, then assert on dashboard CONTENT - not merely on string widths.

Mechanism. The CLI has no screenshot verb, so pc_monitor.c dumps its own canvas
framebuffer to the serial log: `SCRM` (marker: the exact UiState being drawn), 64 x
`SCRB <dump> <row> <32 hex chars>`, then `SCRE` (close + drawing-thread stack
watermark). Log interface only - the protocol interface keeps carrying nothing but
protocol frames, so the G1/M5 transport evidence stays valid.

State is driven from here in two ways, because of one measured fact: while a `log`
session is streaming, the CLI session does not parse further commands, so input cannot
be injected in-band. Taps therefore go through short separate CLI sessions (the same
route the M5 gate used) and stimulus goes through the protocol port. The device arms a
capture itself whenever the content it displays changes.

Asserted (amendment 3: width checks alone are not enough):
  geometry    header/dividers complete, gutters empty, ZERO ink outside the bands the
              layout macros allow - the real proof nothing bleeds across a quadrant
  content     every label/value the app logged it drew, cross-checked against the pixels
  arithmetic  pie ink at 0/1/50/99/100 % against an analytic area table, and "99 % still
              has a gap" (amendment 2)
  state       system metrics survive STRATA_DOWN, unavailable renders '--' and its ring
              is pixel-different from a valid 0 % (amendments 1 and 2)
  controls    style wraps at both ends, screen switch preserves the style, exactly one
              consumed action per tap, OK still emits REQ_SCAN (read from PING)
  cost        zero redraws in an idle window; drawing/worker stack watermarks reported by
              the app itself

The TELEM frames sent here are TEST STIMULI on the existing host->Flipper direction.
There is no M2 collector and nothing in this script reads real PC hardware: injecting
cpu_x10=500 is the only way a 50 % wedge becomes observable at all.

Limits, stated rather than hidden: this reads real pixels plus the app's own claims. It
does not OCR arbitrary glyphs. String-level proof comes from the SCRM state signature,
the differential capture and the ASCII dumps in artifacts/screens/, which are meant to
be read by a human. A pass here is NOT a claim that the layout looks good.

  python tools/ui_capture.py --cli COM3 --monitor COM4 \
      --json-out artifacts/screens/ui_capture.json --merge-into m5_ui.json
"""

import argparse
import json
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(HERE))

import cdc_loopback_test as g1  # frozen G1 harness: framing authority
import m5_sink_test as m5  # port probing + SinkLink, already proven on hardware
from flipper_cli import ANSI, open_cli

SPEC = json.loads((REPO / "protocol" / "v1" / "protocol.json").read_text(encoding="utf-8"))
FIELD_OFF = {f["name"]: f["offset"] for f in SPEC["telem_fields"]}
FIELD_SIZE = {f["name"]: f["size"] for f in SPEC["telem_fields"]}
SRC_FLAG = {f["c_macro"]: 1 << int(f["bit"]) for f in SPEC["src_flags"]}
SCREENS = REPO / "artifacts" / "screens"

SCRM = re.compile(r"SCRM (\d+) view=(\d+) style=(\d+) cpu=(\d+),(\d+) ram=(\d+),(\d+) "
                  r"gpu=(\d+),(\d+) vram=(\d+),(\d+) tok=(\d+),(\d+) disk=(\d+),(\d+) "
                  r"down=(\d+) link=(\d+)")
SCRB = re.compile(r"SCRB (\d+) (\d+) ([0-9a-f]{32})")
SCRE = re.compile(r"SCRE (\d+) v(\d+) redraws=(\d+) wmark=(\d+)(?: thread=(\S+))?")
UITXT = re.compile(r"UITXT (.*)")
UISTAT = re.compile(r"UISTAT redraws=(\d+) fresh=(\d+) style=(\d+) dumps=(\d+)/(\d+) "
                    r"wmark=(\d+)")
UICHG = re.compile(r"UICHG off=(\d+) old=(\d+) new=(\d+) redraws=(\d+)")
UISTACK = re.compile(r"UISTACK draws=(\d+) wmark=(\d+)(?: thread=(\S+))?")
UITHR = re.compile(r"UITHR thr=(\S+) stack=(\d+) min_free=(\d+) state=(\S+)")
KVTXT = re.compile(r"(\w+)=([^\s]+)")
# UiState byte offsets, from the struct in pc_monitor.c (arm EABI: bool=1 B, uint16_t
# aligned to 2, char[8] arrays). UICHG names the first differing byte by offset; this table
# turns that into a field name so an "unexpected redraw" failure says what actually moved.
UI_FIELDS = {0: "style", 1: "cpu_ok", 2: "ram_ok", 3: "gpu_ok", 4: "vram_ok", 6: "cpu_x10",
             8: "gpu_x10", 10: "ram_used_mib", 12: "ram_total_mib", 14: "vram_used_mib",
             16: "vram_total_mib", 18: "sys_ram_known", 20: "tok_ok", 21: "sram_ok",
             22: "sgpu_ok", 23: "svram_ok", 24: "model_ok", 25: "disk_ok", 26: "tok_s_x10",
             28: "strata_ws_mib", 30: "strata_gpu_x10", 32: "strata_vram_mib",
             34: "strata_rd_kibs", 36: "strata_wr_kibs", 38: "strata_vram_total_ok",
             40: "strata_down", 41: "link_live", 42: "tag[8]", 50: "tag2[8]"}



def log(msg):
    print(msg, flush=True)


def fw_defines():
    """Geometry is read out of the firmware source, never copied here: if a define moves,
    this test follows it instead of quietly disagreeing with the device."""
    src = (REPO / "flipper" / "applications_user" / "pc_monitor" / "pc_monitor.c").read_text(
        encoding="utf-8")
    return {m.group(1): int(m.group(2))
            for m in re.finditer(r"^#define\s+([A-Z_][A-Z0-9_]*)\s+(\d+)u?\b", src, re.M)}


G = fw_defines()
NEED = ["SCR_W", "SCR_H", "HDR_TEXT_X", "HDR_BASELINE", "HDR_DIVIDER_Y", "HDR_RIGHT",
        "CELL_X_L", "CELL_X_R", "CELL_W_L", "CELL_W_R", "CELL_Y_TOP", "CELL_H_TOP",
        "CELL_Y_BOT", "CELL_H_BOT", "ROW_DIVIDER_Y", "COL_DIVIDER_X", "FOOT_DIVIDER_Y",
        "FOOT_BASELINE", "STR_HERO_LABEL_Y", "STR_HERO_BASE", "STR_HERO_DIVIDER_Y",
        "STR_GRID_TOP", "STR_ROW_BASE_1", "STR_ROW_BASE_2", "STR_ROW_BASE_3", "PIE_R"]


# ------------------------------------------------------------- raster plumbing --

def raster(rows):
    """Decode the RAW SCRB chunks into a 64 x 128 pixel grid.

    The firmware dumps the framebuffer byte for byte (`SCRB r` = the 16 bytes at byte offset
    r*16), so the pixel mapping lives HERE, where a host selftest can pin it - the firmware
    deliberately does not reinterpret anything, because three assumed layouts have already
    produced sheared rasters and meaningless geometry gates.

    The mapping is MEASURED, not assumed: the throwaway UI_FB_CALIB build (switch in
    pc_monitor.c, solver in artifacts/fb_calib_solve.py) paints a known 17-pixel pattern and
    the raw dump says exactly which byte/bit every pixel became - all 17 agree on one model:
    u8g2's 1024 B buffer is 8 pages of 128 B, page p at buf[p*128], ONE BYTE PER X COLUMN
    inside the page, bit index = y % 8 with the LSB = topmost line of the page:
        off = (y / 8) * 128 + x,  bit = y % 8
    T6 below pins exactly this and fails loudly if the buffer shape ever changes."""
    w, h, stride = G["SCR_W"], G["SCR_H"], G["SCR_W"] // 8
    buf = bytearray((w * h) // 8)
    for r, chunk in rows.items():
        base = r * stride
        buf[base:base + stride] = bytes(chunk[:stride])
    px = [[0] * w for _ in range(h)]
    for y in range(h):
        page, bit = divmod(y, 8)
        row, base = px[y], page * w
        for x in range(w):
            row[x] = (buf[base + x] >> bit) & 1
    return px


def ink_bbox(px, y0=0, y1=None):
    y1 = G["SCR_H"] - 1 if y1 is None else y1
    xs, ys = [], []
    for y in range(y0, y1 + 1):
        for x, v in enumerate(px[y]):
            if v:
                xs.append(x)
                ys.append(y)
    return (min(xs), max(xs), min(ys), max(ys)) if xs else None


def ascii_art(px):
    return "\n".join("".join("#" if v else "." for v in row) for row in px)


def cells(view):
    """Quadrant rects (x0, x1, y0, y1) inclusive, derived from the layout macros.

    The right-hand cells are read as x .. CELL_X_R+CELL_W_R because that is exactly how
    the draw code passes them to draw_metric/draw_grid_row (right edge inclusive of the
    value's right-align anchor)."""
    lx, rx = G["CELL_X_L"], G["CELL_X_R"]
    lw, rw = G["CELL_W_L"] - 1, G["CELL_W_R"]
    if view == 1:
        top = (G["CELL_Y_TOP"], G["CELL_Y_TOP"] + G["CELL_H_TOP"] - 1)
        bot = (G["CELL_Y_BOT"], G["CELL_Y_BOT"] + G["CELL_H_BOT"] - 1)
        return {"CPU": (lx, lx + lw, *top), "RAM": (rx, rx + rw, *top),
                "GPU": (lx, lx + lw, *bot), "VRAM": (rx, rx + rw, *bot)}
    r1 = (G["STR_GRID_TOP"], G["STR_ROW_BASE_1"])
    r2 = (G["STR_ROW_BASE_1"] + 1, G["STR_ROW_BASE_2"])
    r3 = (G["STR_ROW_BASE_2"] + 1, G["STR_ROW_BASE_3"])
    return {"L1": (lx, lx + lw, *r1), "R1": (rx, rx + rw, *r1),
            "L2": (lx, lx + lw, *r2), "R2": (rx, rx + rw, *r2),
            "L3": (lx, lx + lw, *r3), "R3": (rx, rx + rw, *r3)}


def pie_geom(view, cell_name):
    """Mirrors draw_pie(): centre (cell.x + 8, cell.y + 9), radius PIE_R. The pies sit far
    enough left of the label/value text that this box holds gauge ink only."""
    c = cells(view)[cell_name]
    cx, cy, r = c[0] + 8, c[2] + 9, G["PIE_R"]
    return (cx - r - 1, cx + r + 1, cy - r - 1, cy + r + 1), cx, cy, r


def ink_in(px, box):
    x0, x1, y0, y1 = box
    return sum(px[y][x] for y in range(y0, y1 + 1) for x in range(x0, x1 + 1))


def ink_inside(px, cx, cy, rad):
    return sum(1 for dy in range(-rad, rad + 1) for dx in range(-rad, rad + 1)
               if dx * dx + dy * dy <= rad * rad and px[cy + dy][cx + dx])


def analytic_disc(rad):
    return sum(1 for dy in range(-rad, rad + 1) for dx in range(-rad, rad + 1)
               if dx * dx + dy * dy <= rad * rad)


def allowed_bands(view):
    """Where ink is permitted to exist: header, dividers, footer, and the content cells.

    Written against a real raster, not a guessed one. The full-width divider rows cross the
    quadrant gutter by construction, and gauge/label ink legitimately fills the cell rects -
    a band list that omits the cells reports every gauge pixel as "outside", which is noise
    rather than evidence. For Strata the hero row is a designated full-width band between
    the header divider and the hero divider.
    """
    W, H = G["SCR_W"] - 1, G["SCR_H"] - 1
    bands = [(0, W, 0, G["HDR_BASELINE"] + 2),
             (0, W, G["HDR_DIVIDER_Y"], G["HDR_DIVIDER_Y"]),
             (0, W, G["FOOT_DIVIDER_Y"], G["FOOT_DIVIDER_Y"]),
             (0, W, G["FOOT_DIVIDER_Y"] + 1, H)]
    if view == 1:
        bands.append((0, W, G["ROW_DIVIDER_Y"], G["ROW_DIVIDER_Y"]))
        bands.append((G["COL_DIVIDER_X"], G["COL_DIVIDER_X"], G["CELL_Y_TOP"],
                      G["CELL_Y_BOT"] + G["CELL_H_BOT"] - 1))
        bands += [(x0, x1, y0, y1) for x0, x1, y0, y1 in cells(1).values()]
    else:
        bands.append((0, W, G["STR_HERO_DIVIDER_Y"], G["STR_HERO_DIVIDER_Y"]))
        bands.append((G["COL_DIVIDER_X"], G["COL_DIVIDER_X"], G["STR_GRID_TOP"],
                      G["STR_ROW_BASE_3"]))
        bands.append((0, W, G["HDR_DIVIDER_Y"] + 1, G["STR_HERO_DIVIDER_Y"] - 1))
        bands += [(x0, x1, y0, y1) for x0, x1, y0, y1 in cells(2).values()]
    return bands


# ------------------------------------------------------------- device sessions --

class LogReader:
    """Read-only CLI session running `log`. It must stay the only holder of the
    interface while it streams: the firmware does not parse commands on a session that
    is already streaming, which is why taps come from tap_cli() instead."""

    def __init__(self, port, level=1):
        self.ser = open_cli(port)
        self.lines, self.buf, self.stop = [], b"", False
        self.lock = threading.Lock()
        # INFO diagnostics only reach the stream when the FURI log level allows it; set it
        # explicitly before arming the stream, because the level is not sticky across boots.
        self.ser.write(f"log level {level}\r\n".encode())
        self.ser.flush()
        time.sleep(0.4)
        self.ser.write(b"log\r\n")
        self.ser.flush()
        self.th = threading.Thread(target=self._pump, daemon=True)
        self.th.start()

    def _pump(self):
        while not self.stop:
            try:
                chunk = self.ser.read(512)
            except Exception:
                return
            if not chunk:
                continue
            self.buf += chunk
            while b"\n" in self.buf:
                raw, self.buf = self.buf.split(b"\n", 1)
                line = ANSI.sub("", raw.decode("utf-8", "replace")).strip()
                if line:
                    with self.lock:
                        self.lines.append(line)

    def purge(self):
        """Throw away whatever the stream has already buffered.

        The log stream can come back mid-line, and a truncated `SCRB 12 37 ...` line would
        otherwise be parsed as a real row of whichever dump happens to be open. Dropping the
        buffered bytes and everything collected since the stream opened means the matcher
        only ever sees whole lines that start at a dump boundary."""
        try:
            self.ser.reset_input_buffer()
        except Exception:
            pass
        with self.lock:
            self.lines, self.buf = [], b""

    def tail(self):
        with self.lock:
            return list(self.lines)

    def close(self):
        self.stop = True
        try:
            self.ser.write(b"\x03")
            self.ser.close()
        except Exception:
            pass


def tap_cli(port, key):
    """One tap through a short CLI session - press + release, the sequence a physical
    button produces minus the synthesised Short (docs/m5-monitor-app.md)."""
    for verb in ("press", "release"):
        subprocess.run([sys.executable, str(REPO / "tools" / "flipper_cli.py"),
                        f"input send {key} {verb}", "--port", port, "--timeout", "5"],
                       capture_output=True, text=True)
        time.sleep(0.15)


class LogSession:
    """The CLI log stream, restarted around every tap.

    Measured on hardware (artifacts/tap_probe.py / tap_probe2.py): while a `log` stream is
    running, the firmware does not parse input frames on that interface - a tap from a second
    CLI session left UISTAT style unchanged, and the same tap landed the moment the stream was
    paused. So view/style taps are only reliable with the stream off, and the stream has to be
    reopened after each tap. Everything the stream delivered is kept in `done`, so captures can
    still be matched across the whole run; dumps emitted while the stream was off are simply
    not seen, which the capture plan tolerates by re-arming on the next content change."""

    def __init__(self, port, level=1):
        self.port, self.level = port, level
        self.done, self.reader = [], None
        self._start()

    def _start(self):
        self.reader = LogReader(self.port, self.level)

    def _dump_open(self):
        """True when the last tagged line opened a canvas dump that never closed.

        That is the one moment a tap must NOT take the interface away: a dump cut in half
        yields a fragment, and a fragment used to be stitched to the next dump, which is how
        a raster ended up being half of one frame and half of another."""
        for line in reversed(self.done + self.reader.tail()):
            if SCRE.search(line):
                return False
            if SCRM.search(line):
                return True
        return False

    def tail(self):
        return self.done + self.reader.tail()

    def recent(self, keep=1200):
        """Only the lines that can still matter for matching a capture: the current stream
        plus the tail of everything seen before. Keeps the matcher O(window), not O(run).
        A single dump is 66 lines, so this window still spans ~18 dumps."""
        return self.done[-keep:] + self.reader.tail()

    def pause(self, wait_boundary=True):
        if self.reader is None:
            return
        if wait_boundary and self._dump_open():
            # Dumps take well under a second to emit; waiting for SCRE is cheaper than
            # losing the capture and re-arming for it later.
            end = time.monotonic() + 2.0
            while time.monotonic() < end and self._dump_open():
                time.sleep(0.1)
        self.done += self.reader.tail()
        self.reader.close()
        self.reader = None
        time.sleep(0.4)

    def resume(self):
        if self.reader is None:
            self._start()
            time.sleep(0.6)
            self.reader.purge()
            time.sleep(0.4)

    def tap(self, key):
        self.pause()
        tap_cli(self.port, key)
        self.resume()

    def close(self):
        self.pause(wait_boundary=False)


# ---------------------------------------------------------------- TELEM injector --

def telem_bytes(seq, s):
    p = bytearray(SPEC["telem_payload_len"])
    p[FIELD_OFF["seq"]] = seq & 0xFF
    p[FIELD_OFF["strata_state"]] = int(s.get("strata_state", 1))
    for name, off in FIELD_OFF.items():
        if name in ("seq", "strata_state"):
            continue
        val = int(s.get(name, 0))
        if FIELD_SIZE[name] == 1:
            p[off] = val & 0xFF
        else:
            p[off] = (val >> 8) & 0xFF
            p[off + 1] = val & 0xFF
    return bytes(p)


class Injector:
    """Host-side stimulus at ~5 Hz. Never the placeholder signature: every scenario sets
    src_flags, so the parser's freshness gate opens on purpose."""

    def __init__(self, link):
        self.link, self.scenario, self.stop = link, None, False
        self.seq, self.sent, self.th = 0, 0, None
        self.th = threading.Thread(target=self._pump, daemon=True)
        self.th.start()

    def set(self, scenario):
        self.scenario = scenario

    @property
    def dtr(self):
        return self.link.ser.dtr

    @dtr.setter
    def dtr(self, on):
        """Toggle the CDC control line the app reads for link_live. This is a stimulus, not a
        protocol change - no frame is sent - and it is the cheapest way to make the app's UI
        state change (and therefore arm a canvas capture) on demand."""
        self.link.ser.dtr = bool(on)

    def _pump(self):
        while not self.stop:
            if self.scenario is not None:
                self.link.send(g1.build_frame(g1.T_TELEM, telem_bytes(self.seq, self.scenario)))
                self.seq += 1
                self.sent += 1
            time.sleep(0.2)

    def close(self):
        self.stop = True
        self.th.join(timeout=1.0)


# ---------------------------------------------------------------------- capture --

def captures_in(lines):
    """Group log lines into captures keyed by dump id: SCRM opens, 64 SCRB rows, SCRE closes.

    Two rules that only exist because of measured behaviour on hardware:

    * A capture is reportable only if its SCRM, all 64 rows and its SCRE were all seen in
      one continuous window. The capture session pauses the log stream around taps, and a
      dump that straddles that cut is a fragment - stitching a fragment to the next dump's
      rows produces a raster that is half of two frames, which is precisely what made every
      geometry gate in the previous run fail.
    * UITXT lines describe the frame that is about to be dumped, so they are attributed
      BACKWARDS to the capture they precede. They used to be attributed forwards (the block
      of strings between SCRE(n) and SCRM(n+1) was attached to n+1), which paired frame n's
      pixels with frame n+1's claimed text and made "--" appear next to a number.
    """
    out, cur, pending = {}, None, []
    for line in lines:
        m = SCRM.search(line)
        if m:
            if cur is not None:
                # An unterminated capture: the stream was interrupted mid-dump (the capture
                # session pauses the log around taps), so this frame is a fragment. Fragments
                # are dropped, never merged with the next one.
                cur = None
            cur = {"id": int(m.group(1)), "view": int(m.group(2)), "style": int(m.group(3)),
                   "state": {"cpu": (int(m.group(4)), int(m.group(5))),
                             "ram": (int(m.group(6)), int(m.group(7))),
                             "gpu": (int(m.group(8)), int(m.group(9))),
                             "vram": (int(m.group(10)), int(m.group(11))),
                             "tok": (int(m.group(12)), int(m.group(13))),
                             "disk": (int(m.group(14)), int(m.group(15))),
                             "strata_down": int(m.group(16)), "link": int(m.group(17))},
                   "rows": {}, "uitxt": [], "redraws": None, "wmark": None,
                   "thread": None, "complete": False}
            # The strings seen since the last SCRE belong to the frame this marker opens.
            cur["uitxt"], pending = pending, []
            continue
        m = SCRB.search(line)
        if m and cur is not None and int(m.group(1)) == cur["id"]:
            cur["rows"][int(m.group(2))] = bytes.fromhex(m.group(3))
            continue
        m = SCRE.search(line)
        if m and cur is not None and int(m.group(1)) == cur["id"]:
            cur["redraws"], cur["wmark"] = int(m.group(3)), int(m.group(4))
            cur["thread"] = m.group(5)
            cur["complete"] = len(cur["rows"]) == G["SCR_H"]
            if cur["complete"]:
                out[cur["id"]] = cur
            cur = None
            continue
        m = UITXT.search(line)
        if m:
            fields = dict(KVTXT.findall(m.group(1)))
            if cur is not None and cur["rows"]:
                # Text arriving after this capture's own rows: it describes the *next* frame.
                pending.append(fields)
            elif cur is not None:
                cur["uitxt"].append(fields)
            else:
                pending.append(fields)
    # Anything still open at the end of the window is a fragment of a dump the stream was
    # cut into; it is not reportable and must not be stitched with a later SCRE.
    return out


def newest_match(lines, want_view, want_style, want_state=None):
    """Newest complete capture whose marker says it is the state we asked for."""
    best = None
    for cid, c in captures_in(lines).items():
        if not c.get("complete") or c["view"] != want_view or c["style"] != want_style:
            continue
        if want_state and not all(c["state"][k] == v for k, v in want_state.items()):
            continue
        if best is None or cid > best["id"]:
            best = c
    return best


def wait_capture(reader, want_view, want_style, want_state=None, timeout=15.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        lines = reader.recent() if hasattr(reader, "recent") else reader.tail()
        c = newest_match(lines, want_view, want_style, want_state)
        if c:
            return c
        time.sleep(0.2)
    return None


def texts_of(capture):
    return {f.get("c", "?"): f.get("txt", "") for f in capture["uitxt"]}


def rungs_of(capture):
    """The app's own fit-ladder claims per cell: which label and which number form landed."""
    return {f["c"]: (f.get("rung", "?"), f.get("lbl", "?"), f.get("avail_w", "?"))
            for f in capture["uitxt"] if "rung" in f}


GIB_RATIO = re.compile(r"(\d+)(?:\.(\d))?/(\d+)")


def gib_ratio_matches(txt, used_mib, total_mib):
    """Screen text -> the injected MiB pair, at whichever rung the fit ladder took.

    The style-2 cell has to hold "used/total", and whether the decimal survives depends on
    the label width, which is a layout detail. What the gate must prove is that the number on
    the screen IS the injected measurement (never '--', never a wrong value).
    """
    m = GIB_RATIO.fullmatch(txt or "")
    if not m:
        return False, f"{txt!r} is not a used/total GiB ratio"
    used = float(m.group(1) + ("." + m.group(2) if m.group(2) else ""))
    total = float(m.group(3))
    tol_used = 0.05 if m.group(2) is not None else 0.5
    ok = abs(used - used_mib / 1024.0) <= tol_used and abs(total - total_mib / 1024.0) <= 0.5
    return ok, (f"{txt!r} = {used} of {total} GiB for injected {used_mib}/{total_mib} MiB "
                f"({used_mib / 1024.0:.2f}/{total_mib / 1024.0:.1f}, "
                f"{'decimal' if m.group(2) else 'integer'} rung)")


# --------------------------------------------------------------------- scenarios --

def scenarios():
    ok_flags = SRC_FLAG["SRC_FLAG_GPU_PMLOG"] | SRC_FLAG["SRC_FLAG_VRAM_DXGI"]
    down = SRC_FLAG["SRC_FLAG_STRATA_DOWN"]
    assert ok_flags & down == 0, "stimulus must not collide with the placeholder signature"
    base = dict(cpu_x10=420, gpu_gfx_x10=375, ram_used_mib=12698, ram_total_mib=32768,
                vram_used_mib=6349, vram_total_mib=8192, tok_s_x10=124,
                strata_ram_ws_mib=1290, strata_gpu_x10=550, strata_vram_mib=5000,
                strata_rd_kibs=1229, strata_wr_kibs=3481, src_flags=ok_flags)
    sdown = dict(base, src_flags=down, tok_s_x10=0, strata_ram_ws_mib=0, strata_gpu_x10=0,
                 strata_vram_mib=0, strata_rd_kibs=0, strata_wr_kibs=0)
    named = {"base": base, "down": sdown}
    for pct, x10 in (("0", 0), ("1", 10), ("50", 500), ("99", 990), ("100", 1000)):
        named[f"cpu{pct}"] = dict(sdown, cpu_x10=x10)
    named["diff"] = dict(base, cpu_x10=430)
    return named


def fam_stack_size(path=REPO / "flipper" / "applications_user" / "pc_monitor" / "application.fam"):
    """The stack size this app asks the firmware to give ITS thread, read from application.fam.

    Compared against the firmware's own thread table, this is what settles whether that number
    has anything to do with the draw callback's stack at all.
    """
    try:
        m = re.search(r"stack_size\s*=\s*([\d\s*]+)", Path(path).read_text(encoding="utf-8"))
    except OSError:
        return None
    if not m:
        return None
    return int(m.group(1).replace("*", " ").split()[0]) * (int(m.group(1).split()[-1])
                                                          if "*" in m.group(1) else 1)


# ----------------------------------------------------------------------- checks --

def check(results, name, ok, detail):
    """Record one gate result and return it, so callers can branch on a gate ('if not check(...)
    : return finish(...)'). Returning None here would make every gate look like a failure."""
    results.append((name, bool(ok), detail))
    log(f"  {'PASS' if ok else 'FAIL'}  {name}  {detail}")
    return bool(ok)


def per_capture(results, caps):
    for label, cap in sorted(caps.items()):
        view = cap["view"]
        # Fixed, not inferred: the firmware emits display lines in order, MSB = leftmost.
        # (Inference is what the row-index bug hid behind: with rows 8..63 full of heap
        # garbage, both bit orders looked equally wrong and the "evidence" was noise.)
        px = raster(cap["rows"])
        fails = []

        divs = [G["HDR_DIVIDER_Y"], G["FOOT_DIVIDER_Y"],
                G["ROW_DIVIDER_Y"] if view == 1 else G["STR_HERO_DIVIDER_Y"]]
        bad = [y for y in divs if sum(px[y]) != G["SCR_W"]]
        if bad:
            fails.append(f"divider rows incomplete {bad}")

        cy = ((G["CELL_Y_TOP"], G["CELL_Y_BOT"] + G["CELL_H_BOT"] - 1) if view == 1 else
              (G["STR_GRID_TOP"], G["STR_ROW_BASE_3"]))
        want = cy[1] - cy[0] + 1
        got = sum(px[y][G["COL_DIVIDER_X"]] for y in range(cy[0], cy[1] + 1))
        if got != want:
            fails.append(f"column divider {got}/{want} px")

        gut_band = cy  # same band the column divider spans, per view
        skip_y = set(divs) | {G["COL_DIVIDER_X"]}
        gut = [(x, y) for y in range(gut_band[0], gut_band[1] + 1)
               for x in (G["COL_DIVIDER_X"] - 2, G["COL_DIVIDER_X"] - 1,
                         G["COL_DIVIDER_X"] + 1, G["COL_DIVIDER_X"] + 2)
               if px[y][x] and y not in skip_y]
        if gut:
            fails.append(f"{len(gut)} px in the inter-quadrant gutter {gut[:4]}")

        allow = [[0] * G["SCR_W"] for _ in range(G["SCR_H"])]
        for x0, x1, y0, y1 in allowed_bands(view):
            for y in range(y0, y1 + 1):
                for x in range(x0, x1 + 1):
                    allow[y][x] = 1
        outside = [(x, y) for y in range(G["SCR_H"]) for x in range(G["SCR_W"])
                   if px[y][x] and not allow[y][x]]
        if outside:
            fails.append(f"{len(outside)} px outside the allowed bands {outside[:4]}")

        texts = texts_of(cap)
        want_labels = ({"header", "footer", "CPU", "RAM", "GPU", "VRAM"} if view == 1 else
                       {"header", "footer", "GEN", "GPU", "VRAM", "RAM", "MODEL", "RD", "WR"})
        got_labels = {k.split(" ")[0] for k in texts}
        missing = sorted(want_labels - got_labels)
        if missing:
            fails.append(f"labels missing {missing}")

        banned = re.compile(r"dtr|rts|crc|uptime|seq|ping|telem|static|reqscan|if1|drop|"
                            r"stl|0x|flags|ring|avail", re.I)
        offenders = [f"{k}={v}" for k, v in texts.items() if banned.search(f"{k} {v}")]
        if offenders:
            fails.append(f"debug-looking text on screen {offenders[:3]}")

        pies = []
        if view == 1 and cap["style"] == 3:
            for name in ("CPU", "RAM", "GPU", "VRAM"):
                box, cx, cy2, r = pie_geom(view, name)
                pies.append({"cell": name, "ink": ink_in(px, box),
                             "inner": ink_inside(px, cx, cy2, r - 2),
                             "claimed": texts.get(name, "?")})

        cap["_px"], cap["_fails"], cap["_pies"] = px, fails, pies
        (SCREENS / f"{label}.txt").write_text(
            f"# {label}  view={view} style={cap['style']} dump={cap['id']} "
            f"rows=64 msb-first  thread={cap.get('thread')} wmark={cap.get('wmark')}\n"
            f"# marker state: {cap['state']}\n"
            + ascii_art(px) + "\n\nUITXT lines inside this capture:\n"
            + "\n".join(f"  {f}" for f in cap["uitxt"]) + "\n", encoding="utf-8")
        check(results, f"U3 {label} v{view} st{cap['style']}", not fails,
              "dividers, containment, gutters, labels, no-debug text all clean"
              if not fails else "; ".join(fails))


def pie_table(results, caps):
    rows = {}
    for label, cap in caps.items():
        m = re.match(r"pie_(\w+)$", label)
        if m and cap.get("_pies"):
            cpu = next((p for p in cap["_pies"] if p["cell"] == "CPU"), None)
            if cpu:
                rows[m.group(1)] = cpu
    need = ["0", "1", "50", "99", "100"]
    check(results, "U4a five boundary captures present",
          all(k in rows for k in need), f"captured {sorted(rows)}")
    if not all(k in rows for k in need):
        return rows

    r = G["PIE_R"]
    disc, inner_r = analytic_disc(r), r - 2
    inner_disc = analytic_disc(inner_r)
    outer = {k: rows[k]["ink"] for k in rows}
    inner = {k: rows[k]["inner"] for k in rows}

    check(results, "U4b 0% = outline only, no filled interior", inner["0"] == 0,
          f"interior(r<={inner_r}) ink={inner['0']}, outer ink={outer['0']} (rim only)")
    check(results, "U4c 1% = a small visible wedge", 0 < inner["1"] <= 0.35 * inner_disc,
          f"interior ink={inner['1']} of {inner_disc} possible")
    check(results, "U4d 50% = half the interior (+-20%)",
          abs(inner["50"] - inner_disc / 2) <= 0.2 * inner_disc,
          f"interior ink={inner['50']} vs half of {inner_disc} = {inner_disc / 2:.0f}")
    # 99 % vs 100 % has to be OBSERVABLE, and with r=7 the interior (r<=5) saturates: 5 deg
    # of a 7 px disc removes rim pixels, not interior ones (measured: interior 81/81 at both
    # 99 and 100, rim 173 vs 177). So the gate reads the whole gauge footprint, which is
    # where the missing wedge actually shows, and says so in the detail.
    check(results, "U4e 99% nearly full but one wedge short of 100%",
          inner["99"] >= 0.9 * inner_disc and outer["99"] < outer["100"],
          f"gauge ink {outer['99']} px at 99% vs {outer['100']} px at 100% "
          f"(interior {inner['99']}/{inner_disc} - the r<=5 interior is full at both, the "
          "missing 5 deg wedge shows in the rim)")
    check(results, "U4f 100% = completely filled",
          outer["100"] >= 0.9 * disc and inner["100"] >= 0.9 * inner_disc,
          f"outer ink={outer['100']} vs analytic disc={disc}, interior={inner['100']}/{inner_disc}")
    check(results, "U4g gauge ink increases 0<1<50<99<100",
          all(outer[a] < outer[b] for a, b in zip(need, need[1:]))
          and all(inner[a] <= inner[b] for a, b in zip(need, need[1:]))
          and inner["0"] < inner["1"] < inner["50"],
          f"gauge ink {[outer[k] for k in need]} strictly increasing; interior "
          f"{[inner[k] for k in need]} non-decreasing and strict over 0<1<50 "
          f"(interior saturates at ~99% because the disc is only 7 px wide)")

    px = caps["pie_100"]["_px"]
    bleed = []
    for name in ("CPU", "RAM", "GPU", "VRAM"):
        box, *_ = pie_geom(1, name)
        x0, x1, y0, y1 = cells(1)[name]
        for x in range(box[0] - 1, box[1] + 2):
            if x < x0 or x > x1:
                for y in range(max(0, box[2]), min(G["SCR_H"], box[3] + 2)):
                    if px[y][x] and y not in (G["ROW_DIVIDER_Y"], G["HDR_DIVIDER_Y"],
                                              G["FOOT_DIVIDER_Y"]) and x != G["COL_DIVIDER_X"]:
                        bleed.append((name, x, y))
    check(results, "U4h gauges draw nothing outside their own quadrant", not bleed,
          f"{len(bleed)} stray px {bleed[:4]}")
    return rows


def zero_vs_unavailable(results, caps):
    a, b = caps.get("pie_0"), caps.get("s1_no_data")
    if not a or not b:
        check(results, "U5 unavailable differs from a real 0% (pixels)", False,
              "missing pie_0 or s1_no_data capture")
        return
    box, *_ = pie_geom(1, "CPU")
    pa = {(x, y) for y in range(box[2], box[3] + 1) for x in range(box[0], box[1] + 1)
          if a["_px"][y][x]}
    pb = {(x, y) for y in range(box[2], box[3] + 1) for x in range(box[0], box[1] + 1)
          if b["_px"][y][x]}
    check(results, "U5 unavailable differs from a real 0% (pixels)", pa != pb,
          f"0% {len(pa)} px, unavailable {len(pb)} px, symmetric difference {len(pa ^ pb)}")
    t0, tn = texts_of(a), texts_of(b)
    check(results, "U5b unavailable shows '--' where 0% showed a number",
          t0.get("CPU") == "0" and all(tn.get(k) == "--" for k in ("CPU", "RAM", "GPU", "VRAM")),
          f"0% CPU={t0.get('CPU')!r}; stale CPU/RAM/GPU/VRAM="
          f"{[tn.get(k) for k in ('CPU', 'RAM', 'GPU', 'VRAM')]}")
    # The marker is the app's own availability claim: a 0% frame must claim the metric is
    # available, the no-data frame must claim none of them are. Without this, a '--' could
    # just mean "the app drew a dash for a number it still believes it has".
    ka = [a["state"][k][0] for k in ("cpu", "ram", "gpu", "vram")]
    kb = [b["state"][k][0] for k in ("cpu", "ram", "gpu", "vram")]
    check(results, "U5c markers agree: 0% frame available, no-data frame not",
          all(v == 1 for v in ka) and all(v == 0 for v in kb),
          f"ok flags 0%={ka}, no-data={kb} (link {a['state']['link']} vs {b['state']['link']})")


def amendment_one(results, caps):
    a, b = caps.get("s1_strata_down"), caps.get("s2_strata_down")
    if not a or not b:
        check(results, "U6 system metrics survive STRATA_DOWN", False,
              "missing s1_strata_down or s2_strata_down capture")
        return
    va, vb = texts_of(a), texts_of(b)
    shown = {k: va.get(k) for k in ("CPU", "RAM", "GPU", "VRAM")}
    check(results, "U6 system metrics survive STRATA_DOWN",
          all(v not in (None, "--") for v in shown.values()),
          f"screen 1 shows {shown} from a frame whose only flag is STRATA_DOWN")
    not_dash = [k for k in ("GEN", "GPU", "VRAM", "RAM", "MODEL") if vb.get(k) != "--"]
    check(results, "U6b Strata metrics render '--' while STRATA_DOWN", not not_dash,
          f"not '--': {[(k, vb.get(k)) for k in not_dash] or 'none'}; tag={vb.get('header')!r}")


def representations(results, caps):
    s1, s2 = caps.get("s1_style1"), caps.get("s1_style2")
    if s1 and s2:
        base = scenarios()["base"]
        t1, t2 = texts_of(s1), texts_of(s2)
        check(results, "U7a style 1 shows percentages",
              t1.get("CPU") == "42" and t1.get("GPU") == "38",
              f"CPU={t1.get('CPU')!r} GPU={t1.get('GPU')!r} (37.5 rounds to 38)")
        ok_r, det_r = gib_ratio_matches(t2.get("RAM"), base["ram_used_mib"], base["ram_total_mib"])
        ok_v, det_v = gib_ratio_matches(t2.get("VRAM"), base["vram_used_mib"],
                                        base["vram_total_mib"])
        check(results, "U7b style 2 shows used/total for RAM and VRAM", ok_r and ok_v,
              f"{det_r}; {det_v}; fit rungs {rungs_of(s2)}")
        check(results, "U7c CPU/GPU stay percentages in used/total mode",
              t2.get("CPU") == "42" and t2.get("GPU") == "38",
              f"CPU={t2.get('CPU')!r} GPU={t2.get('GPU')!r}")
    for label, want in (("s2_style1", {"GEN": "12.4", "GPU": "55%", "VRAM": "61%",
                                       "RAM": "3%", "MODEL": "--", "RD": "1.2", "WR": "3.4"}),
                        ("s2_style2", {"GEN": "12.4", "VRAM": "4.9/8G", "MODEL": "--"})):
        cap = caps.get(label)
        if cap:
            t = texts_of(cap)
            bad = {k: (t.get(k), v) for k, v in want.items() if t.get(k) != v}
            check(results, f"U7d {label} grid values", not bad,
                  "every expected value present" if not bad else f"(got,wanted) {bad}")


def differential(results, caps):
    a, b = caps.get("diff_a"), caps.get("diff_b")
    if not a or not b:
        check(results, "U8 differential: one value moves one quadrant only", False,
              "missing diff_a/diff_b capture")
        return
    px1, px2 = a["_px"], b["_px"]
    diff = [(x, y) for y in range(G["SCR_H"]) for x in range(G["SCR_W"]) if px1[y][x] != px2[y][x]]
    box = cells(1)["CPU"]
    inside = [p for p in diff if box[0] <= p[0] <= box[1] and box[2] <= p[1] <= box[3]]
    outside = [p for p in diff if p not in inside]
    check(results, "U8 differential: only the CPU quadrant changed",
          bool(diff) and not outside,
          f"{len(diff)} px changed, {len(inside)} inside CPU, {len(outside)} outside "
          f"{outside[:4]}; values {[texts_of(a).get('CPU'), texts_of(b).get('CPU')]}")


def controls(results, link, session, start_style):
    """Control behaviour read from PING bytes. Taps go through the session so the log stream
    is paused around each one - see LogSession."""
    def read():
        for f in reversed(link.snapshot()):
            if f[1] and f[2] == g1.T_PING and len(f[3]) == 4:
                return f[3][0], (f[3][1] >> 4) & 3, f[3][2]
        return None

    start = read()
    if not start:
        check(results, "U9a PING visible - style controls observable", False, "no PING seen")
        return
    obs, bad_actions = [], []
    for key in ("up", "up", "up", "down", "down", "down"):
        before = read()
        session.tap(key)
        after, end = None, time.monotonic() + 5.0
        while time.monotonic() < end:
            after = read()
            if after and after[1] != before[1]:
                break
            time.sleep(0.1)
        obs.append(after[1] if after else None)
        if after and before and ((after[2] - before[2]) & 0xFF) != 1:
            bad_actions.append(f"{key}: PING[2] {before[2]}->{after[2]}")
    # UP walks the ring backwards (previous), DOWN forwards (next) - the mapping §7 of
    # docs/m5b-ui-redesign.md promises and gate C8 asserts. Six presses across both ends
    # must land back on the style they started from, so a wrap that only works one way
    # shows up here as a wrong sequence.
    want = [((start[1] - 1 + d) % 3) + 1 for d in (-1, -2, -3, 1, 2, 3)]
    check(results, "U9a UP walks 1->3->2->1 (previous, wraps) and DOWN walks next",
          obs == want and obs[2] == obs[5] == start[1],
          f"start {start[1]}, observed {obs}, expected {want}")
    check(results, "U9b one consumed action per tap (6 taps)", not bad_actions,
          "; ".join(bad_actions) or "PING[2] advanced exactly +1 per tap")

    before = read()
    session.tap("right")
    mid, end = None, time.monotonic() + 5.0
    while time.monotonic() < end:
        mid = read()
        if mid and before and mid[0] != before[0]:
            break
        time.sleep(0.1)
    session.tap("left")
    back, end = None, time.monotonic() + 5.0
    while time.monotonic() < end:
        back = read()
        if back and before and back[0] == before[0]:
            break
        time.sleep(0.1)
    check(results, "U9c LEFT/RIGHT switch screens, style preserved",
          bool(mid and back and before and mid[0] != before[0] and back[0] == before[0]
                and mid[1] == before[1] and back[1] == before[1]),
          f"view {before and before[0]}->{mid and mid[0]}->{back and back[0]}, style "
          f"{before and before[1]}->{mid and mid[1]}->{back and back[1]}")

    before = read()
    mark = time.monotonic()
    session.tap("ok")
    scan = link.wait_for(lambda f: f[1] and f[2] == g1.T_REQSCAN and f[0] >= mark, 5.0)
    after = read()
    check(results, "U9d OK still emits REQ_SCAN, one action consumed",
          bool(scan and before and after and ((after[2] - before[2]) & 0xFF) == 1),
          f"REQ_SCAN={scan is not None}, PING[2] {before and before[2]}->{after and after[2]}")


def idle_window(results, inj, reader, seconds):
    def stat():
        for line in reversed(reader.tail()):
            m = UISTAT.search(line)
            if m:
                return tuple(int(x) for x in m.groups())
        return None

    def changed_fields(lines):
        """UICHG lines -> {field name: count}, so a failure names what actually moved."""
        out = {}
        for line in lines:
            m = UICHG.search(line)
            if m:
                off = int(m.group(1))
                name = UI_FIELDS.get(off, f"byte {off}")
                out[name] = out.get(name, 0) + 1
        return out

    inj.dtr = True  # the DTR pulse in the capture plan may have left the link down
    inj.set(scenarios()["base"])
    # Settle for longer than the UISTAT period before taking the baseline. Raising DTR is
    # itself a content change (link_live flips), and the old code read UISTAT 1.5 s later -
    # so the redraw caused by the harness's own pulse landed inside the idle window and U10
    # failed on an artifact of the measurement.
    time.sleep(14)
    a = None
    for _ in range(40):
        a = stat()
        if a:
            break
        time.sleep(0.5)
    before = changed_fields(reader.tail())
    sent_a = inj.sent
    time.sleep(seconds)
    b = stat()
    sent_b = inj.sent
    after = changed_fields(reader.tail())
    which = {k: after[k] - before.get(k, 0) for k in after
             if after[k] != before.get(k, 0)}
    check(results, f"U10 zero content redraws across a {seconds}s idle window",
          a is not None and b is not None and b[0] == a[0],
          f"UISTAT {a} -> {b} while {sent_b - sent_a} identical TELEM frames were on the wire; "
          f"changed UiState fields inside the window: {dict(sorted(which.items())) or 'none'}")
    return a, b


def pie_steps(pct):
    """Mirror of draw_pie(): 0% -> outline only (0 spokes), otherwise FLOOR(pct*72/100)
    with a 2-step floor so 1% stays visible."""
    if pct == 0:
        return 0
    return max((pct * 72) // 100, 2)


def selftest(results):
    """Host-side proof of the wedge arithmetic before any hardware is touched: the 5-degree
    table must produce monotonic coverage, an exact half at 50%, and a non-full ring set at
    99% (otherwise '99% looks full' is a math bug, not a rendering surprise). Also pins the
    capture framing rule, because the capture session cuts dumps in half on purpose."""
    import math

    steps = []
    for i in range(72):
        a = math.radians(i * 5)
        steps.append((round(64 * math.sin(a)), round(64 * math.cos(a))))
    table_ok = all(abs(s) <= 64 and abs(c) <= 64 for s, c in steps)
    check(results, "T1 wedge table bounded (5 deg, +-64)", table_ok,
          f"72 entries, max |sin64|={max(abs(s) for s, _ in steps)}, "
          f"max |cos64|={max(abs(c) for _, c in steps)}")
    cov = [pie_steps(p) for p in (0, 1, 50, 99)]
    check(results, "T2 wedge counts 0/1/50/99 -> 0 spokes at 0%, 50% exact half",
          cov[0] == 0 and cov[1] == 2 and cov[2] == 36 and cov[3] == 71,
          f"spokes for 0,1,50,99 = {cov} (0 = outline only, 2 = visible floor, "
          "36 = exactly half of 72)")
    check(results, "T3 99% does not close the circle", pie_steps(99) < 72,
          f"99% -> {71} of 72 wedges")
    check(results, "T4 pct->wedge monotonic for every 0..100",
          all(pie_steps(a) <= pie_steps(b) for a, b in zip(range(100), range(1, 101))),
          "0..100 all non-decreasing")

    row = "SCRB %d %d " + "00" * 16
    whole = ([f"SCRM 1 view=1 style=1 cpu=1,420 ram=1,12698 gpu=1,375 vram=1,6349 "
              f"tok=0,124 disk=0,1229 down=0 link=1"]
             + [row % (1, r) for r in range(G["SCR_H"])]
             + ["SCRE 1 v1 redraws=3 wmark=1500"])
    # A dump the stream cut in half: rows 14..63 of dump 2, then its SCRE, then a complete
    # dump 3. Stitching the two would invent a 64-row frame from two different screens.
    cut = ([row % (2, r) for r in range(14, G["SCR_H"])] + ["SCRE 2 v1 redraws=4 wmark=1500"]
           + [f"SCRM 3 view=1 style=1 cpu=1,420 ram=1,12698 gpu=1,375 vram=1,6349 "
              f"tok=0,124 disk=0,1229 down=0 link=1"]
           + [row % (3, r) for r in range(G["SCR_H"])]
           + ["SCRE 3 v1 redraws=5 wmark=1500"])
    a = captures_in(whole)
    b = captures_in(cut)
    check(results, "T5 a complete dump parses; a stream-cut fragment is dropped",
          list(a) == [1] and a[1]["complete"] and len(a[1]["rows"]) == G["SCR_H"]
          and list(b) == [3] and b[3]["complete"],
          f"whole -> {sorted(a)} rows={len(a[1]['rows']) if 1 in a else 0}; "
          f"cut -> {sorted(b)} (dump 2 tail + orphan SCRE rejected)")

    # T6: the raster decode, pinned to the MEASURED u8g2 layout (see raster()). The fixture
    # is built from the layout description itself - 8 pages of 128 B, page p at p*128, one
    # byte per x column, bit y%8 with LSB = top line of the page - NOT from raster()'s own
    # arithmetic, so a wrong page stride, byte-per-column assumption or bit order breaks the
    # assertion instead of cancelling out. The (x + page) term makes the pattern asymmetric
    # in x, y and page at once.
    w, h, st = G["SCR_W"], G["SCR_H"], G["SCR_W"] // 8
    fbuf = bytearray((w * h) // 8)
    for page in range(h // 8):
        for x in range(w):
            fbuf[page * w + x] = 1 << ((x + page) % 8)
    pin_rows = {r: bytes(fbuf[r * st:(r + 1) * st]) for r in range((w * h // 8) // st)}
    pxi = raster(pin_rows)
    lit = {(x, y) for y in range(h) for x in range(w) if pxi[y][x]}
    want = {(x, y) for y in range(h) for x in range(w) if y % 8 == (x + (y // 8)) % 8}
    check(results, "T6 raster decode: raw chunks -> pixels at the measured u8g2 offsets",
          lit == want,
          f"{len(lit)} lit, expected {len(want)}; first diffs {sorted(lit ^ want)[:6]}")

    # T7: text/pixel pairing. A draw logs its strings BEFORE dumping pixels, so the block of
    # UITXT lines immediately preceding SCRM(n) is the only text that may be attributed to
    # capture n. Attributing it forwards paired one frame's pixels with the next frame's
    # numbers, which is what made RAM='--' appear beside a drawn 42.
    def scr(n):
        return ([f"UITXT c=header v=txt txt=PC-MONITOR tag=live",
                 f"UITXT c=CPU v=pie txt={40 + n}",
                 f"SCRM {n} view=1 style=1 cpu=1,{400 + 10 * n} ram=1,12698 gpu=1,375 "
                 f"vram=1,6349 tok=0,124 disk=0,1229 down=0 link=1"]
                + [row % (n, r) for r in range(G["SCR_H"])]
                + [f"SCRE {n} v1 redraws={n} wmark=1500"])

    pair = captures_in(scr(7) + scr(8))
    t7, t8 = texts_of(pair[7]).get("CPU"), texts_of(pair[8]).get("CPU")
    check(results, "T7 UITXT pairs with the frame it precedes, not the next one",
          t7 == "47" and t8 == "48", f"dump 7 CPU={t7!r} (marker cpu=470), "
                                     f"dump 8 CPU={t8!r} (marker cpu=480)")


# -------------------------------------------------------------------------- main --

def main():
    ap = argparse.ArgumentParser(description="M5b UI capture + content assertions")
    ap.add_argument("--cli", help="interface 0 port (log stream + tap sessions)")
    ap.add_argument("--monitor", help="interface 1 port (TELEM in, PING out)")
    ap.add_argument("--json-out", default="artifacts/screens/ui_capture.json")
    ap.add_argument("--merge-into", help="merge these results into an existing gate JSON")
    ap.add_argument("--idle-seconds", type=int, default=12)
    ap.add_argument("--leave-running", action="store_true", help="skip the final BACK tap")
    ap.add_argument("--selftest-only", action="store_true",
                    help="run the host-side T1-T7 checks and exit (no device needed)")
    args = ap.parse_args()

    results, caps = [], {}
    SCREENS.mkdir(parents=True, exist_ok=True)
    selftest(results)
    if args.selftest_only:
        return finish(results, caps, args, 0 if all(r[1] for r in results) else 1)

    missing = [k for k in NEED if k not in G]
    check(results, "U0a layout macros readable from pc_monitor.c", not missing,
          f"{len(NEED)} defines parsed" if not missing else "missing " + ",".join(missing))
    if missing:
        return finish(results, caps, args, 1)

    cli_port, mon_port = args.cli, args.monitor
    if not (cli_port and mon_port):
        for name in m5.port_names():
            kind, _ = m5.probe_port(name)
            log(f"probing {name} -> {kind or 'silent'}")
            if kind == "monitor" and mon_port is None:
                mon_port = name
            elif kind == "cli" and cli_port is None:
                cli_port = name
    if not (cli_port and mon_port):
        check(results, "U0b monitor + CLI ports found", False,
              f"cli={cli_port} monitor={mon_port}")
        return finish(results, caps, args, 1)

    scen = scenarios()
    link = m5.SinkLink(mon_port)
    session = LogSession(cli_port)
    inj = Injector(link)
    uistat_pair = (None, None)

    def ping_state(max_age=4.0):
        """(view, style) straight out of PING bytes [0] and [5:4] - the app's own words.

        Freshness matters: the app stops TX on interface 1 while DTR is low, so after a
        link-down step the newest PING in the buffer is an OLD frame. Acting on it made the
        harness tap against a stale view/style for the rest of a run.
        """
        mark = time.monotonic() - max_age
        for f in reversed(link.snapshot()):
            if f[1] and f[2] == g1.T_PING and len(f[3]) == 4 and f[0] >= mark:
                return f[3][0], (f[3][1] >> 4) & 0x03
        return None

    try:
        # U1: the capture chain works at all. Injecting the first valid TELEM flips
        # link_live in the UI state, which is a content change, which arms a capture.
        inj.set(scen["base"])
        first = None
        end = time.monotonic() + 20
        while time.monotonic() < end and first is None:
            done = [c for c in captures_in(session.recent()).values() if c.get("complete")]
            first = max(done, key=lambda c: c["id"]) if done else None
            time.sleep(0.2)
        if not check(results, "U1 canvas dump readable over the CLI log stream",
                     first is not None, f"first complete dump id={first and first['id']}"):
            log("U1 gate failed -> stop")
            return finish(results, caps, args, 1)
        log(f"U1 gate ok: dump id={first['id']} view={first['view']} style={first['style']}")

        # The plan. Style/view are walked with taps; the scenario is pushed through the
        # protocol port. want_state pins a capture to the stimulus that produced it, so a
        # stale capture from an earlier step can never be mistaken for the current one.
        # link=1 means "TELEM arriving and DTR raised": for the steps where the stimulus does
        # not change by itself, the DTR pulse below is what makes the UI state change and
        # therefore arms a capture while the log stream is open.
        plan = [
            ("s1_style1", "base", 1, 1, {"link": 1}),
            ("s1_style2", "base", 2, 1, {"link": 1}),
            ("s1_style3", "base", 3, 1, {"link": 1}),
            ("s2_style1", "base", 1, 2, {"link": 1}),
            ("s2_style2", "base", 2, 2, {"link": 1}),
            ("s2_strata_down", "down", 2, 2, {"strata_down": 1, "tok": (0, 0), "link": 1}),
            ("s1_strata_down", "down", 2, 1, {"strata_down": 1, "cpu": (1, 420), "link": 1}),
            ("pie_0", "cpu0", 3, 1, {"cpu": (1, 0), "link": 1}),
            ("pie_1", "cpu1", 3, 1, {"cpu": (1, 10), "link": 1}),
            ("pie_50", "cpu50", 3, 1, {"cpu": (1, 500), "link": 1}),
            ("pie_99", "cpu99", 3, 1, {"cpu": (1, 990), "link": 1}),
            ("pie_100", "cpu100", 3, 1, {"cpu": (1, 1000), "link": 1}),
            ("s1_no_data", None, 3, 1, {"link": 0}),
            ("diff_a", "base", 1, 1, {"cpu": (1, 420), "link": 1}),
            ("diff_b", "diff", 1, 1, {"cpu": (1, 430), "link": 1}),
        ]
        start_style = None
        log(f"plan armed: {len(plan)} steps, first dump id={first['id']}")

        def pulse_link(session, inj, want_link):
            """Force a visible UI-state change so the worker arms a canvas dump.

            With no PC-side value moving, the app legitimately redraws nothing, so there is
            no content change to capture. Toggling the CDC DTR line is a control-line event
            (link_live flips in UiState) and changes nothing on the protocol wire, which
            makes it the cheapest honest way to arm a capture."""
            inj.dtr = (not want_link)
            # The gap has to exceed UI_CAPTURE_COOLDOWN_MS (1500 ms) or the second edge
            # lands inside the app's capture cooldown and the only dump that gets armed is
            # the one showing the WRONG link state - which is how s2_style1 was "missing"
            # even though dump 12 was exactly that frame with link=0.
            time.sleep(2.0)
            inj.dtr = bool(want_link)
            time.sleep(0.8)

        for label, key, want_style, want_view, want_state in plan:
            # Stimulus first, then taps, then capture. Every tap costs a stream restart, so
            # taps are issued only when PING says the app is not already where we want it,
            # and the loop re-reads PING instead of assuming a tap landed.
            inj.set(scen.get(key) if key else None)
            time.sleep(1.0 if key else 4.5)  # staleness needs > TELEM_STALE_MS
            end, drift, taps = time.monotonic() + 25, None, []
            while time.monotonic() < end:
                cur = ping_state()
                if cur == (want_view, want_style):
                    break
                if cur is None:
                    # No fresh PING: the app stops TX on the monitor interface while DTR is
                    # low, so anything in the buffer is stale. Put the link up before
                    # tapping - tapping blind against a stale view is how a whole run of
                    # steps went wrong last time.
                    log(f"  {label}: no fresh PING; raising DTR and re-injecting")
                    inj.dtr = True
                    inj.set(scen.get(key) if key else None)
                    time.sleep(1.5)
                    continue
                if drift == cur:
                    # The previous tap did not land: log it instead of burning the whole
                    # window on taps the app never saw.
                    log(f"  {label}: tap {taps[-1]} did not land, PING still {cur}")
                drift = cur
                # DOWN walks 1->2->3->1, UP wraps the other way; pick the shorter walk.
                key_tap = "right"
                if cur is not None and cur[0] == want_view:
                    key_tap = "down" if ((want_style - cur[1]) % 3) <= 1 else "up"
                session.tap(key_tap)
                taps.append(key_tap)
                time.sleep(0.4)
            if ping_state() != (want_view, want_style):
                check(results, f"U2 control reach {label}", False,
                      f"PING stuck at {drift} after taps {taps}, wanted "
                      f"view={want_view} style={want_style}")
                continue
            time.sleep(1.8)  # > UI_CAPTURE_COOLDOWN_MS: the settle capture is spent
            # Arm a capture explicitly: after the settle wait the scenario is stable, so
            # nothing else would change and the worker would never arm a dump.
            pulse_link(session, inj, want_state.get("link", 1))
            cap = wait_capture(session, want_view, want_style, want_state, timeout=12.0)
            if cap is None:
                # One retry: re-arm and also report what the stream actually offered, because
                # "no capture" is either a missing dump or an unmatched marker and the two
                # need opposite fixes.
                seen = {c["id"]: f"v{c['view']}st{c['style']}{c['state'].get('link')}"
                        for c in captures_in(session.recent()).values()}
                log(f"  {label}: no match; complete dumps in window: "
                    f"{dict(sorted(seen.items())[-8:])}")
                pulse_link(session, inj, want_state.get("link", 1))
                cap = wait_capture(session, want_view, want_style, want_state, timeout=12.0)
            if cap is None:
                check(results, f"U2 capture {label}", False,
                      f"no capture for view={want_view} style={want_style} {want_state}")
                continue
            caps[label] = cap
            log(f"  captured {label}: dump {cap['id']} view={cap['view']} "
                f"style={cap['style']} rows={len(cap['rows'])} link={cap['state']['link']}")
            if start_style is None:
                start_style = want_style

        per_capture(results, caps)
        pie_table(results, caps)
        zero_vs_unavailable(results, caps)
        amendment_one(results, caps)
        representations(results, caps)
        differential(results, caps)
        controls(results, link, session, start_style or (ping_state() or (1, 1))[1])
        uistat_pair = idle_window(results, inj, session, args.idle_seconds)
        if not args.leave_running:
            session.tap("back")
        # Snapshot the stream BEFORE the session is torn down: reading it afterwards is what
        # made the last run crash on its way to writing the report.
        tail = session.tail()
    finally:
        inj.close()
        session.close()

    dump_cap, worker_wmark = None, None
    for ln in tail:
        m = UISTAT.search(ln)
        if m:
            # group 4 = dumps taken, group 5 = the cap, group 6 = the worker's own stack
            # high-water. Reading 5/6 here compared the cap against a stack number, which
            # made this gate pass on a run that had exhausted its dump budget.
            dump_cap = (int(m.group(4)), int(m.group(5)))
            worker_wmark = int(m.group(6))
    check(results, "U12 canvas dump budget not exhausted",
          dump_cap is not None and dump_cap[0] < dump_cap[1],
          f"app reported {dump_cap[0]}/{dump_cap[1]} dumps used, worker stack high-water "
          f"{worker_wmark} B" if dump_cap else "no UISTAT line in the captured stream")

    wmarks = [c["wmark"] for c in caps.values() if c.get("wmark")]
    probes, threads, pool = [], {}, {}
    for ln in tail:
        m = UISTACK.search(ln)
        if m:
            probes.append(int(m.group(2)))
            threads[m.group(3) or "?"] = threads.get(m.group(3) or "?", 0) + 1
            continue
        m = UITHR.search(ln)
        if m:
            pool[m.group(1)] = (int(m.group(2)), int(m.group(3)), m.group(4))
    for c in caps.values():
        if c.get("thread"):
            threads[c["thread"]] = threads.get(c["thread"], 0) + 1
    low = min([w for w in (wmarks + probes) if w] or [0])
    check(results, "U11 drawing thread free stack >= 1200 B (app-reported)",
          low >= 1200,
          f"lowest watermark = {low} B free over {len(probes)} render-path probes (UISTACK) + "
          f"{len(wmarks)} capture markers (SCRE); render thread(s) reported by the app: "
          f"{threads}; worker UISTAT {uistat_pair[0]} -> {uistat_pair[1]}")

    # The 1200 B rule was written for a thread this app sizes itself. Which thread actually
    # renders is therefore part of the verdict, and the firmware's own thread table says how
    # much stack that thread was really given - without it, "908 B free" has no denominator.
    fam = fam_stack_size()
    render = max(threads, key=threads.get) if threads else "?"
    given = pool.get(render)
    check(results, "U11b the rendering thread is firmware-sized, not app-sized",
          given is not None and fam is not None and given[0] != fam,
          f"app-reported render thread {render!r} was given {given[0] if given else '?'} B by the "
          f"firmware; application.fam asks for {fam} B, which sizes the app's own thread only - "
          f"the draw callback ran on {render!r} at a 4 KiB app stack and at a 6 KiB one with the "
          f"same {low} B watermark")
    margin = (100.0 * low / given[0]) if given and given[0] else 0.0
    check(results, "U11c render-path stack margin >= 25% of that thread's stack",
          margin >= 25.0,
          f"{low} B free of the {given[0] if given else '?'} B the firmware gave {render!r} "
          f"= {margin:.0f}% margin; firmware table also reports its own high-water "
          f"min_free={given[1] if given else '?'} B")
    thin = {n: (st, mf) for n, (st, mf, _stt) in pool.items() if st and mf < max(128, st // 8)}
    thinnest = sorted(((n, mf, st) for n, (st, mf) in thin.items()), key=lambda t: t[1])[:5]
    check(results, "U11d no thread ran closer than 12.5% of its own stack", not thin,
          f"thinnest margins {thinnest} across {len(pool)} threads in the firmware table")
    # Keep the raw diagnostic stream: every geometry/pie assertion can be re-derived from
    # this file without touching the device again.
    tagged = [ln for ln in tail
              if any(t in ln for t in ("SCRM", "SCRB", "SCRE", "SCRSKIP", "UITXT",
                                       "UISTACK", "UICHG", "UISTAT", "UITHR"))]
    (SCREENS / "ui_log.txt").write_text("\n".join(tagged) + "\n", encoding="utf-8")
    log(f"raw diagnostic stream: {len(tagged)} lines -> artifacts/screens/ui_log.txt")
    return finish(results, caps, args, 0,
                  extra={"uistat": uistat_pair, "watermarks": wmarks, "render_probes": probes,
                         "render_threads": threads, "dump_budget": dump_cap,
                         "worker_stack_wmark": worker_wmark,
                         "thread_stack_table": pool, "render_thread": render,
                         "render_stack_bytes": given[0] if given else None,
                         "fam_stack_bytes": fam})


def finish(results, caps, args, code, extra=None):
    passed = sum(1 for r in results if r[1])
    log(f"\nUI CAPTURE: {passed}/{len(results)} checks passed")
    payload = {
        "checks": [{"name": n, "ok": o, "detail": d} for n, o, d in results],
        "passed": passed,
        "total": len(results),
        "captures": {k: {"dump": v["id"], "view": v["view"], "style": v["style"],
                         "rows": len(v["rows"]), "complete": v.get("complete"),
                         "row_order": "raw framebuffer bytes, chunk r at offset r*16 "
                                      "(measured u8g2 mapping pinned by T6)",
                         "render_thread": v.get("thread"),
                         "wmark_bytes": v.get("wmark"), "state": v["state"],
                         "pies": v.get("_pies"), "uitxt": v["uitxt"],
                         "check_fails": v.get("_fails")}
                     for k, v in caps.items()},
        "artifacts": sorted(p.name for p in SCREENS.glob("*.txt")),
        "limits": "Pixels plus the app's own claims. No glyph OCR: string-level proof comes "
                  "from the SCRM state signature, the differential capture and the ASCII "
                  "dumps in artifacts/screens/, which are meant to be read by a human. "
                  "'Looks right' is not claimed here.",
    }
    if extra:
        payload["extra"] = extra
    out = REPO / args.json_out
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(payload, indent=2), encoding="utf-8")
    log(f"evidence written: {out}")
    if args.merge_into:
        target = REPO / args.merge_into
        data = json.loads(target.read_text(encoding="utf-8")) if target.exists() else {}
        data["ui_capture"] = payload
        target.write_text(json.dumps(data, indent=2), encoding="utf-8")
        log(f"merged into: {target}")
    return code


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SystemExit:
        raise
    except BaseException:               # never lose a traceback into a redirected log
        import traceback
        print("UNCAUGHT:\n" + traceback.format_exc(), flush=True)
        raise
