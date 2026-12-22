# How avowatt gets its energy numbers

## What is measured

The CPU package counts its own energy use. Linux exposes the count through RAPL in
`/sys/class/powercap/intel-rapl:*/energy_uj`. avowatt reads it once a second.

It covers the CPU package only: not the screen, disk, Wi-Fi or charger losses. The second interface
(`intel-rapl-mmio`) is ignored for energy because it reports the same package again.

## What is estimated

No hardware reports energy per process. avowatt splits the measured total:

```
dynamic      = max(0, measured - baseline)
process      = dynamic * process CPU time / all CPU time
interrupts   = dynamic * interrupt CPU time / all CPU time
unattributed = dynamic * CPU time of processes we could not see / all CPU time
residual     = whatever is left, shown with its sign
```

All rows add up to the measured total by construction: "unattributed" fills any gap. The residual only
shows bookkeeping problems, such as clock ticks that don't match. It can't show that the split itself
is wrong.

- **Baseline** is the lowest power seen since avowatt started. The true idle floor can only be lower,
  so processes are charged too little rather than too much.
- **Unattributed** covers short-lived and hidden processes.
- An interval is discarded if the counter was reset, for example after suspend.

This split assumes that a second of CPU time costs the same energy for every process. That is a
convention, not a fact. The experiments below test it.

## Measuring what stopping a process saves

The scripts in `experiments/m0` stop and restart a process in a random pattern while reading the
energy counter. The difference between "stopped" and "running" periods is the power saved. A
placebo run uses the same pattern without stopping anything and should show no saving.

### First results (21 December 2026)

One pinned process, busy for part of every 10 ms, 40 seconds per row, on battery. Raw output is in
`experiments/m0/duty_sweep_result.txt`.

| CPU used | Core speed | Power saved by stopping it (95% interval) | Watts per CPU |
|---:|---:|---:|---:|
| 21% | 1354 MHz | -0.01 W (-0.24 to 0.23) | not measurable |
| 31% | 1387 MHz | 0.20 W (0.06 to 0.33) | 0.6 |
| 41% | 1474 MHz | 0.39 W (0.29 to 0.57) | 1.0 |
| 51% | 3548 MHz | 6.53 W (5.99 to 7.00) | 12.9 |
| 71% | 4272 MHz | 11.56 W (11.33 to 11.70) | 16.3 |
| 102% | 4168 MHz | 13.55 W (13.26 to 13.91) | 13.3 |
| 20%, placebo | 1416 MHz | -0.12 W (-0.45 to 0.18) | none expected |

Going from 41% to 51% of a CPU raised the saving about 17 times. Splitting by CPU time would
predict 1.25 times. The jump coincides with the core moving from about 1.5 GHz to 3.5 GHz.

### Frequency held fixed

The same targets with every core held at one speed (`experiments/m0/fixed_freq.py`, raw output in
`fixed_freq_result.txt`; on mains power, cluster stopped):

| CPU used | Saving at 1.4 GHz (95% interval) | Saving at 3.0 GHz (95% interval) | Watts per CPU at 3.0 GHz |
|---:|---:|---:|---:|
| 41% | 0.03 W (-0.05 to 0.09) | 2.62 W (2.58 to 2.65) | 6.5 |
| 51% | -0.06 W (-0.22 to 0.06) | 3.31 W (3.26 to 3.38) | 6.6 |
| 71% | 0.00 W (-0.06 to 0.05) | 4.73 W (4.69 to 4.76) | 6.7 |

At a fixed 3 GHz the saving is proportional to CPU time from 41% to 71%, so the jump is gone: it came
from the frequency change, not from the extra CPU time. Two consequences:

- **CPU-time attribution fails when the frequency changes.** It worked for this one loop at 3 GHz,
  which doesn't show that it works for other programs at a fixed speed. A process
  that pushes the CPU into a higher speed is charged the same per CPU-second as one that doesn't,
  although it causes far more power. This is the "ranking mismatch" mechanism of the design (§0.1).
- At 1.4 GHz this target's power was below what one minute of measurement can resolve. The sweep above
  did find 0.39 W at 41% and 1474 MHz. That run was on battery and this one on mains; the cause of the
  difference is not known.

This is one target type on one machine, one run per setting.

Other findings:

- Savings below roughly 0.2 W cannot be resolved in a one-minute run.
- Under full load this laptop overheats (92 C) before reaching its 19 W power limit.
- The power limit moves by itself: PL1 read 19 W on battery and 15 W a few minutes later on mains
  power, and it drops as the package heats up (thermald is the likely cause). avowatt therefore reads
  the limit again for every summary, and throughout every measurement.
- With the limit lowered to 10 W, power settles at 9.93 W, so power-limit experiments are possible.

## The tool on real hardware (21 December 2026)

Runs of the avowatt binary itself as root, on mains power, cluster stopped:

- `avowatt lockin selftest`: pausing a busy loop saved 11.85 W (95% interval 11.66 to 12.05); the
  placebo run gave 0.01 W (-0.09 to 0.11). Both checks pass. An earlier attempt failed because the
  test load was pinned to the hyperthread sibling of a core that another busy program was using;
  pausing half a core saved only 0.33 W. The self-test no longer pins, and warns about other load.
- `avowatt verify` on a busy `python3` loop, 6 pairs of 12 s blocks: saving 13.21 W (12.98 to
  13.43), consistent with the pilot's 13.3 W. `avowatt advise` then cited this measured saving.
- `avowatt top --json` with energy: without a calibrated idle floor, a process that runs for the whole window is mostly counted as
  baseline, which the output now explains.

## Limits

- One laptop (Intel i7-1165G7), synthetic Python loops, and one run per setting. These are
  feasibility results, not general conclusions.
- Later runs were on battery, and the first ones did not record the power source.
- The intervals on this page come from bootstrap methods that were later found to be too narrow, by a
  factor of roughly 1.2 to 1.5 (`docs/report.md` §4.5). The 31% row may therefore not differ from
  zero. Since 0.4.2 `verify` uses a Student-t interval and `lockin` uses batch means.
- An interval describes a single run. It does not cover differences between runs.
