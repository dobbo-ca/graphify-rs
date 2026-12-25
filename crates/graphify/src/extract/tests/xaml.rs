//! Upstream 0.9.126 `extract_xaml` (D-192): the expected nodes and edges are what upstream gives
//! for the same files (`tests/fixtures/sample.xaml`, `bindings.xaml`, `xaml_viewmodel`).

use crate::extract::Result;
use crate::extract::tests::util::extract_bytes;
use crate::extract::xaml::{Scan, extract_xaml_in};
use crate::testutil::TempDir;

fn run(rel: &str, text: &str) -> Result {
    extract_bytes(rel, text.as_bytes())
}

fn label(res: &Result, id: &str) -> String {
    res.nodes
        .iter()
        .find(|n| n.id == id)
        .map_or(id.to_string(), |n| n.label.to_string())
}

/// `source label, relation, target label, location, confidence`.
fn edges(res: &Result) -> Vec<String> {
    res.edges
        .iter()
        .map(|e| {
            format!(
                "{} {} {} {} {}",
                label(res, &e.source),
                e.relation,
                label(res, &e.target),
                e.source_location,
                e.confidence
            )
        })
        .collect()
}

fn has(res: &Result, edge: &str) -> bool {
    edges(res).iter().any(|e| e == edge)
}

fn kind(res: &Result, l: &str) -> (String, String, String) {
    let n = res
        .nodes
        .iter()
        .find(|n| n.label == l)
        .unwrap_or_else(|| panic!("node {l}"));
    (
        n.file_type.to_string(),
        n.source_file.to_string(),
        n.source_location.to_string(),
    )
}

#[test]
fn xaml_is_supported() {
    assert!(crate::detect::SUPPORTED_EXTENSIONS.contains(&".xaml"));
}

const BINDINGS: &str = r#"<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
    <Window.Resources>
        <Binding x:Key="TaxBinding" Path="Invoice.Tax" Converter="{StaticResource TaxConverter}" />
    </Window.Resources>
    <StackPanel x:Name="RootPanel">
        <TextBlock x:Name="UserText" Text="{Binding User.Name}" />
        <TextBlock x:Name="TotalText" Text="{Binding Path=Order.Total, Converter={StaticResource MoneyConverter}}" />
        <Button x:Name="SaveButton" Command="{Binding SaveCommand}" />
        <TextBlock x:Name="ModeText" Text="{Binding Mode=TwoWay}" />
    </StackPanel>
</Window>
"#;

#[test]
fn bindings_converters_names_and_types() {
    let res = run("t/bindings.xaml", BINDINGS);
    assert_eq!(
        kind(&res, "bindings.xaml"),
        ("code".into(), "t/bindings.xaml".into(), "L1".into())
    );
    assert_eq!(kind(&res, "Window").2, "L1");
    assert_eq!(kind(&res, "RootPanel").2, "L6");
    assert_eq!(
        kind(&res, "StackPanel"),
        ("concept".into(), "t/bindings.xaml".into(), "L6".into())
    );
    assert_eq!(
        kind(&res, "User.Name"),
        ("concept".into(), "t/bindings.xaml".into(), "L7".into())
    );
    for e in [
        "bindings.xaml contains Window L1 EXTRACTED",
        "Window contains RootPanel L6 EXTRACTED",
        "RootPanel references StackPanel L6 EXTRACTED",
        "UserText references User.Name L7 EXTRACTED",
        "TotalText references Order.Total L8 EXTRACTED",
        "TotalText references MoneyConverter L8 EXTRACTED",
        "SaveButton references SaveCommand L9 EXTRACTED",
        "ModeText references TextBlock L10 EXTRACTED",
        // The `Binding` element's own `Path` and `Converter`.
        "Window references Invoice.Tax L4 EXTRACTED",
        "Window references TaxConverter L4 EXTRACTED",
    ] {
        assert!(has(&res, e), "{e}: {:?}", edges(&res));
    }
    // `{Binding Mode=TwoWay}` names no path.
    assert!(
        !res.nodes
            .iter()
            .any(|n| n.label == "TwoWay" || n.label == "Mode=TwoWay")
    );
}

#[test]
fn a_binding_concept_node_belongs_to_its_file() {
    let a = run(
        "a/x.xaml",
        "<Page><Button Name=\"b\" Command=\"{Binding Go}\"/></Page>",
    );
    let b = run(
        "b/y.xaml",
        "<Page><Button Name=\"b\" Command=\"{Binding Go}\"/></Page>",
    );
    let ids = |r: &Result| -> Vec<String> { r.nodes.iter().map(|n| n.id.to_string()).collect() };
    assert!(ids(&a).iter().all(|i| !ids(&b).contains(i)));
}

#[test]
fn x_class_without_a_code_behind_is_a_node_of_the_xaml() {
    let res = run(
        "v/sample.xaml",
        r#"<Window x:Class="GraphifyDemo.MainWindow" xmlns:x="x" Title="Save" Click="Go"/>"#,
    );
    assert_eq!(
        kind(&res, "MainWindow"),
        ("code".into(), "v/sample.xaml".into(), "L1".into())
    );
    assert!(has(&res, "Window references MainWindow L1 EXTRACTED"));
    // A `Click` value alone wires nothing without a code-behind to name the handler.
    assert_eq!(res.nodes.len(), 3);
}

#[test]
fn xaml_that_does_not_parse_gives_no_nodes() {
    // An unbound prefix is an ElementTree error, and so is a second root.
    for text in [
        "<Page x:Name=\"a\"/>",
        "<Page/><Page/>",
        "<Page>",
        "<!DOCTYPE a><Page/>",
    ] {
        let res = run("a.xaml", text);
        assert!(res.nodes.is_empty() && res.edges.is_empty(), "{text}");
    }
}

fn project(files: &[(&str, &str)]) -> (TempDir, Scan) {
    let dir = TempDir::new();
    for (rel, text) in files {
        dir.write(rel, text.as_bytes());
    }
    let rels: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    let scan = Scan::new(dir.path(), &rels);
    (dir, scan)
}

#[test]
fn code_behind_class_and_event_handlers() {
    crate::extract::kinds::register_kinds();
    let xaml = r#"<Window x:Class="GraphifyDemo.MainWindow" xmlns="p" xmlns:x="x" Loaded="Window_Loaded">
    <StackPanel x:Name="RootPanel">
        <Button x:Name="SaveButton" Content="Save" Click="Save_Click" Tag="Helper" />
        <Button x:Name="Other" Click="Helper" />
    </StackPanel>
</Window>"#;
    let cs = "using System.Windows;\n\nnamespace GraphifyDemo\n{\n    public partial class MainWindow : Window\n    {\n        private void Window_Loaded(object sender, RoutedEventArgs e)\n        {\n        }\n\n        private void Save_Click(object sender, RoutedEventArgs e)\n        {\n        }\n\n        private void Helper(int x)\n        {\n        }\n    }\n}\n";
    let (_dir, scan) = project(&[("App/Main.xaml", xaml), ("App/Main.xaml.cs", cs)]);
    let res = extract_xaml_in(Some(&scan), "App/Main.xaml", xaml.as_bytes()).expect("xaml");
    for e in [
        "Window references MainWindow L1 EXTRACTED",
        "Window references MainWindow.Window_Loaded() L1 EXTRACTED",
        "SaveButton references MainWindow.Save_Click() L3 EXTRACTED",
        "MainWindow method MainWindow.Save_Click() L11 EXTRACTED",
    ] {
        assert!(has(&res, e), "{e}: {:?}", edges(&res));
    }
    // The class is the code-behind's, not a stub of the XAML; `Helper` has no handler signature.
    assert_eq!(kind(&res, "MainWindow").1, "App/Main.xaml.cs");
    assert!(!edges(&res).iter().any(|e| e.contains("Helper")));
}

#[test]
fn view_model_and_community_toolkit_members() {
    crate::extract::kinds::register_kinds();
    let xaml = r#"<UserControl x:Class="Demo.Views.ToolkitView" xmlns="p" xmlns:x="x">
    <StackPanel>
        <TextBox Text="{Binding UserName}" />
        <TextBox Text="{Binding Email}" />
        <Button Command="{Binding SaveCommand}" />
        <Button Command="{Binding RefreshCommand}" />
    </StackPanel>
</UserControl>"#;
    let vm = "using CommunityToolkit.Mvvm.ComponentModel;\n\nnamespace Demo.ViewModels;\n\npublic partial class ToolkitViewModel : ObservableObject\n{\n    [ObservableProperty]\n    private string userName = \"\";\n\n    [ObservableProperty] private string email = \"\";\n\n    // ObservableProperty\n    private string ignoredName = \"\";\n\n    [RelayCommand]\n    private async Task SaveAsync()\n    {\n    }\n\n    [RelayCommand] private void Refresh()\n    {\n    }\n}\n";
    let (_dir, scan) = project(&[
        ("App.csproj", "<Project/>"),
        ("Views/ToolkitView.xaml", xaml),
        ("ViewModels/ToolkitViewModel.cs", vm),
    ]);
    let res =
        extract_xaml_in(Some(&scan), "Views/ToolkitView.xaml", xaml.as_bytes()).expect("xaml");
    let all = edges(&res);
    for e in [
        // Inferred from `ToolkitView`; the edge is INFERRED, line 1.
        "UserControl references ToolkitViewModel L1 INFERRED",
        "ToolkitViewModel defines UserName L7 INFERRED",
        "ToolkitViewModel defines Email L10 INFERRED",
        "ToolkitViewModel defines SaveCommand L15 INFERRED",
        "ToolkitViewModel defines RefreshCommand L20 INFERRED",
        "UserControl references UserName L3 INFERRED",
        "UserControl references Email L4 INFERRED",
        "UserControl references SaveCommand L5 INFERRED",
        "UserControl references RefreshCommand L6 INFERRED",
        // The binding's own concept node stays.
        "UserControl references SaveCommand L5 EXTRACTED",
    ] {
        assert!(all.contains(&e.to_string()), "{e}: {all:?}");
    }
    assert_eq!(kind(&res, "UserName").1, "ViewModels/ToolkitViewModel.cs");
    assert!(
        !all.iter()
            .any(|e| e.contains("ignoredName") || e.contains("IgnoredName"))
    );
}

#[test]
fn explicit_data_context_names_the_view_model() {
    crate::extract::kinds::register_kinds();
    let xaml = r#"<Window xmlns="p" xmlns:x="x" xmlns:d="d"
    d:DataContext="{d:DesignInstance Type=vm:MainViewModel, IsDesignTimeCreatable=True}" />"#;
    let (_dir, scan) = project(&[
        ("App.csproj", "<Project/>"),
        ("Main.xaml", xaml),
        ("MainViewModel.cs", "public class MainViewModel {}\n"),
    ]);
    let res = extract_xaml_in(Some(&scan), "Main.xaml", xaml.as_bytes()).expect("xaml");
    assert!(
        has(&res, "Window references MainViewModel L2 EXTRACTED"),
        "{:?}",
        edges(&res)
    );
    // Two classes of the name leave the choice open: no edge.
    let (_dir, scan) = project(&[
        ("App.csproj", "<Project/>"),
        ("Main.xaml", xaml),
        ("MainViewModel.cs", "public class MainViewModel {}\n"),
        ("Other/MainViewModel.cs", "public class MainViewModel {}\n"),
    ]);
    let res = extract_xaml_in(Some(&scan), "Main.xaml", xaml.as_bytes()).expect("xaml");
    assert!(!edges(&res).iter().any(|e| e.contains("MainViewModel")));
}

#[test]
fn attribute_whitespace_is_normalized() {
    let res = run(
        "a.xaml",
        "<Window xmlns=\"p\" xmlns:x=\"x\">\n<TextBox x:Name=\"EmailBox\" Text=\"{Binding\n   Email, Converter={StaticResource Conv}}\" />\n<ListBox x:Name=\"List1\" ItemsSource=\"{Binding\tSelected}\" />\n</Window>",
    );
    for e in [
        "EmailBox references Email L1 EXTRACTED",
        "List1 references Selected L1 EXTRACTED",
    ] {
        assert!(has(&res, e), "{e}: {:?}", edges(&res));
    }
}

#[test]
fn deps_digest_follows_the_project_cs_files() {
    let a = [
        ("App/A.csproj", "<Project/>"),
        ("App/V.xaml", "<A/>"),
        ("App/V.xaml.cs", "x"),
    ];
    let b = [
        ("App/A.csproj", "<Project/>"),
        ("App/V.xaml", "<A/>"),
        ("App/V.xaml.cs", "y"),
    ];
    let (_d1, s1) = project(&a);
    let (_d2, s2) = project(&b);
    let (d1, d2) = (
        crate::extract::xaml::deps_digest_in(&s1, "App/V.xaml"),
        crate::extract::xaml::deps_digest_in(&s2, "App/V.xaml"),
    );
    assert!(!d1.is_empty() && d1 != d2);
    assert_eq!(
        crate::extract::xaml::deps_digest_in(&s1, "App/A.csproj"),
        ""
    );
}

#[test]
fn unicode_handler_names() {
    crate::extract::kinds::register_kinds();
    let xaml = "<Window x:Class=\"D.V\" xmlns=\"p\" xmlns:x=\"x\" Loaded=\"Clické_Handler\"/>";
    let cs = "namespace D\n{\n    public partial class V\n    {\n        void Clické_Handler(object sender, RoutedEventArgs e)\n        {\n        }\n    }\n}\n";
    let (_d, scan) = project(&[("A/V.xaml", xaml), ("A/V.xaml.cs", cs)]);
    let res = extract_xaml_in(Some(&scan), "A/V.xaml", xaml.as_bytes()).expect("xaml");
    assert!(
        has(&res, "Window references V.Clické_Handler() L1 EXTRACTED"),
        "{:?}",
        edges(&res)
    );
}
