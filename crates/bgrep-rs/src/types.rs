//! Built-in ripgrep-compatible file types for `-t` / `-T` / `--type-add`.

use std::path::Path;

#[derive(Clone, Debug)]
pub struct TypeTable {
    defs: Vec<(String, Vec<String>)>,
}

impl TypeTable {
    pub fn builtin() -> Self {
        Self {
            defs: BUILTIN
                .iter()
                .map(|(n, g)| (n.to_string(), split_csv(g)))
                .collect(),
        }
    }

    pub fn add(&mut self, raw: &str) -> Result<(), String> {
        let Some((name, spec)) = raw.split_once(':') else {
            return Err(format!("invalid definition '{raw}' (format is type:glob)"));
        };
        if name.is_empty() || spec.is_empty() {
            return Err(format!("invalid definition '{raw}' (format is type:glob)"));
        }
        let mut globs = Vec::new();
        if let Some(targets) = spec.strip_prefix("include:") {
            for part in targets.split(',') {
                if part.is_empty() {
                    return Err(format!("invalid definition '{raw}' (empty include target)"));
                }
                let Some((_, g)) = self.defs.iter().find(|(n, _)| n == part) else {
                    return Err(format!("unrecognized file type '{part}'"));
                };
                globs.extend(g.clone());
            }
        } else {
            globs.extend(split_csv(spec));
        }
        if let Some((_, existing)) = self.defs.iter_mut().find(|(n, _)| n == name) {
            existing.extend(globs);
        } else {
            self.defs.push((name.to_string(), globs));
        }
        Ok(())
    }

    pub fn clear(&mut self, name: &str) {
        self.defs.retain(|(n, _)| n != name);
    }

    pub fn known(&self, name: &str) -> bool {
        self.defs.iter().any(|(n, _)| n == name)
    }

    pub fn list_text(&self) -> String {
        let mut names: Vec<_> = self.defs.iter().collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = String::new();
        for (name, globs) in names {
            out.push_str(name);
            out.push_str(": ");
            out.push_str(&globs.join(", "));
            out.push('\n');
        }
        out
    }

    pub fn matches(&self, path: &Path, types: &[String], types_not: &[String]) -> bool {
        if types.is_empty() && types_not.is_empty() {
            return true;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let display = path.to_string_lossy().replace('\\', "/");
        if !types.is_empty() {
            let mut hit = false;
            for t in types {
                if self.type_hits(t, &name, &display) {
                    hit = true;
                    break;
                }
            }
            if !hit {
                return false;
            }
        }
        for t in types_not {
            if self.type_hits(t, &name, &display) {
                return false;
            }
        }
        true
    }

    fn type_hits(&self, name: &str, file_name: &str, display: &str) -> bool {
        let Some((_, globs)) = self.defs.iter().find(|(n, _)| n == name) else {
            let ext = Path::new(file_name)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            return ext.eq_ignore_ascii_case(name);
        };
        globs.iter().any(|g| glob_hit(g, file_name, display))
    }
}

fn split_csv(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn glob_hit(pat: &str, file_name: &str, display: &str) -> bool {
    crate::walk::glob_match_pub(pat, file_name) || crate::walk::glob_match_pub(pat, display)
}

const BUILTIN: &[(&str, &str)] = &[
    ("ada", "*.adb, *.ads"),
    ("agda", "*.agda, *.lagda"),
    ("aidl", "*.aidl"),
    ("alire", "alire.toml"),
    ("amake", "*.bp, *.mk"),
    ("asciidoc", "*.adoc, *.asc, *.asciidoc"),
    ("asm", "*.S, *.asm, *.s"),
    ("asp", "*.ascx, *.ascx.cs, *.ascx.vb, *.asp, *.aspx, *.aspx.cs, *.aspx.vb"),
    ("ats", "*.ats, *.dats, *.hats, *.sats"),
    ("avro", "*.avdl, *.avpr, *.avsc"),
    ("awk", "*.awk"),
    ("bat", "*.bat"),
    ("batch", "*.bat"),
    ("bazel", "*.BUILD, *.bazel, *.bazelrc, *.bzl, BUILD, MODULE.bazel, WORKSPACE, WORKSPACE.bazel, WORKSPACE.bzlmod"),
    ("bitbake", "*.bb, *.bbappend, *.bbclass, *.conf, *.inc"),
    ("blood", "*.blood"),
    ("boxlang", "*.bx, *.bxm, *.bxs"),
    ("brotli", "*.br"),
    ("buildstream", "*.bst"),
    ("bzip2", "*.bz2, *.tbz2"),
    ("c", "*.[chH], *.[chH].in, *.cats"),
    ("c3", "*.c3, *.c3i, *.c3t"),
    ("cabal", "*.cabal"),
    ("candid", "*.did"),
    ("carp", "*.carp"),
    ("cbor", "*.cbor"),
    ("ceylon", "*.ceylon"),
    ("cfg", "*.cfg, *.conf, *.config, *.ini"),
    ("cfml", "*.cfc, *.cfm"),
    ("clj", "*.clj, *.cljc, *.cljs, *.cljx"),
    ("clojure", "*.clj, *.cljc, *.cljs, *.cljx"),
    ("cmake", "*.cmake, CMakeLists.txt"),
    ("cmd", "*.bat, *.cmd"),
    ("cml", "*.cml"),
    ("coffeescript", "*.coffee"),
    ("config", "*.cfg, *.conf, *.config, *.ini"),
    ("container", "*Containerfile*, *Dockerfile*"),
    ("coq", "*.v"),
    ("cpp", "*.[ChH], *.[ChH].in, *.[ch]pp, *.[ch]pp.in, *.[ch]xx, *.[ch]xx.in, *.cc, *.cc.in, *.hh, *.hh.in, *.inl"),
    ("creole", "*.creole"),
    ("crystal", "*.cr, *.ecr, Projectfile, shard.yml"),
    ("cs", "*.cs"),
    ("csharp", "*.cs"),
    ("cshtml", "*.cshtml"),
    ("csproj", "*.csproj"),
    ("css", "*.css, *.scss"),
    ("csv", "*.csv"),
    ("cuda", "*.cu, *.cuh"),
    ("cython", "*.pxd, *.pxi, *.pyx"),
    ("d", "*.d"),
    ("dart", "*.dart"),
    ("devicetree", "*.dts, *.dtsi, *.dtso"),
    ("dhall", "*.dhall"),
    ("diff", "*.diff, *.patch"),
    ("dita", "*.dita, *.ditamap, *.ditaval"),
    ("docker", "*Dockerfile*"),
    ("dockercompose", "docker-compose.*.yml, docker-compose.yml"),
    ("dockerfile", "*Dockerfile*"),
    ("dts", "*.dts, *.dtsi"),
    ("dvc", "*.dvc, Dvcfile"),
    ("ebuild", "*.ebuild, *.eclass"),
    ("edn", "*.edn"),
    ("elisp", "*.el"),
    ("elixir", "*.eex, *.ex, *.exs, *.heex, *.leex, *.livemd"),
    ("elm", "*.elm"),
    ("erb", "*.erb"),
    ("erl", "*.erl, *.hrl"),
    ("erlang", "*.erl, *.hrl"),
    ("ex", "*.eex, *.ex, *.exs, *.heex, *.leex, *.livemd"),
    ("fennel", "*.fnl"),
    ("fidl", "*.fidl"),
    ("fish", "*.fish"),
    ("flatbuffers", "*.fbs"),
    ("fortran", "*.F, *.F77, *.F90, *.F95, *.f, *.f77, *.f90, *.f95, *.pfo"),
    ("fsharp", "*.fs, *.fsi, *.fsx"),
    ("fut", "*.fut"),
    ("gap", "*.g, *.gap, *.gd, *.gi, *.tst"),
    ("gdscript", "*.gd"),
    ("gleam", "*.gleam"),
    ("glsl", "*.comp, *.frag, *.geom, *.glsl, *.tesc, *.tese, *.vert"),
    ("gn", "*.gn, *.gni"),
    ("go", "*.go"),
    ("gprbuild", "*.gpr"),
    ("gradle", "*.gradle, *.gradle.kts, gradle-wrapper.*, gradle.properties, gradlew, gradlew.bat"),
    ("graphql", "*.graphql, *.graphqls"),
    ("groovy", "*.gradle, *.groovy"),
    ("gzip", "*.gz, *.tgz"),
    ("h", "*.h, *.hh, *.hpp"),
    ("haml", "*.haml"),
    ("hare", "*.ha"),
    ("haskell", "*.c2hs, *.cpphs, *.hs, *.hsc, *.lhs"),
    ("hbs", "*.hbs"),
    ("hs", "*.hs, *.lhs"),
    ("html", "*.ejs, *.htm, *.html"),
    ("hurl", "*.hurl"),
    ("hy", "*.hy"),
    ("idris", "*.idr, *.lidr"),
    ("ini", "*.cfg, *.conf, *.config, *.ini"),
    ("janet", "*.janet"),
    ("java", "*.java, *.jsp, *.jspx, *.properties"),
    ("javascript", "*.cjs, *.js, *.jsx, *.mjs, *.vue"),
    ("jinja", "*.j2, *.jinja, *.jinja2"),
    ("jl", "*.jl"),
    ("js", "*.cjs, *.js, *.jsx, *.mjs, *.vue"),
    ("json", "*.json, *.sarif, composer.lock"),
    ("jsonl", "*.jsonl"),
    ("julia", "*.jl"),
    ("jupyter", "*.ipynb, *.jpynb"),
    ("k", "*.k"),
    ("kconfig", "Kconfig, Kconfig.*"),
    ("kotlin", "*.kt, *.kts"),
    ("kt", "*.kt, *.kts"),
    ("lean", "*.lean"),
    ("less", "*.less"),
    ("license", "*[.-]LICEN[CS]E*, COPYING, LICENSE, LICENCE"),
    ("lilypond", "*.ily, *.ly"),
    ("lisp", "*.el, *.jl, *.lisp, *.lsp"),
    ("llvm", "*.ll"),
    ("lock", "*.lock, package-lock.json"),
    ("log", "*.log"),
    ("lua", "*.lua"),
    ("lz4", "*.lz4"),
    ("lzma", "*.lzma"),
    ("m4", "*.ac, *.m4"),
    ("make", "*.mak, *.mk, Makefile, makefile, GNUmakefile"),
    ("mako", "*.mako, *.mao"),
    ("man", "*.[0-9], *.[0-9lnpx]"),
    ("markdown", "*.markdown, *.md, *.mdown, *.mdwn, *.mdx, *.mkd, *.mkdn"),
    ("matlab", "*.m"),
    ("md", "*.markdown, *.md, *.mdown, *.mdwn, *.mdx, *.mkd, *.mkdn"),
    ("meson", "meson.build, meson.options, meson_options.txt"),
    ("metal", "*.metal"),
    ("minified", "*.min.css, *.min.html, *.min.js"),
    ("mint", "*.mint"),
    ("mk", "mkfile"),
    ("ml", "*.ml"),
    ("mojo", "*.mojo"),
    ("motoko", "*.mo"),
    ("msbuild", "*.csproj, *.fsproj, *.proj, *.props, *.sln, *.vcxproj"),
    ("nim", "*.nim, *.nimble, *.nimf, *.nims"),
    ("ninja", "*.ninja"),
    ("nix", "*.nix"),
    ("objc", "*.h, *.m"),
    ("objcpp", "*.h, *.mm"),
    ("ocaml", "*.ml, *.mli, *.mll, *.mly"),
    ("org", "*.org, *.org_archive"),
    ("pants", "BUILD"),
    ("pascal", "*.dpr, *.inc, *.lpr, *.pas, *.pp"),
    ("pdf", "*.pdf"),
    ("perl", "*.PL, *.perl, *.pl, *.plh, *.plx, *.pm, *.t"),
    ("php", "*.php, *.php3, *.php4, *.php5, *.php7, *.php8, *.pht, *.phtml"),
    ("pkgbuild", "PKGBUILD"),
    ("pl", "*.PL, *.perl, *.pl, *.plh, *.plx, *.pm, *.t"),
    ("po", "*.po"),
    ("pod", "*.pod"),
    ("postscript", "*.eps, *.ps"),
    ("powershell", "*.ps1, *.psm1, *.psd1"),
    ("prolog", "*.P, *.pl, *.pro, *.prolog"),
    ("proto", "*.proto"),
    ("protobuf", "*.proto"),
    ("ps", "*.ps1, *.psm1, *.psd1"),
    ("puppet", "*.epp, *.erb, *.pp, *.rb"),
    ("purs", "*.purs"),
    ("pwsh", "*.ps1, *.psm1, *.psd1"),
    ("py", "*.py, *.pyi"),
    ("python", "*.py, *.pyi"),
    ("qmake", "*.prf, *.pri, *.pro"),
    ("qml", "*.qml"),
    ("qrc", "*.qrc"),
    ("r", "*.R, *.Rmd, *.Rnw, *.r, *.rmd, *.rnw"),
    ("racket", "*.rkt"),
    ("raku", "*.p6, *.pl6, *.pm6, *.raku, *.rakudoc, *.rakumod, *.rakutest"),
    ("rb", "*.gemspec, *.rake, *.rb, *.rbw, Gemfile, Rakefile"),
    ("rdoc", "*.rdoc"),
    ("readme", "*README, README*"),
    ("reasonml", "*.re, *.rei"),
    ("red", "*.r, *.red, *.reds"),
    ("rego", "*.rego"),
    ("rescript", "*.res, *.resi"),
    ("robot", "*.robot"),
    ("rocq", "*.v"),
    ("rs", "*.rs"),
    ("rst", "*.rst"),
    ("ruby", "*.gemspec, *.rake, *.rb, *.rbw, Gemfile, Rakefile"),
    ("rust", "*.rs"),
    ("sass", "*.sass, *.scss"),
    ("scala", "*.sbt, *.scala"),
    ("scdoc", "*.scd, *.scdoc"),
    ("scheme", "*.sc, *.scm, *.sld, *.ss"),
    ("scss", "*.scss"),
    ("seed7", "*.s7i, *.sd7"),
    ("sh", "*.bash, *.sh, *.zsh, .bashrc, .profile"),
    ("slim", "*.skim, *.slim, *.slime"),
    ("smarty", "*.tpl"),
    ("sml", "*.sig, *.sml"),
    ("sol", "*.sol"),
    ("solidity", "*.sol"),
    ("soy", "*.soy"),
    ("spark", "*.spark"),
    ("spec", "*.spec"),
    ("sql", "*.psql, *.sql"),
    ("ssa", "*.ssa"),
    ("stylus", "*.styl"),
    ("sv", "*.h, *.sv, *.svh, *.v, *.vg"),
    ("svelte", "*.svelte, *.svelte.ts"),
    ("svg", "*.svg"),
    ("swift", "*.swift"),
    ("swig", "*.def, *.i"),
    ("systemd", "*.service, *.socket, *.target, *.timer"),
    ("taskpaper", "*.taskpaper"),
    ("tcl", "*.tcl"),
    ("tex", "*.bib, *.cls, *.dtx, *.ins, *.ltx, *.sty, *.tex"),
    ("texinfo", "*.texi"),
    ("textile", "*.textile"),
    ("tf", "*.tf, *.tfvars, *.tf.json"),
    ("thrift", "*.thrift"),
    ("toit", "*.toit"),
    ("toml", "*.toml, Cargo.lock"),
    ("ts", "*.cts, *.mts, *.ts, *.tsx"),
    ("twig", "*.twig"),
    ("txt", "*.txt"),
    ("typescript", "*.cts, *.mts, *.ts, *.tsx"),
    ("typoscript", "*.ts, *.typoscript"),
    ("typst", "*.typ"),
    ("usd", "*.usd, *.usda, *.usdc"),
    ("v", "*.v, *.vsh"),
    ("vala", "*.vala"),
    ("vb", "*.vb"),
    ("vcl", "*.vcl"),
    ("verilog", "*.sv, *.svh, *.v, *.vh"),
    ("vhdl", "*.vhd, *.vhdl"),
    ("vim", "*.vim, .vimrc, vimrc"),
    ("vimscript", "*.vim, .vimrc, vimrc"),
    ("vue", "*.vue"),
    ("wasm", "*.wasm, *.wat"),
    ("webidl", "*.idl, *.webidl, *.widl"),
    ("wgsl", "*.wgsl"),
    ("wiki", "*.mediawiki, *.wiki"),
    ("xml", "*.dtd, *.xml, *.xsd, *.xsl, *.xslt"),
    ("xz", "*.txz, *.xz"),
    ("yacc", "*.y"),
    ("yaml", "*.yaml, *.yml"),
    ("yang", "*.yang"),
    ("yml", "*.yaml, *.yml"),
    ("z", "*.Z"),
    ("zig", "*.zig"),
    ("zsh", "*.zsh, .zshrc, zshrc"),
    ("zstd", "*.zst, *.zstd"),
];
