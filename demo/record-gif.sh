#!/usr/bin/env bash
# Records demo/demo.sh (about 3 minutes, plus rendering) and turns it into docs/demo.gif.
# Needs agg: cargo install --git https://github.com/asciinema/agg
# Close other busy programs first, they add noise to the measurement.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
if ! command -v agg > /dev/null; then
    echo "needs agg: cargo install --git https://github.com/asciinema/agg" >&2
    exit 1
fi
(cd "$root" && cargo build --release)

cast=$(mktemp --suffix .cast)
trap 'rm -f "$cast"' EXIT
# The recorder runs as root so the demo never stops at a password prompt mid-recording; the demo
# still runs its busy loop as you.
# In its own process namespace, so the names of your other programs don't end up in the GIF.
sudo unshare --pid --fork --kill-child --mount-proc env DEMO_WATCH=58 DEMO_PAIRS=6 DEMO_BLOCK=8 DEMO_DISCARD=2 \
    python3 -I "$root/demo/record.py" "$cast" 132 38 -- "$root/demo/demo.sh" --auto
# End on the live view: drop everything from the moment it closes.
python3 -I - "$cast" << 'EOF'
import sys
lines = open(sys.argv[1], encoding="utf-8").read().splitlines(keepends=True)
end = next((i for i, l in enumerate(lines) if "[?1049l" in l), len(lines))
open(sys.argv[1], "w", encoding="utf-8").writelines(lines[:end])
EOF
# Real time is 8 times slower. The theme is avowatt's own background and text colour.
agg --font-family "DejaVu Sans Mono,DejaVu Sans" --font-size 14 --line-height 1.17 \
    --theme 090d09,dde5cd,090d09,ff5848,aed652,d99d62,5c8830,d99d62,aed652,dde5cd \
    --speed 8 --last-frame-duration 5 "$cast" "$root/docs/demo.gif"
echo "wrote docs/demo.gif"
