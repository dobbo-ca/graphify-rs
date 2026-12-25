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
