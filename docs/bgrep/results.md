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
| regex, one thread, 50 MB log | 73.445 ± 2.937 | 72.765 ± 3.162 | 127.632 ± 2.824 | 48.895 ± 2.138 | 45.948 ± 1.908 |
| `pub fn`, one thread, compiler tree | 52.421 ± 3.380 | 51.085 ± 2.413 | 45.241 ± 3.247 | 44.044 ± 1.580 | 37.852 ± 1.531 |
| count `NEEDLE_A` in 10,000 files | 20.519 ± 1.094 | 19.356 ± 0.850 | 17.088 ± 1.325 | 14.606 ± 0.795 | 9.238 ± 0.477 |
| same count, `--sort path` | 47.514 ± 2.686 | 46.712 ± 5.198 | 15.739 ± 1.258 | 14.307 ± 1.642 | 13.001 ± 1.423 |
| count `ERROR`, one thread | 10.179 ± 0.221 | 11.069 ± 0.313 | 11.765 ± 0.392 | 12.383 ± 0.332 | 8.835 ± 0.260 |
| count `ERROR`, multi-thread | 8.212 ± 0.096 | 8.931 ± 0.109 | 4.873 ± 0.579 | 5.296 ± 0.785 | 3.724 ± 0.309 |
| `pub fn`, multi-thread, compiler tree | 21.497 ± 1.676 | 20.045 ± 1.115 | 13.514 ± 1.031 | 13.968 ± 0.656 | 12.413 ± 1.380 |
| `Lineage`, multi-thread, compiler tree | 16.059 ± 0.776 | 14.992 ± 0.678 | 10.646 ± 0.649 | 11.849 ± 0.974 | 9.765 ± 0.647 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 15.116 ± 0.428 | 13.894 ± 0.748 | 10.146 ± 0.595 | 11.302 ± 0.282 | 9.515 ± 0.782 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 54846.0 ± 5.7 | 6700.4 ± 73.6 | 6806.4 ± 94.6 | 55883.2 ± 18.4 |
| count `ERROR`, one thread | 53681.2 ± 1048.9 | 6195.2 ± 161.5 | 3700.8 ± 101.3 | 50824.0 ± 1040.9 |
| count `ERROR`, multi-thread | 54283.6 ± 640.6 | 7764.8 ± 154.1 | 4594.8 ± 119.7 | 51909.2 ± 835.6 |

On the 50 MB log, the close port streams like Blood `bgrep` and stays near 4–7 MiB resident. The fast implementation memory-maps the file, like `rg`, and sits near 50 MiB.

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

The close port now carries the remaining Blood `bgrep` search surface: Pike and PCRE fallbacks, Unicode folds, multiline and context output, encodings, compressed files, and the rest of the Blood CLI flags. The nine published workloads still take the default streaming path. The one-thread regex row is 48.895 ± 2.138 ms, close to the previous close-port measurement of 47.793 ms.

The close port remains near Blood `bgrep` on the one-thread `ERROR` count: 12.383 ± 0.332 ms against 11.765 ± 0.392 ms. The multi-thread `ERROR` count is 5.296 ± 0.785 ms against Blood's 4.873 ± 0.579 ms.

The careful conclusion is limited:

- The close port follows Blood's streaming, prefilter, required-literal ranking, Teddy scan, DFA verification, count, walk, ignore, and remaining CLI strategy.
- Directory listing still uses `read_dir`. The optional cache is an in-process trigram table, not Blood's on-disk snapshot format.
- A close port that copies Blood's strategy can beat Blood `bgrep` on a row. That supports the claim that strategy and engineering matter, and it does not by itself prove a language result.
- Neither result settles the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A close port that also matches Blood on the remaining slower rows
- A Blood `bgrep` build that stays clearly ahead of both Rust programs on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them
