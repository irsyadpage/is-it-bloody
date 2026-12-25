# Goal

This repository measures Blood's CLI tools. The question is:

**When a Blood tool is faster than `rg`, `jq`, `sort`, or another established program, is that speed coming from the Blood language, or from the way the tool is written?**

The report is a measurement. It is allowed to find that Blood is faster, that another language is faster, or that the result depends on the workload.

## Two implementations for each tool

Each Blood tool gets two real programs in the comparison language. Today that language is Rust. Later the same pair can be written in C or C++.

| Role | Name pattern | Purpose |
|---|---|---|
| Close port | `<tool>-rs-port` | Follow Blood's implementation as closely as the other language allows |
| Fast implementation | `<tool>-rs` | Do the same job, then go as fast as that language reasonably can |

Both programs must be full implementations of the benchmarked job. A wrapper around `rg`, `jq`, or the Blood binary does not count.

### Close port

The close port follows Blood's strategy:

- the same kind of walk, read path, matcher, prefilter, threading, and output plan
- Blood's source as the reference, not a guess from the README
- equivalent primitives where the languages differ, such as Rust `memchr` or explicit SIMD in place of Blood's SIMD scan

"As close as we can" means the strategy and the engineering choices. It does not mean a line-by-line translation of Blood syntax, and it does not mean every Blood flag before the first benchmark.

The close port answers: **if the strategy stays the same, does Blood still win?**

### Fast implementation

The fast implementation does the same observable job and prints the same bytes. It may use a different algorithm, a different I/O path, or the comparison language's usual high-performance libraries.

The aim is to outperform Blood's tool and the usual rival, as far as parity allows.

The fast implementation answers: **is Blood required to reach this speed?**

## What "full implementation" means

A full implementation:

- is a real program with its own search, parse, walk, or transform loop
- supports the flags and output used by that lane's workloads
- passes the parity check against the lane's rival
- is complete enough that a reader can inspect the strategy

A full implementation does not have to clone every Blood compatibility quirk before it can be timed. Extra flags can be added after the benchmarked job is solid.

## How to read the two results

- If the close port matches Blood, the strategy is available in the other language.
- If the close port loses and the fast implementation wins, Blood's advantage is not required for the job; look at the remaining strategy gap before crediting the language.
- If both ports lose to Blood by a clear margin, the language, compiler, or runtime becomes a serious candidate, after checking CPU flags, allocators, and leftover algorithmic differences.
- If the fast implementation wins, that is a product result. It is not, by itself, a proof that the language contributes nothing.

## Current state

`bgrep-rs` is the fast Rust implementation of `bgrep`. The close port, `bgrep-rs-port`, is not written yet.

The other nine CLI-suite tools are listed in [suite.md](suite.md). The order of work is in [roadmap.md](roadmap.md).
