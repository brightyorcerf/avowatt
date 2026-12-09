# avowatt

A Linux profiler that finds which processes use the most CPU, memory, I/O and energy, and recommends ways to save resources.

**Status:** design phase. See [docs/architecture.md](docs/architecture.md).

## Planned core

- Per-process CPU, memory (RSS/PSS) and I/O from `/proc`
- Measured package energy from RAPL (`/sys/class/powercap`), split across processes as an estimate
- Ranked output with evidence-backed recommendations
- CLI and TUI, tests, `.deb` package, documentation

## Roadmap

1. Core profiler
2. Engineering polish (CI, fuzzing, benchmarks, signed releases)
3. Research layer (raw recorder, validation, lock-in measurement, verified savings)
4. Extras (Atlas-lite multi-machine dataset, futile-work detector, energy budgets)
