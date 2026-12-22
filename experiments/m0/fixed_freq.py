#!/usr/bin/env python3
"""Does the jump in saving between 40% and 50% CPU use vanish at a fixed core speed? (root, ~4 min)

Repeats part of duty_sweep.py with every core held at one speed, first low, then high.
A helper process restores the original speed range when this one ends, even if it is killed.
"""
import glob
import os
import subprocess
import sys
import time

import duty_sweep as sweep

POLICIES = "/sys/devices/system/cpu/cpu[0-9]*/cpufreq"
sweep.OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixed_freq_result.txt")
RESTORE = 'cat >/dev/null; while [ $# -gt 0 ]; do echo "$2" > "$1"; shift 2; done'


def read(path):
    with open(path) as f:
        return f.read().strip()


def write(path, value):
    with open(path, "w") as f:
        f.write(str(value))


def hold(policies, khz):
    for p in policies:
        write(f"{p}/scaling_min_freq", read(f"{p}/cpuinfo_min_freq"))
        write(f"{p}/scaling_max_freq", khz)
        write(f"{p}/scaling_min_freq", khz)


def main(seconds=40, speeds=(1_400_000, 3_000_000), duties=(0.4, 0.7, 0.5)):
    policies = sorted(glob.glob(POLICIES))
    # Maximum first, so the original minimum is always accepted afterwards.
    original = [(f"{p}/scaling_{k}_freq", read(f"{p}/scaling_{k}_freq"))
                for p in policies for k in ("max", "min")]
    guard = subprocess.Popen(["sh", "-c", RESTORE, "sh", *[x for pair in original for x in pair]],
                             stdin=subprocess.PIPE, start_new_session=True)
    try:
        sweep.report(f"# {time.strftime('%F %T')} seconds={seconds}")
        for khz in speeds:
            hold(policies, khz)
            sweep.report(f"# all cores held at {khz // 1000} MHz")
            for duty in duties:
                sweep.one(duty, seconds, True)
    finally:
        guard.stdin.close()
        guard.wait()
        sweep.report(f"# speed range restored={all(read(p) == v for p, v in original)}")


if __name__ == "__main__":
    if os.geteuid() != 0:
        sys.exit("needs root: run with sudo")
    main()
