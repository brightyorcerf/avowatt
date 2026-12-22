# avowatt: finding which processes use the most CPU, memory, disk and energy, and testing the advice

Project report, December 2026. Code: https://github.com/brightyorcerf/avowatt

## 1. The task and what was built

The assignment was to build a Linux tool that identifies which processes consume the most CPU, memory, I/O and estimated energy, and recommends resource saving actions. The tool then had to be tested, packaged, documented and distributed. The professor suggested starting from `/proc` and RAPL.

avowatt does all of that, and adds one thing most such tools skip: it can check whether its own advice is right. When it says "stop this process to save power", it can pause that process in a controlled, randomized way and measure what the CPU actually does.

What exists today (version 0.2.0):

| Part | What it does |
|---|---|
| `avowatt` (live view) | A terminal view updated every second: a table of processes, package power as a trace against the power limit, a bar of where the energy went, and recommendations |
| `avowatt top`, `avowatt advise` | One-shot table and recommendations, with `--json` for scripts |
| `avowatt verify` | Measures what pausing one process really saves, with a 95% confidence interval |
| `avowatt lockin` | A faster estimate of the same thing, with a check that pausing really changed the process |
| `avowatt calibrate`, `avowatt doctor` | Measure the idle power floor, and report what this machine and user can measure |
| Packaging | A `.deb`, a binary tarball, SHA-256 sums, a software bill of materials, a man page, CI |

Everything is in Rust. The code is split into a library with no user interface (`avowatt-core`) and a thin command-line program (`avowatt`) that draws the screens.

## 2. Background

### 2.1 What Linux offers

`/proc` has one directory per process. From it avowatt reads CPU time (`stat`), memory (`statm`, `smaps_rollup`), disk activity (`io`), and thread wakeups (`task/*/status`). Some of these are only readable for your own processes. avowatt shows such values as "hidden" and never as zero.

RAPL (Running Average Power Limit) is a counter inside Intel CPUs that counts the energy the chip used. Linux exposes it under `/sys/class/powercap`. The same interface holds the power limits, such as PL1, the long-term limit the chip tries not to exceed. RAPL measures the CPU package only: not the screen, disk or charger.

No hardware measures energy per process. Every per-process energy number is a share somebody calculated.

### 2.2 Prior art

I searched for existing tools in December 2026. These are the ones I found and confirmed.

- PowerTOP (Intel) lists what wakes the CPU most often and uses wakeup counts as a stand-in for power. Intel's primer says a full desktop can idle at about 3 wakeups per second, and that the wattage estimate needs a laptop on battery.
- Scaphandre takes RAPL energy and splits it among processes by their share of CPU time, reading per-process times from `/proc`.
- Kepler, a CNCF project, does the same kind of attribution for Kubernetes, using eBPF to see per-process activity and a ratio model to split the total into idle and dynamic power.
- PowerAPI and SmartWatts (Fieni, Rouvoy, Seinturier) build self-calibrating power models from hardware performance counters, with RAPL as a reference.
- RAPL itself was checked against external power meters by Khan et al. ("RAPL in Action", ACM TOMPECS, 2018).

Most of these tools estimate. They split a measured total by a rule, and a rule is an assumption. In the limited search I did, I did not find one that tests the resulting advice by intervening on the process. That is the gap avowatt tries to fill. I can't claim nobody has done it, only that I didn't find it.

### 2.3 A security note

In 2020 the Platypus attack (CVE-2020-8694) showed that fast RAPL readings can leak secrets from other programs on the same CPU. The Linux fix made the energy files readable by root only, which is why avowatt needs `sudo` for energy. For people who accept the risk on their own laptop, avowatt ships an opt-in helper (section 6.3).

## 3. Design

### 3.1 Process identity

A PID can be reused by a different program. avowatt therefore identifies a process by the pair (PID, start time), and reads everything through one open directory handle on `/proc/<pid>`. If the process dies and the PID is reused, reads fail instead of returning another program's numbers. The `stat` file is parsed from its last `)`, because a process name may contain spaces and brackets.

### 3.2 The energy split

Each second avowatt reads the package energy counter. It handles wraparound, ignores resets, and discards intervals that include a suspend or a long stall. The measured energy is split like this:

```
dynamic      = max(0, measured - baseline)
process      = dynamic * process CPU time / all CPU time
interrupts   = dynamic * interrupt CPU time / all CPU time
unattributed = dynamic * CPU time of processes we could not see / all CPU time
residual     = what is left, shown with its sign
```

The rows always add up to the measured total (checked on real hardware to within 2e-15 J). The baseline is the idle floor, either calibrated with `avowatt calibrate --idle` or, if not, the lowest power seen in the session. The output says which one it is.

Energy per process is always labelled an estimate, and the chip total is labelled a measurement.

### 3.3 Recommendations

Each recommendation carries its evidence in words. Rules:

- A busy process (50% of a CPU or more): "pause or close it". If avowatt has a measured saving for a process of that name, it quotes the number and its interval, and ranks by it.
- A job that finishes by itself (a compiler, an encoder) while the CPU is at its power limit: "let it finish". Pausing it would only make it finish later.
- Heavy disk use, idle memory holders (using private memory, not shared), restart loops, and frequent wakeups (a process that wakes 100 or more times a second while using under 10% of a CPU; only the three worst are named). The wakeup rule is labelled a heuristic, because avowatt cannot measure what a wakeup costs.

A rule whose evidence is missing stays silent. It never assumes zero.

### 3.4 Pausing safely

To measure an action, avowatt pauses a process with SIGSTOP and resumes it with SIGCONT. The danger is obvious: if avowatt crashes while a process is paused, that process would stay frozen. The safeguards:

- The target is pinned with a pidfd (a handle to one specific process), and its identity is checked after pinning, so a signal can never reach a different process.
- Only your own processes can be paused. Never avowatt itself, its parents (your shell and terminal), kernel threads, or a list of desktop and system processes.
- A separate watchdog process waits next to the target and resumes it as soon as avowatt disappears, even after `kill -9`. A test does exactly that and checks the target keeps running.

## 4. Measuring what an action saves

### 4.1 Switchback (`verify`)

Blocks with the process paused alternate with blocks where it runs, in random order within each pair. The first seconds of each block are thrown away while the chip settles. The difference in mean power is taken pair by pair, and a bootstrap over the pairs gives a 95% interval. Random order matters: if the order were fixed, a slow drift in heat or frequency would look like an effect.

### 4.2 Lock-in (`lockin`)

Lock-in borrows a trick from physics labs. The process is paused in a pseudo-random on/off pattern of short slots (a 9-bit sequence that only repeats after 511 steps). avowatt then asks how much of the power signal follows that pattern. Anything that does not follow it is, by construction, other noise. The interval comes from a moving-block bootstrap.

Lock-in is fast (a minute), but it can only resolve fairly large effects. Results are only used by the advisor if the interval is within 25% of the effect.

### 4.3 The first-stage check

During lock-in avowatt also records the target's own CPU use in every slot, and tests whether it differs between paused and running slots (an F statistic, with the usual bar of 10 for a strong instrument). This is the first-stage test from instrumental-variable statistics.

It answers a narrower question than it might seem. The saving itself does not need it: the pause pattern is random, so the measured change in power is the effect of the pause, whatever path it takes. That path can run through other processes. Pausing a GUI app, for example, mostly saves the compositor's CPU, not the app's own. So a weak first stage never rejects a saving. What it controls is the second number avowatt prints, watts saved per CPU of the target's own work. That figure divides by the change in the target's CPU use, and dividing by a small, noisy change gives nonsense, so it is shown only when the first stage is strong.

(An earlier version of this check did reject savings with a weak first stage. That contradicted the design, which gates only the per-CPU figure, and was fixed before release.)

### 4.4 Placebo and self-test

`avowatt lockin selftest` starts a busy loop, runs lock-in on it, and then runs the same pattern again without pausing anything. It passes only if the real run finds the effect within 20% with a strong first stage (here the first stage is a check that pausing works at all, since avowatt controls the busy loop) and the placebo's interval includes zero. If the placebo ever finds an effect, the method is broken, and the self-test fails.

## 5. Results

All measurements are from one laptop (Intel Core i7-1165G7, Linux 5.15), 21 to 22 December 2026. Raw output is in `experiments/m0`. These are feasibility results, not general conclusions.

### 5.1 The tool itself

| Check | Result |
|---|---|
| Lock-in self-test, busy loop paused (21 December) | real: 11.85 W saved (95% interval 11.66 to 12.05). placebo: 0.01 W (-0.09 to 0.11). Both pass |
| Lock-in self-test with the first-stage check (22 December, other programs using 41% of a CPU) | real: 10.50 W (10.32 to 10.73), pausing cut the loop's CPU use by 100% of one CPU (F about 220,000). placebo: 0.07 W (-0.24 to 0.33). Both pass |
| `verify` on a busy Python loop, 6 pairs | 13.21 W (12.98 to 13.43), consistent with the earlier pilot's 13.3 W |
| `verify` in the recorded demo, 5 pairs of 8 s | 7.82 W (5.59 to 9.96). Short blocks give a wider interval, as expected |
| Energy rows against the measured total | differ by 2e-15 J |

The first self-test attempt failed (0.33 W). The busy loop had been pinned to the hyperthread sibling of a core that another program was using, so pausing it freed little. The fix was to stop pinning, and to warn when other programs are using the CPU.

### 5.2 Does CPU time predict energy?

One pinned process, busy for part of every 10 ms, and the saving from stopping it:

| CPU used | Core speed | Saving (95% interval) |
|---:|---:|---:|
| 21% | 1354 MHz | -0.01 W (-0.24 to 0.23) |
| 31% | 1387 MHz | 0.20 W (0.06 to 0.33) |
| 41% | 1474 MHz | 0.39 W (0.29 to 0.57) |
| 51% | 3548 MHz | 6.53 W (5.99 to 7.00) |
| 71% | 4272 MHz | 11.56 W (11.33 to 11.70) |
| 102% | 4168 MHz | 13.55 W (13.26 to 13.91) |

Going from 41% to 51% of a CPU raised the saving about 17 times, where splitting by CPU time predicts 1.25 times. The jump coincides with the cores speeding up from about 1.5 GHz to 3.5 GHz. With the speed held fixed the jump disappears:

| CPU used | Saving at 1.4 GHz | Saving at 3.0 GHz |
|---:|---:|---:|
| 41% | 0.03 W | 2.62 W |
| 51% | -0.06 W | 3.31 W |
| 71% | 0.00 W | 4.73 W |

That is about 6.5 W per CPU at 3 GHz, at every load. So splitting by CPU time is right at one frequency and wrong across frequencies: a process that pushes the CPU into a higher speed is charged the same per CPU-second as one that doesn't, though it causes far more power. This is the main finding, and it is a direct reason to measure instead of trusting a share.

### 5.3 Other observations

- Savings below about 0.2 W could not be resolved in a one-minute run.
- Under full load the laptop reached 92 C before reaching its 19 W limit.
- The firmware changed the power limit on its own (19 W on battery, 15 W a few minutes later on mains), so avowatt reads the limit again for every summary.
- With the limit set to 10 W, power settled at 9.93 W, so the power-limit experiments in the design are possible.

## 6. Testing, packaging, distribution

### 6.1 Testing

87 automated tests pass (60 in the library, 14 in the program, 13 end-to-end against the real binary), and formatting and lint checks are clean. They include:

- parsers fed hostile input (process names with brackets and spaces, truncated files);
- the statistics, checked against effects planted in a simulated world, with a placebo that must find nothing;
- the safety properties: refusing PID 1, the tool itself and other users' processes; resuming the target after `kill -9` of avowatt;
- a fake energy counter (via `AVOWATT_POWERCAP`), so whole commands run in CI without hardware;
- the screens, rendered into a test terminal at several sizes, including tiny ones;
- the packaging helper scripts, against a fake `/sys` tree, including a case where they must refuse to touch a file outside the powercap tree.

CI runs formatting, lint, the tests and the `.deb` build on every push.

### 6.2 Packaging and distribution

Releases at https://github.com/brightyorcerf/avowatt/releases contain a `.deb` (with a man page), a tarball, a SHA-256 checksum file and a CycloneDX software bill of materials listing the 78 crates that go into the binary. `packaging/release.sh` runs all checks and builds everything in one command. A recorded demo (`demo/demo.sh`, `docs/demo.gif`) shows the tool end to end.

### 6.3 Privilege

The main program has no special capabilities. Energy needs read access to the RAPL files, which is root-only. The package ships `/usr/libexec/avowatt/setup-access`, an opt-in helper that creates a group, makes the counters readable by it through a udev rule, and can be undone with `--remove`. It is off by default because of the Platypus risk, and the helper says so when it runs. Its safety check (it only changes files that really are powercap energy counters) is tested. The root part of the helper (creating the group, installing the rule) has not been run on a real system yet.

## 7. Limits and honesty

- One laptop, synthetic loads, and one run per setting. Nothing here shows how the numbers look on other machines.
- The intervals come from a bootstrap inside a single run. They do not cover differences between runs.
- Pausing is the only action avowatt can measure. Lowering a process's CPU quota with cgroups was designed, but the development machine does not delegate the CPU controller to users, so it could not be built or tested.
- Wakeup advice is a heuristic. Pausing a process does not reveal what its wakeups cost.
- The pre-registered hypotheses in `docs/architecture.md` (that under a binding power limit throttling saves less than 5% of power and of energy, and that measured advice beats top-CPU advice) have not been tested. The designed experiments need about two weeks of machine time. What exists is the tool that would run them and the feasibility results above.
- Release files are checksummed but not cryptographically signed.

## 8. Future work

The design document (`docs/architecture.md`) lists what is next: the pre-registered experiments, a cgroup-based actuator, a recorder and replay format for runs, a perf-counter-based attribution, signed releases, and a long-running daemon with an exporter. A study of wakeup costs with eBPF is also planned, since pausing cannot measure them.

## References

- Intel, "Running Average Power Limit Energy Reporting", advisory guidance for CVE-2020-8694 and CVE-2020-8695 (INTEL-SA-00389).
- Linux kernel commit "powercap: restrict energy meter to root access" (Len Brown), 2020.
- K. N. Khan, M. Hirki, T. Niemi, J. K. Nurminen, Z. Ou, "RAPL in Action: Experiences in Using RAPL for Power Measurements", ACM Transactions on Modeling and Performance Evaluation of Computing Systems, 2018. doi:10.1145/3177754
- G. Fieni, R. Rouvoy, L. Seinturier, "SmartWatts: Self-Calibrating Software-Defined Power Meter for Containers", CCGrid 2020. arXiv:2001.02505
- Scaphandre, https://github.com/hubblo-org/scaphandre (documentation: "How scaphandre computes per process power consumption")
- Kepler, https://github.com/sustainable-computing-io/kepler, and "Container-level Energy Observability in Kubernetes Clusters", arXiv:2504.10702
- Intel, "PowerTOP Primer", https://www.intel.com/content/www/us/en/developer/articles/tool/powertop-primer.html
