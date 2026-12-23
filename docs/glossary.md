# Glossary

The technical words used in the [README](../README.md), in plain language.

## Programs and Linux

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

## Power and energy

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

## Measuring and statistics

| Word | Meaning |
|---|---|
| Switchback | Alternating between doing something and not doing it, then comparing. |
| Lock-in | Pausing in a known rhythm and looking for that rhythm in the power readings. |
| Pseudo-random sequence | A pattern that looks random but can be reproduced exactly. |
| 95% confidence interval | A range for the answer. The method aims to contain the true value 95 times in 100. |
| Placebo | A run that only pretends to pause, so it should find no saving. |
| Co-runner | A second program running alongside the one being measured. |
| Heuristic | A rule of thumb that is useful but not proven for every case. |

## Security and building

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
