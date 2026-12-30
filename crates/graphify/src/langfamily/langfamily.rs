//! Port of `langfamily.go`: the language interop family of a source file. A call in one
//! language never binds by name to a definition in another family, so a name-matched `calls`
//! edge across families is a phantom label collision. Unknown extensions are `""`: [`cross`]
//! never filters them, but `graph::build` drops an INFERRED call from or to a known family.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock};

use gostd::filepath::ext;
use gostd::strings::to_lower;

/// The `language.<ext>=` lines of the project's `.graphifyrc`: a lowercased extension and the one
/// its files are read as, sorted. One for the process, like `extract::set_scan`: a run builds one
/// project.
static DECLARED: RwLock<Vec<(String, &'static str)>> = RwLock::new(Vec::new());
/// Whether `DECLARED` has an entry, so that a run without one takes no lock.
static ANY: AtomicBool = AtomicBool::new(false);

/// Upstream `set_language_overrides`. `declared` must be sorted by extension.
pub fn set_declared(declared: Vec<(String, &'static str)>) {
    ANY.store(!declared.is_empty(), Ordering::SeqCst);
    *DECLARED.write().unwrap_or_else(PoisonError::into_inner) = declared;
}

/// Upstream `get_language_overrides`.
pub fn all_declared() -> Vec<(String, &'static str)> {
    if !ANY.load(Ordering::Relaxed) {
        return Vec::new();
    }
    (DECLARED.read().unwrap_or_else(PoisonError::into_inner)).clone()
}

/// The extensions declared to be one of `langs` (upstream `_declared_language_suffixes`). A key
/// such as `tpl/../x.ts` is no extension.
pub fn declared(langs: &[&str]) -> Vec<String> {
    let mut all = all_declared();
    all.retain(|(e, to)| langs.contains(to) && ext(e) == e);
    all.into_iter().map(|(e, _)| e).collect()
}

/// Upstream `effective_suffix`: the extension `file` is read as, the declared one or its own
/// (case kept).
pub fn lang_ext(file: &str) -> &str {
    let own = ext(file);
    if !ANY.load(Ordering::Relaxed) {
        return own;
    }
    let low = to_lower(own);
    (DECLARED.read().unwrap_or_else(PoisonError::into_inner))
        .iter()
        .find(|(e, _)| *e == low)
        .map_or(own, |&(_, to)| to)
}

/// `file` with the extension it is read as: `src/mod.rs` for a `src/mod.rsx` declared as Rust.
pub fn native_name(file: &str) -> Cow<'_, str> {
    let (own, to) = (ext(file), lang_ext(file));
    if own == to {
        return Cow::Borrowed(file);
    }
    Cow::Owned(format!("{}{to}", &file[..file.len() - own.len()]))
}

/// Whether [`lang_ext`] of `file` is `want`.
pub fn has_ext(file: &str, want: &str) -> bool {
    lang_ext(file) == want
}

/// Go `byExt` (`langfamily.go:21-55`).
fn by_ext(e: &str) -> &'static str {
    match e {
        ".go" => "go",
        ".rs" => "rust",
        // JS/TS module graph, and single-file components that script as JS/TS
        ".js" | ".jsx" | ".mjs" | ".cjs" | ".ts" | ".mts" | ".cts" | ".tsx" | ".vue"
        | ".svelte" | ".astro" | ".ejs" => "jsts",
        ".py" | ".pyi" => "py",
        // JVM interop (Java/Kotlin/Scala)
        ".java" | ".kt" | ".kts" | ".scala" | ".sc" | ".groovy" | ".gradle" => "jvm",
        // C-family: shared headers, C/C++ mix
        ".c" | ".h" | ".cc" | ".cpp" | ".cxx" | ".hpp" | ".hh" | ".hxx" | ".cu" | ".cuh"
        | ".metal" | ".ino" | ".m" | ".mm" | ".swift" => "native",
        ".cs" | ".vb" | ".razor" | ".cshtml" | ".xaml" => "dotnet",
        // Ruby (.rake tasks are plain Ruby, #1784)
        ".rb" | ".rake" => "ruby",
        ".php" | ".phtml" | ".php3" | ".php4" | ".php5" | ".php7" | ".phps" => "php",
        ".lua" | ".luau" => "lua",
        // D-481: upstream has no family for a WoW `.toc`, so its Lua calls stay inside `.toc`
        ".toc" => "wowtoc",
        ".jl" => "julia",
        ".zig" => "zig",
        ".v" | ".sv" | ".svh" | ".vh" => "verilog",
        ".sh" | ".bash" => "shell",
        // D-160: the single-language families of upstream `_LANG_FAMILY_BY_EXT` (#5247)
        ".cbl" | ".cob" | ".cobol" | ".cpy" => "cobol",
        ".liquid" => "liquid",
        ".r" => "r",
        ".sol" => "solidity",
        // D-540: upstream has no family for Blood
        ".blood" => "blood",
        ".erl" | ".hrl" | ".escript" => "erlang",
        ".ex" | ".exs" => "elixir",
        // D-1061: upstream has no family for Common Lisp
        ".lisp" | ".cl" | ".lsp" | ".asd" => "commonlisp",
        ".dart" => "dart",
        ".sql" => "sql",
        ".ps1" | ".psm1" | ".psd1" => "powershell",
        // D-484: keyword ids are bare names, which another language's import may spell
        ".robot" | ".resource" => "robot",
        _ => "",
    }
}

/// Go `langfamily.Of`: the interop family of `source_file`'s language, or `""` when the
/// extension is unknown or `source_file` is empty.
pub fn of(source_file: &str) -> &'static str {
    if source_file.is_empty() {
        return "";
    }
    let e = lang_ext(source_file);
    // Resolve asks this for each candidate of each call: the usual extension copies nothing.
    if e.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        return by_ext(e);
    }
    by_ext(&to_lower(e))
}

/// Whether `file` is YAML, whose keys are data: no code names them.
pub fn is_yaml(file: &str) -> bool {
    let ext = lang_ext(file);
    ext.eq_ignore_ascii_case(".yaml") || ext.eq_ignore_ascii_case(".yml")
}

/// Go `langfamily.Cross`: whether `a` and `b` are in different, both-known families.
pub fn cross(a: &str, b: &str) -> bool {
    let (fa, fb) = (of(a), of(b));
    !fa.is_empty() && !fb.is_empty() && fa != fb
}

/// Go `langfamily.Component`: a single-file component (`.vue`, `.svelte`, `.astro`, `.ejs`).
pub fn component(source_file: &str) -> bool {
    matches!(
        to_lower(lang_ext(source_file)).as_str(),
        ".vue" | ".svelte" | ".astro" | ".ejs"
    )
}
