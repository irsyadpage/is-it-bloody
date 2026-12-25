# Close port notes

`bgrep-rs-port` follows Blood `bgrep`'s strategy for the benchmarked job. It is
not a line-by-line translation, and it is not the fast `bgrep-rs` crate.

## Replicated from Blood

- File I/O: 64 KiB first read, skip the trailing EOF read when that read
  already returned a small regular file, 256 KiB streaming chunks, walked
  files larger than 256 KiB stream, explicit files of 2 MiB or more stream.
  Thread-local reused buffers. `openat` on Unix. Windows opens walked files
  with handle-relative `NtCreateFile` (`RootDirectory` = the open directory),
  matching Blood's Windows PAL, and falls back to a path open if that fails.
- Directory listing: on Unix, open a directory fd, read entries with
  `getdents64` (Linux) or `fdopendir`/`readdir` (other Unix), classify
  children with `fstatat`, and open child directories with `openat`. Windows
  lists with `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`, the
  same Blood Windows listing path, and falls back to `FindFirstFileW` /
  `FindNextFileW`. `--one-file-system` compares volume serial on Windows and
  `st_dev` on Unix. `-L` records `(dev, ino)` / volume+file-index identities
  and skips a followed directory cycle. Hidden entries skip both dot names
  and, on Windows, `FILE_ATTRIBUTE_HIDDEN`. Sequential, fused, and sorted
  walks honor `--max-depth` and `--one-file-system`.
- mmap: `--mmap` / `--no-mmap` / auto follow Blood `mmap_for_run`. Named
  files map read-only (`mmap` / `CreateFileMappingW`+`MapViewOfFile`) and
  search the mapped slice in place. The NUL window stays the first 64 KiB.
  macOS never maps.
- Late NUL: a named file whose first NUL sits past 64 KiB follows Blood
  `late_nul_named`, `late_nul_hold`, `finish_late_nul`, and
  `open_late_nul_map`. Explicit files hold back the last 64 KiB while
  streaming, then replay Blood's mapped-rest or 64 KiB read-buffer roll
  (`read_window_start`). `--mmap` uses mapped-rest printed-NUL stops.
- Binary files: walked files with a NUL in the first 64 KiB stay skipped
  unless a complete line sits in the 3-byte BOM peek, in which case those
  lines print and a `WARNING: stopped searching binary file after match`
  notice follows a hit. Named binary files print ripgrep's
  `binary file matches` notice. `-c` on an explicit file still counts NULs
  as line content. Walked files with a NUL past 64 KiB print the matching
  prefix, then the stopped-after-match warning.
- stdin: with no path operand, a non-TTY stdin is searched, matching Blood
  `stdin_is_readable`. `-` is stdin. `-f -` reads patterns from stdin and
  then does not treat that same stdin as the search input.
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
- `drive_regex_prefix_anchored`: after a single leading hint, compile
  `^(?:body)` and run that anchored matcher from the hint (or from the
  skipped prefix). The candidate line is still verified so a possible
  match is never dropped.
- Multi-literal `AltPlan`: 2..=3 arms use a fused `SmallPair` SIMD scan;
  4..=8 arms use SlimTeddy nibble/shuffle tables; 9..=64 primary hints use
  FatTeddy. AVX2 `vpshufb` kernels run when available, with a scalar nibble
  lookup otherwise. Aho-Corasick remains the fallback above 64 arms or when
  Teddy cannot be built. `each` plans scan every arm.
- Teddy SIMD tables: Blood-style low/high nibble masks duplicated into both
  AVX2 lanes, column selection by rare-byte score, FatTeddy 16 buckets, and
  first-byte candidate verification.
- Regex compiler and DFA: ASCII/byte parse, Thompson NFA, and subset DFA for
  the published regex class (literals, `.`, classes, groups, `|`, greedy
  `* + ? {m,n}`, `^` / `$`, `\d` `\w` `\s`). Candidate-line verification for
  the nine workloads uses this matcher.
- PikeVM / ordered program: Unicode scalars, property classes (`\p{L}`,
  `\p{Greek}`, …), lazy and possessive repeats, captures, word boundaries,
  inline flags (`(?i)`, `(?x)`, …), and leftmost-first spans for `-o` / `-r`.
  Used when the ASCII DFA cannot take the pattern.
- Unicode `-i` folds: simple case folding, including `ſ` (U+017F) with
  `s`/`S` and `K` (U+212A) with `k`/`K`.
- PCRE-style path: `-P` / `--engine pcre2` / `--auto-hybrid-regex` compile a
  backtracking engine with lookahead, lookbehind, and backreferences. This
  is a ported engine, not a wrap of Blood or `rg`.
- The close port compiles and matches with its own engines only. Literal
  escaping for `-F` / `-x` is a local helper.
- Suffix check: Blood `try_build_suffix_check` fixed-offset range test when
  there is a single leading hint and a plain suffix body.
- Walk: `-j 1` searches while walking. Multi-thread unsorted walks run in
  parallel and batch 64 files (2 under `-z`). `--sort path` uses Blood's
  DFS key heap (`ROOT_DFS_HI`, `work_item_key` min-heap, admission
  control, 16-file batches, 192 KiB soft / 384 KiB hard caps, and
  progressive `1K/8K/64K` flush). A large flat directory can stripe files of 16 MiB or
  more into 8 MiB line-aligned ranges. `--sort` / `--sortr` accept `path`,
  `modified`, `accessed`, `created`, and `none`. `-L` follows symlinks.
  `-u` / `-uu` / `-uuu` stack like Blood. `--max-filesize` and
  `--one-file-system` skip walked entries. `.ignore` / `.rgignore` are
  applied. `.gitignore` is applied when a `.git` entry is found at the path
  or an ancestor, matching `rg --require-git`. `.git/info/exclude` and the
  global gitignore apply inside a repository. Gitignore rules keep raw
  bytes, including non-UTF-8 names, and honor `gitignore(5)` escapes (`\*`,
  `\#`, `\!`, escaped spaces, `\[`, ranges). `--ignore-file`,
  `--no-ignore-parent`, and `--no-ignore-files` are wired. `--no-ignore`
  turns ignore files off. Explicit file arguments are still searched.
- Flags: the Blood `cli.blood` surface is accepted, including `-U`,
  `--multiline-dotall`, `--crlf`, `--null-data`, `-o`, `-r`, `-A`/`-B`/`-C`,
  `--passthru`, `--vimgrep`, `--column`, `-b`, `--heading`, `--trim`, `-M`,
  `--json`, `--stats`, `--count-matches`, `--include-zero`,
  `--files-without-match`, `--files`, `-0`, `--path-separator`, field
  separators, `--color`/`--colors`/`--pretty`, `--hyperlink-format`,
  `--no-config`, `-f`, `-G`, `-T`, `--iglob`, `--type-add`, `--type-clear`,
  `--type-list`, `-a`, `--binary`, `-z`, `-E`, `--mmap`/`--no-mmap`, and
  `--cache`/`--no-cache`. Config files come from `BGREP_CONFIG_PATH`, then
  `RIPGREP_CONFIG_PATH`, unless `--no-config` is present. `--color=auto`
  follows Blood: a pipe never colors; a TTY colors only when `NO_COLOR` is
  unset, `CLICOLOR` is not `0`, and `TERM` is not `dumb` (unset `TERM` stays
  enabled on Windows). Default piped stdout stays ripgrep-compatible for the
  nine published workloads.
- Output: ripgrep-compatible piped lines. A single file omits the path.
  Directory search prints `path:` or `path:line:`. `-c` prints `path:count`.
  Binary files that match print ripgrep's `binary file matches` notice
  unless `-a` is set. Walked binary files stay skipped by default.
  When color is on, path, line, column, match, and highlight roles are
  painted with the `--colors` specs (defaults: magenta path, green line,
  bold red match). `--hyperlink-format` wraps paths in OSC-8 `file://`
  links when color is on. Piped default stays uncolored, matching `rg`.
  `--json` writes `begin` / `match` / `context` / `end` records with
  `submatches`, `-r` `replacement` objects, real elapsed timings, then a
  trailing `summary` record.
- `-E` encodings: auto, none, utf-8, utf-16, utf-16le, utf-16be, latin1,
  windows-1252.
- `-z`: gzip and zstd decode in process and hand the searcher 64 KiB
  chunks. bzip2, xz, lz4, and compress spawn the same system tools Blood
  falls back to on Unix. On Windows a walked archive of those formats
  reports `ToolRequired` instead of spawning.
- `--cache` / `BGREP_CACHE=1`: Blood `TFRGBGC2` on-disk snapshot with
  inode-keyed 64-byte rows, trigram follower slots, racy-git checks on
  `(dev, ino, mtime_ns, ctime_ns, size)`, and optional `DSN3` directory
  snapshots. A skip happens only when live metadata still matches and a
  required trigram is absent. Default remains off, matching Blood.
  Cache files live under `BGREP_CACHE_DIR`, else `XDG_CACHE_HOME/bgrep`,
  else `~/.cache/bgrep`, named `fragments-<dev>-<ino>.v2.bin`. On Windows
  the same layout stores volume serial as `dev`, file index as `ino`,
  last-write time as mtime, and creation time as ctime.
- Parallel `pread` counts on files of 2 MiB or more use reused 256 KiB
  windows. A complete window is counted in place; only a leftover partial
  line is copied.
- `LC_ALL=C` byte semantics: matching is on raw bytes unless Unicode mode
  is required by the pattern or `-i`.
- Fragments: Blood's default search does not open the fragment/dir snapshot
  cache. This port likewise does not skip files from a trigram cache unless
  `--cache` is set. Ignore handling stays in place.

- Unicode 16.0.0: Blood `pkg/regex/ucd` tables (general categories,
  170 scripts and Script_Extensions, binary properties, Age, simple
  folds, `\w` / `\d` / `\s`) decode at runtime and answer `\p{...}`.
- Pike ordered search keeps leftmost-first spans and numbered/named
  captures. PCRE lookaround, numeric and `\k<>` backreferences, lazy
  repeats, and unbounded possessive repeats run on the ported engines.
- Teddy extract walks groups, small classes, and literal alternations
  into a 2..=64 needle set when leading hints are thin.
- POSIX bracket classes `[:alnum:]` … `[:xdigit:]` and Blood escapes
  `\a \f \v \0 \xHH \x{H..} \uHHHH \u{H..} \UHHHHHHHH` compile.
- Nested `[...]` and left-associative class set operators `&&`, `--`,
  and `~~` follow Blood `parse/classes.blood` on the default/Pike engine.
  Under `-P`, PCRE2 class semantics apply: `&&` and `~~` are literals,
  and `[a--b]` is a reversed range. Hint extractors skip a class they
  cannot expand, so class text is never treated as a required literal.
- POSIX BRE and ERE are implemented in the ported regex engine, matching
  Blood `parse/posix.blood`. Default `bgrep` never selects those dialects.
  A pattern reaches them by setting `BGREP_REGEX_DIALECT=bre` or
  `BGREP_REGEX_DIALECT=ere`, or by compiling with
  `CompileOpts.dialect`. POSIX searches skip default-dialect hints so
  BRE `\{m,n\}` bounds still match.
- Teddy extract and scan, when `-i` is on, expand and match fold twins
  `s`/`ſ` and `k`/`K`. Hint scans under `-i` are case-folded so a
  candidate line is never dropped.
- Bounded possessive repeats `a{m,n}+` take the maximum available copies
  and do not backtrack into the repeated body.

## Still unfinished

None. Remaining platform limits already documented above are the Windows
`-z` `ToolRequired` path for bzip2/xz/lz4/compress walked archives, and
macOS never mapping files.

