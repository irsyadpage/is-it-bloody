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

The machine could not collect hardware instruction counts. The table is median wall-clock time.

Compiler searches used a local snapshot of Blood `compiler/`: 2,204 files, 88,881,885 bytes. That snapshot is larger than the tree named in older Blood receipts, so compiler milliseconds should be compared only within this table.

## `bgrep` workloads

Times are median milliseconds. Lower is faster. Every row passed the stdout parity check against ripgrep.

| Workload | `rg` | `rg` v3 | Blood `bgrep` | `bgrep-rs` |
|---|---:|---:|---:|---:|
| regex, one thread, 50 MB log | 69.326 | 63.563 | 118.329 | 33.865 |
| `pub fn`, one thread, compiler tree | 41.782 | 39.403 | 35.011 | 30.885 |
| count `NEEDLE_A` in 10,000 files | 18.419 | 18.774 | 17.099 | 9.027 |
| same count, `--sort path` | 49.688 | 48.138 | 12.109 | 9.725 |
| count `ERROR`, one thread | 8.559 | 9.262 | 10.178 | 6.850 |
| count `ERROR`, multi-thread | 8.079 | 9.126 | 4.318 | 2.891 |
| `pub fn`, multi-thread, compiler tree | 18.265 | 17.662 | 11.482 | 10.283 |
| `Lineage`, multi-thread, compiler tree | 14.260 | 13.725 | 9.775 | 8.809 |
| `VM_MAX_BYTES`, multi-thread, compiler tree | 13.757 | 13.090 | 9.468 | 8.992 |

A second run on the same machine produced the same ordering.

## How to read the table

Blood `bgrep` is faster than ripgrep on most of these rows. That part matches the public claim.

`bgrep-rs` is also faster than ripgrep on these rows, and in this measurement it is faster than Blood `bgrep` as well. The Rust program did not need the Blood language to reach that speed.

The careful conclusion is limited:

- For `bgrep`, on this machine and these files, the measured advantage over ripgrep is available to a fast Rust implementation.
- That shows Blood is not required to reach that speed.
- It does not yet show the result of a close port of Blood `bgrep`'s own strategy.
- It does not settle the same question for `bjq`, `bsed`, `bsort`, or the other Blood tools.

## What would change the conclusion

- A Blood `bgrep` build that stays clearly ahead of `bgrep-rs` on the same machine
- A failed parity check
- A different corpus or compiler tree, rerun for every tool together
- Instruction counts, if a later machine can collect them

Until the close port is written, and until the other tools are reimplemented and measured the same way, this page answers only the fast-implementation part of the `bgrep` question.
