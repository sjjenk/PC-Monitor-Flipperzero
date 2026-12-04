# third_party/adlx

Vendored **headers and samples only** for ADLX (AMD Device Library eXtra), used by the
M2 host collector to read GPU utilisation and VRAM used/total for the discrete adapter.

| item | value |
|---|---|
| upstream | `https://github.com/GPUOpen-LibrariesAndSDKs/ADLX` (branch `main`) |
| pinned commit | `32b5a740d42295c5dfe9026b9f52683da0f3af91` (2026-09-21) |
| header version | `SDK/Include/ADLXVersion.h` -> 2.0.0.125 |
| contents used | `SDK/Include/*.h` (42 headers), `SDK/ADLXHelper/Windows/C/` (call sequence reference), `Samples/C/PerformanceMonitoring/PerfGPUMetrics` |
| license | `ADLX SDK License Agreement.pdf` at the upstream root - read before shipping |

## There is no binary here, by design

This repo publishes no `.dll` and no `.lib`. The ADLX **runtime is installed by the AMD
driver**, not by the SDK:

- `C:\Windows\System32\amdadlx64.dll` - 1.5.0.124, measured sha256
  `cfbd18a36e905214fb3e31fd2b272ac0718c77fc2788c52eb90d5fcce23ac6ab`
- `C:\Windows\SysWOW64\amdadlx32.dll` - 1.5.0.124
- driver-store copies: `u0206089.inf…` 1.4.1.122, `u0206168.inf…` 1.5.0.124

The DLL name is fixed by `SDK/Include/ADLX.h` (`ADLX_DLL_NAMEA` = `amdadlx64.dll`).
It is **not** `Adlx.dll`. `pcmon.exe` must not ship a copy; it loads the driver's copy at
runtime and must treat a missing/older DLL as "GPU and VRAM metrics unavailable".

## Version rules for the FFI

- Call `ADLXQueryFullVersion` first and pass **that** version to `ADLXInitialize2`
  (measured `ADLX_OK` against a 1.5.0.124 runtime).
- Bind the **v1** interfaces only (`IPerformanceMonitoring.h`), never the appended slots
  of `IPerformanceMonitoring1/2/3.h`; the installed runtime predates them.
- Measured on RDNA4 with 1.5.0.124: `GPUUsage`, `GPUVRAM`, `TotalVRAM`, `GPUTemperature`
  good; `GPUPower` = `ADLX_NOT_SUPPORTED`; `GPUClockSpeed` returns implausible values.
- Release every interface before `ADLXTerminate`, otherwise it returns
  `ADLX_ORPHAN_OBJECTS`.

Measured evidence: `artifacts/m2/adlx_env.json`, `adlx_env_load.json`,
`adlx_env_load_dgpu.json`; analysis in `docs/m2-verification.md` §3A.
