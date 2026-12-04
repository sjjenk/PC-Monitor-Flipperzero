"""Throwaway summariser for the ADLX feasibility artifacts (diagnostics only).

Compares, sample by sample, what ADLX reported for the discrete RX 9060 XT
against what PDH reported for the same adapter at the same instant. The PDH
instance names carry the adapter LUID, which is what ties a PDH instance to an
ADLX adapter (identity enforcement requirement from amendment 1/2).
"""
import json
import sys

DGPU_LUID = "159e1"      # discrete RX 9060 XT (DEV_7590) as seen in PDH instances
IGPU_LUID = "17955"      # iGPU (DEV_164E) -- must never be reported as the GPU metric


def dig(obj, name):
    """Read a PDH pseudo-dict whose keys contain spaces/parens."""
    if not isinstance(obj, dict):
        return {}
    return obj


def main(paths):
    for path in paths:
        d = json.load(open(path, encoding="utf-8"))
        v = d["verdict"]
        print("== %s" % path)
        print("   runtime %s  adlx_total_vram_mb=%s  util%s  vram_used%s  terminate=%s"
              % (d["runtime"]["decoded"], v["vram_total_mb_adlx"],
                 v["gpu_usage_range"], v["vram_used_range_mb"], d["terminate_res"]))
        print("   %-3s %8s %10s %14s %14s %12s" %
              ("t", "adlx_use", "adlx_vram", "pdh_dgpu_MB", "pdh_3d_dgpu", "pdh_3d_igpu"))
        for s in d["samples"]:
            pdh = s.get("pdh") or {}
            ded = dig(pdh.get("dedicated_usage_mb"), None)
            eng = dig(pdh.get("engine_util_pct_max"), None)
            dg_ded = [v2 for k, v2 in ded.items() if DGPU_LUID in k]
            dg_3d = [v2 for k, v2 in eng.items() if DGPU_LUID in k and "engtype_3d" in k]
            ig_3d = [v2 for k, v2 in eng.items() if IGPU_LUID in k and "engtype_3d" in k]
            print("   %-3s %8s %10s %14s %14s %12s" %
                  (s["t"], s["gpu_use_pct"], s["vram_used_mb"],
                   round(sum(dg_ded), 1) if dg_ded else "-",
                   round(sum(dg_3d), 2) if dg_3d else "-",
                   round(sum(ig_3d), 2) if ig_3d else "-"))
        print()


if __name__ == "__main__":
    main(sys.argv[1:] or ["artifacts/m2/adlx_env.json", "artifacts/m2/adlx_env_load.json"])
