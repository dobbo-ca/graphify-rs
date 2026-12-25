//! Port of `langfamily.go`: the language interop family of a source file. A call in one
//! language never binds by name to a definition in another family, so a name-matched `calls`
//! edge across families is a phantom label collision. Unknown extensions are `""`: [`cross`]
//! never filters them, but `graph::build` drops an INFERRED call from or to a known family.

use gostd::filepath::ext;
use gostd::strings::to_lower;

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
        ".erl" | ".hrl" | ".escript" => "erlang",
        ".ex" | ".exs" => "elixir",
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
    let e = ext(source_file);
    // Resolve asks this for each candidate of each call: the usual extension copies nothing.
    if e.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        return by_ext(e);
    }
    by_ext(&to_lower(e))
}

/// Go `langfamily.Cross`: whether `a` and `b` are in different, both-known families.
pub fn cross(a: &str, b: &str) -> bool {
    let (fa, fb) = (of(a), of(b));
    !fa.is_empty() && !fb.is_empty() && fa != fb
}

/// Go `langfamily.Component`: a single-file component (`.vue`, `.svelte`, `.astro`, `.ejs`).
pub fn component(source_file: &str) -> bool {
    matches!(
        to_lower(ext(source_file)).as_str(),
        ".vue" | ".svelte" | ".astro" | ".ejs"
    )
}
