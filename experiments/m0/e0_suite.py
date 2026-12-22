#!/usr/bin/env python3
"""E0 part 2 (root, ~12 min): weaker targets, longer slots, and whether the power limit binds.

sudo python3 e0_suite.py          everything
sudo python3 e0_suite.py --weak   only the light targets (~3 min)
"""
import os
import statistics
import subprocess
import sys
import time

import e0_pilot as e

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "e0_suite_result.txt")


def report(line):
    print(line, flush=True)
    with open(OUT, "a") as f:
        f.write(line + "\n")


def duty_child(duty):
    """A target that is busy for `duty` of every 10 ms, to imitate a lighter process."""
    def spawn(cpu, _kind):
        code = ("import time\n"
                "while True:\n"
                f"    end=time.monotonic()+{0.01 * duty}\n"
                "    while time.monotonic()<end: pass\n"
                f"    time.sleep({0.01 * (1 - duty)})\n")
        p = subprocess.Popen([sys.executable, "-c", code])
        os.sched_setaffinity(p.pid, {cpu})
        return p
    return spawn


def lockin(duty, slot_s, seconds, apply_action):
    e.busy_child = duty_child(duty)
    codes, powers = e.run(seconds, slot_s, apply_action, 42, 2, 0)
    rho = e.effect(codes, powers)
    lo, hi = e.block_bootstrap(codes, powers)
    pct = f"{100 * (hi - lo) / 2 / abs(rho):.0f}%" if apply_action and rho else "-"
    report(f"duty={duty:4.0%} slot={slot_s * 1000:.0f}ms {'REAL   ' if apply_action else 'PLACEBO'} "
           f"rho={rho:+.3f} W  CI [{lo:+.3f}, {hi:+.3f}]  half/rho={pct}  mean={statistics.fmean(powers):.2f} W")


def power_limit_check(seconds=120):
    report("# all-core load: package power every 10 s")
    load = [subprocess.Popen([sys.executable, "-c", "while True: pass"]) for _ in range(os.cpu_count())]
    wrap = e.max_range()
    try:
        for i in range(seconds // 10):
            e0, t0 = e.read_uj(), time.monotonic()
            time.sleep(10)
            watts = (e.read_uj() - e0) % wrap / 1e6 / (time.monotonic() - t0)
            report(f"t={10 * (i + 1):4d}s  {watts:6.2f} W")
    finally:
        for p in load:
            p.kill()
            p.wait()


def main():
    if os.geteuid() != 0:
        sys.exit("energy_uj is root-only: run with sudo")
    with open("/sys/class/power_supply/AC/online") as f:
        ac = f.read().strip()
    report(f"# {time.strftime('%F %T')} ac={ac} load={os.getloadavg()[0]:.2f} args={sys.argv[1:]}")
    if "--weak" in sys.argv:
        lockin(0.2, 0.25, 60, True)
        lockin(0.05, 0.25, 60, True)
        lockin(0.2, 0.25, 60, False)
        return
    for duty in (0.5, 0.2, 0.05):
        for slot in (0.25, 0.5):
            lockin(duty, slot, 60, True)
        lockin(duty, 0.25, 60, False)
    time.sleep(30)
    power_limit_check()


if __name__ == "__main__":
    main()
