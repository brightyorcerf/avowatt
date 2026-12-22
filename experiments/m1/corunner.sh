#!/bin/sh
# Does a second busy program eat the saving from pausing the first? (root, about 80 minutes)
#   sudo experiments/m1/corunner.sh target/release/avowatt [REPEATS] [BLOCK_S]
#
# displacement.sh tried to compare a high and a low power limit, but thermald lowers the limit
# itself once the chip passes about 88 C (28 W fell to 15 to 19 W within seconds, see
# displacement_trace.csv), so there was no real headroom. This changes one thing only: a target
# busy loop runs alone, or next to a co-runner busy loop that is never touched. The power limit
# is left to the firmware and thermald, and logged. In each setting avowatt pauses the target
# with lockin (60 s), then with verify (6 pairs of blocks). The order alternates between repeats.
# Package temperature, mean core clock and PL1 are logged every 2 s to corunner_trace.csv, and
# every slot and block is saved in corunner_raw/ (added after the run of 22 December 2026).
# Don't build or run anything heavy meanwhile. That spoiled repeat 1 "alone" of that run.
set -u
bin=$(realpath "${1:?usage: sudo $0 /path/to/avowatt [repeats] [block seconds]}")
repeats=${2:-3}
block=${3:-60}
discard=$((block / 6))
uid=${SUDO_UID:-${PKEXEC_UID:?run with sudo}}
gid=$(id -g "$uid")
limit=/sys/class/powercap/intel-rapl-mmio:0/constraint_0_power_limit_uw
here=$(dirname "$(realpath "$0")")
out=$here/corunner_result.txt
trace=$here/corunner_trace.csv
raw=$here/corunner_raw/$(date +%Y%m%d-%H%M%S)
mkdir -p "$raw"
work=$(mktemp -d)
chmod 755 "$work"
mkdir "$work/state"
chown "$uid" "$work/state"

pids=""
corunner=""
cleanup() {
    kill $pids $corunner 2> /dev/null
    sleep 1
    chown -R "$uid" "$out" "$trace" "$here/corunner_raw" 2> /dev/null
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP

# Started directly, not through a function or subshell, so $! is the loop itself.
setpriv --reuid="$uid" --regid="$gid" --init-groups "$bin" __spin < /dev/null > /dev/null 2>&1 &
target=$!
pids="$target"

temp=$(grep -l x86_pkg_temp /sys/class/thermal/thermal_zone*/type | head -n1)
temp=${temp%/type}/temp
echo "start" > "$work/phase"
[ -s "$trace" ] || echo "unix_time,phase,pkg_temp_c,mean_core_mhz,pl1_w" > "$trace"
(
    while [ -e "$work/phase" ]; do
        mhz=$(cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq | awk '{s += $1} END {printf "%.0f", s / NR / 1000}')
        echo "$(date +%s),$(cat "$work/phase" 2> /dev/null),$(($(cat "$temp") / 1000)),$mhz,$(($(cat "$limit") / 1000000))" >> "$trace"
        sleep 2
    done
) &
pids="$pids $!"

log() { echo "$*" | tee -a "$out"; }
measure() {
    SUDO_UID=$uid AVOWATT_STATE_DIR=$work/state NO_COLOR=1 "$bin" "$@" --pid "$target" --seed 7 2>&1 |
        tr '\r' '\n' | grep -av -e '[0-9]/[0-9]*$' -e '^[[:space:]]*$' | tee -a "$out"
}

log "# $(date '+%F %T') $("$bin" --version), kernel $(uname -r), on mains: $(cat /sys/class/power_supply/AC*/online 2> /dev/null || echo unknown), thermald $(systemctl is-active thermald 2> /dev/null), $repeats repeats, ${block} s blocks"
log "# busiest other processes: $(ps -eo pcpu=,comm= --sort=-pcpu | grep -v avowatt | head -3 | awk '{printf "%s %s%%; ", $2, $1}')"
rep=1
while [ "$rep" -le "$repeats" ]; do
    if [ $((rep % 2)) -eq 1 ]; then order="alone corunner"; else order="corunner alone"; fi
    for setting in $order; do
        if [ "$setting" = corunner ]; then
            setpriv --reuid="$uid" --regid="$gid" --init-groups "$bin" __spin < /dev/null > /dev/null 2>&1 &
            corunner=$!
        fi
        log "## repeat $rep, $setting"
        echo "settle-$rep-$setting" > "$work/phase"
        sleep 15
        echo "lockin-$rep-$setting" > "$work/phase"
        measure lockin --seconds 60 --out "$raw/$rep-$setting-lockin.json"
        echo "verify-$rep-$setting" > "$work/phase"
        measure verify --pairs 6 --block "$block" --discard "$discard" --out "$raw/$rep-$setting-verify.json"
        if [ -n "$corunner" ]; then
            kill "$corunner"
            corunner=""
        fi
    done
    rep=$((rep + 1))
done
log ""
