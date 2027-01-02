//! Upstream `tests/test_languages.py`, the `test_fortran_*` tests (0.9.133).

use std::collections::HashMap;

use crate::extract::{file_from_bytes, resolve};

/// The (relation, source, target, context) of each edge and the labels of the nodes.
type Run = (Vec<(String, String, String, String)>, Vec<String>);

fn run(files: &[(&str, &str)]) -> Run {
    let results: Vec<_> = (files.iter())
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| (*f).to_string()).collect();
    let out = resolve(&results, &names, 1);
    // A node of a file is `label@file`, a node with none its label.
    let labels: HashMap<&str, String> = (out.nodes.iter())
        .map(|n| {
            let at = n.source_file.as_str();
            let name = match at {
                "" => n.label.to_string(),
                _ => format!("{}@{at}", n.label),
            };
            (n.id.as_str(), name)
        })
        .collect();
    let edges = (out.edges.iter())
        .map(|e| {
            let name = |id: &str| labels.get(id).cloned().unwrap_or_else(|| id.to_string());
            (
                e.relation.as_str().to_string(),
                name(&e.source),
                name(&e.target),
                e.context.to_string(),
            )
        })
        .collect();
    let mut nodes: Vec<String> = labels.into_values().collect();
    nodes.sort();
    (edges, nodes)
}

fn has(run: &Run, relation: &str, source: &str, target: &str, context: &str) -> bool {
    (run.0.iter()).any(|e| e.0 == relation && e.1 == source && e.2 == target && e.3 == context)
}

const SHAPES: &str = "\
module Shapes
  use iso_fortran_env
  type :: Point
    real :: x
  end type
  type, extends(Point) :: Pixel
  contains
    procedure :: area => pixel_area
    procedure :: imported
  end type
  interface total
    module procedure pixel_area, helper
  end interface
contains
  function pixel_area(p) result(a)
    type(Pixel) :: p
    type(Point) :: a
    real :: v(3)
    a = v(1) + total(p)
  end function
  subroutine Draw(p)
    type(Pixel) :: p
    a = PIXEL_AREA(p)
    call helper(p)
    call missing()
  end subroutine
end module
program main
  use Shapes
  call draw(x)
end program
";

#[test]
fn fortran_modules_types_procedures_and_calls() {
    let r = run(&[("shapes.f90", SHAPES)]);
    let at = |l: &str| format!("{l}@shapes.f90");
    let edge = |rel: &str, s: &str, t: &str, c: &str| {
        assert!(has(&r, rel, &at(s), &at(t), c), "{rel} {s} {t}: {:?}", r.0);
    };
    edge("defines", "shapes.f90", "shapes", "");
    edge("defines", "shapes.f90", "main", "");
    edge("defines", "shapes", "draw()", "");
    edge("imports", "shapes", "iso_fortran_env", "use");
    edge("inherits", "pixel", "point", "");
    edge("method", "pixel", "pixel_area()", "type_bound_procedure");
    edge(
        "dispatches_to",
        "total()",
        "pixel_area()",
        "generic_interface",
    );
    edge("references", "draw()", "pixel", "parameter_type");
    edge("references", "pixel_area()", "point", "return_type");
    edge("calls", "pixel_area()", "total()", "call");
    edge("calls", "draw()", "pixel_area()", "call");
    edge("calls", "main", "draw()", "call");
    assert!(has(&r, "calls", &at("draw()"), "missing", "call"));
    assert!(has(
        &r,
        "method",
        &at("pixel"),
        "imported",
        "type_bound_procedure"
    ));
    // `v(1)` is an array element, not a call.
    assert!(!r.1.iter().any(|n| n.starts_with('v')), "{:?}", r.1);
}

#[test]
fn fortran_names_of_other_files_bind_to_the_one_definition() {
    let r = run(&[
        (
            "a/main.f90",
            "subroutine top(q)\n  type(Vec) :: q\n  call Log_Msg(q)\n  call twice()\nend\n\
             type, extends(warn) :: t\nend type\n",
        ),
        (
            "b/util.f",
            "      MODULE M\n      TYPE VEC\n      END TYPE\n      CONTAINS\n      \
             SUBROUTINE LOG_MSG(V)\n      END SUBROUTINE\n      SUBROUTINE WARN\n      \
             END SUBROUTINE\n      SUBROUTINE TWICE\n      END SUBROUTINE\n      END MODULE\n",
        ),
        ("c/other.f08", "subroutine twice\nend\n"),
    ]);
    let top = "top()@a/main.f90";
    assert!(
        has(&r, "calls", top, "log_msg()@b/util.f", "call"),
        "{:?}",
        r.0
    );
    assert!(has(&r, "references", top, "vec@b/util.f", "parameter_type"));
    // Two definitions, and a base type is never a function.
    assert!(has(&r, "calls", top, "twice", "call"));
    assert!(has(&r, "inherits", "t@a/main.f90", "warn", ""));
    assert!(!r.1.contains(&"log_msg".to_string()), "{:?}", r.1);
}

#[test]
fn fortran_each_file_has_its_own_used_module() {
    let r = run(&[
        ("a.f90", "subroutine one\n  use mpi\nend\n"),
        ("b.f90", "subroutine two\n  use mpi\nend\n"),
    ]);
    for (s, f) in [("one()", "a.f90"), ("two()", "b.f90")] {
        let (s, t) = (format!("{s}@{f}"), format!("mpi@{f}"));
        assert!(has(&r, "imports", &s, &t, "use"), "{:?}", r.0);
    }
}

#[test]
fn fortran_capital_f_reads_no_included_file() {
    let secret = std::env::temp_dir().join(format!("fortran-secret-{}.h", std::process::id()));
    std::fs::write(&secret, "subroutine leaked\nend\n").unwrap();
    let path = secret.to_str().unwrap();
    for directive in [
        "#include \"{}\"",
        "  #  include <{}>",
        "%:include \"{}\"",
        "#include_next \"{}\"",
        "#import \"{}\"",
        "#/* a\n b */include \"{}\"",
        "#inc\\\nlude \"{}\"",
        "x = 1\r#include \"{}\"",
        "#/*#/**/*//**/ /* c */include \"{}\"",
    ] {
        let src = format!("{}\nsubroutine kept\nend\n", directive.replace("{}", path));
        let r = run(&[("m.F90", &src)]);
        let leaked = r.1.iter().any(|n| n.starts_with("leaked"));
        assert!(!leaked, "{directive}: {:?}", r.1);
    }
    std::fs::remove_file(&secret).unwrap();
    let r = run(&[(
        "m.F90",
        "#define NAME made\n#include \"mpif.h\"\nsubroutine kept\n  call NAME()\nend\n",
    )]);
    assert!(r.1.contains(&"kept()@m.F90".to_string()), "{:?}", r.1);
}

#[test]
fn fortran_a_used_module_is_no_other_node_of_its_name() {
    let r = run(&[
        (
            "a.f90",
            "module geo\nend module\nsubroutine one\n  use geo\nend\n",
        ),
        ("b.f90", "subroutine two\n  use geo\n  use impl\nend\n"),
        ("c.f90", "subroutine three\n  call impl()\nend\n"),
        ("d.f90", "subroutine impl\nend\n"),
        ("e.f90", "module impl\nend module\n"),
    ]);
    // The module of the file and the one it uses, as upstream.
    let geo = r.1.iter().filter(|n| *n == "geo@a.f90").count();
    assert_eq!(geo, 2, "{:?}", r.1);
    // Three things are `impl` without `()`, one is `impl()`.
    assert!(has(&r, "calls", "three()@c.f90", "impl()@d.f90", "call"));
    assert!(has(&r, "imports", "two()@b.f90", "impl@b.f90", "use"));
}

#[test]
fn fortran_names_that_fold_to_one_id_bind_apart() {
    let r = run(&[
        (
            "a.f90",
            "subroutine one\n  call foo_()\n  call bar_()\nend\n",
        ),
        ("b.f90", "subroutine two\n  call foo()\n  call bar()\nend\n"),
        ("c.f90", "subroutine foo\nend\n"),
        ("d.f90", "subroutine foo_\nend\n"),
        ("run", "#!/bin/bash\n:\n"),
        ("e.f90", "subroutine three\n  call run()\nend\n"),
        // One file id, as `x.f90` and `x.F90` have.
        ("x-y.f90", "subroutine same\nend\n"),
        ("x_y.f90", "subroutine same\n  call foo()\nend\n"),
    ]);
    for (s, t) in [
        ("one()@a.f90", "foo_()@d.f90"),
        ("one()@a.f90", "bar_"),
        ("two()@b.f90", "foo()@c.f90"),
        ("two()@b.f90", "bar"),
        ("three()@e.f90", "run"),
        ("same()@x_y.f90", "foo()@c.f90"),
    ] {
        assert!(has(&r, "calls", s, t, "call"), "{s} {t}: {:?}", r.0);
    }
    assert!(r.1.contains(&"same()@x-y.f90".to_string()), "{:?}", r.1);
}

#[test]
fn fortran_a_name_with_no_letter_is_no_node() {
    let src = "subroutine one\n  x = $(1)\n  y = a + &\n$ (2)\n  call $()\nend\nsubroutine (a)\n  \
               call two()\nend\n";
    let r = run(&[("a.f90", src)]);
    assert_eq!(r.1, ["a.f90@a.f90", "one()@a.f90"], "{:?}", r.0);
    assert_eq!(r.0.len(), 1, "{:?}", r.0);
}

#[test]
fn fortran_cpp_runs_also_with_an_include_in_a_comment() {
    let cpp = std::process::Command::new("cpp").arg("--version").output();
    if !cpp.is_ok_and(|o| o.status.success()) {
        return;
    }
    let src = "#define NAME made\n!#include \"a.h\"\n! see # include\nsubroutine kept\n  \
               s = '#include'\n  call NAME()\nend\n";
    let r = run(&[("m.F90", src)]);
    assert!(
        has(&r, "calls", "kept()@m.F90", "made", "call"),
        "{:?}",
        r.0
    );
}

#[test]
fn fortran_endless_tokens_are_not_parsed() {
    for src in [
        format!("x = 9{}", "a".repeat(100_000)),
        "99999999H ".repeat(20_000),
        "/*)".repeat(50_000),
    ] {
        let r = file_from_bytes("a.f90", src.as_bytes());
        assert!(r.over_budget && r.nodes.len() == 1);
    }
    let src = "subroutine s\n  write(*,10) x\n10 format(5Habcde, 1H*, '/*')\nend\n".repeat(500);
    let r = file_from_bytes("a.f90", src.as_bytes());
    assert!(!r.over_budget && r.nodes.len() == 2);
}

/// `//` joins two strings; `cpp` took it for a comment and cut the line.
#[test]
fn fortran_capital_f_keeps_the_text_after_a_concatenation() {
    let src = "subroutine s(a, b)\n  character(9) :: a, b\n  a = b // fmt(1)\n  if (a // b == 'x') then\n    \
               call u()\n  end if\nend\nsubroutine t\n  call v()\nend\nfunction fmt(i)\nend\n";
    let calls = |file: &str| {
        let r = run(&[(file, src)]);
        let calls = r.0.into_iter().filter(|e| e.0 == "calls");
        let mut calls: Vec<String> = calls
            .map(|e| format!("{} {}", e.1, e.2).replace(&format!("@{file}"), ""))
            .collect();
        calls.sort();
        calls
    };
    assert_eq!(calls("m.f90"), ["s() fmt()", "s() u", "t() v"]);
    assert_eq!(calls("m.F90"), calls("m.f90"));
}

/// The `cpp` of GCC is a driver: what it starts (`cc1`) must end with it. This text gives more
/// than `CPP_MAX` at once and then keeps `cc1` busy without output.
#[cfg(target_os = "linux")]
#[test]
fn fortran_a_stopped_cpp_leaves_no_process() {
    // The most CPU time, in ticks of 10 ms, of a `cc1` of this session that runs.
    let running = || {
        let stat = |p: &std::path::Path| {
            let s = std::fs::read_to_string(p).ok()?;
            let (name, rest) = s.split_once('(')?.1.rsplit_once(") ")?;
            let f: Vec<String> = rest.split(' ').map(str::to_string).collect();
            let cpu = f[11].parse::<u32>().ok()? + f[12].parse::<u32>().ok()?;
            Some((name.to_string(), f[0].clone(), f[3].clone(), cpu))
        };
        let session = stat("/proc/self/stat".as_ref()).unwrap().2;
        gostd::filepath::glob("/proc/[0-9]*/stat".as_ref())
            .unwrap()
            .iter()
            .filter_map(|p| stat(p))
            .filter(|(name, state, sid, _)| name == "cc1" && state != "Z" && *sid == session)
            .map(|(.., cpu)| cpu)
            .max()
    };
    // One write of `cc1` is past `CPP_MAX`, so that no later one meets the closed pipe.
    let mut src = format!(
        "#define z {}\n{}",
        "x".repeat((1 << 20) - 1),
        "z\n".repeat(32)
    );
    src.push_str(&"! a comment line\n".repeat(270));
    src.push_str("#define a0\n");
    for i in 1..7 {
        let of = format!("a{} ", i - 1);
        src.push_str(&format!("#define a{i} {}\n", of.repeat(8)));
    }
    src.push_str(&"a6\n".repeat(1200));
    file_from_bytes("m.F90", src.as_bytes());
    // Another test can run a `cpp` of its own, which takes far less than these 2 s.
    while let Some(cpu) = running() {
        assert!(cpu < 200, "cc1 still runs");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// `cpp -P` dropped blank lines, and with them the lines of what follows. (Apple's `cpp` still does.)
#[cfg(target_os = "linux")]
#[test]
fn fortran_capital_f_keeps_its_lines() {
    let src = "module m\n\n\ncontains\n\nsubroutine s\n  call t()\nend\n\nsubroutine t\nend\nend\n";
    let lines = |file: &str| {
        let nodes = file_from_bytes(file, src.as_bytes()).nodes;
        let at = nodes.iter().map(|n| n.source_location.to_string());
        at.collect::<Vec<_>>()
    };
    assert_eq!(lines("m.F90"), ["L1", "L1", "L6", "L10"]);
    assert_eq!(lines("m.F90"), lines("m.f90"));
}
