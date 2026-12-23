# avowatt

avowatt is a Linux profiler that shows you which processes use the most CPU, memory, disk, and energy, suggests what to do about it, and then does something most profilers never do: it checks whether its own advice is right.

```
$ sudo avowatt verify --pid 102309
Change in CPU package power: saving +11.21 W (95% interval +11.10 to +11.31 W, n=6)
Pausing lowered package power.
```

## See it

![Package power as a glowing green body. Every time the job is paused a dark gap opens in it, and a pale band hangs across the gaps at the power it would have drawn on average. The band gets thinner as pairs are measured, next to the watts saved and the 95% interval](docs/demo.gif)

That's `demo/demo.sh`, recorded on my laptop and sped up 8 times. First, `avowatt verify` measures a fake render job that burns one core. The green body is the power of the whole CPU package. avowatt pauses the job in random blocks, and each pause cuts a gap into it. What is missing in the gap is what the job costs.

The pale band across the gaps is where power would have been without the pause, and it is as thick as the 95% interval. It starts as fog and sharpens as pairs come in. That works because it shares the scale with the power itself: mean paused power plus the saving is mean running power. When the interval no longer touches zero, the saving stops being a guess. Then comes the live view, where the advisor quotes that same number back as its evidence.

Each colour means one thing. Green is running, brown is paused, the dark green at the bottom is what's left when the job is paused (in the live view, the idle floor), and red is only for the power limit (PL1), because near the limit the rules change: pausing a job that has to finish anyway just makes it take longer. In the live view, thick glowing power is measured and the thin bars per process are estimates. The live view needs a terminal of about 124x34 for the large layout, and `verify` about 101x36. Smaller ones get a compact version.

## The question that started this

Open any energy tool and it tells you something like "Firefox used 31% of your energy." Here's a fun thing to sit with: no hardware in your laptop measures energy per process. Not one sensor. The CPU only knows how much energy the whole chip used. Every per-process number you have ever seen is a share someone calculated, usually by splitting the total in proportion to CPU time.

That's a reasonable guess. But it's a guess, and it quietly assumes that every second of CPU time costs the same. So I wanted to know: when a profiler tells you to stop the biggest process, how much do you actually save?

It turns out you can measure that directly. You don't ask the process how much it costs. You take it away for a moment and watch what the chip does.

## Building the intuition

Picture the power draw of your laptop as a wiggly line. It's never still. Wi-Fi wakes up, the compositor redraws the screen, a browser tab fires a timer. Now imagine you pause one process for a second and the line drops by 2 watts. Did the pause cause that drop, or did something else happen to go quiet at the same moment?

With one pause, you can't tell. With hundreds of pauses in a pattern nobody else in the system follows, you can. That's the idea behind avowatt's two measurement modes.

Switchback (`avowatt verify`) alternates blocks with and without the pause, in random order, and throws away the first seconds of each block while the chip settles. Compare the "with" and "without" blocks pair by pair, and the background noise averages out while the real effect stays.

Lock-in (`avowatt lockin`) borrows a trick from physics labs. A lock-in amplifier can pull out a signal far weaker than the noise around it, as long as you know the exact rhythm the signal follows. avowatt pauses the process in a pseudo-random rhythm of quarter-second slots (a 9-bit sequence that only repeats after 511 steps), then asks how much of the power line moves in step with that rhythm. Anything that doesn't move in step is, by construction, someone else's noise.

Both modes report a 95% confidence interval, and the self-test also runs a placebo: the same rhythm with no actual pausing. The placebo should find nothing, and its interval has to be narrow enough that finding nothing means something. A correct method still fails that check about one time in twenty, so if it fails, run it again before you worry.

## What I found on my own laptop

This is where it got fun. I ran a test program that is busy for a fixed share of every 10 milliseconds and measured what pausing it saved:

| CPU used | Core speed | Power saved by pausing it |
|---:|---:|---:|
| 31% | 1.4 GHz | 0.20 W |
| 41% | 1.5 GHz | 0.39 W |
| 51% | 3.5 GHz | 6.53 W |
| 71% | 4.3 GHz | 11.56 W |

Going from 41% to 51% CPU made the program about 17 times more expensive. Splitting by CPU time predicts 1.25 times.

The column that explains it is core speed. At 41% the chip stays in a calm, efficient gear. At 51% it decides the work matters and shifts up to 3.5 GHz. Running faster needs a higher voltage, and the power a chip burns grows with frequency times voltage squared, so a small step up in speed costs a big step up in watts.

To check that this really is the cause, I locked every core to one speed and ran it again:

| CPU used | Saved at 1.4 GHz | Saved at 3.0 GHz |
|---:|---:|---:|
| 41% | 0.03 W | 2.62 W |
| 51% | -0.06 W | 3.31 W |
| 71% | 0.00 W | 4.73 W |

At a fixed 3 GHz, this program's saving was proportional to its CPU time from 41% to 71%, about 6.5 W per full core, and the jump disappears. So splitting by CPU time worked for this loop at that one speed, and failed badly once the speed changed. (At 1.4 GHz the savings were too small to tell.) A process that nudges your CPU into a higher gear gets charged like any other, while it's responsible for far more of the bill.

This is one machine, one kind of test program, and one run per setting, so treat it as a strong hint rather than a law. The full method, the raw output, and the caveats are in [docs/energy-methodology.md](docs/energy-methodology.md).

### Most of the saving can disappear

The second surprise came from running two busy programs at once. I took one busy loop and measured what pausing it saves, first when it had the laptop to itself, then with a second busy loop running next to it. Three rounds, 60-second blocks:

| Round | Alone | Next to another busy loop |
|---|---:|---:|
| 1 | not used, see below | 1.25 W |
| 2 | 11.21 W | 1.83 W |
| 3 | 11.20 W | 1.26 W |

Same program, same pause, and about 87% of the saving is gone.

The reason is almost silly once you see it. My laptop holds the chip to 15 W when it's hot. One busy loop already draws 13.9 W all by itself. So when two loops run, the chip isn't drawing twice as much, it's drawing 15 W, because that's all it's allowed. Take one loop away and the other goes right back to needing nearly the whole budget. "Stop the top process" sounds like it should save half. It saves about a tenth.

(I didn't measure how fast the second loop ran, so "it used the freed power" is the likely story and not a proven one. The missing number in round 1 is there because a software build ran on the laptop during that measurement and spoiled it.)

The fast method, lock-in, gets the first case right: it predicted 11.4 W alone. Next to the other loop it read about 0.9 W too high in all three rounds. Its quarter-second rhythm is quicker than the chip's power management, so my guess is that it catches the dip before the power gets reused. That's why avowatt warns that lock-in predictions can be too optimistic, and refuses to save one taken at the power limit.

The script is `experiments/m1/corunner.sh` if you want to try it on yours. An earlier try, which compared a high and a low power limit instead, is in the report along with why its high-limit half didn't work.

## Fun facts I picked up along the way

- Your CPU keeps a running energy total in microjoules, and the counter wraps around. On my laptop it rolls over after about 262,000 joules, which is every few hours under load. avowatt handles the wrap, and it also notices when the machine was suspended, so a nap doesn't look like a 2,000-watt spike.
- Reading that counter needs root on modern kernels. In 2020, researchers showed that watching energy readings closely enough could leak cryptographic keys from other programs (the Platypus attack, CVE-2020-8694). Power is information.
- My laptop's power limit moves by itself. I set it to 28 W, and 8 seconds later, with the chip at 88 °C, it read 17 W. The likely culprit is thermald, the service that keeps laptops from cooking. So avowatt reads the limit all the way through a measurement instead of trusting one look.
- Under full load this laptop reaches 92 °C in about 10 seconds and throttles on heat before it ever reaches its power limit.
- A process can put almost any character in its name, including parentheses and terminal escape codes. That's why avowatt reads `/proc/<pid>/stat` from the last `)`, and why it cleans every name before printing it.
- Process IDs get reused. If you look up PID 4242 and the original exits before you pause it, you might pause a stranger. avowatt holds a pidfd, a handle to that exact process, so a pause can never land on the wrong one.
- If avowatt crashed while a process was paused, that process could stay frozen forever. So a tiny watchdog process waits next to it, and its only job is to resume the target the moment avowatt disappears, even after `kill -9`. There's a test that does exactly that. (Ctrl-Z was a sneakier version of the same bug: avowatt would be frozen, not dead, so the watchdog kept waiting. Now it ignores Ctrl-Z while it measures.)

## What it does

| Command | What you get |
|---|---|
| `avowatt` | A live view: processes, package power, where the energy went, and suggestions |
| `avowatt top` | A one-off table sorted by CPU, memory, disk, or energy (add `--json` for scripts) |
| `avowatt advise` | Suggestions, each with the evidence behind it |
| `avowatt verify --pid N` | What pausing process N really saves, with a confidence interval |
| `avowatt lockin --pid N` | A faster estimate of the same thing, plus a check that pausing really changed what the process was doing |
| `... --throttle 50` | Add to either of the two above to measure limiting the process to half a CPU instead of pausing it |
| `... --out run.json` | Add to either one to save every single reading, with the power limit and temperature it was taken at |
| `avowatt lockin selftest` | A two-minute check that the method works on your machine |
| `avowatt calibrate --idle` | Measures your machine's idle power, so per-process numbers mean something |
| `avowatt doctor` | What your machine and your user can measure |
| `avowatt record DIR` / `avowatt replay DIR` | Save a run to a folder, and get the `top` table back from it later |

A few rules avowatt follows everywhere:

- It keeps measured and estimated apart. The chip total is measured. Per-process energy is an estimate and is labelled as one. All the rows add up to the measured total, and whatever is left over is shown as a signed residual.
- Missing isn't zero. If avowatt can't read something, such as another user's disk activity, it shows the value as missing.
- Advice shows its evidence: a measured saving, a predicted one, or just a CPU share. It also names processes that wake up hundreds of times a second while barely using the CPU, and labels that a heuristic because nobody can measure what a wakeup costs.
- It only pauses your own processes, and never your shell, your terminal, or the desktop.

## Install

You need Linux 5.3 or later. On Debian or Ubuntu, download the `.deb` from the [releases page](https://github.com/brightyorcerf/avowatt/releases) and run:

```
sudo apt install ./avowatt_0.4.3_amd64.deb
```

To build it yourself, you need a stable Rust toolchain:

```
packaging/build-deb.sh
sudo apt install ./target/avowatt_0.4.3_amd64.deb
```

Or run `cargo build --release` and use `target/release/avowatt`.

## Try it

The quickest tour is the demo. It asks for sudo once, cleans up after itself, and keeps its results in a temporary directory:

```
cargo build --release && demo/demo.sh
```

Or one command at a time:

```
avowatt                          # live view (use sudo to see energy)
sudo avowatt calibrate --idle    # once, with the machine idle for a minute
sudo avowatt top --sort energy
avowatt advise
sudo avowatt lockin selftest
sudo avowatt verify --pid 1234   # about 24 minutes with the default settings
man avowatt
```

Under sudo, avowatt still only acts on the processes of the user who ran it.

If you'd rather not use sudo on a laptop only you use, the `.deb` has an opt-in helper: `sudo /usr/libexec/avowatt/setup-access` makes the energy counters readable by an `avowatt` group (log out and in afterwards), and `--remove` undoes it. It's off by default because the same fast readings are what the Platypus attack (CVE-2020-8694) used, so don't enable it on a machine shared with people you don't trust.

## How it's built

- `crates/avowatt-core` is a library with no UI: sampling, energy accounting, advice, the pause machinery, and the statistics.
- `crates/avowatt` is the command-line tool and the live view.
- `experiments` holds the experiment scripts and their output.
- `docs/architecture.md` is the design and the research plan. `docs/energy-methodology.md` explains how the numbers are made.

To work on it:

```
make test      # unit and end-to-end tests
make lint      # rustfmt and clippy
make release   # .deb, tarball, a software bill of materials, and SHA256SUMS in target/dist
```

Releases are built by GitHub Actions from a version tag, and every file is signed with a keyless Sigstore attestation that ties it to that build. To check a download: `gh attestation verify avowatt_0.4.3_amd64.deb --repo brightyorcerf/avowatt`.

The full write-up, with the method, the results and what I did not manage to test, is in [docs/report.md](docs/report.md).

## Where this is going

The next question is the one I find most interesting: when does stopping a process actually save energy, and when does something else just eat the savings? The runs above give one clear case, on one laptop, with one kind of program. Answering it properly means many kinds of programs and power limits, measuring how fast the other program runs, and comparing against the "kill the top CPU process" advice every other tool gives. That takes days of measurement, and the experiments are planned in [docs/architecture.md](docs/architecture.md).

## Glossary

The technical words used above, in plain language.

**Programs and Linux**

| Word | Meaning |
|---|---|
| Process | A program that is running. |
| PID | The number Linux gives a process. It is reused after the process exits. |
| pidfd | A handle to one exact process, so a reused PID cannot fool you. |
| `/proc` | A folder Linux generates on the fly with live information about every process. |
| CPU time | How long a process actually ran on the processor. |
| Core | One of the processor's workers. Several can run programs at once. |
| I/O | Input and output. Here it mostly means reading and writing the disk. |
| Signal | A short message to a process. `SIGSTOP` freezes it and `SIGCONT` lets it carry on. |
| `kill -9` | Ends a process immediately, with no chance to clean up. |
| Ctrl-Z | Freezes the program running in your terminal. |
| cgroup | A Linux box of processes with shared resource limits. |
| `cpu.max` | The cgroup setting that caps how much CPU the box may use. |
| Wakeup | A sleeping program being woken to do something, which also wakes the processor. |
| Compositor | The desktop program that draws your windows on screen. |
| `sudo`, root | Running a command as the administrator. |

**Power and energy**

| Word | Meaning |
|---|---|
| Joule | A unit of energy. A microjoule is a millionth of one. |
| Watt | How fast energy is used: one joule per second. |
| CPU package | The processor chip as a whole: its cores and the parts around them. |
| RAPL | The energy meter built into the processor. It does not measure individual programs. |
| GHz | How fast a core is running, in billions of clock ticks per second. |
| Power limit (PL1) | The long-term power level the processor tries to stay under. |
| Throttling | Slowing something down on purpose. The chip does it when too hot or at its limit. |
| thermald | A Linux service that lowers limits to keep a laptop from overheating. |
| Idle floor | The power the chip uses when there is little to do. |
| Attribution | Splitting a measured total among processes, usually by CPU time. It is an estimate. |
| Residual | What is left of the measured total after the split. |

**Measuring and statistics**

| Word | Meaning |
|---|---|
| Switchback | Alternating between doing something and not doing it, then comparing. |
| Lock-in | Pausing in a known rhythm and looking for that rhythm in the power readings. |
| Pseudo-random sequence | A pattern that looks random but can be reproduced exactly. |
| 95% confidence interval | A range for the answer. The method aims to contain the true value 95 times in 100. |
| Placebo | A run that only pretends to pause, so it should find no saving. |
| Co-runner | A second program running alongside the one being measured. |
| Heuristic | A rule of thumb that is useful but not proven for every case. |

**Security and building**

| Word | Meaning |
|---|---|
| Platypus (CVE-2020-8694) | An attack that used energy readings to learn secrets. A CVE is the public ID of a security flaw. |
| Rust | The programming language avowatt is written in. |
| Crate | A Rust package. |
| Cargo | Rust's build tool. |
| `rustfmt`, `clippy` | Rust's code formatter and code checker. |
| JSON | A text format for data that other programs can read. |
| `.deb` | An installer package for Debian and Ubuntu. |
| `man` page | The built-in manual for a Linux command. |
| GitHub Actions | A GitHub service that builds and tests the code automatically. |
| `SHA256SUMS` | Fingerprints of the release files, to check they were not changed. |
| Software bill of materials | A list of the outside code that went into a release. |
| Sigstore attestation | A signed record of which build produced a file. |

## License

MIT
