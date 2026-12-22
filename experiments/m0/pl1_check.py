#!/usr/bin/env python3
"""Can we make the package power limit bind? (root, ~65 s)

Lowers the long-term limit to 10 W, loads every CPU, and checks that power settles there.
A helper process restores the original limit as soon as this one ends, even if it is killed.
"""
import os
import statistics
import subprocess
import sys
import time

import e0_pilot as e

LIMIT = "/sys/class/powercap/intel-rapl-mmio:0/constraint_0_power_limit_uw"
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "pl1_result.txt")


def read_limit():
    with open(LIMIT) as f:
        return int(f.read())


def report(line):
    print(line, flush=True)
    with open(OUT, "a") as f:
        f.write(line + "\n")


def check(target_w=10.0, seconds=60, step=5):
    original = read_limit()
    report(f"# {time.strftime('%F %T')} original limit {original / 1e6:.1f} W, target {target_w:.1f} W")
    # Reads until our end of the pipe closes, which happens however this process dies.
    guard = subprocess.Popen(
        ["sh", "-c", 'cat >/dev/null; echo "$1" > "$2"', "sh", str(original), LIMIT],
        stdin=subprocess.PIPE, start_new_session=True)
    load, watts, held = [], [], True
    wrap = e.max_range()
    try:
        with open(LIMIT, "w") as f:
            f.write(str(int(target_w * 1e6)))
        for _ in range(os.cpu_count()):
            load.append(subprocess.Popen(
                ["timeout", str(seconds + 10), sys.executable, "-c", "while True: pass"]))
        for i in range(seconds // step):
            e0, t0 = e.read_uj(), time.monotonic()
            time.sleep(step)
            watts.append((e.read_uj() - e0) % wrap / 1e6 / (time.monotonic() - t0))
            limit = read_limit()
            held = held and limit == int(target_w * 1e6)
            report(f"t={step * (i + 1):3d}s  {watts[-1]:6.2f} W  limit={limit / 1e6:.1f} W")
    finally:
        for p in load:
            p.terminate()
            p.wait()
        guard.stdin.close()
        guard.wait()
    settled = statistics.fmean(watts[-4:])
    binds = held and abs(settled - target_w) <= 0.05 * target_w
    report(f"settled={settled:.2f} W  limit held={held}  BINDS={binds}")
    report(f"limit restored={read_limit() == original}")


if __name__ == "__main__":
    if os.geteuid() != 0:
        sys.exit("needs root: run with sudo")
    check()
