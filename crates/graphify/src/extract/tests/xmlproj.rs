//! Upstream 0.9.126 `.sln`, `.slnx`, `.csproj` and `.lpk` extraction (D-192). The expected nodes
//! and edges are what upstream's `extract_sln`, `extract_slnx`, `extract_csproj` and
//! `extract_lazarus_package` give for the same text.

use crate::extract::Result;
use crate::extract::tests::util::extract_bytes;

fn run(rel: &str, text: &str) -> Result {
    extract_bytes(rel, text.as_bytes())
}

/// `(label, file_type, source_file, source_location)` of every node.
fn nodes(res: &Result) -> Vec<(String, String, String, String)> {
    res.nodes
        .iter()
        .map(|n| {
            (
                n.label.to_string(),
                n.file_type.to_string(),
                n.source_file.to_string(),
                n.source_location.to_string(),
            )
        })
        .collect()
}

/// `(source label, relation, target label)` of every edge.
fn edges(res: &Result) -> Vec<(String, String, String)> {
    let label = |id: &str| {
        res.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id, |n| n.label.as_str())
            .to_string()
    };
    res.edges
        .iter()
        .map(|e| (label(&e.source), e.relation.to_string(), label(&e.target)))
        .collect()
}

fn node(res: &Result, label: &str) -> (String, String, String) {
    let n = res
        .nodes
        .iter()
        .find(|n| n.label == label)
        .unwrap_or_else(|| panic!("node {label}: {:?}", nodes(res)));
    (
        n.file_type.to_string(),
        n.source_file.to_string(),
        n.source_location.to_string(),
    )
}

fn has_edge(res: &Result, s: &str, r: &str, t: &str) -> bool {
    edges(res).contains(&(s.to_string(), r.to_string(), t.to_string()))
}

#[test]
fn project_files_are_supported() {
    for ext in [".sln", ".slnx", ".csproj", ".fsproj", ".vbproj", ".lpk"] {
        assert!(crate::detect::SUPPORTED_EXTENSIONS.contains(&ext), "{ext}");
    }
}

const CSPROJ: &str = r#"<Project Sdk="Microsoft.NET.Sdk.Web">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="MediatR" Version="12.2.0" />
    <PackageReference Include="Plain" />
    <PackageReference Include="MediatR" Version="12.2.0" />
  </ItemGroup>
  <ItemGroup>
    <ProjectReference Include="..\Domain\Domain.csproj" />
    <ProjectReference Include="Lib\Lib.csproj" />
  </ItemGroup>
</Project>
"#;

#[test]
fn csproj_frameworks_packages_references_and_sdk() {
    let res = run("src/App/App.csproj", CSPROJ);
    assert_eq!(
        node(&res, "App.csproj"),
        ("code".into(), "src/App/App.csproj".into(), String::new())
    );
    assert_eq!(node(&res, "net8.0").0, "concept");
    assert_eq!(node(&res, "Microsoft.NET.Sdk.Web").0, "concept");
    assert_eq!(node(&res, "MediatR (12.2.0)").1, "src/App/App.csproj");
    node(&res, "Plain");
    // The project nodes are the target files'.
    assert_eq!(node(&res, "Domain.csproj").1, "src/Domain/Domain.csproj");
    assert_eq!(node(&res, "Lib.csproj").1, "src/App/Lib/Lib.csproj");
    for (r, t) in [
        ("references", "net8.0"),
        ("references", "Microsoft.NET.Sdk.Web"),
        ("imports", "MediatR (12.2.0)"),
        ("imports", "Plain"),
        ("imports", "Domain.csproj"),
        ("imports", "Lib.csproj"),
    ] {
        assert!(has_edge(&res, "App.csproj", r, t), "{r} {t}");
    }
    // A package listed twice is one node and two edges; a framework is one of each.
    let n = |t: &str| edges(&res).iter().filter(|e| e.2 == t).count();
    assert_eq!((n("MediatR (12.2.0)"), n("net8.0")), (2, 1));
}

#[test]
fn csproj_target_frameworks_and_namespace() {
    let res = run(
        "a/B.fsproj",
        r#"<Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <PropertyGroup><TargetFrameworks>net6.0; net7.0 ;;</TargetFrameworks></PropertyGroup>
  <ItemGroup><PackageReference include="low" version="1"/></ItemGroup>
</Project>"#,
    );
    node(&res, "net6.0");
    node(&res, "net7.0");
    node(&res, "low (1)");
    assert_eq!(res.nodes.len(), 4);
}

#[test]
fn csproj_outside_the_scan_root_keeps_a_walk_up_path() {
    let res = run(
        "a/B.csproj",
        r#"<Project><ItemGroup>
<ProjectReference Include="..\..\x\C.csproj"/>
<ProjectReference Include="..\..\..\..\..\far\D.csproj"/>
</ItemGroup></Project>"#,
    );
    assert_eq!(node(&res, "C.csproj").1, "../x/C.csproj");
    // Past three levels only the name stays.
    assert_eq!(node(&res, "D.csproj").1, "D.csproj");
}

#[test]
fn project_xml_that_does_not_parse_gives_no_nodes() {
    for text in [
        "<Project><unclosed></Project>",
        "<!DOCTYPE x [<!ENTITY a \"b\">]><Project/>",
        "<Project/><Project/>",
        "<p:Project/>",
    ] {
        let res = run("a.csproj", text);
        assert!(res.nodes.is_empty() && res.edges.is_empty(), "{text}");
    }
}

#[test]
fn slnx_projects_and_build_dependencies() {
    let res = run(
        "Sol.slnx",
        r#"<Solution>
  <Folder Name="/src/">
    <Project Path="src\Web\Web.csproj"><BuildDependency Project="src/Domain/Domain.csproj"/><BuildDependency Project="none.csproj"/></Project>
  </Folder>
  <Project Path="src/Domain/Domain.csproj"/>
  <Project Path="noext"/>
  <Project/>
</Solution>"#,
    );
    // The label is `Path(path).stem` of the path as written: a backslash name keeps it.
    assert_eq!(node(&res, "src\\Web\\Web").1, "src/Web/Web.csproj");
    assert_eq!(node(&res, "Domain").1, "src/Domain/Domain.csproj");
    assert_eq!(node(&res, "noext").1, "noext");
    assert!(has_edge(&res, "Sol.slnx", "contains", "Domain"));
    assert!(has_edge(&res, "src\\Web\\Web", "imports", "Domain"));
    assert_eq!(
        res.edges
            .iter()
            .filter(|e| e.relation.to_string() == "imports")
            .count(),
        1
    );
}

const SLN: &str = "Microsoft Visual Studio Solution File, Format Version 12.00\r\n\
Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"Web\", \"src\\Web\\Web.csproj\", \"{A1}\"\r\n\
\tProjectSection(ProjectDependencies) = postProject\r\n\
\t\t{B2} = {B2}\r\n\
\tEndProjectSection\r\n\
EndProject\r\n\
Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"Domain\", \"src\\Domain\\Domain.csproj\", \"{b2}\"\r\n\
EndProject\r\n\
Project(\"{2150E333-8FDC-42A3-9474-1A3956D46DE8}\") = \"Solution Items\", \"Solution Items\", \"{C3}\"\r\n\
EndProject\r\n";

#[test]
fn sln_projects_folders_and_dependencies() {
    let res = run("Sol.sln", SLN);
    assert_eq!(node(&res, "Web").1, "src/Web/Web.csproj");
    assert_eq!(node(&res, "Domain").1, "src/Domain/Domain.csproj");
    // A solution folder is its own name, not a path.
    assert_eq!(node(&res, "Solution Items").1, "Solution Items");
    for p in ["Web", "Domain", "Solution Items"] {
        assert!(has_edge(&res, "Sol.sln", "contains", p), "{p}");
    }
    assert!(has_edge(&res, "Web", "imports", "Domain"));
}

#[test]
fn sln_project_of_its_own_stem_replaces_the_file_node() {
    // Upstream gives `curl.sln` and the unscanned `curl.vcxproj` next to it one id.
    let res = run(
        "VC10/src/curl.sln",
        "Project(\"{X}\") = \"curl\", \"curl.vcxproj\", \"{A}\"\nEndProject\n",
    );
    assert_eq!(res.nodes.len(), 1);
    assert_eq!(node(&res, "curl").1, "VC10/src/curl.vcxproj");
    assert!(has_edge(&res, "curl", "contains", "curl"));
    // A scanned project type keeps both nodes.
    let res = run(
        "a/App.sln",
        "Project(\"{X}\") = \"App\", \"App.csproj\", \"{A}\"\nEndProject\n",
    );
    assert_eq!(res.nodes.len(), 2);
}

const LPK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<CONFIG>
  <Package Version="5">
    <Name Value="SamplePackage"/>
    <Files Count="2">
      <Item1><Filename Value="sample.pas"/><UnitName Value="sample"/></Item1>
      <Item2><UnitName Value=""/></Item2>
    </Files>
    <RequiredPkgs Count="2">
      <Item1><PackageName Value="FCL"/></Item1>
      <Item2><PackageName Value="LCL"/></Item2>
    </RequiredPkgs>
  </Package>
</CONFIG>"#;

#[test]
fn lpk_package_dependencies_and_units() {
    let res = run("pkg/sample.lpk", LPK);
    for l in ["sample.lpk", "SamplePackage", "FCL", "LCL", "sample"] {
        assert_eq!(
            node(&res, l),
            ("code".into(), "pkg/sample.lpk".into(), "L1".into()),
            "{l}"
        );
    }
    assert_eq!(res.nodes.len(), 5);
    assert!(has_edge(&res, "sample.lpk", "contains", "SamplePackage"));
    assert!(has_edge(&res, "SamplePackage", "imports", "FCL"));
    assert!(has_edge(&res, "SamplePackage", "imports", "LCL"));
    assert!(has_edge(&res, "SamplePackage", "contains", "sample"));
}

#[test]
fn lpk_without_a_name_is_named_by_its_file() {
    let res = run(
        "x/Thing.lpk",
        "<CONFIG><Package><Files><I><UnitName Value=\"u\"/></I></Files></Package></CONFIG>",
    );
    node(&res, "Thing");
    node(&res, "u");
}

#[test]
fn csproj_version_whitespace_is_normalized() {
    let res = run(
        "a/B.csproj",
        "<Project><ItemGroup><PackageReference Include=\"Name\" Version=\"1\n2\"/></ItemGroup></Project>",
    );
    node(&res, "Name (1 2)");
}

/// Each `Project` read all those inside it, and each level copied the list of the one below.
#[test]
fn slnx_of_nested_projects_is_linear() {
    let n = 16_000;
    let open: String = (0..n)
        .map(|i| format!("<Project Path=\"a{i}\"><BuildDependency Project=\"a0\"/>"))
        .collect();
    let src = format!("<Solution>{open}{}</Solution>", "</Project>".repeat(n));
    let start = std::time::Instant::now();
    let res = crate::testutil::on_worker_stack(move || run("S.slnx", &src));
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    let imports = res
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports");
    assert_eq!((res.nodes.len(), imports.count()), (n + 1, n - 1));
}

/// A dependency in a project that names no file is the one of the project around it.
#[test]
fn slnx_dependency_of_the_nearest_project() {
    let res = run(
        "S.slnx",
        "<Solution><Project Path=\"a\"><Project><BuildDependency Project=\"b\"/></Project>\
         <Project Path=\"b\"><BuildDependency Project=\"c\"/></Project></Project>\
         <Project Path=\"c\"/></Solution>",
    );
    assert!(has_edge(&res, "a", "imports", "b"));
    assert!(has_edge(&res, "b", "imports", "c"));
    assert!(!has_edge(&res, "a", "imports", "c"));
}

/// Every element had its own copy of the URI.
#[test]
fn xml_elements_share_their_namespace() {
    let src =
        "<p:a xmlns=\"u\" xmlns:p=\"u\"><b p:k=\"1\" k=\"2\"/><c xmlns=\"v\"><b/></c><b/></p:a>";
    let tree = crate::extract::xmlproj::parse_xml(src.as_bytes()).unwrap();
    let all: Vec<_> = tree.iter().collect();
    let spaces: String = all.iter().map(|e| &*e.space).collect();
    assert_eq!(spaces, "uuvvu");
    assert_eq!(all[1].space.as_ptr(), all[0].space.as_ptr());
    assert_eq!(all[4].space.as_ptr(), all[0].space.as_ptr());
    let attrs = &all[1].attrs;
    assert_eq!(attrs[0].0.as_ptr(), all[0].space.as_ptr());
    assert!(attrs[1].0.is_empty());
    for bad in [
        "<p:a/>",
        "<a p:k=\"1\"/>",
        "<a><p:b xmlns:p=\"u\"/><p:b/></a>",
        "<a>",
        "<a></b>",
        "<p:a xmlns:p=\"u\" xmlns:q=\"u\"></q:a>",
        "</a>",
        "<a/><b/>",
        "",
    ] {
        assert!(
            crate::extract::xmlproj::parse_xml(bad.as_bytes()).is_none(),
            "{bad}"
        );
    }
}
