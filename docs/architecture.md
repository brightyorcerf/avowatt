# Architecture: `avowatt` — Linux Process Resource & Energy Profiler

**Revision 3.** Rev 2 incorporated one independent review; Rev 3 incorporates two more. §12 is the change log, with sources and the points I disagreed with.

---

## 1. Problem framing and positioning

Three measurement problems, one UX problem:

1. **CPU/memory/I/O attribution.** Solved territory (`/proc`, cgroups, `perf_events`). The work is low overhead, correct identity, and honest visibility, not new math.
2. **Energy.** The kernel exposes energy per RAPL *domain*, never per process. Per-process energy is always an **estimated attribution of measured energy**: domain energy, minus an idle floor, split by a versioned attribution model. RAPL does not see disks, SSDs, NICs, displays, or PSU loss, so the tool never claims to measure them.
3. **Recommendations.** Evidence-backed rules today. Don't over-build this.
4. **UX.** The thing people screenshot. A product, not a `top` clone.

**Prior art, and why this exists anyway.** It is a crowded space, and Rev 1 overclaimed novelty:

| Tool | What it does well | Where it sits |
|---|---|---|
| **powertop** | Per-process power estimates, wakeup accounting via tracepoints, its own calibration, tunable suggestions | Closest desktop prior art. Study its wakeup and calibration code before writing ours |
| **Scaphandre** | Rust, RAPL-based per-process attribution by CPU time, Prometheus exporter | Server/exporter-first |
| **Kepler** | eBPF + perf counters, trained power models, per-pod energy | Kubernetes-first |
| **PowerAPI / SmartWatts** | Learns per-machine models from perf counters against RAPL | Research middleware |

Calibration and per-process RAPL are not the differentiator. The bet is:
- **Accounting that adds up**, with baseline and unattributed energy shown as rows.
- **Validated error, published per model version.**
- **Recommendations that come with evidence.**
- **A desktop/developer UX that is a pleasure to use.**

Milestone 0 (§10) is reading those four codebases.

## 2. Non-functional requirements

| Requirement | Target | Notes |
|---|---|---|
| Sampler CPU overhead | Default budget 0.5% of one core, **enforced by a governor** that trades cadence and depth for budget and shows the trade in the UI | The per-process cost is measured in the M0 spike before any number is promised. A typical desktop with ~600 processes is the reference point, not a quiet VM |
| Memory | <30MB RSS steady state; tracked-process table capped (default 8,192) with LRU eviction of dead identities | The risk is identity-table growth under churn, not the ring buffers |
| Privilege | Fully functional unprivileged, **within what the kernel lets an unprivileged user observe**, and the UI says exactly what that is (§4.2). Energy watts need opt-in powercap access (§8). The main binary never holds capabilities | |
| Latency | Sample→render <200ms; rendering never blocks on `/proc` | Sampling runs on its own threads (§4.3) |
| Portability | Linux ≥5.4, x86_64 + aarch64. cgroups v2 for group features (v1/hybrid detected and reported) | |

## 3. High-level architecture

The pipeline is a fan-in around a per-tick frame, not a linear pipe:

```
   ┌────────────────────┐   ┌─────────────────────┐   ┌───────────────────┐
   │  ProcessRegistry    │   │  Collectors          │   │  EnergyMeter       │
   │  discovery, identity│──▶│  process / system /  │   │  RAPL domains,     │
   │  metadata, eviction │   │  group (typed        │   │  battery, trust    │
   └─────────┬──────────┘   │  metric descriptors) │   └─────────┬─────────┘
             │              └──────────┬──────────┘             │
             ▼                         ▼                          ▼
   ┌──────────────────────────────────────────────────────────────────────┐
   │  Aggregator → TickFrame (immutable, versioned per tick)                 │
   │  counters→rates (generic, from descriptors) · windows · observability   │
   └──────────────┬───────────────────────────────┬─────────────────────────┘
                  ▼                               ▼
   ┌──────────────────────────┐      ┌───────────────────────────────┐
   │ EnergyModel (versioned)   │─────▶│ Scorer → Rules (declared reqs) │
   │ cputime-v1 default        │      │ → Recommendations + typed      │
   │ perf-v1 experimental      │      │   Actions                      │
   └──────────────────────────┘      └───────────────┬───────────────┘
                                                      ▼
                         Snapshot published via ArcSwap (one writer, N readers)
                                                      │
                ┌─────────────────────────────────────┼─────────────────────┐
                ▼                    ▼                ▼                     ▼
           TUI (ratatui)      CLI / --json      `record` (raw)     exporter (daemon)
```

**Core rules of the design:**
- `avowatt-core` is a library with no UI dependency. Frontends stay thin.
- **Measurement is separated from attribution.** `EnergyMeter` answers "how many joules did each domain use?" `EnergyModel` answers "how do we split the dynamic part?" Models are swappable, versioned, and validated independently.
- **Raw is stable, derived is not.** The raw record format (measurements only) is versioned and kept compatible from 0.1. Derived output (attributions, scores, the JSON schema) is explicitly unstable through 0.x and frozen at 1.0, after the model is validated. This keeps users' recorded data and calibration runs valid across model changes, because derived numbers can be recomputed from raw.
- **"Extension points," not "plugins."** Collector, EnergyModel and Rule are in-tree traits. Adding one means recompiling. No dynamic loading is planned.

## 4. Component design

### 4.1 ProcessRegistry — discovery, identity, lifecycle

This component owns the process list. Collectors never enumerate processes themselves.

- **Identity** = `(pid, start_time)`. `start_time` is field 22 of `stat`.
- **Parsing `stat`.** Field 2 (`comm`) is process-controlled and can contain spaces and `)`. The parser splits at the **last** `)` and indexes fields from there. This is the classic `/proc` parsing bug and it gets a fuzz target.
- **Reuse-safe reads.** All per-process reads go through a directory fd on `/proc/<pid>` using `openat()`. That fd stays bound to the original task: after exit and PID reuse, reads through it fail with `ESRCH` and never return the new task's data. `stat` is read first through the fd and its `start_time` checked against the known identity.
- **Held fds (optimization, gated on M0 measurement).** For tracked processes, keep the cheap-tier file fds (`stat`, `statm`, `io`) open and re-read them with `pread(…, 0)`, which regenerates seq_file contents. This avoids path lookup and open/close per tick. It costs about 3 fds per process, so the soft `RLIMIT_NOFILE` is raised to the hard limit at startup. When fd headroom is low, the registry falls back to per-tick `openat`. Held fds are reuse-safe for the same reason dirfds are.
- **Identity change resets counter baselines.** A new `(pid, start_time)` never computes deltas against the old identity's counters.
- **Process classes:**
  - Kernel threads (`PF_KTHREAD` in `stat` flags) are aggregated into a **"kernel"** row.
  - Zombies are skipped.
  - avowatt shows **itself** as a pinned **"avowatt (self)"** row. That's more honest than hiding it, and it matches the overhead footer.
- **Metadata.** `cmdline`/`exe`/`uid`/cgroup are read at discovery and refreshed only when `comm` changes (exec), not every tick.
- **Eviction.** Dead identities are kept until they leave the longest active window (default 5 min), then evicted. A hard cap on the tracked table uses LRU-by-last-activity.
- **Namespaces.** Inside a container without `--pid=host` the tool sees only container PIDs. `doctor` reports this.

### 4.2 Metric model, collectors, and observability

**Typed metric descriptors.** Each collector declares what it emits, and the aggregator computes rates generically from that. A new metric doesn't touch aggregator code.

```rust
enum MetricKind { Counter { wraps_at: Option<u64> }, Gauge }
struct MetricDesc { id: MetricId, kind: MetricKind, unit: Unit, tier: Tier }

trait ProcessCollector: Send {
    fn describe(&self) -> &[MetricDesc];
    fn sample(&mut self, proc: &ProcHandle, out: &mut ProcRow) -> Result<(), ProcError>;
    fn probe(&mut self) -> Availability;      // re-run on resume, every 60s, and on SIGHUP
}
trait SystemCollector: Send { fn describe(&self) -> &[MetricDesc]; fn sample(&mut self, out: &mut SysRow) -> Result<()>; fn probe(&mut self) -> Availability; }
trait GroupCollector:  Send { fn describe(&self) -> &[MetricDesc]; fn sample(&mut self, out: &mut GroupRows) -> Result<()>; fn probe(&mut self) -> Availability; }

enum ProcError { Gone, NotObservable(Reason), Transient }   // per-process, never fails the tick
enum Availability { Full, Degraded(Reason), Unavailable(Reason) }  // per-collector
```

`ProcRow` is columnar storage keyed by `MetricId`. Absent values are stored as an explicit `Missing(reason)`, never as zero.

**Collectors:**

| Collector | Tier | Source | Notes |
|---|---|---|---|
| `CpuCollector` | Cheap | `stat` | utime/stime (whole thread group) + cutime/cstime (reaped children → parent). Converted with `sysconf(_SC_CLK_TCK)`, never a hardcoded 100. Tick-quantized (10ms at USER_HZ=100): fine for ranking, too coarse for low-CPU rules (see Rules) |
| `MemCollector` | Cheap: `statm` (RSS) · Expensive: `smaps_rollup` | | Expensive tier gives **PSS** (fair share: who holds memory), **USS** = Private_Clean+Private_Dirty (what closing it would roughly free), and **SwapPss**. The UI labels each one for what it means |
| `IoCollector` | Cheap | `io` | `read_bytes`/`write_bytes`/`cancelled_write_bytes`. Writeback is often charged to `kworker`/`jbd2`, so this is documented as approximate. Missing without `CONFIG_TASK_IO_ACCOUNTING` → `Unavailable` |
| `ThreadSchedCollector` | Expensive | `task/*/schedstat`, `task/*/status` | **Per-thread**, because `/proc/<pid>/status` context-switch counters and `/proc/<pid>/schedstat` cover the leader thread only. Gives ns-resolution CPU time and run counts. Runs only for rule candidates and top-N. If schedstat reports zeros (config dependent), falls back to tick-based CPU |
| `PerfCollector` | Expensive | `perf_event_open` | cycles, instructions, LLC misses. Only within existing permissions (`perf_event_paranoid`; own processes). **No capability is granted for it.** Feeds the experimental model only |
| `GpuCollector` | Expensive | `/proc/<pid>/fdinfo/*` DRM client usage stats (`drm-engine-*`) | Per-client GPU engine time on drivers that expose it (i915/xe/amdgpu/msm and others). Driver for the graphics energy domain |
| `RaplMeter` | System | powercap sysfs | See §4.4 |
| `BatteryMeter` | System | `/sys/class/power_supply/BAT*/power_now` (or `current_now × voltage_now`) | World-readable. A **measured whole-platform** power source on laptops while discharging |
| `CpuTotalsCollector` | System | `/proc/stat`, `/sys/devices/system/cpu/online` | Total CPU time (for the unattributed bucket); online CPUs for normalization under hotplug |
| `EnvCollector` | System | `mountinfo`, `cpuinfo` flags, `/sys/fs/cgroup`, uname | hidepid, `hypervisor` flag, cgroup version, container detection |
| `CgroupCollector` | Group | cgroup v2 `cpu.stat`, `memory.current`, `io.stat` | `cpu.stat` includes exited tasks, so it catches churn within a cgroup |

**Observability is a first-class output.** Unprivileged users can read other users' `stat`/`statm`, but `io`, `smaps_rollup`, DRM fdinfo and perf counters need ptrace-read access to the target (same UID, or `CAP_SYS_PTRACE`). Under `hidepid=2`, other users' processes are invisible altogether. So:
- Each column carries **observed coverage**, e.g. `I/O: visible for 41% of CPU time`. It appears in the column header and in JSON.
- Shares are never silently normalized over a visible subset. Invisible activity flows into the **unattributed** row, which is why that row exists.
- The default energy model (§4.4) is driven by CPU time from `stat`, which is readable for all visible processes. That's a deliberate choice: it keeps energy attribution complete for the common unprivileged case.

### 4.3 Sampling, threading, clocks, governor

- **Threads.** The cheap-tier sampler runs on its own thread at 1Hz. The expensive tier runs on a separate worker thread, so a stalled `smaps_rollup` read (it takes the target's `mmap_lock`) can't delay the cheap tier. Render loops only read the latest published `Snapshot` via `ArcSwap`. There is one writer, readers never see a torn frame, and nothing is "lock-free-ish."
- **Clocks.** Every delta uses measured `CLOCK_MONOTONIC` intervals, not a nominal 1s. **Suspend detection:** if `CLOCK_BOOTTIME − CLOCK_MONOTONIC` grows, the interval spanned a suspend. That interval is discarded for rates and energy, and availability is re-probed.
- **Time alignment.** RAPL/battery are read at the start and end of each cheap sweep. Per-process deltas are associated with the interval between consecutive sweep midpoints. The alignment error is bounded by sweep duration / interval and reported by `doctor`.
- **Governor.** The sampler measures its own CPU time each tick. When over budget it reduces in this order: expensive-tier N → expensive-tier cadence (5s → 30s) → cheap-tier cadence. The footer shows the current mode (`sampler 0.3% · 1Hz · deep top-40/5s`).

### 4.4 Energy: measurement and attribution

#### 4.4.1 EnergyMeter (measurement)

- **Domain hierarchy, no double counting.** sysfs nesting does not equal energy containment.
  - `core`/`uncore` are *subsets* of `package`.
  - `dram` sits under the package in sysfs but is *not* included in package energy.
  - `psys`, where present, covers package, DRAM, and more of the platform.
  - The meter therefore reports `package` and `dram` as additive, with `core`/`uncore` as breakdowns of package and `psys` as a separate platform view. It never sums across these relationships.
- **Multi-socket.** Packages are summed. Attribution in v1 uses global shares, since cheap per-socket placement history isn't available. Documented limitation; eBPF fixes it later.
- **Wraparound** via `max_energy_range_uj`.
- **Stuck/clamped counters:** no advance over N busy ticks → `Unavailable(stuck)`.
- **Hypervisor:** RAPL is untrusted by default when the `hypervisor` flag is present.
- **Battery:** `power_now` while `status=Discharging`. It's whole-platform and noisy (display brightness, radios), so it's used for the **system headline**, not for per-process attribution.

#### 4.4.2 EnergyModel (attribution) — a versioned boundary

```rust
trait EnergyModel {
    fn id(&self) -> ModelId;                       // e.g. "cputime-v1"
    fn requires(&self) -> Requirements;            // metrics + domains needed
    fn attribute(&self, frame: &TickFrame, meter: &DomainEnergy) -> Attribution;
}
```

Every attributed value carries `model_id`, and every model ships with a **validation report** (§7) stating its measured error on held-out workloads. A model is promoted to default only by evidence.

**`cputime-v1` (default).** The boring, defensible baseline, the same family as Scaphandre's approach:

```
for each additive domain d ∈ {package, dram}:
    E_d_dyn = max(0, E_d − idle_floor_d)
    process_energy_d(p) = E_d_dyn × cpu_time(p) / Σ cpu_time(all, incl. unattributed)
graphics (uncore/PP1, if present and DRM stats available):
    split by GPU engine time instead of CPU time, carved out of package first
```

**`perf-v1` (experimental, opt-in).** Package split by cycles, DRAM by LLC misses, the approach Kepler and PowerAPI take. It accounts for frequency and memory-boundness better than CPU time, and it fixes nothing about hybrid P/E cores. It becomes the default only if its validation report beats `cputime-v1` on held-out workloads.

**Common to all models:**
- **Idle floor** is never attributed by default. It is a **"system baseline"** row.
  - Sources, in order: a calibrated value (§5.3); a first-run idle probe; a trailing-24h p5 in daemon mode.
  - `--attribute-baseline` exists for chargeback use.
- **Unattributed** = `/proc/stat` CPU time − Σ observed processes − Σ reaped-child deltas. It covers short-lived processes, hidden processes, and IRQ time charged elsewhere. It's a row, and it receives its share.
- **No I/O energy term, no PSS term.** RAPL doesn't see devices, and resident size doesn't predict DRAM power.
- **Documented limits:**
  - Hard-IRQ time is charged to whichever task was running; softirq often lands on `ksoftirqd`.
  - Writeback is charged to kernel threads.
  - Hybrid cores make a CPU-second cost differ by core type.
- **Conservation invariant:** Σ processes + kernel + self + unattributed + baseline = measured domain energy, every interval. It's tested (§7) and shown as a footnote in `explain`.

#### 4.4.3 Energy sources and what the UI shows

| Source | System headline | Per-process energy column |
|---|---|---|
| **RAPL (trusted)** | Measured package+DRAM watts, baseline vs dynamic | Shown in joules/watts, labeled with `model_id` |
| **Battery only** (laptop, no RAPL access) | Measured platform watts (while discharging) | **Hidden.** Per-process energy would be CPU share with a unit attached |
| **None** | "No energy sensor" | **Hidden.** The CPU column already is the ranking. No TDP model, no invented error bars |

The type system enforces this. Model output is `Attributed<Joules>`, which carries `source` and `model_id`. With no measured source, there is no `Joules` value to produce. Scorers and history comparisons refuse to combine values from different sources or models without an explicit, visible conversion. The fleet and history features depend on that.

### 4.5 Scoring

Normalized composite score with user-configurable weights. It's a convenience, not a claim, and every dimension is independently sortable. Scores are invariant under permutation of the process list (tested).

### 4.6 Rules and actions

```rust
trait Rule: Send + Sync {
    fn id(&self) -> &'static str;
    fn requires(&self) -> Requirements;      // metrics, min window, coverage
    fn evaluate(&self, w: &Window) -> Vec<Recommendation>;
}
```

A rule with unmet requirements is listed as **inactive, with a reason** (`explain --rules`).

**Rules, specified correctly this time:**
- **Idle-but-resident.**
  - Trigger: USS > X MB, CPU < 0.5% over ≥ 10 min (tick quantization makes shorter windows noise), no block I/O.
  - Message: "closing would free ≈ USS." PSS is never presented as reclaimable.
- **Spin loop.**
  - Trigger: high CPU with ~zero **voluntary** context switches **summed across threads**, from the expensive tier.
  - It means the process "never blocks." Nonvoluntary switches are ignored because preemption causes them anyway. Syscall counts are not observable from `/proc`, and the rule doesn't claim them.
- **Polling storm.**
  - Trigger: high per-thread run count (`schedstat`) at low CPU, meaning the process wakes often and does little, which keeps cores out of deep C-states.
  - True wakeup attribution needs tracepoints, so it moves to the eBPF milestone.
- **Restart loop.** Repeated short-lived identities with the same `exe`, or a high child-reap rate on one parent.
- **Thermal correlation** *(stretch)*.

**Actions are typed, not shell strings:**
```rust
enum Action { Signal { target: Identity, sig: Signal }, Renice { target: Identity, nice: i32 }, CgroupFreeze { path: CgroupPath } }
```
- Execution opens a **pidfd**, re-verifies `start_time` through it, and uses `pidfd_send_signal`. A PID recycled between render and `--apply` gets nothing.
- No command line is ever built from `comm`/`cmdline` and handed to a shell. Any displayed "equivalent command" is rendered with argv quoting, for display only.
- `--apply` requires `--yes` and only targets processes the user could signal anyway.

## 5. Interfaces

### 5.1 CLI
```
avowatt top                      # live TUI
avowatt top --once --json        # scripting (schema unstable in 0.x, versioned)
avowatt record -o run.wwr        # raw measurements only: per-process features, RAPL, battery, manual wall readings
avowatt replay run.wwr --model perf-v1   # recompute derived numbers from raw with any model
avowatt report --since 10m
avowatt explain <pid> | --rules
avowatt validate                 # run the attribution validation protocol (§7) on this machine
avowatt calibrate                # idle floors + outside-RAPL residual with a wall meter
avowatt doctor                   # sources, trust, coverage, hidepid, cgroups, alignment error, model in use
avowatt debug capture            # sanitized /proc+/sys snapshot for bug reports
avowatt setup-access             # prints/applies the opt-in powercap grant (§8)
```

### 5.2 TUI (`ratatui`) — visual design
- Dark-first and restrained. Energy has its own amber→red channel, distinct from CPU (blue) and I/O (green).
- 5-minute sparklines on every row.
- **Headline panel:** measured system power (baseline / dynamic), **source + model badge** (`RAPL · cputime-v1`), and the top-3 recommendations.
- **Pinned synthetic rows**, visually distinct from processes: *system baseline*, *unattributed*, *kernel*, *avowatt (self)*. Together they visibly add up to the measured total.
- **Coverage in column headers** (`I/O ⓘ 41%`), plus a banner under `hidepid`.
- The footer shows sampler overhead and governor mode.
- **Untrusted text is sanitized before rendering.** Process names and cmdlines are process-controlled and can carry terminal escape sequences (title changes, OSC 52 clipboard writes). C0/C1 controls and bidi overrides are stripped or replaced before anything reaches the terminal.
- Keys `? / s e`, borrowed from `btop`/`bottom`.

### 5.3 Calibration (`calibrate`)

Requires a wall meter. It produces per-domain **idle floors** and the **outside-RAPL residual** (wall − RAPL: PSU loss, storage, display, fans), reported as *platform overhead*. It fits no attribution weights; that is the job of `validate` and the model reports.

**Protocol rules:**
- Stages are long enough to absorb smart-plug lag, and they're aligned by explicit transition markers.
- Laptops must be either discharging, with `power_now` as the reference, or at 100% charge, because charging confounds wall readings.
- Raw stage data is saved in `.wwr` format, so a model change never invalidates a user's calibration run.

### 5.4 Export
- `.wwr` raw records: versioned and kept compatible from 0.1. This is the long-lived artifact.
- JSON: every energy value carries `source`, `model_id`, and coverage. The schema is unstable until 1.0.
- Prometheus `/metrics`, daemon mode only, opt-in, **binds 127.0.0.1 by default**. Labels include `source` and `model_id` so dashboards can't mix them.

### 5.5 Sampler/frontend split
Two frontends sampling at once (TUI + exporter) means double overhead and inconsistent numbers.
- **≤0.x:** frontends embed the sampler.
- **1.x:** `avowattd`, the unprivileged sampler daemon, publishes snapshots over a unix socket. `top` attaches to it if the socket exists and falls back to in-process sampling if not.

The `Snapshot` is already an immutable value, so this is a transport change, not a redesign.

## 6. Tech stack

**Rust.** Overhead is dominated by syscalls and kernel-side proc text generation, which no language changes, and GC pauses are not a real issue at this heap size. Rust is chosen for these reasons instead:
- A single static binary with no runtime.
- Small, predictable memory.
- Typed modeling (`Attributed<Joules>`, typed actions) catches the errors that matter here.
- `ratatui` is the best TUI toolkit available.

Supporting crates: `clap`, `serde`, `arc-swap`, `tracing`, `perf-event2`/raw `perf_event_open`, `rustix` for `openat`/`pidfd`.

**M0 spike (Python, throwaway, 2–3 weeks).** Run on an Intel laptop, an AMD desktop, and an ARM board, each with a wall meter, plus a hybrid-core Intel machine if available.
- Implement `record` first, including perf counters, RAPL per domain, and battery.
- Measure per-process sampling cost on real `/proc`: open/read/close vs held-fd `pread`, and `smaps_rollup` cost on browsers and JVMs. This sets the real NFR numbers.
- Run the validation protocol (§7) for `cputime-v1` vs `perf-v1`.
- Measure the outside-RAPL residual and the typical unattributed fraction.
- Output: `docs/energy-methodology.md` with real numbers. If CPU-time attribution is good enough for the target workloads, that is a publishable result.

## 7. Testing strategy

| Layer | Approach |
|---|---|
| **Unit** | Collectors read from an injectable root (`ProcFs::at(path)`), so fixture trees in `tests/fixtures/` replace `/proc` and `/sys` completely. These tests are environment-independent; real-environment variance is covered by the matrix below |
| **Lifecycle/contract** | Exit between `stat` and `io`; PID reuse behind a held fd; exec mid-sample (`comm` changes); zombies; kernel threads; `EACCES` → `NotObservable` (never zero); partial reads. One bad process never fails a tick |
| **Invariants (`proptest`)** | **Energy conservation** every interval; counter wraparound at random points; identity change resets baselines; permutation invariance of scores; no NaN/Inf/negatives; zero-length intervals |
| **Untrusted-string safety** | Fuzz and property-test the sanitizer with escape sequences, OSC 52, bidi overrides, invalid UTF-8, and huge cmdlines, in both TUI and JSON output. `comm` containing `) (` and spaces goes through the `stat` parser |
| **Action safety** | Typed actions never reach a shell; `--apply` without `--yes` is refused; PID recycled between plan and apply → no signal sent (tested with a real fork/exit loop) |
| **TUI** | Snapshot tests with ratatui `TestBackend` across widths, themes, coverage states, and source states (RAPL / battery / none) |
| **CLI/schema** | Golden JSON per `schema_version`, `.wwr` read-compat tests for every past raw version, exit-code tests |
| **Differential** | CPU and RSS fields against `procps` on live systems |
| **Clocks** | Injected `BOOTTIME`/`MONOTONIC` discontinuities (suspend), CPU hotplug |
| **Performance** | Relative regression gating on instruction counts (`iai-callgrind`), which is stable on shared CI. **Absolute** budget checks run on a dedicated runner against live `/proc` with a real process farm (600 / 3,000 / 10,000 processes; 0 / 50 / 1,000 spawns/s) |
| **Soak** | 24h+ under churn on the dedicated runner: flat fd count, flat RSS, bounded identity table, correct RAPL wrap |
| **Environment matrix** | `virtme-ng`/QEMU across kernels 5.4/5.10/5.15/6.1/6.6/latest + distro kernels (Ubuntu with AppArmor, Fedora with SELinux enforcing, Alpine, Arch). Crossed with cgroup v1/hybrid/v2, hidepid 0/1/2, `perf_event_paranoid` levels, container vs host PID namespace, WSL2. Asserts `doctor` output and coverage, not just "no crash" |
| **Privilege matrix** | UID A observing UID B; unprivileged; powercap group granted; root. Asserts coverage numbers and that nothing is reported as zero when it is unobservable |
| **Real arm64 hardware** | Raspberry Pi 5 and Graviton. The no-RAPL path is the *main* path there. Emulation is fine for correctness, meaningless for performance |
| **Attribution validation** | **Solo vs co-located additivity**, on held-out real workloads (kernel compile, ffmpeg encode, pgbench, scripted browser session), never on calibration loads. Run each workload alone and measure its dynamic RAPL energy, which is ground truth because only it is active. Then run them in pairs and compare each one's attributed energy against its solo measurement. Wall-meter comparisons are used only at system level, with the calibrated residual model. Each model version publishes its error table |
| **Fleet field fixtures** | `debug capture` (sanitized, hashed names) → confirmed bugs become permanent regression fixtures |

**CI security.** RAPL and validation jobs run on a dedicated lab machine, scheduled or on protected branches only. Fork PR code never runs on hardware that holds privileges.

## 8. Packaging, distribution, privilege, supply chain

**Artifacts**
- **Distro packages** (`.deb`, `.rpm`, AUR) are built **against glibc**, so NSS works and SSSD/LDAP users resolve to names.
- A **static musl** tarball is the universal fallback. It's documented to show numeric UIDs where `/etc/passwd` doesn't have the user.
- Both `x86_64` and `aarch64`.
- A **signed apt/rpm repository**, so there's an update channel rather than one-off downloads.
- **Supply chain:** checksums plus cosign (keyless) signatures on every release artifact; SBOM via `cargo-cyclonedx`; build provenance via GitHub artifact attestations.
- **Install script:** installs unprivileged to `~/.local/bin`. Privileged setup is never bundled into `curl | sh`; it's a separate, explicit `sudo avowatt setup-access`.

**Privilege model.** The main binary never holds capabilities. Most of the tool parses process-controlled data, and a privileged parser is a disclosure primitive waiting for a bug.

| Need | Mechanism | Notes |
|---|---|---|
| RAPL `energy_uj` (root-only since the Platypus fix, CVE-2020-8694) | **Opt-in** udev rule on `SUBSYSTEM=="powercap", ACTION=="add"` that runs a tiny script to `chgrp avowatt` + `chmod g+r` the zone's `energy_uj`. udev `GROUP`/`MODE` keys only apply to device nodes, hence `RUN`. Fires on every boot and on module reload | **Threat model in `setup-access` output and docs:** group members regain access to a power side channel that can leak secrets from other processes at high sampling rates. Fine on single-user machines; **not recommended on multi-tenant hosts** |
| Multi-tenant hosts *(1.x)* | `avowatt-energyd`: a tiny privileged helper (only reads powercap; ~200 LOC; systemd-hardened) that serves **≥1s-averaged, quantized** energy over a unix socket | Useful for profiling, useless for a side-channel attack. Unprivileged clients use it instead of sysfs |
| Other users' `io`/`smaps`/fdinfo | Not granted by default. Unprivileged users see coverage % instead | Seeing everything requires `CAP_SYS_PTRACE` |
| Host-wide daemon / exporter / k8s | `avowattd` runs as a dedicated system user with `AmbientCapabilities=CAP_SYS_PTRACE` + group powercap access, plus systemd hardening (`NoNewPrivileges`, `ProtectSystem=strict`, `SystemCallFilter`, `RestrictAddressFamilies=AF_UNIX AF_INET`) | **Stated plainly:** host-wide observation is a privileged component. In Kubernetes it's a privileged DaemonSet with `hostPID` and `/sys/class/powercap` mounted, like Kepler and Scaphandre |
| perf counters for the experimental model | Within existing `perf_event_paranoid` permissions only | No `CAP_PERFMON` on the binary. Revisit only if `perf-v1` earns default status, and then via the daemon |

`CAP_SYS_RAWIO`, MSR access, `CAP_DAC_READ_SEARCH`, and file capabilities on the main binary are all **not used**.

## 9. Documentation

- `README.md`: a 30-second quickstart, the screenshot, and the **source/model badge explained** above the fold.
- `docs/energy-methodology.md`: domains, per-model formulas, baseline, unattributed, conservation, limits, and **each model's validation table**.
- `docs/security.md`: the privilege table, the Platypus threat model, the action-safety design, the terminal sanitization.
- `docs/prior-art.md`: an honest comparison with powertop, Scaphandre, Kepler, and PowerAPI.
- `docs/architecture.md` (this document); man pages from `clap`; `CONTRIBUTING.md` documenting the four extension points (collectors, EnergyModel, Rule, Action).

## 10. Milestones and roadmap

| Milestone | Contents | Exit criterion |
|---|---|---|
| **M0** | Prior-art reading; Python spike: `record`, cost measurement, validation of `cputime-v1` vs `perf-v1` | Methodology doc drafted with real error numbers; NFR numbers set from measurement |
| **M1** | Rust core: registry, collectors, meter, `cputime-v1`, `record`/`replay`, `doctor`, `top --once --json` | Conservation + lifecycle + privilege matrix green |
| **M2** | TUI, rules, typed actions | Snapshot tests; action-safety tests; dogfooded for 2 weeks |
| **M3** | Packaging, signed repo, supply chain, docs | **1.0:** JSON schema frozen; default model's validation table published |
| **1.x** | `avowattd` + exporter, `avowatt-energyd`, eBPF exit/wakeup accounting (daemon mode), `perf-v1` promotion if earned | |
| **2.x** | k8s DaemonSet, web dashboard, scheduled reports, GUI, research device-energy models calibrated against the outside-RAPL residual | |

---

## 12. Revision log

**Rev 2** (Review 1): removed the I/O energy term; per-domain attribution; idle-floor subtraction; relative-only degraded mode; split collector traits; dirfd reads; unattributed row; adaptive sampling; hidepid/cgroup/RAPL-variance testing; correct privilege mechanisms; Platypus threat model.

**Rev 3** (Reviews 2 and 3):

| Point | From | Disposition |
|---|---|---|
| Energy attribution needs a versioned model boundary, separated from measurement | R2 | **Adopted.** `EnergyMeter` / `EnergyModel` split; models carry ids and validation reports |
| CPU-time is the defensible default; multi-factor should be experimental until validated | R2 | **Adopted.** This reverses Rev 2, which made perf the high-confidence default. `cputime-v1` is default; `perf-v1` is promoted only by evidence |
| CPU time is the wrong unit (frequency/IPC) | R3 | **Partly adopted.** True, which is why `perf-v1` exists. It isn't the default until validation shows it helps, and it has visibility problems unprivileged |
| RAPL domain hierarchy, double counting, psys, multi-socket, time alignment | R2 | **Adopted** (§4.4.1, §4.3) |
| Battery `power_now` as an unprivileged measured source | R3 | **Adopted.** Used for the system headline only, because it's whole-platform and noisy |
| Degraded-mode ranking adds nothing over the CPU column | R3 | **Adopted.** The per-process energy column is hidden without RAPL. Rev 2's "relative index" was CPU% renamed |
| Confidence must be a type, not a label | R3 | **Adopted.** `Attributed<Joules>` with source + model; no Joules without a measured source |
| `Sample` undefined; counters vs gauges | R2, R3 | **Adopted.** Typed `MetricDesc` with kinds; generic rate computation |
| Missing process discovery/identity component; eviction; tracked-table cap | R2, R3 | **Adopted.** `ProcessRegistry` |
| Torn snapshots; "lock-free-ish" is not a design | R2, R3 | **Adopted.** Immutable per-tick `Snapshot` via `ArcSwap`; separate sampler threads |
| Pipeline is a fan-in, not linear | R2 | **Adopted.** Diagram redrawn |
| Sampler/UI split; double sampling | R3 | **Adopted, phased** (§5.5) |
| "Plugins" overstated | R2, R3 | **Adopted.** Called extension points now |
| `stat` `comm` parsing hazard; baseline reset on identity change; `USER_HZ`; hotplug normalization | R2 | **Adopted** |
| `EACCES` ≠ gone; unprivileged visibility silently skews shares | R2, R3 | **Adopted.** `NotObservable`, coverage %, unattributed row. The default model uses only universally readable `stat` |
| `status`/`schedstat` per-process counters cover the leader thread only; no wakeups/syscalls in `/proc` | R3 | **Adopted.** Per-thread expensive tier; rules re-specified; wakeups deferred to eBPF |
| Tick quantization makes low-CPU rules noise | R3 | **Adopted.** Longer windows; ns schedstat for candidates |
| Suspend/clock handling | R3 | **Adopted** |
| PSS not reclaimable; USS; SwapPss | R2 | **Adopted** |
| `--apply` hits recycled PIDs; shell strings are an injection surface | R3 | **Adopted.** Typed actions, pidfd + re-verify, no shell |
| Terminal escape injection via process names | R3 | **Adopted.** The single most important security catch in either review |
| Keep fds open + `pread` | R3 | **Adopted as a measured optimization**, with fd-budget fallback |
| smaps stalls on `mmap_lock`; reads on own thread | R3 | **Adopted** |
| Rust justified by GC pauses is the wrong argument | R3 | **Adopted.** Rationale rewritten |
| Absolute CI overhead gates will flake | R2, R3 | **Adopted.** Instruction-count gating + dedicated runner |
| Wall-vs-RAPL validation is incoherent; in-sample validation is circular | R2, R3 | **Adopted.** Solo-vs-co-located additivity on held-out workloads (my addition); wall used only at system level |
| Soak, churn, TUI snapshot, golden schema, differential, permission matrix, SELinux/AppArmor/WSL2, real arm64 | R2, R3 | **Adopted** |
| Self-hosted privileged runner + fork PRs | R3 | **Adopted.** Lab machine, protected/scheduled only |
| udev `MODE` doesn't apply to sysfs attributes | R3 | **Adopted.** Also switched from Rev 2's tmpfiles rule to udev `RUN`, because a boot-time tmpfiles rule can race the RAPL module loading |
| `setcap` on the main binary is the wrong boundary | R2, R3 | **Adopted, went further.** The main binary holds no capabilities at all, including Rev 2's `cap_perfmon` |
| musl breaks NSS | R3 | **Adopted.** glibc distro packages; musl tarball as fallback |
| `curl \| sh` would be a root installer | R3 | **Adopted.** Unprivileged install; privileged setup separate |
| Signing, signed repo, SBOM, provenance | R2, R3 | **Adopted** |
| Exporter must bind localhost | R2 | **Adopted** |
| Container/k8s is a privileged component; say so | R2, R3 | **Adopted** |
| Calibration regression is statistically broken | R3 | **Already moot in Rev 2** (no weights fitted). Rev 3 adds plug lag, transition markers, and the charging confound |
| Freeze data model before validation = 6-month risk; build the recorder first | R3 | **Adopted.** `.wwr` raw format stable, derived schema unstable until 1.0, `replay` recomputes; M0 builds `record` first |
| Prior art; novelty overclaimed | R3 | **Adopted.** §1 table, `docs/prior-art.md`, M0 reading |

**Where I disagreed or refined:**
- *R2: "ptrace_scope=1 on Ubuntu blocks other users' `io`/`smaps`."* The effect is real, the cause is misattributed. Yama's `ptrace_scope` only governs ptrace *attach*. Reading `/proc/<pid>/io` is gated by the ptrace read-mode access check: same UID, or `CAP_SYS_PTRACE`. The fix is the same; the test matrix varies UIDs rather than `ptrace_scope`.
- *R3: "Fixture tests won't run identically in CI containers."* Unit tests read from an injected root, not `/proc`, so they are environment-independent by construction. The concern is right for integration tests, which is what the VM/container matrix is for.
- *R3: `pidfd_open` + re-check `start_time` after the last read, for reads.* A `/proc/<pid>` dirfd (or held file fds) is stronger for reads, since every read is bound to the original task and there is no window. pidfd is the right tool for *signaling*, and it's used there.
- *R3: "Don't publish a JSON schema until the model stabilizes."* Refined: publish the **raw** `.wwr` format early and keep it compatible; keep the derived schema unstable until 1.0. Users get durable data without the project committing to a premature model.

**Added beyond all three reviews:**
- DRM fdinfo GPU engine time as the driver for the graphics energy domain, which stops iGPU-heavy processes from being misattributed by CPU time.
- RAPL sysfs nesting ≠ energy containment (DRAM is nested but not included).
- Solo-vs-co-located additivity as the per-process ground-truth validation.
- The pinned *kernel* and *self* rows completing the conservation picture.
