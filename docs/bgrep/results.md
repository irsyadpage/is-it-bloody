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
| regex, one thread, 50 MB log | 75.019 ± 7.000 | 74.438 ± 6.038 | 128.923 ± 8.709 | 112.264 ± 3.252 | 48.017 ± 4.766 |
| `pub fn`, one thread, compiler tree | 54.364 ± 3.260 | 62.960 ± 35.379 | 51.376 ± 11.807 | 42.947 ± 2.410 | 41.535 ± 2.234 |
| count `NEEDLE_A` in 10,000 files | 19.946 ± 1.012 | 19.910 ± 2.085 | 17.224 ± 1.605 | 11.253 ± 1.018 | 9.780 ± 0.978 |
| same count, `--sort path` | 48.098 ± 2.140 | 46.483 ± 4.459 | 15.401 ± 1.813 | 13.034 ± 0.992 | 12.839 ± 1.023 |
| count `ERROR`, one thread | 10.067 ± 0.639 | 10.800 ± 0.710 | 11.071 ± 0.374 | 11.654 ± 0.268 | 8.389 ± 0.406 |
| count `ERROR`, multi-thread | 7.802 ± 0.247 | 8.726 ± 0.260 | 4.925 ± 0.613 | 6.891 ± 1.172 | 4.090 ± 0.563 |
| `pub fn`, multi-thread, compiler tree | 22.039 ± 1.324 | 20.779 ± 1.175 | 14.923 ± 1.725 | 14.205 ± 2.279 | 13.443 ± 1.289 |
| `Lineage`, multi-thread, compiler tree | 17.398 ± 0.957 | 18.033 ± 1.872 | 12.967 ± 2.947 | 11.956 ± 1.258 | 11.079 ± 0.695 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 17.249 ± 5.900 | 14.436 ± 1.320 | 10.883 ± 1.808 | 10.272 ± 0.766 | 9.807 ± 1.196 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 54844.4 ± 4.8 | 6739.2 ± 105.2 | 7056.0 ± 18.6 | 55869.6 ± 16.6 |
| count `ERROR`, one thread | 53686.0 ± 1058.6 | 6249.6 ± 92.9 | 3182.4 ± 42.7 | 51035.6 ± 1104.1 |
| count `ERROR`, multi-thread | 54282.4 ± 641.5 | 7736.0 ± 147.2 | 4990.0 ± 196.1 | 51328.8 ± 1991.2 |

On the 50 MB log, the close port streams like Blood `bgrep` and stays near 3–7 MiB resident. The fast implementation memory-maps the file, like `rg`, and sits near 50 MiB.

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

The close port now sits near Blood `bgrep` on most rows. The one-thread `ERROR` count is 11.654 ± 0.268 ms for the close port and 11.071 ± 0.374 ms for Blood `bgrep`. The earlier first port was 42.629 ms on that row. The remaining gaps are the one-thread regex search, where the close port is still slower than ripgrep, and the multi-thread `ERROR` count, where Blood `bgrep` is still ahead of the close port.

The fast implementation is faster than ripgrep on these rows, and in this measurement it is faster than Blood `bgrep` as well. Blood is not required to reach that speed.

The careful conclusion is limited:

- The close port shows that Blood's streaming strategy can be written in Rust, match ripgrep's output, and reach Blood-like times on most of these rows.
- The close port still uses `memchr` and the `regex` crate in place of Blood's SIMD kernels and regex engine.
- The fast implementation shows that a different Rust strategy can beat both ripgrep and Blood `bgrep` on these workloads.
- Neither result settles the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A close port that also matches Blood on the remaining slower rows
- A Blood `bgrep` build that stays clearly ahead of both Rust programs on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them
