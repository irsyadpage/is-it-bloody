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
| regex, one thread, 50 MB log | 72.266 ± 1.572 | 72.383 ± 2.638 | 129.497 ± 5.279 | 38.157 ± 2.579 | 45.814 ± 2.932 |
| `pub fn`, one thread, compiler tree | 60.090 ± 1.215 | 59.029 ± 3.043 | 52.569 ± 2.332 | 53.486 ± 5.327 | 47.394 ± 1.174 |
| count `NEEDLE_A` in 10,000 files | 22.372 ± 1.899 | 21.600 ± 1.506 | 19.022 ± 2.330 | 14.841 ± 2.094 | 10.336 ± 0.619 |
| same count, `--sort path` | 51.446 ± 6.826 | 48.401 ± 3.958 | 16.213 ± 2.058 | 13.842 ± 1.565 | 14.163 ± 2.058 |
| count `ERROR`, one thread | 10.051 ± 0.474 | 11.430 ± 2.431 | 11.395 ± 0.381 | 11.781 ± 0.597 | 8.518 ± 0.565 |
| count `ERROR`, multi-thread | 7.796 ± 0.250 | 8.660 ± 0.423 | 4.851 ± 0.540 | 5.567 ± 1.183 | 4.079 ± 1.363 |
| `pub fn`, multi-thread, compiler tree | 21.557 ± 1.263 | 19.554 ± 1.253 | 14.251 ± 1.274 | 13.022 ± 0.813 | 12.793 ± 1.760 |
| `Lineage`, multi-thread, compiler tree | 20.269 ± 6.164 | 17.944 ± 4.739 | 13.599 ± 3.193 | 15.140 ± 5.271 | 13.215 ± 4.997 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 16.104 ± 0.464 | 15.466 ± 0.988 | 11.579 ± 1.353 | 12.189 ± 0.895 | 11.057 ± 0.857 |

## Peak RSS

Peak resident memory in KiB, mean ± standard deviation.

| Workload | `rg` | Blood `bgrep` | close port | fast `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 54846.8 ± 6.3 | 6768.4 ± 87.9 | 7142.4 ± 23.4 | 55878.0 ± 17.8 |
| count `ERROR`, one thread | 53893.2 ± 988.1 | 6105.2 ± 127.7 | 3289.6 ± 53.7 | 51432.8 ± 984.9 |
| count `ERROR`, multi-thread | 54087.6 ± 856.2 | 7754.0 ± 164.8 | 4131.6 ± 119.7 | 52153.2 ± 644.6 |

On the 50 MB log, the close port streams like Blood `bgrep` and stays near 3–7 MiB resident. The fast implementation memory-maps the file, like `rg`, and sits near 50 MiB.

## How to read the tables

Blood `bgrep` is faster than ripgrep on most of the multi-thread rows. That part matches the public claim.

The close port now copies Blood's remaining search-engine strategy around a Rust verifier: primary hints `svc-00` through `svc-15`, secondary required literals `ms=8` and `ms=9`, adaptive dispatch after dense hits, AVX2 newline and pair scans, and pair-probe literal search. The one-thread regex row moved from 101.656 ms to 38.157 ms. On this machine that row is faster than Blood `bgrep`, ripgrep, and the fast Rust implementation.

The close port remains near Blood `bgrep` on the one-thread `ERROR` count: 11.781 ± 0.597 ms against 11.395 ± 0.381 ms. The multi-thread `ERROR` count is 5.567 ± 1.183 ms against Blood's 4.851 ± 0.540 ms.

The fast implementation is faster than ripgrep on these rows. On the regex row, the close port is faster than the fast implementation in this measurement, because the close port now uses Blood's rarer `ms=8` / `ms=9` plan.

The careful conclusion is limited:

- The close port follows Blood's streaming, prefilter, required-literal ranking, adaptive regex dispatch, count, walk, and ignore strategy.
- Candidate regex lines are still verified with the `regex` crate. Blood's own regex compiler and DFA are unfinished.
- A close port that copies Blood's strategy can beat Blood `bgrep` on a row. That supports the claim that strategy and engineering matter, and it does not by itself prove a language result.
- Neither result settles the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A close port that also matches Blood on the remaining slower rows
- A Blood `bgrep` build that stays clearly ahead of both Rust programs on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them
