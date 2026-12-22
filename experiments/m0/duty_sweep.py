#!/usr/bin/env python3
"""Does the saving from stopping a process grow in step with its CPU use? (root, ~5 min)

Runs targets at several duty cycles in random order and records saving, CPU used and core speed.
CPU-share attribution assumes watts per unit of CPU is the same on every row.
"""
import os
import random
import statistics
import sys
import time

import e0_pilot as e
import e0_suite as suite

CPU = 2
SLOT_S = 0.25
FREQ = f"/sys/devices/system/cpu/cpu{CPU}/cpufreq/scaling_cur_freq"
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "duty_sweep_result.txt")


def report(line):
    print(line, flush=True)
    with open(OUT, "a") as f:
        f.write(line + "\n")


def cpu_ticks(pid):
    with open(f"/proc/{pid}/stat") as f:
        fields = f.read().rsplit(")", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def one(duty, seconds, apply_action):
    spawn = suite.duty_child(duty)
    seen = {"mhz": []}

    def tracked(cpu, kind):
        seen["child"] = spawn(cpu, kind)
        return seen["child"]

    def on_slot(stopped):
        pid = seen["child"].pid
        now = (cpu_ticks(pid), time.monotonic())
        seen.setdefault("first", now)
        seen["last"] = now
        if not stopped:
            with open(FREQ) as f:
                seen["mhz"].append(int(f.read()) / 1000)

    e.busy_child = tracked
    codes, powers = e.run(seconds, SLOT_S, apply_action, 42, CPU, 0, on_slot=on_slot)
    rho = e.effect(codes, powers)
    lo, hi = e.block_bootstrap(codes, powers)
    ticks = seen["last"][0] - seen["first"][0]
    running = sum(1 for c in codes[1:] if not (apply_action and c)) * SLOT_S
    used = ticks / os.sysconf("SC_CLK_TCK") / running
    report(f"{'REAL   ' if apply_action else 'PLACEBO'} duty={duty:4.0%} cpu_used={used:4.0%} "
           f"MHz={statistics.fmean(seen['mhz']):5.0f} saving={rho:+.3f} W CI [{lo:+.3f}, {hi:+.3f}] "
           f"W_per_cpu={rho / used:+.2f} spread={statistics.stdev(powers):.2f} W")


def main(seconds=40):
    plan = [(d, True) for d in (0.2, 0.3, 0.4, 0.5, 0.7, 1.0)] + [(0.2, False)]
    random.Random(7).shuffle(plan)
    with open("/sys/class/power_supply/AC/online") as f:
        ac = f.read().strip()
    report(f"# {time.strftime('%F %T')} ac={ac} load={os.getloadavg()[0]:.2f} seconds={seconds}")
    for duty, act in plan:
        one(duty, seconds, act)


if __name__ == "__main__":
    if os.geteuid() != 0:
        sys.exit("energy_uj is root-only: run with sudo")
    main()
