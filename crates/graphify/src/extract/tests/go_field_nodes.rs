//! Go struct fields are nodes with a `defines` edge from the struct (graphify-rs-a9n.25;
//! like the C++ members of graphify-rs-a9n.16, upstream `engine.py:11716, 11730-11731`).

use crate::extract::file_from_bytes;

#[test]
fn named_fields_are_nodes_the_struct_defines() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(
        "p/o.go",
        b"package p\nimport \"io\"\ntype Options struct {\n\tio.Reader\n\tRemoveArchive bool\n\tWorkers, Retries int\n\tcb func()\n}\n",
    );
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let defines: Vec<(String, String)> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "defines")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    let want = [
        "Options.RemoveArchive",
        "Options.Workers",
        "Options.Retries",
        "Options.cb",
    ];
    for w in want {
        assert!(
            defines.contains(&("Options".to_string(), w.to_string())),
            "{w}: {defines:?}"
        );
    }
    // The embedded io.Reader names no field.
    assert_eq!(defines.len(), want.len(), "{defines:?}");
}

fn labels(src: &str) -> Vec<(String, String)> {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("p/u.go", src.as_bytes());
    r.nodes
        .iter()
        .map(|n| (n.id.to_string(), n.label.to_string()))
        .collect()
}

#[test]
fn a_field_steps_aside_for_the_method_of_the_same_name() {
    // `make_id` casefolds: the field `name` and the method `Name()` share an id.
    let n = labels(
        "package p\ntype User struct {\n\tname string\n\tID int\n}\nfunc (u *User) Name() string { return u.name }\nfunc (u User) Id() int { return u.ID }\nfunc (u *User) Hello() string { return u.Name() }\n",
    );
    let has = |l: &str| n.iter().any(|(_, x)| x == l);
    assert!(has("User.Name()") && has("User.Id()"), "{n:?}");
    assert!(has("User.name") && has("User.ID"), "{n:?}");
    // distinct ids
    let mut ids: Vec<&String> = n.iter().map(|(i, _)| i).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n.len(), "{n:?}");
}

#[test]
fn a_field_steps_aside_for_a_type_of_the_joined_name() {
    // protobuf naming: `Request_Kind` is a type, `Request.Kind` a field.
    let n = labels(
        "package p\ntype Request_Kind int32\ntype Request struct {\n\tKind Request_Kind\n}\n",
    );
    let has = |l: &str| n.iter().any(|(_, x)| x == l);
    assert!(has("Request_Kind") && has("Request.Kind"), "{n:?}");
}

#[test]
fn a_field_never_adds_a_defines_edge_to_the_node_of_another_declaration() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(
        "p/u.go",
        b"package p\ntype Request_Kind int32\ntype Request struct {\n\tKind Request_Kind\n}\n",
    );
    let kind = r.nodes.iter().find(|n| n.label == "Request_Kind").unwrap();
    assert!(
        !r.edges
            .iter()
            .any(|e| e.relation.as_str() == "defines" && e.target == kind.id),
        "{:?}",
        r.edges
    );
}

#[test]
fn a_function_that_owns_the_struct_id_gets_no_field_edges() {
    crate::extract::kinds::register_kinds();
    // `user()` and `type User` casefold to one id. Since graphify-rs-0gc.1 (D-040) the type is
    // salted, so it is its own node and owns its fields; the function still defines none.
    let r = file_from_bytes(
        "u/u.go",
        b"package u\nfunc user() string { return \"x\" }\ntype User struct{ Name string }\nfunc call() { _ = user() }\n",
    );
    let user = r.nodes.iter().find(|n| n.label == "user()").unwrap();
    let ty = r.nodes.iter().find(|n| n.label == "User").unwrap();
    assert_ne!(user.id, ty.id);
    assert!(
        !r.edges
            .iter()
            .any(|e| e.relation.as_str() == "defines" && e.source == user.id),
        "{:?}",
        r.edges
    );
    let field = r.nodes.iter().find(|n| n.label == "User.Name").unwrap();
    assert!(
        r.edges
            .iter()
            .any(|e| e.relation.as_str() == "defines" && e.source == ty.id && e.target == field.id),
        "{:?}",
        r.edges
    );
}
