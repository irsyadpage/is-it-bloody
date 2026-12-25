# Results: `bgrep`

These numbers are from one Linux virtual machine on 25 December 2026. They are a rerunnable record, not a universal ranking.

This page covers only the `bgrep` lane. The other Blood CLI tools are listed in [docs/suite.md](../suite.md) and have not been measured here yet.

`bgrep-rs` is the fast Rust implementation. The close port of Blood `bgrep` is not in this table yet.

## Machine

- Linux, 4 vCPU, x86-64
- Official ripgrep 16.0.0
- A second ripgrep build with `-C target-cpu=x86-64-v3`
- Blood `bgrep` 0.1.9
- `bgrep-rs` built `--release` with the same CPU target

The machine could not collect hardware instruction counts. `perf` reported that the cycles event is not supported.

Each timed command ran as its own subprocess. A monitor watched that PID, recorded `/proc` samples about 100 times per second, and kept peak RSS and CPU runtime. The tables report mean ± standard deviation over 10 measured runs after 3 warmups.

Compiler searches used a local snapshot of Blood `compiler/`: 2,204 files, 88,881,885 bytes. That snapshot is larger than the tree named in older Blood receipts, so compiler milliseconds should be compared only within this table.

## Wall-clock time

Times are milliseconds. Lower is faster. Every row passed the stdout parity check against ripgrep.

| Workload | `rg` | `rg` v3 | Blood `bgrep` | `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 69.969 ± 1.562 | 68.609 ± 1.691 | 125.102 ± 1.185 | 40.901 ± 1.706 |
| `pub fn`, one thread, compiler tree | 49.580 ± 1.229 | 46.756 ± 1.111 | 43.529 ± 2.953 | 39.110 ± 1.574 |
| count `NEEDLE_A` in 10,000 files | 20.274 ± 1.157 | 20.089 ± 0.882 | 17.405 ± 0.657 | 9.622 ± 0.589 |
| same count, `--sort path` | 48.017 ± 0.927 | 46.831 ± 1.442 | 14.710 ± 1.651 | 11.859 ± 0.901 |
| count `ERROR`, one thread | 9.949 ± 1.049 | 10.458 ± 0.527 | 10.996 ± 0.616 | 8.212 ± 0.820 |
| count `ERROR`, multi-thread | 7.738 ± 0.220 | 8.527 ± 0.201 | 5.149 ± 0.961 | 3.607 ± 0.453 |
| `pub fn`, multi-thread, compiler tree | 20.605 ± 0.962 | 19.111 ± 1.204 | 13.466 ± 1.270 | 11.581 ± 0.332 |
| `Lineage`, multi-thread, compiler tree | 16.596 ± 1.910 | 15.670 ± 1.580 | 11.019 ± 1.060 | 10.339 ± 0.854 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 14.920 ± 0.652 | 14.349 ± 0.920 | 9.999 ± 0.435 | 9.722 ± 0.820 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | `rg` v3 | Blood `bgrep` | `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 54847.2 ± 5.6 | 56419.2 ± 253.8 | 6729.2 ± 47.0 | 55878.8 ± 19.8 |
| `pub fn`, one thread, compiler tree | 5446.4 ± 3.9 | 6858.8 ± 297.2 | 6624.4 ± 202.0 | 4572.8 ± 19.5 |
| count `NEEDLE_A` in 10,000 files | 6975.6 ± 84.9 | 7885.6 ± 342.3 | 7145.2 ± 184.1 | 3168.8 ± 70.6 |
| same count, `--sort path` | 5399.2 ± 2.5 | 7022.4 ± 316.2 | 7191.2 ± 129.3 | 3380.0 ± 76.7 |
| count `ERROR`, one thread | 54280.8 ± 642.3 | 55210.0 ± 1020.2 | 6188.4 ± 129.6 | 51014.0 ± 1077.7 |
| count `ERROR`, multi-thread | 54295.6 ± 645.7 | 55812.8 ± 790.0 | 7671.2 ± 190.5 | 51957.2 ± 872.5 |
| `pub fn`, multi-thread, compiler tree | 7141.6 ± 25.5 | 8022.4 ± 320.8 | 8761.6 ± 175.8 | 6361.2 ± 147.6 |
| `Lineage`, multi-thread, compiler tree | 6852.4 ± 29.2 | 7990.4 ± 340.8 | 8747.2 ± 201.5 | 5528.8 ± 150.3 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 6827.2 ± 33.1 | 7837.6 ± 310.6 | 8676.8 ± 152.3 | 5390.4 ± 58.3 |

On the 50 MB log, `rg` and `bgrep-rs` hold about 50 MiB resident. Blood `bgrep` stays near 6–8 MiB. That is a difference in how the file is read, not a wall-clock ranking by itself.

## CPU time

CPU runtime in milliseconds, summed across threads, mean ± standard deviation. On a multi-thread row this can exceed wall-clock time.

| Workload | `rg` | `rg` v3 | Blood `bgrep` | `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 65.678 ± 1.770 | 64.074 ± 1.527 | 120.935 ± 0.940 | 36.450 ± 0.883 |
| `pub fn`, one thread, compiler tree | 43.793 ± 1.809 | 41.500 ± 1.419 | 37.976 ± 1.152 | 34.331 ± 1.207 |
| count `NEEDLE_A` in 10,000 files | 56.327 ± 2.562 | 53.045 ± 3.121 | 56.405 ± 3.032 | 25.045 ± 3.096 |
| same count, `--sort path` | 45.186 ± 1.339 | 45.203 ± 1.723 | 41.915 ± 1.775 | 28.045 ± 3.401 |
| count `ERROR`, one thread | 7.320 ± 1.223 | 7.500 ± 1.113 | 7.957 ± 0.949 | 5.450 ± 1.292 |
| count `ERROR`, multi-thread | 6.298 ± 0.989 | 6.335 ± 1.164 | 9.129 ± 0.414 | 2.694 ± 1.270 |
| `pub fn`, multi-thread, compiler tree | 49.454 ± 1.255 | 42.345 ± 0.753 | 34.675 ± 1.015 | 29.575 ± 2.698 |
| `Lineage`, multi-thread, compiler tree | 42.623 ± 3.490 | 37.081 ± 2.446 | 30.441 ± 3.516 | 27.525 ± 1.857 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 40.598 ± 0.990 | 35.516 ± 1.042 | 27.431 ± 3.013 | 24.921 ± 2.223 |

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

`bgrep-rs` is also faster than ripgrep on these rows, and in this measurement it is faster than Blood `bgrep` as well. The Rust program did not need the Blood language to reach that speed.

The careful conclusion is limited:

- For `bgrep`, on this machine and these files, the measured advantage over ripgrep is available to a fast Rust implementation.
- That shows Blood is not required to reach that speed.
- It does not yet show the result of a close port of Blood `bgrep`'s own strategy.
- It does not settle the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

These means are not comparable, one-for-one, with the earlier hyperfine medians on this page's previous version. The timer, the monitor, and the summary statistic all changed.

## What would change the conclusion

- A Blood `bgrep` build that stays clearly ahead of `bgrep-rs` on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them

Until the close port is written, and until the other tools are reimplemented and measured the same way, this page answers only the fast-implementation part of the `bgrep` question.
