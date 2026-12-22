#!/usr/bin/env bash
# avowatt in two acts: measure what pausing a job saves, then watch its power live next to advice
# that cites the measurement. Needs a CPU with RAPL (most Intel and AMD) and sudo.
# Best in a terminal of at least 132x38, where both acts use the large layout.
#
#   demo/demo.sh          press enter between acts
#   demo/demo.sh --auto   no waiting (for recordings)
#
# Results go to a temporary state directory, so the demo never touches /var/lib/avowatt.
set -euo pipefail

auto=false
[ "${1:-}" = "--auto" ] && auto=true
pairs=${DEMO_PAIRS:-6}
block=${DEMO_BLOCK:-10}
discard=${DEMO_DISCARD:-3}
watch=${DEMO_WATCH:-45}
# Mostly running: avowatt only gives advice about a job that averages over half a CPU.
run_s=10
pause_s=3

root=$(cd "$(dirname "$0")/.." && pwd)
if [ -n "${AVOWATT:-}" ]; then
    bin=$AVOWATT
elif [ -x "$root/target/release/avowatt" ]; then
    bin=$root/target/release/avowatt
elif command -v avowatt > /dev/null; then
    bin=$(command -v avowatt)
else
    echo "avowatt not found: run cargo build --release first" >&2
    exit 1
fi

work=$(mktemp -d)
chmod 755 "$work"
state=$work/state
mkdir "$state"
if [ -r /var/lib/avowatt/floor.json ]; then
    cp /var/lib/avowatt/floor.json "$state/"
fi
# The kernel names a process after the file it was started from, so a link gives the busy
# loop a name you can spot in the table.
ln -s "$bin" "$work/render-job"

if [ "$(id -u)" = 0 ]; then
    user=${SUDO_UID:-${PKEXEC_UID:-}}
    if [ -z "$user" ]; then
        echo "run this as a normal user (it asks for sudo itself)" >&2
        exit 1
    fi
    as_root() { env AVOWATT_STATE_DIR="$state" "$@"; }
    as_user=(setpriv --reuid="$user" --regid="$(id -g "$user")" --init-groups)
    chown "$user" "$state"
else
    sudo -v
    as_root() { sudo env AVOWATT_STATE_DIR="$state" "$@"; }
    as_user=()
fi

job=""
beat=""
cleanup() {
    [ -n "$beat" ] && kill "$beat" 2> /dev/null || true
    if [ -n "$job" ]; then
        kill -CONT "$job" 2> /dev/null || true
        kill "$job" 2> /dev/null || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

green=$'\e[38;2;174;214;82m'
dim=$'\e[2m'
off=$'\e[0m'

act() {
    # A recording goes straight to the pictures.
    if $auto; then
        clear
        return
    fi
    printf '\n%s%s%s  %s\n' "$green" "$1" "$off" "$2"
    shift 2
    for line in "$@"; do
        printf '   %s%s%s\n' "$dim" "$line" "$off"
    done
    read -rp "   press enter " _
}

# Started directly, not through a function: a function would run in a subshell, and $! would be
# the subshell's pid instead of the busy loop's.
"${as_user[@]}" "$work/render-job" __spin &
job=$!

act "act 1" "measure it, don't guess" \
    "render-job is a busy loop on one core (pid $job). avowatt pauses it in $pairs random pairs" \
    "of ${block} s blocks and compares package power with and without it. Each dot is one pair;" \
    "the bracket is the 95% interval. When it clears zero, the saving is real."
as_root "$bin" verify --pid "$job" --pairs "$pairs" --block "$block" --discard "$discard"
$auto && sleep 20

act "act 2" "watch it live" \
    "The script now pauses render-job for ${pause_s} s after every ${run_s} s, so its cost shows up as" \
    "gaps, and the advice quotes the saving you just measured." \
    "The view closes after ${watch} s, or press q."
# Start paused, so the lowest power seen is known before render-job is charged for anything.
# One long-lived process, so the heartbeat doesn't start new ones for the advisor to notice.
kill -STOP "$job"
python3 -I -c '
import os, signal, sys, time
pid, run, pause = map(int, sys.argv[1:])
time.sleep(2)
while True:
    os.kill(pid, signal.SIGCONT)
    time.sleep(run)
    os.kill(pid, signal.SIGSTOP)
    time.sleep(pause)
' "$job" "$run_s" "$pause_s" 2> /dev/null &
beat=$!
as_root "$bin" live --seconds "$watch"
kill "$beat" 2> /dev/null || true
beat=""
kill -CONT "$job"

printf '\n%sdone. render-job stopped, temporary files removed.%s\n' "$dim" "$off"
