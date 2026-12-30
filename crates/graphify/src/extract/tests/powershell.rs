//! Upstream `test_languages.py` PowerShell cases, on the whole pipeline.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    resolve(&results, &names, 1)
}

/// `source relation target` by label, with ` [context]` where an edge has one.
fn edges(x: &Extraction) -> Vec<String> {
    let label = |id: &str| {
        x.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or_else(|| format!("?{id}"), |n| n.label.to_string())
    };
    let mut out: Vec<String> = x
        .edges
        .iter()
        .map(|e| {
            let mut s = format!(
                "{} {} {}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target)
            );
            if e.relation.as_str() == "references" {
                s = format!("{s} [{}]", e.context);
            }
            s
        })
        .collect();
    out.sort();
    out
}

fn want(x: &Extraction, present: &[&str]) {
    let got = edges(x);
    for w in present {
        assert!(got.iter().any(|g| g == w), "no `{w}` in {got:#?}");
    }
}

const SAMPLE: &str = r#"using namespace System.IO
using module MyModule.psm1
using module Az.Accounts

enum Color { Red; Green }

function Get-Data {
    param([string]$Name)
    Import-Module -Name Inner.psm1
    . "$PSScriptRoot\Shared.ps1"
    $result = process-items -Name $Name
    Get-Data
    Get-Remote
}

function Process-Items { Write-Output "x" }

class Shape {
    [color]$Kind
    [double] Area() { return 0.0 }
}

class Circle : shape, IThing {
    [double] Area() { return $this.Square(2) + [circle]::Square(1) }
    [Shape] Square([Color]$c) { $c.Area(); return $this }
}

begin { function In-Begin { Get-Data } }

Get-Data
"#;

#[test]
fn test_powershell_script() {
    let x = run(&[("a.ps1", SAMPLE), ("b.psm1", "function Get-Remote { 1 }\n")]);
    want(
        &x,
        &[
            "a.ps1 contains Color",
            "Color case_of Red",
            "a.ps1 contains Get-Data()",
            "a.ps1 contains In-Begin()",
            "a.ps1 contains Circle",
            "Circle method .Square()",
            "Circle inherits Shape",
            "Circle implements IThing",
            "Shape references Color [field]",
            ".Square() references Shape [return_type]",
            ".Square() references Color [parameter_type]",
            "Get-Data() calls Process-Items()",
            "Get-Data() calls Get-Remote()",
            ".Area() calls .Square()",
            "a.ps1 calls Get-Data()",
            "In-Begin() calls Get-Data()",
            "a.ps1 imports_from io",
            "a.ps1 imports_from mymodule",
            "a.ps1 imports_from az_accounts",
            "a.ps1 imports_from inner",
            "a.ps1 imports_from shared",
        ],
    );
    let calls: Vec<String> = edges(&x)
        .into_iter()
        .filter(|e| e.contains(" calls "))
        .collect();
    // No self call, none of `$c.Area()`, and `Write-Output` and `Import-Module` name nothing.
    assert_eq!(calls.len(), 5, "{calls:#?}");
}

#[test]
fn test_powershell_manifest() {
    let x = run(&[(
        "M.psd1",
        "@{\n    RootModule = 'MyModule.psm1'\n    ModuleVersion = '1.0.0'\n    \
         NestedModules = @('Helpers.psm1', './sub/Logger.psm1')\n    RequiredModules = @(\n        \
         'PSReadLine',\n        @{ ModuleName = 'Pester'; ModuleVersion = '5.0' }\n    )\n    \
         FunctionsToExport = @('Get-Data')\n}\n",
    )]);
    assert_eq!(
        edges(&x),
        [
            "M.psd1 imports_from helpers",
            "M.psd1 imports_from logger",
            "M.psd1 imports_from mymodule",
            "M.psd1 imports_from pester",
            "M.psd1 imports_from psreadline",
        ]
    );
}

/// A module name ends on the one file of that name, as upstream's id and alias lookup.
#[test]
fn test_powershell_import_ends_on_the_file() {
    let x = run(&[
        (
            "a.ps1",
            "Import-Module Root\n. ./lib/foo-bar.ps1\nusing module Two\nImport-Module Other\nGet-It\n\
             . ./a.ps1\n",
        ),
        ("Root.psm1", "function Get-It { 1 }\n"),
        ("lib/Get.ps1", "function Get-It { 2 }\n"),
        ("b.ps1", "function Get-It { 3 }\n"),
        ("lib/Foo_Bar.ps1", "1\n"),
        ("x/Two.psm1", "1\n"),
        ("y/Two.psm1", "1\n"),
        ("z/Other.py", "x = 1\n"),
    ]);
    let got: Vec<String> = edges(&x)
        .into_iter()
        .filter(|e| !e.contains(" contains "))
        .collect();
    assert_eq!(
        got,
        [
            "a.ps1 calls Get-It()",
            "a.ps1 imports_from Foo_Bar.ps1",
            "a.ps1 imports_from Root.psm1",
            "a.ps1 imports_from other",
            "a.ps1 imports_from two",
        ]
    );
    let call = x.edges.iter().find(|e| e.relation.as_str() == "calls");
    assert_eq!(call.unwrap().target.as_str(), "root_psm1_get_it");
}

/// One type written in two cases is one node, named as the file first writes it.
#[test]
fn test_powershell_type_case() {
    let x = run(&[
        (
            "a.ps1",
            "class A { [Other]$o; [other]$p }\nclass B : OTHER { }\n",
        ),
        ("b.psm1", "class Other { }\n"),
    ]);
    want(&x, &["A references Other [field]", "B inherits Other"]);
    assert!(!x.nodes.iter().any(|n| n.source_file.is_empty()));
}

/// `b.ps1 -x` runs the script `b.ps1`.
#[test]
fn test_powershell_script_call() {
    let x = run(&[
        ("a.ps1", "function F { Build-It.ps1 -x 1 }\n"),
        ("s/Build-It.ps1", "1\n"),
    ]);
    want(&x, &["F() calls Build-It.ps1"]);
}

/// Nested functions overflowed the stack.
#[test]
fn test_powershell_deep_functions() {
    let n = 60_000;
    let deep = "function F { ".repeat(n) + "Get-X" + &" }".repeat(n);
    crate::testutil::on_worker_stack(|| {
        assert_eq!(file_from_bytes("a.ps1", deep.as_bytes()).nodes.len(), 2);
    });
}

/// D-960: edges of upstream that are not made here.
#[test]
fn test_powershell_differences() {
    let x = run(&[
        (
            "a.ps1",
            "function Thing { }\nclass A { [Thing]$t; [Foo]$f; [Red]$r }\nfunction F { Foo; Red }\n\
             Import-Module ..\\Tools\n",
        ),
        ("b.ps1", "enum E { Red }\n"),
        ("M.psd1", "@{ RequiredModules = @{ 'ModuleName' = 'Q' } }\n"),
    ]);
    let got: Vec<String> = edges(&x)
        .into_iter()
        .filter(|e| !e.contains(" contains ") && !e.contains(" case_of "))
        .collect();
    assert_eq!(
        got,
        ["A references Foo [field]", "A references Red [field]"]
    );
}

/// `source relation target` by label of the `calls` edges, the functions of all files.
fn scoped_calls(files: &[(&str, &str)]) -> (Vec<String>, Vec<String>) {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| crate::extract::file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    let x = crate::extract::resolve(&results, &names, 1);
    let label = |id: &str| {
        let node = x.nodes.iter().find(|n| n.id == id);
        node.map_or_else(|| format!("!{id}"), |n| n.label.to_string())
    };
    let mut calls: Vec<String> = (x.edges.iter())
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| format!("{} {}", label(&e.source), label(&e.target)))
        .collect();
    calls.sort();
    let mut functions: Vec<String> = (x.nodes.iter())
        .filter(|n| n.label.ends_with("()"))
        .map(|n| n.label.to_string())
        .collect();
    functions.sort();
    (calls, functions)
}

/// Upstream #6128: a scope modifier is no part of a function's name.
#[test]
fn scope_modifiers_are_stripped() {
    for scope in ["global", "local", "script", "private", "SCRIPT"] {
        let src = format!(
            "function {scope}:Write-Log {{ param($m) $m }}\nfunction Start-Work {{ Write-Log 'hi' }}\n\
             function Stop-Work {{ script:Start-Work }}\n"
        );
        let (calls, functions) = scoped_calls(&[("a.ps1", &src)]);
        assert_eq!(
            calls,
            ["Start-Work() Write-Log()", "Stop-Work() Start-Work()"],
            "{scope}"
        );
        assert!(
            functions.contains(&"Write-Log()".to_string()),
            "{functions:?}"
        );
    }
    let (calls, _) = scoped_calls(&[
        ("log.ps1", "function script:Write-Log { param($m) $m }\n"),
        ("run.ps1", ". .\\log.ps1\nfunction Go { Write-Log 'x' }\n"),
    ]);
    assert_eq!(calls, ["Go() Write-Log()"]);
    let (_, functions) = scoped_calls(&[("a.ps1", "function script: { 1 }\n")]);
    assert_eq!(functions, ["script:()"]);
}

#[test]
fn global_twin_keeps_its_name() {
    let global = "function global:Helper { 1 }\n";
    let script = "function Helper { 2 }\n";
    let calls = "function A { Helper }\nfunction B { global:Helper }\n";
    for src in [
        format!("{global}{script}{calls}"),
        format!("{script}{global}{calls}"),
        format!("begin {{\n{script}}}\n{global}{calls}"),
    ] {
        let (got, _) = scoped_calls(&[("a.ps1", &src)]);
        assert_eq!(got, ["A() Helper()", "B() global:Helper()"], "{src}");
    }
    for inside in [
        "function Outer { function Helper { 2 } }\n",
        "class C { [void] M() { } }\n& { function Helper { 2 } }\n",
    ] {
        let (_, functions) = scoped_calls(&[("a.ps1", &format!("{global}{inside}"))]);
        assert!(
            !functions.contains(&"global:Helper()".to_string()),
            "{inside}: {functions:?}"
        );
    }
}
