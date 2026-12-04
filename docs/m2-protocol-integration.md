# M2 - protocol integration: direction audit and width verification

Scope of this document: everything M2 needs to know about the wire before a single
collector exists. It contains the **protocol-direction audit**, the **field-width
verification required by M2 amendment 1**, the **approved availability extension**, and
the **compatibility guards** that keep the M1/M5/M5b evidence admissible.

Status of the code while this document is written: **no wire change has been made.**
`protocol/v1/protocol.json` is still `sha256 dd07c73b571efa13…` and `pc_monitor.c` is
still `cd1894dfc710d873…`, i.e. the accepted M5/M5b evidence still describes exactly the
firmware that is installed on the device.

Machine-readable evidence for everything below: `artifacts/m2/proto_width.json`
(49/49 gates, `verdict: true`), produced by `tools/m2_proto_audit.py`.

---

## 1. Direction audit (the question M2 step 2 asked first)

| type | name | spec direction | firmware reality | payload | who acts on it |
|---|---|---|---|---|---|
| 1 | HELLO | host -> Flipper | parsed inbound: sets `hello_pending` (device answers STATIC + PING) and resets inbound seq accounting (`pc_monitor.c:897-901`) | 0 B | device |
| 2 | STATIC | host -> Flipper | parsed inbound (counter only, `rx_static++`); **also emitted outbound** every 10 s, 44 zero bytes, layout owned by M4 | 44 B | host (counters); device emits it |
| 3 | TELEM | host -> Flipper | **fully decoded inbound** (`pc_monitor.c:847-892`) and **also emitted outbound** at 1 Hz as the placeholder signature | 36 B | device display (inbound); host sink test (outbound) |
| 4 | REQ_SCAN | Flipper -> host | emitted on OK | 0 B | host |
| 5 | PING | either | emitted at 1 Hz with the M5b diagnostic bytes; inbound counted only | 4 B | both |

Frame envelope, CRC and sequence rules (identical in `protocol/v1/protocol.json`, both
`proto.h` copies, `tools/cdc_loopback_test.py` and `pc_monitor.c`): magic `F7 50`,
version 1, `u16` big-endian payload length at offset 4, CRC-8 (poly `0x07`, init `0x00`,
non-reflected) over bytes `[2 .. 5+payload_len]`, overhead 7 B, max payload 64 B.
TELEM frame = 43 B, STATIC frame = 51 B. Sequence numbers are separate 8-bit counters
per direction (`app->tx_seq` outbound, `app->st.last_seq` inbound, reset by HELLO) with
unsigned modular gap math; **staleness is time-based only, never sequence-based**
(`TELEM_STALE_MS = 3000`, `pc_monitor.c:167`).

### Verdict

**The existing protocol already supports PC -> Flipper telemetry.** No new message type,
no direction reversal and no protocol revision is needed. `TELEM` is declared
host->Flipper in the spec and in the frozen header, and the app already decodes
`cpu_x10`, `ram_used_mib`, `ram_total_mib`, `gpu_gfx_x10`, `vram_used_mib`,
`vram_total_mib` and `src_flags` from inbound frames into `MonitorModel`. The M5b UI
gates have been driving that exact path all along (`ui_capture.telem_bytes` at ~5 Hz on
the monitor interface), which is how `12.4/32` and `6` could be asserted on the LCD.

Two directions must **stay** as they are, and M2 treats them as fixed:

* the device's own **outbound** TELEM stays the all-zero, `src_flags == 0x0040`
  placeholder (`emit_telem`, `pc_monitor.c:754`). M5 gate **C3** asserts that every
  outbound TELEM is exactly that. If the app republished host metrics outbound, C3 would
  fail. The comment "M2 replaces the zeros" is therefore superseded: M2 replaces the
  *host's* zeros, not the device's. The comment text will be corrected, the behaviour
  will not.
* screen 2 (Strata) must stay `--` during M2: the host keeps `SRC_FLAG_STRATA_DOWN` set
  and all `strata_*` fields zero. Note `pc_monitor.c:998` derives Strata-VRAM
  availability partly from the **system** `vram_total_mib`, so real VRAM numbers arriving
  is itself a regression risk for screen 2; it gets its own gate in the M2 hardware run.

### What is genuinely missing: per-metric availability

`ui_push_if_changed()` (`pc_monitor.c:972-1010`) derives availability from one shared
freshness tick plus per-value consistency:

```
system_pct_avail(fresh, x10)      = fresh && x10 <= 1000
system_ratio_avail(fresh, u, t)   = fresh && t != 0 && u <= t
```

Consequences, all of which M2 must not inherit:

1. Every field of a frame is assigned unconditionally, so a host with **no GPU value**
   that sends `gpu_gfx_x10 = 0` makes the device display **`0%`** - a fabricated
   measurement. All four metrics also share one tick, so "GPU unavailable while CPU and
   RAM are live" cannot be expressed today, and no existing gate exercises it.
2. A sentinel is not safe as-is: `0xFFFF` is rejected for percentages (`> 1000`) but for
   a used/total pair `0xFFFF/0xFFFF` **passes** `t != 0 && u <= t` and would render
   garbage.
3. The source bits are honest but incomplete: bit 0 means "from **ADL2** PMLog" and bit 2
   means "VRAM from **ADL2**". ADLX is a different library, so those bits must not be
   reused for ADLX data, and no bit currently describes it.

---

## 2. Amendment 1: `src_flags` width, verified before use

Amendment 1 requires the width, serialisation, deserialisation, byte order and
round-trip to be measured, and forbids touching the frozen `proto.h` copies. All 49
audit gates pass. The layer-by-layer result:

| layer | what was verified | where |
|---|---|---|
| canonical spec | `src_flags` is `size: 2` at `offset: 34`, last of 19 fields, no gaps/overlaps, sizes sum to 36 = `telem_payload_len` = the `_Static_assert` literal | `protocol/v1/protocol.json` (W1a-W1j) |
| frozen header (both copies) | `X(src_flags, 34, 2)`; byte-identical copies (`ecb9b6708b2671ec…`); `fap_meta.check_proto` reports 0 problems; only bits 0..7 are claimed, so 8..13 are free | `cdc_probe/proto.h`, `pc_monitor/proto.h` (W2a-W2e) |
| firmware decode | offsets are generated from the X-macro (`PROTO_OFF_##name`); `_Static_assert(PROTO_OFF_src_flags + 2u == TELEM_PAYLOAD_LEN)`; `MonitorModel.src_flags` is `uint16_t`, never `uint8_t`; inbound `app->st.src_flags = be16(p, PROTO_OFF_src_flags)`; `be16()` is `(p[off] << 8) | p[off+1]`; outbound encode writes high byte then low byte; availability helpers take `uint16_t`; **no truncating cast** on the decoded field; placeholder test compares the full 16-bit value | `pc_monitor.c:115-128, 580, 730-732, 758-759, 877, 884, 220-259` (W3a-W3l) |
| host serialisation | spec-driven packers only: the M5b injector and the audit packer produce byte-identical payloads for a high-byte flag; the G1 harness payload is the same 36-byte layout | `ui_capture.telem_bytes`, `cdc_loopback_test.telem_payload` (W6a-W6d) |
| round-trip | 23 explicit vectors incl. `0x0100`, `0x3F00`, `0xFF00`, `0xFFFF` and every single bit 0..15 survive encode -> frame -> three independent parsers -> model decode; 500 random `u16` values survive CRC + decode; byte order is load-bearing (a little-endian read changes the value) | W4a-W4d |
| framing | frame is 43 B, length field is 36 big-endian, CRC covers `[2 .. 5+36]`; a 35-byte TELEM is rejected, a 38-byte TELEM still decodes the first 36 bytes; one flipped payload bit fails CRC instead of being half-applied | W4f-W4h |
| headroom | `RX_RING_SIZE = 512` vs a 43 B inbound frame | `pc_monitor.c:43` (W3k) |
| **hardware receipt** | see §3 - measured on the connected device | D1-D7 |

**Answer: `src_flags` is a 16-bit big-endian field on the wire, is stored as `uint16_t`,
and round-trips with all 16 bits intact. Bits 8-13 are free and usable. No compatible
fallback proposal is needed.**

### Coverage gap this audit found (and closed)

The accepted G1 fuzz only ever exercised the low byte:
`cdc_loopback_test.telem_payload` builds `src_flags` with `rng.randint(0, 255)`, and
sampling 200 of its payloads gives a maximum observed value of `0xFD`. **Bits 8..15 had
never been put on the wire by any accepted gate before this audit.** The claim was true
by construction of the framing, but it had never been tested; `W4a`/`W4d` now test it,
and `D2`/`D3` test it on hardware. `tools/cdc_loopback_test.py` is hash-frozen, so the
gap is documented here rather than "fixed" in the harness.

Also recorded while reading the packers: `ui_capture.telem_bytes` defaults
`strata_state` to **1**, while a naive packer defaults it to 0 - a difference that would
look like a width bug in a diff. M2's host must set that byte deliberately.

Four TELEM fields are carried by the transport but **never decoded by the app**:
`gpu_memact_x10`, `gpu_temp_c16`, `strata_ram_priv_mib`, `strata_disk_100mib`
(15 of 19 decoded). Every field M2 intends to display is decoded. M2 must not assume the
app reads the other four.

---

## 3. Amendment 3: hardware receipt, not "the COM write succeeded"

The audit does not accept a Windows-side write as proof. On the connected device
(monitor interface COM4, CLI COM3) it injects a **one-byte discriminator** and reads the
device's own PING frames, whose `NO_DATA` bit the firmware derives from `ui_last` - what
the screen actually holds (`pc_monitor.c:777-784`), not what the UART received.

Payload A: all metric bytes zero, `src_flags = 0x0040` -> the placeholder signature,
must not open the freshness gate.
Payload B: identical except one byte - offset 34 goes `0x00 -> 0x01`, i.e. **bit 8 of a
16-bit big-endian field** -> must open the gate.
A firmware that truncated `src_flags` to 8 bits would read `0x40` in both cases and keep
the screen at `--`.

Measured on hardware (`device.status: ran`, elapsed 16.8 s):

| gate | result |
|---|---|
| build identification | device emitted 3 TELEM frames, all exactly the M5 placeholder; PING byte[1] `0x3F` (DTR + dual + host + no-data + style 3); baseline `NO_DATA` set in every sample |
| D1 placeholder control | `NO_DATA` set in all 3 PING samples while payload A was streamed |
| **D2 bit 8 lands** | gate opened **0.875 s** after the first `0x0140` frame; `NO_DATA` sequence `[0,0,0]` |
| D3 bits 9-13 land | with `0x3F40` the gate stayed open (`NO_DATA` `[0,0,0]`) |
| D4 control returns | 4.5 s of silence -> `NO_DATA` set again, proving the toggle came from the flags byte and the staleness gate still works |
| D5 CRC-valid receipt | 9 PING samples with bit2 (`host_seen`) set, a flag the device only raises **after** its CRC check passes |
| D6 single-variable control | XOR of payloads A and B is exactly `0x01` at payload offset 34, zero in all other 35 bytes |
| D7 live C3 re-check | the installed build still emits all-zero metrics with flags exactly `0x0040` |

The JSONL wire log planned for the M2 companion is therefore **diagnostic only**: the
acceptance evidence for M2 must combine (a) the device's PING bytes, (b) canvas rasters
decoded with the measured u8g2 mapping, and (c) the companion's own claimed values. A
frame the host wrote but the device never displayed is a failure, not a pass.

---

## 4. The approved extension: presence + source bits, additive only

Bits 8-13 of the existing `src_flags` field. Nothing else on the wire changes: payload
length, field offsets, frame size, CRC and sequence behaviour are untouched.

| bit | macro | meaning |
|---|---|---|
| 8 | `SRC_M2_CPU_PRESENT` | this frame carries a CPU measurement |
| 9 | `SRC_M2_RAM_PRESENT` | this frame carries a RAM used/total pair |
| 10 | `SRC_M2_GPU_PRESENT` | this frame carries a GPU utilisation measurement |
| 11 | `SRC_M2_VRAM_PRESENT` | this frame carries a VRAM used/total pair |
| 12 | `SRC_M2_GPU_ADLX` | the GPU value came from **ADLX** (bit 0 means ADL2 PMLog, so it may not be reused) |
| 13 | `SRC_M2_VRAM_ADLX` | the VRAM value came from **ADLX** (bits 2/3/4 mean ADL2 / DXGI / PDH) |

Semantics the firmware will implement:

1. `available = fresh && !placeholder && presence_bit && value_consistent`.
2. **Legacy fallback:** a frame with none of bits 8..11 set uses today's derived rules
   verbatim. The accepted M5b stimulus sets only `GPU_PMLOG|VRAM_DXGI` = `0x0009`, so
   every existing M5/M5b frame keeps byte-identical behaviour, and re-running those
   gates re-tests the legacy path rather than a new one (gate `W6d`).
3. A conforming M2 host sets at least one presence bit in every measurement frame, and
   sends the exact `0x0040` all-zero placeholder when it has nothing to report. That
   removes the ambiguous all-zero frame instead of hoping it never happens.
4. `0xFFFF` in any metric field is never a measurement (defensive, closes the
   `0xFFFF/0xFFFF` ratio hole).
5. `SRC_FLAG_STRATA_NO_KEY` is never set by the M2 host; `SRC_FLAG_STRATA_DOWN` is always
   set, so screen 2 stays `--`.

Host obligation from amendment 4, in one line: a GPU/VRAM value may only be published
when the adapter is proven to be the discrete RX 9060 XT by PCI identity
(`PCI\VEN_1002&DEV_7590`) **and** a matching DXGI/ADLX LUID; otherwise the metric is
reported unavailable, never taken from the `DEV_164E` iGPU.

Host obligation from amendment 2: ADLX is the preferred source for VRAM **usage**. DXGI
may supply dedicated-memory **capacity**, but the two may only be combined if their
memory accounting is shown to be compatible; PDH `\GPU Adapter Memory(*)\Dedicated
Usage` is an independent diagnostic/fallback, and a substitute source is never used
silently - it is named in the flags (bits 3/4 exist for exactly that) and in the report.

### Why these macros live in `pc_monitor.c`, not in `proto.h`

`fap_meta.check_proto` requires every macro listed in `spec["src_flags"]` to exist as
`#define NAME (1u << n)` in **both** `proto.h` copies, and `cdc_probe/proto.h` is
hash-pinned by M5 gate **F0** while the copies must stay byte-identical. Adding a
`SRC_M2_*` macro to `proto.h` would either break F0 or force a change to a frozen file.
So the M2 bits are declared in `pc_monitor.c` (the app under change) and documented in
`protocol/v1/protocol.json` under a **separate key**:

```json
"src_flags_m2": [
  { "bit": 8,  "c_macro": "SRC_M2_CPU_PRESENT",  "meaning": "M2: this frame carries a CPU measurement" },
  { "bit": 9,  "c_macro": "SRC_M2_RAM_PRESENT",  "meaning": "M2: this frame carries a RAM used/total pair" },
  { "bit": 10, "c_macro": "SRC_M2_GPU_PRESENT",  "meaning": "M2: this frame carries a GPU utilisation measurement" },
  { "bit": 11, "c_macro": "SRC_M2_VRAM_PRESENT", "meaning": "M2: this frame carries a VRAM used/total pair" },
  { "bit": 12, "c_macro": "SRC_M2_GPU_ADLX",     "meaning": "M2: GPU value sourced from ADLX, not ADL2 PMLog" },
  { "bit": 13, "c_macro": "SRC_M2_VRAM_ADLX",    "meaning": "M2: VRAM value sourced from ADLX, not ADL2/DXGI/PDH" }
]
```

`src_flags`, `messages`, `telem_fields`, `frame`, `seq_rules` and `asserts` stay
byte-for-byte as they are. The Phase 0 baseline pins a **hash of exactly that frozen
subset** (`d13dda8be83d582b…`) so any later edit that re-defines one of those keys is
detected mechanically, while M2 remains free to add sibling keys. M4's planned
`cargo run --bin gen_protocol` should fold the M2 bits into the generated header
properly, at which point the frozen probe header is retired with G1's evidence.

### Forward compatibility note (measured)

The inbound guard is `plen >= TELEM_PAYLOAD_LEN`, so a v1 device reading a longer TELEM
still decodes the first 36 bytes and ignores the tail (`W4g`). That is why a payload
extension is survivable - and why M2 deliberately does **not** lengthen the payload: the
presence bits fit in the existing field, and a longer payload would be unverifiable
against the frozen header.

---

## 5. What would break the accepted evidence (and is therefore forbidden)

* Publishing host metrics in the device's outbound TELEM -> breaks M5 gate **C3**.
* Clearing `SRC_FLAG_STRATA_DOWN` or filling `strata_*` -> changes screen 2, which the
  M5b rasters and gate `U*` describe as `--` / `down`.
* Editing `cdc_probe.c`, `cdc_probe/proto.h`, `cdc_loopback_test.py` or `g1_10k.json`
  -> breaks **F0** (all four hashes are pinned).
* Editing `m5_sink_test.py` / `ui_capture.py` to accommodate M2 -> invalidates the M5 /
  M5b gates. M2's own gates live in new files.
* Editing the `src_flags` array or `telem_fields` in the spec -> breaks
  `--check-proto` and the frozen-subset hash.

---

## 6. Next step

Amendment 1 is satisfied, so the extension is cleared for implementation. The next unit
of work applies the `src_flags_m2` block to `protocol/v1/protocol.json` and the presence
logic to `pc_monitor.c` **in one coherent change** (spec-ahead-of-firmware would describe
bits the app ignores), then re-runs `fap_meta.py --check-proto`, this audit, and the M5
gate. Nothing protocol-side has been changed yet. The ADLX question is now settled
**without any download**: the runtime ships with the AMD driver
(`C:\Windows\System32\amdadlx64.dll`, 1.5.0.124 - the name is fixed by `ADLX.h`, it is
not `Adlx.dll`) and the interface headers are vendored in `third_party/adlx/`. RDNA4
feasibility for GPU utilisation and VRAM used/total is measured in
`docs/m2-verification.md` §3A.

Harness rule learned the hard way this session (see `docs/m2-verification.md` §5):
never run `m5_sink_test.py` or `ui_capture.py` without `--json-out artifacts/m2/...`;
their default output paths are accepted evidence paths.
