# M2 - host telemetry architecture (`pcmon`)

What runs on the Windows host, how a number becomes a frame, and which gate proves each
claim. Measured host: Windows 11 Home `10.0.26300`, Ryzen 5 7600X, 31.16 GiB, RX 9060 XT
(`DEV_7590`) - the full environment table is `docs/m2-verification.md` §2.

Crate: `pcmon/` - **zero third-party dependencies** (`pcmon/Cargo.toml`, `[dependencies]`
empty). std plus direct Win32 and ADLX C ABI calls, so the supply chain stays auditable
and the only runtime requirement beyond the OS is `amdadlx64.dll`, which the AMD driver
installs.

## 1. Module responsibilities

| module | job | failure behaviour |
|---|---|---|
| `pcmon/src/proto.rs` | v1 wire format: field table, offsets, CRC-8, packer, byte-stream parser, placeholder | refuses oversized payloads and short TELEM, resyncs one byte forward on CRC failure |
| `pcmon/src/bin/gen_protocol.rs` | regenerate or **check** the C headers against `proto.rs` | non-zero exit on any mismatch; `--check` is the gate |
| `pcmon/src/availability.rs` | the "send it or don't" gate: `Availability<T>` = live value + named source, or a named reason | rejects sentinels, bad pairs, out-of-range and non-finite values |
| `pcmon/src/win.rs` | raw Win32 FFI: static `kernel32`, runtime-loaded `amdadlx64.dll`, `pdh.dll`, `dxgi.dll` | a missing DLL is an `Err` naming the DLL, never a panic |
| `pcmon/src/collect/*` | one collector per metric (`cpu`, `mem`, `gpu`, `vram`, plus `adlx`, `pdh`, `dxgi` backends) | each collector fails independently; no collector can cancel another |
| `pcmon/src/snapshot.rs` | the shared `Arc<Mutex<Snapshot>>` the sampler writes and the sender reads | every metric field carries source **or** reason |
| `pcmon/src/transport.rs` | COM open/DTR/send/receive, reopen on failure, sequence advances only on success | a missing port is an error string, and the loop keeps collecting |
| `pcmon/src/wirelog.rs` | JSONL diagnostic mirror | refuses to write a multi-line payload |
| `pcmon/src/service.rs` | 1 Hz loop: collectors -> snapshot -> transport, plus the evidence summary | a fully-down tick still emits the liveness placeholder |

## 2. The availability rule (amendment 2 in force)

A metric is sent only if the collector produced a value that passes
`availability.rs`. Rejected and reported instead of sent:

* `0xFFFF / 0xFFFF` - the sentinel that **passes** the frozen firmware's
  `total != 0 && used <= total` check (`artifacts/m2/proto_width.json` finding 6), so the
  host refuses it rather than relying on the device to notice;
* `used > total`, `total == 0`;
* utilisation outside `0..=100 %`;
* non-finite floats;
* values that would wrap the wire field (a 100 GiB pair cannot be squeezed into `u16` MiB -
  `collect::mem::tests::a_16_gigabyte_card_fits_the_wire_field_but_a_100_gigabyte_one_does_not`).

Scaling is x10, i.e. `100 % -> 1000`, not `10000`. Every live value names its source
(`GetSystemTimes`, `GlobalMemoryStatusEx`, `ADLX`); every down value names a reason
(`warming-up`, `not-present: ...`, `api-failed: ...`). Nothing is estimated, substituted or
defaulted to zero to keep a frame "looking fine".

## 3. Loop and emission state

`service.rs` samples at 1 Hz (`--interval`), collects each metric separately, and sends one
TELEM per tick when a port is open. `--duration` bounds a `sample` run; `run` is the
long-lived form.

Current M2 emission state, stated as it is:

* the four M2 metric values (CPU %, RAM used/total, GPU %, VRAM used/total) are produced
  and packed;
* the **M2 presence bits (`src_flags_m2`, bits 8..13) are emitted** and honoured by the
  firmware (§9); an unavailable metric is no longer encoded as a number at all;
* a snapshot with **no** live metric encodes exactly the M5 liveness placeholder, which
  `tools/m5_sink_test.py::check_placeholder` requires (`payload[1:34]` all zero). That
  invariant is asserted in `snapshot::tests::all_down_means_the_frame_is_the_liveness_placeholder`
  and `service::tests::a_fully_down_snapshot_encodes_as_the_liveness_placeholder`, and the
  converse - a partially live frame must never be mistaken for the placeholder - in
  `service::tests::a_partially_live_frame_is_never_mistaken_for_the_placeholder`.

## 4. Protocol parity is a hard gate

`gen_protocol.rs --check` parses the two frozen C headers and compares them with
`proto.rs`: magic/version, envelope sizes, max payload, the 19-field TELEM table, TELEM and
STATIC lengths, message types, the frozen `SRC_FLAG_*` bits, the `_Static_assert` literals,
and byte-identity of the two `proto.h` copies.

```
cargo run --quiet --manifest-path pcmon/Cargo.toml --bin gen_protocol -- --check \
  --json-out artifacts/m2/protocol_parity.json
=> protocol parity: 19/19 gates
```

Independent confirmation from the existing harness:
`python tools/fap_meta.py --check-proto` -> `PROTO OK (2 header(s))`, both `proto.h`
copies `sha256=ecb9b6708b2671ec`.

Parser rules exercised by unit tests: round-trip, garbage tolerance, CRC corruption resync,
partial frame left in the buffer, `seq` arithmetic across the 8-bit wrap.

## 5. Evidence files and how to regenerate them

Every host run writes where it is told to write; accepted evidence paths are never touched
implicitly (the rule recorded in `docs/m2-verification.md` §5).

| artifact | command |
|---|---|
| `artifacts/m2/pcmon_unit_latest.txt` | `cargo test --manifest-path pcmon/Cargo.toml -- --test-threads=1` |
| `artifacts/m2/protocol_parity.json` | `gen_protocol -- --check --json-out ...` (see §4) |
| `artifacts/m2/host_snapshot.json` | `pcmon sample --duration 6000 --json-out ... --wire-log artifacts/m2/pcmon_wire.jsonl` |
| `artifacts/m2/host_snapshot_pdh_instance.json` | same plus `--pdh-instance luid_0x00000000_0x000159E1_phys_0` |
| `artifacts/m2/pdh_bogus_instance_rejected.json` | same with a bogus `--pdh-instance` - proves the operator error path |
| `artifacts/m2/frozen_baseline.json` | `python tools/m2_baseline.py` |

`host_snapshot.json` shape: `ticks`, `sent`, `send_failures`, `reconnects`, `errors`
(`link`/`adlx`/`pdh`/`dxgi`, each `null` or a spelled-out string), and `final_snapshot`
with per-metric `{available, value, source, reason}`, the PnP `gpu_identity`,
`adlx_version`, `cross_check`, `live_metrics`.

## 6. JSONL discipline (measured incident, 2026-12-03)

Two host-output defects were found by parsing the artifacts instead of eyeballing them, and
both are now covered by tests:

1. **Tuple `Debug` leaking into JSON** - pair metrics printed as `(979, 16304)`, which is
   not JSON. Pairs are now JSON arrays; `snapshot::tests::json_output_uses_json_values_not_rust_debug`.
2. **Pretty-printed snapshot inside a wire-log record** - one record spanned several lines,
   so `pcmon_wire.jsonl` failed `json.loads` at the second line. `Snapshot::to_json()` is
   now single-line (`snapshot::tests::to_json_stays_on_one_line_for_the_wire_log`) and
   `WireLog::record` rejects a payload containing a raw newline and says so in the note
   (`wirelog::tests::a_multi_line_payload_is_rejected_and_says_so`,
   `wirelog::tests::sample_records_stay_on_one_line_each`).

Windows strings make this sharp: PnP ids and PDH counter paths contain backslashes, so
every string goes through `json_string` / `json_escape` (`lib.rs`), asserted in
`tests::backslashes_and_quotes_are_escaped_for_the_evidence_files`.

Post-fix validation, both files parse:

```
pcmon_wire.jsonl        8 lines, kinds: note, sample
pdh_instance_wire.jsonl 6 lines
host_snapshot.json      live_metrics 4
```

The wire log stays **diagnostic only**: every file begins with a marker line saying so, and
no acceptance gate reads it. Device-side proof (rasters, PING bytes) remains the acceptance
path - see `docs/m2-protocol-integration.md` §3 and amendment 3.

## 7. CLI

```
pcmon sample|run [--com COM4] [--baud 9600] [--interval 1000] [--duration 30000]
      [--json-out PATH] [--wire-log PATH] [--device DEV_7590] [--device-id 0x7590]
      [--pdh-instance luid_...] [--no-pdh]
```

`--json-out` is mandatory for evidence runs. `--pdh-instance` is the only way to bind the
PDH cross-check on this host, and using it is a documented judgement call, not a default -
reasoning in `docs/m2-hardware-collectors.md` §4.

## 8. Test inventory

`cargo test -- --test-threads=1`: **103 passed, 0 failed** at the 2026-12-04 final integration
(`artifacts/m2/final_20261204/final_cargo_test.txt`). The 2026-12-03 baseline of **73** is
preserved: all 73 still exist and pass, with one deliberate supersession -
`service::tests::a_partially_live_frame_is_never_mistaken_for_the_placeholder` used to assert
that a live 0 % CPU encoded exactly like the placeholder (the documented trade-off while the
presence bits were not emitted); it now asserts the stronger property that holds with them.
The 30 new tests: 10 in `proto.rs` (Phase 1 width + extension rules) and 20 in `service.rs`
(t1-t17 encoding matrix, `--disable`, two link-retry tests). The 2026-12-03 breakdown below is
the baseline. Coverage by module: availability 8, ADLX 2, CPU 6, DXGI 5, GPU 1, mem 4,
PDH 9, vram 2, proto 14, service 4, snapshot 6, wirelog 4, transport 2, win 5, JSON
escaping 1. Host-touching
tests either assert a sane reading or print the API status and pass; none can fail merely
because a machine lacks a feature, and none fabricates a value to make itself pass.

## 9. Final integration (2026-12-04): availability extension and live link

Evidence: `artifacts/m2/final_20261204/` (host-only and device-connected results are kept
apart, see `docs/m2-verification.md` §9).

### 9.1 Protocol extension `src_flags_m2` (additive)

`protocol/v1/protocol.json` gains a sibling key `src_flags_m2`. The frozen `src_flags` array,
both `proto.h` copies (`ecb9b6708b2671ec`, byte-identical) and the frozen-subset hash
(`d13dda8be83d582b`) are unchanged; only the whole-file hash moved
(`dd07c73b571efa13` -> `63f09db45bde5bc8`) because a key was added.

| bit | name | meaning |
|---|---|---|
| 8 | `SRC_M2_CPU_PRESENT` | `cpu_x10` is a measurement (0 is a real 0 %) |
| 9 | `SRC_M2_RAM_PRESENT` | `ram_used_mib` / `ram_total_mib` are a measurement |
| 10 | `SRC_M2_GPU_PRESENT` | `gpu_gfx_x10` is a measurement (0 is a real 0 %) |
| 11 | `SRC_M2_VRAM_PRESENT` | `vram_used_mib` / `vram_total_mib` are a measurement |
| 12 | `SRC_M2_GPU_ADLX` | GPU value came from ADLX (informational, needs bit 10) |
| 13 | `SRC_M2_VRAM_ADLX` | VRAM pair came from ADLX (informational, needs bit 11) |

Width 16 bits, big-endian (bits 8..15 = payload offset 34, bits 0..7 = offset 35). Direction
host -> Flipper only. Frame layout, payload size (36), frame size (43), CRC-8 and coverage,
message types and sequence rules are untouched.

Compatibility rules (normative text is in `protocol.json`):

* **M2 frame** = any of bits 8..13 set. **Legacy frame** = none set; it keeps the exact
  M5/M5b availability behaviour (presence bits are not consulted).
* M2 frame: a metric is available only if its own presence bit is set **and** the existing
  range / consistency check passes **and** neither value is `0xFFFF`. No presence bit implies
  another; an absent metric's bytes are zero and meaningless.
* Source bits never grant availability. A source bit without its presence bit is a
  contradiction and the metric is treated as absent.
* `SRC_FLAG_STRATA_NO_KEY` is never used for an unavailable system metric;
  `SRC_FLAG_STRATA_DOWN` stays set while there is no Strata telemetry; bits 14..15 are reserved.
* No valid metric at all -> the byte-exact M5 liveness placeholder (unchanged).
* A pre-M2 receiver reads the whole u16 but only tests the low byte and equality with
  `SRC_FLAG_STRATA_DOWN`, so an M2 frame is never mistaken for the placeholder there.

Parity: `gen_protocol -- --check` is now **23/23** (the original 19 plus M2a-M2d: spec bit
positions and names, 16-bit width, `proto.rs` constants, frozen headers free of `SRC_M2_`).

### 9.2 Per-metric source and availability on the wire

| metric | source | presence bit | source bit | goes absent when |
|---|---|---|---|---|
| CPU % | `GetSystemTimes` | 8 | - | warm-up, counter reset, `idle > total`, > 100 %, `--disable cpu` |
| RAM used/total | `GlobalMemoryStatusEx` | 9 | - | zero total, `used > total`, `0xFFFF`, > u16 MiB, `--disable ram` |
| GPU % | ADLX `GPUUsage`, pinned to `DEV_7590` | 10 | 12 | first-sample discard, ADLX absent / unsupported / wrong adapter, `--disable gpu` |
| VRAM used/total | ADLX `GPUVRAM` + `TotalVRAM` | 11 | 13 | same as RAM plus ADLX failures, `--disable vram` |

`Service::telem_from` re-validates every value at encode time, so a bad number upstream
becomes "absent", never a frame. `pcmon --disable cpu,ram,gpu,vram` reports the named metrics
unavailable with the reason `operator-disabled` (hardware gate C6 through the real host path).

### 9.3 Firmware receiver (`pc_monitor.c` only)

The six macros are defined locally with a comment explaining why the frozen header is not
touched. `system_pct_avail` / `system_ratio_avail` take `(fresh, m2, src_flags, present, ...)`:
legacy frames take the old path unchanged; M2 frames add the presence bit and the `0xFFFF`
rejection on top of the unchanged range checks, freshness gate (`TELEM_STALE_MS = 3000`) and
placeholder rule. `UiState`, layout, input handling, threads and the 4 KiB stack are not
changed. Strata availability still comes only from `strata_metric_avail` /
`strata_ratio_avail` (health flags); the Strata VRAM ratio still reads the system
`vram_total_mib` as its denominator because the protocol has no Strata VRAM total field, and
isolation holds because `SRC_FLAG_STRATA_DOWN` is set: proved on hardware by C11.
`proto::system_availability` is the Rust mirror of these rules, used by the host tests.

### 9.4 Link behaviour fixed during hardware gate C13

Hardware test C13 found a real defect in the companion (not in the firmware): after the USB
cable was pulled, `Service::run` only called `publish` while a link existed; the first failed
send dropped the link and nothing ever called `ensure_link` again, so the companion kept
sampling but never reconnected (`live_unplug_attempt2_FAIL_*`). `run` now services a
configured port every tick (`pump_link`), also drops the handle on a read error, and counts a
real reconnect. Tests: `a_configured_but_absent_port_is_retried_every_tick_and_never_panics`,
`no_port_configured_means_pump_link_is_never_asked_to_open_anything`. Re-test on hardware:
TX gap 30.0 s, `port COM4 reopened, HELLO sent`, device PINGs `host_seen=1 NO_DATA=0` again,
numbers back within ~1-2 s (user-observed).
