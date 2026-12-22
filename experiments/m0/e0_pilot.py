#!/usr/bin/env python3
"""E0 pilot: can randomized SIGSTOP/SIGCONT of one busy process be recovered from package energy?

Run as root (energy_uj is root-only):  sudo python3 e0_pilot.py --seconds 60 --slot-ms 250
Reports rho = mean package power when the target is stopped minus when it runs, with a block-bootstrap CI,
plus a placebo run (same codes, target never stopped) that should show rho ~ 0.
"""
import argparse
import os
import random
import signal
import statistics
import subprocess
import sys
import time

PKG = "/sys/class/powercap/intel-rapl:0"


def read_uj():
    with open(f"{PKG}/energy_uj") as f:
        return int(f.read())


def max_range():
    with open(f"{PKG}/max_energy_range_uj") as f:
        return int(f.read())


def busy_child(cpu, kind):
    code = {
        "scalar": "x=1\nwhile True:\n    x=(x*1103515245+12345)&0xFFFFFFFF",
    }[kind]
    p = subprocess.Popen([sys.executable, "-c", code])
    os.sched_setaffinity(p.pid, {cpu})
    return p


def run(seconds, slot_s, apply_action, seed, target_cpu, sampler_cpu, tick_s=0.01, on_slot=None):
    rng = random.Random(seed)
    n_slots = int(seconds / slot_s)
    codes = [rng.randint(0, 1) for _ in range(n_slots)]  # 1 = stopped
    child = busy_child(target_cpu, "scalar")
    os.sched_setaffinity(0, {sampler_cpu})
    wrap = max_range()
    time.sleep(2.0)  # let frequency and temperature settle
    powers = []
    try:
        for c in codes:
            if apply_action:
                os.kill(child.pid, signal.SIGSTOP if c else signal.SIGCONT)
            e0, t0 = read_uj(), time.monotonic()
            end = t0 + slot_s
            while time.monotonic() < end:
                time.sleep(tick_s)
            e1, t1 = read_uj(), time.monotonic()
            de = (e1 - e0) % wrap
            powers.append(de / 1e6 / (t1 - t0))
            if on_slot:
                on_slot(apply_action and c == 1)
    finally:
        try:
            os.kill(child.pid, signal.SIGCONT)
        except ProcessLookupError:
            pass
        child.kill()
        child.wait()
    return codes, powers


def effect(codes, powers, skip=1):
    # drop the first slot after every code change to avoid transition smear
    on, off = [], []
    for i in range(skip, len(codes)):
        if codes[i] == codes[i - 1] and i - 1 >= skip:
            (on if codes[i] else off).append(powers[i])
    if not on or not off:
        return float("nan")
    return statistics.fmean(off) - statistics.fmean(on)  # watts saved by stopping


def block_bootstrap(codes, powers, blocks=8, reps=2000, seed=1):
    rng = random.Random(seed)
    n = len(codes)
    size = max(1, n // blocks)
    idx_blocks = [list(range(i, min(i + size, n))) for i in range(0, n, size)]
    stats = []
    for _ in range(reps):
        pick = [i for b in (rng.choice(idx_blocks) for _ in idx_blocks) for i in b]
        c = [codes[i] for i in pick]
        p = [powers[i] for i in pick]
        v = effect(c, p, skip=0)
        if v == v:
            stats.append(v)
    stats.sort()
    return stats[int(0.025 * len(stats))], stats[int(0.975 * len(stats))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seconds", type=float, default=60)
    ap.add_argument("--slot-ms", type=float, default=250)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--target-cpu", type=int, default=2)
    ap.add_argument("--sampler-cpu", type=int, default=0)
    a = ap.parse_args()
    if os.geteuid() != 0:
        sys.exit("energy_uj is root-only: run with sudo")
    slot = a.slot_ms / 1000
    out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "e0_result.txt")

    def report(line):
        print(line, flush=True)
        with open(out, "a") as f:
            f.write(line + "\n")

    report(f"# {time.strftime('%F %T')} seconds={a.seconds} slot_ms={a.slot_ms} seed={a.seed}")
    for label, act in (("REAL   ", True), ("PLACEBO", False)):
        codes, powers = run(a.seconds, slot, act, a.seed, a.target_cpu, a.sampler_cpu)
        rho = effect(codes, powers)
        lo, hi = block_bootstrap(codes, powers)
        base = statistics.fmean(powers)
        half = (hi - lo) / 2
        pct = f"{100 * half / abs(rho):.0f}% of |rho|" if rho else "n/a"
        report(f"{label} mean_power={base:6.2f} W  rho={rho:+.3f} W  "
               f"95% CI [{lo:+.3f}, {hi:+.3f}]  half-width={half:.3f} W ({pct})")


if __name__ == "__main__":
    main()
