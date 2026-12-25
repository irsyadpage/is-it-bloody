//! Command-line flags for the subset of ripgrep used by the benchmark.

use crate::walk::GlobFilter;

pub const HELP: &str = "\
bgrep-rs-port — recursive line search, close to Blood bgrep

Usage: bgrep-rs-port [OPTIONS] PATTERN [PATH...]

Options:
  -n, --line-number         Show line numbers
  -c, --count               Show count of matching lines per file
  -l, --files-with-matches  Show only the names of files with matches
  -q, --quiet               Do not print matches
  -F, --fixed-strings       PATTERN is a literal string
  -i, --ignore-case         Case insensitive search
  -w, --word-regexp         Match whole words
  -j, --threads NUM         Worker threads (1 disables parallelism)
  -H, --with-filename       Always print the file path
  -I, --no-filename         Never print the file path
      --sort path           Sort results by path
      --hidden              Search hidden files and directories
      --no-ignore           Ignore .gitignore / .ignore files
  -g, --glob GLOB           Include or exclude files by glob
  -t, --type TYPE           Only search files of TYPE
  -h, --help                Show help
  -V, --version             Show version
";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Lines,
    Count,
    FilesWithMatches,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortMode {
    None,
    Path,
}

#[derive(Clone, Debug)]
pub struct Cli {
    pub pattern: String,
    pub paths: Vec<String>,
    pub mode: Mode,
    pub line_number: bool,
    pub with_filename: Option<bool>,
    pub quiet: bool,
    pub fixed: bool,
    pub ignore_case: bool,
    pub word: bool,
    pub threads: usize,
    pub sort: SortMode,
    pub hidden: bool,
    #[allow(dead_code)]
    pub no_ignore: bool,
    pub globs: Vec<GlobFilter>,
    pub types: Vec<String>,
    pub help: bool,
    pub version: bool,
}

impl Cli {
    pub fn parse<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut pattern = None;
        let mut paths = Vec::new();
        let mut mode = Mode::Lines;
        let mut line_number = false;
        let mut with_filename = None;
        let mut quiet = false;
        let mut fixed = false;
        let mut ignore_case = false;
        let mut word = false;
        let mut threads = default_threads();
        let mut sort = SortMode::None;
        let mut hidden = false;
        let mut no_ignore = false;
        let mut globs = Vec::new();
        let mut types = Vec::new();
        let mut help = false;
        let mut version = false;
        let mut no_more_flags = false;
        let mut positional_only_pattern = true;

        let args: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if no_more_flags || !arg.starts_with('-') || arg == "-" {
                if pattern.is_none() && positional_only_pattern {
                    pattern = Some(arg.clone());
                    positional_only_pattern = false;
                } else {
                    paths.push(arg.clone());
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
                    "--help" => help = true,
                    "--version" => version = true,
                    "--line-number" => line_number = true,
                    "--count" => mode = Mode::Count,
                    "--files-with-matches" => mode = Mode::FilesWithMatches,
                    "--quiet" => quiet = true,
                    "--fixed-strings" => fixed = true,
                    "--ignore-case" => ignore_case = true,
                    "--word-regexp" => word = true,
                    "--with-filename" => with_filename = Some(true),
                    "--no-filename" => with_filename = Some(false),
                    "--hidden" => hidden = true,
                    "--no-ignore" => no_ignore = true,
                    "--threads" => {
                        let v = take_value(&args, &mut i, inline, "--threads")?;
                        threads = parse_threads(&v)?;
                    }
                    "--sort" => {
                        let v = take_value(&args, &mut i, inline, "--sort")?;
                        sort = parse_sort(&v)?;
                    }
                    "--glob" => {
                        let v = take_value(&args, &mut i, inline, "--glob")?;
                        globs.push(GlobFilter::parse(&v));
                    }
                    "--type" => {
                        let v = take_value(&args, &mut i, inline, "--type")?;
                        types.push(v);
                    }
                    other => return Err(format!("unrecognized flag {other}")),
                }
                i += 1;
                continue;
            }

            // Short flags, possibly clustered: -nH, -j1, -g*.rs
            let bytes = arg.as_bytes();
            let mut k = 1;
            while k < bytes.len() {
                let c = bytes[k] as char;
                match c {
                    'h' => help = true,
                    'V' => version = true,
                    'n' => line_number = true,
                    'c' => mode = Mode::Count,
                    'l' => mode = Mode::FilesWithMatches,
                    'q' => quiet = true,
                    'F' => fixed = true,
                    'i' => ignore_case = true,
                    'w' => word = true,
                    'H' => with_filename = Some(true),
                    'I' => with_filename = Some(false),
                    'j' => {
                        let rest = &arg[k + 1..];
                        let v = if rest.is_empty() {
                            i += 1;
                            args.get(i)
                                .cloned()
                                .ok_or_else(|| "flag -j needs a value".to_string())?
                        } else {
                            rest.to_string()
                        };
                        threads = parse_threads(&v)?;
                        break;
                    }
                    'g' => {
                        let rest = &arg[k + 1..];
                        let v = if rest.is_empty() {
                            i += 1;
                            args.get(i)
                                .cloned()
                                .ok_or_else(|| "flag -g needs a value".to_string())?
                        } else {
                            rest.to_string()
                        };
                        globs.push(GlobFilter::parse(&v));
                        break;
                    }
                    't' => {
                        let rest = &arg[k + 1..];
                        let v = if rest.is_empty() {
                            i += 1;
                            args.get(i)
                                .cloned()
                                .ok_or_else(|| "flag -t needs a value".to_string())?
                        } else {
                            rest.to_string()
                        };
                        types.push(v);
                        break;
                    }
                    other => return Err(format!("unrecognized flag -{other}")),
                }
                k += 1;
            }
            i += 1;
        }

        if help || version {
            return Ok(Self {
                pattern: String::new(),
                paths,
                mode,
                line_number,
                with_filename,
                quiet,
                fixed,
                ignore_case,
                word,
                threads,
                sort,
                hidden,
                no_ignore,
                globs,
                types,
                help,
                version,
            });
        }

        let pattern = pattern.ok_or_else(|| "missing PATTERN".to_string())?;
        Ok(Self {
            pattern,
            paths,
            mode,
            line_number,
            with_filename,
            quiet,
            fixed,
            ignore_case,
            word,
            threads,
            sort,
            hidden,
            no_ignore,
            globs,
            types,
            help,
            version,
        })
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

fn parse_sort(v: &str) -> Result<SortMode, String> {
    match v {
        "path" => Ok(SortMode::Path),
        "none" => Ok(SortMode::None),
        other => Err(format!("unsupported --sort value '{other}'")),
    }
}
