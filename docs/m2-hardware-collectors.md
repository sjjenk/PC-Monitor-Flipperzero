# M2 - hardware collectors on the reference host

Per-metric source policy and what each API actually did on this machine on 2026-12-03.
The protocol-side rules these implement are in `docs/m2-telemetry-architecture.md` §2; the
ADLX feasibility probes are `docs/m2-verification.md` §3A. Raw probe output for the
DXGI/PDH matrices below: `artifacts/m2/host_api_probe.txt`
(`cargo test --lib -- --nocapture collect::dxgi collect::pdh`).

## 0. Source policy

| metric | primary source | independent cross-check | explicitly **not** used |
|---|---|---|---|
| CPU % | `GetSystemTimes` delta | - | PDH `% Processor Time` (per-instance noise, no cross-value needed) |
| RAM used/total | `GlobalMemoryStatusEx` | the OS's own `dwMemoryLoad` (recorded, never displayed) | WMI |
| GPU % | ADLX `GetCurrentGPUMetrics -> GPUUsage` | PDH `% 3D Running` (probe only) | **no fallback** - if ADLX is absent, GPU is down with a reason |
| VRAM used/total | ADLX `GPUVRAM` + `TotalVRAM` | PDH `Dedicated Usage` (usage), DXGI `DedicatedVideoMemory` (capacity) | **WMI `AdapterRAM` - reports 4.29 GB for a 16 GB card** (32-bit overflow) |

A cross-check is recorded next to the primary value so the evidence can show the primary
number was corroborated. It is never substituted for it, and when the cross-check cannot be
attributed to the same adapter, the code says so instead of claiming agreement.

## 1. CPU - `pcmon/src/collect/cpu.rs`

`GetSystemTimes(idle, kernel, user)`, cumulative 64-bit `FILETIME` ticks. `kernel` already
contains `idle`, so `total = kernel + user` and `busy = total - idle`. Load-bearing rules,
each with a test:

* first sample of the run is `warming-up`, never a measurement;
* a decreasing counter is a reset/reboot: re-baseline, do not emit the resulting spike;
* `total_delta == 0` is "no data yet", not 0 %;
* `idle_delta > total_delta` and any value outside `0..=100 %` are rejected, never clamped;
* 64-bit ticks, so the 32-bit wrap is survivable
  (`wraparound_of_the_low_32_bits_is_survived_by_using_64_bit_ticks`).

Wire encoding is x10. Measured at desktop idle: **0.5 - 5.8 %** across the four sample runs
(`artifacts/m2/host_snapshot.json`).

## 2. RAM - `pcmon/src/collect/mem.rs`

`GlobalMemoryStatusEx`: `total = ullTotalPhys`, `used = ullTotalPhys - ullAvailPhys`,
converted to MiB. Measured total **31,910 MiB** (33,460,924,416 B); used across runs
**13,299 - 14,186 MiB**. `dwMemoryLoad` is kept in `RamReading` as an OS-side sanity
signal and is never displayed instead of the computed pair.

Rejections: `total_phys == 0`, `avail_phys > total_phys`, `used > total`, the `0xFFFF`
pattern, and any pair that cannot fit the `u16` MiB field - a 100 GiB pair is refused rather
than wrapped (`a_16_gigabyte_card_fits_the_wire_field_but_a_100_gigabyte_one_does_not`).

## 3. GPU utilisation - ADLX only

`collect::gpu::Collector` calls ADLX `GetCurrentGPUMetrics -> GPUUsage` (a `double` %) on
the adapter pinned by PnP id. Rules:

* the **first sample after `StartPerformanceMetricsTracking` is discarded** - §3A measured
  14 / 30 / 33 % at t0 against a ~0.5 % PDH reading; `reset()` re-arms the discard;
* `IsSupportedGPUUsage` false, or an adapter that is not the pinned device, yields a down
  metric with a reason - there is **no PDH fallback** for utilisation, because the iGPU on
  this machine sits at ~5.8 % 3D while the discrete card sits at 0 % and a silent switch
  would display the wrong adapter's number;
* `ADLX_NOT_SUPPORTED` metrics are never surfaced: on runtime 1.5.0.124 `GPUPower` is
  unsupported and `GPUClockSpeed` returns 0 - 41 MHz nonsense.

Measured at idle: **0 %** (`gpu.value: 0, source: "ADLX"`), which is consistent with an
idle desktop. **Load response is now proven** (2026-12-04, §9): a sustained D3D11 compute
workload on `DEV_7590` moved ADLX utilisation from a 10 % idle median to a 96 % load median
and back to 10 % afterwards, and the Flipper drew the swing (0 -> 97 %).

## 4. VRAM - ADLX primary, PDH/DXGI cross-checks

Primary: `IADLXGPU::TotalVRAM` **16,304 MiB** and `GPUVRAM` **777 MiB** at idle, ADLX
runtime **1.5.0.124**. `sample()` refuses to emit unless `supports_vram` is true, the
adapter `is_target`, `TotalVRAM != 0`, and the pair passes `check_used_total`.

### What the PDH GPU provider actually exposes here

Wildcard expansion works and names the render nodes by LUID:

```
\BATTLE_STATION\GPU Adapter Memory(luid_0x00000000_0x000159E1_phys_0)\Dedicated Usage
\BATTLE_STATION\GPU Adapter Memory(luid_0x00000000_0x00017915_phys_0)\Dedicated Usage
\BATTLE_STATION\GPU Adapter Memory(luid_0x00000000_0x00017955_phys_0)\Dedicated Usage
```

Live values during a sample: **777.7 / 0.0 / 363.0 MiB**. The object exposes usage counters
(`Dedicated Usage`, `Shared Usage`, `Total Committed`) and **no capacity counter**:

```
PdhAddEnglishCounterW(\GPU Adapter Memory(luid_0x00000000_0x000159E1_phys_0)\Dedicated Size)
  status 0xC0000BB9        # ERROR_INVALID_ARGUMENT
```

`PdhEnumObjectItemsW` is not usable for discovery on this host at all - it returns an empty
list for `GPU Adapter Memory` and even for `Processor` - so wildcard expansion is the only
discovery path, and the code reports the PDH status rather than inventing instances
(`object_enumeration_reports_its_status_rather_than_faking_instances`).

Consequence, and the point of the last change set: capacity-based binding is **impossible
here**, because there is no capacity counter to match. Hand-building a `Dedicated Size`
path from a known instance was tried and is refused, so it is no longer done: the absence is
reported instead
(`capacity_counter_absence_is_reported_not_fabricated`).

### Binding policy, with the reason

`--pdh-instance` selects one instance. Default is unbound, and unbound readings are recorded
under `errors.pdh` with a note that says why no cross-check is claimed:

```
"pdh": "unbound readings: luid_0x00000000_0x000159E1_phys_0=777.7 MiB;
        luid_0x00000000_0x00017915_phys_0=0.0 MiB; luid_0x00000000_0x00017955_phys_0=363.0 MiB"
"note": "... pdh binding: unbound: PDH offers no capacity counter to match against ADLX's 16304 MiB"
```

Selecting the instance whose usage happens to equal ADLX's would be circular - the
cross-check would be selected on the quantity it is supposed to corroborate - so it is not
the default. When an operator supplies identity from elsewhere, the flag produces a real
bound cross-check (`artifacts/m2/host_snapshot_pdh_instance.json`):

```
pdh_instance: luid_0x00000000_0x000159E1_phys_0
pdh_used_mib: 777.664     ADLX vram used: 777 MiB     pdh_delta_mib: 0.664
capacity_agreement_pct: null   # no capacity counter, so capacity stays unconfirmed
```

That agreement (0.7 MiB, 0.09 %) is recorded as corroboration, not as proof that the
instance is the `DEV_7590` render node.

A bogus `--pdh-instance` does not take PDH down silently and does not stop anything else:
the error names the three real instances and CPU/RAM/GPU/VRAM stay live
(`artifacts/m2/pdh_bogus_instance_rejected.json`):

```
pdh error: luid_0x00000000_0x00000000_phys_0: no PDH instance matched; available:
  luid_0x00000000_0x000159E1_phys_0, luid_0x00000000_0x00017915_phys_0, luid_0x00000000_0x00017955_phys_0
```

## 5. DXGI is unavailable on this host

Every creation entry point answers `E_NOINTERFACE` (`0x80004002`) - measured with the
documented IIDs, not guessed ones:

```
CreateDXGIFactory(IID_IDXGIFactory)          -> 0x80004002 null=true
CreateDXGIFactory1(IID_IDXGIFactory)         -> 0x80004002 null=true
CreateDXGIFactory1(IID_IDXGIFactory1)        -> 0x80004002 null=true   # 770EAF11-8E5D-4530-9C0C-221F66EDCDD9
CreateDXGIFactory1(IID_IDXGIFactory2)        -> 0x80004002 null=true
CreateDXGIFactory1(IID_IDXGIFactory4)        -> 0x80004002 null=true
CreateDXGIFactory2(0, IID_IDXGIFactory2)     -> 0x80004002 null=true
D3D11CreateDevice(D3D_DRIVER_TYPE_HARDWARE)  -> 0x00000000 null=false
ID3D11Device::QueryInterface(IDXGIDevice)    -> 0x80004002 null=true
```

So the device-based route also yields no LUID. The same failure was reproduced from three
independent callers (this Rust FFI, Python `ctypes`, .NET COM interop) in an interactive
session, which rules out a wrong-GUID or wrong-architecture mistake on one side.

Consequences, all of which the code honours:

* DXGI is **best effort only**. `dxgi.dll` is loaded at runtime; failure becomes
  `errors.dxgi` and the snapshot's `dxgi_total_mib: null`. Nothing about CPU, RAM, GPU or
  VRAM depends on it - every sample run above shows four live metrics with DXGI down;
* the identity chain `ADLX PNPString DEV_7590 -> DXGI DeviceId + AdapterLuid -> PDH (luid_...)
  instance` cannot be closed here, which is why PDH stays unbound by default;
* the matrix is kept reproducible by `dxgi::tests::creation_probe_matrix_names_every_hresult`,
  and the vtable-slot documentation in `dxgi.rs` records why calling the wrong slot
  (e.g. slot 6 `GetParent`) would be silently destructive rather than benign.

## 6. Adapter identity / pinning (amendment 4)

Pinned by PnP identity: `PCI\VEN_1002&DEV_7590&SUBSYS_24291458&REV_C0\6&16604BAA&0&00000009`,
ADLX `unique_id` 768, `GPUTYPE_DISCRETE`. `DEV_164E` (iGPU, 512 MB, `GPUTYPE_INTEGRATED`) is
rejected. The identity string is written into every snapshot as `gpu_identity`, and
`vram::Collector` returns `IdentityMismatch` rather than a number if the ADLX adapter is not
the pinned device.

## 7. ADLX ABI rules learned the expensive way

* the runtime DLL is **`amdadlx64.dll`** (driver-installed), not `Adlx.dll`;
* `ADLXInitialize2` must be passed **the runtime's own full version** (queried from the DLL),
  not the vendored header version (headers are 2.0.0.125, runtime is 1.5.0.124);
* every acquired interface must be released before `ADLXTerminate`, otherwise terminate
  returns `ADLX_ORPHAN_OBJECTS`;
* bind v1 interfaces only (`IPerformanceMonitoring.h`, not `...1/2/3.h`) and never call slots
  that later revisions appended;
* `Acquire`/`Release` return refcounts, not result codes.

## 8. Open items on this axis

1. ~~dGPU load gate~~ **closed 2026-12-04** - see §9.
2. ~~Presence bits~~ **closed 2026-12-04** - emitted per metric, see
   `docs/m2-telemetry-architecture.md` §9.
3. **DXGI identity gap on this host**: until a host where DXGI enumerates is used, the PDH
   cross-check can only be bound by an operator-supplied instance.

## 9. dGPU load gate (2026-12-04) - PASSED

Closes §3A item 8 / §8 open item 1. Files: `artifacts/m2/final_20261204/gpu_load/`
(`load_gate_report.json`, `pdh_timeline.json`, `adlx_wire.jsonl`, `gpuload_stdout.txt`);
tooling (not shipped): `artifacts/gpu_load/{gpuload.cs,run_load_gate.ps1,analyze_load_gate.py}`.

**Workload.** A plain-P/Invoke D3D11 compute loop (`gpuload.exe`, built with the .NET
Framework `csc.exe`; no SDK on this host), 20 s, ~14,000 batches of 4 dispatches with a GPU
fence after each batch. DXGI cannot choose an adapter here (`E_NOINTERFACE`), so a per-exe
`GpuPreference=2` value was set in `HKCU\...\UserGpuPreferences` for `gpuload.exe` only, and
removed afterwards; the registry before/after is identical (`registry_restored: true`, the
five pre-existing entries untouched).

**Which adapter ran it** is proven independently of ADLX: PDH `GPU Engine` counters for the
`gpuload` pid are 100 % on LUID `0x00000000_0x00017006` (the dGPU) and 0 on both other
LUIDs (gate L1). PDH magnitudes are not used as utilisation (Get-Counter's short window
reports values far above 100); only the per-adapter split is used.

| phase | ADLX GPU % samples (1 Hz) | median |
|---|---|---|
| idle (19 s) | 9, 9, 9, 10, 10, 10, 9, 10, 10, 10, 10, 10, 9, 10, 10, 11, 10, 10 | **10 %** |
| load (20 s) | 74, 96, 96, 96, 95, 96, 96, 95, 96, 96, 97, 96, 95, 96, 97, 96, 97, 97, 97, 96 | **96 %** (+86 points) |
| recovery (20 s) | 66, **10**, 9, 10, 9, 10, 10, 11, 11, 11, 11, ... | **10 %** (back to idle in 2 s) |

(Samples are `GPUUsage` rounded by ADLX to whole percent; the first sample after tracking
start is the documented discard, 1 warm-up discard recorded.) 59 live ADLX samples, 0
unexpected non-live, every one sourced `ADLX` within 0..100 (L4). VRAM live in 60/60 samples,
total constant 16,304 MiB, used 789..816 MiB (L5). Gates L1-L5: **5/5**.

| item | value |
|---|---|
| GPU identity | `PCI\VEN_1002&DEV_7590&SUBSYS_24291458&REV_C0\6&16604BAA&0&00000009` (RX 9060 XT) |
| ADLX runtime | 1.5.0.124 (`amdadlx64.dll`) |
| display driver | 32.0.32029.2010 (2026-11-17 per WMI; 2026-11-19 recorded in verification §2) |

Two tool bugs were found and fixed on the way and are kept, not hidden: the first run died
with an `AccessViolationException` (`pUAVInitialCounts = (UINT*)-1`; moved to
`gpu_load_attempt1_tool_crashed/`), then the fence query used `D3D11_QUERY_TIMESTAMP` instead
of `EVENT` (`E_INVALIDARG`). Neither touched `pcmon`.

**Device side** (same workload during a live companion run, gate C3,
`artifacts/m2/final_20261204/live/device_live.json`): the Flipper-drawn GPU value ranged
0 -> 97 % over 31 captures (`[0, 840, 960, 970]` x10), and every displayed tuple matched a
frame the host transmitted.
