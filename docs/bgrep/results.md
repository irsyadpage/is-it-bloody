# Results: `bgrep`

These numbers are from one Linux virtual machine on 26 December 2026. They are a rerunnable record, not a universal ranking.

A later fresh run of fast `bgrep-rs` against Blood `bgrep`, from commit `f3c9a5c` on 27 December 2026 UTC, is in [results-fast-vs-blood-2026-12-27.md](results-fast-vs-blood-2026-12-27.md).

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
| regex, one thread, 50 MB log | 72.564 ± 5.489 | 68.736 ± 1.650 | 129.307 ± 8.627 | 38.785 ± 1.834 | 43.403 ± 1.772 |
| `pub fn`, one thread, compiler tree | 52.597 ± 3.364 | 49.464 ± 1.991 | 43.520 ± 0.580 | 48.992 ± 1.203 | 40.784 ± 2.107 |
| count `NEEDLE_A` in 10,000 files | 26.771 ± 1.682 | 25.776 ± 1.420 | 22.856 ± 1.677 | 28.748 ± 2.227 | 14.225 ± 0.799 |
| same count, `--sort path` | 54.959 ± 3.030 | 53.934 ± 4.145 | 16.776 ± 1.648 | 23.258 ± 0.922 | 12.850 ± 0.892 |
| count `ERROR`, one thread | 12.914 ± 0.450 | 13.559 ± 0.399 | 13.524 ± 0.303 | 15.900 ± 0.331 | 10.933 ± 0.327 |
| count `ERROR`, multi-thread | 11.367 ± 0.310 | 11.739 ± 0.301 | 6.043 ± 0.446 | 6.192 ± 0.625 | 5.122 ± 0.724 |
| `pub fn`, multi-thread, compiler tree | 24.586 ± 0.915 | 22.893 ± 0.694 | 16.478 ± 0.855 | 18.606 ± 0.867 | 14.033 ± 0.843 |
| `Lineage`, multi-thread, compiler tree | 18.843 ± 0.716 | 17.376 ± 0.742 | 13.699 ± 0.754 | 16.586 ± 0.892 | 11.906 ± 0.588 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 17.641 ± 0.536 | 16.356 ± 0.485 | 12.391 ± 0.428 | 16.124 ± 0.683 | 11.426 ± 0.321 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 53758.4 ± 2.1 | 6456.8 ± 82.3 | 55717.6 ± 46.8 | 55878.8 ± 19.4 |
| count `ERROR`, one thread | 53413.6 ± 32.1 | 5914.0 ± 63.0 | 52778.8 ± 53.5 | 52066.8 ± 54.1 |
| count `ERROR`, multi-thread | 53412.8 ± 32.1 | 7547.2 ± 188.7 | 4776.8 ± 82.1 | 52227.2 ± 84.8 |

On the one-thread 50 MB log rows, the close port maps the file the way current Blood source does for a serial explicit huge file, so peak RSS sits near 50 MiB. The Blood `bgrep` 0.1.9 binary on this machine still stays near 6–7 MiB. The multi-thread `ERROR` count keeps parallel `pread`, so that close-port row stays near 4.8 MiB.

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

The close port now follows Blood's remaining regex surfaces as well: nested class set operators, POSIX BRE/ERE, Teddy `-i` fold twins, and bounded possessive repeats. The nine published workloads still match ripgrep stdout.

The one-thread regex row is 38.785 ± 1.834 ms. The multi-thread `ERROR` count is 6.192 ± 0.625 ms against Blood's 6.043 ± 0.446 ms.

The tree-count rows remain slower than Blood: 28.748 ± 2.227 ms unsorted and 23.258 ± 0.922 ms sorted.

The careful conclusion is limited:

- The close port follows Blood's streaming, prefilter, required-literal ranking, Teddy scan, DFA verification, count, walk, ignore, cache, mmap, DFS sorted walk, CLI, and regex strategy.
- A close port that copies Blood's strategy can beat Blood `bgrep` on a row. That supports the claim that strategy and engineering matter, and it does not by itself prove a language result.
- Neither result settles the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A close port that also matches Blood on the remaining slower rows
- A Blood `bgrep` build that stays clearly ahead of both Rust programs on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them
