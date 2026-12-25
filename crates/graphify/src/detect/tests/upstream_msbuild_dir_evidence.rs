//! Upstream graphify v0.9.107 `tests/test_msbuild_dir_evidence.py`: D-109 (B55) prunes `obj/` and
//! `bin/` on MSBuild build evidence.

use std::collections::BTreeSet;

use super::{collected, must_write};
use crate::testutil::TempDir;

/// Upstream `_sdk_project`.
fn sdk_project(t: &TempDir) {
    must_write(
        &t.join("App.csproj"),
        "<Project Sdk=\"Microsoft.NET.Sdk.Web\" />\n",
    );
    must_write(&t.join("Program.cs"), "public class Program { }\n");
    must_write(&t.join("appsettings.json"), "{}\n");
}

fn under_obj_or_bin(files: &BTreeSet<String>) -> bool {
    files
        .iter()
        .any(|f| f.starts_with("obj/") || f.starts_with("bin/"))
}

/// `test_built_sdk_project_prunes_obj_and_bin`.
#[test]
fn built_sdk_project_prunes_obj_and_bin() {
    let t = TempDir::new();
    sdk_project(&t);
    must_write(&t.join("obj/project.assets.json"), "{}\n");
    must_write(&t.join("obj/App.csproj.nuget.dgspec.json"), "{}\n");
    must_write(
        &t.join("obj/Debug/net8.0/App.GlobalUsings.g.cs"),
        "global using global::System;\n",
    );
    must_write(
        &t.join("obj/Debug/net8.0/App.AssemblyInfo.cs"),
        "using System.Reflection;\n",
    );
    must_write(&t.join("bin/Debug/net8.0/App.deps.json"), "{}\n");
    must_write(&t.join("bin/Debug/net8.0/App.runtimeconfig.json"), "{}\n");
    must_write(&t.join("bin/Debug/net8.0/appsettings.json"), "{}\n");
    let got = collected(t.path());
    assert!(
        got.contains("Program.cs") && got.contains("appsettings.json"),
        "{got:?}"
    );
    // D-109: obj/ and bin/ are pruned on build evidence
    assert!(!under_obj_or_bin(&got), "{got:?}");
}

/// `test_rid_specific_bin_is_pruned`.
#[test]
fn rid_specific_bin_is_pruned() {
    let t = TempDir::new();
    sdk_project(&t);
    must_write(
        &t.join("bin/Release/net8.0/linux-x64/App.runtimeconfig.json"),
        "{}\n",
    );
    must_write(
        &t.join("bin/Release/net8.0/linux-x64/appsettings.json"),
        "{}\n",
    );
    let got = collected(t.path());
    assert!(got.contains("Program.cs"), "{got:?}");
    // D-109
    assert!(!under_obj_or_bin(&got), "{got:?}");
}

/// `test_legacy_framework_project_prunes_obj_and_bin`.
#[test]
fn legacy_framework_project_prunes_obj_and_bin() {
    let t = TempDir::new();
    must_write(
        &t.join("Legacy.csproj"),
        "<Project ToolsVersion=\"15.0\" />\n",
    );
    must_write(&t.join("Program.cs"), "class Program { }\n");
    must_write(
        &t.join("obj/Debug/Legacy.csproj.FileListAbsolute.txt"),
        "C:\\src\\Legacy\\bin\\Debug\\Legacy.exe\n",
    );
    must_write(
        &t.join("obj/Debug/TemporaryGeneratedFile_036C0B5B.cs"),
        "\n",
    );
    std::fs::create_dir_all(t.join("bin/Debug")).expect("mkdir");
    std::fs::write(
        t.join("bin/Debug/Legacy.pdb"),
        b"Microsoft C/C++ MSF 7.00\r\n",
    )
    .expect("write");
    must_write(
        &t.join("bin/Debug/Legacy.exe.config"),
        "<configuration />\n",
    );
    let got = collected(t.path());
    assert!(got.contains("Program.cs"), "{got:?}");
    // D-109
    assert!(!under_obj_or_bin(&got), "{got:?}");
}

/// `test_source_dirs_named_bin_and_obj_are_scanned`.
#[test]
fn source_dirs_named_bin_and_obj_are_scanned() {
    let t = TempDir::new();
    must_write(&t.join("src/bin/cli.rs"), "fn main() {}\n");
    must_write(&t.join("bin/deploy.sh"), "#!/bin/sh\necho deploy\n");
    must_write(&t.join("engine/obj/mesh.cpp"), "struct Mesh {};\n");
    let got = collected(t.path());
    // no build evidence, so nothing is pruned
    for f in ["src/bin/cli.rs", "bin/deploy.sh", "engine/obj/mesh.cpp"] {
        assert!(got.contains(f), "{f}: {got:?}");
    }
}

/// D-109 fixture `d96/msb`: `src/obj` has `project.assets.json` and is pruned; `src/bin` and
/// `real/bin` have no build evidence and stay.
#[test]
fn msb_fixture_prunes_only_evidenced_obj() {
    let t = TempDir::new();
    must_write(
        &t.join("src/App.csproj"),
        "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n",
    );
    must_write(&t.join("src/A.cs"), "class A { void M(){} }\n");
    must_write(
        &t.join("real/bin/RealBin.cs"),
        "class RealBin { void R(){} }\n",
    );
    must_write(&t.join("src/obj/Gen.g.cs"), "class Gen { void G(){} }\n");
    must_write(&t.join("src/obj/project.assets.json"), "{}\n");
    must_write(&t.join("src/bin/Bin.cs"), "class Bin { void B(){} }\n");
    let got = collected(t.path());
    assert!(!got.contains("src/obj/Gen.g.cs"), "{got:?}");
    for f in ["src/A.cs", "src/bin/Bin.cs", "real/bin/RealBin.cs"] {
        assert!(got.contains(f), "{f}: {got:?}");
    }
}

/// `test_vendored_binaries_do_not_prune_bin`.
#[test]
fn vendored_binaries_do_not_prune_bin() {
    let t = TempDir::new();
    must_write(&t.join("tools/bin/nuget.exe"), "MZ\u{90}\0");
    must_write(&t.join("tools/bin/Newtonsoft.Json.dll"), "MZ\u{90}\0");
    must_write(
        &t.join("tools/bin/restore.ps1"),
        "& $PSScriptRoot/nuget.exe restore\n",
    );
    let got = collected(t.path());
    assert!(got.contains("tools/bin/restore.ps1"), "{got:?}");
}
