#!/usr/bin/env python3
"""Record a command running in a terminal as an asciicast v2 file.

    demo/record.py OUT.cast COLS ROWS -- COMMAND [ARGS...]

A tiny stand-in for `asciinema rec` with a fixed terminal size, so recordings come out the same
on every machine. Turn the result into a GIF with agg (github.com/asciinema/agg).
"""

import codecs
import fcntl
import json
import os
import pty
import struct
import sys
import termios
import time


def main():
    if len(sys.argv) < 6 or sys.argv[4] != "--":
        sys.exit(__doc__.strip())
    out, cols, rows, command = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[5:]
    pid, fd = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        os.environ.update(TERM="xterm-256color", COLORTERM="truecolor")
        os.execvp(command[0], command)

    decoder = codecs.getincrementaldecoder("utf-8")("replace")
    start = time.monotonic()
    with open(out, "w", encoding="utf-8") as cast:
        header = {
            "version": 2,
            "width": cols,
            "height": rows,
            "timestamp": int(time.time()),
            "env": {"TERM": "xterm-256color"},
        }
        cast.write(json.dumps(header) + "\n")
        while True:
            try:
                data = os.read(fd, 65536)
            except OSError:
                break
            if not data:
                break
            sys.stdout.buffer.write(data)
            sys.stdout.flush()
            text = decoder.decode(data)
            if text:
                event = [round(time.monotonic() - start, 6), "o", text]
                cast.write(json.dumps(event, ensure_ascii=False) + "\n")
    _, status = os.waitpid(pid, 0)
    owner = os.environ.get("PKEXEC_UID") or os.environ.get("SUDO_UID")
    if os.geteuid() == 0 and owner:
        os.chown(out, int(owner), -1)
    sys.exit(os.waitstatus_to_exitcode(status))


if __name__ == "__main__":
    main()
