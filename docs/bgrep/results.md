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
| regex, one thread, 50 MB log | 70.005 ± 2.827 | 69.438 ± 2.846 | 124.960 ± 2.871 | 97.984 ± 4.249 | 43.638 ± 2.232 |
| `pub fn`, one thread, compiler tree | 48.480 ± 1.216 | 47.840 ± 3.065 | 40.790 ± 0.759 | 54.374 ± 1.303 | 39.152 ± 4.190 |
| count `NEEDLE_A` in 10,000 files | 19.490 ± 1.345 | 18.618 ± 0.787 | 16.717 ± 1.376 | 10.843 ± 0.431 | 9.760 ± 1.429 |
| same count, `--sort path` | 45.456 ± 0.658 | 48.314 ± 8.794 | 14.615 ± 1.261 | 12.564 ± 1.122 | 12.386 ± 1.217 |
| count `ERROR`, one thread | 9.686 ± 0.385 | 11.550 ± 0.610 | 10.930 ± 0.411 | 42.629 ± 0.551 | 7.865 ± 0.253 |
| count `ERROR`, multi-thread | 7.605 ± 0.122 | 8.407 ± 0.055 | 4.706 ± 0.619 | 17.409 ± 2.848 | 3.795 ± 0.242 |
| `pub fn`, multi-thread, compiler tree | 20.174 ± 0.546 | 19.162 ± 1.128 | 13.614 ± 1.770 | 17.569 ± 0.930 | 11.132 ± 0.440 |
| `Lineage`, multi-thread, compiler tree | 15.619 ± 0.492 | 14.851 ± 0.745 | 10.260 ± 0.292 | 16.256 ± 1.435 | 9.603 ± 0.827 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 14.590 ± 0.555 | 13.725 ± 0.707 | 9.573 ± 0.248 | 16.473 ± 0.899 | 9.383 ± 0.744 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 54843.2 ± 2.5 | 6744.0 ± 80.2 | 7234.8 ± 60.4 | 55878.0 ± 21.1 |
| count `ERROR`, one thread | 53883.6 ± 984.7 | 6205.6 ± 113.7 | 3854.0 ± 32.8 | 51035.6 ± 1098.6 |
| count `ERROR`, multi-thread | 53872.0 ± 976.9 | 7885.6 ± 143.8 | 50866.8 ± 1801.2 | 51927.6 ± 840.8 |

On the 50 MB log, the close port streams like Blood `bgrep` and stays near 4–7 MiB resident on the one-thread rows. The fast implementation memory-maps the file, like `rg`, and sits near 50 MiB.

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

The close port matches Blood's output and, on the 50 MB log, Blood's memory shape. It does not yet match Blood's speed on every row. The one-thread `ERROR` count is the clearest gap: 42.629 ± 0.551 ms for the close port, against 10.930 ± 0.411 ms for Blood `bgrep`. That remaining gap can come from Blood's SIMD scanners, from leftover strategy differences, or from both.

The fast implementation is faster than ripgrep on these rows, and in this measurement it is faster than Blood `bgrep` as well. Blood is not required to reach that speed.

The careful conclusion is limited:

- The close port shows that Blood's streaming strategy can be written in Rust and can match ripgrep's output.
- The close port does not yet show that this first Rust port matches Blood `bgrep`'s speed.
- The fast implementation shows that a different Rust strategy can beat both ripgrep and Blood `bgrep` on these workloads.
- Neither result settles the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A closer port whose SIMD scans and counts match Blood `bgrep` more tightly
- A Blood `bgrep` build that stays clearly ahead of both Rust programs on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them
