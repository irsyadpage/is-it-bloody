# Agent notes

Read [docs/goal.md](docs/goal.md), [docs/methodology.md](docs/methodology.md), and [docs/roadmap.md](docs/roadmap.md) before changing implementations or benchmarks.

## Goal

Measure whether Blood CLI tools are fast because of the Blood language, or because of strategy and engineering that another language can also use.

## Two implementations per tool

- Close port: `<tool>-rs-port`. Follow Blood's source and strategy as closely as the other language allows.
- Fast implementation: `<tool>-rs`. Same job and same stdout, then go as fast as that language reasonably can.

Both must be real programs. Do not wrap `rg`, `jq`, `sort`, or the Blood binary.

`bgrep-rs` is the fast `bgrep` implementation. `bgrep-rs-port` does not exist yet.

## Benchmark rules

- Same corpus, same job, `LC_ALL=C`, stdout through a pipe.
- Parity against the lane rival before timing: exit code and SHA-256 of stdout.
- Time each command as its own subprocess, monitor that PID, and report mean and standard deviation.
- Label every results column as Blood tool, rival, close port, or fast implementation.
- Do not claim a language result from the fast implementation alone.

## Current work

Stay on `bgrep` until the roadmap says otherwise. The next implementation focus is `bgrep-rs`.
