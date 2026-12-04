# M2 - verification log

Running record for M2 (live Windows telemetry -> the existing PC Monitor dashboard).
Each section states what was measured, by which command, and which artifact holds the
raw data. Nothing in this file is a claim without a matching artifact.

Amendment status of the four required plan amendments:

| # | amendment | status | evidence |
|---|---|---|---|
| 1 | verify `src_flags` width / serialisation / deserialisation / endianness / round-trip before using bits 8-13 | **done, 16-bit confirmed** | `artifacts/m2/proto_width.json` (49/49), `docs/m2-protocol-integration.md` §2 |
| 2 | ADLX preferred for VRAM usage; DXGI capacity only if accounting is compatible; PDH as diagnostic/fallback; never substitute silently; name the source of every displayed value | **adopted and implemented in `pcmon`** | `docs/m2-hardware-collectors.md` §0-§4 (source policy + measured provider limits); `artifacts/m2/host_snapshot.json` - all four metrics live with `source` named; `artifacts/m2/pcmon_unit_latest.txt` (availability gate tests). The `host_collector.json` name in the earlier row is superseded by `host_snapshot.json` |
| 3 | hardware-side verification of receipt/CRC/parse/display; JSONL wire log is diagnostic only | **first slice done on hardware (D1-D7)**; full display-level gate pending | `proto_width.json.device`, §3 of the protocol doc |
| 4 | discrete-GPU identity: require `DEV_7590` + matching DXGI/ADLX LUID, never the `DEV_164E` iGPU | **adopted; ADLX-side pin enforced in code; the DXGI half of the chain is unavailable on this host** | `docs/m2-hardware-collectors.md` §5-§6 - `gpu_identity` recorded in every snapshot, `IdentityMismatch` instead of a number if the pin is off; `artifacts/m2/host_api_probe.txt` for the DXGI `E_NOINTERFACE` matrix |

---

## 1. Phase 0 - frozen-file and accepted-gate baseline

Command: `python tools/m2_baseline.py` (new, read-only). Raw output:
`artifacts/m2/frozen_baseline.json`; the pre-M2 snapshot is kept separately as
`artifacts/m2/frozen_baseline_pre_m2.json`. The repo is **not a git work tree**, so
hashes are the only change detector here.

### Files M2 must not change (pinned through `m5_sink_test.FROZEN`, imported not copied)

| file | sha256 (full) | state |
|---|---|---|
| `flipper/applications_user/cdc_probe/cdc_probe.c` | `5313f75f1ff30b89c10618b40a51b4eea96bb471d8d1bc61cd1303db81022b3a` | match |
| `flipper/applications_user/cdc_probe/proto.h` | `ecb9b6708b2671ec65d55710b48b4eda41941f39b6312add1b4229d6a730478a` | match |
| `tools/cdc_loopback_test.py` | `b737907523a934864a9028490a833a8900e202bfac4d75aa20c9c5a4c21536e1` | match |
| `g1_10k.json` | `829c25c2497c2075f135cce21ac4916b790fb55893210535758eb7bf44e4c828` | match |

`flipper/applications_user/pc_monitor/proto.h` is `ecb9b6708b2671ec…` - byte-identical to
the probe copy, which `fap_meta.py --check-proto` enforces and this baseline records.

### Files M2 will change, and the state they are in now

| file | sha256 | bytes | meaning of a change |
|---|---|---|---|
| `flipper/applications_user/pc_monitor/pc_monitor.c` | `cd1894dfc710d873b4914f81179dd1280375977844e6b3b52b8c816d48768687` | 78,555 | firmware under M2 change (expected to move) |
| `protocol/v1/protocol.json` | `dd07c73b571efa13121f2bfb9b21c8f69d8a6dace0ca0926b67a78e4d5bb1c17` | 5,345 | M2 may only **add** keys; frozen-subset hash below |
| `flipper/applications_user/pc_monitor/application.fam` | `32473912068c9ad622463f1d1db40f47ef92a333fd8f8d1149a37755f85563ed` | 1,104 | stack/metadata, expected to stay 4 KiB |
| `tools/m5_sink_test.py` | `4e4827e97287a4182aef6c2c7fd7b087298abb47a45d06a563fae2bfbfb9f320` | 23,831 | M5 harness - never edited to make M2 pass |
| `tools/ui_capture.py` | `9db8bae8db8ddceb88ee013c054fb11b98bfd13c7c6d88233957e5a4200aa6bc` | 66,036 | M5b harness - never edited to make M2 pass |
| `tools/fap_meta.py` | `66acf7a1697da8c12f999205fdeea48eb51c180bf9d41293eb8b3ea2810c326f` | 14,605 | protocol conformance checker |
| `g1_final.json` / `g1_full.json` / `g1_regression_10k.json` | `ca64e63d933f4de7…` / `ac0b607684255224…` / `8aa5ca2f4cc44b85…` | 330 / 329 / 330 | G1 evidence |
| `m5_ui.json` | `02697d76eaa9086a5bda90b763cf7192d79f0b6e1a59fbbf80cb785617da6c07` | 503,790 | M5b accepted evidence |
| `artifacts/screens/ui_capture.json` | `7ccc93340b64952b4052143dbd5898b3b4ed4a067ef4a0c230b0410a47337a9e` | 460,548 | M5b raster gate summary |
| `m5_sink.json` | `742f95383bcacba7…` (see §5) | 3,132 -> 3,132 | M5 accepted evidence; regenerated 2026-12-03 |

`protocol/v1/protocol.json` frozen-subset hash (the keys `spec, version, frame,
messages, telem_payload_len, telem_fields, static_payload_len, static_layout_status,
src_flags, ping_payload_len, seq_rules, asserts`, canonicalised with sorted keys):
`d13dda8be83d582b05d249a8cbccac41972905d7a7f89ca43af9337c84696c7b`. Any M2 edit that
changes one of those keys changes this hash.

### Accepted gate counts, read out of the evidence files (not from memory)

| evidence | gates | failing |
|---|---|---|
| `m5_sink.json` | 13/13 | none (re-run today, see §5) |
| `m5_ui.json -> /ui_capture` | **52/53** | `U11 drawing thread free stack >= 1200 B (app-reported)` - the one deliberate, documented M5b failure |
| `artifacts/screens/ui_capture.json` | 52/53 | same single gate |
| `g1_10k.json` and the other G1 records | 7/7 style summaries, unchanged | none |

Host-only harness selftests re-run today: `m5_sink_test.py --selftest-only` -> F0 + C0
2/2; `ui_capture.py --selftest-only` -> T1..T7 7/7 (raster decode at the measured u8g2
mapping, `UITXT` pairing, wedge table).

---

## 2. Host and hardware environment recorded for the collector work

| item | value |
|---|---|
| OS | Windows 11 Home `10.0.26300` (build 26300) |
| CPU | AMD Ryzen 5 7600X, 6 cores / 12 logical, 4701 MHz base |
| RAM | 33,460,924,416 B = 31.16 GiB visible |
| discrete GPU | **AMD Radeon RX 9060 XT**, driver `32.0.32029.2010`, driver date 2026-11-19 |
| integrated GPU | AMD Radeon(TM) Graphics, driver `32.0.21045.29003` (must never be the telemetry source) |
| virtual displays | Parsec Virtual Display Adapter `0.45.0.0`, Meta Virtual Monitor `5.3.57.114` |
| WMI caveat | `Win32_VideoController.AdapterRAM` reports **4,293,918,720 B (~4.29 GB) for a 16 GB card** - the 32-bit overflow. VRAM totals must come from ADLX/DXGI, never WMI |
| toolchain | `rustc 1.99.1`, `cargo 1.99.1`; expected firmware SDK 1.5.1 / API 88.2 (enforced by `fap_meta.py --require-api/--require-target`) |
| host script runtime | Python 3.12.10, pyserial 3.5 |
| ports | COM1, COM3 (CLI / interface 0), COM4 (monitor / interface 1) |
| screens | `artifacts/screens/` holds 16 ASCII raster dumps + `ui_log.txt`; **no PNGs** - the M5b raster evidence is byte dumps plus the 503 KB `m5_ui.json` report |
| git | not a repository |

ADLX runtime **is** installed by the AMD driver: `C:\Windows\System32\amdadlx64.dll`
1.5.0.124 (and `amdadlx32.dll` in `SysWOW64`). The earlier line in this section said no
standalone ADLX existed - that was measured against the wrong file name (`Adlx.dll`); the
ADLX DLL name is fixed by `SDK/Include/ADLX.h` as `amdadlx64.dll` / `amdadlx32.dll`.
See §3A for what was then measured on it. AMDChat's bundled `ADLX.pyd` (1,789,440 B,
pybind11) is not used.

---

## 3. Protocol-width audit (amendment 1)

Command: `python tools/m2_proto_audit.py` (new). Artifact:
`artifacts/m2/proto_width.json` - **49/49 gates, `verdict: true`, `device.status: ran`.**
Layer-by-layer claims and the firmware lines they come from are in
`docs/m2-protocol-integration.md` §2-§3; the hardware discriminator result (gate opened
**0.875 s** after the first `src_flags = 0x0140` frame, `0x3F40` keeping it open,
staleness closing it, PING `host_seen` proving CRC-valid receipt, and the two payloads
differing in exactly one byte at offset 34) is in `proto_width.json -> device.phases`.

Findings worth carrying into the implementation:

1. Bits 8..15 had never been exercised by any accepted gate: `cdc_loopback_test.telem_payload`
   fuzzes `src_flags` with `randint(0, 255)`; the sampled maximum over 200 payloads is
   `0xFD`. The audit's 500-value `u16` fuzz and the hardware discriminator close that gap.
2. `plen >= TELEM_PAYLOAD_LEN` means a v1 device tolerates a **longer** TELEM and reads
   the first 36 bytes. A payload-length extension would be survivable but unverifiable
   against the frozen header, so M2 does not use it.
3. Four TELEM fields are transport-only and never decoded by the app
   (`gpu_memact_x10`, `gpu_temp_c16`, `strata_ram_priv_mib`, `strata_disk_100mib`).
4. `ui_capture.telem_bytes` defaults `strata_state` to 1; an M2 packer that defaults it to
   0 would diff against the M5b harness for a reason unrelated to the change.
5. The inbound RX ring is 512 B against a 43 B frame, and the app's comment already
   assumes a host rate of ~2 Hz, so 1 Hz TELEM plus 1 Hz PING is inside the design.
6. `0xFFFF` in a used/total pair currently **passes** `total != 0 && used <= total`, so
   the sentinel idea is unsafe without the presence bits - one of the reasons the
   extension was chosen.

---

## 3A. ADLX runtime feasibility (host only - no Flipper involved)

Question answered here: can ADLX actually supply GPU utilisation and VRAM used/total for
the discrete adapter on this RDNA4 machine. Throwaway ctypes probe over the ADLX **C** API
(`pVtbl` structs of function pointers - no compiler on this host), plus an independent
PDH read of the same quantities inside every sample:

| command | artifact |
|---|---|
| `python artifacts/adlx_probe.py artifacts/m2/adlx_env.json` (idle) | `artifacts/m2/adlx_env.json` |
| `python artifacts/adlx_probe.py artifacts/m2/adlx_env_load.json` (WPF blur window up) | `artifacts/m2/adlx_env_load.json` |
| `python artifacts/adlx_probe.py artifacts/m2/adlx_env_load_dgpu.json` (`GpuPreference=2` for the loader) | `artifacts/m2/adlx_env_load_dgpu.json` |
| `python artifacts/adlx_summary.py <files>` | the table below |

Diagnostics, not gates: no device involvement (COM4 absent throughout), and no accepted
evidence file moved. `artifacts/adlx_probe.py`, `artifacts/adlx_load.ps1` and
`artifacts/adlx_summary.py` are explicitly not shipped tooling.

### What is installed, and what the "SDK download" actually is

| item | measured |
|---|---|
| runtime | `C:\Windows\System32\amdadlx64.dll` **1.5.0.124**, 5,237,912 B, sha256 `cfbd18a36e905214fb3e31fd2b272ac0718c77fc2788c52eb90d5fcce23ac6ab`; `amdadlx32.dll` 4,810,400 B in `SysWOW64` |
| origin | driver package: `DriverStore\FileRepository\u0206089.inf…\B026794` carries 1.4.1.122, `u0206168.inf…\B026806` carries 1.5.0.124. **No runtime download is needed** - it ships with the AMD driver |
| SDK clone | `third_party/adlx/ADLX` @ `32b5a740d42295c5dfe9026b9f52683da0f3af91` (2026-09-21), 21.0 MB, headers + samples + `ADLX SDK License Agreement.pdf` |
| SDK contents | `SDK/Include` = 42 headers (+2 helper headers), `SDK/ADLXHelper/Windows/{C,Cpp}`, **zero `.dll`/`.lib`** - the GitHub repo is headers only, which is why the DLL name/origin mattered |
| version gap | headers `ADLX_VER_MAJOR 2 / MINOR 0 / RELEASE 0 / BUILD 125` vs runtime **1.5.0.124** |
| service dependency | none needed beyond the driver: `ADLXInitialize2` -> `ADLX_OK` with only Crash Defender, External Events, Provisioning Packages running |

### Call sequence proven on this machine

`LoadLibraryW("amdadlx64.dll")` -> `GetProcAddress`(`ADLXQueryFullVersion`,
`ADLXQueryVersion`, `ADLXInitialize2`, `ADLXTerminate`) -> `ADLXInitialize2(<runtime's own
full version>, &system, &adlMapping)` = `ADLX_OK` -> `GetGPUs`(slot 1), `Size`(3),
`At_GPUList`(11) -> per-GPU `VendorId`(3) `Name`(7) `PNPString`(9) `TotalVRAM`(11)
`Type`(5) `DeviceId`(14) `UniqueId`(18) -> `GetPerformanceMonitoringServices`(9) ->
`GetSupportedGPUMetrics`(21), `IsSupportedGPUUsage`(3), `IsSupportedGPUVRAM`(11),
`SetSamplingInterval`(4), `Start`(11) -> `GetCurrentGPUMetrics`(18) -> `GPUUsage`(4,
double %) `GPUVRAM`(12, MB) `GPUTemperature`(7) `GPUPower`(9) `GPUClockSpeed`(5) ->
release everything -> `ADLXTerminate` = `ADLX_OK`.

Both adapters enumerate and the pin works: `DEV_164E` iGPU (512 MB, `unique_id` 3584,
`GPUTYPE_INTEGRATED`=1, rejected) and `DEV_7590` RX 9060 XT (16,304 MB, `unique_id` 768,
`GPUTYPE_DISCRETE`=2, selected).

### Measured, runtime 1.5.0.124, 1000 ms sampling interval

| run | ADLX GPU use % | ADLX VRAM used MB | PDH `Dedicated Usage`, dGPU LUID `0x00000000_0x000159e1` | PDH 3D, dGPU | PDH 3D, iGPU `…_00017955` |
|---|---|---|---|---|---|
| idle | 0 - 5 | 980 - 986 | 986.2 -> 980.7 MB | 0.48 - 0.54 % | 5.73 - 5.92 % |
| WPF blur load | 33 (first sample only) then 4 - 5 | 980 | 980.7 MB | 0.52 - 0.60 % | 5.68 - 5.99 % |
| WPF load + `GpuPreference=2` | 0 - 5 | 980 | 980.7 MB | 0.53 - 0.59 % | 5.68 - 5.99 % |

### Findings that change the collector design

1. **VRAM capacity comes from ADLX**: `IADLXGPU::TotalVRAM` = **16,304 MB** on a 16 GB
   card, versus WMI's 4.29 GB overflow. This closes the "DXGI capacity only if accounting
   is compatible" question for capacity: ADLX supplies it directly.
2. **VRAM usage cross-checks against PDH to under 1 %**: ADLX 980 MB vs PDH
   `\GPU Adapter Memory(luid_0x00000000_0x000159e1_phys_0)\Dedicated Usage` 980.7 MB. The
   PDH instance name carries the LUID, which is how the identity chain is built: ADLX
   `PNPString` `DEV_7590` -> DXGI `DeviceId 0x7590` + `AdapterLuid` -> PDH instance.
3. **Pinning works and it matters**: the iGPU was at ~5.8 % 3D (composition + video
   decode) while ADLX reported 0 - 5 % for the discrete part. An unpinned source would
   have displayed the wrong adapter's number on the Flipper.
4. **The first sample after `StartPerformanceMetricsTracking` is not trustworthy** - t0
   read 14 / 30 / 33 % across three runs while PDH stayed ~0.5 %. Collector rule: drop the
   first ADLX sample, exactly like the CPU first-delta rule.
5. **ADLX 1.5 on RDNA4 has holes**: `GPUPower` -> `ADLX_NOT_SUPPORTED`, `GPUClockSpeed`
   returns implausible 0 - 41 MHz, `GPUTemperature` 48 °C is sane. M2 must not surface
   ADLX power or clock values.
6. **Object lifetime is part of the ABI**: leaking the GPU interface made `ADLXTerminate`
   return `ADLX_ORPHAN_OBJECTS`; releasing everything returns `ADLX_OK`. `Acquire`/
   `Release` return refcounts, not result codes (an earlier probe build mislabelled
   refcount 1 as `ADLX_ALREADY_ENABLED` - fixed, not hidden).
7. **Bind the v1 interfaces only** (`IPerformanceMonitoring.h`, not `…1/2/3.h`) and pass
   the runtime's own full version to `ADLXInitialize2`; never call vtable slots that later
   revisions appended.
8. **Still unproven: dGPU load response.** WPF composition ran on the iGPU, and setting
   `HKCU\…\UserGpuPreferences` `GpuPreference=2` for `powershell.exe` did not move it, so
   no scriptable workload on this machine stresses `DEV_7590`. The registry value was
   removed afterwards (five pre-existing entries untouched). M2 therefore needs an
   explicit load gate: a D3D11 device created against LUID `0x00000000_0x000159e1` inside
   the collector harness must raise ADLX GPU utilisation by at least 10 points. Until that
   gate passes, GPU utilisation is live but proven at idle only.

---

## 4. Stop conditions - status

| stop condition | status |
|---|---|
| frozen hash moves | **not triggered** - 4/4 match, re-verified by `m5_sink_test.py` F0 inside the re-run |
| M5 13/13, M5b 52/53, selftests 7/7, `--check-proto` regress | **not triggered** (M5 re-run 13/13 today; M5b summary byte-identical to the baseline hash) |
| ADLX unobtainable or RDNA4 queries fail | **not triggered** - the runtime is driver-installed and every M2-relevant query answered on the RX 9060 XT (§3A) |
| a metric estimated or derived from another source | no metrics implemented yet |
| `GuiSrv` free stack drops without justification | no firmware change made yet; baseline `GuiSrv` 2044 B given / 948 B free high-water stays as recorded in the M5b doc |
| device reboot or unexplained crash | **none** - the M5 re-run's C7 measured uptime 4534 -> 4810 s, monotonic |
| a gate edited to make it pass | none; two of my own audit gates were found to be mis-specified and were **split into stronger, more specific gates**, not relaxed (see §6) |

---

## 5. Evidence incident, 2026-12-03 (disclosed in full)

While collecting baseline numbers I ran the two harness selftests **without
`--json-out`**, and their default output paths are accepted evidence paths:

```
python tools/m5_sink_test.py --selftest-only      -> rewrote m5_sink.json (was 13/13)
python tools/ui_capture.py   --selftest-only      -> rewrote artifacts/screens/ui_capture.json (was 52/53)
```

Damage and remediation, measured rather than assumed:

| file | before (Phase 0 baseline) | after the mistake | final state |
|---|---|---|---|
| `m5_ui.json` | `02697d76eaa9086a…` | **untouched** (the merge only happens with `--merge-into`) | `02697d76eaa9086a…`, 52/53, 503,790 B |
| `artifacts/screens/ui_capture.json` | `7ccc93340b64952b…` (52/53) | `64dbf7cdb7ee1286…` (7/7 selftest) | **restored byte-exactly** to `7ccc93340b64952b…` by rewriting the report embedded in `m5_ui.json -> ui_capture` with the same serializer `finish()` uses |
| `m5_sink.json` | `1c95f370b5f55d2a…` (13/13, run at 17:37Z) | `fa4927f666c050f7…` (2/2 selftest) | **regenerated by a real hardware run**: `python tools/m5_sink_test.py --json-out artifacts/m2/m5_sink_rerun_20261203.json` -> **13/13**, then copied to `m5_sink.json`. New hash `742f95383bcacba7…` |

The 17:37Z original of `m5_sink.json` is not recoverable byte-for-byte (no second copy
existed; `artifacts/evidence_pre_ui/m5_sink.json` is the older **10/10** pre-UI record,
hash `cc0745de97c782ce…`, and was left where it is). It is not being passed off as
surviving: the current file is a fresh, honest 13/13 and its provenance is this
paragraph plus `artifacts/m2/m5_sink_rerun_20261203.json`. The pre-M2 hashes of both
affected files live in `artifacts/m2/frozen_baseline_pre_m2.json`, and the two selftest
records were preserved rather than deleted, in `artifacts/m2/selftest_records/`.

Two protective rules now apply, both mechanical rather than remembered:

1. Every harness run from here on passes `--json-out artifacts/m2/...`; the accepted
   paths are only rewritten deliberately, as part of the documented Stage D regression.
2. `artifacts/screens/` was snapshotted before any further harness run into
   `artifacts/m5b_evidence_20261203/` (18 files, 1,259,554 B) because `ui_capture`
   writes its raster `.txt` dumps into that directory unconditionally, so the next M5b
   regression run would otherwise overwrite the M5b rasters.

Side effect to note for the next hardware step: the M5 re-run ends with **C7, which taps
BACK and exits the app** (by design - it asserts the monitor interface disappears). The
PC Monitor app is therefore **not running on the device right now**, so COM4 is absent.
Relaunch PC Monitor on the Flipper before any further on-device work.

---

## 6. Audit-tool corrections made during this session

Two of my own new gates failed on the first run and were re-specified **without
weakening anything**:

* `W5a` folded "does the firmware decode this field" into "do the offsets agree". It now
  tests layout only, and the decode question became its own gate `W5c` (which names the
  four transport-only fields). Splitting it produced strictly more information.
* `W6a` compared two packers that differ in the default of `strata_state`. The scenario
  now pins that byte, the gate reports the differing offsets explicitly, and the default
  is recorded as a finding. `W6d` was added to prove the accepted M5b stimulus only ever
  sets bits 0..7, i.e. re-running those gates exercises the legacy availability path.

Files added this session (no existing file was edited except the two new tools being
fixed): `tools/m2_baseline.py`, `tools/m2_proto_audit.py`,
`artifacts/m2/{frozen_baseline.json, frozen_baseline_pre_m2.json, proto_width.json,
m5_sink_rerun_20261203.json, selftest_records/*}`, `artifacts/m5b_evidence_20261203/`,
`docs/m2-protocol-integration.md`, this file.

---

## 7. Not done yet

`protocol/v1/protocol.json` and `pc_monitor.c` are still unchanged, so no M2 behaviour
exists **on the wire or in the firmware**: no presence-bit parsing, no firmware rebuild, no
new display state. What does exist now is the host side - see §8.

Still open, in order: (1) the single coherent protocol change (spec block + firmware
presence logic + tests), (2) firmware rebuild and the M5/M5b regression, (3) the dGPU load
gate from §3A item 8, (4) a device-connected M2 run with COM4 present.

---

## 8. Host collector (`pcmon`) - first measured run, 2026-12-03

All commands were re-run today and all output is in `artifacts/m2/`:

| gate | result | artifact |
|---|---|---|
| `cargo test --manifest-path pcmon/Cargo.toml -- --test-threads=1` | **73 passed, 0 failed**, no warnings | `pcmon_unit_latest.txt` |
| `gen_protocol -- --check` (Rust `proto.rs` vs both frozen `proto.h`) | **19/19 gates** | `protocol_parity.json` |
| `python tools/fap_meta.py --check-proto` | `PROTO OK (2 header(s))`, both `ecb9b6708b2671ec` | (console) |
| `python tools/m2_baseline.py` | frozen 4/4 match, `proto.h` pair identical, protocol.json frozen-subset still `d13dda8be83d582b`, accepted gates unchanged (m5_sink 13/13, m5_ui 52/53) | `frozen_baseline.json` |
| `python tools/m5_sink_test.py --selftest-only --json-out artifacts/m2/selftest_records/...` | F0 + C0 **2/2** (written to `m5_sink_selftest_20261203b.json`, not to the accepted path) | `selftest_records/` |
| `pcmon sample --duration 6000 --json-out ... --wire-log ...` | **4/4 metrics live**: CPU 0.5-5.8 %, RAM 13,299-14,186 / 31,910 MiB, GPU 0 %, VRAM 777 / 16,304 MiB; ADLX 1.5.0.124; `gpu_identity` = the `DEV_7590` PnP string | `host_snapshot.json`, `pcmon_wire.jsonl` |
| same with `--pdh-instance luid_0x00000000_0x000159E1_phys_0` | bound cross-check: PDH 777.664 MiB vs ADLX 777 MiB, delta 0.664 MiB; `capacity_agreement_pct` stays `null` | `host_snapshot_pdh_instance.json` |
| same with a bogus `--pdh-instance` | PDH disabled with an error naming the three real instances; CPU/RAM/GPU/VRAM unaffected | `pdh_bogus_instance_rejected.json` |

Two host facts shape the M2 cross-check design and are now encoded rather than worked
around (full write-up in `docs/m2-hardware-collectors.md` §4-§5, raw output in
`host_api_probe.txt`):

1. **DXGI does not work on this host.** `CreateDXGIFactory`, `CreateDXGIFactory1` with
   `IID_IDXGIFactory`/`1`/`2`/`4` and `CreateDXGIFactory2` all return `E_NOINTERFACE`
   (`0x80004002`); `D3D11CreateDevice(HARDWARE)` succeeds (`0x00000000`) but the device
   refuses `IDXGIDevice`. Reproduced from three independent callers. DXGI is therefore
   optional: it becomes `errors.dxgi` plus `dxgi_total_mib: null`, and no other metric
   depends on it.
2. **The PDH GPU provider has no capacity counter here.** Wildcard expansion names three
   `GPU Adapter Memory(luid_...)` instances with `Dedicated Usage` (777.7 / 0.0 / 363.0 MiB),
   `PdhEnumObjectItemsW` cannot enumerate the object, and a hand-built `Dedicated Size` path
   is refused with `0xC0000BB9`. Capacity binding is therefore impossible, the earlier code
   that fabricated the path is gone, and unbound readings are recorded as readings - not as
   a cross-check. Selecting the instance that matches ADLX's usage would be circular, so it
   is opt-in via `--pdh-instance`.

Evidence-format incident, disclosed the same way as §5: two host-output defects were found
by **parsing** the artifacts rather than looking at them - pair metrics serialized with
Rust tuple `Debug` (`(979, 16304)`), and a pretty-printed snapshot embedded in a wire-log
record, which split one record across lines and made `pcmon_wire.jsonl` unparseable
(`json.loads` failed at line 2). Both are fixed and covered by tests
(`snapshot::tests::json_output_uses_json_values_not_rust_debug`,
`snapshot::tests::to_json_stays_on_one_line_for_the_wire_log`,
`wirelog::tests::sample_records_stay_on_one_line_each`,
`wirelog::tests::a_multi_line_payload_is_rejected_and_says_so`). After the fix both JSONL
files parse end-to-end (8 and 6 records).

Stop conditions re-checked after this work: frozen hashes **4/4 match** (the crate touches
no firmware or protocol file), accepted gate counts byte-for-byte unchanged, no metric
estimated or substituted, no device involved (COM4 absent), and the two new docs are in
`docs/m2-telemetry-architecture.md` and `docs/m2-hardware-collectors.md` - which also takes
the `m2_baseline.py` "files M2 creates" count from 6/8 to 8/8.
