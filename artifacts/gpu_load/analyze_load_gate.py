"""Analyse one run of run_load_gate.ps1 (throwaway tooling, not shipped).

Joins three independent records on one clock:
  * ADLX GPU utilisation + VRAM, 1 Hz, from pcmon's wire log (tick clock -> UTC);
  * PDH "GPU Engine" counters per adapter LUID and for the gpuload pid - used ONLY to say
    which adapter the workload ran on. Their magnitude is not a valid percentage here
    (Get-Counter's short window reports values far above 100), so no utilisation claim is
    taken from PDH; only the relative split between adapters is used;
  * the phase plan (idle / load / recovery) written by the runner.

Gates (docs/m2-verification.md section 3A item 8, made explicit):
  L1 the workload ran on the pinned adapter (PDH, per pid): dGPU LUID >> every other LUID;
  L2 ADLX utilisation under load exceeds idle by >= 10 points (medians, ramp excluded);
  L3 ADLX returns toward idle after the load (recovery median <= idle median + 5);
  L4 every non-warm-up ADLX sample is live, sourced ADLX, finite, 0..100;
  L5 VRAM used/total live in every sample, total constant, used <= total.
No sample is edited or smoothed; medians are printed next to the raw series.
"""
import ctypes
import json
import statistics
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

out = Path(sys.argv[1])
dgpu_luid = (sys.argv[2] if len(sys.argv) > 2 else "0x00000000_0x00017006").lower()

# tick clock -> UTC from one simultaneous reading of both
ctypes.windll.kernel32.GetTickCount64.restype = ctypes.c_uint64
boot_utc = time.time() - ctypes.windll.kernel32.GetTickCount64() / 1000.0


def tick_to_utc(ms):
    return boot_utc + ms / 1000.0


def parse_utc(s):
    head, _, frac = s.rstrip("Z").partition(".")
    return datetime.fromisoformat(f"{head}.{frac[:6]}+00:00").timestamp()


tl = json.loads((out / "pdh_timeline.json").read_text(encoding="utf-8-sig"))
plan = tl["plan"]
load_start = parse_utc(tl["load_start_utc"])
load_end = load_start + plan["load_s"]
rows = tl["pdh"]

adlx = []
for line in (out / "adlx_wire.jsonl").read_text(encoding="utf-8").splitlines():
    rec = json.loads(line)
    if rec.get("kind") != "sample":
        continue
    s = rec["snapshot"]
    g, v = s["gpu"], s["vram"]
    adlx.append({
        "t": tick_to_utc(s["sampled_at_ms"]),
        "gpu_ok": bool(g["available"]),
        "gpu": (g["value"] / 10.0 if g["value"] is not None else None),
        "gpu_src": g["source"], "gpu_reason": g["reason"],
        "vram_ok": bool(v["available"]), "vram": v["value"],
        "ident": s.get("gpu_identity"), "adlx_version": s.get("adlx_version"),
    })
for a in adlx:
    a["phase"] = "idle" if a["t"] < load_start else ("load" if a["t"] < load_end else "recovery")


def med(x):
    return statistics.median(x) if x else None


def window(phase, lo=0.0, hi=None):
    """Live ADLX samples of one phase. `lo`/`hi` are seconds after the phase START (idle
    starts at the first sample, load at load_start, recovery at load_end), so a trim can
    only ever drop the ramp/decay edge it names - never a whole phase."""
    start = {"idle": adlx[0]["t"], "load": load_start, "recovery": load_end}[phase]
    out_ = []
    for a in adlx:
        if a["phase"] != phase or not a["gpu_ok"]:
            continue
        rel = a["t"] - start
        if rel >= lo and (hi is None or rel < hi):
            out_.append(a["gpu"])
    return out_


# Drop the first 3 s of load (ramp) and the first 4 s of recovery (decay): reported, not hidden.
idle = window("idle")
load = window("load", 3.0, plan["load_s"] - 1)
rec = window("recovery", 4.0)

# PDH: which adapter ran gpuload (sum over the load phase of the per-pid engine counters)
pid_luid = {}
for r in rows:
    for k, v in (r.get("gpuload_by_luid_engtype") or {}).items():
        luid = k.split("/")[0]
        pid_luid[luid] = pid_luid.get(luid, 0.0) + float(v)
on_dgpu = pid_luid.get(dgpu_luid, 0.0)
on_other = sum(v for k, v in pid_luid.items() if k != dgpu_luid)

res = []


def gate(name, ok, detail):
    res.append({"name": name, "ok": bool(ok), "detail": detail})
    print(("PASS" if ok else "FAIL"), name, "-", detail)


gate("L1 workload ran on the pinned dGPU (PDH per-pid split, independent of ADLX)",
     on_dgpu > 0 and on_dgpu > 20 * max(on_other, 1e-9),
     f"gpuload engine counters summed over the run: dGPU {dgpu_luid} = {on_dgpu:.0f}, "
     f"every other adapter = {on_other:.0f} ({pid_luid})")
gate("L2 ADLX GPU utilisation rises >= 10 points under load",
     bool(idle and load) and med(load) - med(idle) >= 10.0,
     f"idle median {med(idle)} % (n={len(idle)}), load median {med(load)} % (n={len(load)}), "
     f"delta {None if not (idle and load) else round(med(load) - med(idle), 1)} points")
gate("L3 ADLX returns toward idle after the load",
     bool(rec and idle) and med(rec) <= med(idle) + 5.0,
     f"recovery median {med(rec)} % (n={len(rec)}) vs idle median {med(idle)} %")
bad = [a for a in adlx if not a["gpu_ok"] and a["gpu_reason"] != "warming-up"]
live = [a for a in adlx if a["gpu_ok"]]
gate("L4 every non-warm-up ADLX sample is live, sourced ADLX and within 0..100",
     not bad and bool(live) and all(a["gpu_src"] == "ADLX" and 0.0 <= a["gpu"] <= 100.0 for a in live)
     and len(live) >= 40,
     f"{len(live)} live samples, {len(bad)} unexpected non-live "
     f"({[a['gpu_reason'] for a in bad][:3]}), warm-up discards "
     f"{sum(1 for a in adlx if not a['gpu_ok'] and a['gpu_reason'] == 'warming-up')}")
vr = [a for a in adlx if a["vram_ok"]]
tot = {tuple(a["vram"])[1] for a in vr}
gate("L5 VRAM live every sample, total constant, used <= total",
     len(vr) == len(adlx) and len(tot) == 1 and all(a["vram"][0] <= a["vram"][1] for a in vr),
     f"{len(vr)}/{len(adlx)} live, totals {sorted(tot)}, used min/max "
     f"{min(a['vram'][0] for a in vr) if vr else None}/{max(a['vram'][0] for a in vr) if vr else None} MiB")

report = {
    "generated_utc": datetime.now(timezone.utc).isoformat(),
    "plan": plan, "gpuload_pid": tl.get("gpuload_pid"),
    "registry_restored": tl.get("registry_restored"),
    "identity": next((a["ident"] for a in adlx if a["ident"]), None),
    "adlx_version": next((a["adlx_version"] for a in adlx if a["adlx_version"]), None),
    "medians": {"idle": med(idle), "load": med(load), "recovery": med(rec)},
    "series": [{"t_rel_load_start": round(a["t"] - load_start, 2), "phase": a["phase"],
                "gpu_pct": a["gpu"], "gpu_live": a["gpu_ok"], "gpu_reason": a["gpu_reason"],
                "vram": a["vram"]} for a in adlx],
    "pdh_gpuload_engine_by_luid": pid_luid,
    "gates": res, "passed": sum(1 for g in res if g["ok"]), "total": len(res),
}
(out / "load_gate_report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
print(f"LOAD GATE: {report['passed']}/{report['total']}  -> {out / 'load_gate_report.json'}")
print("series (t_rel_load_start, gpu %):", [(s["t_rel_load_start"], s["gpu_pct"]) for s in report["series"]])
sys.exit(0 if report["passed"] == report["total"] else 1)
