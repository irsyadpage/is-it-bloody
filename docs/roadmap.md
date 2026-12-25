# Roadmap

Work proceeds one Blood tool at a time. Finish the current tool before starting the next one.

## Rules for every lane

1. Read the Blood tool's source and Blood's published workloads.
2. Keep the shared corpus generator and the parity gate.
3. Write two real implementations in the comparison language:
   - a close port of Blood's strategy
   - a fast implementation that tries to outperform
4. Check exit code and stdout against the usual rival before any timing.
5. Publish both implementations in the same table, with the columns labeled.
6. Do not wrap the rival or the Blood binary.

The comparison language for the current plan is Rust. C or C++ can be added later as extra columns, using the same two roles.

## Current focus: `bgrep`

| Item | Status |
|---|---|
| Fast implementation `bgrep-rs` | Written and benchmarked |
| Close port `bgrep-rs-port` | Not started |
| Parity against `rg` | Passing on the nine workloads for `bgrep-rs` |
| Results page | [bgrep/results.md](bgrep/results.md) records the fast implementation only |

Next `bgrep` work, in order:

1. Keep improving `bgrep-rs` as the fast implementation: correctness, parity, and speed.
2. Add `crates/bgrep-rs-port/` as the close port of Blood `bgrep`.
3. Extend the `bgrep` benchmark so both Rust binaries are parity-checked and timed.
4. Update [bgrep/results.md](bgrep/results.md) so the close port and the fast implementation are separate columns.

Until the close port exists, describe `bgrep-rs` as the fast implementation, not as a copy of Blood `bgrep`.

## Later tools

After `bgrep` has both implementations and an updated results page, add the remaining CLI-suite tools in this order unless a later decision changes it:

1. `bfd`
2. `bwc`
3. `bhash`
4. `bsed`
5. `bsort`
6. `bdiff`
7. `bdu`
8. `bjq`
9. `bawk`

That order starts with tools whose jobs are closer to file walking, counting, and hashing, then moves to parsers and interpreters.

For each later tool:

```text
crates/<tool>-rs-port/    close port of the Blood tool
crates/<tool>-rs/         fast implementation
bench/<tool>/             workloads
docs/<tool>/              implementation notes and results
```

## Out of scope for now

- Blood apps outside the published CLI suite, such as `bbat` and `bcsv`
- Declaring a language winner from one machine
- Timing a program that failed the parity check
