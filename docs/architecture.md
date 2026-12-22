# avowatt — Design (Revision 5, final)

Rev 5 is the design to build. It merges Rev 4 with three independent research critiques. The profiler is the mandatory core. The research layer asks whether the profiler's own advice is right. §13 records what changed and what was rejected.

## Implementation status (22 December 2026)

What exists in the code today, against the milestones in §12. Everything else in this document is design.

| Milestone | Built | Not built yet |
|---|---|---|
| **M0** | Python E0 pilot and suite (`experiments/m0`): gate passed for heavy targets (100% and 50% CPU), failed for light ones (20%, 5%) in 60 s. PL1 lowered to 10 W binds (settles at 9.93 W). CPU-use sweep with frequency | Prior art in §2: five entries checked on 22 December 2026 (see §2); the rest still unchecked |
| **M1a** | Process identity `(pid, start_time)` read through a dirfd; CPU, RSS and I/O collectors; missing values as `None`; USS for advice candidates; thread wakeup counts (voluntary context switches summed over `task/*/status`, sampled every 5 s, not every tick); recorder (`avowatt record` / `replay`: `manifest.json` plus `ticks.jsonl`, a format version that readers check, flushed per line; JSON lines instead of Parquet to avoid heavy dependencies) | PSS, schedstat and perf collectors and tiered sampling threads, moved to §11: nothing avowatt does needs them yet, and unused collectors are dead code |
| **M1b** | Package energy with wrap and reset handling; PowerLimits on both interfaces and the binding/headroom regime; exact accounting; `cputime-v1`; idle-floor calibration per power source; suspend and stalled intervals excluded; `doctor`; CLI with JSON; domain-role tree (`rapl::topology` reads the zones with roles and state, shown by `doctor`, not yet used for energy) | Moved to §11: core energy, and psys energy as a measure (on the development laptop the psys counter reads about 0.44 W while the package alone draws about 15 W, so the firmware doesn't feed it; `doctor` now checks this on any machine and says so; the zones' `enabled` flag is about power-limit enforcement, not the counters), sampling governor, `cycles-v1` (needs the perf collectors) |
| **M2** | SIGSTOP/SIGCONT actuator through a pidfd, with ownership checks and a watchdog process (SIGKILL restore tested end to end); `avowatt verify` (switchback); `avowatt lockin` and `lockin selftest`; live TUI; advisor with share, predicted saving, verified saving, regime and task kind; restart-loop rule; lock-in first stage (CPU use of the target with and without the pause, F statistic; gates only κ, the watts per target CPU, as §5.1 and §5.3 specify, never ρ); frequent-wakeup rule (heuristic, under 10% CPU, top 3 shown); `cpu.max` actuator (`--throttle PERCENT` on `verify` and `lockin`, root only: the target moves into `/sys/fs/cgroup/avowatt/<pid>-<start>` with a 10 ms period, and a watchdog moves it back after SIGKILL, tested as root); lock-in predictions made at a binding PL1 are not saved, and saved ones carry an over-prediction warning (lock-in read higher than switchback in every pause run with a busy co-runner, see `docs/report.md` §5.3); `--out` saves every reading with its power limit and temperature | Advisor-initiated actions, dropped: avowatt only acts on a process when the user names it |
| **M3** | A co-runner experiment on one machine, 3 repeats (`experiments/m1/corunner.sh`, `docs/report.md` §5.3): pausing a busy loop saved 11.2 W alone and 1.4 W next to a second busy loop at the 15 W limit; lock-in read 0.9 to 1.1 W too high with the co-runner. An earlier 28 W vs 10 W run is inconclusive at 28 W, because the limit did not stay there | Pre-registration, E1, E2 (an estimated 12 to 17 days of runs) |
| **M4** | `.deb` with man page, binary tarball with SHA-256 sums, CycloneDX SBOM, CI workflow, releases built in CI and signed with keyless Sigstore build attestations, opt-in `setup-access` helper (run as root on the development laptop: grant, a replayed udev add event, and removal), the report (`docs/report.md`), recorded demo | A signed apt repository (§11) |

---

## 0. Thesis

### 0.1 The question

> **When a profiler tells you which process to stop, is it right? On a power-limited Linux laptop, we measure by randomized intervention how much energy each candidate action actually saves, and test when "top consumer" advice picks the wrong action, and why.**

What is already known and therefore **not** claimed: different instruction mixes draw different power per CPU-second (AVX vs scalar vs memory-bound). That result is decades old.

What is not established, as far as we know (to verify in M0): whether **attribution-based advice selects good actions** on a real personal machine. Three mechanisms can make "stop the top CPU process" wrong:
1. **Power-budget displacement.** Under a binding package power limit (PL1), throttling one process lets co-runners turbo into the freed budget, so package power barely drops.
2. **Power ≠ energy.** Throttling a *finite* job lowers watts but stretches runtime, and the idle floor keeps burning. Energy-to-completion can stay flat or rise ("race to idle").
3. **Ranking mismatch.** CPU share and energy per CPU-second differ across processes, so the top-share process need not be the best one to act on.

**The contribution is decision quality**, measured as **action regret**. Lock-in measurement is one instrument used to make better decisions; it is not claimed to be an oracle.

### 0.2 Hypotheses (planned; not yet pre-registered)

Each hypothesis has three possible outcomes. Equivalence-style tests use 95% bootstrap CIs.

| | Hypothesis | Supported if | Falsified if | Otherwise |
|---|---|---|---|---|
| **H1** Displacement | Under a **verified binding PL1** with a CPU-saturated co-runner on a disjoint physical core, throttling the target to 50% reduces median package power by **< 5%** | Upper CI bound of the reduction < 5% in ≥ 8 of 12 conditions | Reduction ≥ 10% with lower CI bound > 5% in ≥ 8 of 12 conditions | Inconclusive (reported as such) |
| **H2** Endpoint | Under the same conditions, throttling reduces **energy to complete both fixed jobs** by **< 5%**, even though it changes the target's completion time | Upper CI bound < 5% in ≥ 8 of 12 | Reduction ≥ 10% with lower CI bound > 5% in ≥ 8 of 12 | Inconclusive |
| **H3** Decision value | On 10 held-out mixes, intervention-informed action selection lowers median normalized regret by **≥ 10 percentage points** vs top-CPU-share selection | Improvement ≥ 10 pts, CI excluding 0 | Improvement < 5 pts, or top-CPU ties or beats it in ≥ 7 of 10 mixes | Inconclusive |

**Manipulation check (not a hypothesis).** The **uncapped** control must show a ≥ 10% package-power reduction from the same throttle. If it doesn't, the throttle itself isn't working and H1/H2 are void.

**Every outcome is reportable:**
- If H1 and H2 fail, cap-aware advice is unnecessary on this class of laptop.
- If H3 fails, simple share-based tools are vindicated for action selection, and avowatt keeps them as the default.

### 0.3 Endpoints (fixed before data collection; never switched afterwards)

| Endpoint | Used for | Definition |
|---|---|---|
| **Power effect** ΔP | Continuous workloads (background apps, services) | Mean package power with the action minus without, over a fixed steady-state window |
| **Work effect** ΔE | Finite workloads (compile, encode, compress) | Package energy to complete the **whole** fixed work set with the action minus without. Foreground-only energy is reported separately and never substituted |
| **QoS** | Always reported next to the endpoint | Completion time of each job; throughput of continuous jobs |

The primary domain is **package** (well-defined). **psys** is the key secondary endpoint, closest to battery drain. A subset of results is confirmed with long battery-discharge runs.

---

## 1. Scope

| Layer | Contents | Status |
|---|---|---|
| **Core** (assignment) | `/proc` CPU, memory, I/O; RAPL energy with exact accounting; `cputime-v1` attribution; regime-aware recommendations; CLI + TUI; tests; `.deb`; docs; release | Must ship |
| **Intervention** | Actuator, lock-in predictor, switchback A/B (`avowatt verify`), validity gate | Thesis instrument, also a product feature |
| **Experiments** | E0 validity gate, E1 displacement (H1, H2), E2 decision regret (H3) | Thesis |
| **Roadmap** | Daemon, exporter, eBPF wakeup study, GPU, learned policy, cross-machine replication, SMT placement, κ transfer study | Designed, not built |

A layer starts only when the previous one is tested and tagged.

---

## 2. Prior art

*Checked on 22 December 2026 by web search: Scaphandre (RAPL split by CPU-time share), Kepler (eBPF plus RAPL, ratio model), PowerAPI/SmartWatts (self-calibrating counter models), powertop (wakeup-based estimates, wattage only on battery), Khan et al. 2018 (RAPL against external meters). The other entries are still leads and are not cited as fact.*

| Work | Relevance |
|---|---|
| Scaphandre | RAPL × CPU-time share; this is our policy **P_cpu** and model `cputime-v1` |
| Kepler, PowerAPI/SmartWatts | Counter-based attribution; our exploratory policy **P_cyc** |
| powertop | Desktop per-process estimates, wakeups, tunables advice; the closest product prior art |
| Coz (causal profiling) | Inspiration: intervene and measure, applied here to energy decisions |
| Brooks et al. 2000 (Wattch); Isci & Martonosi 2003 | Per-unit power variation is known; it is not our claim |
| Le Sueur & Heiser 2010 (DVFS, diminishing returns) | Race-to-idle and energy-to-completion background for H2 |
| Hackenberg et al.; Khan et al. 2018 ("RAPL in Action") | RAPL accuracy and characterization |
| Lo et al. 2014 (Pegasus) | Power management under limits; background for H1 |

---

## 3. Architecture

```
 ProcessRegistry ─▶ Collectors ─▶ Aggregator ─▶ Snapshot (immutable, seq-numbered, ArcSwap)
                                                   │
 EnergyMeter (RAPL topology, wrap, floor) ─────────┤
 PowerLimits (PL1/PL2, headroom, regime) ──────────┤
                                                   ├─▶ Accounting (exact, §4.5)
                                                   ├─▶ cputime-v1 / cycles-v1 attribution
                                                   ├─▶ Advisor (rules + regime + verified effects)
                                                   └─▶ Recorder (.wwr)
 Actuator (cpu.max | SIGSTOP/CONT, restore watchdog)
   ├─▶ LockIn  (PRBS, short slots)        → predicted ΔP with CI
   └─▶ Switchback (randomized blocks)     → realized ΔP / ΔE with CI   (`avowatt verify`, experiments)
 ExperimentHarness (root, experiments only): PL1 control, cooldowns, protocols, randomization
                                                   │
                                     TUI · CLI · JSON
```

- `avowatt-core` is a UI-free library. Frontends are thin.
- **Measurement, attribution, and intervention are separate modules.** Attribution answers "whose share?" Intervention answers "what happens if I act?"
- **Publication:** the cheap sampler owns the tick sequence. Expensive-tier observations are merged with their age attached. Each section carries `observed_at`, `interval`, and `completeness`.
- Models, rules and the advisor receive **typed views** built from their declared requirements.

---

## 4. Core profiler

### 4.1 ProcessRegistry
- **Identity** is `(pid, start_time)`. The `stat` parser splits at the **last `)`**, because `comm` is process-controlled.
- All reads go through a per-process `/proc/<pid>` dirfd. A process counts as gone on `ENOENT`/`ESRCH`, an empty or invalid read, or a `start_time` mismatch. The kernel matrix verifies that a held fd never resolves to a replacement process.
- A new identity resets counter baselines.
- **Kernel threads** are identified by the `PF_KTHREAD` bit (`0x00200000`) in `stat` field 9 and shown as a `kernel threads` row. Zombies are skipped. avowatt shows itself as a `self` row.
- **Metadata:** `cmdline`/`exe` are refreshed every 30s and whenever `comm` changes. Cgroup membership is refreshed every 10s.
- **fd budget:** `tracked × fds_per_process + reserve ≤ RLIMIT_NOFILE soft limit`. The limit is never raised silently. Over budget, the registry falls back to per-tick `openat`.
- **Memory:** deep 5-minute history is kept only for the top-N processes (default 64, stored as `f32`). All others keep the last two samples plus moving averages. The 30MB target holds at 10k processes.

### 4.2 Collectors

Typed descriptors drive generic rate computation:

```rust
enum MetricKind { Counter { wraps_at: Option<u64>, reset: ResetPolicy }, Gauge }
struct MetricDesc { id: MetricId, kind: MetricKind, unit: Unit, scope: Scope, tier: Tier }
enum ProcError { Gone, NotObservable(Reason), Transient }   // never fails the tick
```

| Collector | Tier | Source | Notes |
|---|---|---|---|
| CPU | cheap | `stat` | utime/stime via `sysconf(_SC_CLK_TCK)`. `cutime`/`cstime` **not** used for attribution; they only label a parent as "spawned churn" |
| Memory | cheap / expensive | `statm` · `smaps_rollup` | RSS every tick. Expensive tier: PSS, USS (Private_Clean + Private_Dirty, the smem definition; hugetlb separate), SwapPss |
| I/O | cheap | `io` | Block read/write and cancelled bytes. Writeback is charged to kernel threads (documented) |
| Thread sched | expensive | `task/*/schedstat`, `task/*/status` | Per thread; ns CPU time for interventions and rules |
| Perf | expensive | `perf_event_open` | cycles, instructions for own processes; feeds P_cyc |
| CPU totals | system | `/proc/stat` per CPU | Handles hotplug mid-interval |
| **PowerLimits** | system | `constraint_*_power_limit_uw`, `*_time_window_us`, `enabled`, for **both** `intel-rapl` and `intel-rapl-mmio` | The effective limit is the minimum across interfaces. Gives the regime: `binding` when mean package power ≥ 95% of PL1 over the window, otherwise `headroom` |
| Env | system | `mountinfo`, cgroup fs, `cpuinfo`, topology | hidepid, cgroup version, hypervisor, SMT sibling map, thermald state |

**Coverage** is computed, never assumed. A missing value is reported as `Missing(reason)`, never as zero.

### 4.3 Sampling
- Separate threads: the cheap tier runs at 1Hz, the expensive tier every 5s. Rendering never blocks on `/proc` reads.
- **Interval classes:** `Normal | Suspended | TooLong | Invalid`, based on `CLOCK_BOOTTIME − CLOCK_MONOTONIC` growth. Only normal intervals feed rates and energy.
- **Governor:** service levels of 1–5s (cheap tier) and 5–60s (expensive tier), with hysteresis. Self-cost covers all of avowatt's threads. If the minimum service level can't be met, the UI shows "degraded".

### 4.4 EnergyMeter
- **Domain roles:** `CpuPackage`, `Cores`, `UncoreOrGraphics`, `Memory`, `Platform`. Relations are `Contains | Disjoint | Unknown`; only disjoint domains are added, and an unknown relation means no attribution for that domain.
- On the dev machine (i7-1165G7), `package-0` contains `core` and `uncore`, and `psys` contains `package-0`. There is no DRAM domain. **Attribution uses package; psys is the platform view.**
- **Per-domain counter state machine:** wrap via `max_energy_range_uj`, reset detection, a sanity ceiling, and re-probe on resume. Invalid intervals are marked invalid, never zeroed.
- Battery `power_now` (while discharging) is a slow whole-platform reference. It is **never** used as a lock-in signal, because it updates only every ~1–2s.

### 4.5 Accounting (exact)

```
E        measured package energy in the interval (wrap-corrected)
F        floor [W] × Δt
E_dyn  = max(0, E − F)          E_base = E − E_dyn
U_task = user + nice + system   (guest is inside user; steal, idle, iowait excluded)
U_irq  = irq + softirq          U_obs = Σ visible task CPU     U_gap = U_task − U_obs
U_all  = U_task + U_irq
rows:  process p = E_dyn·u_p/U_all;  IRQ = E_dyn·U_irq/U_all;  unattributed = E_dyn·max(0,U_gap)/U_all
       baseline = E_base;  residual (signed) = E − Σ rows
```

- Rows sum to measured energy by construction. The residual is always shown.
- **Floor (watts):**
  - Accepted floor: from `avowatt calibrate --idle`, after the user confirms the machine is idle, and only if the coefficient of variation over 60s is below 5%. Stored per power state (AC or battery).
  - Provisional floor until then: the session minimum. It is always at least the true floor, so it can only under-attribute.
- **Labels:** the headline says "CPU package power". Every value states power vs energy, the interval, the domain, the source, and the model.

### 4.6 Attribution models
- **`cputime-v1`** (default): package dynamic energy split by CPU time. It answers "whose share?" and nothing more. It does not attribute DRAM.
- **`cycles-v1`** (exploratory): package energy split by cycles where perf covers the process. The rest is split by CPU time, and the output labels it as a mixed population.
- Attribution is **descriptive accounting**. Savings claims come only from intervention (§5).

### 4.7 Advisor: rules, regime, and verified effects

Every recommendation carries five fields:

| Field | Meaning |
|---|---|
| `share` | Attributed energy (`cputime-v1`): "this process got X% of dynamic package energy" |
| `predicted_saving` | From lock-in ρ̂ (with CI) if it has been measured; otherwise `unverified` |
| `verified_saving` | From `avowatt verify` switchback (with CI) if run |
| `regime` | `binding` or `headroom`, from PowerLimits |
| `task_kind` | `continuous` or `finite` (heuristic: known batch executables plus a user override) |

**Regime rules.** The thresholds are set from E1/E2 results, so the experiments literally write the product's rules:
- **Finite job and binding regime:** "Throttling will likely not save energy; it will finish later. Consider letting it finish, or lowering the power limit instead."
- **Continuous background process:** stop/throttle advice is ranked by `verified_saving`, then `predicted_saving`, then `share`, and the source used is always shown.

**Descriptive rules** (missing evidence makes a rule inactive, never zero):
- Idle memory holder (USS-based, "may release up to …").
- CPU-bound without blocking.
- Frequent-scheduling candidate (marked heuristic: lock-in is the wrong instrument for wakeups).
- Possible restart churn.

**Actions:** `Signal` only, on the user's own processes. The flow is `pidfd_open`, then verify `start_time`, then `pidfd_send_signal`. Commands are never built as shell strings.

---

## 5. Intervention layer

### 5.1 Estimands (stated precisely)

| Symbol | Definition | Instrument |
|---|---|---|
| **ΔP(i, a)** | Effect on mean package power of applying action *a* (stop, or throttle to 50%) to process *i*, at the current operating point, including co-runner responses | Switchback A/B (outcome) |
| **ΔE(i, a)** | Effect on package energy to complete the fixed work set | Static-action runs to completion |
| **ρᵢ** | Slot-scale effect of PRBS throttling of *i* on package power (reduced form) | Lock-in (fast **predictor** of ΔP) |
| κᵢ = ρᵢ/πᵢ | Power per unit of throttled target CPU | Lock-in; **descriptive only**, shown only with a strong first stage |

These measure **the effect of an action**, not "the process's intrinsic energy". Rev 4 controlled for other processes' utilization, which is post-treatment and biases the estimate; that adjustment is removed. ρ deliberately includes displacement.

### 5.2 Actuator
- **Primary:** a dedicated child cgroup with `cpu.max`, using a **10 ms bandwidth period** so every slot spans many periods. The kernel default is a 100 ms period, which would line up with 100 ms slots and create artifacts.
- **Secondary:** `SIGSTOP`/`SIGCONT`, used for comparison and fallback.
- **Safety:**
  - Explicit opt-in per target.
  - Depth and duration limits.
  - Restore on exit, on signals, and from a panic hook.
  - A watchdog child process that restores the target if avowatt dies.
  - A `SIGKILL` restore test in CI.

### 5.3 Lock-in predictor
- A maximal-length PRBS with an independent seed per target. Slot length is chosen by E0 from 250 / 500 / 1000 ms.
- RAPL `energy_uj` is read every 10 ms. Its effective update rate and quantization are characterized in E0.
- **Estimator:** reduced form `P_k = b + ρ·c_k + trend_k + Σ other codes + ε`, with first stage `u_k = a + π·c_k + …`.
  - Uncertainty from a moving-block bootstrap. (As built: batch means with a Student-t interval, because the bootstrap's intervals covered only 87 to 90% in simulation; see `docs/report.md` §4.5.)
  - An estimate is valid only if F > 10 (for κ) and the CI half-width is below 25% of ρ.
- **Output:** predicted ΔP for a throttle action, with its CI. It's calibrated against switchback outcomes in E2: if predictions don't track outcomes, the advisor stops using them.

### 5.4 Switchback A/B (`avowatt verify`)
- Alternate randomized `action / no-action` blocks: 60s each, with the first 10s of every block discarded as transition. At least 12 pairs.
- Report realized ΔP (package and psys) with a paired-bootstrap CI. (As built: a paired Student-t interval, since a bootstrap over 5 to 12 pairs covered only 85 to 90%.)
- The same engine measures outcomes in the experiments.

### 5.5 Power-limit control (experiment harness only, root)
- Read the original PL1/PL2 on both interfaces, write the experiment value, and **verify it took effect**: package power must converge to the limit under all-core load.
- Stop thermald/DPTF during runs and record its state. Always restore the original limits (trap plus watchdog).
- **If limits can't be controlled or verified,** use the natural binding regime on battery with all-core load. If that can't be verified either, H1/H2 are dropped (not simulated with CPU quotas) and H3 becomes the sole primary.

### 5.6 Known limits
- Results describe local effects at the tested operating points on this machine.
- Interactive processes are excluded from automatic intervention (a selection bias, stated).
- Wakeup-driven costs are invisible to throttle-based instruments; they are a roadmap item with a different design.
- One-machine results don't generalize to other hardware without replication.

---

## 6. Recorder (`.wwr`)

- **Format:** a directory (or zip) of `manifest.json` plus Parquet tables (`process_samples`, `thread_samples`, `rapl_raw`, `power_limits`, `battery_raw`, `actuation_log`, `events`).
- **Manifest:** a capability map, RAPL topology with roles and relations, wrap ranges, the power-limit state over time, environment (AC/battery, governor, thermald, brightness), kernel facts, the floor, the tool version, and the protocol id and seed for experiments.
- **Provenance per row:** identity, monotonic time, interval class, and quality.
- `replay --model M` runs only when the recording's capabilities satisfy M's requirements. Old versions are read by versioned decoders.

---

## 7. Experiments

All experiments run from checked-in protocols (`experiments/protocols/*.toml`) with seeded randomization.

**Controls for every run:**
- Battery or AC fixed per protocol; brightness fixed; Wi-Fi off unless the workload needs it.
- Cooldown until package temperature is within 2°C of a fixed start temperature.
- Randomized order; background services documented.

### E0: Actuator validity gate (days 1–3)
- **Day 1, power-limit check:** can PL1 be written, does it take effect, is thermald interfering? The answer decides the H1/H2 path (§5.5).
- **Known-signal recovery:** a synthetic scalar loop and an AVX2 loop under known PRBS. Pass: CI half-width < **20%** of the effect within 60s.
- **Actuator invariance:** `cpu.max` vs `SIGSTOP`; slot lengths 250 / 500 / 1000 ms; dose 25 / 50 / 75%.
- **Placebo codes:** a code is generated but not applied. Pass: the CI covers 0 in ≥ 95% of runs.
- **Outcome:** lock-in is used as the E2 predictor only if it passes. If it fails, the intervention-informed policy uses a short switchback pre-phase instead, so **H3 survives a lock-in failure**. The failure itself is reported as a methods result.

### E1: Displacement and endpoints (H1, H2)
- **Pairs:** 4 target / co-runner pairs from {scalar, AVX2, AVX-512, pointer-chase, zstd compression, fixed `ffmpeg` encode, fixed `cargo build`}, pinned to **disjoint physical cores** via the SMT sibling map.
- **Conditions:** 4 pairs × 3 binding PL1 levels = **12 conditions**, plus an uncapped manipulation-check control for each pair.
- **Measurements:**
  - Power effect via switchback (≥ 12 pairs per condition).
  - Fixed-work energy via ≥ 6 randomized static-throttle and no-throttle runs to completion.
  - Co-runner throughput, frequency, package, core, uncore, and psys.
- Roughly 5–7 days of runs.

### E2: Decision regret (H3)
- **Mixes:** 10 held-out mixes of 3 processes, **drawn at random** from the component library by a pre-registered generator (not hand-picked, so they can't be rigged toward lock-in). 2 of the 10 are realistic: compile + browser replay + sync client; encode + chat app + browser.
- **Policies:**
  - **P_cpu:** largest CPU share.
  - **P_cyc:** largest cycle share (exploratory).
  - **P_int:** largest predicted saving from lock-in, or from a short switchback pre-phase if E0 failed.
- **Oracle split (avoids winner's curse):** each candidate action is measured on independent **oracle runs** to pick the best action. Policies decide from pre-phase data only. Regret is computed on fresh **evaluation runs**.
- **Regret** = (E_policy − E_best) / E_best, per mix, on the pre-registered endpoint for that mix (ΔP for continuous mixes, ΔE for finite ones). The **median across mixes** is the H3 statistic.
- Roughly 7–10 days.

### Secondary analyses (exploratory, labeled as such)
- **Package vs psys:** how often does the action preferred under package power differ from the one preferred under psys?
- κ dispersion across components (descriptive).
- Calibration of lock-in predictions against switchback outcomes.

### Statistics
- Primary tests are only H1–H3; everything else is exploratory, with no multiplicity-adjusted claims.
- Paired bootstrap CIs (10k resamples), seeded.
- Measurement noise (RAPL quantization, update jitter) is characterized in E0. Effects below it are reported as unresolved.

### Pre-registration and failure plan
- `experiments/PREREGISTRATION.md` (hypotheses, endpoints, thresholds, mix generator, exclusion rules) is committed before any E1/E2 data. Deviations are logged there.
- **Fallback paper if lock-in fails E0, or E1/E2 are inconclusive:** *"When process-level energy interventions fail: actuator dependence, power-budget displacement, and the limits of attribution-based advice."* It contains the validity map, the capped and uncapped outcomes, and the abstention rules the advisor adopts.

---

## 8. Reproducibility

- `make reproduce` downloads the archived `.wwr` dataset (with a DOI) and regenerates every number, table and figure in `report/`. The analysis environment is pinned in `analysis/uv.lock`.
- `avowatt lockin selftest` runs E0's known-signal test in 60s on any RAPL machine.
- `avowatt verify` lets any user rerun the switchback A/B on their own processes.

---

## 9. Testing (prioritized)

1. **Accounting:** a fork / burn / exit / reap workload checks for double counting. Also below-floor intervals, negative `U_gap`, guest/steal handling, and residual bounds.
2. **Conservation property tests,** including injected tiny wrap ranges.
3. **Topology fixtures** from real sysfs trees (this machine, Intel server with DRAM, AMD, multi-socket, psys-only, unknown relation). Also PowerLimits with both `intel-rapl` and `intel-rapl-mmio` present.
4. **Intervention:**
   - Estimator tests on synthetic signals with known ρ, drift, and cross-talk.
   - A bootstrap CI coverage simulation.
   - The placebo-code null.
   - A `SIGKILL` mid-run restore test for both actuators.
   - Restoration of PL1 limits after harness crashes.
5. **Lifecycle:** exit between reads, PID reuse behind held fds, exec mid-sample, `EACCES` as `NotObservable`.
6. **Untrusted input fuzzing:** the `stat` parser, the terminal sanitizer (escape sequences, OSC 52, bidi), the `.wwr` decoder, and protocol files.
7. **Action safety:** deterministic identity-mismatch injection plus a real fork-churn stress test.
8. **TUI** snapshot tests; golden JSON; CLI exit codes.
9. **Performance:** instruction-count gating plus a live `/proc` syscall-count benchmark.
10. **Environment (pairwise):** kernel (oldest supported, LTS, latest) × cgroup (v2, hybrid) × hidepid (0, 2) × namespace. Release-blocking: Ubuntu LTS and Fedora. Tested on 6.1+; the dev machine's 5.15 is supported best-effort.

---

## 10. Packaging and privilege

- `.deb` (glibc) and a static musl tarball. GitHub Releases with SHA-256 checksums, cosign signatures, and an SBOM.
- The install script is unprivileged.
- **RAPL read access** (opt-in): `sudo /usr/libexec/avowatt/setup-access`, a root-owned, package-installed helper. A udev rule on powercap `add` runs the root-owned `/usr/libexec/avowatt/powercap-grant`, which checks that the path resolves under `/sys/class/powercap/*/energy_uj`.
- **Threat model:** this reduces but does not eliminate the Platypus (CVE-2020-8694) side-channel risk. Not recommended on multi-tenant hosts.
- The main binary holds **no capabilities**. `verify` and lock-in act only on the user's own processes, or through a delegated cgroup. **Power-limit writes exist only in the experiment harness**, which runs as root, explicitly, and always restores.

---

## 11. Roadmap (designed, not built)

- A daemon with an authenticated socket, plus a localhost exporter.
- A wakeup-cost study using controlled A/B and eBPF `sched_wakeup` (lock-in can't remove wakeups).
- A learned action-selection policy trained on intervention outcomes, with leave-one-mix-out evaluation.
- Transferability of κ across co-runners; SMT placement effects.
- Cross-machine replication on 1–2 machines (replaces Atlas-lite).
- GPU attribution; energy budgets; Kubernetes; a signed apt repo.
- Collectors moved here from M1a and M1b when the rest shipped: PSS, schedstat and perf counters, tiered sampling threads, a sampling governor, psys and core energy, `cycles-v1` attribution. Each waits for a feature that needs it.

---

## 12. Milestones

| | Deliverable | Exit criterion |
|---|---|---|
| **M0** | Literature search (§2); Python pilot of E0, including the day-1 PL1 check | Gate passed, or the pivot decision is written down |
| **M1a** | Rust: registry, cheap collectors, recorder, lifecycle tests | Green |
| **M1b** | EnergyMeter, PowerLimits, accounting, `cputime-v1`, `doctor`, CLI | **Assignment minimum met** |
| **M2** | Actuator, switchback, `verify`, lock-in in Rust; TUI, advisor | Restore tests green; `verify` reproduces the M0 pilot |
| **M3** | Pre-registration committed, then E1 and E2 | `make reproduce` regenerates all results |
| **M4** | Advisor thresholds set from results; packaging; docs; report | Tagged release; report built from data |

---

## 13. Revision log

**Rev 1–4** (summary): honest energy framing; split between measurement and attribution; exact accounting with a signed residual; `ProcessRegistry` with dirfd identity; coverage; typed actions; a no-capabilities binary with root-owned helpers; lock-in introduced as a thesis.

**Rev 5** (three research critiques plus synthesis):

| Change | Source |
|---|---|
| Thesis changed from "is CPU-share accurate?" (a known answer) to **"does attribution-based advice choose the right action?"**, measured by **action regret** | All three critiques |
| H1 displacement under a verified binding PL1, with an uncapped manipulation check | All three; the strongest shared idea |
| H2 power vs energy-to-completion, with endpoints fixed per workload type and foreground/whole-work never substituted | Critiques 1 & 2 |
| Equivalence-style support/kill/inconclusive criteria with CIs | Critique 2 |
| Mixes drawn by a pre-registered random generator; oracle selection and evaluation on separate runs | **Added here.** Prevents rigged mixes and winner's-curse bias |
| Lock-in demoted from "measures each process's real power" to **a predictor** validated against switchback outcomes; ρ primary, κ descriptive | Critiques 2 & 3 |
| Post-treatment adjustment (controlling for other processes' utilization) removed | Critique 2 |
| E0 actuator-validity gate: cpu.max vs SIGSTOP, slot lengths, dose response, placebo codes; threshold relaxed to 20% | Critiques 2 & 3 |
| `cpu.max` period set to 10 ms (the default 100 ms period aligns with 100 ms slots) | Critique 2 |
| **H3 survives a lock-in failure** via the switchback pre-phase | **Added here** |
| Day-1 PL1 controllability check on both `intel-rapl` and `intel-rapl-mmio`, plus thermald handling; no simulated caps | Critique 2, plus the dev machine's MMIO interface |
| `PowerLimits` collector and regime-aware advisor; the experiments set the advisor's thresholds | Critiques 1 & 3 |
| `avowatt verify` (switchback A/B) as a user-facing feature | Critique 3 + the earlier "receipts" idea |
| psys as the key secondary endpoint; battery only for slow confirmation, never for lock-in | Critiques 1 & 2 |
| Wakeups removed from the lock-in thesis (wrong instrument); kept as roadmap and a heuristic rule | Critique 2 |
| Atlas-lite cut and replaced by an optional 1–2 machine replication; learned policy moved to roadmap | Critiques 2 & 3 |
| Microbenchmark ladder repurposed: validity workloads in E0, components in E1/E2, not a headline finding | Critique 3 (at equal CPU share, the ladder can't show mis-ranking) |

**Rejected or corrected from the critiques:**
- "Tiger Lake hybrid C-states" is wrong: Tiger Lake has no hybrid cores. It doesn't affect the design.
- "Run the target at half utilization via CPU affinity" doesn't work: affinity restricts where a process runs, not how much. `cpu.max` dose levels cover that.
- "~4 days" totals for full studies were optimistic. Durations here include repetitions and cooldowns.
- Citations offered by the critiques are kept as leads in §2 and verified in M0, not cited as fact.
