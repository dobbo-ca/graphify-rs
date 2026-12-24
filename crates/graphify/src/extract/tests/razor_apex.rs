//! D-194: the Razor and Apex extractors. Each expectation is the output of upstream
//! 0.9.126 (`extractors/razor.py`, `apex.py`) on the same text.

use crate::extract::file_from_bytes;

/// The nodes (`N label|file_type|source_file|loc`) and edges (`E source -relation(confidence)->
/// target @loc`) of one extracted file, by label.
fn dump(rel: &str, src: &str) -> Vec<String> {
    let r = file_from_bytes(rel, src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let mut out: Vec<String> = r
        .nodes
        .iter()
        .map(|n| {
            let (l, t, f, s) = (&n.label, &n.file_type, &n.source_file, &n.source_location);
            format!("N {l}|{t}|{f}|{s}")
        })
        .collect();
    out.extend(r.edges.iter().map(|e| {
        let (s, t) = (label(&e.source), label(&e.target));
        let (r, c, l) = (e.relation, e.confidence, e.source_location);
        format!("E {s} -{r}({c})-> {t} @{l}")
    }));
    out
}

const RAZOR: &str = r####"@page "/counter"
@page "/counter/{id}"
@using Microsoft.AspNetCore.Components
@using static System.Math
@using Alias = My.Long.Name;
@inject ILogger<Counter> Logger
@inject Microsoft.Extensions.Foo.IBar bar
@inherits LayoutComponentBase
@implements IDisposable
@model My.Models.Thing<int>
<PageTitle>x</PageTitle>
<Div>no</Div>
<WeatherDisplay Forecast="f" />
<DataGrid
  Items="x">
</DataGrid>
@code {
    private int count;
    public void Inc() { if (x) { y(); } }
    private async Task<List<int>> LoadData(int a)
    {
    }
    protected override void OnInit() {}
}
@functions {
    public static string Helper(int x) { return ""; }
}
"####;

const APEX: &str = r####"@isTest
public with sharing class AccountService extends BaseSvc implements Notifiable, Other {
    @AuraEnabled
    public static List<Account> getAccounts() {
        List<Account> a = [SELECT Id FROM Account WHERE x = 1];
        insert a;
        return a;
    }
    @InvocableMethod(label='x')
    global void run(String s) {
        update a;
        delete a;
    }
    public Database.QueryLocator qm(Map<String, Object> m) {
    }
    public enum Status { A, B }
    public interface Inner extends Foo, Bar {
    }
}
interface Notifiable { }
"####;

const TRIGGER: &str = r####"trigger AccountTrigger on Account (before insert, after update) {
    insert x;
    List<Contact> c = [select Id from Contact];
    public void foo() {}
}
"####;

/// A `.razor` file: directives, routes, components (an HTML tag is none) and `@code` methods.
#[test]
fn test_razor() {
    assert_eq!(
        dump("r/Counter.razor", RAZOR),
        &[
            "N Counter.razor|code|r/Counter.razor|",
            "N route:/counter|concept|r/Counter.razor|L1",
            "N route:/counter/{id}|concept|r/Counter.razor|L2",
            "N Microsoft.AspNetCore.Components|code|r/Counter.razor|L3",
            "N System.Math|code|r/Counter.razor|L4",
            "N My.Long.Name|code|r/Counter.razor|L5",
            "N ILogger|code||",
            "N IBar|code||",
            "N LayoutComponentBase|code|r/Counter.razor|L8",
            "N IDisposable|code|r/Counter.razor|L9",
            "N My.Models.Thing<int>|code|r/Counter.razor|L10",
            "N Counter|code|r/Counter.razor|L6",
            "N PageTitle|code|r/Counter.razor|L11",
            "N WeatherDisplay|code|r/Counter.razor|L13",
            "N DataGrid|code|r/Counter.razor|L14",
            "N Inc|code|r/Counter.razor|L19",
            "N LoadData|code|r/Counter.razor|L20",
            "N OnInit|code|r/Counter.razor|L23",
            "N Helper|code|r/Counter.razor|L26",
            "E Counter.razor -references(EXTRACTED)-> route:/counter @",
            "E Counter.razor -references(EXTRACTED)-> route:/counter/{id} @",
            "E Counter.razor -imports(EXTRACTED)-> Microsoft.AspNetCore.Components @L3",
            "E Counter.razor -imports(EXTRACTED)-> System.Math @L4",
            "E Counter.razor -imports(EXTRACTED)-> My.Long.Name @L5",
            "E Counter.razor -references(EXTRACTED)-> ILogger @L6",
            "E Counter.razor -references(EXTRACTED)-> IBar @L7",
            "E Counter.razor -inherits(EXTRACTED)-> LayoutComponentBase @L8",
            "E Counter.razor -implements(EXTRACTED)-> IDisposable @L9",
            "E Counter.razor -references(EXTRACTED)-> My.Models.Thing<int> @L10",
            "E Counter.razor -calls(EXTRACTED)-> Counter @L6",
            "E Counter.razor -calls(EXTRACTED)-> PageTitle @L11",
            "E Counter.razor -calls(EXTRACTED)-> WeatherDisplay @L13",
            "E Counter.razor -calls(EXTRACTED)-> DataGrid @L14",
            "E Counter.razor -contains(EXTRACTED)-> Inc @",
            "E Counter.razor -contains(EXTRACTED)-> LoadData @",
            "E Counter.razor -contains(EXTRACTED)-> OnInit @",
            "E Counter.razor -contains(EXTRACTED)-> Helper @",
        ]
    );
}

/// A `.cshtml` file takes the same extractor (`@functions` is its `@code`).
#[test]
fn test_cshtml_is_razor() {
    let want = dump("r/Counter.razor", RAZOR);
    let got = dump("r/Counter.cshtml", RAZOR);
    let swap = |v: Vec<String>| -> Vec<String> {
        v.iter()
            .map(|l| l.replace("Counter.cshtml", "Counter.razor"))
            .collect()
    };
    assert_eq!(swap(got), want);
}

/// A `.cls`: types, heritage, methods (`@AuraEnabled` and `@InvocableMethod` also hang off the
/// file), SOQL and DML.
#[test]
fn test_apex_class() {
    assert_eq!(
        dump("r/Account.cls", APEX),
        &[
            "N Account.cls|code|r/Account.cls|L1",
            "N AccountService|code|r/Account.cls|L2",
            "N BaseSvc|code|r/Account.cls|L2",
            "N Notifiable|code|r/Account.cls|L2",
            "N Other|code|r/Account.cls|L2",
            "N .getAccounts()|code|r/Account.cls|L4",
            "N Account|code|r/Account.cls|L5",
            "N insert|code|r/Account.cls|L6",
            "N .run()|code|r/Account.cls|L10",
            "N update|code|r/Account.cls|L11",
            "N delete|code|r/Account.cls|L12",
            "N .qm()|code|r/Account.cls|L14",
            "N Status|code|r/Account.cls|L16",
            "N Inner|code|r/Account.cls|L17",
            "N Foo|code|r/Account.cls|L17",
            "N Bar|code|r/Account.cls|L17",
            "N Notifiable|code|r/Account.cls|L20",
            "E Account.cls -contains(EXTRACTED)-> AccountService @L2",
            "E AccountService -extends(INFERRED)-> BaseSvc @L2",
            "E AccountService -implements(INFERRED)-> Notifiable @L2",
            "E AccountService -implements(INFERRED)-> Other @L2",
            "E AccountService -method(EXTRACTED)-> .getAccounts() @L4",
            "E Account.cls -contains(INFERRED)-> .getAccounts() @L4",
            "E AccountService -uses(INFERRED)-> Account @L5",
            "E AccountService -uses(INFERRED)-> insert @L6",
            "E AccountService -method(EXTRACTED)-> .run() @L10",
            "E Account.cls -contains(INFERRED)-> .run() @L10",
            "E AccountService -uses(INFERRED)-> update @L11",
            "E AccountService -uses(INFERRED)-> delete @L12",
            "E AccountService -method(EXTRACTED)-> .qm() @L14",
            "E AccountService -contains(EXTRACTED)-> Status @L16",
            "E AccountService -contains(EXTRACTED)-> Inner @L17",
            "E Inner -extends(INFERRED)-> Foo @L17",
            "E Inner -extends(INFERRED)-> Bar @L17",
            "E AccountService -contains(EXTRACTED)-> Notifiable @L20",
        ]
    );
}

#[test]
fn test_apex_trigger() {
    assert_eq!(
        dump("r/Trg.trigger", TRIGGER),
        &[
            "N Trg.trigger|code|r/Trg.trigger|L1",
            "N AccountTrigger|code|r/Trg.trigger|L1",
            "N Account|code|r/Trg.trigger|L1",
            "N insert|code|r/Trg.trigger|L2",
            "N Contact|code|r/Trg.trigger|L3",
            "N .foo()|code|r/Trg.trigger|L4",
            "E Trg.trigger -contains(EXTRACTED)-> AccountTrigger @L1",
            "E AccountTrigger -uses(INFERRED)-> Account @L1",
            "E AccountTrigger -uses(INFERRED)-> insert @L2",
            "E AccountTrigger -uses(INFERRED)-> Contact @L3",
            "E AccountTrigger -method(EXTRACTED)-> .foo() @L4",
        ]
    );
}

/// A `.cls` is Apex whatever it holds (upstream has no VB or TeX check): the file node alone.
#[test]
fn test_cls_without_apex() {
    assert_eq!(
        dump("r/Plain.cls", "plain text"),
        &["N Plain.cls|code|r/Plain.cls|L1"]
    );
}

/// The nodes (`N label|source_file`) and edges (`E source relation target @loc`, by label) of a
/// resolved corpus.
fn corpus(srcs: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let scanned: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let mut ext = crate::extract::resolve(&results, &scanned, 1);
    let mut seen = std::collections::HashSet::new();
    ext.nodes.retain(|n| seen.insert(n.id.clone()));
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| format!("{}|{}", n.label, n.source_file))
    };
    let mut out: Vec<String> = ext
        .nodes
        .iter()
        .map(|n| format!("N {}|{}", n.label, n.source_file))
        .collect();
    out.extend(ext.edges.iter().map(|e| {
        let loc = e.source_location;
        format!(
            "E {} {} {} @{loc}",
            label(&e.source),
            e.relation,
            label(&e.target)
        )
    }));
    out
}

fn count(got: &[String], line: &str) -> usize {
    got.iter().filter(|l| *l == line).count()
}

/// An `@inject` type is one node for every file that injects it (upstream: no source file).
#[test]
fn test_razor_inject_shared() {
    let got = corpus(&[
        ("P/A.razor", "@inject IShared a\n"),
        ("P/B.razor", "\n@inject IShared b\n"),
    ]);
    assert_eq!(count(&got, "N IShared|"), 1, "{got:?}");
    assert_eq!(
        count(&got, "E A.razor|P/A.razor references IShared| @L1"),
        1,
        "{got:?}"
    );
    assert_eq!(
        count(&got, "E B.razor|P/B.razor references IShared| @L2"),
        1,
        "{got:?}"
    );
}

/// A name a file injects and names again shares one node (upstream `make_id(name)`), which the
/// first directive makes: an `@inject` stub, or the file's own node. One edge stays per pair,
/// with the relation and line of the last, unless the last is a `references`.
#[test]
fn test_razor_inject_and_same_name_in_one_file() {
    let got = corpus(&[
        ("p/One.razor", "@inject Widget W\n<Widget />\n"),
        ("p/Two.razor", "@inherits Foo\n@inject Foo F\n"),
        ("p/Three.cshtml", "@inject Bar B\n@model Bar\n@using Bar\n"),
    ]);
    assert_eq!(count(&got, "N Widget|"), 1, "{got:?}");
    assert_eq!(count(&got, "N Widget|p/One.razor"), 0, "{got:?}");
    assert!(
        got.contains(&"E One.razor|p/One.razor calls Widget| @L2".to_string()),
        "{got:?}"
    );
    assert_eq!(count(&got, "N Foo|p/Two.razor"), 1, "{got:?}");
    assert_eq!(count(&got, "N Foo|"), 0, "{got:?}");
    assert!(
        got.contains(&"E Two.razor|p/Two.razor inherits Foo|p/Two.razor @L1".to_string()),
        "{got:?}"
    );
    assert_eq!(count(&got, "N Bar|"), 1, "{got:?}");
    assert!(
        got.contains(&"E Three.cshtml|p/Three.cshtml imports Bar| @L3".to_string()),
        "{got:?}"
    );
    assert_eq!(
        got.iter()
            .filter(|l| l.contains("Three.cshtml|p/Three.cshtml "))
            .count(),
        1,
        "{got:?}"
    );
}

/// An `@inject` stub follows to the one type-like node of the corpus with its label, of a Razor
/// or Apex file; not to a `.cs` type, and not when two files hold one.
#[test]
fn test_razor_inject_rewires_to_the_unique_type() {
    let got = corpus(&[
        ("X.razor", "@inherits Foo\n<Bar />\n"),
        ("Y.razor", "@inject Foo F\n@inject Bar B\n"),
        ("Z.razor", "@inject Foo F\n"),
    ]);
    assert_eq!(count(&got, "N Foo|"), 0, "{got:?}");
    assert_eq!(count(&got, "N Bar|"), 0, "{got:?}");
    assert!(
        got.contains(&"E Y.razor|Y.razor references Foo|X.razor @L1".to_string()),
        "{got:?}"
    );
    assert!(
        got.contains(&"E Y.razor|Y.razor references Bar|X.razor @L2".to_string()),
        "{got:?}"
    );
    assert!(
        got.contains(&"E Z.razor|Z.razor references Foo|X.razor @L1".to_string()),
        "{got:?}"
    );

    let apex = corpus(&[
        ("a/Solo.cls", "public interface Solo {}\n"),
        ("a/I.razor", "@inject Solo S\n"),
        ("a/J.razor", "@inject Two T\n"),
        ("a/Two1.cls", "public class Two {}\n"),
        ("a/Two2.cls", "public class Two {}\n"),
    ]);
    assert!(
        apex.contains(&"E I.razor|a/I.razor references Solo|a/Solo.cls @L1".to_string()),
        "{apex:?}"
    );
    assert_eq!(count(&apex, "N Two|"), 1, "{apex:?}");

    let cs = corpus(&[
        ("S/Foo.cs", "public interface IFoo { }\n"),
        ("P/A.razor", "@inject IFoo F\n"),
    ]);
    // #489: a `.cs` type of the global namespace is bound, as upstream's C# resolver does.
    assert!(
        cs.contains(&"E A.razor|P/A.razor references IFoo|S/Foo.cs @L1".to_string()),
        "{cs:?}"
    );
    assert_eq!(count(&cs, "N IFoo|"), 0, "{cs:?}");
}

/// A lone `\r` is a line break (upstream reads the file with universal newlines).
#[test]
fn test_razor_cr_only_lines() {
    let got = dump("P/Cr.razor", "@page \"/x\"\r<Old />\r");
    assert!(
        got.contains(&"N Old|code|P/Cr.razor|L2".to_string()),
        "{got:?}"
    );
}

/// A repeated component keeps the line of its first use as a node and of its last as an edge.
#[test]
fn test_razor_repeated_component_edge_line() {
    let got = dump("P/R.razor", "<Counter />\n\n<Counter />\n");
    assert!(
        got.contains(&"N Counter|code|P/R.razor|L1".to_string()),
        "{got:?}"
    );
    assert!(
        got.contains(&"E R.razor -calls(EXTRACTED)-> Counter @L3".to_string()),
        "{got:?}"
    );
}

/// Python's `\w` is Unicode: a Razor or Apex name with a letter beyond ASCII is a node.
#[test]
fn test_razor_apex_unicode_names() {
    let got = dump("P/L.razor", "@code {\n    public void Mé() { }\n}\n");
    assert!(
        got.contains(&"N Mé|code|P/L.razor|L2".to_string()),
        "{got:?}"
    );
    let apex = dump(
        "P/Ü.cls",
        "public class Ünï {\n    public void Mé() {\n        éinsert x;\n        insert x;\n    }\n}\n",
    );
    assert!(
        apex.contains(&"N Ünï|code|P/Ü.cls|L1".to_string()),
        "{apex:?}"
    );
    assert!(
        apex.contains(&"N .Mé()|code|P/Ü.cls|L2".to_string()),
        "{apex:?}"
    );
    // `éinsert x` (L3) holds no DML: the node of `insert` is made at L4.
    assert!(
        apex.contains(&"N insert|code|P/Ü.cls|L4".to_string()),
        "{apex:?}"
    );
}

/// A `<Name>` tag leaves only its `calls` edge to the stub, and two `@inject` lines of one name
/// share it: each line still binds its own type.
#[test]
fn test_razor_inject_binds_each_line_beside_a_tag() {
    let got = corpus(&[
        ("Data/Svc.cs", "namespace App.Data;\npublic class Svc {}\n"),
        ("Other/Svc.cs", "namespace Other;\npublic class Svc {}\n"),
        ("A.razor", "@using App.Data\n@inject Svc S\n<Svc />\n"),
        (
            "B.razor",
            "@using App.Data\n@inject Other.Svc A\n@inject Svc B\n",
        ),
    ]);
    for want in [
        "E A.razor|A.razor references Svc|Data/Svc.cs @L2",
        "E B.razor|B.razor references Svc|Other/Svc.cs @L2",
        "E B.razor|B.razor references Svc|Data/Svc.cs @L3",
    ] {
        assert!(got.contains(&want.to_string()), "{want}: {got:?}");
    }
}

// #489: an `@inject` type binds the C# type that its qualifier, the global namespace or a
// `@using` proves, and a `@using` imports the namespace's node.
#[test]
fn razor_binds_csharp_types_by_namespace() {
    let svc = ("Data/Svc.cs", "namespace App.Data;\npublic class Svc {}\n");
    let other = ("Other/Svc.cs", "namespace Other;\npublic class Svc {}\n");
    let targets = |page: &str| {
        let edges = crate::extract::tests::util::resolve_src(&[svc, other, ("A.razor", page)]).1;
        edges
            .into_iter()
            .filter(|[s, ..]| s.starts_with("A.razor:"))
            .map(|[_, r, t]| format!("{r} {t}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        targets("@using App.Data\n@inject Svc S\n"),
        ["imports Data/Svc.cs:App.Data", "references Data/Svc.cs:Svc"]
    );
    assert_eq!(
        targets("@inject Other.Svc S\n"),
        ["references Other/Svc.cs:Svc"]
    );
    // No namespace in sight, or two: the sourceless stub stays.
    assert_eq!(targets("@inject Svc S\n"), ["references :Svc"]);
    assert_eq!(
        targets("@using App.Data\n@using Other\n@inject Svc S\n"),
        [
            "imports Data/Svc.cs:App.Data",
            "imports Other/Svc.cs:Other",
            "references :Svc"
        ]
    );
}
