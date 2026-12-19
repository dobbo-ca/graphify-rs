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
