"""Throwaway ADLX feasibility probe (M2 pre-work). NOT shipped tooling.

Purpose: before writing any Rust FFI, prove that the driver-installed ADLX
runtime can answer, for the discrete RX 9060 XT (PCI DEV_7590):

  * ADLX init + version
  * GPU enumeration with PCI identity (PNPString / DeviceId)
  * VRAM total capacity            (IADLXGPU::TotalVRAM, MB)
  * GPU utilisation support        (IADLXGPUMetricsSupport::IsSupportedGPUUsage)
  * VRAM usage support             (IADLXGPUMetricsSupport::IsSupportedGPUVRAM)
  * live GPU utilisation + VRAM used (IADLXGPUMetrics::GPUUsage / GPUVRAM)

It drives the ADLX C API (pVtbl structs of function pointers) through ctypes,
using only interface indices that exist in the ADLX 1.x v1 interfaces, because
the installed runtime is older than the cloned 2.0.0.125 headers.

Evidence: artifacts/m2/adlx_env.json
"""
import ctypes as C
import hashlib
import json
import os
import sys
import time

DLL = r"C:\Windows\System32\amdadlx64.dll"
HERE = os.path.dirname(os.path.abspath(__file__))
OUT = (os.path.abspath(sys.argv[1]) if len(sys.argv) > 1
       else os.path.join(HERE, "m2", "adlx_env.json"))

RES = {
    0: "ADLX_OK", 1: "ADLX_ALREADY_ENABLED", 2: "ADLX_ALREADY_INITIALIZED",
    3: "ADLX_FAIL", 4: "ADLX_INVALID_ARGS", 5: "ADLX_BAD_VER",
    6: "ADLX_UNKNOWN_INTERFACE", 7: "ADLX_TERMINATED", 8: "ADLX_ADL_INIT_ERROR",
    9: "ADLX_NOT_FOUND", 10: "ADLX_INVALID_OBJECT", 11: "ADLX_ORPHAN_OBJECTS",
    12: "ADLX_NOT_SUPPORTED", 13: "ADLX_PENDING_OPERATION",
    14: "ADLX_GPU_INACTIVE", 15: "ADLX_GPU_IN_USE", 16: "ADLX_TIMEOUT_OPERATION",
    17: "ADLX_NOT_ACTIVE", 18: "ADLX_RESET_NEEDED",
}


def res_name(r):
    return RES.get(r, "ERR_%d" % r)


def ok(r):
    return r in (0, 1, 2)


def vcall(iface, idx, restype, argtypes):
    """Call the idx-th entry of an ADLX C interface vtable."""
    vtbl = C.cast(iface, C.POINTER(C.c_void_p)).contents.value
    if not vtbl:
        raise RuntimeError("null vtable at index %d" % idx)
    fn = C.cast(vtbl + 8 * idx, C.POINTER(C.c_void_p)).contents.value
    if not fn:
        raise RuntimeError("null function slot at vtable index %d" % idx)
    return C.CFUNCTYPE(restype, *argtypes)(fn)


# ---------------------------------------------------------------- interface ids
SYS = {"GetGPUs": 1, "GetPerfSvc": 9}
LST = {"Size": 3, "AtGPUList": 11, "Release": 1}
GPU = {"VendorId": 3, "ASICFamily": 4, "Type": 5, "Name": 7, "PNPString": 9,
       "TotalVRAM": 11, "DeviceId": 14, "UniqueId": 18, "Release": 1}
PERF = {"SetSamplingInterval": 4, "GetSamplingInterval": 5, "Start": 11,
        "Stop": 12, "GetCurrentGPUMetrics": 18, "GetSupportedGPUMetrics": 21}
SUP = {"IsSupportedGPUUsage": 3, "IsSupportedGPUVRAM": 11, "Release": 1}
MET = {"TimeStamp": 3, "GPUUsage": 4, "GPUClockSpeed": 5, "GPUVRAMClockSpeed": 6,
       "GPUTemperature": 7, "GPUPower": 9, "GPUFanSpeed": 11, "GPUVRAM": 12,
       "Release": 1}

TARGET_DEVS = ("7590",)          # RX 9060 XT; NEVER accept 164E (iGPU)
BAD_DEVS = ("164E",)

report = {"probe": "adlx_feasibility", "generated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
          "python": sys.version.split()[0], "pointer_bits": C.sizeof(C.c_void_p) * 8}


def save():
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2)


# ---------------------------------------------------------------- dll + exports
if report["pointer_bits"] != 64:
    report["fatal"] = "probe requires 64-bit python to load amdadlx64.dll"
    save()
    sys.exit(2)

with open(DLL, "rb") as fh:
    report["dll"] = {"path": DLL, "size": os.path.getsize(DLL),
                     "sha256": hashlib.sha256(fh.read()).hexdigest(),
                     "mtime": int(os.stat(DLL).st_mtime)}

k32 = C.windll.kernel32
k32.LoadLibraryW.restype = C.c_void_p
k32.GetProcAddress.restype = C.c_void_p
k32.GetProcAddress.argtypes = [C.c_void_p, C.c_char_p]
h = k32.LoadLibraryW(DLL)
report["load_library_handle"] = bool(h)
if not h:
    report["fatal"] = "LoadLibraryW failed: %d" % k32.GetLastError()
    save()
    sys.exit(2)


def proc(n):
    return k32.GetProcAddress(h, n.encode())


exports = {}
init2 = init = term = None
for nm in ("ADLXQueryFullVersion", "ADLXQueryVersion", "ADLXInitialize",
           "ADLXInitialize2", "ADLXTerminate"):
    addr = proc(nm)
    exports[nm] = bool(addr)
report["exports"] = exports
save()

if not (exports["ADLXQueryFullVersion"] and exports["ADLXTerminate"]):
    report["fatal"] = "required exports missing"
    save()
    sys.exit(2)

qfv = C.CFUNCTYPE(C.c_int, C.POINTER(C.c_uint64))(proc("ADLXQueryFullVersion"))
qv = C.CFUNCTYPE(C.c_int, C.POINTER(C.c_char_p))(proc("ADLXQueryVersion"))
term = C.CFUNCTYPE(C.c_int)(proc("ADLXTerminate"))

full = C.c_uint64(0)
r = qfv(C.byref(full))
ver = C.c_char_p()
rv = qv(C.byref(ver))
report["runtime"] = {"query_full_version_res": res_name(r),
                     "full_version": full.value,
                     "decoded": "%d.%d.%d.%d" % ((full.value >> 48) & 0xFFFF,
                                                 (full.value >> 32) & 0xFFFF,
                                                 (full.value >> 16) & 0xFFFF,
                                                 full.value & 0xFFFF),
                     "version_string_res": res_name(rv),
                     "version_string": ver.value.decode(errors="replace") if ver.value else None}
save()

# ------------------------------------------------------------------- init
sysp = C.c_void_p()
adlmap = C.c_void_p()
res_init = None
if exports["ADLXInitialize2"]:
    f2 = C.CFUNCTYPE(C.c_int, C.c_uint64, C.POINTER(C.c_void_p), C.POINTER(C.c_void_p))(proc("ADLXInitialize2"))
    res_init = f2(full.value, C.byref(sysp), C.byref(adlmap))
    report["init_call"] = "ADLXInitialize2(runtime version)"
if not ok(res_init) and exports["ADLXInitialize"]:
    f1 = C.CFUNCTYPE(C.c_int, C.c_uint64, C.POINTER(C.c_void_p))(proc("ADLXInitialize"))
    res_init = f1(full.value, C.byref(sysp))
    report["init_call"] = "ADLXInitialize(runtime version)"
report["init_res"] = res_name(res_init) if res_init is not None else None
report["system_interface"] = bool(sysp.value)
save()
if not ok(res_init) or not sysp.value:
    save()
    sys.exit(3)


def sys_call(name, restype, argtypes):
    return vcall(sysp.value, SYS[name], restype, argtypes)


# ------------------------------------------------------- enumerate GPUs
gpus = C.c_void_p()
r = sys_call("GetGPUs", C.c_int, [C.c_void_p, C.POINTER(C.c_void_p)])(sysp.value, C.byref(gpus))
report["GetGPUs_res"] = res_name(r)
save()
if not ok(r) or not gpus.value:
    save()
    sys.exit(3)

size = vcall(gpus.value, LST["Size"], C.c_uint, [C.c_void_p])(gpus.value)
report["gpu_count"] = size
items = []
target = C.c_void_p()
for i in range(size):
    g = C.c_void_p()
    rr = vcall(gpus.value, LST["AtGPUList"], C.c_int, [C.c_void_p, C.c_uint, C.POINTER(C.c_void_p)])(gpus.value, i, C.byref(g))
    if not ok(rr) or not g.value:
        items.append({"index": i, "err": res_name(rr)})
        continue
    ent = {"index": i}
    for key, idx in (("Name", GPU["Name"]), ("VendorId", GPU["VendorId"]),
                     ("DeviceId", GPU["DeviceId"]), ("PNPString", GPU["PNPString"])):
        s = C.c_char_p()
        rr2 = vcall(g.value, idx, C.c_int, [C.c_void_p, C.POINTER(C.c_char_p)])(g.value, C.byref(s))
        ent[key] = s.value.decode(errors="replace") if (ok(rr2) and s.value) else res_name(rr2)
    t = C.c_int(0)
    rr2 = vcall(g.value, GPU["Type"], C.c_int, [C.c_void_p, C.POINTER(C.c_int)])(g.value, C.byref(t))
    ent["gpu_type_enum"] = t.value if ok(rr2) else res_name(rr2)
    v = C.c_uint(0)
    rr2 = vcall(g.value, GPU["TotalVRAM"], C.c_int, [C.c_void_p, C.POINTER(C.c_uint)])(g.value, C.byref(v))
    ent["total_vram_mb"] = v.value if ok(rr2) else res_name(rr2)
    u = C.c_int(0)
    rr2 = vcall(g.value, GPU["UniqueId"], C.c_int, [C.c_void_p, C.POINTER(C.c_int)])(g.value, C.byref(u))
    ent["unique_id"] = u.value if ok(rr2) else res_name(rr2)
    pid = (ent.get("PNPString") or "").upper()
    ent["is_target"] = any(("DEV_" + d) in pid for d in TARGET_DEVS)
    ent["is_rejected_igpu"] = any(("DEV_" + d) in pid for d in BAD_DEVS)
    items.append(ent)
    if ent["is_target"] and not target.value:
        target.value = g.value
    else:
        vcall(g.value, GPU["Release"], C.c_long, [C.c_void_p])(g.value)
report["gpus"] = items
vcall(gpus.value, LST["Release"], C.c_long, [C.c_void_p])(gpus.value)
save()

if not target.value:
    report["fatal"] = "target discrete GPU (DEV_7590) not enumerated by ADLX"
    save()
    sys.exit(4)


def gpu_call(name, restype, argtypes):
    return vcall(target.value, GPU[name], restype, argtypes)


# ------------------------------------------------ perf monitoring services
svc = C.c_void_p()
r = sys_call("GetPerfSvc", C.c_int, [C.c_void_p, C.POINTER(C.c_void_p)])(sysp.value, C.byref(svc))
report["GetPerformanceMonitoringServices_res"] = res_name(r)
save()
if not ok(r) or not svc.value:
    save()
    sys.exit(4)


def svc_call(name, restype, argtypes):
    return vcall(svc.value, PERF[name], restype, argtypes)


# ------------------------------------------------ capability probe
support = C.c_void_p()
r = svc_call("GetSupportedGPUMetrics", C.c_int,
             [C.c_void_p, C.c_void_p, C.POINTER(C.c_void_p)])(svc.value, target.value, C.byref(support))
caps = {"GetSupportedGPUMetrics_res": res_name(r)}
if ok(r) and support.value:
    for label, idx in (("IsSupportedGPUUsage", SUP["IsSupportedGPUUsage"]),
                       ("IsSupportedGPUVRAM", SUP["IsSupportedGPUVRAM"])):
        b = C.c_uint8(0)
        rr = vcall(support.value, idx, C.c_int, [C.c_void_p, C.POINTER(C.c_uint8)])(support.value, C.byref(b))
        caps[label] = {"res": res_name(rr), "supported": bool(b.value)}
    vcall(support.value, SUP["Release"], C.c_long, [C.c_void_p])(support.value)
report["capabilities"] = caps
save()

# ------------------------------------------------ live sampling
iv = C.c_int(0)
rr = svc_call("GetSamplingInterval", C.c_int, [C.c_void_p, C.POINTER(C.c_int)])(svc.value, C.byref(iv))
report["sampling_interval_default"] = {"res": res_name(rr), "ms": iv.value}
rs = svc_call("SetSamplingInterval", C.c_int, [C.c_void_p, C.c_int])(svc.value, 1000)
report["SetSamplingInterval_1000ms_res"] = res_name(rs)
rst = svc_call("Start", C.c_int, [C.c_void_p])(svc.value)
report["StartPerformanceMetricsTracking_res"] = res_name(rst)
save()

def pdh_crosscheck():
    """Independent host-side read of the same quantities through PDH.

    '\\GPU Adapter Memory(*)\\Dedicated Usage' is per (LUID, phys) instance, which
    also yields the adapter LUIDs needed to tie a PDH instance to an ADLX adapter.
    Diagnostic cross-check only -- never a silent substitute for the ADLX source.
    """
    import json as _json
    import subprocess
    q = ("(Get-Counter '\\GPU Adapter Memory(*)\\Dedicated Usage',"
         "'\\GPU Engine(*)\\Utilization Percentage' -ErrorAction SilentlyContinue)"
         ".CounterSamples | ConvertTo-Json -Compress")
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", q],
                             capture_output=True, text=True, timeout=25).stdout.strip()
        rows = _json.loads(out) if out else []
        if isinstance(rows, dict):
            rows = [rows]
    except Exception as exc:                       # noqa: BLE001 - diagnostic only
        return {"error": repr(exc)}
    vram, engines = {}, {}
    for row in rows:
        path, val = row.get("Path", ""), row.get("CookedValue")
        if val is None:
            continue
        low = path.lower()
        if "dedicated usage" in low:
            vram[low.split("(")[-1].split(")")[0]] = round(val / (1024 * 1024), 1)
        elif "utilization percentage" in low and val > 0.05:
            eng = low.split("engine(")[-1].split(")\\")[0] if "engine(" in low else low
            engines[eng] = round(max(engines.get(eng, 0.0), val), 2)
    return {"dedicated_usage_mb": vram,
            "dedicated_total_mb": round(sum(vram.values()), 1),
            "engine_util_pct_max": engines}


samples = []
for n in range(8):
    time.sleep(1.0)
    m = C.c_void_p()
    rr = svc_call("GetCurrentGPUMetrics", C.c_int,
                  [C.c_void_p, C.c_void_p, C.POINTER(C.c_void_p)])(svc.value, target.value, C.byref(m))
    if not ok(rr) or not m.value:
        samples.append({"t": n, "GetCurrentGPUMetrics_res": res_name(rr)})
        save()
        continue
    row = {"t": n}
    d = C.c_double(0.0)
    r1 = vcall(m.value, MET["GPUUsage"], C.c_int, [C.c_void_p, C.POINTER(C.c_double)])(m.value, C.byref(d))
    row["gpu_use_pct"] = round(d.value, 3) if ok(r1) else res_name(r1)
    vi = C.c_int(0)
    r2 = vcall(m.value, MET["GPUVRAM"], C.c_int, [C.c_void_p, C.POINTER(C.c_int)])(m.value, C.byref(vi))
    row["vram_used_mb"] = vi.value if ok(r2) else res_name(r2)
    tt = C.c_double(0.0)
    r3 = vcall(m.value, MET["GPUTemperature"], C.c_int, [C.c_void_p, C.POINTER(C.c_double)])(m.value, C.byref(tt))
    row["temp_c"] = round(tt.value, 2) if ok(r3) else res_name(r3)
    pw = C.c_double(0.0)
    r4 = vcall(m.value, MET["GPUPower"], C.c_int, [C.c_void_p, C.POINTER(C.c_double)])(m.value, C.byref(pw))
    row["power_w"] = round(pw.value, 2) if ok(r4) else res_name(r4)
    cl = C.c_int(0)
    r5 = vcall(m.value, MET["GPUClockSpeed"], C.c_int, [C.c_void_p, C.POINTER(C.c_int)])(m.value, C.byref(cl))
    row["gpu_clock_mhz"] = cl.value if ok(r5) else res_name(r5)
    row["pdh"] = pdh_crosscheck()
    samples.append(row)
    vcall(m.value, MET["Release"], C.c_long, [C.c_void_p])(m.value)
    save()
report["samples"] = samples

rstop = svc_call("Stop", C.c_int, [C.c_void_p])(svc.value)
report["StopPerformanceMetricsTracking_res"] = res_name(rstop)
# Acquire/Release return the reference count (adlx_long), not an ADLX_RESULT code.
# Every interface taken from ADLX must be released before terminate, otherwise
# ADLXTerminate returns ADLX_ORPHAN_OBJECTS -- the Rust FFI must model this.
report["release_refcounts"] = {
    "perfSvc": vcall(svc.value, 1, C.c_long, [C.c_void_p])(svc.value),
    "targetGPU": vcall(target.value, GPU["Release"], C.c_long, [C.c_void_p])(target.value),
}
rterm = term()
report["terminate_res"] = res_name(rterm)
save()


def num(vals):
    return [v for v in vals if isinstance(v, (int, float))]


tgt = next((g for g in items if g.get("is_target")), {})
usage = num([s.get("gpu_use_pct") for s in samples])
vram = num([s.get("vram_used_mb") for s in samples])
report["verdict"] = {
    "adlx_initialised": True,
    "target_gpu_found": bool(tgt),
    "target_identity": tgt.get("PNPString"),
    "vram_total_mb_adlx": tgt.get("total_vram_mb"),
    "gpu_usage_samples_ok": len(usage),
    "gpu_usage_range": [min(usage), max(usage)] if usage else None,
    "vram_used_samples_ok": len(vram),
    "vram_used_range_mb": [min(vram), max(vram)] if vram else None,
    "feasible_for_m2_gpu_util": bool(usage) and caps.get("IsSupportedGPUUsage", {}).get("supported", False),
    "feasible_for_m2_vram": bool(vram) and caps.get("IsSupportedGPUVRAM", {}).get("supported", False),
}
save()
print(json.dumps(report["verdict"], indent=2))
print("wrote", OUT)
