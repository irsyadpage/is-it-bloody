# is-it-bloody

Blood publishes a CLI suite — `bgrep`, `bfd`, `bjq`, `bawk`, `bdiff`, `bwc`, `bsed`, `bsort`, `bdu`, and `bhash` — and reports that those tools beat established programs written in C, C++, or Rust.

This repository asks a narrower question:

**When a Blood tool is faster, is that because of the Blood language, or because of the way the tool is written?**

A language claim is hard to check from a headline number alone. Two programs can differ in search strategy, I/O, threading, and output formatting. This repository therefore builds two real programs for each Blood tool.

## Two implementations

| Role | Example name | What it does |
|---|---|---|
| Close port | `bgrep-rs-port` | Follow Blood's implementation as closely as Rust allows |
| Fast implementation | `bgrep-rs` | Do the same job, then go as fast as Rust reasonably can |

Both must print the same bytes as the usual rival. Neither may wrap `rg`, `jq`, or the Blood binary.

The close port asks whether Blood's strategy needs the Blood language. The fast implementation asks whether Blood is required to reach that speed. The full statement of the goal is in [docs/goal.md](docs/goal.md).

## What is in this repository

1. **Implementations.** Rust programs for each completed lane. The first of those is `bgrep-rs`, the fast `bgrep` implementation. It is a real search tool, not a wrapper around ripgrep.
2. **Benchmark.** The `bench/` directory rebuilds Blood's published corpus, checks that every tool prints the same bytes, and only then records timings.

`bgrep` is the first lane in progress. It has a close port, `bgrep-rs-port`, and a fast implementation, `bgrep-rs`. The other nine CLI-suite tools are listed in [docs/suite.md](docs/suite.md). The order of work is in [docs/roadmap.md](docs/roadmap.md).

## Current answer, for `bgrep` only

On one Linux machine, after stdout matched ripgrep, the fast implementation `bgrep-rs` was at least as fast as both ripgrep and Blood `bgrep` on the nine search workloads used here.

The close port matched the same output and, on the 50 MB log, Blood's streaming memory shape. This first close port did not match Blood `bgrep`'s speed on every row.

The other Blood tools have not been measured here yet.

Read the caveats before quoting the table:

- [docs/goal.md](docs/goal.md) — the question and the two implementations
- [docs/bgrep/results.md](docs/bgrep/results.md) — numbers, machine, and limits
- [docs/bgrep/results-fast-vs-blood-2026-12-27.md](docs/bgrep/results-fast-vs-blood-2026-12-27.md) — fresh fast-versus-Blood run
- [docs/methodology.md](docs/methodology.md) — how a timing is accepted
- [docs/bgrep/implementation.md](docs/bgrep/implementation.md) — what `bgrep-rs` actually does
- [docs/roadmap.md](docs/roadmap.md) — what to build next

## Repository layout

```text
crates/bgrep-rs-port/  Close Rust port of Blood bgrep
crates/bgrep-rs/       Fast Rust implementation of the bgrep lane
bench/                 Shared corpus generator and timing runner
bench/bgrep/           Workloads for the bgrep lane
docs/                  Goal, methodology, roadmap, and suite list
docs/bgrep/            Implementation notes and results for bgrep
```

A later tool follows the same pattern: `crates/<tool>-rs-port/`, `crates/<tool>-rs/`, `bench/<tool>/`, and `docs/<tool>/`.

## Try the search tool

```sh
cargo build --release -p bgrep-rs
./target/release/bgrep-rs -n "pub fn" crates/bgrep-rs/src
```

`bgrep-rs` follows ripgrep's common flags for this benchmark: `-n`, `-c`, `-j`, `-F`, `-i`, `-w`, `-l`, `-q`, and `--sort path`. It is not a full ripgrep replacement.

## Run the `bgrep` benchmark

You need Linux, Python 3, official `rg`, and optionally Blood `bgrep`.

```sh
python3 bench/gen_corpus.py bench/corpus
cargo build --release --workspace
python3 bench/run.py --tool bgrep
```

`bench/run.py` refuses to record a time unless exit status and stdout match the lane's rival. Each timed command runs as its own process, a monitor samples that PID, and the report gives mean and standard deviation. Details are in [bench/README.md](bench/README.md).

## How to read a result

Compare these binaries on the same machine and the same files:

| Binary | Why it is there |
|---|---|
| Blood tool | The published Blood program |
| Usual rival | `rg`, `jq`, `sort`, and so on |
| Rival rebuilt with the same CPU target, when that helps | Separates compiler flags from algorithm |
| Close port | Same strategy as Blood, written in the comparison language |
| Fast implementation | Same job, written to go as fast as that language can |

If the fast implementation matches Blood, the language is not required for that speed. If the close port also matches Blood, the strategy is available outside Blood. If both lose to Blood by a clear margin, look next at Blood's compiler, runtime, and any remaining algorithmic differences.

## Status

| Blood tool | Usual rival | Close port | Fast implementation | Benchmark |
|---|---|---|---|---|
| `bgrep` | `rg` | `bgrep-rs-port` is in this repo | `bgrep-rs` is in this repo | Nine workloads, parity checked for both |
| `bfd` | `fd` | Not started | Not started | Not started |
| `bjq` | `jq` | Not started | Not started | Not started |
| `bawk` | `mawk` / `gawk` | Not started | Not started | Not started |
| `bdiff` | `diff` | Not started | Not started | Not started |
| `bwc` | `wc` | Not started | Not started | Not started |
| `bsed` | `sed` | Not started | Not started | Not started |
| `bsort` | `sort` | Not started | Not started | Not started |
| `bdu` | `du` | Not started | Not started | Not started |
| `bhash` | `sha256sum` | Not started | Not started | Not started |

This is a measurement project. The useful result is a comparison a reader can rerun, not a slogan.
