# Implementation: `bgrep-rs`

`bgrep-rs` is the fast Rust implementation of Blood `bgrep`. It does the same search job and prints ripgrep-compatible output. It then uses ordinary Rust techniques to go as fast as it can.

It is not the close port. The close port, `bgrep-rs-port`, will follow Blood `bgrep`'s own strategy more closely and is not written yet. See [goal.md](../goal.md).

The crate lives in `crates/bgrep-rs/`. Later Blood tools will get their own crates beside it.

## What it is

The program:

- Parses a small set of ripgrep-style flags
- Walks files and directories
- Searches each file
- Prints ripgrep-compatible lines, counts, or file names

It does not call ripgrep's `grep-searcher` library. The search loop is local to this crate, so the comparison is about the program, not about hiding ripgrep behind another command name.

## Layout

| File | Role |
|---|---|
| `crates/bgrep-rs/src/main.rs` | Command dispatch, thread pools, sorted and unsorted walks |
| `crates/bgrep-rs/src/cli.rs` | Flag parsing |
| `crates/bgrep-rs/src/walk.rs` | Directory listing and path names |
| `crates/bgrep-rs/src/fileio.rs` | File reads, including `openat` on Unix |
| `crates/bgrep-rs/src/matcher.rs` | Literal and regex matching |
| `crates/bgrep-rs/src/search.rs` | Line search over a file buffer |
| `crates/bgrep-rs/src/output.rs` | Buffered stdout formatting |

## Search strategy

The implementation uses techniques that are available in ordinary Rust:

- Literal search with `memchr`
- Regex search with the `regex` crate, plus a literal prefilter when the pattern has a required substring
- Memory mapping for large files
- Parallel directory walks
- Path-ordered output for `--sort path`
- Buffered stdout

Those choices overlap with Blood `bgrep` in places, and they differ in others. Blood `bgrep` uses its own SIMD scanners, its own regex engine, and a streaming read path. `bgrep-rs` uses `memchr`, the `regex` crate, and memory mapping for large files.

If this fast implementation matches or beats Blood `bgrep`, the language is not required for that speed. The close port is still needed to ask whether Blood's own strategy needs Blood.

## Limits

`bgrep-rs` is not a complete ripgrep clone. Ignore-file handling is incomplete: `--no-ignore` is accepted, but `.gitignore` rules are not applied yet. The benchmark workloads used here do not depend on ignore files.

The binary name is `bgrep-rs` so it can sit next to Blood `bgrep` without confusion.
