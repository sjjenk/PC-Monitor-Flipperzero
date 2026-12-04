#!/usr/bin/env python3
"""Raw wire check: what does the Flipper actually send on its serial interface?"""
import sys
import time

import serial

port = sys.argv[1] if len(sys.argv) > 1 else "COM3"
dtr = (len(sys.argv) <= 2) or (sys.argv[2] != "nodtr")

s = serial.Serial(port, 9600, timeout=0.3)
print(f"opened {port}, dtr={s.dtr} rts={s.rts}")
s.dtr = bool(dtr)
s.rts = bool(dtr)
time.sleep(0.4)
print("after open      :", repr(s.read(512)))

s.write(b"\r\n")
end = time.time() + 2.0
buf = b""
while time.time() < end:
    buf += s.read(128)
print("after CRLF      :", repr(buf[:300]))

s.write(b"help\r\n")
end = time.time() + 2.5
buf = b""
while time.time() < end:
    buf += s.read(128)
print("after 'help'    :", repr(buf[:700]))

s.write(b"info\r\n")
end = time.time() + 2.5
buf = b""
while time.time() < end:
    buf += s.read(128)
print("after 'info'    :", repr(buf[:700]))
s.close()
