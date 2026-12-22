# avowatt

A Linux profiler that finds which processes use the most CPU, memory, disk and energy, recommends
ways to save resources, and **measures whether its own advice is right**.

> **When a profiler tells you which process to stop, is it right?** Energy tools split the CPU's
> measured energy among processes by CPU time and tell you to stop the biggest one. avowatt can
> test that advice: it pauses the process in a randomized pattern and measures what package power
> actually does.

## What it does

| | |
|---|---|
| `avowatt` | Live view: processes, CPU package power, where the energy went, recommendations |
| `avowatt top` | One-off ranked table by CPU, memory, disk or energy; `--json` for scripts |
| `avowatt advise` | Recommendations, each with its evidence |
| `avowatt verify --pid N` | Switchback A/B test: what pausing N really saves, with a 95% interval |
| `avowatt lockin --pid N` | Faster lock-in prediction of the same saving |
| `avowatt lockin selftest` | Checks that the method works on this machine |
| `avowatt calibrate --idle` | Measures the idle power floor |
| `avowatt doctor` | What this machine and user can measure |

Principles:
- **Measured and estimated are kept apart.** The package total comes from the CPU's RAPL counter.
  Per-process energy is an estimate (energy above the idle floor, split by CPU time) and is labelled
  as one. All rows add up to the measured total, with a signed residual shown.
- **Missing is not zero.** Values avowatt can't read (other users' disk I/O, energy without root)
  are shown as missing.
- **Advice states its evidence**: measured saving, predicted saving, or only a CPU share.
- **Safe interventions.** Only your own processes, pinned with a pidfd, never avowatt's own
  terminal or the desktop, and a watchdog process resumes the target even if avowatt is killed.

## Install

Debian or Ubuntu, with a stable Rust toolchain:

```
packaging/build-deb.sh
sudo apt install ./target/avowatt_0.1.0_amd64.deb
```

Or `cargo build --release` and use `target/release/avowatt`. Linux 5.3 or later.

## Use

```
avowatt                          # live view (add sudo to see energy)
avowatt top --sort mem
sudo avowatt top --sort energy --json
avowatt advise
sudo avowatt lockin selftest     # about 2 minutes
sudo avowatt verify --pid 1234   # about 24 minutes by default
man avowatt
```

Energy needs root because RAPL counters are root-only on current kernels (CVE-2020-8694). Under
sudo, avowatt still only acts on your own processes.

## Results so far

From randomized pause experiments on one laptop (Intel i7-1165G7): stopping a process that uses
41% of a CPU saved 0.4 W, while one using 51% saved 6.5 W. The jump coincides with the core moving
from about 1.5 GHz to 3.5 GHz, which CPU-time attribution cannot see. Details, limits and raw data:
[docs/energy-methodology.md](docs/energy-methodology.md).

## Project layout

- `crates/avowatt-core`: UI-free library (sampling, accounting, advice, interventions, statistics)
- `crates/avowatt`: command-line tool and live view
- `experiments/m0`: feasibility experiments and their raw results
- `docs/architecture.md`: design and research plan; `docs/energy-methodology.md`: how the numbers work

## Development

```
make test      # unit and end-to-end tests
make lint      # rustfmt and clippy
make release   # .deb, tarballs and SHA256SUMS in target/dist
```

## Licence

MIT
