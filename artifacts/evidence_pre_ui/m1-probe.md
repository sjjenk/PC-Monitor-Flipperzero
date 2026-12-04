# M1 — USB CDC hardware probe (gate G1)

Purpose: prove the USB assumptions the whole project rests on **before** any
dashboard or telemetry code is written. The app under test is
`flipper/applications_user/cdc_probe` — a throwaway probe, not the product.

## Built facts (no hardware needed)

| Fact | Value | How proven |
|---|---|---|
| ufbt / SDK | ufbt **0.2.6**, SDK **1.5.1** (RELEASE channel) | `python -m pip show ufbt`, ufbt SDK deploy log |
| pyserial | **3.5** | `python -m pip show pyserial` |
| App API level | **Target 7, API 88.2** | `ufbt` build tail (`APPCHK`) |
| CDC symbols exported to `.fap` | `furi_hal_cdc_send/receive/set_callbacks/get_ctrl_line_state/get_port_settings`, `furi_hal_usb_set_config/get_config/is_locked`, `usb_cdc_dual`, `usb_cdc_single` all flagged `+` | `targets/f7/api_symbols.csv` in the deployed SDK |
| USB profile switch signature (1.5.1) | `bool furi_hal_usb_set_config(FuriHalUsbInterface*, void*)`, `FuriHalUsbInterface* furi_hal_usb_get_config(void)` | `furi_hal_usb.h` |
| CDC callbacks available | `tx_ep_callback`, `rx_ep_callback`, `state_callback(CdcState)`, `ctrl_line_callback(CdcCtrlLine)`, `config_callback` | `targets/f7/furi_hal/furi_hal_usb_cdc.h` |
| Frame sizes compile in C | `_Static_assert` 36-byte TELEM payload / 43-byte frame / 7-byte overhead / 51-byte STATIC frame | release compile of `cdc_probe.fap` |
| Wire logic self-test | 4/4 (43-byte frame, resync + bad CRC, seq wrap 255->0, 7-byte packet fragmentation) | `python tools/cdc_loopback_test.py --dry-run` |

## Pitfalls found while building (kept in the code as comments)

1. `FuriFlagErrorTimeout == 0xFFFFFFFE` **has our worker flag bits set** — testing
   flag bits without first masking `FuriFlagError` exits the worker thread on the
   very first timeout. Fixed in `probe_worker`.
2. An X-macro accumulator must still be defined when the summing macro is
   *expanded*; `#undef X` right after `#define SUM (0 FIELDS(X))` silently produced
   literal `X(...)` tokens and failed the size assert.
3. `furi_hal_cdc_send()` blocks until the host reads. Sending with DTR low wedges
   the worker forever, so TX is gated on `CdcCtrlLineDTR`.
4. CDC callbacks run in USB interrupt context: they only write one volatile byte and
   set thread flags — no mutexes, no blocking CDC calls.
5. pyserial 3.5 uses `serial.tools.list_ports.comports()`, not `list_comports`.
6. The generator that builds test TELEM payloads initially produced **37** bytes
   (`strata_state` is 1 byte, not 2). The 36-byte assert caught it.
7. `furi_thread_flags_wait()` returning `FuriFlagErrorTimeout` must **not** `continue`
   past the periodic block: the 1 Hz PING and the UI snapshot only ran while the host
   was actively sending (measured: 0 PINGs in a passive window).
8. **Never leave callbacks registered on exit.** `furi_hal_cdc_set_callbacks(if, cb, ctx)`
   stores the pointer in firmware. A `.fap` is unloaded the moment `main()` returns, so
   any callback that lives in the module (including a well-meaning *no-op* struct)
   becomes a dangling pointer, and the next CDC event jumps into freed memory — this is
   what produced the repeated `BusFault` / `MemManage` crash screens when the app was
   closed. `furi_hal_usb_cdc.c` NULL-checks the slot (`if(callbacks[if_num] != NULL)`),
   so the supported detach is `furi_hal_cdc_set_callbacks(MONITOR_IF, NULL, NULL)`.
9. `furi_hal_cdc_send()` is **fire-and-forget** (it ends in `usbd_ep_write()` into one
   endpoint buffer). Back-to-back sends overwrite each other: ~3% of frames never
   reached the host while the device counted every byte as sent (`d0 crc0` on screen).
   The fix is the firmware's own pattern (`cli_vcp.c`): keep **one** `CDC_DATA_SZ`
   packet in flight and pump the next from `tx_ep_callback`. Do **not** implement it as
   a blocking wait inside the send path — blocking there while the host is not reading
   the endpoint hard-faulted the device.
10. A control frame written between echo chunks is consumed as frame bytes and destroys
    exactly one echoed frame (diagnostic: frames-missing == PINGs-sent, 29/1000). PING
    is therefore only emitted when the link has been idle in both directions for
    `PING_IDLE_MS`.
11. Windows' SetupAPI cache (and therefore pyserial's `comports()`) lags a profile
    switch by seconds; `Get-PnpDevice` can lag longer. The harness takes `--port COMx`
    to bypass discovery and tests port presence by opening it, not by re-enumerating.
12. `ufbt deploy|launch` refuses to run while the probe holds dual CDC
    ("More than one Flipper is attached"). Close the app first
    (`python tools/flipper_cli.py "loader close"`), then deploy.

## Build

```powershell
cd c:\Dev\flipper\monitor\flipper\applications_user\cdc_probe
ufbt mode=release        # -> dist\cdc_probe.fap
```

## Deploy + run on the Flipper

```powershell
cd c:\Dev\flipper\monitor\flipper\applications_user\cdc_probe
ufbt deploy                     # copies cdc_probe.fap to /ext/apps/GPIO
```
Then on the Flipper: **Apps -> GPIO -> PC Link Probe**.

> Prefer `ufbt deploy` + starting the app from the Flipper screen over
> `ufbt launch`. `launch` drives the app over the CLI interface, and switching the
> USB profile to `usb_cdc_dual` re-enumerates **both** CDC interfaces, so the launch
> console drops by design. That drop is not a failure signal.

On success Windows enumerates **two** serial ports for `VID_0483&PID_5740`:
interface 0 = CLI/qFlipper, interface 1 = monitor (this app). COM numbers are
assigned by Windows and must never be hard-coded.

## Screen reference

```
PC LINK PROBE
if1 dual  DTR:1 RTS:1     usb_cdc_dual active + host has the port open
rx 430000B f10000         bytes received / valid frames parsed
tx 430000B m10005 d0      bytes sent / TX calls / bytes dropped (DTR was low)
crc0 rsy0 len0            CRC failures / magic resyncs / bad length headers
gap0 loss0 dup0           seq gaps, frames lost, duplicates (modular math)
[BACK]exit [UP]ping       DOWN resets the counters
```

## Running the gate

```powershell
cd c:\Dev\flipper\monitor
python tools/cdc_loopback_test.py --list              # enumeration evidence
python tools/cdc_loopback_test.py                     # full gate (L1..L5)
python tools/cdc_loopback_test.py --skip-volume       # quick pass, 200 frames
python tools/cdc_loopback_test.py --port COM4 `
    --frames 10000 --restore-check --json-out g1.json # the reference run
python tools/cdc_loopback_test.py --restore-check     # L6, exit the app when asked
```

L6 does not need a button press: while it waits, exit the app from the other side with
`python tools/flipper_cli.py "loader close"`.

## Gate G1 checklist (all must be ticked on real hardware)

| # | Check | Automated? |
|---|---|---|
| L1 | two CDC interfaces enumerate; exactly one speaks our protocol; the other answers as a CLI prompt (qFlipper path alive) | yes |
| L2 | HELLO echoed byte-exactly + probe answers PING | yes |
| L3 | 10,000 frames round-trip, 0 mismatched batches, no unexplained CRC errors (L5 injects one bad frame on purpose, so the check is a budget of 1) | yes |
| L4 | unsolicited PING frames at ~1 Hz, payload exactly 4 bytes | yes |
| L5 | garbage prefix, truncated frame, bad CRC, back-to-back frames: byte-exact echo, no bytes lost, parser still alive | yes |
| L6 | after BACK, the monitor COM port disappears (USB profile handed back) | yes, `--restore-check` |
| V1 | on-screen `crc0 rsy0 len0` and `gap0 loss0 dup0` stay 0 after L3 (no phantom loss across seq wrap) | visual |
| V2 | qFlipper still connects while the probe app runs (interface 0 untouched) | manual |
| V3 | Flipper does not crash/reboot during the run | visual |

G1 is only marked complete when L1-L6 + V1-V3 pass on the device. Until then the
transport is reported as **unverified**, regardless of the software results above.

## Gate G1 result — PASS (2026-12-02, hardware)

Device `FLIP_IR0TEG` (uid `3DA78D0127E18000`), firmware **1.5.1**, SDK 1.5.1, ufbt 0.2.6.
Command: `python tools/cdc_loopback_test.py --port COM4 --frames 10000 --batch 8
--restore-check --json-out g1_10k.json` → `G1 SUMMARY: 7/7 checks passed -> PASS`.

| # | Result |
|---|---|
| L1 | two CDC interfaces on `VID_0483&PID_5740`; `MI_00` answered as CLI, `MI_02` spoke the protocol |
| L2 | HELLO echoed byte-exactly, PING returned |
| L3 | **10,000 frames, 0 mismatched batches, 40.9 s = 245 frames/s (10.3 KiB/s)**, `rx_bytes=430375` |
| L4 | unsolicited PING frames, payload exactly 4 bytes |
| L5 | hostile streams byte-exact (`rx=313 expected=313`, 0 buffered), probe still alive after garbage/truncation/bad-CRC/back-to-back |
| CRC | 1 error, which is the injected one — no link-level corruption |
| L6 | monitor port gone after the app exited (verified by open attempt, not by the stale enumeration cache); CLI/qFlipper path on interface 0 kept working throughout |
| V3 | no crash screen; uptime ran past 15 min across rebuilds, deploys and full runs |

Throughput for M2 planning: a single packet in flight at 64 bytes gives ~245 frames/s
(10.3 KiB/s) round-trip; that is the ceiling of this naive loopback, not of the wire.
Two things were fixed on the way to PASS and are now load-bearing in the app: the
`NULL` callback detach on exit (pit 8) and the single-packet TX pump (pit 9).

## Status: frozen (M5 onwards)

`cdc_probe` is kept exactly as it was when gate G1 passed and is **not** developed
further. It is the reference implementation for the USB-CDC transport, and the product
app now lives in [m5-monitor-app.md](m5-monitor-app.md)
(`flipper/applications_user/pc_monitor`).

Frozen baseline (re-checked automatically by `tools/m5_sink_test.py` check F0 before
that gate will even run):

| File | sha256 (first 16) |
|---|---|
| `flipper/applications_user/cdc_probe/cdc_probe.c` | `5313f75f1ff30b89` |
| `flipper/applications_user/cdc_probe/proto.h` | `ecb9b6708b2671ec` |
| `tools/cdc_loopback_test.py` | `b737907523a93486` |
| `g1_10k.json` | `829c25c2497c2075` |

Regression re-run on 2026-12-02 with the unchanged harness
(`python tools/cdc_loopback_test.py --frames 10000 --batch 8 --restore-check
--json-out g1_regression_10k.json`) after `pc_monitor` was added:
**7/7 PASS**, `10000 frames, 0 mismatched batches, 40.8 s = 245 frames/s`,
`rx_bytes=430375`, monitor port restored on exit. All four hashes above still match.

Two rules follow from this:

1. The M5 app must not modify anything in `cdc_probe/` — it reuses the proven code by
   copying it, and `proto.h` is kept byte-identical (enforced by
   `python tools/fap_meta.py --check-proto`).
2. The M5 host-side gate is a separate file (`tools/m5_sink_test.py`), because the
   frozen harness asserts echo behaviour that the product app deliberately does not have.

Why the product app exists at all: the third-party catalog app that was installed here
(`pc_monitor_usb.fap`) is stamped **API 87.1** and is refused by firmware 1.5.1
(API 88.2) with "Outdated App" — see [fap-compat.md](fap-compat.md).
