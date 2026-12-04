#!/usr/bin/env python3
"""
Talk to the Flipper CLI over its serial interface (interface 0 by default).

Used to (a) prove the CLI interface stays a working shell while our app owns
interface 1 (gate check V2), and (b) record the firmware version (device_info).

Observed behaviour: the Flipper pushes its ASCII banner as soon as DTR is
asserted, so a port can be classified without sending a single byte.

  python tools/flipper_cli.py --probe
  python tools/flipper_cli.py "device_info"
  python tools/flipper_cli.py "help"
"""

import argparse
import re
import sys
import time

from serial.tools.list_ports import comports

VID, PID = 0x0483, 0x5740


def flipper_ports():
    return [c for c in comports() if c.vid == VID and c.pid == PID]


def open_cli(device, attempts=24):
    import serial

    last = None
    for _ in range(attempts):
        try:
            ser = serial.Serial(device, 9600, timeout=0.2)
            ser.dtr = True
            ser.rts = True
            time.sleep(0.5)          # banner is pushed on DTR assert
            return ser
        except Exception as exc:      # Windows can hold the handle briefly
            last = exc
            time.sleep(0.5)
    raise last


ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def sanitize(raw):
    """Strip ANSI colours and normalise CR so captured output stays readable."""
    text = ANSI.sub("", raw.decode("utf-8", "replace")).replace("\r\n", "\n").replace("\r", "\n")
    lines = [ln.rstrip() for ln in text.split("\n")]
    return "\n".join(ln for ln in lines if ln.strip())


def drain(ser, seconds):
    buf = b""
    end = time.time() + seconds
    while time.time() < end:
        chunk = ser.read(256)
        if chunk:
            buf += chunk
    return buf


def classify(device):
    """Return (kind, banner_head) without writing anything to the port."""
    ser = open_cli(device)
    try:
        head = drain(ser, 1.2)
    finally:
        ser.close()
    text = head.decode("utf-8", "replace")
    if "Flipper Zero Command Line Interface" in text or ">" in text:
        return "cli", head
    if head:
        return "speaks-but-not-cli", head
    return "silent", head


def run_command(device, command, timeout=5.0):
    ser = open_cli(device)
    try:
        drain(ser, 1.0)                       # eat the banner
        ser.write((command.strip() + "\r\n").encode())
        out = b""
        end = time.time() + timeout
        while time.time() < end:
            chunk = ser.read(256)
            if chunk:
                out += chunk
                if out.rstrip().endswith(b">"):
                    break
        return sanitize(out)
    finally:
        try:
            ser.close()
        except Exception:
            pass


def main():
    ap = argparse.ArgumentParser(description="Flipper CLI over USB serial")
    ap.add_argument("command", nargs="?", default="", help="CLI command to run")
    ap.add_argument("--port", help="force a COM port")
    ap.add_argument("--probe", action="store_true", help="classify every Flipper port")
    ap.add_argument(
        "--timeout",
        type=float,
        default=5.0,
        help="read window in seconds; use ~2 for streaming commands like 'top'",
    )
    args = ap.parse_args()

    ports = flipper_ports()
    if not ports:
        print("no Flipper serial port found (VID_0483&PID_5740)")
        return 2
    for p in ports:
        print(f"candidate {p.device} sn={p.serial_number} desc={p.description!r}")

    if args.probe:
        for p in ports:
            try:
                kind, head = classify(p.device)
                print(f"  {p.device}: {kind} ({len(head)}B head={head[:80]!r})")
            except Exception as exc:
                print(f"  {p.device}: cannot open ({exc})")
        return 0

    target = args.port or ports[0].device
    print(f"--- {target}: {args.command!r}")
    try:
        print(run_command(target, args.command))
    except Exception as exc:
        # USB re-enumeration (e.g. right after an app starts) closes the port mid-read
        print(f"(port closed during command: {exc})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
