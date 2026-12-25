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
| regex, one thread, 50 MB log | 70.650 ± 1.997 | 69.312 ± 2.027 | 125.313 ± 2.797 | 38.976 ± 1.577 | 44.284 ± 2.183 |
| `pub fn`, one thread, compiler tree | 49.433 ± 0.701 | 51.655 ± 11.645 | 43.048 ± 0.649 | 49.590 ± 5.039 | 38.339 ± 1.024 |
| count `NEEDLE_A` in 10,000 files | 20.307 ± 0.902 | 20.099 ± 0.935 | 17.335 ± 0.340 | 21.882 ± 1.256 | 9.650 ± 0.296 |
| same count, `--sort path` | 50.238 ± 8.106 | 46.331 ± 1.006 | 14.684 ± 1.546 | 19.536 ± 0.506 | 11.979 ± 1.115 |
| count `ERROR`, one thread | 9.971 ± 0.197 | 10.951 ± 1.156 | 11.540 ± 0.270 | 12.250 ± 0.596 | 8.346 ± 0.174 |
| count `ERROR`, multi-thread | 8.179 ± 0.718 | 8.900 ± 0.967 | 5.170 ± 0.733 | 5.683 ± 0.959 | 3.927 ± 0.389 |
| `pub fn`, multi-thread, compiler tree | 23.991 ± 1.361 | 21.917 ± 2.244 | 16.252 ± 2.513 | 17.336 ± 1.698 | 13.781 ± 1.098 |
| `Lineage`, multi-thread, compiler tree | 18.073 ± 0.714 | 17.194 ± 1.050 | 13.127 ± 1.516 | 16.299 ± 1.100 | 12.511 ± 2.085 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 17.388 ± 0.937 | 16.223 ± 1.009 | 12.017 ± 0.765 | 15.646 ± 0.702 | 11.431 ± 0.831 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 54846.8 ± 7.6 | 6758.0 ± 61.3 | 55590.0 ± 38.1 | 55878.0 ± 25.9 |
| count `ERROR`, one thread | 54480.8 ± 48.0 | 6115.6 ± 142.3 | 52656.0 ± 77.2 | 51429.2 ± 996.8 |
| count `ERROR`, multi-thread | 54284.0 ± 642.1 | 7709.2 ± 232.9 | 4644.0 ± 93.3 | 51720.0 ± 975.5 |

On the one-thread 50 MB log rows, the close port now maps the file the way current Blood source does for a serial explicit huge file, so peak RSS sits near 50 MiB. The Blood `bgrep` 0.1.9 binary on this machine still stays near 6–7 MiB. The multi-thread `ERROR` count keeps parallel `pread`, so that close-port row stays near 4.5 MiB.

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

The close port now follows the remaining audited Blood paths: Windows listing and handle-relative opens, stdin, late-NUL handling, streaming `-z`, JSON replacements, in-place mmap for serial huge files, and Blood's walk batch limits. The nine published workloads still match ripgrep stdout.

The one-thread regex row is 38.976 ± 1.577 ms. The multi-thread `ERROR` count is 5.683 ± 0.959 ms against Blood's 5.170 ± 0.733 ms.

The tree-count rows are slower than the previous close-port measurement after the walk batch limits: 21.882 ± 1.256 ms unsorted and 19.536 ± 0.506 ms sorted.

The careful conclusion is limited:

- The close port follows Blood's streaming, prefilter, required-literal ranking, Teddy scan, DFA verification, count, walk, ignore, cache, mmap, and CLI strategy more closely than the previous port.
- The Blood `bgrep` 0.1.9 binary and the current Blood source do not show the same one-thread log RSS on this machine.
- A close port that copies Blood's strategy can beat Blood `bgrep` on a row. That supports the claim that strategy and engineering matter, and it does not by itself prove a language result.
- Neither result settles the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A close port that also matches Blood on the remaining slower rows
- A Blood `bgrep` build that stays clearly ahead of both Rust programs on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them
