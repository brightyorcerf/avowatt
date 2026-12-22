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

### 3.5 Limiting instead of pausing

Pausing is all or nothing. The second action, `--throttle PERCENT`, limits a process to a share of one CPU with the kernel's cgroup v2 `cpu.max` controller, which is closer to what a user would actually do to a background job. avowatt moves the process into a cgroup of its own (`/sys/fs/cgroup/avowatt/<pid>-<start time>`) and switches its limit on and off in the same random patterns as pausing. The period is 10 ms, so every quarter-second slot spans many periods; with the kernel's default 100 ms period, slots and periods would line up and create artifacts.

Moving a process between cgroups needs root, so this action does too. The safety story is the same as for pausing: a watchdog started before the move lifts the limit and moves the process back if avowatt dies. If the original cgroup has gone in the meantime, it tries the nearest parent, but never the root cgroup, where the process would escape its session. Tested as root on the development laptop: a busy loop limited to 20% used about 20% of a CPU, and after `kill -9` of avowatt mid-run the loop was back in its terminal's cgroup with no cgroup left behind.

## 4. Measuring what an action saves

### 4.1 Switchback (`verify`)

Blocks with the process paused alternate with blocks where it runs, in random order within each pair. The first seconds of each block are thrown away while the chip settles. The difference in mean power is taken pair by pair, and a Student-t interval over the pairs gives the 95% interval (see 4.5 for why not a bootstrap). Random order matters: if the order were fixed, a slow drift in heat or frequency would look like an effect.

### 4.2 Lock-in (`lockin`)

Lock-in borrows a trick from physics labs. The process is paused in a pseudo-random on/off pattern of short slots (a 9-bit sequence that only repeats after 511 steps). avowatt then asks how much of the power signal follows that pattern. Anything that does not follow it is, by construction, other noise. The interval comes from batch means: the steady slots are cut into 6 consecutive batches, the saving is measured in each, and a Student-t interval is put on those 6 numbers. Neighbouring slots are not independent (heat and clock speed drift slowly), but batches far apart nearly are.

Lock-in is fast (a minute), but it can only resolve fairly large effects. Results are only used by the advisor if the interval is within 25% of the effect.

### 4.3 The first-stage check

During lock-in avowatt also records the target's own CPU use in every slot, and tests whether it differs between paused and running slots (an F statistic, with the usual bar of 10 for a strong instrument). This is the first-stage test from instrumental-variable statistics.

It answers a narrower question than it might seem. The saving itself does not need it: the pause pattern is random, so the measured change in power is the effect of the pause, whatever path it takes. That path can run through other processes. Pausing a GUI app, for example, mostly saves the compositor's CPU, not the app's own. So a weak first stage never rejects a saving. What it controls is the second number avowatt prints, watts saved per CPU of the target's own work. That figure divides by the change in the target's CPU use, and dividing by a small, noisy change gives nonsense, so it is shown only when the first stage is strong.

(An earlier version of this check did reject savings with a weak first stage. That contradicted the design, which gates only the per-CPU figure, and was fixed before release.)

### 4.4 Placebo and self-test

`avowatt lockin selftest` starts a busy loop, runs lock-in on it, and then runs the same pattern again without pausing anything. It passes only if the real run finds the effect within 20% with a strong first stage (here the first stage is a check that pausing works at all, since avowatt controls the busy loop) and the placebo's interval includes zero. If the placebo ever finds an effect, the method is broken, and the self-test fails.

### 4.5 Checking the intervals themselves

A "95% interval" should contain the true value 95% of the time. I checked that by simulation, feeding avowatt's own estimator code thousands of runs where the true saving is known to be zero. The first versions used bootstrap intervals and failed this check:

| Method | Claimed | Actually covered |
|---|---:|---:|
| verify, 5 to 6 pairs (bootstrap) | 95% | about 85% |
| verify, 12 pairs (bootstrap) | 95% | about 90% |
| lock-in (moving-block bootstrap) | 95% | about 87 to 90% |

A bootstrap from 5 to 12 numbers is known to be overconfident, and the lock-in version only had 8 blocks to resample. The unit test meant to catch this only demanded 90%, so it passed. Since 0.4.2, verify uses a Student-t interval (95.5%, 94.5% and 94.0% coverage at 5, 6 and 12 pairs) and lock-in uses batch means (about 95% for independent or mildly correlated noise, 93% for strongly correlated noise, and 88% in the most extreme case simulated, where each slot keeps 95% of the last one's noise). The tests now check coverage directly, including with correlated noise.

The numbers in section 5 were measured before this change, so their intervals are somewhat too narrow, roughly by a factor of 1.2 to 1.5. None of the conclusions rests on an interval only just clearing zero.

## 5. Results

All measurements are from one laptop (Intel Core i7-1165G7, Linux 5.15), 21 to 22 December 2026. Raw output is in `experiments/m0`. These are feasibility results, not general conclusions.

### 5.1 The tool itself

| Check | Result |
|---|---|
| Lock-in self-test, busy loop paused (21 December) | real: 11.85 W saved (95% interval 11.66 to 12.05). placebo: 0.01 W (-0.09 to 0.11). Both pass |
| Lock-in self-test with the first-stage check (22 December, other programs using 41% of a CPU) | real: 10.50 W (10.32 to 10.73), pausing cut the loop's CPU use by 100% of one CPU (F about 220,000). placebo: 0.07 W (-0.24 to 0.33). Both pass |
| `lockin --throttle 50` on a busy loop, 30 s | limiting cut the loop's CPU use by 49% of one CPU (F about 10,000); predicted saving 4.72 W (2.09 to 7.26), too wide to use from a 30 s run |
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

### 5.3 Does lock-in predict what verify measures?

The design treats lock-in only as a fast predictor, to be checked against switchback (experiment E2). Two small versions of that check ran on 22 December, each comparing a 60 s lock-in run with a switchback run of 6 pairs of 20 s blocks on the same busy loop.

The first was an accident. A browser and a stray busy loop left over from an earlier test (my mistake, found later) kept the laptop at its 15 W limit:

| Action | Lock-in prediction | Switchback outcome |
|---|---:|---:|
| Pause | 1.43 W (0.67 to 1.87) | -0.05 W (-0.06 to -0.04) |
| Limit to 50% of a CPU | 0.17 W (-0.19 to 0.40) | 0.01 W (-0.01 to 0.03) |

The second was controlled (`experiments/m1/displacement.sh`, raw output in `displacement_result.txt`). A target loop and a co-runner loop ran together, with the power limit set first to 28 W, then to 10 W. A browser was also using about a third of a CPU.

| Power limit | Mean power | Lock-in prediction | Switchback outcome |
|---|---:|---:|---:|
| 28 W (headroom) | 17.7 W | 1.73 W (1.01 to 2.48) | 0.22 W (-0.82 to 1.01) |
| 10 W (binding) | 9.95 W | 0.94 W (0.70 to 1.22) | -0.01 W (-0.09 to 0.08) |

In every comparison pausing the target saved little or nothing over 20 s blocks: the co-runner took up the freed power. That is the displacement effect hypothesis H1 is about. What surprised me is that it also happened at 28 W, when the power limit was nowhere near binding. My guess is that another budget was binding instead, such as temperature or the turbo frequency limits for several busy cores (this laptop reached 92 C under full load before reaching a 19 W limit), but temperature and frequency were not recorded, so this is unexplained.

Lock-in predicted a larger saving than switchback measured, in all three comparisons with a busy co-runner. Its quarter-second slots are faster than the chip's power management, which hands the freed budget to other programs over seconds, so lock-in sees a saving that does not last. Two changes followed:

- `avowatt lockin` refuses to save a prediction made at the power limit and points to `verify`.
- Every saved prediction now comes with a warning that it can overstate the saving when other busy programs can use the freed power. The advisor already labels lock-in numbers "predicted, not verified".

Two more caveats. The switchback blocks here were 20 s, shorter than the 28 s window over which the chip averages power to enforce its limit, so at the 10 W limit some of the averaging carries over from one block into the next and also pushes the measured difference toward zero; the default 60 s blocks are longer than that window. And these are single runs on one machine with a browser running, so they are reasons for caution, not general results. The full experiments in the design (E1, E2) would record temperature and frequency and repeat each setting.

### 5.4 Other observations

- Savings below about 0.2 W could not be resolved in a one-minute run.
- Under full load the laptop reached 92 C before reaching its 19 W limit.
- The firmware changed the power limit on its own (19 W on battery, 15 W a few minutes later on mains), so avowatt reads the limit again for every summary.
- With the limit set to 10 W, power settled at 9.93 W, so the power-limit experiments in the design are possible.
- The platform (psys) energy counter, which should cover the whole laptop and so read more than the CPU package, read 0.44 W while the package drew 14.77 W, and barely moved under extra load. The firmware exposes the counter without feeding it real data. The zone shows as "disabled", but that flag only says its power limit is not enforced; switching it on would cap the laptop's power, not fix the counter. `avowatt doctor` now compares the two counters for a second and reports a platform reading lower than the package as not real.

## 6. Testing, packaging, distribution

### 6.1 Testing

98 automated tests pass (69 in the library, 14 in the program, 15 end-to-end against the real binary), and formatting and lint checks are clean. One of the library tests only runs as root (limiting a real busy loop with `cpu.max`); it was run by hand. They include:

- parsers fed hostile input (process names with brackets and spaces, truncated files);
- the statistics, checked against effects planted in a simulated world, with a placebo that must find nothing;
- the safety properties: refusing PID 1, the tool itself and other users' processes; resuming the target after `kill -9` of avowatt;
- a fake energy counter (via `AVOWATT_POWERCAP`), so whole commands run in CI without hardware;
- the screens, rendered into a test terminal at several sizes, including tiny ones;
- the packaging helper scripts, against a fake `/sys` tree, including a case where they must refuse to touch a file outside the powercap tree;
- recording a run and replaying it to the same table, and refusing a recording in an unknown format.

CI runs formatting, lint, the tests and the `.deb` build on every push.

### 6.2 Packaging and distribution

Releases at https://github.com/brightyorcerf/avowatt/releases contain a `.deb` (with a man page), a tarball, a SHA-256 checksum file and a CycloneDX software bill of materials listing the 78 crates that go into the binary. `packaging/release.sh` runs all checks and builds everything in one command. From 0.4.0, releases are built by GitHub Actions from a version tag, and every file carries a keyless Sigstore build attestation, so anyone can check that a download came from that build with `gh attestation verify FILE --repo brightyorcerf/avowatt`. `avowatt record` saves a run to a folder (a manifest plus one JSON line per second) and `avowatt replay` turns it back into the table, so results can be shared and looked at later. A recorded demo (`demo/demo.sh`, `docs/demo.gif`) shows the tool end to end.

### 6.3 Privilege

The main program has no special capabilities. Energy needs read access to the RAPL files, which is root-only. The package ships `/usr/libexec/avowatt/setup-access`, an opt-in helper that creates a group, makes the counters readable by it through a udev rule, and can be undone with `--remove`. It is off by default because of the Platypus risk, and the helper says so when it runs. Its safety check (it only changes files that really are powercap energy counters) is tested. The whole helper was also run as root on the development laptop: the counter went from `400 root:root` to `440 root:avowatt` and the user read energy without sudo; after locking the counter again and replaying the udev "add" event (what happens at boot) access came back; and `--remove` restored `400 root:root` and deleted the rule.

## 7. Limits and honesty

- One laptop, synthetic loads, and one run per setting. Nothing here shows how the numbers look on other machines.
- The intervals describe the noise inside a single run. They do not cover differences between runs. Their coverage was checked by simulation (4.5), not on real repeated runs.
- Limiting with `cpu.max` needs root, and while limited the process sits outside its session's cgroup, so that cgroup's memory and other limits don't apply to it for the length of the measurement.
- Wakeup advice is a heuristic. Pausing a process does not reveal what its wakeups cost.
- The pre-registered hypotheses in `docs/architecture.md` (that under a binding power limit throttling saves less than 5% of power and of energy, and that measured advice beats top-CPU advice) have not been tested. The designed experiments need about two weeks of machine time. What exists is the tool that would run them and the feasibility results above.

## 8. Future work

The design document (`docs/architecture.md`) lists what is next: the pre-registered experiments, perf-counter-based attribution (with the extra collectors it needs), using the platform (psys) energy zone on machines whose firmware feeds it (`doctor` tells which), a signed apt repository, and a long-running daemon with an exporter. A study of wakeup costs with eBPF is also planned, since pausing cannot measure them.

## References

- Intel, "Running Average Power Limit Energy Reporting", advisory guidance for CVE-2020-8694 and CVE-2020-8695 (INTEL-SA-00389).
- Linux kernel commit "powercap: restrict energy meter to root access" (Len Brown), 2020.
- K. N. Khan, M. Hirki, T. Niemi, J. K. Nurminen, Z. Ou, "RAPL in Action: Experiences in Using RAPL for Power Measurements", ACM Transactions on Modeling and Performance Evaluation of Computing Systems, 2018. doi:10.1145/3177754
- G. Fieni, R. Rouvoy, L. Seinturier, "SmartWatts: Self-Calibrating Software-Defined Power Meter for Containers", CCGrid 2020. arXiv:2001.02505
- Scaphandre, https://github.com/hubblo-org/scaphandre (documentation: "How scaphandre computes per process power consumption")
- Kepler, https://github.com/sustainable-computing-io/kepler, and "Container-level Energy Observability in Kubernetes Clusters", arXiv:2504.10702
- Intel, "PowerTOP Primer", https://www.intel.com/content/www/us/en/developer/articles/tool/powertop-primer.html
