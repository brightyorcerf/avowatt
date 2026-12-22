#!/usr/bin/env bash
# Records demo/demo.sh (about 2.5 minutes) and turns it into docs/demo.gif.
# Needs agg: cargo install --git https://github.com/asciinema/agg
# Close other busy programs first: everything running shows up in the recording.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
if ! command -v agg > /dev/null; then
    echo "needs agg: cargo install --git https://github.com/asciinema/agg" >&2
    exit 1
fi
[ -x "$root/target/release/avowatt" ] || (cd "$root" && cargo build --release)

cast=$(mktemp --suffix .cast)
trap 'rm -f "$cast"' EXIT
# The recorder runs as root so the demo never stops at a password prompt mid-recording; the demo
# still runs its busy loop as you.
sudo env DEMO_WATCH=40 DEMO_PAIRS=5 DEMO_BLOCK=8 DEMO_DISCARD=2 \
    python3 -I "$root/demo/record.py" "$cast" 100 30 -- "$root/demo/demo.sh" --auto
agg --font-family "DejaVu Sans Mono,DejaVu Sans" --font-size 15 --idle-time-limit 2 \
    --speed 1.4 --last-frame-duration 6 --fps-cap 15 "$cast" "$root/docs/demo.gif"
echo "wrote docs/demo.gif"
