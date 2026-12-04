# Flipper Zero PC Monitor

A Flipper Zero app that shows your Windows PC's **CPU, RAM, GPU and VRAM** on the Flipper's
128×64 screen, fed over the USB cable by a small host program - plus the test harnesses that
prove each link actually works instead of assuming it does.

**To start showing live PC telemetry on the Flipper, go to
[§0 Start the telemetry](#0-start-the-telemetry).** If you only want to run something safe
right now, jump to [§8 Safe commands](#8-safe-commands-you-can-run-right-now).

---

## 0. Start the telemetry

Two programs have to be running: the **PC Monitor app on the Flipper** and the **`pcmon`
companion on the PC**. Nothing starts automatically (no service, no login item).

### One-time setup (skip if already done)

```powershell
# On the PC, from the repo root: build the companion
cargo build --manifest-path pcmon/Cargo.toml          # -> pcmon\target\debug\pcmon.exe

# Build and install the Flipper app (Flipper plugged in)
cd flipper/applications_user/pc_monitor
ufbt mode=release                                      # must print: APPCHK  Target: 7, API: 88.2
ufbt launch                                            # installs to /ext/apps/USB/pc_monitor.fap and starts it
cd ../../..
```

Requirements: the Flipper on firmware 1.5.1 over USB, the AMD driver installed (it provides
`amdadlx64.dll`, which GPU and VRAM need), and Rust plus ufbt on the PC.

### Every time you want telemetry

1. **On the Flipper:** open **Apps -> USB -> PC Monitor**. It switches the USB profile to dual
   CDC, so the PC gains a second serial port. `COM3` stays the Flipper's CLI and **`COM4`
   becomes the monitor port** after a few seconds. The screen shows `--` and `no PC` until the
   PC starts sending.
2. **On the PC**, from the repo root:

   ```powershell
   .\pcmon\target\debug\pcmon.exe run --com COM4
   ```

   It sends one reading per second until you press **Ctrl+C**. Within a couple of seconds
   the four quadrants (CPU, RAM, GPU, VRAM) fill in and the header tag changes to `live`.
   If you start it before the Flipper app is open, it keeps retrying every second and
   connects as soon as `COM4` appears.
3. **To stop:** press **Ctrl+C** on the PC, then **BACK** on the Flipper. BACK removes `COM4`
   and hands the Flipper's normal USB profile back.

### On the Flipper

| key | does |
|---|---|
| **UP / DOWN** | cycle the display style: 1 percentage + bars, 2 used/total for RAM and VRAM, 3 circular |
| **LEFT / RIGHT** | switch between the PC screen and the Strata screen (Strata shows `--` until M3 exists) |
| **OK** | ask the PC for a rescan |
| **BACK** | exit and restore normal USB |

A metric that cannot be measured shows `--`, never a made-up `0`. If the PC stops sending, all
four go to `--` after about 3 seconds; if you unplug and replug the cable they come back by
themselves within a couple of seconds.

### Useful `pcmon run` options

| option | does |
|---|---|
| `--com COM4` | the monitor port (use whatever number Windows gave it) |
| `--interval 1000` | sampling period in ms |
| `--duration 60000` | stop by itself after this many ms (default: run until Ctrl+C) |
| `--disable gpu` | force a metric to show `--`; any of `cpu,ram,gpu,vram`, comma separated |
| `--wire-log path.jsonl` | write a diagnostic log of the frames sent and the Flipper's replies |

### If something is wrong

* **Only one program can own `COM4`.** Close any other tool using it
  (`m5_sink_test.py`, `m2_device_test.py inject`, a second `pcmon`) or `pcmon` cannot open it.
* **Not sure which port is the monitor?** `python tools\flipper_cli.py --probe` classifies the
  Flipper's ports (`cli` vs the monitor one). Pass the monitor port to `--com`.
* **`COM4` never appears:** the app is not running, or the Flipper is locked on another USB
  profile. Re-open PC Monitor from the Apps menu and wait a few seconds.
* **GPU and VRAM show `--` but CPU and RAM work:** `amdadlx64.dll` is missing or the AMD
  driver is not the one for the RX 9060 XT. `pcmon` prints the reason at startup
  (`ADLX unavailable (...)`).
* **`pcmon.exe` is the debug build**, which is what all testing used. A release build is
  `cargo build --release --manifest-path pcmon/Cargo.toml` -> `pcmon\target\release\pcmon.exe`
  (not separately tested).

---

## 1. The whole project in one picture

```
  WINDOWS PC                                              FLIPPER ZERO
  ---------------------------------------------------    --------------------------------
  pcmon/  (Rust, no third-party crates)                  flipper/applications_user/
    CPU   <- GetSystemTimes                                pc_monitor/
    RAM   <- GlobalMemoryStatusEx                            pc_monitor.c   decode + draw
    GPU   <- ADLX  (amdadlx64.dll)                           proto.h        wire constants
    VRAM  <- ADLX, cross-checked by PDH / DXGI               application.fam
        |                                                       |
        |  43-byte TELEM frame + 4-byte PING, 1 Hz             screen: 4 quadrants
        `---- USB CDC serial, COM4 (interface 1) ------------->   CPU | RAM
                                                               GPU  | VRAM
            COM3 (interface 0) stays the normal Flipper CLI  <- the CLI is never hijacked
```

There are **three separate programs** here, and it helps to keep them straight:

| thing | language | where | what it does |
|---|---|---|---|
| **`pcmon`** | Rust | `pcmon/` | reads the PC and sends frames |
| **`pc_monitor`** | C | `flipper/applications_user/pc_monitor/` | receives frames and draws the dashboard |
| **harnesses** | Python | `tools/` | drive both sides and produce pass/fail evidence |

---

## 2. Words you will keep seeing

| term | plain meaning |
|---|---|
| **frame** | one packet on the wire: 7 header/CRC bytes + payload. TELEM = 43 B, STATIC = 51 B |
| **TELEM** | the 1 Hz "here are my numbers" message (host -> Flipper) |
| **STATIC** | slow-changing info, every 10 s. Size is locked, layout is a later milestone |
| **PING** | 4-byte liveness message; its bytes also report what the *screen* is showing |
| **HELLO / REQ_SCAN** | "link opened" / "rescan the SD card" |
| **CRC-8** | 1-byte checksum on every frame, so a corrupted frame is detected, not displayed |
| **seq** | an 8-bit counter per direction (wraps 255 -> 0) used to spot lost or duplicated frames |
| **staleness** | "the data is old" is decided by **time** (3 s), never by sequence gaps |
| **`src_flags`** | 16-bit field saying *where a number came from*. Bits 0-7 are frozen; bits 8-13 are the M2 extension (designed, audited, **not emitted yet**) |
| **placeholder frame** | a TELEM whose metric bytes are all zero. It means "I am alive, I have no measurement". A screen must show it as *unavailable*, never as `0` |
| **gate** | a named pass/fail check (e.g. `C3`, `W4a`) |
| **evidence** | a JSON/text file a harness wrote, holding the gate results. Hashed, so changes are visible |
| **frozen file** | a file that must not change; its hash is pinned and checked |
| **`.fap`** | a Flipper app binary. Carries the API level it was built against |
| **ufbt** | the command-line tool that builds and installs Flipper apps |
| **API 88.2 / target 7** | the firmware version the device runs; an app built against less is refused ("Outdated App") |
| **ADLX / PDH / DXGI** | three different Windows APIs for GPU info. ADLX is the primary source here, PDH and DXGI are cross-checks |
| **Strata** | a separate companion app whose metrics the protocol already reserves room for. Not built yet |

---

## 3. Repo map

| path | what lives there | careful? |
|---|---|---|
| `pcmon/` | the Rust host collector: `proto.rs`, `availability.rs`, `win.rs`, `collect/*`, `service.rs`, `transport.rs`, `snapshot.rs`, `wirelog.rs`, plus `bin/gen_protocol.rs` | no third-party crates on purpose |
| `flipper/applications_user/pc_monitor/` | the product app: `pc_monitor.c`, `proto.h`, `application.fam`, `dist/` | `proto.h` must stay byte-identical to the probe copy |
| `flipper/applications_user/cdc_probe/` | the M1 throwaway probe, kept as the frozen transport proof | **frozen - do not edit** |
| `protocol/v1/protocol.json` | the canonical wire definition: frame, messages, TELEM field table, `src_flags`, asserts | frozen subset is hashed |
| `tools/` | harnesses (see §4) | `cdc_loopback_test.py` and the M5/M5b harnesses are **frozen - never edited to make a test pass** |
| `docs/` | the milestone records (see §12) | each claim cites an artifact |
| `artifacts/` | evidence: `artifacts/m2/`, `artifacts/screens/`, scratch probes | mostly read-only history |
| `g1_*.json`, `m5_sink.json`, `m5_ui.json` (repo root) | **accepted evidence** | do not rewrite implicitly |
| `third_party/adlx/` | AMD ADLX **headers only** (no DLL, no `.lib`) + license | runtime DLL comes from the AMD driver |
| `pcmon/target/`, `__pycache__/`, `dist/` | build output | ignore |

---

## 4. The harnesses, one line each

| tool | what it answers | needs the device? |
|---|---|---|
| `tools/cdc_loopback_test.py` | does raw USB CDC carry our frames byte-exactly (gate G1)? | yes |
| `tools/m5_sink_test.py` | does the installed app behave as a producer/parser under real traffic (C1-C10)? | yes (`--selftest-only` does not) |
| `tools/ui_capture.py` | is the 128×64 dashboard actually drawn - geometry, gutters, values? | yes |
| `tools/fap_meta.py` | is the `.fap` stamped for this firmware, and do the headers match the spec (`--check-proto`)? | no |
| `tools/flipper_cli.py` | is the normal Flipper CLI still usable on the other interface? | yes |
| `tools/cli_raw_probe.py` | what raw bytes appear on a COM port? | yes |
| `tools/m2_proto_audit.py` | is `src_flags` really 16-bit end-to-end, and can the device prove receipt? | partly |
| `tools/m2_baseline.py` | read-only: are the frozen files and accepted gates still intact? | no |

---

## 5. The five layers, and what proves each one

| layer | owner file | proven by |
|---|---|---|
| 1. USB transport | `cdc_probe.c`, USB code in `pc_monitor.c` | `cdc_loopback_test.py` -> G1 |
| 2. Wire format | `protocol/v1/protocol.json` + `proto.h` + `pcmon/src/proto.rs` | `fap_meta.py --check-proto`, `gen_protocol --check` |
| 3. Host collection | `pcmon/src/collect/*` | `cargo test` (73 tests) + `artifacts/m2/host_snapshot.json` |
| 4. Device decode | `pc_monitor.c` parser + availability rules | `m5_sink_test.py`, `m2_proto_audit.py` |
| 5. Screen | `pc_monitor.c` view/draw code | `ui_capture.py` (raster reconstruction) |

The rule that ties them together: **a value is only displayed if it is fresh, present and
self-consistent.** Nothing is estimated, defaulted to zero, or swapped for another source
without saying so.

---

## 6. The wire, in plain terms

Every frame:

```
F7 50 | version | type | len_hi len_lo | payload... | crc8
 ^^^^  magic.  len is 16-bit big-endian = payload length only.
 crc8 covers version+type+len+payload (poly 0x07, init 0x00)
```

| message | type | payload | frame | direction |
|---|---|---|---|---|
| HELLO | 1 | 0 B | 7 B | host -> Flipper |
| STATIC | 2 | 44 B | 51 B | host -> Flipper (Flipper also emits it) |
| TELEM | 3 | 36 B | **43 B** | host -> Flipper (Flipper also emits the placeholder) |
| REQ_SCAN | 4 | 0 B | 7 B | Flipper -> host |
| PING | 5 | 4 B | 11 B | either way |

TELEM carries 19 fields at fixed offsets; the four metrics M2 fills today land in `cpu_x10`,
`ram_used_mib` / `ram_total_mib`, `gpu_gfx_x10` and `vram_used_mib` / `vram_total_mib`.
Percentages are scaled **x10** (`5.8 %` is sent as `58`). The remaining fields are reserved
for GPU detail and Strata.

Availability, the honest part:

* **today:** if a metric is missing, its bytes are zero, and an all-zero TELEM is the
  liveness placeholder (the M5/M5b accepted evidence depends on this);
* **designed but not sent yet:** bits 8-13 of `src_flags` (`CPU_PRESENT`, `RAM_PRESENT`,
  `GPU_PRESENT`, `VRAM_PRESENT`, `GPU_ADLX`, `VRAM_ADLX`). They are specified in
  `docs/m2-protocol-integration.md` §4 and measured safe in `artifacts/m2/proto_width.json`,
  but the host deliberately does not emit them until the firmware that honours them lands -
  sending them early would describe bits the app ignores.

---

## 7. Where the project stands

| milestone | what it is | state (2026-12-03) | evidence |
|---|---|---|---|
| **M1** | prove USB CDC carries our frames byte-exactly | done, **7/7** (10,000 frames, 0 mismatched batches, ~245 frames/s) | `g1_regression_10k.json`, `g1_10k.json`, `docs/m1-probe.md` |
| **M5** | the product-shaped monitor app, host-as-sink behaviour | done, **13/13** | `m5_sink.json`, `docs/m5-monitor-app.md` |
| **M5b** | readable dashboard: 4 quadrants, 3 styles, Strata screen | done, **52/53** - the one failure (`U11`, drawing-thread free stack) is deliberate and documented | `m5_ui.json`, `docs/m5b-ui-redesign.md` |
| **M2** | real PC telemetry instead of placeholders | **done end to end (2026-12-04)**: 103/103 unit tests, 23/23 protocol-parity gates, per-metric presence bits (`src_flags_m2`), firmware updated, live host-to-Flipper telemetry shown on the device, dGPU load gate 5/5, device gates 23/23 + 10/10, G1 7/7, M5 13/13, M5b 52/53 | `artifacts/m2/final_20261204/`, `docs/m2-verification.md` §9 |
| **M3** | Strata collectors (the other companion app) | not started | - |
| **M4** | final `STATIC` payload layout | not started | - |

What M2 already does on this PC (`artifacts/m2/host_snapshot.json`):

```
CPU   live   0.5 - 5.8 %          GetSystemTimes
RAM   live   13,299-14,186 / 31,910 MiB   GlobalMemoryStatusEx
GPU   live   0 % idle, 96 % under load   ADLX 1.5.0.124, pinned to DEV_7590
VRAM  live   777 / 16,304 MiB     ADLX; PDH agrees to 0.7 MiB when bound explicitly
```

---

## 8. Safe commands you can run right now

All of these are **host-only** - no Flipper, no device risk - and they write only where you
tell them to.

```powershell
# 1. Host collector unit tests  -> expect: 103 passed; 0 failed
cargo test --manifest-path pcmon/Cargo.toml -- --test-threads=1

# 2. Rust wire format vs the frozen C headers -> expect: protocol parity: 23/23 gates
cargo run --quiet --manifest-path pcmon/Cargo.toml --bin gen_protocol -- --check --json-out artifacts/m2/protocol_parity.json

# 3. Take a real 6-second reading from this PC -> expect: live_metrics 4
cargo run --quiet --manifest-path pcmon/Cargo.toml --bin pcmon -- sample --duration 6000 --json-out artifacts/m2/host_snapshot.json --wire-log artifacts/m2/pcmon_wire.jsonl

# 4. Protocol conformance of the C headers vs the spec -> expect: PROTO OK
python tools/fap_meta.py --check-proto

# 5. Read-only integrity check of frozen files + accepted gates
python tools/m2_baseline.py

# 6. The M5 harness's host-only self-tests (F0 hashes + C0 parser parity) -> 2/2
python tools/m5_sink_test.py --selftest-only --json-out artifacts/m2/selftest_records/m5_sink_selftest.json
```

Two rules that come from a real mistake in this repo's history
(`docs/m2-verification.md` §5): **always pass `--json-out` to a scratch path**, because the
harnesses' default output paths are the *accepted evidence* files, and one accidental
selftest overwrote one.

`pcmon` flags, for reference:

```
pcmon sample|run [--com COM4] [--baud 9600] [--interval 1000] [--duration 30000]
      [--json-out PATH] [--wire-log PATH] [--device DEV_7590] [--device-id 0x7590]
      [--pdh-instance luid_...] [--no-pdh] [--disable cpu,ram,gpu,vram]
```

(`sample` is host-only: it reads the PC and writes a summary, opening no port. `run` is the
live link described in [§0](#0-start-the-telemetry).)

---

## 9. Commands that need the Flipper plugged in

```powershell
cd flipper/applications_user/pc_monitor    # build + install, from the app directory
ufbt mode=release          # must print APPCHK  Target: 7, API: 88.2
python ../../../../tools/fap_meta.py dist/pc_monitor.fap --require-api 88.2 --require-target 7
ufbt launch                # installs to /ext/apps/USB/pc_monitor.fap and starts it
```

```powershell
cd ../../..                # back to the repo root, then run the gates
python tools/m5_sink_test.py --cli COM3 --monitor COM4 --seconds 30 --json-out m5_sink.json
python tools/ui_capture.py   --json-out m5_ui.json
```

Things to know before you run them:

* the app owns **interface 1** (`COM4` = the monitor port) and leaves the stock CLI on
  **interface 0** (`COM3`);
* `m5_sink_test.py` ends by pressing BACK, so **the app exits and COM4 disappears** - relaunch
  it before the next run;
* `ui_capture.py` writes raster dumps into `artifacts/screens/` **unconditionally** - snapshot
  that directory before re-running it if the current rasters matter;
* the JSONL wire log written by `pcmon` is **diagnostic only**: writing bytes to a COM port
  proves nothing about the Flipper. Acceptance always comes from device-side proof
  (received frames, decoded state, reconstructed screen pixels).

---

## 10. House rules (why this repo looks paranoid)

1. **Frozen files are pinned by hash** and re-checked by `m2_baseline.py`:
   `cdc_probe/cdc_probe.c`, `cdc_probe/proto.h`, `tools/cdc_loopback_test.py`, `g1_10k.json`.
   `pc_monitor/proto.h` must stay byte-identical to the probe copy.
2. **`protocol/v1/protocol.json` has a frozen subset** (`frame`, `messages`, `telem_fields`,
   `src_flags`, `asserts`, ...). M2 may add keys; it may not redefine those.
3. **Accepted evidence is immutable**: `g1_*.json`, `m5_sink.json`, `m5_ui.json`,
   `artifacts/screens/ui_capture.json`. New runs go to `artifacts/m2/`.
4. **Never edit a gate to make it pass.** If a gate was wrong, it was split into stronger,
   more specific gates - that is recorded in `docs/m2-verification.md` §6.
5. **No invented numbers.** A metric that cannot be measured is reported as unavailable with
   a reason; the availability rules live in `pcmon/src/availability.rs`.
6. **Every claim has an artifact.** The docs cite file paths, not memory.

---

## 11. Gotchas already paid for (so you don't pay twice)

* **"Outdated App"** is the loader comparing the `.fap`'s API level with the firmware's - not a
  USB, manifest or SD-card problem. See `docs/fap-compat.md`.
* `furi_hal_cdc_send()` **blocks until the host reads**; sending while DTR is low wedges the
  worker thread forever. TX is gated on DTR.
* CDC callbacks run in USB **interrupt context**: they may only set a flag.
* WMI's `AdapterRAM` reports **4.29 GB for a 16 GB card** (32-bit overflow). VRAM capacity must
  come from ADLX (16,304 MiB here), never WMI.
* The **first ADLX sample** after starting tracking is junk (measured 14/30/33 % against a
  ~0.5 % reference) and is discarded, like the first CPU delta.
* **DXGI does not work on this host** (`E_NOINTERFACE` for every factory entry point; the D3D11
  device refuses `IDXGIDevice`), so it is best-effort only.
* **PDH's GPU provider has no capacity counter here**, so VRAM capacity cannot be cross-checked
  from PDH on this machine; that is stated, not worked around.
* The ADLX runtime is **`amdadlx64.dll`** (installed by the driver) - the GitHub "SDK" is headers
  only, and `ADLXTerminate` returns `ADLX_ORPHAN_OBJECTS` if interfaces leak.
* Windows paths and counter names contain backslashes; **JSON must escape them** or the evidence
  file stops parsing. Multi-line JSON inside a JSONL log does the same damage.

---

## 12. "I want to know X - where do I read it?"

| question | read |
|---|---|
| What exactly is on the wire? | `protocol/v1/protocol.json`, then `docs/m2-protocol-integration.md` §1 |
| Why is the GPU number ADLX and not something else? | `docs/m2-hardware-collectors.md` §0, §3-§4 |
| Why is VRAM 16,304 MiB? | `docs/m2-hardware-collectors.md` §4 (and the WMI overflow in §11) |
| How does the host program fit together? | `docs/m2-telemetry-architecture.md` |
| What has actually been verified, and how? | `docs/m2-verification.md` (it is a log, newest at the bottom) |
| How does the screen look / what is asserted about it? | `docs/m5b-ui-redesign.md` §1 |
| How was the app built, installed and proven? | `docs/m5-monitor-app.md` |
| Why does the transport proof still exist as a separate app? | `docs/m1-probe.md`, `docs/fap-compat.md` |
| What did a specific run produce? | `artifacts/m2/` (`pcmon_unit_latest.txt`, `protocol_parity.json`, `host_snapshot.json`, `host_api_probe.txt`) |

---

## 13. Not done yet

1. **M3 (Strata collectors)** and **M4 (`STATIC` layout)**. Until then the Strata screen shows
   `--` by design.
2. **Autostart.** `pcmon` has to be started by hand (see [§0](#0-start-the-telemetry)); there
   is no service, scheduled task or login item.
3. Small leftovers from the M2 final run, listed in `docs/m2-verification.md` §9.6: GuiSrv free
   stack measured 924 B against the accepted 948 B, DXGI is still unavailable on this PC, and
   styles 2 and 3 were checked with injected frames rather than the live companion.

---

## 14. Environment this project is verified against

| item | value |
|---|---|
| OS | Windows 11 Home `10.0.26300` |
| CPU / RAM | Ryzen 5 7600X (6c/12t) / 31.16 GiB visible |
| GPUs | **RX 9060 XT `DEV_7590`** (the telemetry source) + iGPU `DEV_164E` (must never be the source) |
| GPU stack | driver `32.0.32029.2010`, ADLX runtime **1.5.0.124** |
| Flipper | firmware **1.5.1 = API 88.2**, target f7 (7), ufbt **0.2.6** |
| Host toolchain | Rust **1.99.1** / cargo 1.99.1 (`pcmon` itself has no dependencies); Python **3.12.10** + pyserial **3.5** |
| Ports | `COM3` = CLI (interface 0), `COM4` = monitor (interface 1) |
| Repo note | **not a git working tree**, so hashes are the change detector |
