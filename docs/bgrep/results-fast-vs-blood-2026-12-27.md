# Fresh results: fast `bgrep-rs` against Blood `bgrep`

This page records one fresh monitored run of the published nine `bgrep` workloads. The comparison is the fast Rust implementation `bgrep-rs` against the original Blood `bgrep` binary. Official ripgrep is the stdout baseline. The close port was not timed in this run.

These numbers come from one Linux virtual machine. They are a rerunnable record of that machine, that corpus, and that compiler snapshot. They are not a universal ranking.

The earlier 26 December 2026 tables, including the close port, remain in [results.md](results.md).

## Run identity

| Item | Value |
|---|---|
| Run started | 2026-12-27 18:08:55 UTC |
| Source commit | `f3c9a5c` — Finish the remaining Blood bgrep feature gaps in the fast crate |
| Fast binary | `bgrep-rs` 0.1.0, built `--release` with `RUSTFLAGS='-C target-cpu=x86-64-v3'` |
| Blood binary | `bgrep` 0.1.9 |
| Parity rival | ripgrep 16.0.0 (`669cb4c755`) |
| Command | `python3 bench/run.py --tool bgrep --runs 10 --warmup 3` |
| Parity | `all_parity_ok: true` |

The runner refused to time a command unless its exit code and stdout matched ripgrep. Every row below passed that check.

## Machine

- Linux x86-64 virtual machine
- 4 vCPU, Intel Xeon Processor at 2.10 GHz, 1 thread per core
- `LC_ALL=C`
- Hardware instruction counts were unavailable. `perf` reported that the cycles event is not supported.

Each timed command ran as its own subprocess. A monitor watched that PID, recorded `/proc` samples about 100 times per second, and kept peak RSS and CPU runtime. The tables report mean ± standard deviation over 10 measured runs after 3 warmups. Min and max are the lowest and highest of those 10 measured runs.

## Inputs

| Input | Size |
|---|---|
| `corpus/log50m.txt` | 50,347,177 bytes |
| `corpus/tree/` | 10,000 files |
| Blood `compiler/` snapshot | 2,204 files, 88,881,885 bytes |

Compiler searches used that local snapshot. It is larger than the tree named in older Blood receipts, so compiler milliseconds should be compared only within this run.

## Workloads

| ID | What it searches | Args |
|---|---|---|
| `corpus_log_regex_1t_pipe` | Regex search of the 50 MB log, one thread | `-j1 svc-(0[0-9]\|1[0-5]).*ms=[89][0-9]{2} corpus/log50m.txt` |
| `compiler_pub_fn_1t_pipe` | `pub fn` in the compiler tree, one thread, with line numbers | `-j1 -n pub fn compiler` |
| `corpus_tree_count_mt_nosort` | Count `NEEDLE_A` across the 10,000-file tree | `-c NEEDLE_A corpus/tree` |
| `corpus_tree_count_sorted_mt` | Same count, path-sorted | `-c --sort path NEEDLE_A corpus/tree` |
| `corpus_log_count_1t` | Count `ERROR` in the 50 MB log, one thread | `-j1 -c ERROR corpus/log50m.txt` |
| `corpus_log_count_mt` | Count `ERROR` in the 50 MB log, multi-thread | `-c ERROR corpus/log50m.txt` |
| `compiler_pub_fn_mt` | `pub fn` in the compiler tree, multi-thread | `-n pub fn compiler` |
| `compiler_lineage_mt` | `Lineage` in the compiler tree, multi-thread | `-n Lineage compiler` |
| `compiler_rare_mt` | `VM_MAX_BYTES` in the compiler tree, multi-thread | `-n VM_MAX_BYTES compiler` |

One-thread rows were pinned to core 2. Multi-thread rows used the machine's available cores.

## Parity

Stdout SHA-256 values matched ripgrep for both `bgrep-rs` and Blood `bgrep` on every workload. Exit codes were 0.

| Workload | Stdout bytes | SHA-256 prefix | `rg` | fast `bgrep-rs` | Blood `bgrep` |
|---|---:|---|---|---|---|
| regex, one thread, 50 MB log | 2,835,982 | `ddf22ccd0ed1` | baseline | pass | pass |
| `pub fn`, one thread, compiler tree | 1,755,219 | `a4004f8fdfa2` | baseline | pass | pass |
| count `NEEDLE_A` in 10,000 files | 8,536 | `1d24c1f5dd70` | baseline | pass | pass |
| same count, `--sort path` | 8,536 | `1d24c1f5dd70` | baseline | pass | pass |
| count `ERROR`, one thread | 6 | `75e9d29c5f54` | baseline | pass | pass |
| count `ERROR`, multi-thread | 6 | `75e9d29c5f54` | baseline | pass | pass |
| `pub fn`, multi-thread, compiler tree | 1,755,219 | `a4004f8fdfa2` | baseline | pass | pass |
| `Lineage`, multi-thread, compiler tree | 195,898 | `deecc2d00868` | baseline | pass | pass |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 26,263 | `93d81e16dedb` | baseline | pass | pass |

Compiler and tree searches can emit lines in different orders. The runner sorts those lines before comparing them, as `verify_sort` in `bench/bgrep/workloads.json` requires.

## Wall-clock time

Times are milliseconds. Lower is faster. The ratio is Blood mean wall time divided by fast `bgrep-rs` mean wall time. A ratio above 1 means the fast crate finished sooner.

| Workload | `rg` | fast `bgrep-rs` | Blood `bgrep` | Blood / fast |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 80.283 ± 7.140 | 42.010 ± 4.446 | 130.554 ± 3.438 | 3.108 |
| `pub fn`, one thread, compiler tree | 53.016 ± 6.127 | 39.407 ± 3.047 | 44.987 ± 9.411 | 1.142 |
| count `NEEDLE_A` in 10,000 files | 20.229 ± 0.676 | 10.764 ± 0.796 | 17.999 ± 1.081 | 1.672 |
| same count, `--sort path` | 51.580 ± 6.853 | 14.235 ± 1.177 | 14.335 ± 1.173 | 1.007 |
| count `ERROR`, one thread | 11.284 ± 0.427 | 9.435 ± 0.382 | 11.572 ± 0.290 | 1.226 |
| count `ERROR`, multi-thread | 9.729 ± 0.270 | 5.441 ± 0.805 | 5.415 ± 0.595 | 0.995 |
| `pub fn`, multi-thread, compiler tree | 22.752 ± 1.531 | 13.807 ± 0.856 | 15.110 ± 3.087 | 1.094 |
| `Lineage`, multi-thread, compiler tree | 20.588 ± 2.439 | 13.507 ± 0.858 | 14.795 ± 2.736 | 1.095 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 19.795 ± 2.585 | 13.788 ± 3.227 | 13.973 ± 2.207 | 1.013 |

### Wall-clock min and max

| Workload | fast `bgrep-rs` min–max | Blood `bgrep` min–max |
|---|---:|---:|
| regex, one thread, 50 MB log | 36.357–50.219 | 125.409–135.969 |
| `pub fn`, one thread, compiler tree | 35.986–43.593 | 40.408–71.219 |
| count `NEEDLE_A` in 10,000 files | 9.525–12.399 | 16.530–19.810 |
| same count, `--sort path` | 12.572–15.891 | 13.176–16.678 |
| count `ERROR`, one thread | 9.127–10.449 | 11.347–12.346 |
| count `ERROR`, multi-thread | 4.563–7.286 | 4.611–6.245 |
| `pub fn`, multi-thread, compiler tree | 13.045–15.769 | 12.482–23.167 |
| `Lineage`, multi-thread, compiler tree | 12.131–14.659 | 12.232–22.049 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 11.879–22.858 | 11.990–19.089 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation. Lower is less memory.

| Workload | `rg` | fast `bgrep-rs` | Blood `bgrep` | fast − Blood |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 53764.0 ± 9.2 | 5724.8 ± 28.0 | 6515.6 ± 59.2 | −790.8 |
| `pub fn`, one thread, compiler tree | 4361.2 ± 4.6 | 5087.2 ± 66.7 | 6453.2 ± 55.8 | −1366.0 |
| count `NEEDLE_A` in 10,000 files | 6001.2 ± 71.0 | 4420.0 ± 61.7 | 6954.0 ± 96.6 | −2534.0 |
| same count, `--sort path` | 4316.8 ± 21.0 | 4324.4 ± 70.8 | 7016.4 ± 52.6 | −2692.0 |
| count `ERROR`, one thread | 53371.6 ± 50.2 | 5887.6 ± 90.1 | 5934.0 ± 95.5 | −46.4 |
| count `ERROR`, multi-thread | 53373.6 ± 52.7 | 4932.8 ± 107.1 | 7557.2 ± 119.5 | −2624.4 |
| `pub fn`, multi-thread, compiler tree | 6149.6 ± 48.7 | 7873.6 ± 148.4 | 8569.2 ± 138.6 | −695.6 |
| `Lineage`, multi-thread, compiler tree | 5878.0 ± 18.8 | 6847.2 ± 81.6 | 8500.4 ± 87.3 | −1653.2 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 5864.8 ± 33.1 | 6698.0 ± 97.6 | 8372.4 ± 133.2 | −1674.4 |

### Peak RSS min and max

| Workload | fast `bgrep-rs` min–max | Blood `bgrep` min–max |
|---|---:|---:|
| regex, one thread, 50 MB log | 5704–5772 | 6416–6604 |
| `pub fn`, one thread, compiler tree | 5020–5156 | 6340–6548 |
| count `NEEDLE_A` in 10,000 files | 4336–4520 | 6820–7088 |
| same count, `--sort path` | 4220–4472 | 6952–7120 |
| count `ERROR`, one thread | 5784–6040 | 5828–6176 |
| count `ERROR`, multi-thread | 4732–5084 | 7324–7732 |
| `pub fn`, multi-thread, compiler tree | 7596–8144 | 8388–8800 |
| `Lineage`, multi-thread, compiler tree | 6752–6984 | 8412–8668 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 6588–6892 | 8152–8536 |

On the 50 MB log rows, ripgrep maps the file and sits near 53 MiB. Fast `bgrep-rs` and Blood `bgrep` both stay near 5–8 MiB on those rows in this run.

## CPU time

CPU runtime in milliseconds, mean ± standard deviation. This is process CPU time, so a multi-thread row can exceed wall-clock time.

| Workload | `rg` | fast `bgrep-rs` | Blood `bgrep` |
|---|---:|---:|---:|
| regex, one thread, 50 MB log | 75.898 ± 7.136 | 36.204 ± 2.986 | 124.498 ± 3.389 |
| `pub fn`, one thread, compiler tree | 46.882 ± 6.062 | 34.079 ± 2.403 | 37.905 ± 2.268 |
| count `NEEDLE_A` in 10,000 files | 52.691 ± 2.319 | 29.201 ± 1.570 | 54.364 ± 2.036 |
| same count, `--sort path` | 49.862 ± 6.348 | 35.903 ± 5.531 | 41.878 ± 3.507 |
| count `ERROR`, one thread | 8.650 ± 1.176 | 6.720 ± 1.329 | 9.320 ± 0.762 |
| count `ERROR`, multi-thread | 7.472 ± 1.106 | 7.671 ± 1.526 | 11.477 ± 1.766 |
| `pub fn`, multi-thread, compiler tree | 52.723 ± 3.663 | 33.959 ± 3.061 | 38.596 ± 8.217 |
| `Lineage`, multi-thread, compiler tree | 52.712 ± 3.958 | 35.093 ± 1.837 | 39.758 ± 4.914 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 50.005 ± 5.777 | 38.485 ± 12.601 | 37.199 ± 3.776 |

Observed thread counts on the multi-thread rows were 4 for both fast `bgrep-rs` and Blood `bgrep`. Ripgrep used 5 threads on the tree and compiler multi-thread rows, and 1 thread on the multi-thread `ERROR` count of the single log file.

## How to read this run

Every timed row produced the same stdout as ripgrep.

Fast `bgrep-rs` finished sooner than Blood `bgrep` on eight of the nine workloads. The largest gap is the one-thread regex search of the 50 MB log: 42.010 ± 4.446 ms against 130.554 ± 3.438 ms.

Three rows are close:

- Path-sorted `NEEDLE_A` count: 14.235 ± 1.177 ms against 14.335 ± 1.173 ms
- Multi-thread `VM_MAX_BYTES`: 13.788 ± 3.227 ms against 13.973 ± 2.207 ms
- Multi-thread `ERROR` count: 5.441 ± 0.805 ms against 5.415 ± 0.595 ms

On that last row, Blood's mean is 0.026 ms lower. Both standard deviations are larger than that gap, so this run does not separate the two programs on that workload.

Peak RSS for fast `bgrep-rs` is at or below Blood `bgrep` on every row. The largest memory gaps are the tree-count rows and the multi-thread `ERROR` count, where the fast crate used about 2.5–2.7 MiB less peak RSS.

The careful conclusion is limited to this machine and these files:

- The fast crate now implements the Blood `bgrep` flag surface used by this project, and the nine published workloads still match ripgrep stdout.
- On this run, the fast crate is faster than Blood `bgrep` on most rows and uses less peak RSS on every row.
- That result does not by itself prove a language result. The fast crate is allowed to use a different search and I/O strategy from Blood.
- The close port was not rerun here, so this page does not update the close-port comparison in [results.md](results.md).

## What would change the conclusion

- A failed parity check on any of the nine workloads
- A rerun in which Blood `bgrep` is clearly faster, or uses less peak RSS, on the same machine and files
- A different corpus or compiler tree
- Instruction counts, if a later machine can collect them
- A fresh close-port run on the same machine, if the question is strategy rather than the fast crate alone

## How to rerun

On Linux, with the corpus and compiler tree in place:

```sh
cargo build --release -p bgrep-rs
python3 bench/run.py \
  --tool bgrep \
  --corpus /path/to/corpus \
  --compiler /path/to/compiler \
  --bgrep-rs target/release/bgrep-rs \
  --rg rg \
  --bgrep bgrep \
  --runs 10 \
  --warmup 3
```

The runner writes `results.json` and `results.md` under the `--out` directory. Do not commit generated corpora or local timing output.

## Visual summary cards

Five representative workloads comparing Blood `bgrep` (Blood tool) against `bgrep-rs` (fast implementation) from the tables above:

| Execution speed | Memory usage (Peak RSS) |
|---|---|
| ![Execution Speed](assets/bgrep_speed_mobile_top5.png) | ![Memory Usage](assets/bgrep_memory_mobile_top5.png) |

Source HTML templates: [mobile_speed_top5.html](assets/mobile_speed_top5.html) and [mobile_memory_top5.html](assets/mobile_memory_top5.html).
