# M5 — `pc_monitor`: the product-shaped monitor app

Replaces the M1 probe as the thing we develop against. The probe
(`flipper/applications_user/cdc_probe`) stays frozen as the G1 transport proof — see
[m1-probe.md](m1-probe.md); the reason a repo-owned app exists at all is explained in
[fap-compat.md](fap-compat.md).

## Status (measured on hardware, 2026-12-02)

| Gate | Result |
|---|---|
| Build | `APPCHK  Target: 7, API: 88.2`, zero warnings |
| FAP stamp | `api=88.2 target=7 stack=4096 app_version=0.1` (`tools/fap_meta.py`) |
| Install proof | device `storage md5` = build md5 `694b454e75512d0b705a61d72a5dd929` |
| Loader | `loader open /ext/apps/USB/pc_monitor.fap` starts it — no "Outdated App" |
| M5 acceptance gate | **10/10 PASS** (`m5_sink.json`) |
| G1 regression (probe, unchanged harness) | **7/7 PASS** — 10000 frames, 0 mismatched batches, 245 frames/s (`g1_regression_10k.json`) |
| Reboots | none caused by the app; uptime monotonic across launch → exit (`50s → 171s` in the gate run) |
| Thread health | `PcMonitorWorker` 4092 B stack, 3676 B high-water free; app thread 3580 B free |

## Layout

```
flipper/applications_user/pc_monitor/
  application.fam   appid=pc_monitor, category USB, stack 4 KiB
  proto.h           byte-identical copy of cdc_probe/proto.h (sha256 ecb9b670…)
  pc_monitor.c      producer + display, USB code lifted from the G1-proven probe
```

Build / deploy / verify:

```bash
cd flipper/applications_user/pc_monitor
ufbt mode=release                       # APPCHK must print Target 7, API 88.2
python ../../../../tools/fap_meta.py dist/pc_monitor.fap --require-api 88.2 --require-target 7
python ../../../../tools/fap_meta.py --check-proto
ufbt launch                             # installs to /ext/apps/USB/pc_monitor.fap + starts
```

## What it does

USB: owns **interface 1** under `usb_cdc_dual`, leaves the stock CLI/qFlipper interface
on **interface 0**. Both were proven live during the run (`COM3` CLI, `COM4` monitor).

Protocol: `protocol/v1/protocol.json` is the source of truth; `proto.h` is checked
against it by `tools/fap_meta.py --check-proto` (offsets, sizes, message types,
`src_flags`, the static asserts, and that the two header copies are identical).

Producer side (tick-driven, never gated on host traffic):

| Frame | Cadence | Content in this skeleton |
|---|---|---|
| `TELEM` (36 B payload) | exactly 1 Hz | `seq` free-running; **all metric fields zero**; `src_flags = SRC_FLAG_STRATA_DOWN` |
| `STATIC` (44 B) | every 10 s, and immediately after `HELLO` | zeros — field layout is finalised in M4, the size is locked |
| `PING` (4 B) | 1 Hz | diagnostic, see below |
| `REQ_SCAN` (0 B) | on `OK` | — |

The zeros are deliberate: until M2/M3 there is no real source, and `src_flags` says so
on the wire, so a host can never mistake a placeholder for a measurement. The sink test
asserts that invariant (every metric byte zero, flags exactly `0x0040`).

Consumer side: parses host→Flipper `HELLO`, `TELEM`, `STATIC`, `PING`, decodes TELEM into
the model, tracks `seq` gaps/dups/loss and CRC errors, and **never echoes** (checked: 0
echo frames across the whole gate, including hostile input).

## Screen and controls

Two views, switched with LEFT/RIGHT (`view_dispatcher` fullscreen, no status bar):

| Key | Action |
|---|---|
| LEFT / RIGHT | switch view 1 (link + counters) ↔ view 2 (decoded telemetry) |
| OK | emit `REQ_SCAN` |
| DOWN | emit `STATIC` on demand — **reassigned in M5b** to the display-style ring, see §7 of [m5b-ui-redesign.md](m5b-ui-redesign.md) |
| BACK | exit (restores the previous USB profile) |

The view byte is also reported in the diagnostic PING, so navigation is verifiable over
the wire without looking at the screen. (M5b additionally reports the selected display style
in `PING[1]` bits 4-5, and `STATIC` is no longer key-triggered.)

## Diagnostic PING payload (M5 only, unify in M4)

```
[0] active view id (1 = link, 2 = data)
[1] bit0 DTR, bit1 dual-CDC active, bit2 a valid host frame was received
[2] low byte of the input-event counter seen by the view callback
[3] last input event type + 1 (0 none, 1 press, 2 release, 3 short, 4 long, 5 repeat)
```

Bytes [2..3] were added to debug the input bug below and are kept: they turn "did the
button reach the app?" into a wire-level measurement.

## The input bug this milestone found

A tap does **not** arrive as one event, and the sequence differs by source:

* physical button → `Press`, `Release`, then `Short` (synthesised by the input service)
* `input send <key> press|release` (CLI) → `Press`, `Release` only — **no `Short`**
* `input send <key> short` → the CLI publishes Press/Release to the pubsub and the
  service never synthesises `Short`, so a `Short`-only handler sees nothing

Acting on `Press` **and** `Release` fired every button twice (LEFT/RIGHT toggled back to
where it started). Acting on `Press` only or `Short` only left the app deaf. The app now
acts on **`InputTypeRelease` only**: the one edge present in both sequences, exactly one
action per tap, real button or CLI.

Operational notes found while debugging it:

* `loader close` cannot evict a running app that has not exited itself — it answers
  `Application "PC Monitor" has to be closed manually`. A broken exit path therefore
  also blocks redeployment; during debugging the only way out was `power reboot`.
* `ufbt launch` refuses to pick a port while two CDC interfaces exist ("More than one
  Flipper is attached") — close the running app first.
* `ufbt deploy` is not a target in ufbt 0.2.6; `ufbt launch` (or `storage.py send`) is the
  install path. `storage.py` needs `colorlog` in the interpreter that runs it.

## Acceptance gate

`tools/m5_sink_test.py` is deliberately a **separate file** from the frozen G1 harness:
that one asserts echo behaviour, which this app intentionally does not have. Framing is
`import`ed from it, and C0 proves this file's parser agrees with `parse_frames()`
byte-for-byte, so the two gates cannot disagree about the wire format.

```bash
python tools/m5_sink_test.py --seconds 30 --json-out m5_sink.json
```

Last run (all on hardware):

```
PASS F0 frozen G1 evidence intact        all 4 hashes match
PASS C0 parser parity with G1 harness    40 vs 40 frames, residual 0B
PASS C1 dual CDC: monitor + CLI both     monitor=COM4 cli=COM3
PASS C1b streams unprompted, CLI alive   first=TELEM cli=True
PASS C2 HELLO -> STATIC(44B) + PING(4B)
PASS C3 passive sink 30 s               30 TELEM in 30s, mean 998ms, max 1094ms,
                                        gaps 0, dups 0, lost 0, crc_err 0, invariant ok
PASS C4 LEFT/RIGHT switch views          PING[0] 1 -> 2 -> 1
PASS C5 OK -> REQ_SCAN on the wire
PASS C6 hostile RX: stream intact        gaps 0, crc_err 0, echoes 0, answers HELLO
PASS C7 BACK exits cleanly               monitor if gone after 1s, cli ok, uptime 50->171
```

C3 is the important one for a producer: after the handshake the host sends **nothing**
for 30 s and the Flipper still delivers one valid TELEM per second with contiguous `seq`
and no CRC errors.

## Deliberately not done yet

* Real metric values — M2 (host collector) and M3 (Strata source) fill the same frames.
* `STATIC` field layout — M4; the 44-byte size is already locked.
* One PING payload format shared by probe and app — M4; the two layouts are recorded in
  `protocol/v1/protocol.json` so the divergence is visible rather than accidental.
* Nothing under `flipper/applications_user/cdc_probe/` was touched; its four baseline
  hashes (`cdc_probe.c`, `proto.h`, `tools/cdc_loopback_test.py`, `g1_10k.json`) are
  re-checked by the M5 gate itself (F0) before it will run.
