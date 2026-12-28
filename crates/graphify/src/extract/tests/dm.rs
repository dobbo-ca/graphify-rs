//! Upstream `extractors/dm.py` (0.9.133).

use std::collections::HashMap;

use crate::extract::{file_from_bytes, resolve};

type Edges = Vec<(String, String, String, &'static str)>;

fn run(files: &[(&str, &[u8])]) -> (Vec<String>, Edges) {
    let results: Vec<_> = (files.iter()).map(|(f, s)| file_from_bytes(f, s)).collect();
    let names: Vec<String> = files.iter().map(|(f, _)| (*f).to_string()).collect();
    let out = resolve(&results, &names, 1);
    let labels: HashMap<&str, &str> = (out.nodes.iter())
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let name = |id: &str| (*labels.get(id).unwrap_or(&id)).to_string();
    let edges = (out.edges.iter())
        .map(|e| {
            let (s, t) = (name(&e.source), name(&e.target));
            (e.relation.as_str().to_string(), s, t, e.confidence.as_str())
        })
        .collect();
    let nodes = out.nodes.iter().map(|n| n.label.to_string()).collect();
    (nodes, edges)
}

fn has(edges: &Edges, relation: &str, s: &str, t: &str) -> bool {
    edges
        .iter()
        .any(|e| e.0 == relation && e.1 == s && e.2 == t)
}

#[test]
fn dm_types_procs_calls_and_includes() {
    let (nodes, edges) = run(&[
        (
            "world.dme",
            b"#include \"code\\sub\\a.dm\"\n#include \"./code/b.dm\"\n#include \"missing.dm\"\n",
        ),
        (
            "code/sub/a.dm",
            b"#include \"../b.dm\"\n\
              /obj/item\n\
              \tproc/use(mob/user)\n\
              \t\thelper(user)\n\
              \t\tother()\n\
              \t\tuser.speak()\n\
              \t\tnew /obj/item/weapon(src)\n\
              \t\t..()\n\n\
              /obj/item/weapon\n\
              \tproc/swing()\n\
              \t\treturn\n\n\
              /proc/helper(u)\n\
              \treturn\n",
        ),
        ("code/b.dm", b"/proc/other()\n\treturn\n"),
        ("far.dm", b"/proc/far()\n\tother()\n"),
    ]);
    for l in [
        "/obj/item",
        "/obj/item/use()",
        "/obj/item/weapon",
        "helper()",
    ] {
        assert!(nodes.iter().any(|n| n == l), "{l}: {nodes:?}");
    }
    for (relation, s, t) in [
        ("method", "/obj/item", "/obj/item/use()"),
        ("contains", "a.dm", "helper()"),
        ("calls", "/obj/item/use()", "helper()"),
        ("calls", "/obj/item/use()", "other()"),
        ("instantiates", "/obj/item/use()", "/obj/item/weapon"),
        ("imports_from", "world.dme", "a.dm"),
        ("imports_from", "world.dme", "b.dm"),
        ("imports_from", "a.dm", "b.dm"),
    ] {
        assert!(has(&edges, relation, s, t), "{relation} {s} {t}: {edges:?}");
    }
    assert!(edges.iter().any(|e| e.0 == "imports" && e.1 == "world.dme"));
    // The include is the evidence: EXTRACTED with it, INFERRED without.
    let conf = |s: &str| {
        let of =
            |e: &&(String, String, String, &str)| e.0 == "calls" && e.1 == s && e.2 == "other()";
        edges.iter().find(of).map(|e| e.3)
    };
    assert_eq!(conf("/obj/item/use()"), Some("EXTRACTED"), "{edges:?}");
    assert_eq!(conf("far()"), Some("INFERRED"), "{edges:?}");
}

#[test]
fn dm_icon_states_maps_and_interfaces() {
    let chunk = |kind: &[u8], data: &[u8]| {
        let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
        out.extend([kind, data, &[0; 4]].concat());
        out
    };
    let desc: &[u8] = b"# BEGIN DMI\nstate = \"open\"\n\tdirs = 1\nstate = \"closed\"\n";
    let png = |c: Vec<u8>| [b"\x89PNG\r\n\x1a\n".as_slice(), &c].concat();
    let plain = png(chunk(b"tEXt", &[b"Description\0", desc].concat()));
    let packed = deflate::zlib::encode(desc, deflate::DEFAULT_COMPRESSION).unwrap();
    let packed = png(chunk(
        b"zTXt",
        &[b"Description\0\0".as_slice(), &packed].concat(),
    ));
    for sheet in [plain, packed] {
        let (_, edges) = run(&[("a.dmi", &sheet)]);
        assert!(has(&edges, "contains", "a.dmi", "\"open\""), "{edges:?}");
        assert!(has(&edges, "contains", "a.dmi", "\"closed\""));
    }

    let map = b"\"a\" = (/turf/floor,/area/x{name = \"a,(/no)\"})\r\n\"b\" = (\r\n/obj/item,\r\n\
                /turf/floor)\r\n\r\n(1,1,1) = {\"\r\n/not/this\r\n\"}\r\n";
    let r = file_from_bytes("m.dmm", map);
    let uses: Vec<_> = (r.edges.iter())
        .map(|e| (e.target.as_str(), e.source_location.to_string()))
        .collect();
    let want = [("turf_floor", "L1"), ("area_x", "L1"), ("obj_item", "L2")];
    assert_eq!(uses, want.map(|(t, l)| (t, l.to_string())));

    let (_, edges) = run(&[(
        "ui.dmf",
        b"window \"main\"\n\telem \"map\"\n\t\ttype = MAP\n\t\ttype = X\n",
    )]);
    assert!(has(&edges, "contains", "ui.dmf", "window \"main\""));
    assert!(
        has(&edges, "contains", "window \"main\"", "elem \"map\" [MAP]"),
        "{edges:?}"
    );
}

#[test]
fn dm_includes_that_name_no_other_file() {
    let (_, edges) = run(&[
        // Itself, a file that is not there (its id is that of `helpers.dm`), and `code/sub.dm`.
        (
            "code/a.DM",
            b"#include \"a.DM\"\n#include \"helpers.dm\"\n#include \"SUB\\..\\sub.dm\"\n",
        ),
        ("code/sub.dm", b"/proc/sub()\n"),
        ("helpers.dm", b"/proc/help()\n"),
    ]);
    let imports: Vec<_> = (edges.iter())
        .filter(|e| e.0.starts_with("imports"))
        .map(|e| (e.0.as_str(), e.1.as_str(), e.2.as_str()))
        .collect();
    assert_eq!(imports, [("imports_from", "a.DM", "sub.dm")]);
}

#[test]
fn dm_calls_bind_as_upstream() {
    let (nodes, edges) = run(&[
        (
            "a.dm",
            b"#include \"b.dm\"\n\
              /look\n\
              /proc/look()\n\
              /obj/egg/burst\n\
              /obj/egg/proc/burst()\n\
              /proc/go()\n\
              \tlook()\n\
              \tburst()\n\
              \ttwice()\n\
              \tmax(1, 2)\n\
              \tnew /look()\n",
        ),
        ("b.dm", b"/proc/twice()\n/proc/max()\n"),
        ("sub/c.dm", b"/proc/twice()\n"),
        ("d.dm", b"/proc/far()\n\tlook()\n"),
    ]);
    // A type and a proc of one name are two nodes (D-040), and a call names the proc.
    for l in ["/look", "look()", "/obj/egg/burst", "/obj/egg/burst()"] {
        assert!(nodes.iter().any(|n| n == l), "{l}: {nodes:?}");
    }
    let of = |s: &str| {
        let of = (edges.iter()).filter(|e| e.1 == s && matches!(&*e.0, "calls" | "instantiates"));
        of.map(|e| (e.2.as_str(), e.3)).collect::<Vec<_>>()
    };
    let mut go = of("go()");
    go.sort();
    // The include picks one of two `twice()`: INFERRED. `max` is a builtin.
    let want = [
        ("/look", "EXTRACTED"),
        ("/obj/egg/burst()", "EXTRACTED"),
        ("look()", "EXTRACTED"),
        ("twice()", "INFERRED"),
    ];
    assert_eq!(go, want, "{edges:?}");
    assert_eq!(of("far()"), [("look()", "INFERRED")], "{edges:?}");
}

#[test]
fn dm_lines_are_those_of_python() {
    let r = file_from_bytes(
        "a.dmf",
        "window \"w\"\r elem \"a [b\"\r type = A\r elem \"c\u{2028}\"\relem \"d\"".as_bytes(),
    );
    let labels: Vec<_> = (r.nodes.iter())
        .map(|n| (n.label.as_str(), n.source_location.as_str()))
        .collect();
    let want = [
        ("a.dmf", "L1"),
        ("window \"w\"", "L1"),
        ("elem \"a [b\"", "L2"),
        ("elem \"d\"", "L6"),
    ];
    assert_eq!(labels, want);
    let r = file_from_bytes(
        "a.dmm",
        b"\"a\" = (/a)\r\"b\" = (/b)\r(1,1,1) = {\"\r\"c\" = (/c)\r",
    );
    let uses: Vec<_> = r.edges.iter().map(|e| e.target.as_str()).collect();
    assert_eq!(uses, ["a", "b"]);
}

#[test]
fn dm_endless_gaps_are_not_parsed() {
    for gap in ["\t// c\n", "\t/* c\n*/\n\n", "\\\n"] {
        let src = |n: usize| format!("/proc/a()\n\tx = 1\n{}\ty = 2\n", gap.repeat(n));
        let r = file_from_bytes("a.dm", src(100_000).as_bytes());
        assert!(r.over_budget && r.nodes.len() == 1, "{gap:?}");
        let r = file_from_bytes("a.dm", src(300).as_bytes());
        assert!(!r.over_budget && r.nodes.len() == 2, "{gap:?}");
    }
}
