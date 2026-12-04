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
* the **`SRC_FLAG_*` presence bits for bits 8..13 are not emitted yet** - a partially
  unavailable metric still encodes as 0 in those fields, which is why the presence-bit work
  is still open;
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

`cargo test -- --test-threads=1`: **73 passed, 0 failed** (`artifacts/m2/pcmon_unit_latest.txt`,
2026-12-03). Coverage by module: availability 8, ADLX 2, CPU 6, DXGI 5, GPU 1, mem 4,
PDH 9, vram 2, proto 14, service 4, snapshot 6, wirelog 4, transport 2, win 5, JSON
escaping 1. Host-touching
tests either assert a sane reading or print the API status and pass; none can fail merely
because a machine lacks a feature, and none fabricates a value to make itself pass.
