# Results: `bgrep`

These numbers are from one Linux virtual machine on 25 December 2026. They are a rerunnable record, not a universal ranking.

This page covers only the `bgrep` lane. The other Blood CLI tools are listed in [docs/suite.md](../suite.md) and have not been measured here yet.

The table has both Rust implementations: the close port `bgrep-rs-port`, and the fast implementation `bgrep-rs`.

## Machine

- Linux, 4 vCPU, x86-64
- Official ripgrep 16.0.0
- A second ripgrep build with `-C target-cpu=x86-64-v3`
- Blood `bgrep` 0.1.9
- `bgrep-rs` and `bgrep-rs-port` built `--release` with the same CPU target

The machine could not collect hardware instruction counts. `perf` reported that the cycles event is not supported.

Each timed command ran as its own subprocess. A monitor watched that PID, recorded `/proc` samples about 100 times per second, and kept peak RSS and CPU runtime. The tables report mean ± standard deviation over 10 measured runs after 3 warmups.

Compiler searches used a local snapshot of Blood `compiler/`: 2,204 files, 88,881,885 bytes. That snapshot is larger than the tree named in older Blood receipts, so compiler milliseconds should be compared only within this table.

## Wall-clock time

Times are milliseconds. Lower is faster. Every row passed the stdout parity check against ripgrep.

| Workload | `rg` | `rg` v3 | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 78.930 ± 19.311 | 69.918 ± 2.707 | 128.750 ± 11.160 | 45.715 ± 1.727 | 45.674 ± 2.164 |
| `pub fn`, one thread, compiler tree | 53.524 ± 2.436 | 50.183 ± 1.568 | 45.149 ± 2.830 | 47.584 ± 2.064 | 40.360 ± 1.500 |
| count `NEEDLE_A` in 10,000 files | 18.840 ± 0.970 | 18.788 ± 0.641 | 16.272 ± 0.344 | 17.752 ± 1.594 | 9.116 ± 0.650 |
| same count, `--sort path` | 45.969 ± 0.966 | 44.626 ± 1.131 | 15.253 ± 1.472 | 16.441 ± 1.511 | 12.444 ± 1.566 |
| count `ERROR`, one thread | 9.259 ± 0.181 | 9.974 ± 0.117 | 10.370 ± 0.250 | 11.033 ± 0.307 | 7.602 ± 0.221 |
| count `ERROR`, multi-thread | 7.687 ± 0.224 | 8.466 ± 0.138 | 4.699 ± 0.504 | 4.671 ± 0.647 | 3.648 ± 0.517 |
| `pub fn`, multi-thread, compiler tree | 20.962 ± 0.543 | 19.449 ± 1.169 | 14.640 ± 1.529 | 15.044 ± 0.809 | 12.232 ± 1.477 |
| `Lineage`, multi-thread, compiler tree | 16.376 ± 0.613 | 15.755 ± 1.314 | 11.372 ± 0.929 | 13.351 ± 0.788 | 10.316 ± 0.944 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 16.111 ± 1.667 | 14.262 ± 0.533 | 10.749 ± 0.932 | 13.002 ± 0.886 | 10.018 ± 0.619 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 54844.4 ± 3.0 | 6744.0 ± 85.9 | 6564.8 ± 88.8 | 55872.8 ± 17.7 |
| count `ERROR`, one thread | 53873.6 ± 976.2 | 6145.2 ± 138.7 | 3595.6 ± 73.3 | 51014.0 ± 1052.1 |
| count `ERROR`, multi-thread | 54292.0 ± 644.4 | 7689.2 ± 194.8 | 4448.4 ± 117.4 | 52333.2 ± 69.9 |

On the 50 MB log, the close port streams like Blood `bgrep` and stays near 4–7 MiB resident. The fast implementation memory-maps the file, like `rg`, and sits near 50 MiB.

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

The close port now lists Unix directories with directory file descriptors, writes Blood-style `TFRGBGC2` cache snapshots when `--cache` is set, paints `--colors` roles, and matches with its own engines. The nine published workloads still run with cache off and color off. The one-thread regex row is 45.715 ± 1.727 ms. The official `rg` regex cell is noisy in this run: 78.930 ± 19.311 ms.

The close port remains near Blood `bgrep` on the one-thread `ERROR` count: 11.033 ± 0.307 ms against 10.370 ± 0.250 ms. The multi-thread `ERROR` count is 4.671 ± 0.647 ms against Blood's 4.699 ± 0.504 ms.

The tree-count rows moved closer to Blood after the directory-fd walk: 17.752 ± 1.594 ms unsorted and 16.441 ± 1.511 ms sorted.

The careful conclusion is limited:

- The close port follows Blood's streaming, prefilter, required-literal ranking, Teddy scan, DFA verification, count, walk, ignore, cache, and CLI strategy.
- Windows still cannot use `openat` or `getdents`. That limit does not affect this Linux measurement.
- A close port that copies Blood's strategy can beat Blood `bgrep` on a row. That supports the claim that strategy and engineering matter, and it does not by itself prove a language result.
- Neither result settles the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A close port that also matches Blood on the remaining slower rows
- A Blood `bgrep` build that stays clearly ahead of both Rust programs on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them
