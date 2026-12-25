# Implementation: `bgrep`

The `bgrep` lane has two Rust programs.

| Crate | Binary | Role |
|---|---|---|
| `crates/bgrep-rs-port/` | `bgrep-rs-port` | Close port of Blood `bgrep` |
| `crates/bgrep-rs/` | `bgrep-rs` | Fast implementation |

Both are real search tools. Neither wraps ripgrep.

## Close port: `bgrep-rs-port`

The close port follows Blood `bgrep`'s strategy for the benchmarked job:

- 64 KiB first read, then 256 KiB streaming
- walked files larger than 256 KiB stream
- parallel `pread` counts on files of 2 MiB or more
- `openat` on Unix
- pair-probe literal scan, then a CountSink-style `-c` path that skips to the next newline
- AVX2 newline, byte, and pair kernels, with a scalar fallback
- regex search with primary hints `svc-00` through `svc-15`, secondary required literals `ms=8` and `ms=9`, and adaptive dispatch after dense hits
- FatTeddy scan of those 16 primary hints
- candidate regex lines verified with an ASCII DFA for the published pattern class
- Pike and PCRE fallbacks for patterns the ASCII DFA cannot take
- Unicode `-i` folds, multiline, context, encodings, and compressed-file search
- parallel `pread` counts that scan complete windows in place
- Unix directory walks with directory file descriptors and `getdents64`
- optional Blood `TFRGBGC2` fragment cache, off by default
- parallel directory walks, with `.ignore` / `.gitignore`, `.git/info/exclude`, and global gitignore checks
- path-ordered output for `--sort path` using Blood's DFS key heap
- the Blood `cli.blood` flag surface, with default piped stdout still matching ripgrep
- matching with the port's own DFA, Pike, and PCRE engines
- Unicode 16 properties and scripts from Blood's `pkg/regex/ucd` tables

A serial explicit huge file is memory-mapped when Blood's mmap policy says Always. A multi-thread count of the same file keeps parallel `pread`. That is why the one-thread log rows now sit near 50 MiB resident, while the multi-thread `ERROR` count stays near 4.5 MiB.

Where the languages differ, the port uses the Rust primitive for the same job. It is not a line-by-line translation of Blood source. Nested class set operators, POSIX BRE/ERE, Teddy `-i` fold twins, and bounded possessive repeats are implemented. Default `bgrep` still uses the default dialect. The crate notes are in `crates/bgrep-rs-port/PORT.md`.

## Fast implementation: `bgrep-rs`

`bgrep-rs` does the same observable job and then uses ordinary Rust techniques to go as fast as it can:

- Literal search with `memchr`
- Regex search with the `regex` crate and a literal prefilter
- `-P` lookaround and backreferences through `fancy-regex`
- Memory mapping for large files
- Parallel directory walks
- Path-ordered output for `--sort path`
- Buffered stdout
- The Blood `bgrep` / ripgrep flag surface, including ignore files, encodings, compressed search, JSON, context, and replace
- An optional `--cache` skip table that drops a file only when a required literal is absent and the file stamp is unchanged

Those choices overlap with Blood in places and differ in others. The fast implementation is allowed to use a different I/O path.

## Shared limits

Both programs apply `.ignore`, `.gitignore`, `.git/info/exclude`, and global gitignore rules during the walk. The benchmark workloads used here do not depend on ignore files.
