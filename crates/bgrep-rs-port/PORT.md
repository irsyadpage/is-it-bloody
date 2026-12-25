# Close port notes

`bgrep-rs-port` follows Blood `bgrep`'s strategy for the benchmarked job. It is
not a line-by-line translation, and it is not the fast `bgrep-rs` crate.

## Replicated from Blood

- File I/O: 64 KiB first read, skip the trailing EOF read when that read
  already returned a small regular file, 256 KiB streaming chunks, walked
  files larger than 256 KiB stream, explicit files of 2 MiB or more stream.
  No mmap. Thread-local reused buffers. `openat` on Unix.
- Literal search: `memchr` scan of the needle, then line bounds. `-c` uses a
  CountSink-style path: find the needle, skip to the next newline, do not
  format lines.
- Regex: required literals and small class/alternation expansions are
  prefilters. Candidate lines are verified with the `regex` crate.
- Walk: `-j 1` searches while walking. Multi-thread unsorted walks run in
  parallel. `--sort path` is DFS with sorted names and ordered output.
- Output: ripgrep-compatible piped lines. A single file omits the path.
  Directory search prints `path:` or `path:line:`. `-c` prints `path:count`.
- Parallel `pread` counts on files of 2 MiB or more use 256 KiB windows so
  RSS stays flat.
- `LC_ALL=C` byte semantics: matching is on raw bytes.

## Still different because Rust is not Blood

- Blood's AVX2 literal, newline, and count kernels are replaced by `memchr`
  and the `regex` crate.
- Blood's regex engine, Teddy, AST prefilter, and anchored DFAs are not
  reimplemented. Prefilters here are extracted by a pattern walk.
- Ignore files (`.gitignore`, `.ignore`) are not applied. Hidden names that
  start with `.` are skipped unless `--hidden`.
- Binary-file notices, encodings, mmap late-NUL behaviour, compression,
  JSON, context, and most ripgrep flags are out of scope for this port.
- Windows has no `openat`; walked files are opened by path.
- Blood can keep a fragments cache and platform-specific directory listing.
  This port uses `std::fs::read_dir`.
