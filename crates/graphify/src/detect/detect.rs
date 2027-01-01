//! Port of `detect.go`.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};

use gostd::filepath::{DirEntry, Walk, base_bytes, clean_bytes, eval_symlinks, join_bytes};
use gostd::regexp::Regexp;

use super::gitignore::{Ignorer, linked_worktree_main_root, new_ignorer};
use crate::analyze::UPSTREAM_CODE_EXTS;
use crate::goerr::path_error;
use crate::idutil::{make_id, salt_id};
use crate::langfamily::lang_ext;

/// The bytes of a path (Go holds a path as a byte string).
pub(super) fn bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_bytes()
}

/// A path from raw bytes.
pub(super) fn path_of(b: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(b))
}

/// Go `filepath.Join(elems...)` on bytes.
pub(super) fn join(elems: &[&[u8]]) -> PathBuf {
    path_of(&join_bytes(elems))
}

/// Go `filepath.Clean`.
pub(super) fn clean(p: &Path) -> PathBuf {
    path_of(&clean_bytes(bytes(p)))
}

/// Go `filepath.Dir`: everything before the last slash, cleaned.
pub(super) fn dir_of(p: &Path) -> PathBuf {
    let b = bytes(p);
    let end = b.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
    path_of(&clean_bytes(&b[..end]))
}

/// Go `detect.IsSensitive`: whether the slash-relative path `rel` names a file that must not be
/// read (keys, credentials, env files).
pub fn is_sensitive(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let name = parts[parts.len() - 1];
    // Parents only: a root file named "credentials" is handled by name patterns. D-223: names
    // fold case, and source under an ambiguous dir (secrets/) falls through to the name checks.
    // ASCII folding is enough: no non-ASCII letter lowercases into these names.
    let parents = &parts[..parts.len() - 1];
    let under = |dirs: &[&str]| {
        parents
            .iter()
            .any(|p| dirs.iter().any(|d| p.eq_ignore_ascii_case(d)))
    };
    if under(CREDENTIAL_STORE_DIRS)
        || (under(AMBIGUOUS_SENSITIVE_DIRS) && !is_graphable_source(name))
    {
        return true;
    }
    if SENSITIVE_PATTERNS.iter().any(|p| p.match_string(name)) {
        return true;
    }
    // Stage 3: generic secret keywords, only when load-bearing in the name; real source files
    // are exempt, data and document formats are not (detect.go:786-796).
    if generic_keyword_hit(name) {
        return !(is_graphable_source(name) || is_prose_note(name));
    }
    false
}

/// Upstream `_is_graphable_source`: real source code, not a document or a data format.
fn is_graphable_source(name: &str) -> bool {
    let ext = gostd::strings::to_lower(gostd::filepath::ext(name));
    let ext = ext.as_str();
    SUPPORTED_EXTENSIONS.contains(&ext)
        && !DOCUMENT_EXTS.contains(&ext)
        && !SECRET_PRONE_DATA_EXTS.contains(&ext)
}

/// D-196, upstream `_is_prose_note`: a prose file (`.md`, `.rst`, ...) whose stem (name minus its
/// last extension, leading dots dropped) is not exactly a bare keyword (`CURLOPT_PASSWORD.md` is
/// a note, `secrets.md` a dump) is not dropped for the generic keyword.
fn is_prose_note(name: &str) -> bool {
    let ext = gostd::strings::to_lower(gostd::filepath::ext(name));
    if ![".md", ".markdown", ".rst", ".org", ".adoc", ".tex"].contains(&ext.as_str()) {
        return false;
    }
    let stem = py_stem(name);
    // D-222: a bare plural `tokens` (TOKENS.md) is a design-token note, not a dump.
    stem.eq_ignore_ascii_case("tokens")
        || !GENERIC_KEYWORD_PATTERNS.iter().any(|p| {
            p.find_string_index(stem)
                .is_some_and(|(a, b)| a == 0 && b == stem.len())
        })
}

/// Upstream `Path(name).stem.lstrip('.') or Path(name).stem`: the name minus its last extension
/// (leading dots are not one), then its leading dots dropped unless nothing is left.
fn py_stem(name: &str) -> &str {
    let t = name.trim_start_matches('.');
    let stem = t
        .rfind('.')
        .map_or(name, |i| &name[..name.len() - (t.len() - i)]);
    match stem.trim_start_matches('.') {
        "" => stem,
        t => t,
    }
}

/// A file name as Go holds it, made a Rust string (plan R3, D-008): each byte that Go's
/// `utf8.DecodeRune` reads as `RuneError` of width 1 becomes one U+FFFD, decoded rune by rune
/// with `gostd::utf8::decode_rune`. Not `String::from_utf8_lossy`, which makes one U+FFFD of a
/// maximal invalid subpart (`E2 82 41`: Go gives two U+FFFD, lossy one).
pub fn go_lossy(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let (r, size) = gostd::utf8::decode_rune(&b[i..]);
        out.push(r);
        i += size;
    }
    out
}

/// Go `detect.ShebangExt`: the extension the interpreter on a `#!` first line stands for
/// (`".sh"`, `".py"`, ...), or `""`.
pub fn shebang_ext(src: &[u8]) -> &'static str {
    let interp = shebang_interpreter(src);
    let look = |n: &str| {
        SHEBANG_EXTRACTOR_EXT
            .iter()
            .find(|&&(name, _)| name == n)
            .map(|&(_, ext)| ext)
    };
    if let Some(ext) = look(&interp) {
        return ext;
    }
    // D-109: a versioned name (`python3.11`, `node22`, `ruby3.2`, `bash5`) falls back to its
    // letters plus the first digit run, then to the letters alone.
    let b = interp.as_bytes();
    let letters = b.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    let digits = b[letters..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count();
    if letters == 0 || digits == 0 {
        return "";
    }
    // The rest must be `(.digits)*`.
    let mut rest = &b[letters + digits..];
    while let Some(r) = rest.strip_prefix(b".") {
        let n = r.iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return "";
        }
        rest = &r[n..];
    }
    if !rest.is_empty() {
        return "";
    }
    look(&interp[..letters + digits])
        .or_else(|| look(&interp[..letters]))
        .unwrap_or("")
}

/// Upstream `Path(rel).suffix == ""` for a name that Go gives an extension: the name is a dot and
/// no other dot (`.xinitrc`), so a shebang names its language.
pub(crate) fn is_dotfile(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.rfind('.') == Some(0)
}

/// Go `SupportedExtensions` (a `map[string]bool`): the lowercased file suffixes an extractor
/// handles, in Go's declaration order.
pub static SUPPORTED_EXTENSIONS: &[&str] = &[
    ".go",
    ".js",
    ".jsx",
    ".mjs",
    ".cjs",
    ".ts",
    ".mts",
    ".cts",
    ".tsx",
    ".tf",
    ".tfvars",
    ".json",
    ".yaml",
    ".yml",
    ".hcl",
    ".py",
    ".rs",
    ".c",
    ".h",
    ".cpp",
    ".cc",
    ".cxx",
    ".hpp",
    ".hh",
    ".hxx",
    ".cu",
    ".cuh",
    ".metal",
    ".ino",
    ".java",
    ".groovy",
    ".gradle",
    ".cbl",
    ".cob",
    ".cobol",
    ".cpy",
    ".cs",
    ".rb",
    ".rake",
    ".php",
    ".phtml",
    ".sh",
    ".bash",
    ".scala",
    ".sc",
    ".jl",
    ".v",
    ".sv",
    ".svh",
    ".vh",
    ".kt",
    ".kts",
    ".lua",
    ".luau",
    // Upstream reads a WoW add-on manifest with the Lua extractor.
    ".toc",
    ".zig",
    ".swift",
    ".css",
    ".liquid",
    ".dart",
    ".ps1",
    ".psm1",
    ".psd1",
    ".sql",
    ".ex",
    ".exs",
    ".erl",
    ".hrl",
    ".escript",
    ".m",
    ".mm",
    ".ml",
    ".mli",
    ".r",
    ".f",
    ".f90",
    ".f95",
    ".f03",
    ".f08",
    ".sol",
    ".vb",
    ".lisp",
    ".cl",
    ".lsp",
    ".asd",
    ".dm",
    ".dme",
    ".dmi",
    ".dmm",
    ".dmf",
    ".md",
    ".mdx",
    ".qmd",
    ".markdown",
    ".skill",
    ".vue",
    ".svelte",
    ".astro",
    ".ejs",
    ".sln",
    ".slnx",
    ".csproj",
    ".fsproj",
    ".vbproj",
    ".xaml",
    ".lpk",
    ".razor",
    ".cshtml",
    ".cls",
    ".trigger",
    // D-193: upstream's Pascal and Delphi sources and forms.
    ".pas",
    ".pp",
    ".dpr",
    ".dpk",
    ".lpr",
    ".inc",
    ".dfm",
    ".lfm",
    // D-484: Robot Framework suites and resource files.
    ".robot",
    ".resource",
    // #975
    ".blood",
];

/// Go `skipDirs`.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    "build",
    "target",
    "vendor",
    "__snapshots__",
    ".next",
    ".nuxt",
    ".turbo",
    ".svelte-kit",
    ".cache",
    ".idea",
    ".worktrees",
    "graphify-out",
    ".graphify",
    ".terraform",
    ".nox",
    ".tox",
    "site-packages",
    "lib64",
    ".eggs",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "venv",
    ".venv",
    "__pycache__",
    "lcov-report",
    "visual-tests",
    "visual-test",
    "storybook-static",
    "dist-protected",
    ".angular",
    ".parcel-cache",
    ".serverless",
    ".obsidian",
    ".smart-env",
];

/// Go `skipDirSuffixes`: setuptools metadata dirs and `*_venv` are generated, never source.
const SKIP_DIR_SUFFIXES: &[&str] = &[".egg-info", "_venv"];

/// Go `graphifyOut`: the output dir.
const GRAPHIFY_OUT: &str = "graphify-out";

/// `$GRAPHIFY_OUT`, trimmed; every read goes through here. `None` when unset, blank, or (with a
/// warning, once) a name of the project itself or a parent of it, as upstream `_out_from_env`.
pub(crate) fn graphify_out_env() -> Option<OsString> {
    let mut v = std::env::var_os("GRAPHIFY_OUT")?;
    if let Some(s) = v.to_str() {
        v = gostd::strings::trim_space(s).into();
    }
    if v.is_empty() {
        return None;
    }
    let norm = gostd::filepath::clean(&v.to_string_lossy());
    if norm == "." || norm.split('/').all(|p| p == "..") {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            eprintln!(
                "warning: GRAPHIFY_OUT='{}' points at the project or a parent of it; using 'graphify-out' instead",
                v.to_string_lossy()
            );
        });
        return None;
    }
    Some(v)
}
/// Upstream `GRAPHIFY_OUT_NAME`: the folder name of the output dir.
pub(crate) fn graphify_out_name() -> String {
    graphify_out_env()
        .and_then(|v| {
            let clean = gostd::filepath::clean(&v.to_string_lossy());
            Some(
                Path::new(&clean)
                    .file_name()?
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .unwrap_or_else(|| GRAPHIFY_OUT.to_string())
}

/// Go `memoryDir`: under `graphify-out`, the Q&A docs `graphify save-result` writes back.
const MEMORY_DIR: &str = "graphify-out/memory";

/// Go `inMemoryDir`: whether `slash_rel` is `graphify-out/memory` or a path below it.
fn in_memory_dir(slash_rel: &str) -> bool {
    slash_rel == MEMORY_DIR
        || slash_rel
            .strip_prefix(MEMORY_DIR)
            .is_some_and(|r| r.starts_with('/'))
}

/// Upstream's worktree prunes (D-331): a dot-dir's `worktrees/` folder (`.claude/worktrees`), or
/// a linked worktree whose main checkout is inside the scan root, so it is a second copy. A
/// submodule, or a worktree of a repo elsewhere, is walked.
fn is_nested_worktree(dir: &Path, slash_rel: &str, real_root: &Path, env: &Env) -> bool {
    let parent = gostd::path::base(&gostd::path::dir(slash_rel));
    if base_bytes(bytes(dir)) == b"worktrees"
        && parent != "."
        && parent != ".."
        && parent.starts_with('.')
    {
        return true;
    }
    linked_worktree_main_root(&env.io(dir))
        .is_some_and(|main| resolve_root(&main, env).starts_with(real_root))
}

/// Upstream `_NESTED_SKILL_HOLDERS`: holders of a `skills/` dir that are not hidden dirs
/// themselves.
const NESTED_SKILL_HOLDERS: &[(&[u8], &[u8])] = &[(b".pi", b"agent"), (b".config", b"kilo")];

/// D-332: whether `parent/graphify` is the skill folder `graphify install --project` writes:
/// `<hidden dir>/skills/graphify`, one of `NESTED_SKILL_HOLDERS`, or `.aider/graphify`. A
/// `skills/graphify` of the project's own stays.
fn is_installed_skill_dir(parent: &Path, env: &Env) -> bool {
    let parent = resolve_root(parent, env); // "." has no useful base name
    let name = base_bytes(bytes(&parent));
    if name == b".aider" {
        return true;
    }
    if name != b"skills" {
        return false;
    }
    let holder = dir_of(&parent);
    let h = base_bytes(bytes(&holder));
    if h.starts_with(b".") && h != b"." && h != b".." {
        return true;
    }
    let above = dir_of(&holder);
    let a = base_bytes(bytes(&above));
    NESTED_SKILL_HOLDERS.contains(&(a, h))
}

/// Upstream `_GRAPHIFY_INSTALLED_FILES`: the single files `graphify install` writes whole into a
/// project.
const INSTALLED_FILES: &[&str] = &[
    "/.agents/rules/graphify.md",
    "/.agents/workflows/graphify.md",
    "/.cursor/rules/graphify.mdc",
    "/.kilo/plugins/graphify.js",
    "/.kiro/steering/graphify.md",
    "/.opencode/plugins/graphify.js",
    "/.windsurf/rules/graphify.md",
];

/// D-332: whether the file `path` is one of `INSTALLED_FILES`, matched on its last three parts.
fn is_installed_file(path: &Path, env: &Env) -> bool {
    let name = base_bytes(bytes(path));
    if !matches!(name, b"graphify.md" | b"graphify.mdc" | b"graphify.js") {
        return false;
    }
    let full = join(&[bytes(&resolve_root(&dir_of(path), env)), name]);
    INSTALLED_FILES
        .iter()
        .any(|f| bytes(&full).ends_with(f.as_bytes()))
}

/// D-333: whether `dir` is the out directory `$GRAPHIFY_OUT` names, under the scan root or under
/// the cwd (where the CLI writes a relative one). Symlinks are resolved. A directory that only
/// shares the base name is source.
fn is_configured_out(dir: &Path, real_root: &Path, env: &Env) -> bool {
    let Some(out) = env.graphify_out.as_ref().filter(|v| !v.is_empty()) else {
        return false;
    };
    let out = out.as_bytes();
    let under_root = if out.first() == Some(&b'/') {
        path_of(out)
    } else {
        join(&[bytes(real_root), out])
    };
    let outs = [
        resolve_root(&under_root, env),
        resolve_root(&path_of(out), env),
    ];
    let name = base_bytes(bytes(dir));
    if !outs.iter().any(|o| base_bytes(bytes(o)) == name) && base_bytes(out) != name {
        return false;
    }
    outs.contains(&resolve_root(dir, env))
}

/// D-334: `graphify-out/memory` when it is a symlink to a directory under the scan root (not one
/// holding `graphify-out`, which would loop): the walk enters it.
fn linked_memory(root: &Path, real_root: &Path, env: &Env) -> Option<PathBuf> {
    let memory = join(&[bytes(root), MEMORY_DIR.as_bytes()]);
    let io = env.io(&memory);
    if !fs::symlink_metadata(&io).is_ok_and(|m| m.file_type().is_symlink()) || !stat_is_dir(&io) {
        return None;
    }
    let target = resolve_root(&memory, env);
    let out = join(&[bytes(real_root), GRAPHIFY_OUT.as_bytes()]);
    (target.starts_with(real_root) && !out.starts_with(&target)).then_some(memory)
}

/// The error of a walk (Display = Go's text, R6). Go's `CollectFilesReport` never fails and
/// `CollectManifests` only passes on `filepath.WalkDir`'s error.
#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The options of `build` that shape the corpus; `.graphify_build.json` keeps them (#915).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Scope {
    /// `--exclude`: ignore patterns at the scan root, applied after every ignore file.
    pub excludes: Vec<String>,
    /// `--no-gitignore`: git's ignore files (`.gitignore`, `info/exclude`, the global one) are
    /// not read; `.graphifyignore` is.
    pub no_gitignore: bool,
}

/// What Go reads from the process during a walk: `$GRAPHIFY_OUT` (`skipDir`), the working
/// directory (a relative root, `absPhys`) and `$HOME` (`findVCSRoot`). A test builds one instead
/// of Go's `t.Setenv` and `t.Chdir`: both are process-global, and `set_var` is `unsafe` in
/// edition 2024.
#[derive(Clone, Debug, Default)]
pub(super) struct Env {
    /// `$GRAPHIFY_OUT`; `None` or empty: unset.
    pub graphify_out: Option<OsString>,
    /// The directory a relative root is resolved against, for I/O and for `absPhys`: Go's
    /// `os.Getwd`, which is the logical `$PWD` when that names the cwd (`t.Chdir` sets it), so it
    /// may run through a symlink. `None`: Go's `Getwd` failed.
    pub cwd: Option<PathBuf>,
    /// `$HOME` as set, uncleaned (a trailing slash is kept); `None`: unset.
    pub home: Option<PathBuf>,
    /// git's per-user config dir (`$XDG_CONFIG_HOME` if absolute, else `$HOME/.config`), where
    /// the default global excludes file is. `None` in a unit test unless it sets one.
    pub config_home: Option<PathBuf>,
    /// The `--exclude` and `--no-gitignore` of the build.
    pub scope: Scope,
    /// Extra environment for the `git` commands of a walk. A unit test shuts out the machine's
    /// own git config here.
    pub git_env: Vec<(&'static str, OsString)>,
}

impl Env {
    /// The process's own values (what the Go functions read).
    pub(super) fn process() -> Env {
        let var = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let home = var("HOME");
        let mut env = Env {
            graphify_out: graphify_out_env(),
            // os.Getwd, cleaned (filepath.Abs(".")); absPhys resolves it before use.
            cwd: gostd::filepath::abs(Path::new(".")).ok(),
            config_home: var("XDG_CONFIG_HOME")
                .filter(|x| x.is_absolute())
                .or_else(|| home.as_ref().map(|h| h.join(".config"))),
            home,
            scope: Scope::default(),
            git_env: Vec::new(),
        };
        if cfg!(test) {
            env.config_home = None;
            env.git_env = vec![
                ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
                ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ];
        }
        env
    }

    /// `self` with `cwd` symlink-free (`EvalSymlinks`; kept when that fails). The kernel resolves
    /// a relative path from the physical cwd, so a path made by `io` stays right under the lexical
    /// `Join` and `Clean` that follow (`lnk/..` is the parent of `lnk`'s target). `absPhys`
    /// resolves the cwd the same way, so it sees no difference.
    pub(super) fn physical(&self) -> Env {
        let mut env = self.clone();
        if let Some(wd) = &env.cwd
            && let Ok(r) = eval_symlinks(wd)
        {
            env.cwd = Some(r);
        }
        env
    }

    /// Where the I/O for the Go path `p` happens: a relative `p` under `cwd` (Go runs with the
    /// process cwd there; a test's `cwd` stands in for `t.Chdir`).
    pub(super) fn io(&self, p: &Path) -> PathBuf {
        match &self.cwd {
            Some(wd) if bytes(p).first().is_some_and(|&c| c != b'/') => wd.join(p),
            _ => p.to_path_buf(),
        }
    }
}

/// Go `skipDir`: whether directory `n` under `parent` is pruned (a skip name, a skip suffix,
/// graphify's installed skill folder, or an evidence-gated name: `env`, `coverage`, `out`,
/// `snapshots`). `$GRAPHIFY_OUT` needs the scan root: `is_configured_out`.
pub(super) fn skip_dir(parent: &Path, n: &OsStr, env: &Env) -> bool {
    let nb = n.as_bytes();
    if SKIP_DIRS.iter().any(|s| s.as_bytes() == nb) {
        return true;
    }
    if nb == b"graphify" && is_installed_skill_dir(parent, env) {
        return true;
    }
    let full = || env.io(&join(&[bytes(parent), nb]));
    if nb == b"env" || nb == b".env" || nb.ends_with(b"_env") {
        return has_venv_markers(&full());
    }
    if nb == b"coverage" {
        return has_coverage_artifacts(&full());
    }
    if nb == b"out" {
        return has_build_output_markers(&full());
    }
    if nb == b"snapshots" {
        return has_snapshot_evidence(parent, nb, env);
    }
    // D-109: MSBuild output, pruned only with build evidence.
    if nb == b"obj" {
        return has_marker_within(&full(), 1, |f| {
            f == b"project.assets.json"
                || f.ends_with(b"FileListAbsolute.txt")
                || f.ends_with(b".nuget.dgspec.json")
                || f.ends_with(b".nuget.g.props")
        });
    }
    if nb == b"bin" {
        return has_marker_within(&full(), 3, |f| {
            f.ends_with(b".deps.json")
                || f.ends_with(b".runtimeconfig.json")
                || f.ends_with(b".pdb")
        });
    }
    SKIP_DIR_SUFFIXES.iter().any(|s| nb.ends_with(s.as_bytes()))
}

/// D-109: whether `dir` or a directory up to `depth` levels below it holds a file `is_marker`
/// accepts. Names ending `.nuget.dgspec.json` stand for `<Project>.csproj.nuget.dgspec.json`.
fn has_marker_within(dir: &Path, depth: usize, is_marker: fn(&[u8]) -> bool) -> bool {
    let Ok((entries, _)) = read_dir_unsorted(dir, usize::MAX) else {
        return false;
    };
    entries.iter().any(|e| {
        let (is_file, is_dir, ok) = entry_kind(dir, e);
        ok && if is_file {
            is_marker(e.name.as_bytes())
        } else {
            is_dir && depth > 0 && has_marker_within(&dir.join(&e.name), depth - 1, is_marker)
        }
    })
}

/// Go `statIsFile`: `os.Stat` (follows symlinks) names a regular file.
pub(super) fn stat_is_file(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|fi| fi.file_type().is_file())
}

/// Go `statIsDir`.
fn stat_is_dir(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|fi| fi.is_dir())
}

/// Go `entryKind`: `(is_file, is_dir, ok)` of `e` in `dir`, statting a symlink; `ok` is false on
/// any stat error but ENOENT, where upstream's `is_file` raises and aborts the probe.
fn entry_kind(dir: &Path, e: &DirEntry) -> (bool, bool, bool) {
    if !e.file_type.is_symlink() {
        return (e.file_type.is_file(), e.file_type.is_dir(), true);
    }
    match fs::metadata(join(&[bytes(dir), e.name.as_bytes()])) {
        Err(err) => (false, false, err.kind() == io::ErrorKind::NotFound),
        Ok(fi) => (fi.file_type().is_file(), fi.is_dir(), true),
    }
}

/// Go `coverageArtifactFiles`.
const COVERAGE_ARTIFACT_FILES: &[&str] = &[
    "lcov.info",
    "coverage-final.json",
    "coverage-summary.json",
    "clover.xml",
    "coverage.xml",
    "cobertura-coverage.xml",
    "jacoco.xml",
    ".coverage",
    "index.html",
];

/// Go `hasCoverageArtifacts`: whether `dir` holds coverage tool output.
fn has_coverage_artifacts(dir: &Path) -> bool {
    let d = bytes(dir);
    COVERAGE_ARTIFACT_FILES
        .iter()
        .any(|n| stat_is_file(&join(&[d, n.as_bytes()])))
        || stat_is_dir(&join(&[d, b"lcov-report"]))
        || stat_is_dir(&join(&[d, b"html-report"]))
}

/// Go `buildOutputSuffixes`.
const BUILD_OUTPUT_SUFFIXES: &[&str] = &[
    ".class", ".jar", ".o", ".obj", ".exe", ".dll", ".pyc", ".js.map", ".css.map", ".d.ts",
];

/// Go `hasBuildOutputSuffix` (`strings.ToLower` of the name, R3).
fn has_build_output_suffix(name: &[u8]) -> bool {
    let name = gostd::strings::to_lower(&go_lossy(name));
    BUILD_OUTPUT_SUFFIXES.iter().any(|s| name.ends_with(s))
}

/// Go `hasBuildOutputMarkers`: whether `dir` looks compiler or bundler generated. The entries of
/// `dir` are probed in directory order (Go `File.ReadDir(-1)`, not sorted), and an entry whose
/// stat fails with anything but ENOENT aborts the probe.
pub(super) fn has_build_output_markers(dir: &Path) -> bool {
    let d = bytes(dir);
    if stat_is_dir(&join(&[d, b"production"])) || stat_is_dir(&join(&[d, b"_next"])) {
        return true;
    }
    // Directory order, like scandir.
    let Ok((entries, None)) = read_dir_unsorted(dir, usize::MAX) else {
        return false;
    };
    let mut subs = Vec::new();
    for e in &entries {
        let (is_file, is_dir, ok) = entry_kind(dir, e);
        if !ok {
            return false;
        }
        if is_file && has_build_output_suffix(e.name.as_bytes()) {
            return true;
        }
        if is_dir {
            subs.push(join(&[d, e.name.as_bytes()]));
        }
    }
    let mut budget: usize = 4000; // matches upstream scan bound
    for sub in &subs {
        if budget == 0 {
            break;
        }
        let Ok((es, _)) = read_dir_unsorted(sub, budget) else {
            return false;
        };
        for e in &es {
            let (is_file, _, ok) = entry_kind(sub, e);
            if !ok {
                return false;
            }
            if is_file && has_build_output_suffix(e.name.as_bytes()) {
                return true;
            }
        }
        budget -= es.len();
    }
    false
}

/// Go `hasVenvMarkers`: whether `dir` has virtualenv or conda structure.
fn has_venv_markers(dir: &Path) -> bool {
    let d = bytes(dir);
    if stat_is_file(&join(&[d, b"pyvenv.cfg"]))
        || stat_is_file(&join(&[d, b"bin", b"activate"]))
        || stat_is_file(&join(&[d, b"Scripts", b"activate"]))
        || stat_is_dir(&join(&[d, b"conda-meta"]))
    {
        return true;
    }
    let (es, _) = read_dir_sorted(&join(&[d, b"lib"]));
    es.iter().any(|e| e.name.as_bytes().starts_with(b"python"))
}

/// Go `hasSnapshotEvidence`: whether `parent/n` is a Jest or Vitest snapshot dir.
fn has_snapshot_evidence(parent: &Path, n: &[u8], env: &Env) -> bool {
    let parent = resolve_root(parent, env); // "." has no useful base name
    let pb = base_bytes(bytes(&parent));
    if pb == b"__tests__" || pb == b"__test__" {
        return true;
    }
    let (es, _) = read_dir_sorted(&join(&[bytes(&parent), n]));
    es.iter().any(|e| e.name.as_bytes().ends_with(b".snap"))
}

/// Go `resolveRoot`: `root` as an absolute, symlink-free path.
pub(super) fn resolve_root(root: &Path, env: &Env) -> PathBuf {
    let abs = abs_phys(root, env);
    match eval_symlinks(&abs) {
        Ok(r) => r,
        Err(_) => clean(&abs),
    }
}

/// D-163 (upstream #4624): a scan root that is itself a symlink to a directory is walked at its
/// target. Go's `WalkDir` lstats the root, sees a symlink, and never descends.
fn walk_root(root: &Path, env: &Env) -> PathBuf {
    let io = env.io(root);
    if fs::symlink_metadata(&io).is_ok_and(|m| m.file_type().is_symlink())
        && fs::metadata(&io).is_ok_and(|m| m.is_dir())
    {
        return resolve_root(root, env);
    }
    root.to_path_buf()
}

/// Go `absPhys`: a relative path anchored at the physical cwd, uncleaned (Getwd returns the
/// logical `$PWD` and Clean would fold `..` lexically).
fn abs_phys(p: &Path, env: &Env) -> PathBuf {
    if bytes(p).first() == Some(&b'/') {
        return p.to_path_buf();
    }
    let Some(wd) = &env.cwd else {
        return p.to_path_buf();
    };
    let wd = eval_symlinks(wd).unwrap_or_else(|_| wd.clone());
    let mut b = bytes(&wd).to_vec();
    b.push(b'/');
    b.extend_from_slice(bytes(p));
    path_of(&b)
}

/// Go `admitFile`: whether a non-dir entry is a regular file whose symlink target, if any, stays
/// under `real_root`. It opens nothing.
fn admit_file(rel: &[u8], d: &DirEntry, real_root: &Path) -> bool {
    if d.file_type.is_file() {
        return true;
    }
    if !d.file_type.is_symlink() {
        return false;
    }
    let Ok(target) = eval_symlinks(&join(&[bytes(real_root), rel])) else {
        return false;
    };
    match gostd::filepath::rel(&go_lossy(bytes(real_root)), &go_lossy(bytes(&target))) {
        Ok(r) if r != ".." && !r.starts_with("../") => stat_is_file(&target),
        _ => false,
    }
}

/// Whether the in-root symlink `rel` must not be read as a note because of what it points to:
/// its own name says nothing about the target (D-485).
fn link_target_refused(rel: &[u8], real_root: &Path, ign: &Ignorer) -> bool {
    // Not `eval_symlinks`: it keeps the case written in the link, and on a case-insensitive
    // filesystem `../PRIVATE/x` then slips past the rule for `private/`.
    let (Ok(root), Ok(target)) = (
        fs::canonicalize(real_root),
        fs::canonicalize(join(&[bytes(real_root), rel])),
    ) else {
        return true;
    };
    let croot = clean_bytes(bytes(&root));
    let target = go_lossy(rel_bytes(&root, &croot, &target));
    is_sensitive(&target)
        || target.split('/').any(|p| p.eq_ignore_ascii_case(".git"))
        || (!in_memory_dir(&target)
            && (target
                .match_indices('/')
                .any(|(i, _)| ign.ignored(&target[..i], true))
                || ign.ignored(&target, false)))
}

/// Go `skipFiles`: generated lock files.
const SKIP_FILES: &[&str] = &[
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "go.sum",
    "go.work.sum",
];

pub fn is_lock_file(rel: &str) -> bool {
    SKIP_FILES.contains(&rel.rsplit('/').next().unwrap_or(rel))
}

/// Go `mcpConfigFiles`: indexed by basename although `.json` alone is not enough.
const MCP_CONFIG_FILES: &[&str] = &[
    ".mcp.json",
    "claude_desktop_config.json",
    "mcp.json",
    "mcp_servers.json",
];

/// Go `shebangExtractorExt`: a shebang interpreter's basename to the extension whose extractor
/// handles an extensionless script (only interpreters with an extractor).
const SHEBANG_EXTRACTOR_EXT: &[(&str, &str)] = &[
    ("python", ".py"),
    ("python3", ".py"),
    ("python2", ".py"),
    ("node", ".js"),
    ("nodejs", ".js"),
    ("ruby", ".rb"),
    ("bash", ".sh"),
    ("sh", ".sh"),
    ("dash", ".sh"),
    ("zsh", ".sh"),
    ("ksh", ".sh"),
    ("lua", ".lua"),
    ("php", ".php"),
    ("julia", ".jl"),
    ("Rscript", ".r"),
];

/// Upstream `_shebang_interpreter` (D-330): the interpreter basename on a leading `#!` line
/// (through `/usr/bin/env` and its options), or `""`. The version suffix stays: `shebang_ext`
/// drops it (D-109).
pub(super) fn shebang_interpreter(src: &[u8]) -> String {
    let Some(line) = src.strip_prefix(b"#!") else {
        return String::new();
    };
    let line = match line.iter().position(|&c| c == b'\n') {
        Some(i) => &line[..i],
        None => line,
    };
    let Some(mut argv) = shlex_split(&go_lossy(line)) else {
        return String::new();
    };
    if argv
        .first()
        .is_some_and(|a| gostd::filepath::base(a) == "env")
    {
        argv = env_command(&argv[1..], true);
    }
    argv.first()
        .map(|a| gostd::filepath::base(a))
        .unwrap_or_default()
}

/// Upstream `_env_command_args`: `args` of env(1) minus its options and `NAME=value` words, so
/// the command comes first. Empty for an unknown option (its next word may be an operand) or a
/// missing operand. A `-S` payload is split and read once more (`allow_split` false).
fn env_command(args: &[String], allow_split: bool) -> Vec<String> {
    let mut i = 0;
    while let Some(arg) = args.get(i).map(String::as_str) {
        let rest = &args[i + 1..];
        if arg == "--" {
            return rest.to_vec();
        }
        if allow_split {
            // (the packed string, the words after it)
            let split: Option<(&str, &[String])> = if matches!(arg, "-S" | "-vS" | "--split-string")
            {
                match rest.split_first() {
                    Some((first, tail)) => Some((first, tail)),
                    None => return Vec::new(),
                }
            } else {
                ["-S", "-vS", "--split-string="]
                    .iter()
                    .find_map(|p| arg.strip_prefix(p))
                    .map(|v| (v, rest))
            };
            if let Some((first, tail)) = split {
                let packed = std::iter::once(first)
                    .chain(tail.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" ");
                return shlex_split(&packed).map_or_else(Vec::new, |a| env_command(&a, false));
            }
        }
        if matches!(
            arg,
            "-u" | "-C" | "-P" | "-a" | "--unset" | "--chdir" | "--argv0"
        ) {
            if rest.is_empty() {
                return Vec::new();
            }
            i += 2;
            continue;
        }
        let clumped = arg.len() > 2 && ["-u", "-C", "-P", "-a"].iter().any(|p| arg.starts_with(p));
        let skip = clumped
            || [
                "--unset=",
                "--chdir=",
                "--argv0=",
                "--default-signal",
                "--ignore-signal",
                "--block-signal",
            ]
            .iter()
            .any(|p| arg.starts_with(p))
            || matches!(
                arg,
                "-" | "-i"
                    | "-0"
                    | "-v"
                    | "--ignore-environment"
                    | "--null"
                    | "--debug"
                    | "--list-signal-handling"
            );
        if !skip {
            if arg.starts_with('-') {
                return Vec::new();
            }
            if !arg.contains('=') {
                return args[i..].to_vec();
            }
        }
        i += 1;
    }
    Vec::new()
}

/// Python `shlex.split` (POSIX mode): words with quotes and backslashes resolved; `None` for an
/// open quote or a trailing backslash.
fn shlex_split(s: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => words.extend(word.take()),
            '\\' => word.get_or_insert_default().push(chars.next()?),
            '\'' | '"' => {
                let w = word.get_or_insert_default();
                loop {
                    let mut d = chars.next()?;
                    if d == c {
                        break;
                    }
                    if c == '"' && d == '\\' {
                        d = chars.next()?;
                        if d != '"' && d != '\\' {
                            w.push('\\');
                        }
                    }
                    w.push(d);
                }
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Some(words)
}

/// Go `shebangExtOfFile`: `shebang_ext` of the first 256 bytes of `path`, `""` if it cannot be
/// read.
pub(super) fn shebang_ext_of_file(path: &Path) -> &'static str {
    let Ok(mut f) = fs::File::open(path) else {
        return "";
    };
    let mut buf = [0u8; 256];
    let n = f.read(&mut buf).unwrap_or(0);
    shebang_ext(&buf[..n])
}

/// Go `packageManifestFiles`, the part upstream has too: it matches these names in any case.
const PACKAGE_MANIFEST_FILES: &[&str] = &[
    "pyproject.toml",
    "Cargo.toml",
    "go.mod",
    "pom.xml",
    // D-173: upstream's `apm.yml`, not in Go.
    "apm.yml",
    "apm.yaml",
];

/// D-240: the JS workspace files, not in Go. Their tools read these exact names.
const JS_MANIFEST_FILES: &[&str] = &[
    "package.json",
    "pnpm-workspace.yaml",
    "tsconfig.json",
    "jsconfig.json",
];

/// Upstream `_CREDENTIAL_STORE_DIRS`: any file under one is skipped.
const CREDENTIAL_STORE_DIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".gcloud"];

/// Upstream `_AMBIGUOUS_SENSITIVE_DIRS`: any file under one but source code is skipped (D-223: Go
/// skips every file, as for a credential store).
const AMBIGUOUS_SENSITIVE_DIRS: &[&str] = &["secrets", ".secrets", "credentials"];

/// Go `sensitivePatterns`.
static SENSITIVE_PATTERNS: LazyLock<[Regexp; 4]> = LazyLock::new(|| {
    [
        Regexp::must_compile(r"(?i)(^|[\\/])\.(env|envrc)(\.|$)"),
        Regexp::must_compile(r"(?i)\.(pem|key|p12|pfx|cert|crt|der|p8)$"),
        Regexp::must_compile(r"(id_rsa|id_dsa|id_ecdsa|id_ed25519)(\.pub)?$"),
        Regexp::must_compile(r"(?i)(\.netrc|\.pgpass|\.htpasswd)$"),
    ]
});

/// Go `secretProneDataExts`: data formats that stay subject to the generic-keyword drop.
const SECRET_PRONE_DATA_EXTS: &[&str] = &[
    ".json",
    ".yaml",
    ".yml",
    ".toml",
    ".ini",
    ".cfg",
    ".conf",
    ".config",
    ".xml",
    ".properties",
    ".env",
    ".txt",
    // D-222: Terraform's values store.
    ".tfvars",
];

/// Go `documentExts`: supported extensions upstream classifies as documents, not code.
const DOCUMENT_EXTS: &[&str] = &[".md", ".mdx", ".qmd", ".markdown", ".skill"];

/// Whether `name` is a prose document, the only non-code kind the walk collects.
pub fn is_document(name: &str) -> bool {
    DOCUMENT_EXTS.contains(&gostd::strings::to_lower(lang_ext(name)).as_str())
}

/// Upstream `LANGUAGE_ALIASES`: the languages `.graphifyrc` can name, each with its extension.
const LANGUAGES: &[(&str, &str)] = &[
    ("bash", ".sh"),
    ("c", ".c"),
    ("c#", ".cs"),
    ("c++", ".cpp"),
    ("commonlisp", ".lisp"),
    ("cpp", ".cpp"),
    ("csharp", ".cs"),
    ("cxx", ".cpp"),
    ("dart", ".dart"),
    ("delphi", ".pas"),
    ("elixir", ".ex"),
    ("fortran", ".f90"),
    ("freepascal", ".pas"),
    ("go", ".go"),
    ("golang", ".go"),
    ("groovy", ".groovy"),
    ("hcl", ".hcl"),
    ("html", ".html"),
    ("java", ".java"),
    ("javascript", ".js"),
    ("js", ".js"),
    ("json", ".json"),
    ("julia", ".jl"),
    ("kotlin", ".kt"),
    ("lisp", ".lisp"),
    ("lua", ".lua"),
    ("markdown", ".md"),
    ("objc", ".mm"),
    ("objective-c", ".mm"),
    ("objectivec", ".mm"),
    ("ocaml", ".ml"),
    ("pascal", ".pas"),
    ("php", ".php"),
    ("powershell", ".ps1"),
    ("python", ".py"),
    ("r", ".r"),
    ("ruby", ".rb"),
    ("rust", ".rs"),
    ("scala", ".scala"),
    ("sh", ".sh"),
    ("shell", ".sh"),
    ("sql", ".sql"),
    ("swift", ".swift"),
    ("systemverilog", ".sv"),
    ("terraform", ".tf"),
    ("ts", ".ts"),
    ("typescript", ".ts"),
    ("verilog", ".v"),
    ("yaml", ".yaml"),
    ("zig", ".zig"),
];

/// Upstream `parse_language_value`: the extension that the value of a `language.<ext>=` line
/// names, a language or an extension upstream knows.
pub(crate) fn parse_language(value: &str) -> Result<&'static str, String> {
    let low = gostd::strings::to_lower(gostd::strings::trim_space(value));
    if low.is_empty() {
        return Err("empty value".to_string());
    }
    if low.starts_with('.') {
        return [SUPPORTED_EXTENSIONS, TEXT_DOC_EXTS, UPSTREAM_CODE_EXTS]
            .into_iter()
            .flatten()
            .find(|e| **e == low)
            .copied()
            .ok_or_else(|| format!("unknown extension {value:?}"));
    }
    let known = LANGUAGES.iter().find(|(name, _)| *name == low);
    known.map(|&(_, ext)| ext).ok_or_else(|| {
        let names: Vec<&str> = LANGUAGES.iter().map(|&(name, _)| name).collect();
        format!(
            "unknown language {value:?} (use one of: {}; or an explicit extension such as .php)",
            names.join(", ")
        )
    })
}

/// The rest of upstream `DOC_EXTENSIONS`: prose no extractor reads. Only `--semantic` uses them
/// (D-485).
const TEXT_DOC_EXTS: &[&str] = &[".txt", ".rst", ".html", ".j2", ".jinja", ".jinja2", ".tpl"];

/// Upstream `IMAGE_EXTENSIONS`, `OFFICE_EXTENSIONS`, `PAPER_EXTENSIONS` and
/// `GOOGLE_WORKSPACE_EXTENSIONS`: also read only under `--semantic` (D-486, D-541).
const MEDIA_DOC_EXTS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".docx", ".xlsx", ".pdf", ".gdoc", ".gsheet",
    ".gslides",
];

/// Upstream `_ASSET_DIR_MARKERS`: a PDF in an Xcode asset catalog is a vector icon, not a paper.
const ASSET_DIR_MARKERS: &[&str] = &[
    ".imageset",
    ".xcassets",
    ".appiconset",
    ".colorset",
    ".launchimage",
];

/// Upstream `_GENERIC_KEYWORD_PATTERNS` without their lookarounds (D-222: Go has only the
/// first).
static GENERIC_KEYWORD_PATTERNS: LazyLock<[Regexp; 3]> = LazyLock::new(|| {
    [
        Regexp::must_compile(r"(?i)(?:credential|secret|passwd|password|private_key)s?"),
        Regexp::must_compile(r"(?i)tokens?"),
        Regexp::must_compile(r"(?i)service[._-]?account"),
    ]
});

/// Upstream `_WORD_SPLIT` (D-222: Go's has no `.`).
static WORD_SPLIT: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"[-_\s.]+"));

/// Go `genericKeywordHit`: whether a generic secret keyword is load-bearing in the file name (it
/// ends the stem, or the stem has at most two words). The lookarounds of upstream are checked by
/// hand on ASCII bytes.
fn generic_keyword_hit(name: &str) -> bool {
    // D-222: stem = name minus its last extension, as upstream (Go cuts at the first dot).
    let stem = py_stem(name);
    let sb = stem.as_bytes();
    let mut hit = false;
    for (start, end) in GENERIC_KEYWORD_PATTERNS
        .iter()
        .flat_map(|p| p.find_all_string_index(stem, -1))
    {
        if start > 0 && sb[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        if end < sb.len() && sb[end].is_ascii_alphabetic() {
            continue;
        }
        hit = true;
        if end == sb.len() {
            return true; // keyword+s ends the stem -> names the contents
        }
    }
    if !hit {
        return false;
    }
    let words = WORD_SPLIT
        .split(stem, -1)
        .iter()
        .filter(|w| !w.is_empty())
        .count();
    words <= 2
}

/// Go `WalkReport`: the files `collect_files_report` collected and the diagnostics of the walk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalkReport {
    /// Collected source files, relative to the root (R3), in `filepath.WalkDir` order.
    pub files: Vec<String>,
    /// For a collected file whose name is not UTF-8 (D-008): its `files` entry (`go_lossy`) to the
    /// raw relative path, which is the one that exists on disk.
    pub raw: std::collections::HashMap<String, PathBuf>,
    /// `"<path>: <error>"` for each entry the walk could not read.
    pub walk_errors: Vec<String>,
    /// Files seen but dropped for an extension no extractor handles.
    pub skipped: i64,
    /// `skipped` by lowercased extension (`"(no extension)"` for none); sums to `skipped`.
    pub skipped_exts: BTreeMap<String, i64>,
    /// Paths the ignore rules dropped, relative to the root; a pruned directory counts once and
    /// ends in `/` (D-119). In walk order, not sorted.
    pub ignored: Vec<String>,
    /// Directories pruned as a skip dir or a nested worktree, relative to the root, ending in
    /// `/`, and the installed graphify files (D-122, D-332). Not in `ignored`, which drives the build summary. Walk order.
    pub pruned: Vec<String>,
    /// The part of `skipped` that is neither ignored nor sensitive: upstream's `unclassified`
    /// (D-119), by lowercased extension. Drives the unclassified warning and the report's
    /// Corpus Check; the `skipped` note stays Go's.
    pub unclassified: BTreeMap<String, i64>,
    pub theme: std::collections::BTreeSet<(String, String)>,
    /// The [`TEXT_DOC_EXTS`] and [`MEDIA_DOC_EXTS`] files among `unclassified`, outside `graphify-out/`: the notes
    /// `--semantic` adds to the graph.
    pub docs: Vec<String>,
}

/// Upstream `Path(p).suffix or "(none)"`: a dotfile's name is no suffix.
fn unclassified_suffix(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => gostd::strings::to_lower(&name[i..]),
        _ => "(none)".to_string(),
    }
}

/// Upstream `UNCLASSIFIED_WARN_MIN_FILES`: the fewest unclassified files that earn the warning.
const UNCLASSIFIED_WARN_MIN_FILES: i64 = 20;

impl WalkReport {
    /// Upstream `unclassified_warning`: set when at least 20 files, and at least 20% of the files
    /// seen, have no extractor.
    pub fn unclassified_warning(&self) -> Option<String> {
        let unclassified: i64 = self.unclassified.values().sum();
        let seen = self.files.len() as i64 + unclassified;
        if unclassified < UNCLASSIFIED_WARN_MIN_FILES || unclassified * 5 < seen {
            return None;
        }
        // Python `round`: half to even.
        let q = unclassified * 100;
        let (mut pct, r) = (q / seen, q % seen);
        if r * 2 > seen || (r * 2 == seen && pct % 2 == 1) {
            pct += 1;
        }
        Some(format!(
            "{unclassified} of {seen} files seen ({pct}%) have no supported extractor and are missing from this graph entirely. It may look complete while representing only part of the codebase."
        ))
    }

    /// Under `--semantic` the `docs` are read, so they stop counting as skipped or
    /// unclassified (D-485).
    pub(crate) fn count_docs_as_read(&mut self) {
        for rel in &self.docs {
            self.skipped -= 1;
            let suffix = unclassified_suffix(&gostd::filepath::base(rel));
            if let Some(n) = self.unclassified.get_mut(&suffix) {
                *n -= 1;
            }
            let ext = gostd::strings::to_lower(gostd::filepath::ext(rel));
            if let Some(n) = self.skipped_exts.get_mut(&ext) {
                *n -= 1;
            }
        }
        self.skipped_exts.retain(|_, n| *n > 0);
        self.unclassified.retain(|_, n| *n > 0);
    }
}

/// The ids the document node of text document `rel` may take, in order of preference: the
/// markdown page's, the whole path's, the salted one (D-485).
pub(crate) fn doc_node_ids(rel: &str) -> [String; 3] {
    let stem = rel.strip_suffix(gostd::filepath::ext(rel)).unwrap_or(rel);
    let full = make_id(&[rel]);
    let salted = salt_id(&full, rel);
    [make_id(&[stem]), full, salted]
}

/// Go `walkTree`'s callback: records into the report it is handed (one per directory) and returns
/// `Walk::Continue`, or `Walk::SkipDir` to prune a directory. Called from several threads.
pub(super) type WalkFn<'a> =
    dyn Fn(&mut WalkReport, &Path, Option<&DirEntry>, Option<&io::Error>) -> Walk + Sync + 'a;

/// Go `filepath.Rel(root, path)` for a `path` the walk made: it is `filepath.Join(root, ...)`, so
/// Rel strips `Clean(root)` (`croot`) and the slash after it.
fn rel_bytes<'a>(root: &Path, croot: &[u8], path: &'a Path) -> &'a [u8] {
    let p = bytes(path);
    if p == bytes(root) {
        return b".";
    }
    if croot == b"." {
        return p;
    }
    let rest = p.strip_prefix(croot).unwrap_or(p);
    rest.strip_prefix(b"/").unwrap_or(rest)
}

/// Go `CollectFilesReport`: walks `root` like `collect_files` and also records directory-read
/// errors and the files skipped for an unsupported extension. `workers` is Go's GOMAXPROCS (R5);
/// the walk caps it at 4 (`walkers`, detect.go).
pub fn collect_files_report(root: &Path, workers: usize) -> Result<WalkReport, Error> {
    collect_files_in_scope(root, workers, &Scope::default())
}

/// [`collect_files_report`] of a scan with `scope`.
pub(crate) fn collect_files_in_scope(
    root: &Path,
    workers: usize,
    scope: &Scope,
) -> Result<WalkReport, Error> {
    let env = Env {
        scope: scope.clone(),
        ..Env::process()
    };
    collect_files_report_in(root, workers, &env)
}

/// `collect_files_report` with the process state in `env` (`collect_files_report` is this with
/// `Env::process()`).
pub(super) fn collect_files_report_in(
    root: &Path,
    workers: usize,
    env: &Env,
) -> Result<WalkReport, Error> {
    let env = &env.physical();
    let root = &walk_root(root, env);
    let ign = new_ignorer(root, env);
    let real_root = resolve_root(root, env);
    let croot = clean_bytes(bytes(root));
    let f = |rep: &mut WalkReport,
             path: &Path,
             d: Option<&DirEntry>,
             err: Option<&io::Error>|
     -> Walk {
        if let Some(err) = err {
            // Record the failing entry instead of swallowing it, and keep walking siblings.
            rep.walk_errors
                .push(format!("{}: {err}", go_lossy(bytes(path))));
            return Walk::Continue;
        }
        let Some(d) = d else {
            return Walk::Continue; // Go: d is non-nil when err is nil
        };
        let rel_b = rel_bytes(root, &croot, path);
        let rel = go_lossy(rel_b);
        let slash_rel = rel.as_str();
        if d.file_type.is_dir() {
            if bytes(path) == bytes(root) {
                return Walk::Continue;
            }
            // graphify-out is a skipDir, but its memory/ subtree is scanned anyway.
            if slash_rel == GRAPHIFY_OUT || in_memory_dir(slash_rel) {
                return Walk::Continue;
            }
            if skip_dir(&dir_of(path), &d.name, env)
                || is_configured_out(path, &real_root, env)
                || is_nested_worktree(path, slash_rel, &real_root, env)
            {
                rep.pruned.push(format!("{slash_rel}/"));
                return Walk::SkipDir;
            }
            if ign.ignored(slash_rel, true) {
                rep.ignored.push(format!("{slash_rel}/"));
                return Walk::SkipDir;
            }
            return Walk::Continue;
        }
        if !admit_file(rel_b, d, &real_root) {
            return Walk::Continue;
        }
        let name = d.name.as_bytes();
        if SKIP_FILES.iter().any(|s| s.as_bytes() == name) {
            return Walk::Continue;
        }
        if is_installed_file(path, env) {
            // Recorded as pruned, so the shrink guard (D-122) lets its old nodes go.
            rep.pruned.push(rel);
            return Walk::Continue;
        }
        if slash_rel.starts_with("graphify-out/") && !in_memory_dir(slash_rel) {
            return Walk::Continue; // graph.json and friends are output, not source
        }
        let own_ext = gostd::strings::to_lower(gostd::filepath::ext(&go_lossy(name)));
        let ext = gostd::strings::to_lower(lang_ext(&own_ext));
        if d.file_type.is_symlink()
            && [DOCUMENT_EXTS, TEXT_DOC_EXTS, MEDIA_DOC_EXTS]
                .iter()
                .any(|l| l.contains(&ext.as_str()))
            && link_target_refused(rel_b, &real_root, &ign)
        {
            // Pruned, so the shrink guard (D-122) lets its old nodes go.
            rep.pruned.push(rel);
            return Walk::Continue;
        }
        if !SUPPORTED_EXTENSIONS.contains(&ext.as_str())
            && !MCP_CONFIG_FILES.iter().any(|s| s.as_bytes() == name)
        {
            // An extensionless file or a dotfile may still be a script: sniff its first line for a
            // shebang naming an interpreter that has an extractor.
            if !(ext.is_empty() || is_dotfile(slash_rel))
                || shebang_ext_of_file(&env.io(path)).is_empty()
            {
                rep.skipped += 1;
                let asset_pdf = ext == ".pdf"
                    && slash_rel
                        .split('/')
                        .any(|p| ASSET_DIR_MARKERS.iter().any(|m| p.ends_with(m)));
                let semantic_doc = (TEXT_DOC_EXTS.contains(&ext.as_str())
                    || MEDIA_DOC_EXTS.contains(&ext.as_str()))
                    && !asset_pdf
                    && !slash_rel.starts_with("graphify-out/");
                let key = if own_ext.is_empty() {
                    "(no extension)".to_string()
                } else {
                    own_ext
                };
                *rep.skipped_exts.entry(key).or_insert(0) += 1;
                // Upstream order: ignore rules, then sensitive, then classify.
                if !in_memory_dir(slash_rel) && ign.ignored(slash_rel, false) {
                    rep.ignored.push(rel);
                } else if !is_sensitive(&rel) {
                    *rep.unclassified
                        .entry(unclassified_suffix(&go_lossy(name)))
                        .or_insert(0) += 1;
                    if semantic_doc {
                        if std::str::from_utf8(rel_b).is_err() {
                            rep.raw
                                .insert(rel.clone(), PathBuf::from(OsStr::from_bytes(rel_b)));
                        }
                        rep.docs.push(rel);
                    }
                }
                return Walk::Continue;
            }
        }
        if is_sensitive(&rel) {
            return Walk::Continue;
        }
        if !in_memory_dir(slash_rel) && ign.ignored(slash_rel, false) {
            rep.ignored.push(rel);
            return Walk::Continue;
        }
        if std::str::from_utf8(rel_b).is_err() {
            rep.raw
                .insert(rel.clone(), PathBuf::from(OsStr::from_bytes(rel_b)));
        }
        rep.files.push(rel);
        Walk::Continue
    };
    let linked = linked_memory(root, &real_root, env);
    let mut rep = walk_tree_in(root, workers, env, linked.as_deref(), &f);
    rep.theme = crate::extract::theme_state(root, &rep.files);
    Ok(rep)
}

/// Go `walkNode`: what one directory adds to the walk: its own files and diagnostics, and its
/// subdirectories in the order they were met, each with `len(rep.files)` at that point (Go's
/// `subs` and `at`). A sub is an index into the walk's node list.
#[derive(Default)]
struct WalkNode {
    rep: WalkReport,
    subs: Vec<(usize, usize)>,
}

/// Go `walkNode.join`: appends node 0 and everything under it to a report in `filepath.WalkDir`
/// order. Go recurses on directory depth; this keeps an explicit stack of the open nodes.
fn join_nodes(mut nodes: Vec<WalkNode>) -> WalkReport {
    /// An open node: its files not yet appended (the first `at` of them were already) and its
    /// subs not yet visited.
    struct Frame {
        files: std::vec::IntoIter<String>,
        at: usize,
        subs: std::vec::IntoIter<(usize, usize)>,
    }
    let mut out = WalkReport::default();
    let mut open = |out: &mut WalkReport, id: usize| -> Frame {
        let n = std::mem::take(&mut nodes[id]);
        out.walk_errors.extend(n.rep.walk_errors);
        out.raw.extend(n.rep.raw);
        out.skipped += n.rep.skipped;
        out.docs.extend(n.rep.docs);
        out.ignored.extend(n.rep.ignored);
        out.pruned.extend(n.rep.pruned);
        for (k, v) in n.rep.skipped_exts {
            *out.skipped_exts.entry(k).or_insert(0) += v;
        }
        for (k, v) in n.rep.unclassified {
            *out.unclassified.entry(k).or_insert(0) += v;
        }
        Frame {
            files: n.rep.files.into_iter(),
            at: 0,
            subs: n.subs.into_iter(),
        }
    };
    let mut stack = vec![open(&mut out, 0)];
    while let Some(top) = stack.last_mut() {
        match top.subs.next() {
            Some((sub, at)) => {
                out.files.extend(top.files.by_ref().take(at - top.at));
                top.at = at;
                let frame = open(&mut out, sub);
                stack.push(frame);
            }
            None => {
                out.files.extend(top.files.by_ref());
                stack.pop();
            }
        }
    }
    out
}

/// Go `walkers`: the threads of one walk (on darwin 14 are no faster than 4).
const WALKERS: usize = 4;

/// A directory waiting for a walker: its node, its Go path and its entry.
struct Pending {
    node: usize,
    dir: PathBuf,
    d: DirEntry,
}

/// The walk's shared state. Go's goroutines (`spawn`, one per directory, or inline when no slot
/// is free) and `sync.WaitGroup` become a stack of pending directories that the walkers drain:
/// no thread recurses, so directory depth costs no stack.
struct Queue {
    pending: Vec<Pending>,
    /// Walkers reading a directory.
    busy: usize,
    /// A walker panicked: the others stop instead of waiting for it.
    aborted: bool,
    nodes: Vec<WalkNode>,
}

fn lock(q: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    q.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Marks the walk aborted when a walker unwinds, so `std::thread::scope` can join the others and
/// pass the panic on.
struct AbortOnPanic<'a>(&'a Mutex<Queue>, &'a Condvar);

impl Drop for AbortOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            lock(self.0).aborted = true;
            self.1.notify_all();
        }
    }
}

/// One walker: takes pending directories until none is left and no walker is busy.
fn walker(q: &Mutex<Queue>, cv: &Condvar, env: &Env, linked: Option<&Path>, f: &WalkFn<'_>) {
    let _abort = AbortOnPanic(q, cv);
    let mut g = lock(q);
    loop {
        if g.aborted {
            return;
        }
        let Some(t) = g.pending.pop() else {
            if g.busy == 0 {
                return;
            }
            g = cv.wait(g).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        g.busy += 1;
        let mut node = std::mem::take(&mut g.nodes[t.node]);
        drop(g);
        let subs = walk_one(&mut node, &t.dir, &t.d, env, linked, f);
        g = lock(q);
        g.busy -= 1;
        for (at, dir, d) in subs {
            let id = g.nodes.len();
            g.nodes.push(WalkNode::default());
            node.subs.push((id, at));
            g.pending.push(Pending { node: id, dir, d });
        }
        g.nodes[t.node] = node;
        cv.notify_all();
    }
}

/// Go `walkTree`'s `walk` for one directory: reads `dir` (sorted), calls `f` for each entry and
/// returns the subdirectories to walk, each with `len(n.rep.files)` when it was met. The entry
/// at `linked` is a symlink that stands for its directory.
fn walk_one(
    n: &mut WalkNode,
    dir: &Path,
    d: &DirEntry,
    env: &Env,
    linked: Option<&Path>,
    f: &WalkFn<'_>,
) -> Vec<(usize, PathBuf, DirEntry)> {
    // On an error ReadDir still returns the entries it could read.
    let (entries, err) = read_dir_sorted(&env.io(dir));
    if let Some((op, e)) = err
        && !matches!(
            f(&mut n.rep, dir, Some(d), Some(&path_error(op, dir, &e))),
            Walk::Continue
        )
    {
        return Vec::new();
    }
    let mut subs = Vec::new();
    for mut e in entries {
        let p = join(&[bytes(dir), e.name.as_bytes()]);
        if linked == Some(p.as_path())
            && let Ok(target) = fs::metadata(env.io(&p))
        {
            e.file_type = target.file_type();
        }
        if !matches!(f(&mut n.rep, &p, Some(&e), None), Walk::Continue) || !e.file_type.is_dir() {
            continue;
        }
        subs.push((n.rep.files.len(), p, e));
    }
    subs
}

/// Go `walkTree`: calls `f` for every entry under `root` as `filepath.WalkDir` would, with
/// directories read on up to `min(workers, 4)` threads, and joins the per-directory reports in
/// `WalkDir` order (detect.go:642-679).
#[cfg(test)]
pub(super) fn walk_tree(root: &Path, workers: usize, f: &WalkFn<'_>) -> WalkReport {
    walk_tree_in(root, workers, &Env::default(), None, f)
}

/// `walk_tree` with the I/O of a relative root under `env.cwd` (`Env::io`).
fn walk_tree_in(
    root: &Path,
    workers: usize,
    env: &Env,
    linked: Option<&Path>,
    f: &WalkFn<'_>,
) -> WalkReport {
    let mut top = WalkNode::default();
    let info = match fs::symlink_metadata(env.io(root)) {
        Ok(info) => info,
        Err(e) => {
            let _ = f(
                &mut top.rep,
                root,
                None,
                Some(&path_error("lstat", root, &e)),
            );
            return top.rep;
        }
    };
    // fs.FileInfoToDirEntry(info): the name is the base of the root as given.
    let d = DirEntry {
        name: OsStr::from_bytes(base_bytes(bytes(root))).to_os_string(),
        file_type: info.file_type(),
    };
    if !matches!(f(&mut top.rep, root, Some(&d), None), Walk::Continue) || !d.file_type.is_dir() {
        return join_nodes(vec![top]);
    }
    let q = Mutex::new(Queue {
        pending: vec![Pending {
            node: 0,
            dir: root.to_path_buf(),
            d,
        }],
        busy: 0,
        aborted: false,
        nodes: vec![top],
    });
    let cv = Condvar::new();
    let n = workers.clamp(1, WALKERS);
    std::thread::scope(|s| {
        for _ in 1..n {
            s.spawn(|| walker(&q, &cv, env, linked, f));
        }
        walker(&q, &cv, env, linked, f);
    });
    let nodes = q.into_inner().unwrap_or_else(PoisonError::into_inner).nodes;
    join_nodes(nodes)
}

/// Go `os.Open(dir)` and `File.ReadDir(limit)`: up to `limit` entries of `dir` in directory
/// order (`Err`: the open failed) and the error that ended the read, if any. An entry that
/// vanished during the read is skipped, as Go's ReadDir does. The one `std::fs::read_dir` of the
/// crate (R7): Go's sorted `os.ReadDir` is `read_dir_sorted`.
#[allow(clippy::disallowed_methods)]
fn read_dir_unsorted(dir: &Path, limit: usize) -> io::Result<(Vec<DirEntry>, Option<io::Error>)> {
    let mut es = Vec::new();
    // nosemgrep: rust.actix.path-traversal.tainted-path.tainted-path -- local CLI, the path is the caller's own argument
    for ent in fs::read_dir(dir)? {
        if es.len() == limit {
            break;
        }
        match ent.and_then(|e| {
            e.file_type().map(|file_type| DirEntry {
                name: e.file_name(),
                file_type,
            })
        }) {
            Ok(d) => es.push(d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Ok((es, Some(e))),
        }
    }
    Ok((es, None))
}

/// Go `os.ReadDir`: the entries of `dir` sorted by name bytes and the error with Go's op
/// (`open`, or `readdirent` mid-read); on an error, the entries read before it.
fn read_dir_sorted(dir: &Path) -> (Vec<DirEntry>, Option<(&'static str, io::Error)>) {
    let (mut es, err) = match read_dir_unsorted(dir, usize::MAX) {
        Ok((es, err)) => (es, err.map(|e| ("readdirent", e))),
        Err(e) => return (Vec::new(), Some(("open", e))),
    };
    es.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    (es, err)
}

/// The names in `dir`, sorted; empty when it cannot be read.
pub(crate) fn dir_names(dir: &Path) -> Vec<OsString> {
    read_dir_sorted(dir).0.into_iter().map(|e| e.name).collect()
}

/// The worker count of a walk (Go: GOMAXPROCS = NumCPU, R5).
fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Go `CollectFiles`: the supported source files under `root`, relative to it, in walk order.
pub fn collect_files(root: &Path) -> Result<Vec<String>, Error> {
    Ok(collect_files_report(root, workers())?.files)
}

/// Go `CollectManifests`: the package manifests (`pyproject.toml`, `Cargo.toml`, `go.mod`,
/// `pom.xml`, `package.json`, `pnpm-workspace.yaml`, `tsconfig.json`, `jsconfig.json`) under `root`,
/// with the skip and ignore rules of `collect_files`.
pub fn collect_manifests(root: &Path) -> Result<Vec<String>, Error> {
    collect_manifests_in(root, &Scope::default())
}

/// [`collect_manifests`] of a scan with `scope`.
pub(crate) fn collect_manifests_in(root: &Path, scope: &Scope) -> Result<Vec<String>, Error> {
    let mut env = Env::process().physical();
    env.scope = scope.clone();
    let env = &env;
    let root = &walk_root(root, env);
    let mut files = Vec::new();
    let ign = new_ignorer(root, env);
    let real_root = resolve_root(root, env);
    let croot = clean_bytes(bytes(root));
    let res = gostd::filepath::walk_dir(root, |path, d, err| {
        let (None, Some(d)) = (err, d) else {
            return Walk::Continue; // unreadable entry: skip, don't abort the whole walk
        };
        let rel_b = rel_bytes(root, &croot, path);
        let rel = go_lossy(rel_b);
        if d.file_type.is_dir() {
            if bytes(path) == bytes(root) {
                return Walk::Continue;
            }
            if skip_dir(&dir_of(path), &d.name, env)
                || is_configured_out(path, &real_root, env)
                || is_nested_worktree(path, &rel, &real_root, env)
                || ign.ignored(&rel, true)
            {
                return Walk::SkipDir;
            }
            return Walk::Continue;
        }
        let name = d.name.as_bytes();
        if !(PACKAGE_MANIFEST_FILES
            .iter()
            .any(|s| name.eq_ignore_ascii_case(s.as_bytes()))
            || JS_MANIFEST_FILES.iter().any(|s| s.as_bytes() == name))
            || !admit_file(rel_b, d, &real_root)
        {
            return Walk::Continue;
        }
        if ign.ignored(&rel, false) {
            return Walk::Continue;
        }
        files.push(rel);
        Walk::Continue
    });
    res.map(|()| files).map_err(|e| Error(e.to_string()))
}
