#!/usr/bin/env bash
# avowatt in three acts: watch a job's power, measure what pausing it saves, get advice that
# cites the measurement. Needs a CPU with RAPL (most Intel and AMD) and sudo.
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

amber=$'\e[38;2;251;191;36m'
dim=$'\e[2m'
off=$'\e[0m'

act() {
    printf '\n%s%s%s  %s\n' "$amber" "$1" "$off" "$2"
    shift 2
    for line in "$@"; do
        printf '   %s%s%s\n' "$dim" "$line" "$off"
    done
    if $auto; then
        sleep 3
    else
        read -rp "   press enter " _
    fi
}

# Started directly, not through a function: a function would run in a subshell, and $! would be
# the subshell's pid instead of the busy loop's.
"${as_user[@]}" "$work/render-job" __spin &
job=$!

act "act 1" "a job you can see in watts" \
    "render-job is a busy loop on one core (pid $job). Every 8 s this script pauses or" \
    "resumes it, so the power trace turns into a square wave: that is its cost, live." \
    "The view closes after ${watch} s, or press q."
# One long-lived process, so the heartbeat doesn't start new ones for the advisor to notice.
python3 -I -c '
import os, signal, sys, time
pid = int(sys.argv[1])
while True:
    time.sleep(8)
    os.kill(pid, signal.SIGSTOP)
    time.sleep(8)
    os.kill(pid, signal.SIGCONT)
' "$job" 2> /dev/null &
beat=$!
as_root "$bin" live --seconds "$watch"
kill "$beat" 2> /dev/null || true
beat=""
kill -CONT "$job"

act "act 2" "measure it, don't guess" \
    "avowatt pauses render-job in $pairs random pairs of ${block} s blocks and compares package" \
    "power with and without it. Each dot is one pair; the bracket is the 95% interval." \
    "When the bracket clears zero, the saving is real."
as_root "$bin" verify --pid "$job" --pairs "$pairs" --block "$block" --discard "$discard"

act "act 3" "advice that cites its evidence" \
    "Now the advisor knows what pausing render-job saves on this machine, and says so."
as_root "$bin" advise --seconds 8

printf '\n%sdone. render-job stopped, temporary files removed.%s\n' "$dim" "$off"
