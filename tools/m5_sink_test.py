#!/usr/bin/env python3
"""M5 acceptance gate for the pc_monitor app (host-as-sink view).

This is deliberately a SEPARATE file from cdc_loopback_test.py: that harness is the
frozen G1 evidence and asserts ECHO behaviour, which pc_monitor intentionally does not
do (it is a producer, not an echo endpoint). Framing is imported from it instead of
re-implemented, so the two gates can never disagree about the wire format - and
tools/fap_meta.py --check-proto fails if the imported constants drift from
protocol/v1/protocol.json.

Checks (7, same shape as G1 so the reports read alike):
  C1 both CDC interfaces enumerated: monitor if produces protocol frames unprompted,
     CLI if still answers
  C2 HELLO -> STATIC(44B) + PING(4B)
  C3 PASSIVE 30 s: send nothing, still >=28 valid TELEM at ~1 Hz, contiguous seq,
     0 CRC errors, placeholder payload invariant (zeros + SRC_FLAG_STRATA_DOWN)
  C4 LEFT/RIGHT move the UI - read back from the diagnostic PING payload
  C5 OK emits REQ_SCAN
  C6 hostile RX (garbage, bad CRC, truncated, 0xF7 flood) must not corrupt the
     outgoing TELEM stream or wedge the app
  C7 BACK exits: monitor interface disappears, CLI survives, uptime never resets

M5b adds three checks WITHOUT touching C1..C7 (run them with --json-out m5_ui.json so
the accepted m5_sink.json stays exactly as it was):
  C8 UP/DOWN cycle the three display styles and wrap at both ends (PING[1] bits 5:4)
  C9 with no valid inbound TELEM, every PING reports the metrics-unavailable bit
     (PING[1] bit3) - the app's own placeholder frames must never read as data
  C10 one physical tap consumes exactly one action (PING[2]); press+release is one
     action, and press+long+release is still one action

Usage:
  python tools/m5_sink_test.py --cli COM3 --monitor COM4 --seconds 30 --json-out m5_sink.json
"""

import argparse
import json
import random
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cdc_loopback_test as g1  # frozen G1 harness: framing authority
import serial

REPO = Path(__file__).resolve().parent.parent

SRC_FLAG_STRATA_DOWN = 1 << 6
# Diagnostic PING bits as documented in protocol/v1/protocol.json. C1..C7 only ever read
# PING[0] and the payload length, so widening these constants cannot change them.
PING_NO_DATA = 1 << 3
PING_STYLE_SHIFT = 4
PING_STYLE_MASK = 0x03
SPEC_PATH = REPO / "protocol" / "v1" / "protocol.json"
SPEC = json.loads(SPEC_PATH.read_text(encoding="utf-8"))


def log(msg):
    print(msg, flush=True)


def cli(cmd, port, timeout=10):
    """Run one Flipper CLI command (interface 0) and return the transcript."""
    res = subprocess.run(
        [sys.executable, str(REPO / "tools" / "flipper_cli.py"), cmd,
         "--port", port, "--timeout", str(timeout)],
        capture_output=True, text=True)
    return res.stdout + res.stderr


def uptime_seconds(transcript):
    m = re.search(r"Uptime: (?:(\d+)h)?(?:(\d+)m)?(\d+)s", transcript)
    if not m:
        return None
    h, mnt, s = (int(x) if x else 0 for x in m.groups())
    return h * 3600 + mnt * 60 + s


class SinkLink:
    """Reads the monitor interface and parses it with the frozen harness parser."""

    def __init__(self, port):
        self.ser = serial.Serial(port, 9600, timeout=0.1)
        self.ser.dtr = True
        self.ser.reset_input_buffer()
        self.lock = threading.Lock()
        self.frames = []      # (t, ok, type, payload, why)
        self.buf = b""
        self.stop = False
        self.rx_bytes = 0
        self.th = threading.Thread(target=self._pump, daemon=True)
        self.th.start()

    def _pump(self):
        while not self.stop:
            chunk = self.ser.read(512)
            if chunk:
                self.rx_bytes += len(chunk)
                self.buf += chunk
                for item in self._consume():
                    self.frames.append((time.monotonic(),) + item)
            time.sleep(0.01)

    def _consume(self):
        """Front consumer: yields complete frames, keeps a possible partial tail.
        Uses the harness's constants and CRC so this gate cannot disagree with G1;
        --selftest below proves it agrees with g1.parse_frames() byte for byte."""
        out, buf, i = [], self.buf, 0
        while i < len(buf):
            if buf[i] != g1.MAGIC[0]:
                i += 1
                continue
            if len(buf) - i < g1.HDR_LEN:
                break
            if buf[i + 1] != g1.MAGIC[1]:
                i += 1
                continue
            ver, mtype = buf[i + 2], buf[i + 3]
            plen = (buf[i + 4] << 8) | buf[i + 5]
            if plen > g1.MAX_PAYLOAD:
                i += 1
                continue
            flen = g1.OVERHEAD + plen
            if len(buf) - i < flen:
                break
            if ver != g1.VER:
                i += flen
                continue
            want, got = g1.crc8(buf[i + 2:i + 6 + plen]), buf[i + flen - 1]
            payload = bytes(buf[i + 6:i + 6 + plen])
            out.append((want == got, mtype, payload, "" if want == got else "bad_crc"))
            i += flen
        self.buf = buf[i:]
        return out

    def snapshot(self):
        with self.lock:
            return list(self.frames)

    def wait_for(self, predicate, timeout):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            for f in self.snapshot():
                if predicate(f):
                    return f
            time.sleep(0.05)
        return None

    def send(self, data):
        self.ser.write(data)
        self.ser.flush()

    def close(self):
        self.stop = True
        self.th.join(timeout=1.0)
        try:
            self.ser.close()
        except Exception:
            pass


def telem_frames(frames):
    return [f for f in frames if f[1] and f[2] == g1.T_TELEM]


def check_seq(telem):
    """Returns (gaps, lost, dups, out_of_order) using the u8 wrap math from the spec."""
    gaps = lost = dups = bad = 0
    prev = None
    for _, _, _, payload, _ in telem:
        seq = payload[0]
        if prev is not None:
            delta = (seq - prev) & 0xFF
            if delta == 0:
                dups += 1
            elif delta == 1:
                pass
            else:
                gaps += 1
                lost += delta - 1
                if delta > 128:
                    bad += 1  # went backwards: never legal from one emission to the next
        prev = seq
    return gaps, lost, dups, bad


def check_placeholder(payload):
    """M5 invariant: every metric byte is 0, src_flags = STRATA_DOWN, only seq moves."""
    if len(payload) != SPEC["telem_payload_len"]:
        return f"payload is {len(payload)}B"
    if payload[1:SPEC["telem_fields"][-1]["offset"]] != bytes(SPEC["telem_payload_len"] - 1 - 2):
        return "metric fields are not zero: " + payload[1:34].hex()
    flags = (payload[34] << 8) | payload[35]
    if flags != SRC_FLAG_STRATA_DOWN:
        return f"src_flags=0x{flags:04X}, expected 0x{SRC_FLAG_STRATA_DOWN:04X}"
    return None


FROZEN = {
    # G1 evidence. Any change here means the accepted transport proof is no longer the
    # thing that was tested -> stop and report, do not "fix" it.
    "flipper/applications_user/cdc_probe/cdc_probe.c":
        "5313f75f1ff30b89c10618b40a51b4eea96bb471d8d1bc61cd1303db81022b3a",
    "flipper/applications_user/cdc_probe/proto.h":
        "ecb9b6708b2671ec65d55710b48b4eda41941f39b6312add1b4229d6a730478a",
    "tools/cdc_loopback_test.py":
        "b737907523a934864a9028490a833a8900e202bfac4d75aa20c9c5a4c21536e1",
    "g1_10k.json":
        "829c25c2497c2075f135cce21ac4916b790fb55893210535758eb7bf44e4c828",
}


def check_frozen():
    import hashlib
    bad = []
    for rel, want in FROZEN.items():
        path = REPO / rel
        if not path.exists():
            bad.append(f"{rel}: missing")
            continue
        got = hashlib.sha256(path.read_bytes()).hexdigest()
        if got != want:
            bad.append(f"{rel}: {got[:16]} != {want[:16]}")
    return bad


def selftest():
    """C0: this file's front-consumer must agree with the frozen harness parser."""
    rng = random.Random(11)
    stream = b""
    for i in range(40):
        mtype = rng.choice([g1.T_HELLO, g1.T_TELEM, g1.T_STATIC, g1.T_PING])
        payload = g1.telem_payload(i, rng) if mtype == g1.T_TELEM else bytes(rng.randrange(0, 5))
        stream += g1.build_frame(mtype, payload, bad_crc=(i % 7 == 0))
        stream += bytes(rng.randrange(256) for _ in range(rng.randrange(0, 9)))
        if i % 11 == 0:
            stream += bytes([g1.MAGIC[0]]) * 5
    link = SinkLink.__new__(SinkLink)  # no serial port needed
    link.buf = stream
    mine = link._consume()
    theirs = list(g1.parse_frames(stream))
    same = len(mine) == len(theirs) and all(
        (a[0], a[1], a[2], a[3]) == b for a, b in zip(mine, theirs))
    return same, len(mine), len(theirs), link.buf


def probe_port(port):
    """Classify a port WITHOUT the harness's identify_port(): that one sends a HELLO
    and expects an echo, which is exactly what pc_monitor must not do."""
    try:
        ser = serial.Serial(port, 9600, timeout=0.2)
    except Exception:
        return None, b""
    try:
        ser.dtr = True
        buf = b""
        end = time.monotonic() + 2.5
        while time.monotonic() < end:
            buf += ser.read(256)
    finally:
        ser.close()
    good = [f for f in g1.parse_frames(buf) if f[0]]
    if len(good) >= 2 and any(f[1] in (g1.T_TELEM, g1.T_PING, g1.T_STATIC) for f in good):
        return "monitor", buf
    text = buf.decode("utf-8", "replace")
    if ">" in text or "Flipper" in text or "command" in text.lower():
        return "cli", buf
    return None, buf


def port_names():
    return sorted(p.device for p in g1.find_flipper_ports())


def tap(cli_port, key):
    """Inject one tap. `input send <key> short` is NOT equivalent: the CLI publishes
    Press and Release straight to the input pubsub and the service never synthesises
    the Short event a real button would produce (proven on hardware). The app acts on
    the Release edge, so press+release is the faithful injection of one tap."""
    cli(f"input send {key} press", cli_port)
    cli(f"input send {key} release", cli_port)


def last_ping_view(link):
    for f in reversed(link.snapshot()):
        if f[1] and f[2] == g1.T_PING and len(f[3]) == 4:
            return f[3][0], f[3][1]
    return None, None


def count_type(link, mtype, since=None):
    return sum(1 for f in link.snapshot() if f[1] and f[2] == mtype and
               (since is None or f[0] >= since))


def main():
    ap = argparse.ArgumentParser(description="M5 acceptance gate (host as sink)")
    ap.add_argument("--cli", help="interface 0 port")
    ap.add_argument("--monitor", help="interface 1 port")
    ap.add_argument("--seconds", type=int, default=30, help="passive sink window")
    ap.add_argument("--json-out", default="m5_sink.json")
    ap.add_argument("--selftest-only", action="store_true")
    args = ap.parse_args()

    results, evidence = [], {}

    frozen_bad = check_frozen()
    results.append(("F0 frozen G1 evidence intact", not frozen_bad,
                    "all 4 hashes match" if not frozen_bad else "; ".join(frozen_bad)))
    if frozen_bad:
        report(results, evidence, args.json_out)
        return 1

    ok0, n_mine, n_theirs, residual = selftest()
    results.append(("C0 parser parity with G1 harness", ok0 and residual == b"",
                    f"{n_mine} vs {n_theirs} frames, residual {len(residual)}B"))
    if args.selftest_only:
        report(results, evidence, args.json_out)
        return 0 if ok0 else 1

    cli_port, mon_port = args.cli, args.monitor
    if not (cli_port and mon_port):
        names = port_names()
        log(f"probing ports: {names}")
        for name in names:
            kind, _ = probe_port(name)
            log(f"  {name} -> {kind or 'silent'}")
            if kind == "monitor" and mon_port is None:
                mon_port = name
            elif kind == "cli" and cli_port is None:
                cli_port = name
    results.append(("C1 dual CDC: monitor + CLI both identified",
                    bool(mon_port and cli_port), f"monitor={mon_port} cli={cli_port}"))
    if not (mon_port and cli_port):
        report(results, evidence, args.json_out)
        return 1

    up_before = uptime_seconds(cli(f"uptime", cli_port))
    evidence["uptime_before"] = up_before

    link = SinkLink(mon_port)
    try:
        # C1b: monitor if speaks the protocol unprompted, CLI still answers
        unprompted = link.wait_for(lambda f: f[1] and f[2] in (g1.T_TELEM, g1.T_PING), 4.0)
        cli_alive = "Uptime:" in cli("uptime", cli_port)
        results.append(("C1b monitor streams unprompted, CLI alive",
                        unprompted is not None and cli_alive,
                        f"first={g1.TYPE_NAMES.get(unprompted[2]) if unprompted else None} "
                        f"cli={cli_alive}"))

        # C2 handshake
        before = len(link.snapshot())
        link.send(g1.build_frame(g1.T_HELLO, b""))
        stat = link.wait_for(lambda f: f[1] and f[2] == g1.T_STATIC and
                            len(f[3]) == SPEC["static_payload_len"], 3.0)
        ping = link.wait_for(lambda f: f[1] and f[2] == g1.T_PING and len(f[3]) == 4, 3.0)
        results.append(("C2 HELLO -> STATIC(44B) + PING(4B)", bool(stat and ping),
                        f"static={bool(stat)} ping={bool(ping)}"))

        # C3 passive sink window: send NOTHING, the Flipper must keep producing
        t_start = time.monotonic()
        mark = len(link.snapshot())
        time.sleep(args.seconds)
        window = [f for f in link.snapshot()[mark:] if f[0] >= t_start]
        telem = telem_frames(window)
        bad_rx = [f for f in window if not f[1]]
        echoes = [f for f in window if f[1] and f[2] == g1.T_HELLO]
        gaps, lost, dups, backwards = check_seq(telem)
        stamps = [f[0] for f in telem]
        deltas = [round((b - a) * 1000) for a, b in zip(stamps, stamps[1:])]
        mean_ms = round(sum(deltas) / len(deltas)) if deltas else 0
        worst = max((d for d in deltas if d > 0), default=0)
        placeholder_bad = [check_placeholder(f[3]) for f in telem]
        placeholder_bad = [p for p in placeholder_bad if p]
        expected = args.seconds - 2
        results.append(("C3 passive sink: 1 Hz TELEM, seq clean, 0 CRC",
                        len(telem) >= expected and gaps == 0 and dups == 0 and
                        backwards == 0 and not bad_rx and not placeholder_bad,
                        f"{len(telem)} TELEM in {args.seconds}s, mean {mean_ms}ms, "
                        f"max {worst}ms, gaps {gaps}, dups {dups}, lost {lost}, "
                        f"crc_err {len(bad_rx)}, payload_invariant_fail {len(placeholder_bad)}"))
        evidence["passive"] = {"telem": len(telem), "mean_ms": mean_ms, "max_ms": worst,
                               "gaps": gaps, "dups": dups, "lost": lost,
                               "crc_errors": len(bad_rx),
                               "placeholder_failures": placeholder_bad[:5],
                               "echoes": len(echoes)}

        # C4 navigation, read back out of the diagnostic PING payload
        v0, _flags = last_ping_view(link)
        tap(cli_port, "right")
        right = link.wait_for(lambda f: f[1] and f[2] == g1.T_PING and len(f[3]) == 4 and f[3][0] == 2, 4.0)
        tap(cli_port, "left")
        left = link.wait_for(lambda f: f[1] and f[2] == g1.T_PING and len(f[3]) == 4 and f[3][0] == 1, 4.0)
        results.append(("C4 LEFT/RIGHT switch views (PING[0] 1<->2)", bool(right and left),
                        f"start view={v0} -> right={bool(right)} -> left={bool(left)}"))

        # C5 OK emits REQ_SCAN
        since = time.monotonic()
        tap(cli_port, "ok")
        scan = link.wait_for(lambda f: f[1] and f[2] == g1.T_REQSCAN and f[0] >= since, 4.0)
        results.append(("C5 OK -> REQ_SCAN on the wire", scan is not None,
                        f"reqscan={scan is not None}"))

        # C6 hostile RX must not corrupt the outgoing stream
        rng = random.Random(5)
        base = telem_frames(link.snapshot())
        base_seq = base[-1][3][0] if base else None
        hostile = (bytes(rng.randrange(256) for _ in range(200)) +
                   g1.build_frame(g1.T_TELEM, g1.telem_payload(1, rng), bad_crc=True) +
                   g1.build_frame(g1.T_PING, b"\x00\x00\x00\x01", bad_crc=True) +
                   g1.build_frame(g1.T_HELLO, b"")[:5] +
                   bytes([g1.MAGIC[0]]) * 64 +
                   b"\xf7\x50\x01\x03\xff\xff" +
                   g1.build_frame(g1.T_STATIC, bytes(44)))
        link.send(hostile)
        time.sleep(args.seconds // 3 or 10)
        after = telem_frames(link.snapshot())
        gaps2, lost2, dups2, back2 = check_seq(after)
        bad_after = [f for f in link.snapshot() if not f[1]]
        echo_any = [f for f in link.snapshot() if f[1] and f[2] == g1.T_HELLO]
        link.send(g1.build_frame(g1.T_HELLO, b""))
        alive = link.wait_for(lambda f: f[1] and f[2] == g1.T_STATIC and
                             f[0] > time.monotonic() - 3.0, 3.0)
        results.append(("C6 hostile RX: stream intact, app alive, no echo",
                        gaps2 == 0 and back2 == 0 and not bad_after and
                        not echo_any and alive is not None,
                        f"gaps {gaps2}, lost {lost2}, dups {dups2}, device_crc_err "
                        f"{len(bad_after)}, echoes {len(echo_any)}, still_answers_HELLO "
                        f"{alive is not None}"))
        evidence["hostile"] = {"gaps": gaps2, "lost": lost2, "dups": dups2,
                               "bad_rx": len(bad_after), "echoes": len(echo_any),
                               "base_seq": base_seq}

        # ---- M5b: UI behaviour measured over the same wire (C1..C7 above unchanged) ----
        def ping_now():
            for f in reversed(link.snapshot()):
                if f[1] and f[2] == g1.T_PING and len(f[3]) == 4:
                    return list(f[3])
            return None

        def style_of(q):
            return (q[1] >> PING_STYLE_SHIFT) & PING_STYLE_MASK

        # C8: UP/DOWN walk the three styles and wrap at BOTH ends. Six presses must land
        # back on the style they started from; an off-by-one in the wrap becomes a wrong
        # sequence here instead of something someone has to squint at.
        p = ping_now()
        start_style = style_of(p) if p else None
        observed = []
        for key in ("down", "down", "down", "up", "up", "up"):
            before = ping_now()
            tap(cli_port, key)
            after, end = None, time.monotonic() + 4.0
            while time.monotonic() < end:
                after = ping_now()
                if after and style_of(after) != style_of(before):
                    break
                time.sleep(0.1)
            observed.append(style_of(after) if after else None)
        want = [((start_style + d - 1) % 3) + 1 for d in (1, 2, 3, -1, -2, -3)] if start_style else []
        results.append(("C8 UP/DOWN cycle styles 1..3 and wrap at both ends",
                        bool(start_style in (1, 2, 3)) and observed == want and
                        len(observed) == 6 and observed[2] == observed[5] == start_style,
                        f"start {start_style}, observed {observed}, expected {want}"))
        evidence["style_cycle"] = {"start": start_style, "observed": observed, "want": want}

        # C9: nothing valid has ever arrived, so the dashboard must be showing '--' for all
        # four system metrics AND must say so on the wire. The only TELEM here is the app's
        # own placeholder signature, which is liveness, never a measurement.
        base_n = len(link.snapshot())
        time.sleep(3)
        pings = [f[3] for f in link.snapshot()[base_n:]
                 if f[1] and f[2] == g1.T_PING and len(f[3]) == 4]
        flagged = [q for q in pings if q[1] & PING_NO_DATA]
        results.append(("C9 no inbound TELEM -> unavailable bit set in every PING",
                        len(pings) >= 2 and len(flagged) == len(pings),
                        f"{len(flagged)}/{len(pings)} PING flagged, "
                        f"flags={[hex(q[1]) for q in pings[:6]]}"))
        evidence["no_data_pings"] = [hex(q[1]) for q in pings[:12]]

        # C10: one tap = one consumed action. PING[2] counts ACTIONS, not raw events, so
        # press+release (+ the Short a real button synthesises) must move it by exactly 1,
        # and a held key (press, Long, release) must still move it by exactly 1.
        seq = []
        for key in ("ok", "left"):
            before = ping_now()
            tap(cli_port, key)
            after, end = None, time.monotonic() + 4.0
            while time.monotonic() < end:
                after = ping_now()
                if after and before and after[2] != before[2]:
                    break
                time.sleep(0.1)
            seq.append((key, (after[2] - before[2]) & 0xFF if after and before else None))
        before = ping_now()
        cli("input send up press", cli_port)
        time.sleep(1.2)  # long enough for the input service to synthesise a Long
        cli("input send up long", cli_port)
        cli("input send up release", cli_port)
        after, end = None, time.monotonic() + 4.0
        while time.monotonic() < end:
            after = ping_now()
            if after and before and after[2] != before[2]:
                break
            time.sleep(0.1)
        hold = (after[2] - before[2]) & 0xFF if after and before else None
        results.append(("C10 one tap consumes exactly one action (PING[2])",
                        all(d == 1 for _, d in seq) and hold == 1,
                        f"single taps {seq}, press+long+release delta {hold}"))
        evidence["action_deltas"] = {"taps": seq, "press_long_release": hold}

        # C7 BACK exits: monitor interface goes away, CLI survives, no reboot
        link.close()
        tap(cli_port, "back")
        gone, waited = False, 0
        while waited < 8:
            time.sleep(1)
            waited += 1
            gone = mon_port not in port_names()
            if gone:
                break
        cli_after = "Uptime:" in cli("uptime", cli_port)
        up_after = uptime_seconds(cli("uptime", cli_port))
        evidence["uptime_after"] = up_after
        evidence["ports_after_exit"] = port_names()
        no_reboot = (up_before is not None and up_after is not None and up_after >= up_before)
        results.append(("C7 BACK exits: monitor if gone, CLI ok, no reboot",
                        gone and cli_after and no_reboot,
                        f"monitor_gone={gone} after {waited}s, cli_ok={cli_after}, "
                        f"uptime {up_before}->{up_after}"))
    finally:
        link.close()

    report(results, evidence, args.json_out)
    return 0 if all(r[1] for r in results) else 1


def report(results, evidence, json_out):
    log("")
    width = max(len(r[0]) for r in results)
    for name, ok, detail in results:
        log(f"  {'PASS' if ok else 'FAIL'}  {name.ljust(width)}  {detail}")
    passed = sum(1 for r in results if r[1])
    log(f"\nM5 GATE: {passed}/{len(results)} checks passed")
    out = REPO / json_out
    out.write_text(json.dumps(
        {"checks": [{"name": n, "ok": o, "detail": d} for n, o, d in results],
         "passed": passed, "total": len(results), "evidence": evidence}, indent=2),
        encoding="utf-8")
    log(f"evidence written: {out}")


if __name__ == "__main__":
    sys.exit(main())
