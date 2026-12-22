# avowatt

A Linux profiler that finds which processes use the most CPU, memory, I/O and energy, recommends ways to save resources, and **tests whether its own advice is right**.

> **When a profiler tells you which process to stop, is it right?** On a power-limited laptop, stopping the top CPU consumer may save almost nothing: co-runners turbo into the freed power budget, and throttled jobs just finish later. avowatt measures what each action actually saves by randomized intervention.

**Status:** early prototype. `top` and `advise` work; the live view, packaging and interventions are not built yet. See [docs/architecture.md](docs/architecture.md).

```
cargo run -- top --sort cpu      # or mem, io, energy (energy needs root)
cargo run -- advise
```

## Core

- Per-process CPU, memory (RSS/PSS/USS) and I/O from `/proc`
- RAPL package energy with exact accounting: process rows, baseline, unattributed, signed residual
- Power-limit-aware recommendations
- CLI and TUI, tests, `.deb` package, documentation

## Research

- `avowatt verify`: randomized on/off A/B test of an action, with confidence intervals
- Lock-in measurement: a fast interventional predictor of savings
- Pre-registered experiments: power-budget displacement, power vs energy-to-completion, and the decision regret of "top consumer" advice
- `make reproduce` regenerates every result from published raw data
