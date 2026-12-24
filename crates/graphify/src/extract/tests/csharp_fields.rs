//! D-391 (#560): a C# field, `const` or event is a node `Type.name` with `defines` from its type.

use crate::extract::xaml::{Scan, extract_xaml_in};
use crate::extract::{file_from_bytes, resolve};
use crate::testutil::TempDir;

const SRC: &str = "class Holder {
  const int Max = 3, Min = 1;
  int size, _size; public int Size { get; set; }
  event System.Action A, B;
  event System.Action E { add { } remove { } }
  class Inner { int depth; }
}
";

#[test]
fn fields_consts_and_events_are_nodes() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("h.cs", SRC.as_bytes());
    let defs: Vec<String> = r.defs.iter().map(|d| d.id.clone()).collect();
    let g = resolve(&[r], &["h.cs".to_string()], 1);
    let id = |label: &str| {
        let n = g.nodes.iter().find(|n| n.label == label);
        n.map_or("", |n| n.id.as_str()).to_string()
    };
    assert_eq!(id("Size"), "h_cs_holder_size");
    assert_eq!(id("Holder.size"), "h_cs_holder_size_field");
    assert_eq!(id("Holder._size"), "h_cs_holder_size_field_2");
    assert_eq!(id("Holder.Max"), "h_cs_holder_max");
    assert_eq!(id("Holder.A"), "h_cs_holder_a");
    for label in ["Holder.Min", "Holder.B", "Holder.E", "Inner.depth"] {
        assert_ne!(id(label), "", "{label}");
    }
    let kind = |label: &str| {
        let n = g.nodes.iter().find(|n| n.label == label);
        n.and_then(|n| n.attributes.get("member_value"))
            .map_or("", String::as_str)
    };
    assert_eq!(kind("Holder.Max"), "const");
    assert_eq!(kind("Holder.size"), "field");
    assert_eq!(kind("Holder.A"), "event");
    assert_eq!(kind("Holder.E"), "event");
    for n in g
        .nodes
        .iter()
        .filter(|n| n.attributes.contains_key("member_value"))
    {
        assert!(!defs.contains(&n.id), "{}", n.label);
        assert!(
            g.edges
                .iter()
                .any(|e| e.relation.as_str() == "defines" && e.target == n.id),
            "{}",
            n.label
        );
    }
}

/// XAML gives the property of `[ObservableProperty] string _name` the id the field would take: the
/// field takes a salted one, and XAML's node and `defines` edge stay.
#[test]
fn field_leaves_the_xaml_property_its_id() {
    crate::extract::kinds::register_kinds();
    let xaml = r#"<Window xmlns="p" xmlns:x="x" xmlns:d="d"
    d:DataContext="{d:DesignInstance Type=vm:MainViewModel}" />"#;
    let cs = "public partial class MainViewModel { [ObservableProperty] private string _name; }\n";
    let dir = TempDir::new();
    dir.write("Main.xaml", xaml.as_bytes());
    dir.write("MainViewModel.cs", cs.as_bytes());
    let files = ["Main.xaml", "MainViewModel.cs"].map(String::from);
    let scan = Scan::new(dir.path(), &files);
    let rs = [
        extract_xaml_in(Some(&scan), "Main.xaml", xaml.as_bytes()).expect("xaml"),
        file_from_bytes("MainViewModel.cs", cs.as_bytes()),
    ];
    let g = resolve(&rs, &files, 1);
    for label in ["Name", "MainViewModel._name"] {
        let n = g.nodes.iter().find(|n| n.label == label);
        let n = n.unwrap_or_else(|| panic!("no node {label}"));
        assert!(
            g.edges
                .iter()
                .any(|e| e.relation.as_str() == "defines" && e.target == n.id),
            "{label}"
        );
    }
}

/// `Buffer.Handle` of `Gl/Native.cs` has the id of the stub `Buffer_Handle` of `Gl_Native.cs`: the
/// field takes a salted one, in either file order, and the stub keeps its edges.
#[test]
fn field_leaves_the_stub_of_another_file_its_id() {
    crate::extract::kinds::register_kinds();
    let mut srcs = [
        ("Gl/Native.cs", "class Buffer { int Handle; }"),
        (
            "Gl_Native.cs",
            "class Wrapper { Buffer_Handle h; void Run(Buffer_Handle x) { } }
class Sub : Buffer_Handle { }",
        ),
    ];
    for _ in 0..2 {
        let rs = srcs.map(|(f, s)| file_from_bytes(f, s.as_bytes()));
        let g = resolve(&rs, &srcs.map(|(f, _)| f.to_string()), 1);
        let into = |label: &str| {
            let n = g.nodes.iter().find(|n| n.label == label);
            let n = n.unwrap_or_else(|| panic!("no node {label}"));
            let edges = g.edges.iter().filter(|e| e.target == n.id);
            let mut rels: Vec<String> = edges.map(|e| e.relation.as_str().to_string()).collect();
            rels.sort();
            (n.id.clone(), rels.join(" "))
        };
        let (stub, rels) = into("Buffer_Handle");
        assert_eq!(stub, "gl_native_cs_buffer_handle");
        assert_eq!(rels, "inherits references references");
        assert_eq!(into("Buffer.Handle").1, "defines");
        srcs.reverse();
    }
}
