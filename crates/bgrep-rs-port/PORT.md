# Close port notes

`bgrep-rs-port` follows Blood `bgrep`'s strategy for the benchmarked job. It is
not a line-by-line translation, and it is not the fast `bgrep-rs` crate.

## Replicated from Blood

- File I/O: 64 KiB first read, skip the trailing EOF read when that read
  already returned a small regular file, 256 KiB streaming chunks, walked
  files larger than 256 KiB stream, explicit files of 2 MiB or more stream.
  No mmap. Thread-local reused buffers. `openat` on Unix.
- Literal search: Blood `LitScanProbe` pair offsets (`find_pair_offsets`),
  adaptive rare-byte scan then two-byte probe, `lit_holds` verification.
  `-c` uses a CountSink-style path: find the needle, skip to the next
  newline, do not format lines. The probe lives on the matcher so count
  windows do not rebuild it.
- SIMD: AVX2 newline find/count, byte find, and pair hit kernels via
  `std::arch::x86_64`, selected at runtime with
  `is_x86_feature_detected!("avx2")`. Scalar/`memchr` fallback when AVX2 is
  absent.
- Regex leading hints: Blood `lead_literals` walk. For
  `svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}` the primary hints are
  `svc-00` .. `svc-15`.
- Required-literal sets: Blood-style exact ASCII alt runs (`2..=8` arms,
  min length 3). For the benchmark regex the secondary set is `ms=8` and
  `ms=9`.
- `pick_alt_req_plan`: prefer a `2..=8` arm set disjoint from the hint
  prefix, then fewer arms, then the rarer worst arm. Rejects plans equal to
  the hints and `each` plans. The benchmark secondary plan is `ms=8` /
  `ms=9`.
- Adaptive regex dispatch: scan primary hints, verify candidate lines, after
  64 dense primary hits trial `alt_req_plan` and keep the sparser plan.
  Single-hint prefix scans fall back to `alt_req_plan` after 64 dense hits.
  Prefilters stay sound: every candidate line is verified, so a possible
  match is never dropped.
- Multi-literal `AltPlan`: 2..=3 arms use a fused `SmallPair` SIMD scan;
  4 arms record a `SmallQuad` plan and scan with Aho-Corasick; 4..=64
  primary hints use Aho-Corasick (same multi-needle job as Blood Teddy);
  `each` plans scan every arm.
- Suffix check: Blood `try_build_suffix_check` fixed-offset range test when
  there is a single leading hint and a plain suffix body.
- Walk: `-j 1` searches while walking. Multi-thread unsorted walks run in
  parallel. `--sort path` is DFS with sorted names and ordered output.
  `.ignore` / `.rgignore` are applied. `.gitignore` is applied when a `.git`
  entry is found at the path or an ancestor, matching `rg --require-git`.
  `--no-ignore` turns ignore files off. Explicit file arguments are still
  searched.
- Output: ripgrep-compatible piped lines. A single file omits the path.
  Directory search prints `path:` or `path:line:`. `-c` prints `path:count`.
- Parallel `pread` counts on files of 2 MiB or more use reused 256 KiB
  windows. A complete window is counted in place; only a leftover partial
  line is copied.
- `LC_ALL=C` byte semantics: matching is on raw bytes.
- Fragments: Blood's default search does not open the fragment/dir snapshot
  cache (`--cache` or `BGREP_CACHE=1` is required). This port likewise does
  not skip files from a trigram cache. Ignore handling stays in place. No
  file is skipped unless the skip is independently sound.

## Still unfinished

- Blood's regex compiler, flat DFA, PikeVM, Teddy SIMD tables, anchored
  window matcher, and whole-buffer Teddy drive are unfinished. Candidate
  lines are verified with the `regex` crate.
- Blood `drive_regex_prefix_anchored` (anchored flat DFA after a single
  hint) is unfinished; the port verifies the whole candidate line.
- Teddy nibble/shuffle kernels and FatTeddy bucket tables are unfinished;
  multi-hint scans use Aho-Corasick or per-arm pair-probe.
- Unicode `-i` fold needles (`ſ`/`K`), PCRE2, multiline, encodings, JSON,
  context, and most extra ripgrep flags are unfinished.
- Ignore matching covers common gitignore globs (`*`, `**`, `?`, negation,
  directory-only, anchored rules). Git `info/exclude`, global gitignore, and
  every rare gitignore edge are unfinished. The nine published workloads do
  not contain ignore files, so this does not change their stdout against
  `rg`.
- Binary-file notices, mmap late-NUL behaviour, and compression are
  unfinished.
- Windows has no `openat`; walked files are opened by path.
- Directory listing uses `std::fs::read_dir`. The optional Blood fragments
  cache remains unfinished and is off by default in Blood as well.
