//! Command-line flags for Blood `bgrep` / ripgrep, including the remaining
//! search, walk, and output switches the fast implementation now honors.

use crate::color::{apply_color_spec, regex_escape, ColorSpecs};
use crate::types::TypeTable;
use crate::walk::GlobFilter;

pub const HELP: &str = "\
bgrep-rs — recursive line search, fast implementation of Blood bgrep

Usage: bgrep-rs [OPTIONS] PATTERN [PATH...]
       bgrep-rs [OPTIONS] -e PATTERN ... [PATH...]
       bgrep-rs --files [PATH...]

Search:
  -e, --regexp PATTERN      Pattern to search (may repeat)
  -f, --file FILE           Search for patterns from FILE
  -F, --fixed-strings       PATTERN is a literal string
  -U, --multiline           Match across lines
      --multiline-dotall    Allow '.' to match newlines with -U
  -P, --pcre2               PCRE2-style engine
      --engine ENGINE       default, pcre2, or auto
      --auto-hybrid-regex   Use PCRE2 when the pattern requires it
  -i/-s/-S                  Case insensitive / sensitive / smart
  -v, --invert-match        Invert match
  -w, --word-regexp         Match whole words
  -x, --line-regexp         Match whole lines
  -a, --text                Search binary files as text
      --binary              Search binary files and print a notice
  -z, --search-zip          Search compressed files
  -m, --max-count NUM       Stop after NUM matching lines
  -j, --threads NUM         Worker threads
      --sort/--sortr MODE   none, path, modified, accessed, created
      --mmap / --no-mmap    NUL-check policy for named files
      --cache / --no-cache  Optional fragment cache (default off)

Filter:
  -d, --max-depth NUM
  -L, --follow
      --max-filesize SIZE
  -g, --glob GLOB
  -G, --glob-not GLOB
      --iglob GLOB
      --ignore-file PATH
  -t, --type TYPE
  -T, --type-not TYPE
      --type-add SPEC
      --type-clear TYPE
      --type-list
  -E, --encoding ENC
  -., --hidden
  -u, --unrestricted        -u no-ignore, -uu hidden, -uuu binary
      --no-ignore / --no-ignore-vcs / --no-ignore-dot / --no-ignore-global
      --no-ignore-exclude / --no-ignore-parent / --no-ignore-files
      --no-require-git / --one-file-system

Output:
  -n, --line-number
  -c, --count
      --count-matches
      --include-zero
  -l, --files-with-matches
      --files-without-match
      --files
      --json
  -o, --only-matching
  -r, --replace TEXT
  -q, --quiet
  -p, --pretty
      --heading / --no-heading
  -H/-I                     With / without filename
  -N, --no-line-number
      --column
  -b, --byte-offset
      --vimgrep
      --stats
      --passthru
      --crlf
      --null-data
  -0, --null
      --path-separator SEP
  -M, --max-columns NUM
      --max-columns-preview
  -A/-B/-C                  Context
      --trim
      --context-separator SEP
      --no-context-separator
      --color WHEN
      --colors SPEC
      --field-match-separator SEP
      --field-context-separator SEP
  -h, --help
  -V, --version
";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Lines,
    Count,
    CountMatches,
    FilesWithMatches,
    FilesWithoutMatch,
    Files,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortMode {
    None,
    Path,
    PathRev,
    Modified,
    ModifiedRev,
    Accessed,
    AccessedRev,
    Created,
    CreatedRev,
}

impl SortMode {
    pub fn is_path(self) -> bool {
        matches!(self, SortMode::Path | SortMode::PathRev)
    }

    pub fn is_time(self) -> bool {
        matches!(
            self,
            SortMode::Modified
                | SortMode::ModifiedRev
                | SortMode::Accessed
                | SortMode::AccessedRev
                | SortMode::Created
                | SortMode::CreatedRev
        )
    }

    pub fn reverse(self) -> bool {
        matches!(
            self,
            SortMode::PathRev
                | SortMode::ModifiedRev
                | SortMode::AccessedRev
                | SortMode::CreatedRev
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EngineKind {
    Default,
    Pcre2,
    Auto,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    Auto,
    None,
    Utf8,
    Utf16,
    Utf16Le,
    Utf16Be,
    Latin1,
    Windows1252,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MmapMode {
    Auto,
    Always,
    Never,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorWhen {
    Auto,
    Always,
    Never,
}

#[derive(Clone, Debug)]
pub struct Cli {
    pub pattern: String,
    pub patterns: Vec<String>,
    pub paths: Vec<String>,
    pub mode: Mode,
    pub line_number: bool,
    pub no_line_number: bool,
    pub with_filename: Option<bool>,
    pub quiet: bool,
    pub fixed: bool,
    pub ignore_case: bool,
    pub case_sensitive: bool,
    pub smart_case: bool,
    pub word: bool,
    pub line_regexp: bool,
    pub invert: bool,
    pub threads: usize,
    pub sort: SortMode,
    pub hidden: bool,
    pub no_ignore: bool,
    pub no_ignore_vcs: bool,
    pub no_ignore_dot: bool,
    pub no_ignore_global: bool,
    pub no_ignore_exclude: bool,
    pub no_ignore_parent: bool,
    pub no_ignore_files: bool,
    pub no_require_git: bool,
    pub ignore_file_case_insensitive: bool,
    pub ignore_files: Vec<String>,
    pub max_depth: Option<usize>,
    pub max_count: Option<u64>,
    pub max_filesize: Option<u64>,
    pub globs: Vec<GlobFilter>,
    pub types: Vec<String>,
    pub types_not: Vec<String>,
    pub type_table: TypeTable,
    pub help: bool,
    pub version: bool,
    pub type_list: bool,
    pub files_mode: bool,
    pub json: bool,
    pub stats: bool,
    pub only_matching: bool,
    pub replace: Option<String>,
    pub before: u64,
    pub after: u64,
    pub passthru: bool,
    pub vimgrep: bool,
    pub column: bool,
    pub byte_offset: bool,
    pub heading: Option<bool>,
    pub trim: bool,
    pub max_columns: Option<u64>,
    pub max_columns_preview: bool,
    pub include_zero: bool,
    pub null_sep: bool,
    pub null_data: bool,
    pub crlf: bool,
    pub path_separator: Option<u8>,
    pub field_match_sep: Vec<u8>,
    pub field_context_sep: Vec<u8>,
    pub context_separator: Option<String>,
    pub color: ColorWhen,
    pub colors: ColorSpecs,
    pub hyperlink: bool,
    pub pretty: bool,
    pub multiline: bool,
    pub multiline_dotall: bool,
    pub engine: EngineKind,
    pub follow: bool,
    pub one_file_system: bool,
    pub text: bool,
    pub binary: bool,
    pub search_zip: bool,
    pub encoding: Encoding,
    pub mmap: MmapMode,
    pub cache: bool,
    pub no_unicode: bool,
    pub no_messages: bool,
    pub line_buffered: bool,
    pub glob_case_insensitive: bool,
    pub unrestricted: u8,
    pub used_stdin_patterns: bool,
}

impl Cli {
    pub fn parse<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut cli = Cli::blank();
        let mut extra_patterns: Vec<String> = Vec::new();
        let mut pattern_files: Vec<String> = Vec::new();
        let mut pattern = None;
        let mut no_more_flags = false;
        let mut positional_only_pattern = true;
        let mut ctx_val: Option<u64> = None;
        let mut before_val: Option<u64> = None;
        let mut after_val: Option<u64> = None;
        let mut type_adds: Vec<String> = Vec::new();
        let mut type_clears: Vec<String> = Vec::new();

        let args: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if no_more_flags || !arg.starts_with('-') || arg == "-" {
                if pattern.is_none() && positional_only_pattern && extra_patterns.is_empty() && pattern_files.is_empty() && !cli.files_mode && !cli.type_list
                {
                    pattern = Some(arg.clone());
                    positional_only_pattern = false;
                } else {
                    cli.paths.push(arg.clone());
                }
                i += 1;
                continue;
            }
            if arg == "--" {
                no_more_flags = true;
                i += 1;
                continue;
            }
            if arg.starts_with("--") {
                let (name, inline) = split_long(arg);
                match name {
                    "--help" => cli.help = true,
                    "--version" => cli.version = true,
                    "--type-list" => cli.type_list = true,
                    "--count" => cli.mode = Mode::Count,
                    "--count-matches" => cli.mode = Mode::CountMatches,
                    "--files-with-matches" => cli.mode = Mode::FilesWithMatches,
                    "--files-without-match" => cli.mode = Mode::FilesWithoutMatch,
                    "--files" => {
                        cli.mode = Mode::Files;
                        cli.files_mode = true;
                    }
                    "--quiet" => cli.quiet = true,
                    "--fixed-strings" => cli.fixed = true,
                    "--ignore-case" => {
                        cli.ignore_case = true;
                        cli.case_sensitive = false;
                        cli.smart_case = false;
                    }
                    "--case-sensitive" => {
                        cli.case_sensitive = true;
                        cli.ignore_case = false;
                        cli.smart_case = false;
                    }
                    "--smart-case" => {
                        cli.smart_case = true;
                        cli.ignore_case = false;
                        cli.case_sensitive = false;
                    }
                    "--word-regexp" => {
                        cli.word = true;
                        cli.line_regexp = false;
                    }
                    "--line-regexp" => {
                        cli.line_regexp = true;
                        cli.word = false;
                    }
                    "--invert-match" => cli.invert = true,
                    "--with-filename" => cli.with_filename = Some(true),
                    "--no-filename" => cli.with_filename = Some(false),
                    "--line-number" => {
                        cli.line_number = true;
                        cli.no_line_number = false;
                    }
                    "--no-line-number" => {
                        cli.line_number = false;
                        cli.no_line_number = true;
                    }
                    "--hidden" => cli.hidden = true,
                    "--no-hidden" => cli.hidden = false,
                    "--no-ignore" => cli.no_ignore = true,
                    "--no-ignore-vcs" => cli.no_ignore_vcs = true,
                    "--no-ignore-dot" => cli.no_ignore_dot = true,
                    "--no-ignore-global" => cli.no_ignore_global = true,
                    "--no-ignore-exclude" => cli.no_ignore_exclude = true,
                    "--no-ignore-parent" => cli.no_ignore_parent = true,
                    "--no-ignore-files" => cli.no_ignore_files = true,
                    "--no-require-git" => cli.no_require_git = true,
                    "--require-git" => cli.no_require_git = false,
                    "--ignore-file-case-insensitive" => cli.ignore_file_case_insensitive = true,
                    "--follow" => cli.follow = true,
                    "--no-follow" => cli.follow = false,
                    "--one-file-system" => cli.one_file_system = true,
                    "--multiline" => cli.multiline = true,
                    "--no-multiline" => cli.multiline = false,
                    "--multiline-dotall" => cli.multiline_dotall = true,
                    "--no-multiline-dotall" => cli.multiline_dotall = false,
                    "--pcre2" => cli.engine = EngineKind::Pcre2,
                    "--no-pcre2" => cli.engine = EngineKind::Default,
                    "--auto-hybrid-regex" => cli.engine = EngineKind::Auto,
                    "--text" => {
                        cli.text = true;
                        cli.binary = false;
                    }
                    "--binary" => {
                        cli.binary = true;
                        cli.text = false;
                    }
                    "--search-zip" => cli.search_zip = true,
                    "--no-search-zip" => cli.search_zip = false,
                    "--only-matching" => cli.only_matching = true,
                    "--pretty" => {
                        cli.pretty = true;
                        cli.color = ColorWhen::Always;
                        cli.heading = Some(true);
                        cli.line_number = true;
                    }
                    "--null" => cli.null_sep = true,
                    "--null-data" => {
                        cli.null_data = true;
                        cli.crlf = false;
                        cli.text = true;
                    }
                    "--crlf" => {
                        cli.crlf = true;
                        cli.null_data = false;
                    }
                    "--no-crlf" => cli.crlf = false,
                    "--json" => {
                        cli.json = true;
                        cli.mode = Mode::Lines;
                    }
                    "--stats" => cli.stats = true,
                    "--passthru" => {
                        cli.passthru = true;
                        before_val = None;
                        after_val = None;
                        ctx_val = None;
                    }
                    "--trim" => cli.trim = true,
                    "--vimgrep" => cli.vimgrep = true,
                    "--column" => cli.column = true,
                    "--no-column" => cli.column = false,
                    "--byte-offset" => cli.byte_offset = true,
                    "--no-byte-offset" => cli.byte_offset = false,
                    "--heading" => cli.heading = Some(true),
                    "--no-heading" => cli.heading = Some(false),
                    "--include-zero" => cli.include_zero = true,
                    "--no-include-zero" => cli.include_zero = false,
                    "--max-columns-preview" => cli.max_columns_preview = true,
                    "--no-max-columns-preview" => cli.max_columns_preview = false,
                    "--no-context-separator" => cli.context_separator = None,
                    "--mmap" => cli.mmap = MmapMode::Always,
                    "--no-mmap" => cli.mmap = MmapMode::Never,
                    "--cache" => cli.cache = true,
                    "--no-cache" => cli.cache = false,
                    "--no-unicode" | "--no-pcre2-unicode" => cli.no_unicode = true,
                    "--unicode" | "--pcre2-unicode" => cli.no_unicode = false,
                    "--no-messages" => cli.no_messages = true,
                    "--no-config" => {}
                    "--line-buffered" => cli.line_buffered = true,
                    "--block-buffered" => cli.line_buffered = false,
                    "--glob-case-insensitive" => cli.glob_case_insensitive = true,
                    "--no-glob-case-insensitive" => cli.glob_case_insensitive = false,
                    "--sort-files" => cli.sort = SortMode::Path,
                    "--no-sort-files" => cli.sort = SortMode::None,
                    "--unrestricted" => apply_unrestricted(&mut cli),
                    "--no-encoding" => cli.encoding = Encoding::Auto,
                    "--threads" => {
                        let v = take_value(&args, &mut i, inline, "--threads")?;
                        cli.threads = parse_threads(&v)?;
                    }
                    "--sort" => {
                        let v = take_value(&args, &mut i, inline, "--sort")?;
                        cli.sort = parse_sort(&v, false)?;
                    }
                    "--sortr" => {
                        let v = take_value(&args, &mut i, inline, "--sortr")?;
                        cli.sort = parse_sort(&v, true)?;
                    }
                    "--glob" => {
                        let v = take_value(&args, &mut i, inline, "--glob")?;
                        cli.globs.push(GlobFilter::parse(&v, false));
                    }
                    "--glob-not" => {
                        let v = take_value(&args, &mut i, inline, "--glob-not")?;
                        let neg = if let Some(rest) = v.strip_prefix('!') {
                            rest.to_string()
                        } else {
                            format!("!{v}")
                        };
                        cli.globs.push(GlobFilter::parse(&neg, false));
                    }
                    "--iglob" => {
                        let v = take_value(&args, &mut i, inline, "--iglob")?;
                        cli.globs.push(GlobFilter::parse(&v, true));
                    }
                    "--type" => {
                        let v = take_value(&args, &mut i, inline, "--type")?;
                        cli.types.push(v);
                    }
                    "--type-not" => {
                        let v = take_value(&args, &mut i, inline, "--type-not")?;
                        cli.types_not.push(v);
                    }
                    "--type-add" => {
                        let v = take_value(&args, &mut i, inline, "--type-add")?;
                        type_adds.push(v);
                    }
                    "--type-clear" => {
                        let v = take_value(&args, &mut i, inline, "--type-clear")?;
                        type_clears.push(v);
                    }
                    "--regexp" => {
                        let v = take_value(&args, &mut i, inline, "--regexp")?;
                        extra_patterns.push(v);
                    }
                    "--file" => {
                        let v = take_value(&args, &mut i, inline, "--file")?;
                        pattern_files.push(v);
                    }
                    "--ignore-file" => {
                        let v = take_value(&args, &mut i, inline, "--ignore-file")?;
                        cli.ignore_files.push(v);
                    }
                    "--max-count" => {
                        let v = take_value(&args, &mut i, inline, "--max-count")?;
                        cli.max_count = Some(parse_u64(&v, "--max-count")?);
                    }
                    "--max-depth" | "--maxdepth" => {
                        let v = take_value(&args, &mut i, inline, "--max-depth")?;
                        cli.max_depth = Some(parse_usize(&v, "--max-depth")?);
                    }
                    "--max-filesize" => {
                        let v = take_value(&args, &mut i, inline, "--max-filesize")?;
                        cli.max_filesize = Some(parse_filesize(&v)?);
                    }
                    "--max-columns" => {
                        let v = take_value(&args, &mut i, inline, "--max-columns")?;
                        let n = parse_u64(&v, "--max-columns")?;
                        cli.max_columns = if n == 0 { None } else { Some(n) };
                    }
                    "--replace" => {
                        let v = take_value(&args, &mut i, inline, "--replace")?;
                        cli.replace = Some(v);
                    }
                    "--after-context" => {
                        let v = take_value(&args, &mut i, inline, "--after-context")?;
                        after_val = Some(parse_u64(&v, "--after-context")?);
                        cli.passthru = false;
                    }
                    "--before-context" => {
                        let v = take_value(&args, &mut i, inline, "--before-context")?;
                        before_val = Some(parse_u64(&v, "--before-context")?);
                        cli.passthru = false;
                    }
                    "--context" => {
                        let v = take_value(&args, &mut i, inline, "--context")?;
                        ctx_val = Some(parse_u64(&v, "--context")?);
                        cli.passthru = false;
                    }
                    "--encoding" => {
                        let v = take_value(&args, &mut i, inline, "--encoding")?;
                        cli.encoding = parse_encoding(&v)?;
                    }
                    "--engine" => {
                        let v = take_value(&args, &mut i, inline, "--engine")?;
                        cli.engine = parse_engine(&v)?;
                    }
                    "--color" => {
                        let v = take_value(&args, &mut i, inline, "--color")?;
                        cli.color = parse_color(&v)?;
                    }
                    "--colors" => {
                        let v = take_value(&args, &mut i, inline, "--colors")?;
                        apply_color_spec(&mut cli.colors, &v)?;
                    }
                    "--path-separator" => {
                        let v = take_value(&args, &mut i, inline, "--path-separator")?;
                        cli.path_separator = parse_path_sep(&v)?;
                    }
                    "--field-match-separator" => {
                        let v = take_value(&args, &mut i, inline, "--field-match-separator")?;
                        cli.field_match_sep = unescape_field_sep(&v);
                    }
                    "--field-context-separator" => {
                        let v = take_value(&args, &mut i, inline, "--field-context-separator")?;
                        cli.field_context_sep = unescape_field_sep(&v);
                    }
                    "--context-separator" => {
                        let v = take_value(&args, &mut i, inline, "--context-separator")?;
                        cli.context_separator = Some(v);
                    }
                    "--hyperlink-format" => {
                        let v = take_value(&args, &mut i, inline, "--hyperlink-format")?;
                        cli.hyperlink = parse_hyperlink(&v)?;
                    }
                    other => return Err(format!("unrecognized flag {other}")),
                }
                i += 1;
                continue;
            }

            let bytes = arg.as_bytes();
            let mut k = 1;
            while k < bytes.len() {
                let c = bytes[k] as char;
                match c {
                    'h' => cli.help = true,
                    'V' => cli.version = true,
                    'n' => {
                        cli.line_number = true;
                        cli.no_line_number = false;
                    }
                    'c' => cli.mode = Mode::Count,
                    'l' => cli.mode = Mode::FilesWithMatches,
                    'q' => cli.quiet = true,
                    'F' => cli.fixed = true,
                    'i' => {
                        cli.ignore_case = true;
                        cli.case_sensitive = false;
                        cli.smart_case = false;
                    }
                    's' => {
                        cli.case_sensitive = true;
                        cli.ignore_case = false;
                        cli.smart_case = false;
                    }
                    'S' => {
                        cli.smart_case = true;
                        cli.ignore_case = false;
                        cli.case_sensitive = false;
                    }
                    'w' => {
                        cli.word = true;
                        cli.line_regexp = false;
                    }
                    'x' => {
                        cli.line_regexp = true;
                        cli.word = false;
                    }
                    'v' => cli.invert = true,
                    'N' => {
                        cli.line_number = false;
                        cli.no_line_number = true;
                    }
                    'H' => cli.with_filename = Some(true),
                    'I' => cli.with_filename = Some(false),
                    'o' => cli.only_matching = true,
                    'p' => {
                        cli.pretty = true;
                        cli.color = ColorWhen::Always;
                        cli.heading = Some(true);
                        cli.line_number = true;
                    }
                    'U' => cli.multiline = true,
                    'P' => cli.engine = EngineKind::Pcre2,
                    'L' => cli.follow = true,
                    'a' => {
                        cli.text = true;
                        cli.binary = false;
                    }
                    'z' => cli.search_zip = true,
                    'b' => cli.byte_offset = true,
                    '0' => cli.null_sep = true,
                    '.' => cli.hidden = true,
                    'u' => apply_unrestricted(&mut cli),
                    'j' | 'g' | 'G' | 't' | 'T' | 'e' | 'f' | 'E' | 'm' | 'd' | 'A' | 'B' | 'C'
                    | 'M' | 'r' => {
                        let rest = &arg[k + 1..];
                        let v = if rest.is_empty() {
                            i += 1;
                            args.get(i)
                                .cloned()
                                .ok_or_else(|| format!("flag -{c} needs a value"))?
                        } else {
                            rest.to_string()
                        };
                        match c {
                            'j' => cli.threads = parse_threads(&v)?,
                            'g' => cli.globs.push(GlobFilter::parse(&v, false)),
                            'G' => {
                                let neg = if let Some(rest) = v.strip_prefix('!') {
                                    rest.to_string()
                                } else {
                                    format!("!{v}")
                                };
                                cli.globs.push(GlobFilter::parse(&neg, false));
                            }
                            't' => cli.types.push(v),
                            'T' => cli.types_not.push(v),
                            'e' => extra_patterns.push(v),
                            'f' => pattern_files.push(v),
                            'E' => cli.encoding = parse_encoding(&v)?,
                            'm' => cli.max_count = Some(parse_u64(&v, "-m")?),
                            'd' => cli.max_depth = Some(parse_usize(&v, "-d")?),
                            'A' => {
                                after_val = Some(parse_u64(&v, "-A")?);
                                cli.passthru = false;
                            }
                            'B' => {
                                before_val = Some(parse_u64(&v, "-B")?);
                                cli.passthru = false;
                            }
                            'C' => {
                                ctx_val = Some(parse_u64(&v, "-C")?);
                                cli.passthru = false;
                            }
                            'M' => {
                                let n = parse_u64(&v, "-M")?;
                                cli.max_columns = if n == 0 { None } else { Some(n) };
                            }
                            'r' => cli.replace = Some(v),
                            _ => {}
                        }
                        break;
                    }
                    other => return Err(format!("unrecognized flag -{other}")),
                }
                k += 1;
            }
            i += 1;
        }

        for spec in type_adds {
            cli.type_table.add(&spec)?;
        }
        for name in type_clears {
            cli.type_table.clear(&name);
        }
        if cli.glob_case_insensitive {
            for g in &mut cli.globs {
                g.case_insensitive = true;
            }
        }

        let mut used_stdin_patterns = false;
        for file in &pattern_files {
            let raw = if file == "-" {
                used_stdin_patterns = true;
                let mut buf = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)
                    .map_err(|e| format!("<stdin>: {e}"))?;
                buf
            } else {
                std::fs::read(file).map_err(|e| format!("{file}: {e}"))?
            };
            let text = String::from_utf8(raw)
                .map_err(|_| format!("{file}: found invalid UTF-8 in pattern"))?;
            for line in text.lines() {
                extra_patterns.push(line.trim_end_matches('\r').to_string());
            }
        }
        cli.used_stdin_patterns = used_stdin_patterns;

        if cli.help || cli.version || cli.type_list {
            return Ok(cli);
        }

        let mut fixed = cli.fixed;
        let chosen = if !extra_patterns.is_empty() {
            if let Some(pos) = pattern {
                cli.paths.insert(0, pos);
            }
            let joined = join_patterns(&extra_patterns, fixed);
            if extra_patterns.len() > 1 {
                fixed = false;
            }
            joined
        } else if cli.files_mode {
            String::new()
        } else {
            pattern.ok_or_else(|| "missing PATTERN".to_string())?
        };
        cli.pattern = chosen;
        cli.patterns = if extra_patterns.is_empty() {
            if cli.pattern.is_empty() {
                Vec::new()
            } else {
                vec![cli.pattern.clone()]
            }
        } else {
            extra_patterns
        };
        cli.fixed = fixed;
        cli.before = before_val.or(ctx_val).unwrap_or(0);
        cli.after = after_val.or(ctx_val).unwrap_or(0);
        if cli.vimgrep {
            cli.column = true;
            if cli.with_filename.is_none() {
                cli.with_filename = Some(true);
            }
            cli.line_number = true;
            cli.no_line_number = false;
        }
        if cli.column {
            cli.line_number = true;
            cli.no_line_number = false;
        }
        if !cli.cache {
            if std::env::var_os("BGREP_CACHE").map(|v| v == "1").unwrap_or(false) {
                cli.cache = true;
            }
        }
        Ok(cli)
    }

    fn blank() -> Self {
        Self {
            pattern: String::new(),
            patterns: Vec::new(),
            paths: Vec::new(),
            mode: Mode::Lines,
            line_number: false,
            no_line_number: false,
            with_filename: None,
            quiet: false,
            fixed: false,
            ignore_case: false,
            case_sensitive: false,
            smart_case: false,
            word: false,
            line_regexp: false,
            invert: false,
            threads: default_threads(),
            sort: SortMode::None,
            hidden: false,
            no_ignore: false,
            no_ignore_vcs: false,
            no_ignore_dot: false,
            no_ignore_global: false,
            no_ignore_exclude: false,
            no_ignore_parent: false,
            no_ignore_files: false,
            no_require_git: false,
            ignore_file_case_insensitive: false,
            ignore_files: Vec::new(),
            max_depth: None,
            max_count: None,
            max_filesize: None,
            globs: Vec::new(),
            types: Vec::new(),
            types_not: Vec::new(),
            type_table: TypeTable::builtin(),
            help: false,
            version: false,
            type_list: false,
            files_mode: false,
            json: false,
            stats: false,
            only_matching: false,
            replace: None,
            before: 0,
            after: 0,
            passthru: false,
            vimgrep: false,
            column: false,
            byte_offset: false,
            heading: None,
            trim: false,
            max_columns: None,
            max_columns_preview: false,
            include_zero: false,
            null_sep: false,
            null_data: false,
            crlf: false,
            path_separator: None,
            field_match_sep: b":".to_vec(),
            field_context_sep: b"-".to_vec(),
            context_separator: Some("--".to_string()),
            color: ColorWhen::Auto,
            colors: ColorSpecs::default(),
            hyperlink: false,
            pretty: false,
            multiline: false,
            multiline_dotall: false,
            engine: EngineKind::Default,
            follow: false,
            one_file_system: false,
            text: false,
            binary: false,
            search_zip: false,
            encoding: Encoding::Auto,
            mmap: MmapMode::Auto,
            cache: false,
            no_unicode: false,
            no_messages: false,
            line_buffered: false,
            glob_case_insensitive: false,
            unrestricted: 0,
            used_stdin_patterns: false,
        }
    }

    pub fn needs_rich_search(&self) -> bool {
        self.multiline
            || self.null_data
            || self.crlf
            || self.only_matching
            || self.replace.is_some()
            || self.before > 0
            || self.after > 0
            || self.passthru
            || self.vimgrep
            || self.column
            || self.byte_offset
            || self.heading == Some(true)
            || self.trim
            || self.max_columns.is_some()
            || self.json
            || self.stats
            || self.mode == Mode::CountMatches
            || self.mode == Mode::FilesWithoutMatch
            || self.include_zero
            || self.null_sep
            || self.path_separator.is_some()
            || self.field_match_sep != b":"
            || self.field_context_sep != b"-"
            || self.color_enabled()
            || self.hyperlink
            || self.pretty
            || self.encoding != Encoding::Auto
            || self.search_zip
            || self.invert
            || self.max_count.is_some()
            || self.line_regexp
    }

    pub fn color_enabled(&self) -> bool {
        match self.color {
            ColorWhen::Always => true,
            ColorWhen::Never => false,
            ColorWhen::Auto => color_auto_on(),
        }
    }
}

fn apply_unrestricted(cli: &mut Cli) {
    cli.unrestricted = cli.unrestricted.saturating_add(1);
    if cli.unrestricted == 1 {
        cli.no_ignore = true;
    } else if cli.unrestricted == 2 {
        cli.hidden = true;
    } else if cli.unrestricted >= 3 {
        cli.binary = true;
        cli.text = false;
    }
}

fn join_patterns(pats: &[String], fixed: bool) -> String {
    if pats.len() == 1 {
        return pats[0].clone();
    }
    if fixed {
        pats.iter()
            .map(|p| regex_escape(p))
            .collect::<Vec<_>>()
            .join("|")
    } else {
        pats.iter()
            .map(|p| format!("(?:{p})"))
            .collect::<Vec<_>>()
            .join("|")
    }
}

fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

fn split_long(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    }
}

fn take_value(args: &[String], i: &mut usize, inline: Option<&str>, flag: &str) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("flag {flag} needs a value"))
}

fn parse_threads(v: &str) -> Result<usize, String> {
    let n: usize = v
        .parse()
        .map_err(|_| format!("invalid thread count '{v}'"))?;
    Ok(n.max(1))
}

fn parse_sort(v: &str, reverse: bool) -> Result<SortMode, String> {
    Ok(match (v, reverse) {
        ("path", false) => SortMode::Path,
        ("path", true) => SortMode::PathRev,
        ("modified", false) => SortMode::Modified,
        ("modified", true) => SortMode::ModifiedRev,
        ("accessed", false) => SortMode::Accessed,
        ("accessed", true) => SortMode::AccessedRev,
        ("created", false) => SortMode::Created,
        ("created", true) => SortMode::CreatedRev,
        ("none", _) => SortMode::None,
        (other, _) => return Err(format!("unsupported --sort value '{other}'")),
    })
}

fn parse_u64(v: &str, flag: &str) -> Result<u64, String> {
    let s = v.strip_prefix('+').unwrap_or(v);
    s.parse()
        .map_err(|_| format!("invalid value '{v}' for {flag}"))
}

fn parse_usize(v: &str, flag: &str) -> Result<usize, String> {
    parse_u64(v, flag).map(|n| n as usize)
}

fn parse_filesize(text: &str) -> Result<u64, String> {
    if text.is_empty() {
        return Err("invalid empty size".into());
    }
    let bytes = text.as_bytes();
    let last = bytes[bytes.len() - 1];
    let (digits, mult) = match last {
        b'K' | b'k' => (&text[..text.len() - 1], 1024u64),
        b'M' | b'm' => (&text[..text.len() - 1], 1_048_576),
        b'G' | b'g' => (&text[..text.len() - 1], 1_073_741_824),
        _ => (text, 1),
    };
    let n: u64 = digits
        .parse()
        .map_err(|_| format!("invalid size '{text}'"))?;
    n.checked_mul(mult)
        .ok_or_else(|| format!("size '{text}' too large"))
}

fn parse_encoding(val: &str) -> Result<Encoding, String> {
    let low = val.to_ascii_lowercase();
    Ok(match low.as_str() {
        "auto" => Encoding::Auto,
        "none" => Encoding::None,
        "utf-8" | "utf8" => Encoding::Utf8,
        "utf-16" | "utf16" => Encoding::Utf16,
        "utf-16le" | "utf16le" => Encoding::Utf16Le,
        "utf-16be" | "utf16be" => Encoding::Utf16Be,
        "latin1" | "latin-1" | "iso-8859-1" | "iso_8859_1" | "l1" | "iso-ir-100" | "cp819"
        | "ibm819" => Encoding::Latin1,
        "windows-1252" | "cp1252" | "win1252" | "x-cp1252" | "ascii" | "us-ascii"
        | "ansi_x3.4-1968" => Encoding::Windows1252,
        other => return Err(format!("unknown encoding '{other}'")),
    })
}

fn parse_engine(val: &str) -> Result<EngineKind, String> {
    match val {
        "default" => Ok(EngineKind::Default),
        "pcre2" => Ok(EngineKind::Pcre2),
        "auto" => Ok(EngineKind::Auto),
        other => Err(format!("unrecognized regex engine '{other}'")),
    }
}

fn stdout_is_tty() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

fn color_auto_on() -> bool {
    if !stdout_is_tty() {
        return false;
    }
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var("CLICOLOR").ok().as_deref() == Some("0") {
        return false;
    }
    match std::env::var("TERM") {
        Ok(term) if term == "dumb" => false,
        Ok(_) => true,
        Err(_) => cfg!(windows),
    }
}

pub fn stdin_is_readable() -> bool {
    use std::io::IsTerminal;
    !std::io::stdin().is_terminal()
}

fn parse_hyperlink(val: &str) -> Result<bool, String> {
    if val == "none" {
        Ok(false)
    } else if val == "default"
        || val == "file"
        || val == "grep+"
        || val == "kitty"
        || val == "vscode"
        || val == "vscode-insiders"
        || val.starts_with("file://")
    {
        Ok(true)
    } else {
        Err(format!(
            "invalid hyperlink format '{val}' (expected none or default)"
        ))
    }
}

pub fn argv_has_no_messages(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--no-messages")
}

pub fn argv_has_no_config(args: &[String]) -> bool {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--" {
            break;
        }
        if arg == "--no-config" {
            return true;
        }
        if arg.starts_with("--") {
            let (name, inline) = split_long(arg);
            if inline.is_none() && long_flag_takes_value(name) {
                skip_next = true;
            }
        } else if arg.starts_with('-') && arg.len() > 1 {
            let bytes = arg.as_bytes();
            for k in 1..bytes.len() {
                if short_flag_takes_value(bytes[k] as char) {
                    skip_next = k + 1 == bytes.len();
                    break;
                }
            }
        }
    }
    false
}

fn long_flag_takes_value(name: &str) -> bool {
    matches!(
        name,
        "--threads"
            | "--sort"
            | "--sortr"
            | "--glob"
            | "--glob-not"
            | "--iglob"
            | "--type"
            | "--type-not"
            | "--type-add"
            | "--type-clear"
            | "--regexp"
            | "--file"
            | "--ignore-file"
            | "--max-count"
            | "--max-depth"
            | "--maxdepth"
            | "--max-filesize"
            | "--max-columns"
            | "--replace"
            | "--after-context"
            | "--before-context"
            | "--context"
            | "--encoding"
            | "--engine"
            | "--color"
            | "--colors"
            | "--path-separator"
            | "--field-match-separator"
            | "--field-context-separator"
            | "--context-separator"
            | "--hyperlink-format"
    )
}

fn short_flag_takes_value(c: char) -> bool {
    matches!(c, 'j' | 'g' | 'G' | 't' | 'T' | 'e' | 'f' | 'E' | 'm' | 'd' | 'A' | 'B' | 'C' | 'M' | 'r')
}

pub fn load_config_args(args: &[String]) -> Result<Vec<String>, String> {
    if argv_has_no_config(args) {
        return Ok(args.to_vec());
    }
    let path = std::env::var("BGREP_CONFIG_PATH")
        .ok()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            std::env::var("RIPGREP_CONFIG_PATH")
                .ok()
                .filter(|p| !p.is_empty())
        });
    let Some(path) = path else {
        return Ok(args.to_vec());
    };
    let raw = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                format!("bgrep-rs: {path}: {e}\n").as_bytes(),
            );
            return Ok(args.to_vec());
        }
    };
    let mut out = parse_config_bytes(&raw);
    out.extend(args.iter().cloned());
    Ok(out)
}

fn parse_config_bytes(raw: &[u8]) -> Vec<String> {
    let start = if raw.len() >= 3 && raw[0] == 0xEF && raw[1] == 0xBB && raw[2] == 0xBF {
        3
    } else {
        0
    };
    let text = String::from_utf8_lossy(&raw[start..]);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        out.push(line.to_string());
    }
    out
}

fn parse_color(val: &str) -> Result<ColorWhen, String> {
    match val {
        "never" | "no" => Ok(ColorWhen::Never),
        "always" | "yes" | "ansi" => Ok(ColorWhen::Always),
        "auto" => Ok(ColorWhen::Auto),
        other => Err(format!("invalid color '{other}'")),
    }
}

fn parse_path_sep(val: &str) -> Result<Option<u8>, String> {
    let bytes = unescape_field_sep(val);
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() != 1 {
        return Err("path separator must be exactly one byte".into());
    }
    if bytes[0] >= 0x80 {
        return Err("path separator byte at or above \\x80 is not valid UTF-8".into());
    }
    Ok(Some(bytes[0]))
}

pub fn unescape_field_sep(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        i += 1;
        if c != b'\\' || i >= bytes.len() {
            out.push(c);
            continue;
        }
        let e = bytes[i];
        i += 1;
        match e {
            b'0' => out.push(0),
            b'\\' => out.push(b'\\'),
            b'r' => out.push(b'\r'),
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'x' => {
                if i >= bytes.len() {
                    out.extend_from_slice(b"\\x");
                } else {
                    let b1 = bytes[i];
                    i += 1;
                    match hex_nibble(b1) {
                        None => {
                            out.extend_from_slice(b"\\x");
                            out.push(b1);
                        }
                        Some(hi) => {
                            if i >= bytes.len() {
                                out.extend_from_slice(b"\\x");
                                out.push(b1);
                            } else {
                                let b2 = bytes[i];
                                i += 1;
                                match hex_nibble(b2) {
                                    None => {
                                        out.extend_from_slice(b"\\x");
                                        out.push(b1);
                                        out.push(b2);
                                    }
                                    Some(lo) => out.push((hi << 4) | lo),
                                }
                            }
                        }
                    }
                }
            }
            other => {
                out.push(b'\\');
                out.push(other);
            }
        }
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl Default for Cli {
    fn default() -> Self {
        let mut cli = Self::blank();
        cli.threads = 1;
        cli
    }
}
