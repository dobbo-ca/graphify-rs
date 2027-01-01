//! KindMask registration (plan hazard "KindMask registration order"). An arborist tree carries
//! mask bits only for kinds named before it was parsed, and bits go in first-registration order, per
//! language. So `ts::parse` names every kind of a language once, in Go's init order, before the
//! first parse with it. A language that no file uses is never loaded: its grammar inflates its
//! tables on first use. No `kind_mask` call anywhere else.
//!
//! Each language keeps its names and masks in its own file: `<lang>::register_kinds()` names
//! them in Go's order (package-level vars by file name, then declaration order, then `init()`)
//! and stores the masks in that file's own `OnceLock`.

use std::sync::Once;

use arborist::Language;

/// Names the kinds of `lang` before its first parse; other threads wait until they are named.
pub(crate) fn register_kinds_for(lang: &Language) {
    if let Some((once, register)) = registrar(lang.tables.name) {
        once.call_once(register);
    }
}

/// The `register_kinds` for the grammar `name`, with its once-guard.
pub(crate) fn registrar(name: &str) -> Option<(&'static Once, fn())> {
    macro_rules! of {
        ($lang:ident) => {{
            static ONCE: Once = Once::new();
            Some((&ONCE, super::$lang::register_kinds as fn()))
        }};
    }
    match name {
        "bash" => of!(bash),
        "c" => of!(c),
        "cpp" => of!(cpp),
        "c_sharp" => of!(csharp),
        "go" => of!(golang),
        "java" => of!(java),
        "javascript" | "typescript" | "tsx" => of!(javascript),
        "julia" => of!(julia),
        "kotlin" => of!(kotlin),
        "lua" => of!(lua),
        "php" => of!(php),
        "python" => of!(python),
        "ruby" => of!(ruby),
        "rust" => of!(rust),
        "scala" => of!(scala),
        "hcl" => of!(terraform),
        "verilog" => of!(verilog),
        "zig" => of!(zig),
        _ => None,
    }
}

/// Names every kind of every ported language, once per process: for the tests.
#[cfg(test)]
pub fn register_kinds() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        super::bash::register_kinds();
        super::c::register_kinds();
        super::cpp::register_kinds();
        super::csharp::register_kinds();
        super::golang::register_kinds();
        super::java::register_kinds();
        super::javascript::register_kinds();
        super::julia::register_kinds();
        super::kotlin::register_kinds();
        super::lua::register_kinds();
        super::php::register_kinds();
        super::python::register_kinds();
        super::ruby::register_kinds();
        super::rust::register_kinds();
        super::scala::register_kinds();
        super::terraform::register_kinds();
        super::verilog::register_kinds();
        super::zig::register_kinds();
    });
}
