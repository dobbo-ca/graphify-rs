//! D-240 (#352): an import of a JS workspace package by its name resolves to the package's file.

use std::collections::BTreeSet;

use crate::detect::collect_manifests;
use crate::extract::{file_from_bytes, introspect_manifests, resolve};
use crate::testutil::TempDir;

/// The `imports`, `imports_from` and `calls` edges of the corpus `files`, as `file:label relation
/// file:label` (a sourceless target has an empty file).
fn edges(files: &[(&str, &str)]) -> BTreeSet<String> {
    let dir = TempDir::new();
    for (rel, src) in files {
        dir.write(rel, src.as_bytes());
    }
    let manifests = collect_manifests(dir.path()).expect("manifests");
    let sources: Vec<&(&str, &str)> = files
        .iter()
        .filter(|(f, _)| f.ends_with(".ts") || f.ends_with(".tsx"))
        .collect();
    let mut results: Vec<_> = sources
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    results.push(introspect_manifests(dir.path(), &manifests));
    let names: Vec<String> = sources.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &names, 1);
    let at = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| format!("{}:{}", n.source_file, n.label))
            .unwrap_or_default()
    };
    ext.edges
        .iter()
        .filter(|e| matches!(e.relation.as_str(), "imports" | "imports_from" | "calls"))
        .map(|e| {
            format!(
                "{} {} {}",
                at(&e.source),
                e.relation.as_str(),
                at(&e.target)
            )
        })
        .collect()
}

fn assert_edges(files: &[(&str, &str)], want: &[&str]) {
    let got = edges(files);
    for w in want {
        assert!(got.contains(*w), "missing {w:?}; got {got:#?}");
    }
}

const HELLO: &str = "export function hello(){}";

#[test]
fn main_entry_binds_the_named_package_not_a_namesake() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["packages/*","apps/*"]}"#),
            (
                "packages/lib/package.json",
                r#"{"name":"@acme/lib","main":"src/entry.ts"}"#,
            ),
            ("packages/lib/src/entry.ts", HELLO),
            (
                "packages/other/package.json",
                r#"{"name":"@acme/other","main":"src/entry.ts"}"#,
            ),
            ("packages/other/src/entry.ts", HELLO),
            (
                "apps/web/main.ts",
                "import { hello } from \"@acme/lib\"; export function run(){ return hello(); }",
            ),
        ],
        &[
            "apps/web/main.ts:main.ts imports_from packages/lib/src/entry.ts:entry.ts",
            "apps/web/main.ts:run() calls packages/lib/src/entry.ts:hello()",
        ],
    );
}

#[test]
fn exports_conditions_wildcard_and_source_twins() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":{"packages":["libs/**"]}}"#),
            (
                "libs/deep/a/package.json",
                r#"{"name":"a","exports":{
                    ".":{"types":"./dist/index.d.ts","import":"./dist/index.js"},
                    "./feature":{"import":"./dist/feature.js"},
                    "./*":"./src/general/*.ts",
                    "./ui/*":{"default":"./src/widgets/*.ts"},
                    "./evil":"../../../main.ts"}}"#,
            ),
            ("libs/deep/a/src/index.ts", HELLO),
            ("libs/deep/a/src/feature.ts", HELLO),
            ("libs/deep/a/src/widgets/button.ts", HELLO),
            ("libs/deep/a/src/general/misc.ts", HELLO),
            (
                "main.ts",
                "import \"a\";\nimport \"a/feature\";\nimport \"a/ui/button\";\n\
                 import \"a/misc\";\nimport \"a/evil\";\nimport \"a/src/feature.js\";",
            ),
        ],
        &[
            "main.ts:main.ts imports_from libs/deep/a/src/index.ts:index.ts",
            "main.ts:main.ts imports_from libs/deep/a/src/feature.ts:feature.ts",
            "main.ts:main.ts imports_from libs/deep/a/src/widgets/button.ts:button.ts",
            "main.ts:main.ts imports_from libs/deep/a/src/general/misc.ts:misc.ts",
            // The escaping target is dropped and no file stands at `a/evil`: still external.
            "main.ts:main.ts imports_from :ref_a",
        ],
    );
}

#[test]
fn pnpm_workspace_wins_over_package_json() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["nothing/*"]}"#),
            (
                "pnpm-workspace.yaml",
                "packages:\n  - 'packages/**' # all\n  - '!**/fixtures/**'\n",
            ),
            // Excluded by the `!` glob.
            (
                "packages/app/fixtures/react/package.json",
                r#"{"name":"react"}"#,
            ),
            ("packages/app/fixtures/react/index.ts", HELLO),
            (
                "packages/lib/package.json",
                r#"{"name":"lib","module":"esm.ts"}"#,
            ),
            ("packages/lib/esm.ts", HELLO),
            (
                "packages/app/main.ts",
                "import { hello } from \"lib\";\nimport \"react\";",
            ),
        ],
        &[
            "packages/app/main.ts:main.ts imports_from packages/lib/esm.ts:esm.ts",
            "packages/app/main.ts:main.ts imports_from :ref_react",
        ],
    );
}

#[test]
fn only_members_of_the_nearest_workspace_resolve() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["packages/*"]}"#),
            ("packages/lib/package.json", r#"{"name":"lib"}"#),
            ("packages/lib/index.ts", HELLO),
            // Not matched by a workspace glob.
            ("examples/x/package.json", r#"{"name":"x"}"#),
            ("examples/x/index.ts", HELLO),
            // A workspace of its own, without `lib`.
            ("sub/package.json", r#"{"workspaces":[]}"#),
            ("sub/main.ts", "import \"lib\";"),
            ("main.ts", "import \"x\";\nimport \"lib\";"),
        ],
        &[
            "main.ts:main.ts imports_from packages/lib/index.ts:index.ts",
            "main.ts:main.ts imports_from :ref_x",
            "sub/main.ts:main.ts imports_from :ref_lib",
        ],
    );
}

#[test]
fn explicit_re_export_wins_over_an_earlier_star() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["packages/*"]}"#),
            ("packages/core/package.json", r#"{"name":"@q/core"}"#),
            ("packages/core/index.ts", "export class Client {}"),
            (
                "packages/solid/index.ts",
                "export * from '@q/core';\nexport { Client } from './client';",
            ),
            ("packages/solid/client.ts", "export class Client {}"),
            (
                "packages/solid/use.ts",
                "import { Client } from './index';\nexport function t(){ new Client(); }",
            ),
        ],
        &[
            "packages/solid/use.ts:use.ts imports packages/solid/client.ts:Client",
            "packages/solid/use.ts:t() calls packages/solid/client.ts:Client",
        ],
    );
}

#[test]
fn a_type_only_import_is_no_call_target() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["packages/*"]}"#),
            ("packages/core/package.json", r#"{"name":"@q/core"}"#),
            ("packages/core/index.ts", "export class Query {}"),
            ("packages/react/index.ts", "export * from '@q/core';"),
            (
                "packages/react/use.tsx",
                "import type { Query } from './index';\n\
                 it('x', () => {\n  function Query(){ return null }\n  function Page(){ return <Query />; }\n});",
            ),
        ],
        &["packages/react/use.tsx:Page() calls packages/react/use.tsx:Query()"],
    );
}

#[test]
fn a_specifier_a_tsconfig_path_matches_is_left_to_the_alias() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["packages/*"]}"#),
            ("packages/lib/package.json", r#"{"name":"@a/lib"}"#),
            ("packages/lib/index.ts", HELLO),
            ("packages/other/package.json", r#"{"name":"other"}"#),
            ("packages/other/index.ts", HELLO),
            (
                "base.json",
                "// JSONC\n{\"compilerOptions\": {\"paths\": {\"@a/*\": [\"./x//*\"], /* c */ },},}",
            ),
            ("tsconfig.json", r#"{"extends": ["./base"]}"#),
            ("main.ts", "import \"@a/lib\";\nimport \"other\";"),
            // The nearest config is the only one read.
            ("app/jsconfig.json", "{}"),
            ("app/main.ts", "import \"@a/lib\";"),
        ],
        &[
            "main.ts:main.ts imports_from :ref_a_lib",
            "main.ts:main.ts imports_from packages/other/index.ts:index.ts",
            "app/main.ts:main.ts imports_from packages/lib/index.ts:index.ts",
        ],
    );
}

#[test]
fn a_name_from_outside_or_a_parameter_gets_no_imported_file_tie_break() {
    let got = edges(&[
        ("package.json", r#"{"workspaces":["packages/*"]}"#),
        ("packages/lib/package.json", r#"{"name":"@w/lib"}"#),
        (
            "packages/lib/index.ts",
            "export function helper(){}\nexport function expect(){}\n\
             export function Panel(){}\nexport class Client {}",
        ),
        (
            "packages/oth/index.ts",
            "export function expect(){}\nexport function Panel(){}\nexport class Client {}",
        ),
        (
            "packages/app/main.ts",
            "import { helper } from '@w/lib';\nimport { expect } from 'vitest';\n\
             import Client from 'http';\n\
             export function t(){ expect(helper) }\n\
             export function n(){ new Client() }",
        ),
        (
            "packages/app/param.tsx",
            "import { helper } from '@w/lib';\n\
             export function plain(expect){ expect() }\n\
             export function typed({ a: expect = 1 }: any){ [1].map(() => expect()) }\n\
             export const arrow = expect => expect();\n\
             export function jsx({ Panel }){ return <Panel/> }\n\
             export function ctor(...[Client]){ new Client() }",
        ),
        // A name in a parameter's type or default binds nothing: the tie-break stands.
        (
            "packages/app/bare.ts",
            "import { helper } from '@w/lib';\n\
             export function bare(cb: (expect: string) => void, x = expect){ expect() }",
        ),
        // A member's specifier that names no file still comes from the corpus.
        (
            "packages/app/sub.ts",
            "import { helper } from '../lib/index';\nimport { expect } from '@w/lib/internal';\n\
             export function s(){ expect() }",
        ),
    ]);
    let calls: Vec<&String> = got.iter().filter(|e| e.contains(" calls ")).collect();
    assert_eq!(
        calls,
        [
            "packages/app/bare.ts:bare() calls packages/lib/index.ts:expect()",
            "packages/app/sub.ts:s() calls packages/lib/index.ts:expect()",
        ],
        "{got:#?}"
    );
}

#[test]
fn a_named_re_export_from_outside_hides_the_star() {
    for barrel in [
        "export * from '@q/core';\nexport { Client } from 'external';",
        "import { Client } from 'external';\nexport * from '@q/core';\nexport { Client };",
    ] {
        let got = edges(&[
            ("package.json", r#"{"workspaces":["packages/*"]}"#),
            ("packages/core/package.json", r#"{"name":"@q/core"}"#),
            ("packages/core/index.ts", "export class Client {}"),
            ("packages/solid/index.ts", barrel),
            (
                "packages/solid/use.ts",
                "import { Client } from './index';\nexport function t(){ new Client(); }",
            ),
        ]);
        assert!(
            !got.iter()
                .any(|e| e.starts_with("packages/solid/use.ts") && e.ends_with(":Client")),
            "{barrel}: {got:#?}"
        );
    }
}

#[test]
fn an_alias_or_subpath_import_is_not_from_outside() {
    // No workspace: the `paths` patterns are read all the same.
    assert_edges(
        &[
            (
                "tsconfig.json",
                r##"{"compilerOptions":{"paths":{"@app/*":["./lib/*"],"*":["./x/*"]}}}"##,
            ),
            (
                "lib/index.ts",
                "export function helper(){}\nexport function a(){}\nexport function b(){}",
            ),
            (
                "oth/index.ts",
                "export function a(){}\nexport function b(){}",
            ),
            (
                "app/main.ts",
                "import { helper } from '../lib/index';\n\
                 import { a } from '@app/index';\nimport { b } from '#lib';\n\
                 export function t(){ a(); b() }",
            ),
        ],
        &[
            "app/main.ts:t() calls lib/index.ts:a()",
            "app/main.ts:t() calls lib/index.ts:b()",
        ],
    );
}
