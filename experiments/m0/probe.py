#!/usr/bin/env python3
"""M0 day-1 probe: what can this machine measure and control? Read-only."""
import glob
import os
import re
import subprocess
import sys


def read(path):
    try:
        with open(path) as f:
            return f.read().strip()
    except OSError as e:
        return f"<{e.strerror}>"


def readable(path):
    return os.access(path, os.R_OK)


def section(title):
    print(f"\n== {title} ==")


def cpu_info():
    section("CPU")
    info = read("/proc/cpuinfo")
    model = re.search(r"model name\s*:\s*(.+)", info)
    flags = re.search(r"flags\s*:\s*(.+)", info)
    flagset = set(flags.group(1).split()) if flags else set()
    print("model:", model.group(1) if model else "?")
    print("kernel:", os.uname().release)
    print("logical cpus:", os.cpu_count())
    for f in ("avx2", "avx512f", "hypervisor"):
        print(f"flag {f}:", f in flagset)


def smt_map():
    section("SMT sibling map (for disjoint-core pinning)")
    seen = set()
    for p in sorted(glob.glob("/sys/devices/system/cpu/cpu[0-9]*/topology/thread_siblings_list")):
        sib = read(p)
        if sib not in seen:
            seen.add(sib)
            print("physical core:", sib)


def powercap():
    section("powercap domains and limits")
    for iface in ("intel-rapl", "intel-rapl-mmio"):
        base = f"/sys/class/powercap/{iface}"
        if not os.path.isdir(base):
            print(f"{iface}: absent")
            continue
        print(f"{iface}: present, enabled={read(base + '/enabled')}")
        for zone in sorted(glob.glob(f"/sys/class/powercap/{iface}:*")):
            name = read(zone + "/name")
            energy = zone + "/energy_uj"
            print(f"  {os.path.basename(zone)} [{name}] energy_uj readable={readable(energy)}"
                  f" max_range={read(zone + '/max_energy_range_uj')}")
            for c in sorted(glob.glob(zone + "/constraint_*_name")):
                idx = re.search(r"constraint_(\d+)_name", c).group(1)
                cname = read(c)
                lim = read(f"{zone}/constraint_{idx}_power_limit_uw")
                win = read(f"{zone}/constraint_{idx}_time_window_us")
                writable = os.access(f"{zone}/constraint_{idx}_power_limit_uw", os.W_OK)
                try:
                    watts = f"{int(lim) / 1e6:.1f} W"
                except ValueError:
                    watts = lim
                print(f"    constraint {idx} {cname}: limit={watts} window={win}us writable={writable}")


def battery():
    section("power supply")
    for p in sorted(glob.glob("/sys/class/power_supply/*")):
        kind = read(p + "/type")
        extra = ""
        if kind == "Battery":
            extra = f" status={read(p + '/status')} power_now={read(p + '/power_now')} " \
                    f"current_now={read(p + '/current_now')} voltage_now={read(p + '/voltage_now')}"
        elif kind == "Mains":
            extra = f" online={read(p + '/online')}"
        print(f"{os.path.basename(p)}: {kind}{extra}")


def cgroups():
    section("cgroup v2 / cpu.max actuator")
    print("cgroup2 mounted:", "cgroup2" in read("/proc/mounts"))
    ctrl = read("/sys/fs/cgroup/cgroup.controllers")
    print("root controllers:", ctrl)
    me = read("/proc/self/cgroup")
    print("self cgroup:", me)
    m = re.search(r"0::(.*)", me)
    if m:
        path = "/sys/fs/cgroup" + m.group(1)
        print("own cgroup subtree_control:", read(path + "/cgroup.subtree_control"))
        print("own cgroup writable:", os.access(path, os.W_OK))


def misc():
    section("other")
    print("perf_event_paranoid:", read("/proc/sys/kernel/perf_event_paranoid"))
    print("hidepid:", "hidepid" in read("/proc/mounts"))
    print("CONFIG_SCHEDSTATS (schedstat file):", os.path.exists("/proc/self/schedstat"))
    print("intel_pstate status:", read("/sys/devices/system/cpu/intel_pstate/status"))
    print("no_turbo:", read("/sys/devices/system/cpu/intel_pstate/no_turbo"))
    print("platform_profile:", read("/sys/firmware/acpi/platform_profile"))
    for svc in ("thermald", "tlp", "power-profiles-daemon"):
        r = subprocess.run(["systemctl", "is-active", svc], capture_output=True, text=True)
        print(f"service {svc}:", r.stdout.strip() or r.stderr.strip())
    print("euid:", os.geteuid())


if __name__ == "__main__":
    for fn in (cpu_info, smt_map, powercap, battery, cgroups, misc):
        fn()
    sys.exit(0)
