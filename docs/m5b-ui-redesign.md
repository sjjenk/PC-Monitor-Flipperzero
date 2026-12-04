# M5b — `pc_monitor` UI redesign (dashboard, three styles, Strata screen)

Milestone M5 built the transport-shaped app and proved it on hardware
([m5-monitor-app.md](m5-monitor-app.md)). M5b replaces its diagnostic screen with a
readable monitoring dashboard. **No M2 telemetry work is in scope**: the app still emits
the same placeholder frames and decodes the same inbound ones; only what the *screen*
does with them changes.

Unchanged on purpose: the USB/CDC transport, the 1 Hz producer, the frame parser, the
placeholder `src_flags` invariants, `proto.h` (byte-identical to the frozen probe copy),
`cdc_probe/`, `tools/cdc_loopback_test.py`, `g1_10k.json`, and every earlier evidence file.

## 1 Screen 1 — PC hardware dashboard (128×64)

Geometry is named macros in `pc_monitor.c`, reproduced here verbatim. One-pixel
dividers only — no borders, no decoration.

| Band | y | Content |
|---|---|---|
| header | 1…11 | `PC MONITOR` FontPrimary at x=2 (kept from M5); right-aligned status tag, FontSecondary (`live` / `no PC` / `!usb`) |
| divider | 13 | full width 0…127 |
| row 1 | 15…32 | quadrant **CPU** (x 2…60), quadrant **RAM** (x 66…125) |
| divider | 33 | full width |
| row 2 | 35…52 | quadrant **GPU** (x 2…60), quadrant **VRAM** (x 66…125) |
| divider | 54 | full width |
| footer | 56…63 | `[L/R] Screen  [U/D] Style` FontSecondary, baseline 62 |

Vertical divider: **x=63, y 15…52**. The two-pixel gutters `x 61,62`, `x 64,65`,
`y=34`, `y=53` are *guaranteed empty* and are asserted empty by the capture test, which
is what proves "nothing bleeds across a divider".

No debug counters, DTR/RTS, packet/CRC/seq numbers or transport text exist anywhere in
the draw path: transport counters live in a worker-only struct that the view model
cannot reach (see §5).

### Three global styles (UP = previous, DOWN = next, wrapping both ends)

| Style | label | measurement | visual indicator |
|---|---|---|---|
| **1 Percentage** | FontSecondary, baseline `cy+7` | `NN` FontPrimary right-aligned to the cell edge, baseline `cy+11`, `%` FontSecondary behind it | bar: 1 px frame `(cx, cy+13)` 58…60×5, fill box 3 px tall, 0…inner-px wide |
| **2 Used/Total** | unit folded into the label (`RAM GB`, `VRAM GB`) | `used/total` in **GiB** (`MiB/1024`), e.g. `12.4/32` | same ratio bar. **CPU and GPU keep percentage** — they have no used/total capacity |
| **3 Circular** | FontSecondary, baseline `cy+7`, right of the gauge | `NN%` FontPrimary right-aligned, baseline `cy+17` | filled pie, **r=7**, centre `(cx+8, cy+9)`, wedge from 12 o'clock clockwise, 5° lookup table |

Style 3 puts the gauge on the left and the text on the right because a 15 px circle
cannot share a row with an 11 px number inside a 58 px cell.

### Overflow ladder (why clipping is impossible)

Every string is measured with `canvas_string_width` **in the font it is actually drawn
in**, before it is drawn. If it does not fit the cell it degrades:

```
12.4/32 with label "RAM GB" → 12/32 with label "RAM GB"
        → 12.4/32 with label "RAM" → 12/32 with label "RAM" → --
```

The middle rungs are new, and hardware is why: with `RAM = 12698/32768 MiB` injected, the
used/total number does not fit a 59 px cell next to the label `RAM GB` (measured
`avail_w=25`), so the previous ladder ended by drawing `--`: the screen claimed there was
no RAM data while the app was holding a valid reading. A measurement is never traded for a
unit, so the unit goes first. Every rung is logged (`UITXT … txt=… lbl=unit|plain
rung=dec|int|unit-dropped|na|overflow avail_w=…`), so the ladder is observable rather than
assumed, and gate U7b asserts that the number on screen *is* the injected MiB pair at
whichever rung was taken.

## 2 Availability — two independent paths (amendment 1)

There is no shared `metric_avail()`. The two paths have different gates, and **Strata
health can never blank a system metric**.

`system_pct_avail(cpu_x10 | gpu_x10)`
1. at least one **valid inbound** TELEM decoded, and it is **< 3 s old** (`TELEM_STALE_MS`);
2. the frame is not the placeholder signature (§3);
3. the value is consistent: `x10 <= 1000` (over-range is rejected, never clamped).

`system_ratio_avail(used_mib, total_mib)`
1. same fresh-frame gate;
2. `total != 0` (no capacity ⇒ no ratio);
3. `used <= total` (an inconsistent pair is rejected).

Neither reads `SRC_FLAG_STRATA_DOWN` or `SRC_FLAG_STRATA_NO_KEY`. A PC with Strata
stopped, or rejecting our bearer key, still shows CPU/RAM/GPU/VRAM.

`strata_metric_avail(...)` — generation speed, Strata RAM, Strata GPU, Strata VRAM,
model footprint, disk R/W:
1. same fresh-frame gate (valid + < 3 s + not a placeholder);
2. `!(src_flags & SRC_FLAG_STRATA_DOWN)`;
3. `!(src_flags & SRC_FLAG_STRATA_NO_KEY)` — per `protocol/v1/protocol.json` that bit
   means `/metrics` rejected our key, so every Strata-sourced number is untrustworthy;
4. per-metric consistency: ratio pairs need `total != 0 && used <= total`,
   Strata GPU needs `x10 <= 1000`.

`model_ok` is hard-wired false: the model disk footprint lives in `STATIC`, whose field
layout is deferred to M4. Inventing an offset for it is not acceptable, so the cell
renders `--` until M4 defines it.

Unavailable renders as `--` **plus an empty visual indicator**, deliberately distinct
from a real zero:

| state | bar | circle | text |
|---|---|---|---|
| unavailable | frame + dashed mid-row of dots | **dotted ring** (dots at 15°) | `--` |
| valid 0 % | empty frame | **solid clean outline** | `0%` |
| valid 1 % | 1 px fill, never zero | ≥ 2 radial wedges, visible | `1%` |
| valid 100 % | full fill | solid disc + outline | `100%` |

## 3 Placeholder safety

The parser tags a TELEM frame as a **placeholder signature** when every metric byte is
zero **and** `src_flags == SRC_FLAG_STRATA_DOWN` — exactly what the app itself emits.
Placeholder frames update transport accounting (seq tracking, `rx_telem`) but never
refresh the data tick, so they can never be displayed as a measurement. Values shown on
screen come only from non-placeholder inbound frames.

## 4 Circular-gauge boundary validation (amendment 2)

`tools/ui_capture.py` injects **valid, non-placeholder inbound TELEM frames** carrying
`cpu_x10` = 0, 10, 500, 990, 1000 (0 / 1 / 50 / 99 / 100 %) with sane RAM/VRAM, captures
the canvas at each step, and asserts on real pixels:

| pct | expected raster |
|---|---|
| 0 | ring pixels only: ink ≈ ring area, no interior ink |
| 1 | ring + a small filled wedge: interior ink > 0 and ≪ half |
| 50 | interior ink within tolerance of half the disc interior |
| 99 | one wedge short of 100: whole-gauge ink strictly less than at 100 % |
| 100 | filled disc: ink ≈ full disc area, no gap |

Analytic reference for r=7: a math disc ≈ **149 px**, ring only ≈ **36 px**, and the
interior probe is `r ≤ 5` (**81 px**). The u8g2 footprint is bigger than the math circle
(`drawDisc(r=7)` measured 177 px inside the gauge box), so the gates compare measurement
to measurement rather than to the analytic ideal.

*Measured* on hardware: gauge ink `[40, 51, 112, 173, 177]` and interior `[0, 8, 46, 81,
81]` for 0/1/50/99/100. That corrects an assumption in the plan: at r=7 the interior is
already full above ~97 %, so the missing 5° wedge at 99 % is visible in the **rim** (173 vs
177 px), not inside it. A 7 px gauge cannot express 99 % any more finely than that.

Plus, on every capture: no ink outside the owning quadrant, gutters and divider rows/col
fully intact, nothing clipped at the screen edges, and the unavailable ring is not
pixel-identical to the 0 % ring.

## 5 What is *not* on screen

Transport counters (`rx_frames`, `crc_errors`, `seq_gaps`, `tx_*`, DTR/RTS, uptime) were
moved out of the view model into a worker-only struct. A draw callback cannot read them,
so the dashboard cannot regress into a debug console. They stay on the wire (diagnostic
PING) and in `tools/*`.

Redraws are change-driven: the worker memcmp-compares the display-only snapshot and only
invalidates a view when it actually differs, plus immediately on style/view/link change.
The M5 build repainted unconditionally every 400 ms; the idle window in the capture run
measures the difference (`UISTAT redraws=…` per 10 s).

## 6 Wire observability (protocol unchanged)

PING payload stays **4 bytes** — `proto.h`, `ping_payload_len`, and every existing M5
assertion are untouched. Only the diagnostic bit layout of byte [1] grows:

```
[0] view id (1 = dashboard, 2 = strata)
[1] bit0 DTR | bit1 dual-CDC live | bit2 a valid host frame was received
    bit3 all four system metrics currently unavailable (screen shows --)
    bits5:4 style (1 percentage, 2 used/total, 3 circular)
[2] low byte of consumed input ACTIONS (one per tap - not raw events)
[3] last input event type + 1 (0 none, 1 press, 2 release, 3 repeat)
```

`[2]` changed meaning from "events seen" to "actions consumed", which is what turns
"exactly one action per tap" into a measurement (gate check C10).

## 7 Controls

| Key | Action | Gate |
|---|---|---|
| UP | previous style, wraps 1 → 3 | C8 |
| DOWN | next style, wraps 3 → 1 | C8 |
| LEFT / RIGHT | switch screen (view ids stay 1 and 2), style preserved | C4 |
| OK | emit `REQ_SCAN` | C5 |
| BACK | exit, restore the previous USB profile | C7 |

All of them act on `InputTypeRelease` only — the single edge present in both a physical
tap (`Press, Release, Short`) and CLI injection (`Press, Release`); see the input bug
write-up in [m5-monitor-app.md](m5-monitor-app.md).

## 8 Verification strategy (and its honest limits)

There is no `screenshot` CLI verb, and reading the LCD from a photo is not automatable.
So the app dumps its own **canvas framebuffer** (1024 B) to the serial log and the host
rebuilds the raster. Three things about that contract are load-bearing, and each was
learned by being wrong first:

1. **The dump is raw bytes.** `SCRB <dump> <chunk 0..63> <32 hex chars>` is the 16
   framebuffer bytes at offset `chunk * 16`, byte for byte what u8g2 owns — no re-sorting,
   no reinterpretation inside the firmware. Every attempt to decode pixels on the device
   produced a sheared image.
2. **The host owns the pixel mapping**, and it is *measured*: `off = (y / 8) * 128 + x`,
   `bit = y % 8` (LSB = the top line of the page). `T6` in
   `python tools/ui_capture.py --selftest-only` pins that mapping with an asymmetric
   fixture, so a future drift fails a selftest instead of silently skewing every geometry
   gate.
3. **The mapping was solved, not guessed.** Building with `UI_FB_CALIB=1` paints a known
   17-pixel pattern and dumps it raw; the only byte/bit mapping whose predicted lit set
   equals the observed set is the one above (`artifacts/fb_calib*.py`). **Raster evidence
   produced before that correction — the flat `row*16` read, the `p*128 + l*16` page-row
   read and the guessed horizontal read — is invalid and must not be quoted.**

The dump is split across threads on purpose: `ui_snap_canvas()` runs inside the draw
callback (the only place the buffer is valid) and does nothing but copy 1024 B into the app
struct plus one short `SCRM` marker; `ui_dump_emit()` runs on the app's worker thread and
formats the 64 `SCRB` lines and the closing `SCRE`. Formatting 64 log lines inside the draw
callback was not affordable on the thread that actually renders — see §9.

The host then asserts:

1. **structure** — divider rows full width, the column divider continuous across the cell
   band, quadrant gutters empty outside the divider rows, all ink inside the allowed bands
   (header, dividers, footer, cell rects), every expected label present, no debug-looking
   text;
2. **content** — the app logs the exact string it drew (`UITXT`), attributed *backwards* to
   the capture it precedes (`T7`); changing one injected value changes exactly one cell's
   pixels and no others (`U8`);
3. **arithmetic** — gauge ink at 0/1/50/99/100 as above;
4. **controls** — style/view/exit behaviour from PING bytes plus the consumed-action
   counter;
5. **cost** — idle redraws (`UISTAT`, `UICHG`) and thread-named stack watermarks (§9).

What this cannot do: recognise arbitrary glyphs from pixels. Final aesthetic judgement
("does it look right") stays with a human looking at the device. Any claim below is
labelled either *measured*, *asserted*, or *eyeballed*.

## 9 Stack and thread diagnostics (measured, not attributed)

An earlier version of this document attributed a 908 B stack watermark to the app's own
thread and used it to justify raising `stack_size` in `application.fam` to 6 KiB. That
attribution was **wrong**. The fix was to make the measurement name its own thread:

* `UISTACK draws=… wmark=… thread=…` — sampled inside the draw callback;
* `SCRE … wmark=… thread=…` — sampled at the same point, reported with the capture;
* `UITHR thr=… stack=… min_free=… state=…` — the firmware's own thread table, read from the
  worker with `furi_thread_enumerate`, which supplies the denominator the first two lack.

Measured (fresh boot, the final full capture run, `application.fam` at 4 KiB):

| thread | stack given | high-water free | whose code runs there |
|---|---|---|---|
| `GuiSrv` | **2044 B** | **948 B** (46 % left) | view draw + u8g2 + this app's draw callbacks |
| `PC_Monitor` | 4092 B | 3440 B | `.fap` main thread: view dispatcher, input |
| `PcMonitorWorker` | 4092 B | 3368 B | protocol TX/RX, canvas-dump formatting |

The app's own probes and the firmware's table agree on the render number: `UISTACK` /
`SCRE` reported 948 B and `UITHR thr=GuiSrv min_free=948` says the same. On the earlier
6 KiB build the same pair read 908 B — identical to 4 KiB, which is the measurement that
killed the mis-attribution.

Consequences, all *measured*:

* Rendering happens on the firmware's **`GuiSrv`**, whose stack a `.fap` cannot size. The
  same 908 B watermark appeared with a 4 KiB and a 6 KiB app stack, which is what settled
  it. `application.fam` never controlled the number the old rationale quoted, so its
  `stack_size` is back to **4 KiB**: that thread peaked at ~650 B used (3440 B free).
* The 1200 B threshold in the plan is unreachable on `GuiSrv`, and the size of the app's
  contribution is known: building with `UI_TXT_LOG=0` (draw-path `UITXT` markers compiled
  out, same boot, same style-3 pies, same canvas dumps) put the high-water at **1072 B free
  against 908 B with them**, so every marker the app logs from the draw path costs about
  **164 B** together. The rest of the depth is the canvas/u8g2 path itself.
* The actionable gate is therefore a margin, not an absolute: 948 B free of the 2044 B
  `GuiSrv` was given is **46 %** headroom (gate `U11c`), and the firmware table of 26 threads
  shows the thinnest margin anywhere in the system at `BtSrv` 220 B of 1020 B (21.6 %) — clear
  of the 12.5 % gate (`U11d`). The original
  absolute gate (`U11a`, 1200 B) is reported as a FAIL on purpose: it is a real measurement
  of a number app code cannot change.

## 10 Verification status (measured on hardware, this build)

Evidence build: `UI_FB_CALIB=0`, `UI_TXT_LOG=1`, `application.fam` `stack_size=4 * 1024`.
Artifacts: `artifacts/screens/ui_capture.json` (also merged into `m5_ui.json`), the raw
diagnostic stream `artifacts/screens/ui_log.txt`, and the human-readable dumps in
`artifacts/screens/*.txt`.

Host selftests (`python tools/ui_capture.py --selftest-only`): **7/7** — T1 wedge table
bounded, T2 spoke counts `[0, 2, 36, 71]` for 0/1/50/99 %, T3 99 % = 71 of 72 wedges, T4
monotonic over all 0..100, T5 stream-cut fragment rejected, T6 raster decode at the measured
u8g2 mapping (1024/1024 lit pixels), T7 `UITXT` pairs with the frame it precedes.

Hardware capture: **52/53** gates, 15 complete dumps — dashboard styles 1/2/3, Strata styles
1/2, Strata-down on both screens, the pie series 0/1/50/99/100, the no-data state, and the
differential pair.

| gate | measured |
|---|---|
| `U3` (14 captures) | no ink outside allowed bands, dividers intact, no debug text |
| `U4b/c/d/e/f/g/h` | gauge ink `40, 51, 112, 173, 177` strictly increasing; interior `0, 8, 46, 81, 81`; 0 stray px |
| `U5`, `U5b`, `U5c` | unavailable 24 px vs 0 % 40 px (symmetric difference 40), all four values `--`, `ok` flags `[0,0,0,0]` vs `[1,1,1,1]` |
| `U6`, `U6b` | system metrics survive `STRATA_DOWN` (`CPU=42`, `RAM=12.4/32`, `GPU=38`, `VRAM=6/8`); Strata metrics fall to `--` |
| `U7a/b/c` | `12.4/32` from 12698/32768 MiB (decimal rung), `6/8` from 6144/8192 MiB (integer rung), CPU/GPU stay percentages |
| `U8` | only the CPU quadrant changed: 15 px, 0 outside |
| `U9a/b/c/d` | UP is previous and wraps (1→3→2→1), DOWN is next; one action per tap; LEFT/RIGHT keeps the style; `OK` emits `REQ_SCAN` |
| `U10` | `UISTAT` unchanged `(…, 47/800, 3368)` across a 12 s idle window while 60 identical `TELEM` frames arrived |
| `U11a/b/c/d` | 948 B free over 88 `UISTACK` probes + 15 `SCRE` markers, render thread `GuiSrv` seen 103 times; `GuiSrv` given 2044 B = 46 % margin; thinnest margin across the 26 firmware threads is `BtSrv` 220/1020 B = 21.6 % |
| `U12` | 47/800 canvas dumps used, worker stack high-water 3368 B |

The one FAIL is `U11a` (draw-path free stack ≥ 1200 B): 948 B measured. It is kept as a
failing line rather than re-tuned, because §9 shows the threshold is not reachable on the
thread that actually renders and a `.fap` cannot size that thread; `U11b`/`U11c`/`U11d` are
the gates that express the same safety question against the real denominator.

Defects the gates caught on hardware, all fixed in this build (the third one is spelled out
after the `U12` note, because its two gate lines have to be read together):

* **A valid RAM reading displayed as `--`.** The old fit order discarded the measurement as
  soon as the unit-bearing label stopped fitting. `fit_ratio()` replaced it with the ladder
  in §1, so the label gives way before the number does; the gate now records
  `lbl=plain rung=dec` for `12.4/32`.
* **The host decoded the framebuffer with the wrong mapping.** Every raster written before
  the measured page-major mapping (§8) is invalid evidence; `T6` now pins the mapping and the
  JSON states it per capture in `row_order`.

Provenance for `U12`: an earlier version of that gate read the wrong `UISTAT` fields and
printed `dumps=800/3368` (it compared the cap against the worker stack number). The verdict
did not change, but the recorded numbers were wrong; `artifacts/fix_u12.py` re-derived them
from a saved stream at the time, the gate was fixed, and **the numbers above come from a
fresh full run made after that fix** — nothing in `ui_capture.json` is re-derived any more.
Any `U12` line produced before the fix should be read as an unknown.

### Protocol / sink gate after the redesign

`tools/m5_sink_test.py` against the same build: **13/13** (`m5_sink.json`). C1–C7 are the
pre-existing acceptance gates and were not touched by the redesign: dual CDC identified,
monitor streams unprompted while the CLI still answers, `HELLO` → `STATIC(44 B) + PING(4 B)`,
a 30 s passive window with 30 `TELEM` at 1 Hz (mean 1009 ms, max 1094 ms, 0 gaps, 0 dupes, 0
lost, 0 CRC errors, 0 payload-invariant failures), LEFT/RIGHT view switch, `OK` →
`REQ_SCAN`, hostile RX (random bytes, bad-CRC frames, a truncated `HELLO`, a magic flood)
leaving the outgoing sequence intact with no echo, and `BACK` removing the monitor interface
without a reboot (uptime 689 → 965 s).

C8–C10 are the M5b additions on the wire side: the style ring wraps at both ends, every `PING`
flags unavailable when nothing has ever arrived (`flags=['0x1f', '0x1f', '0x1f']`), and one
tap consumes exactly one action (`PING[2]` +1 for a tap and +1 for press + `Long` + release).

**C8 caught an inversion that the UI gates could not see.** The first run reported
`start 1, observed [3, 2, 1, 2, 3, 1], expected [2, 3, 1, 3, 2, 1]` — the app had UP = next
and DOWN = previous, the inverse of §1 and §7. The UI harness had copied the implementation's
convention into `U9a` instead of the documented one, so it passed while the protocol gate
failed: the two harnesses disagreed and only one was reading the spec. Both were corrected
to the documented mapping (the two `case` bodies in the input handler, and `U9a`'s expected
sequence), and both gates were re-run end to end on a fresh boot: C8 now reports
`observed [2, 3, 1, 3, 2, 1]` for six presses DOWN-then-UP, and the UI capture reports
`observed [3, 2, 1, 2, 3, 1]` for six presses UP-then-DOWN — the same ring, seen from
opposite ends.
