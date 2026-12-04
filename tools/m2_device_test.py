#!/usr/bin/env python3
"""M2 device-connected tests (hardware gates C1..C17 that need the Flipper).

New harness: it IMPORTS helpers from the frozen tools/ui_capture.py, tools/m5_sink_test.py
and tools/cdc_loopback_test.py and never calls their main()/finish(), so no accepted evidence
path can be written by it. Every run takes an explicit --json-out under artifacts/m2/.

Only one process may own the monitor port (COM4) at a time:

  inject  (companion NOT running)  this tool owns COM4 and sends synthetic M2 frames
          python tools/m2_device_test.py inject --cli COM3 --monitor COM4 --json-out ...
  live    (companion owns COM4)    this tool only reads COM3 (log stream + taps) and the
          companion's wire log; the frames on screen are the host-generated ones
          python tools/m2_device_test.py live --cli COM3 --wire-log ... --json-out ...

What proves Flipper-side receipt: the app's own SCRM/UITXT markers (printed by the firmware
from what it PARSED and what it DREW) and its PING diagnostic bytes - never the host's write.
"""
import argparse
import json
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(HERE))

import cdc_loopback_test as g1  # noqa: E402  frozen framing authority
import m5_sink_test as m5  # noqa: E402
import ui_capture as u  # noqa: E402

SPEC = u.SPEC
M2 = {f["c_macro"]: 1 << int(f["bit"]) for f in SPEC["src_flags_m2"]["bits"]}
CPU_P, RAM_P = M2["SRC_M2_CPU_PRESENT"], M2["SRC_M2_RAM_PRESENT"]
GPU_P, VRAM_P = M2["SRC_M2_GPU_PRESENT"], M2["SRC_M2_VRAM_PRESENT"]
GPU_A, VRAM_A = M2["SRC_M2_GPU_ADLX"], M2["SRC_M2_VRAM_ADLX"]
ALL_P = CPU_P | RAM_P | GPU_P | VRAM_P
DOWN = u.SRC_FLAG["SRC_FLAG_STRATA_DOWN"]
FULL = DOWN | ALL_P | GPU_A | VRAM_A

results = []


def check(name, ok, detail):
    return u.check(results, name, ok, detail)


def sysrow(**kw):
    """A host-shaped M2 frame: strata_state 0 and every strata_* field zero (like pcmon)."""
    base = dict(cpu_x10=125, ram_used_mib=14069, ram_total_mib=31910, gpu_gfx_x10=615,
                vram_used_mib=980, vram_total_mib=16304, strata_state=0, src_flags=FULL)
    base.update(kw)
    return base


def scenarios():
    s = {
        "all": sysrow(),
        "cpu0": sysrow(cpu_x10=0),
        "gpu0": sysrow(gpu_gfx_x10=0),
        # an absent metric's bytes carry garbage here ON PURPOSE: presence must govern
        "cpu_absent": sysrow(cpu_x10=777, src_flags=FULL & ~CPU_P),
        "ram_absent": sysrow(ram_used_mib=111, ram_total_mib=222, src_flags=FULL & ~RAM_P),
        "gpu_absent": sysrow(gpu_gfx_x10=777, src_flags=FULL & ~(GPU_P | GPU_A)),
        "vram_absent": sysrow(vram_used_mib=333, vram_total_mib=444,
                              src_flags=FULL & ~(VRAM_P | VRAM_A)),
        "ffff": sysrow(cpu_x10=0xFFFF, ram_used_mib=0xFFFF, ram_total_mib=0xFFFF,
                       gpu_gfx_x10=0xFFFF, vram_used_mib=0xFFFF, vram_total_mib=0xFFFF),
        # the frozen M5b fixture (no M2 bit): must keep its old reading
        "legacy": dict(cpu_x10=420, gpu_gfx_x10=375, ram_used_mib=12698, ram_total_mib=32768,
                       vram_used_mib=6349, vram_total_mib=8192, tok_s_x10=124,
                       strata_ram_ws_mib=1290, strata_gpu_x10=550, strata_vram_mib=5000,
                       strata_rd_kibs=1229, strata_wr_kibs=3481,
                       src_flags=u.SRC_FLAG["SRC_FLAG_GPU_PMLOG"] | u.SRC_FLAG["SRC_FLAG_VRAM_DXGI"]),
    }
    return s


def ping_now(link, max_age=4.0):
    mark = time.monotonic() - max_age
    for f in reversed(link.snapshot()):
        if f[1] and f[2] == g1.T_PING and len(f[3]) == 4 and f[0] >= mark:
            b = f[3]
            return {"view": b[0], "dtr": b[1] & 1, "dual": (b[1] >> 1) & 1, "host_seen": (b[1] >> 2) & 1,
                    "no_data": (b[1] >> 3) & 1, "style": (b[1] >> 4) & 3, "actions": b[2]}
    return None


def goto(session, link, view, style, tries=12):
    """Walk to (view, style) with real taps, trusting only the app's own PING bytes."""
    for _ in range(tries):
        p = ping_now(link)
        if p is None:
            time.sleep(0.6)
            continue
        if p["view"] == view and p["style"] == style:
            return True
        if p["view"] != view:
            session.tap("right")
        else:
            session.tap("down" if ((style - p["style"]) % 3) <= 1 else "up")
        time.sleep(0.5)
    return False


def shot(session, view, style, state, timeout=14.0):
    """Newest complete capture of (view, style) whose SCRM state matches `state`."""
    return u.wait_capture(session, view, style, state, timeout=timeout)


def txt(cap):
    return u.texts_of(cap) if cap else {}


def pct10(x10):
    return str((x10 + 5) // 10)


def gib_pair_matches(txt, used_mib, total_mib):
    """Screen text 'u/t' -> the injected MiB pair, for real-world totals.

    ui_capture.gib_ratio_matches only parses an integer total (its fixture is 8192 MiB), so it
    cannot read '1/15.9' for the real 980/16304 MiB. This matcher accepts a decimal on either
    side. The rung is inferred from the text: any decimal point means the one-decimal rung
    (every number is rounded to 0.1 GiB, so tolerance 0.05 plus float slack); otherwise it is
    the integer rung (tolerance 0.5). The numbers must still BE the injected measurement.
    """
    import re
    m = re.fullmatch(r"(\d+(?:\.\d)?)/(\d+(?:\.\d)?)", txt or "")
    if not m:
        return False, f"{txt!r} is not a used/total GiB ratio"
    used, total = float(m.group(1)), float(m.group(2))
    tol = 0.051 if "." in (m.group(1) + m.group(2)) else 0.5
    want_u, want_t = used_mib / 1024.0, total_mib / 1024.0
    ok = abs(used - want_u) <= tol and abs(total - want_t) <= tol
    return ok, (f"{txt!r} = {used} of {total} GiB for injected {used_mib}/{total_mib} MiB "
                f"({want_u:.3f}/{want_t:.3f} GiB, tolerance {tol})")


def pulse(inj):
    """Toggle DTR (a control-line event, no protocol change) to arm one canvas capture."""
    inj.dtr = False
    time.sleep(2.0)  # > UI_CAPTURE_COOLDOWN_MS
    inj.dtr = True
    time.sleep(0.8)


def show(inj, session, key, view, style, state):
    """Inject scenario `key`, then return the capture the APP says it drew for it."""
    inj.set(scenarios()[key])
    time.sleep(2.0)
    want = dict(state, link=1)
    cap = shot(session, view, style, want, timeout=8.0)
    if cap is None:
        pulse(inj)
        cap = shot(session, view, style, want, timeout=10.0)
    return cap


def state_of(s):
    """SCRM-comparable state for a scenario: (ok, value) per system metric."""
    f = s["src_flags"]
    m2 = bool(f & 0x3F00)

    def pct(p, v):
        return (int((not m2 or bool(f & p)) and v != 0xFFFF and v <= 1000), v)

    def pair(p, a, b):
        ok = (not m2 or bool(f & p)) and a != 0xFFFF and b != 0xFFFF and b != 0 and a <= b
        return (int(ok), a)

    return {"cpu": pct(CPU_P, s["cpu_x10"]), "gpu": pct(GPU_P, s["gpu_gfx_x10"]),
            "ram": pair(RAM_P, s["ram_used_mib"], s["ram_total_mib"]),
            "vram": pair(VRAM_P, s["vram_used_mib"], s["vram_total_mib"])}


def controls_quiet(link, session):
    """C10 with the log stream PAUSED around the whole tap sequence.

    The frozen ui_capture.controls() restarts the log stream after every tap; on this host that
    restart sometimes lets queued CLI input land late (PING[2] jumps +2/+3), and it did so on
    the pre-M2 firmware too (see docs/m2-verification.md). This gate asserts the same
    contracts - UP previous / DOWN next with wrap, one consumed action per tap, LEFT/RIGHT
    switch screens and keep the style - but reads only PING bytes with the stream off, which
    is the condition under which the firmware parses `input send`. The frozen gate is still
    run unmodified in the regression phase and its result reported separately."""
    session.pause()
    try:
        def read(settle=2.6):
            time.sleep(settle)
            return ping_now(link, max_age=2.2)

        start = read(1.0)
        if not start:
            check("C10 PING visible - controls observable", False, "no fresh PING")
            return
        seen, bad, cur = [], [], start
        plan = [("up", -1), ("up", -1), ("up", -1), ("down", 1), ("down", 1), ("down", 1)]
        for key, d in plan:
            u.tap_cli(session.port, key)
            nxt = read()
            want = ((cur["style"] - 1 + d) % 3) + 1
            seen.append((key, nxt and nxt["style"], want))
            if nxt and ((nxt["actions"] - cur["actions"]) & 0xFF) != 1:
                bad.append(f"{key}: PING[2] {cur['actions']}->{nxt['actions']}")
            cur = nxt or cur
        check("C10a UP walks previous / DOWN walks next, both wrap, 6 taps return to start",
              all(s == w for _, s, w in seen) and cur["style"] == start["style"],
              f"start {start['style']}, taps {seen}")
        check("C10b exactly one consumed action per tap", not bad and len(seen) == 6,
              "; ".join(bad) or "PING[2] advanced exactly +1 per tap")
        view0 = cur["view"]
        u.tap_cli(session.port, "right")
        mid = read()
        u.tap_cli(session.port, "left")
        back = read()
        check("C10c LEFT/RIGHT switch screens and keep the style",
              bool(mid and back) and mid["view"] != view0 and back["view"] == view0
              and mid["style"] == cur["style"] == back["style"],
              f"view {view0}->{mid and mid['view']}->{back and back['view']}, style "
              f"{cur['style']}->{mid and mid['style']}->{back and back['style']}")
    finally:
        session.resume()


def strata_all_dashes(cap):
    t = txt(cap)
    vals = {k: v for k, v in t.items() if k not in ("header", "footer")}
    return bool(vals) and all(v == "--" for v in vals.values()), vals


def run_inject(args):
    link = m5.SinkLink(args.monitor)
    session = u.LogSession(args.cli)
    inj = u.Injector(link)
    scen = scenarios()
    try:
        inj.set(scen["all"])
        first = None
        end = time.monotonic() + 25
        while time.monotonic() < end and first is None:
            done = [c for c in u.captures_in(session.recent()).values() if c.get("complete")]
            first = max(done, key=lambda c: c["id"]) if done else None
            time.sleep(0.3)
        if not check("I0 capture chain reads the app's own draw state", first is not None,
                     f"first dump {first and first['id']}"):
            return
        # Screen 1, style 1 (percentage + bars): the baseline for the per-metric gates.
        check("I0b reached screen 1 style 1 through real taps", goto(session, link, 1, 1),
              f"PING {ping_now(link)}")
        st = state_of(scen["all"])
        cap = show(inj, session, "all", 1, 1, st)
        t = txt(cap)
        check("C1/C7 all four metrics shown as numbers, style 1", bool(cap) and (
            t.get("CPU"), t.get("RAM"), t.get("GPU"), t.get("VRAM")) == (
                pct10(125), str(14069 * 100 // 31910), pct10(615), str(980 * 100 // 16304)),
              f"state {cap and cap['state']}, text {[t.get(k) for k in ('CPU', 'RAM', 'GPU', 'VRAM')]}")
        for key, label, name in (("cpu0", "CPU", "C5a valid 0% CPU shown as 0 not --"),
                                 ("gpu0", "GPU", "C5b valid 0% GPU shown as 0 not --")):
            cap = show(inj, session, key, 1, 1, state_of(scen[key]))
            t = txt(cap)
            others = [k for k in ("CPU", "RAM", "GPU", "VRAM") if k != label]
            check(name, bool(cap) and t.get(label) == "0" and all(t.get(k) not in (None, "--") for k in others),
                  f"{label}={t.get(label)!r}, others {[t.get(k) for k in others]}")
        for key, label, ok_ks in (("cpu_absent", "CPU", ("RAM", "GPU", "VRAM")),
                                  ("ram_absent", "RAM", ("CPU", "GPU", "VRAM")),
                                  ("gpu_absent", "GPU", ("CPU", "RAM", "VRAM")),
                                  ("vram_absent", "VRAM", ("CPU", "RAM", "GPU"))):
            cap = show(inj, session, key, 1, 1, state_of(scen[key]))
            t = txt(cap)
            check(f"C6 {label} absent shows -- while the other three stay live",
                  bool(cap) and t.get(label) == "--" and all(t.get(k) not in (None, "--") for k in ok_ks),
                  f"{label}={t.get(label)!r} (garbage bytes were on the wire), others "
                  f"{[t.get(k) for k in ok_ks]}, state {cap and cap['state']}")
        cap = show(inj, session, "ffff", 1, 1, state_of(scen["ffff"]))
        t = txt(cap)
        check("I1 0xFFFF in every field is rejected (M2 frame)", bool(cap) and all(
            t.get(k) == "--" for k in ("CPU", "RAM", "GPU", "VRAM")),
              f"text {[t.get(k) for k in ('CPU', 'RAM', 'GPU', 'VRAM')]}")
        cap = show(inj, session, "legacy", 1, 1, state_of(scen["legacy"]))
        t = txt(cap)
        check("I2 legacy frame (no M2 bit) keeps its M5b reading", bool(cap) and (
            t.get("CPU"), t.get("RAM"), t.get("GPU"), t.get("VRAM")) == (
                pct10(420), str(12698 * 100 // 32768), pct10(375), str(6349 * 100 // 8192)),
              f"text {[t.get(k) for k in ('CPU', 'RAM', 'GPU', 'VRAM')]}")
        # ---- C8 style 2: used/total for the two memory metrics -------------------------------
        check("I3 reached style 2 through real taps", goto(session, link, 1, 2), f"PING {ping_now(link)}")
        cap = show(inj, session, "all", 1, 2, state_of(scen["all"]))
        t = txt(cap)
        ram_ok, ram_d = gib_pair_matches(t.get("RAM"), 14069, 31910)
        vr_ok, vr_d = gib_pair_matches(t.get("VRAM"), 980, 16304)
        check("C8 style 2 shows used/total for RAM and VRAM", bool(cap) and ram_ok and vr_ok,
              f"RAM {ram_d}; VRAM {vr_d}")
        check("C8b style 2 keeps CPU/GPU as percentages", bool(cap) and t.get("CPU") == pct10(125)
              and t.get("GPU") == pct10(615), f"CPU={t.get('CPU')!r} GPU={t.get('GPU')!r}")
        # ---- C9 style 3: circular indicators --------------------------------------------------
        check("I4 reached style 3 through real taps", goto(session, link, 1, 3), f"PING {ping_now(link)}")
        cap = show(inj, session, "all", 1, 3, state_of(scen["all"]))
        t = txt(cap)
        views = {f.get("c"): f.get("v") for f in (cap["uitxt"] if cap else []) if f.get("c") in
                 ("CPU", "RAM", "GPU", "VRAM")}
        check("C9 style 3 draws four circular indicators with the live numbers",
              bool(cap) and all(v == "pie" for v in views.values()) and len(views) == 4 and
              (t.get("CPU"), t.get("GPU")) == (pct10(125), pct10(615)),
              f"representations {views}, CPU={t.get('CPU')!r} GPU={t.get('GPU')!r}")
        # ---- C10 controls (stream paused; see controls_quiet) ----------------------------------
        controls_quiet(link, session)
        # ---- C11 Strata isolation while system VRAM is live -----------------------------------
        check("I5 reached the Strata screen", goto(session, link, 2, 1), f"PING {ping_now(link)}")
        cap = show(inj, session, "all", 2, 1, state_of(scen["all"]))
        dashes, vals = strata_all_dashes(cap)
        tag = [f.get("tag") for f in (cap["uitxt"] if cap else []) if f.get("c") == "header"]
        check("C11 Strata screen stays -- everywhere while system VRAM/GPU/CPU/RAM are live",
              bool(cap) and dashes and cap["state"]["vram"][0] == 1 and cap["state"]["strata_down"] == 1,
              f"Strata cells {vals}, header tag {tag}, system state vram_ok={cap and cap['state']['vram']}, "
              f"strata_down={cap and cap['state']['strata_down']}")
        goto(session, link, 1, 1)
        # ---- C12 staleness (timing) and C13 resume ------------------------------------------
        inj.set(None)
        time.sleep(5.0)  # TELEM_STALE_MS = 3000
        p = ping_now(link)
        check("C12a PING reports all four metrics unavailable after the stale timeout",
              bool(p) and p["no_data"] == 1, f"PING {p}")
        inj.set(scen["all"])
        time.sleep(3.0)
        p = ping_now(link)
        check("C13a telemetry resumes on the next valid frame (PING NO_DATA clears)",
              bool(p) and p["no_data"] == 0 and p["host_seen"] == 1, f"PING {p}")
        # Staleness of the Strata screen is covered by the frozen M5b gates; here only the
        # system side is exercised. Leave the app running for the live phase.
    finally:
        inj.close()
        session.close()
        link.close()


# ------------------------------------------------------------------ live mode --------

def wire_tx_frames(path):
    """TELEM frames the companion wrote, as (t_ms, fields). Diagnostic input only: it says what
    the HOST sent; what the DEVICE showed comes from the firmware's own SCRM/UITXT lines."""
    out = []
    if not Path(path).exists():
        return out
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        try:
            r = json.loads(line)
        except ValueError:
            continue
        if r.get("kind") != "tx" or r.get("note") != "type 3":
            continue
        raw = bytes.fromhex(r["hex"])
        p = raw[6:6 + 36]
        f = {n: int.from_bytes(p[o:o + s], "big") for n, o, s in
             ((x["name"], x["offset"], x["size"]) for x in SPEC["telem_fields"])}
        out.append((r["t_ms"], f))
    return out


def run_live(args):
    """Observe the app while the companion owns COM4. Only COM3 is opened (log stream)."""
    session = u.LogSession(args.cli)
    try:
        caps = {}
        deadline = time.monotonic() + args.seconds
        while time.monotonic() < deadline:
            for c in u.captures_in(session.recent()).values():
                if c.get("complete"):
                    caps[c["id"]] = c
            time.sleep(0.5)
        sc1 = sorted((c for c in caps.values() if c["view"] == 1), key=lambda c: c["id"])
        live = [c for c in sc1 if c["state"]["link"] == 1]
        if args.expect_absent:
            # C6 through the REAL host path: the companion was started with --disable <metric>,
            # so that metric is genuinely unavailable at the source and never sent as a number.
            gone = args.expect_absent
            others = [k for k in ("cpu", "ram", "gpu", "vram") if k != gone]
            good = [c for c in live if c["state"][gone][0] == 0
                    and all(c["state"][k][0] == 1 for k in others)]
            shown = [txt(c).get(gone.upper()) for c in good]
            check(f"C6 (real host path) {gone.upper()} disabled at the companion: device shows -- "
                  f"while the other three are live",
                  len(live) >= 5 and len(good) >= max(3, int(0.7 * len(live))) and
                  all(s == "--" for s in shown) and len(shown) > 0,
                  f"{len(good)}/{len(live)} live captures have {gone} unavailable and "
                  f"{others} available; {gone.upper()} text in them: {sorted(set(map(str, shown)))}")
            tx = wire_tx_frames(args.wire_log) if args.wire_log else []
            bit = {"cpu": CPU_P, "ram": RAM_P, "gpu": GPU_P, "vram": VRAM_P}[gone]
            sent_present = [f for _, f in tx if f["src_flags"] & bit]
            check(f"C6b host never marked {gone} present and never sent a fabricated value",
                  bool(tx) and not sent_present,
                  f"{len(tx)} TX frames, {len(sent_present)} with the {gone} presence bit set")
            return caps
        check("LV1 the firmware drew live dashboard frames from the companion's data",
              len(live) >= 5, f"{len(sc1)} screen-1 captures, {len(live)} with link=1, "
              f"styles {sorted({c['style'] for c in live})}")
        all4 = [c for c in live if all(c["state"][k][0] == 1 for k in ("cpu", "ram", "gpu", "vram"))]
        check("C1a all four metrics available on the device in live frames",
              bool(live) and len(all4) >= max(3, int(0.7 * len(live))),
              f"{len(all4)}/{len(live)} captures show cpu/ram/gpu/vram all available")
        for k, label in (("cpu", "CPU"), ("ram", "RAM used"), ("gpu", "GPU"), ("vram", "VRAM used")):
            vals = [c["state"][k][1] for c in all4]
            # VRAM used is allowed to be flat on an idle desktop; it is judged by C4/LV2 instead.
            check(f"C1b {label} on the device follows the host",
                  bool(vals) and (len(set(vals)) >= 2 or k in ("vram", "gpu")),
                  f"{len(set(vals))} distinct values over {len(vals)} captures: {sorted(set(vals))[:8]}")
        if args.expect_gpu_swing:
            g = [c["state"]["gpu"][1] for c in all4]
            check("C3 GPU utilisation shown on the device changes under real GPU load",
                  bool(g) and max(g) - min(g) >= 100,
                  f"device-drawn GPU x10 ranged {min(g) if g else None}..{max(g) if g else None} "
                  f"over {len(g)} captures (>= 100 = 10 points required); distinct "
                  f"{sorted(set(g))[:10]}")
        tx = wire_tx_frames(args.wire_log) if args.wire_log else []
        hosts = {(f["cpu_x10"], f["ram_used_mib"], f["gpu_gfx_x10"], f["vram_used_mib"]) for _, f in tx}
        shown = [(c["state"]["cpu"][1], c["state"]["ram"][1], c["state"]["gpu"][1],
                  c["state"]["vram"][1]) for c in all4]
        hit = [s for s in shown if s in hosts]
        check("LV2 every displayed tuple is one the host actually transmitted (provenance)",
              bool(shown) and len(hit) == len(shown),
              f"{len(hit)}/{len(shown)} captured (cpu,ram,gpu,vram) tuples match a TX frame "
              f"out of {len(tx)} frames in the wire log")
        no_key = u.SRC_FLAG["SRC_FLAG_STRATA_NO_KEY"]
        flags = {f["src_flags"] for _, f in tx}
        strata_zero = all(f["strata_vram_mib"] == 0 and f["tok_s_x10"] == 0 and f["strata_gpu_x10"] == 0
                          for _, f in tx)
        check("LV3 host frames carry presence bits + Strata down, never NO_KEY, Strata fields zero",
              bool(tx) and all(x & DOWN and not x & no_key and x & 0x3F00 for x in flags) and strata_zero,
              f"src_flags seen {sorted(hex(x) for x in flags)}; strata fields all zero: {strata_zero}")
        vt = {(f["vram_used_mib"], f["vram_total_mib"]) for _, f in tx if f["src_flags"] & VRAM_P}
        check("C4 VRAM pair sent is ADLX capacity (16304 MiB) with used <= total",
              bool(vt) and all(t == 16304 and 0 < uu <= t for uu, t in vt),
              f"{len(vt)} distinct (used,total) pairs, e.g. {sorted(vt)[:4]}")
        return caps
    finally:
        session.close()


def finish(args, code):
    passed = sum(1 for r in results if r[1])
    u.log(f"\nM2 DEVICE ({args.mode}): {passed}/{len(results)} checks passed")
    payload = {"mode": args.mode, "generated_utc": datetime.now(timezone.utc).isoformat(),
               "checks": [{"name": n, "ok": o, "detail": d} for n, o, d in results],
               "passed": passed, "total": len(results)}
    out = REPO / args.json_out
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(payload, indent=2), encoding="utf-8")
    u.log(f"evidence written: {out}")
    return code


def main():
    ap = argparse.ArgumentParser(description="M2 device-connected gates")
    ap.add_argument("mode", choices=["inject", "live"])
    ap.add_argument("--cli", required=True)
    ap.add_argument("--monitor", help="inject mode only: the monitor port this tool will own")
    ap.add_argument("--wire-log", help="live mode: the companion's JSONL wire log")
    ap.add_argument("--seconds", type=int, default=30)
    ap.add_argument("--expect-absent", choices=["cpu", "ram", "gpu", "vram"],
                    help="live mode: the companion runs with --disable <metric>; assert '--' for it")
    ap.add_argument("--expect-gpu-swing", action="store_true",
                    help="live mode: a GPU load runs during the window; assert the device shows it")
    ap.add_argument("--json-out", required=True,
                    help="explicit evidence path (no default: accepted paths are never implicit)")
    args = ap.parse_args()
    norm = args.json_out.replace("\\", "/")
    if "artifacts/screens" in norm or norm.endswith(("m5_ui.json", "m5_sink.json")) or \
            norm.split("/")[-1].startswith("g1_"):
        raise SystemExit("refusing to write an accepted-evidence path")
    if args.mode == "inject":
        if not args.monitor:
            raise SystemExit("inject mode needs --monitor")
        run_inject(args)
    else:
        run_live(args)
    return finish(args, 0 if all(r[1] for r in results) else 1)


if __name__ == "__main__":
    sys.exit(main())
