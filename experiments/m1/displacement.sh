#!/bin/sh
# Does lock-in predict what switchback measures, with and without a binding power limit?
# Root, about 12 minutes:  sudo experiments/m1/displacement.sh target/release/avowatt
#
# Two busy loops run as the invoking user: the target, and a co-runner that is never touched.
# The long-term power limit (PL1) is set to 28 W (headroom), then 10 W (binding). In each
# setting avowatt pauses the target, first with lockin (60 s), then with verify (6 pairs of 20 s).
# If the co-runner takes up the power the paused target frees, the saving shrinks when the limit
# binds. A guard process restores the original limit however this script ends.
set -u
bin=$(realpath "${1:?usage: sudo $0 /path/to/avowatt}")
uid=${SUDO_UID:-${PKEXEC_UID:?run with sudo}}
gid=$(id -g "$uid")
limit=/sys/class/powercap/intel-rapl-mmio:0/constraint_0_power_limit_uw
out=$(dirname "$(realpath "$0")")/displacement_result.txt
work=$(mktemp -d)
chmod 755 "$work"
mkdir "$work/state"
chown "$uid" "$work/state"
original=$(cat "$limit")

# The guard reads a pipe that only this script holds open, then restores the limit.
mkfifo "$work/guard"
setsid sh -c 'cat "$1" > /dev/null; echo "$2" > "$3"' sh "$work/guard" "$original" "$limit" &
exec 3> "$work/guard"

pids=""
cleanup() {
    [ -n "$pids" ] && kill $pids 2> /dev/null
    exec 3>&-
    sleep 1
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP

# Started directly, not through a function or subshell, so $! is the loop itself.
setpriv --reuid="$uid" --regid="$gid" --init-groups "$bin" __spin < /dev/null > /dev/null 2>&1 &
target=$!
pids="$target"
setpriv --reuid="$uid" --regid="$gid" --init-groups "$bin" __spin < /dev/null > /dev/null 2>&1 &
pids="$pids $!"

log() { echo "$*" | tee -a "$out"; }
measure() {
    SUDO_UID=$uid AVOWATT_STATE_DIR=$work/state NO_COLOR=1 "$bin" "$@" --pid "$target" --seed 7 2>&1 |
        tr '\r' '\n' | grep -av -e '[0-9]/[0-9]*$' -e '^[[:space:]]*$' | tee -a "$out"
}

log "# $(date '+%F %T') kernel $(uname -r), on mains: $(cat /sys/class/power_supply/AC*/online 2>/dev/null || echo unknown), original PL1 $((original / 1000000)) W"
log "# busiest other processes: $(ps -eo pcpu=,comm= --sort=-pcpu | grep -v avowatt | head -3 | awk '{printf "%s %s%%; ", $2, $1}')"
for watts in 28 10; do
    echo $((watts * 1000000)) > "$limit"
    log "## PL1 $watts W"
    sleep 15
    measure lockin --seconds 60
    measure verify --pairs 6 --block 20 --discard 5
done
log ""
chown "$uid" "$out"
