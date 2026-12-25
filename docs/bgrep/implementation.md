# Implementation: `bgrep`

The `bgrep` lane has two Rust programs.

| Crate | Binary | Role |
|---|---|---|
| `crates/bgrep-rs-port/` | `bgrep-rs-port` | Close port of Blood `bgrep` |
| `crates/bgrep-rs/` | `bgrep-rs` | Fast implementation |

Both are real search tools. Neither wraps ripgrep.

## Close port: `bgrep-rs-port`

The close port follows Blood `bgrep`'s strategy for the benchmarked job:

- 64 KiB first read
- 256 KiB streaming for larger walked files
- parallel `pread` counts on files of 2 MiB or more, with at most 4 workers
- `openat` on Unix
- literal scan with `memchr`, the Rust equivalent of Blood's SIMD literal scan
- regex search with a required-substring prefilter, then the `regex` crate
- parallel directory walks
- path-ordered output for `--sort path`

It does not memory-map the 50 MB log. That is why its peak RSS on those rows is close to Blood `bgrep`, not to `rg`.

Where the languages differ, the port uses the Rust primitive for the same job. It is not a line-by-line translation of Blood source, and it does not yet include every Blood SIMD scanner or every ripgrep flag.

## Fast implementation: `bgrep-rs`

`bgrep-rs` does the same observable job and then uses ordinary Rust techniques to go as fast as it can:

- Literal search with `memchr`
- Regex search with the `regex` crate and a literal prefilter
- Memory mapping for large files
- Parallel directory walks
- Path-ordered output for `--sort path`
- Buffered stdout

Those choices overlap with Blood in places and differ in others. The fast implementation is allowed to use a different I/O path.

## Shared limits

Neither program is a complete ripgrep clone. Ignore-file handling is incomplete: `--no-ignore` is accepted, but `.gitignore` rules are not applied yet. The benchmark workloads used here do not depend on ignore files.
