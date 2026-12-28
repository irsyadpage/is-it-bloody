# Benchmark suite

Blood's language repository publishes a CLI suite of ten tools. Each tool is compared with the program it is meant to replace. This repository measures those claims one lane at a time.

Each lane eventually has two implementations: a close port of the Blood tool, and a fast implementation in the comparison language. See [goal.md](goal.md) and [roadmap.md](roadmap.md).

The first lane in progress is `bgrep`. Both `bgrep-rs-port` (the close port) and `bgrep-rs` (the fast implementation) are implemented and benchmarked. The other nine tools are listed here so the scope of the project is visible.

Blood also ships other apps, such as `bbat` and `bcsv`. Those are outside the published CLI suite, and they are outside the current plan.

## In progress here

| Blood tool | Compared with | Close port | Fast implementation |
|---|---|---|---|
| `bgrep` | ripgrep | `bgrep-rs-port`, benchmarked | `bgrep-rs`, benchmarked |

The nine `bgrep` workloads are:

| ID | Command |
|---|---|
| `corpus_log_regex_1t_pipe` | `-j1 'svc-(0[0-9]\|1[0-5]).*ms=[89][0-9]{2}' log50m.txt` |
| `compiler_pub_fn_1t_pipe` | `-j1 -n 'pub fn' compiler` |
| `corpus_tree_count_mt_nosort` | `-c NEEDLE_A tree/` |
| `corpus_tree_count_sorted_mt` | `-c --sort path NEEDLE_A tree/` |
| `corpus_log_count_1t` | `-j1 -c ERROR log50m.txt` |
| `corpus_log_count_mt` | `-c ERROR log50m.txt` |
| `compiler_pub_fn_mt` | `-n 'pub fn' compiler` |
| `compiler_lineage_mt` | `-n Lineage compiler` |
| `compiler_rare_mt` | `-n VM_MAX_BYTES compiler` |

Results: [docs/bgrep/results.md](bgrep/results.md).

## Not yet measured in this repository

These are the remaining tools in Blood's published CLI suite. The example jobs come from Blood's own suite description.

| Blood tool | Usual comparison | Example job |
|---|---|---|
| `bfd` | `fd` | Find `.log` files in `tree/` |
| `bjq` | `jq` | Print `.level` from `events.ndjson` |
| `bawk` | `mawk` or `gawk` | Sum a TSV column |
| `bdiff` | `diff` | Unified diff of `old50k.txt` and `new50k.txt` |
| `bwc` | `wc` | Count lines in `log50m.txt` |
| `bsed` | `sed` | Substitute, delete, or filter log lines |
| `bsort` | `sort` | Lexical and numeric sort |
| `bdu` | `du` | Directory sizes under `tree/` |
| `bhash` | `sha256sum` | Hash `log50m.txt` |

Each of those lanes needs the same treatment as `bgrep`:

1. A close port under `crates/<tool>-rs-port/`
2. A fast implementation under `crates/<tool>-rs/`
3. Workloads under `bench/<tool>/`
4. Notes and results under `docs/<tool>/`
5. A parity check against the usual rival before any timing

Until that work is done, a Blood win on those tools remains an open measurement, not a result of this repository.

## Shared corpus

`bench/gen_corpus.py` already writes the full `cli-suite-corpus-v3` set used by the ten tools: the 50 MB log, the 10,000-file tree, JSON, TSV, CSV, the diff pair, and the integer list. Later lanes can reuse that corpus.
