//! D-240 (#352): an import of a JS workspace package by its name resolves to the package's file.

use std::collections::BTreeSet;

use crate::detect::collect_manifests;
use crate::extract::{file_from_bytes, introspect_manifests, resolve};
use crate::testutil::TempDir;

/// The `imports`, `imports_from`, `calls`, `references` and `inherits` edges of the corpus `files`, as `file:label relation
/// file:label` (a sourceless target has an empty file).
fn edges(files: &[(&str, &str)]) -> BTreeSet<String> {
    let dir = TempDir::new();
    for (rel, src) in files {
        dir.write(rel, src.as_bytes());
    }
    let manifests = collect_manifests(dir.path()).expect("manifests");
    let sources: Vec<&(&str, &str)> = files
        .iter()
        .filter(|(f, _)| {
            [".ts", ".tsx", ".js"].iter().any(|e| f.ends_with(e)) && !f.ends_with(".json")
        })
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
        .filter(|e| {
            matches!(
                e.relation.as_str(),
                "imports" | "imports_from" | "calls" | "references" | "inherits"
            )
        })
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

// Upstream 0.9.133 `test_js_import_resolution.py` (#5956; #863).
#[test]
fn a_dot_build_directory_and_a_kept_src_level_name_the_source() {
    for target in [
        ".build/sub.js",
        ".dist/sub.js",
        ".out/src/sub.js",
        "dist/src/sub.js",
    ] {
        let manifest = format!(r#"{{"name":"a","exports":{{"./sub":{{"import":"./{target}"}}}}}}"#);
        let built = format!("libs/a/{target}");
        let main = ("main.ts", "import \"a/sub\";");
        let root = ("package.json", r#"{"workspaces":["libs/*"]}"#);
        let mut files = vec![root, ("libs/a/package.json", &manifest), main];
        files.push((&built, HELLO));
        assert_edges(
            &files,
            &[&format!("main.ts:main.ts imports_from {built}:sub.js")],
        );
        files.push(("libs/a/src/sub.ts", HELLO));
        assert_edges(
            &files,
            &["main.ts:main.ts imports_from libs/a/src/sub.ts:sub.ts"],
        );
    }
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

// #5717: an alias whose target is missing falls through to the workspace package.
#[test]
fn a_tsconfig_path_wins_over_a_package_and_a_missing_target_does_not() {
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
            ("x/lib.ts", HELLO),
            (
                "app/jsconfig.json",
                r#"{"compilerOptions":{"paths":{"@a/*":["gone/*"]}}}"#,
            ),
            ("app/main.ts", "import \"@a/lib\";"),
        ],
        &[
            "main.ts:main.ts imports_from x/lib.ts:lib.ts",
            "main.ts:main.ts imports_from packages/other/index.ts:index.ts",
            "app/main.ts:main.ts imports_from packages/lib/index.ts:index.ts",
        ],
    );
}

#[test]
fn tsconfig_paths_base_url_and_references_resolve() {
    assert_edges(
        &[
            (
                "tsconfig.json",
                r#"{"files":[],"references":[{"path":"./tsconfig.app.json"}]}"#,
            ),
            (
                "tsconfig.app.json",
                r#"{"compilerOptions":{"baseUrl":"src","paths":{"@lib/*":["no/*","lib/*"],"cfg":["conf"]}}}"#,
            ),
            ("src/lib/pa.ts", "export class Pa {}"),
            ("src/conf.ts", HELLO),
            (
                "src/a.ts",
                "import { Pa } from '@lib/pa';\nimport { hello } from 'cfg';\n\
                 export class U extends Pa {}\nexport function run() { hello(); }",
            ),
            (
                "web/tsconfig.json",
                r#"{"compilerOptions":{"baseUrl":"."}}"#,
            ),
            ("web/util/fmt.ts", HELLO),
            ("web/main.ts", "import 'util/fmt';\nimport 'react';"),
        ],
        &[
            "src/a.ts:a.ts imports_from src/lib/pa.ts:pa.ts",
            "src/a.ts:U inherits src/lib/pa.ts:Pa",
            "src/a.ts:run() calls src/conf.ts:hello()",
            "web/main.ts:main.ts imports_from web/util/fmt.ts:fmt.ts",
        ],
    );
}

// #454: with no tsconfig, `@/` is `src/` of the nearest package, then the package itself.
#[test]
fn an_unmapped_at_slash_probes_src_of_the_nearest_package() {
    assert_edges(
        &[
            ("app/package.json", "{}"),
            ("app/src/u.ts", HELLO),
            ("app/u.ts", HELLO),
            ("app/only.ts", HELLO),
            ("app/pages/p.ts", "import '@/u';\nimport '@/only';"),
        ],
        &[
            "app/pages/p.ts:p.ts imports_from app/src/u.ts:u.ts",
            "app/pages/p.ts:p.ts imports_from app/only.ts:only.ts",
        ],
    );
}

#[test]
fn a_referenced_project_does_not_override_what_a_config_extends() {
    assert_edges(
        &[
            (
                "a/tsconfig.json",
                r#"{"extends":"./base.json","references":[{"path":"../b"}]}"#,
            ),
            (
                "a/base.json",
                r#"{"compilerOptions":{"paths":{"$lib/*":["lib/*"]}}}"#,
            ),
            (
                "b/tsconfig.json",
                r#"{"compilerOptions":{"paths":{"$lib/*":["lib/*"]}}}"#,
            ),
            ("a/lib/u.ts", HELLO),
            ("b/lib/u.ts", HELLO),
            ("a/main.ts", "import '$lib/u';"),
        ],
        &["a/main.ts:main.ts imports_from a/lib/u.ts:u.ts"],
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_reference_cycle_ends() {
    let dir = TempDir::new();
    dir.write(
        "tsconfig.json",
        br#"{"references":[{"path":"./a"},{"path":"./b"}]}"#,
    );
    for link in ["a", "b"] {
        std::os::unix::fs::symlink(".", dir.path().join(link)).expect("symlink");
    }
    let lines = introspect_manifests(dir.path(), &["tsconfig.json".to_string()]).js_workspaces;
    assert_eq!(lines.len(), 1, "{lines:?}");
}

// Nuxt's `.nuxt/tsconfig.json` is generated: a fresh clone does not have it.
#[test]
fn a_partial_config_keeps_the_at_slash_convention() {
    assert_edges(
        &[
            ("tsconfig.json", r#"{"extends":"./.nuxt/tsconfig.json"}"#),
            ("c.ts", HELLO),
            ("main.ts", "import '@/c';"),
            ("web/jsconfig.json", "{}"),
            ("web/d.ts", HELLO),
            ("web/main.ts", "import '@/web/d';"),
        ],
        &[
            "main.ts:main.ts imports_from c.ts:c.ts",
            "web/main.ts:main.ts imports_from web/d.ts:d.ts",
        ],
    );
}

#[test]
fn an_alias_is_never_the_importing_file() {
    assert_edges(
        &[
            ("tsconfig.json", r#"{"compilerOptions":{"baseUrl":"src"}}"#),
            ("src/events.ts", "import 'events';"),
        ],
        &["src/events.ts:events.ts imports_from :ref_events"],
    );
}

#[test]
fn at_slash_ends_at_the_root_of_the_corpus() {
    assert_edges(
        &[
            ("web/package.json", "{}"),
            ("lib/u.ts", HELLO),
            ("web/pages/p.ts", "import '@/lib/u';"),
        ],
        &["web/pages/p.ts:p.ts imports_from lib/u.ts:u.ts"],
    );
}

/// The `calls` edges of `got`, without their relation.
fn calls(got: &BTreeSet<String>) -> Vec<String> {
    got.iter()
        .filter(|e| e.contains(" calls "))
        .map(|e| e.replace(" calls ", " > "))
        .collect()
}

const NAMES: &str = "export function helper(){}\nexport function expect(){}\n\
    export function setResponseStatus(){}\nexport function useRouter(){}\n\
    export function subscribe(){}\nexport class Event {}";

// The storybook `expect`/`useRouter` and nuxt `setResponseStatus` shapes: two packages define
// the names, so a workspace import of one of them must not pick its package for the others.
#[test]
fn a_workspace_import_is_no_tie_break_for_other_names() {
    let got = edges(&[
        ("package.json", r#"{"workspaces":["packages/*"]}"#),
        ("packages/lib/package.json", r#"{"name":"@w/lib"}"#),
        ("packages/lib/index.ts", NAMES),
        ("packages/oth/index.ts", NAMES),
        (
            "packages/app/main.ts",
            "import { helper } from '@w/lib';\nimport { expect } from 'vitest';\n\
             import { setResponseStatus } from 'h3';\n\
             export function t(c){ helper(); expect(1); setResponseStatus(); new Event('x');\n\
             const subscribe = c.subscribe; subscribe() }\n\
             export function p(useRouter){ useRouter() }",
        ),
    ]);
    assert_eq!(
        calls(&got),
        ["packages/app/main.ts:t() > packages/lib/index.ts:helper()"],
        "{got:#?}"
    );
}

// TryGhost/Ghost: the package exports a const, which has no `allSettled`; the call stays on
// the class of the receiver's name.
#[test]
fn a_required_package_without_the_member_leaves_the_call_as_it_was() {
    for load in [
        "const DomainEvents = require('@w/ev');",
        "import * as DomainEvents from '@w/ev';",
        "import DomainEvents from '@w/ev';",
    ] {
        let main = format!("{load}\nasync function go(){{ await DomainEvents.allSettled(); }}");
        assert_edges(
            &[
                ("package.json", r#"{"workspaces":["packages/*"]}"#),
                ("packages/ev/package.json", r#"{"name":"@w/ev"}"#),
                (
                    "packages/ev/src/index.ts",
                    "import { domainEvents as DomainEvents } from './ev';\n\
                     export { DomainEvents, DomainEvents as default };",
                ),
                (
                    "packages/ev/src/ev.ts",
                    "class DomainEvents { static async allSettled(){} }\n\
                     export const domainEvents: Api = DomainEvents;",
                ),
                ("app/main.js", &main),
            ],
            &["app/main.js:go() calls packages/ev/src/ev.ts:DomainEvents.allSettled()"],
        );
    }
}

#[test]
fn a_name_the_import_takes_is_the_declaration_of_the_package() {
    const LIB: &str = "export class Client { run(){} static make(){} }\n\
        export class Base { hop(){} }\nexport interface Shape { area(): void }\n\
        export function go(){}";
    let got = edges(&[
        ("package.json", r#"{"workspaces":["packages/*"]}"#),
        ("packages/lib/package.json", r#"{"name":"@w/lib"}"#),
        ("packages/lib/index.ts", LIB),
        ("packages/oth/index.ts", LIB),
        (
            "packages/app/main.ts",
            "import { Client, Base, Shape, go as start } from '@w/lib';\n\
             import * as lib from '@w/lib';\n\
             export class Sub extends Base { f(){ this.hop() } }\n\
             export function typed(c: Client){ c.run() }\n\
             export function made(){ new Client() }\n\
             export function stat(){ Client.make() }\n\
             export function shape(s: Shape){ s.area() }\n\
             export function ns(){ lib.go() }\n\
             export function renamed(){ start() }",
        ),
    ]);
    let app = |from: &str, rel: &str, to: &str| {
        format!("packages/app/main.ts:{from} {rel} packages/lib/index.ts:{to}")
    };
    for want in [
        app("Sub", "inherits", "Base"),
        app("Sub.f()", "calls", "Base.hop()"),
        app("typed()", "calls", "Client.run()"),
        app("made()", "calls", "Client"),
        app("stat()", "calls", "Client.make()"),
        app("shape()", "calls", "Shape.area()"),
        app("ns()", "calls", "go()"),
        app("renamed()", "calls", "go()"),
    ] {
        assert!(got.contains(&want), "missing {want:?}; got {got:#?}");
    }
    assert!(!got.iter().any(|e| e.contains("packages/oth")), "{got:#?}");
}

#[test]
fn a_type_of_a_package_without_the_member_leaves_the_call_as_it_was() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["packages/*"]}"#),
            ("packages/types/package.json", r#"{"name":"@w/types"}"#),
            (
                "packages/types/index.ts",
                "export interface Api { other(): void }",
            ),
            ("app/impl.ts", "export class Api { static add(){} }"),
            (
                "app/use.ts",
                "import { Api } from '@w/types';\nexport function f(){ Api.add() }",
            ),
        ],
        &["app/use.ts:f() calls app/impl.ts:Api.add()"],
    );
}

#[test]
fn a_named_re_export_of_a_package_wins_over_an_earlier_star() {
    assert_edges(
        &[
            ("package.json", r#"{"workspaces":["packages/*"]}"#),
            ("packages/core/package.json", r#"{"name":"@q/core"}"#),
            ("packages/core/index.ts", "export class Client {}"),
            (
                "packages/solid/index.ts",
                "export * from './client';\nexport { Client } from '@q/core';",
            ),
            ("packages/solid/client.ts", "export class Client {}"),
            (
                "packages/solid/use.ts",
                "import { Client } from './index';\nexport function t(){ new Client(); }",
            ),
        ],
        &[
            "packages/solid/use.ts:use.ts imports packages/core/index.ts:Client",
            "packages/solid/use.ts:t() calls packages/core/index.ts:Client",
        ],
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

// A top-level `new` keeps the call that the same file gave it through a relative import; a JSON
// file without a node keeps the import's stub.
#[test]
fn resolving_a_package_takes_no_edge_away() {
    let got = edges(&[
        ("package.json", r#"{"workspaces":["packages/*"]}"#),
        ("packages/x/package.json", r#"{"name":"@w/x"}"#),
        ("packages/x/index.ts", "export * from './c';"),
        (
            "packages/x/c.ts",
            "export class C { m(){} }\nexport function run(){}",
        ),
        ("packages/x/data.json", "{\"a\":[1,2]}"),
        ("packages/x/api.yaml", "a: 1\n"),
        ("app/y.ts", "import y from '@w/x/api.yaml';"),
        (
            "app/a.ts",
            "import { C } from '@w/x';\nimport { run } from '../packages/x/c';\nimport d from '@w/x/data.json';\nbeforeAll(() => { const c = new C(); run(); });",
        ),
    ]);
    assert!(
        got.contains("app/a.ts:a.ts calls packages/x/c.ts:C"),
        "{got:#?}"
    );
    assert!(
        got.iter()
            .any(|e| e == "app/a.ts:a.ts imports_from :ref_w_x"),
        "{got:#?}"
    );
    assert!(
        got.contains("app/y.ts:y.ts imports_from :ref_w_x"),
        "{got:#?}"
    );
}

// #636: `#` subpath imports of the nearest package.json.
#[test]
fn a_subpath_import_binds_the_file_the_package_json_names() {
    assert_edges(
        &[
            (
                "package.json",
                r##"{"imports":{"#services/*":"./app/services/*.js","#db":{"import":"./app/db.ts"},"#dep":"dep-node"}}"##,
            ),
            ("app/services/a.ts", HELLO),
            ("app/db.ts", HELLO),
            (
                "app/main.ts",
                "import { hello } from '#services/a';\nimport '#db';",
            ),
        ],
        &[
            "app/main.ts:main.ts imports_from app/services/a.ts:a.ts",
            "app/main.ts:main.ts imports_from app/db.ts:db.ts",
        ],
    );
}

// #636: a key with a package or `null` target takes part in the choice: it is external, and a
// less specific `*` pattern does not take its place.
#[test]
fn a_subpath_key_with_no_local_target_is_external() {
    let got = edges(&[
        (
            "package.json",
            r##"{"imports":{"#*":"./src/*.js","#config":"@acme/config","#lib/internal/*":null}}"##,
        ),
        ("src/config.js", HELLO),
        ("src/lib/internal/x.js", HELLO),
        ("src/ok.js", HELLO),
        (
            "app/main.js",
            "import '#config';\nimport '#lib/internal/x';\nimport '#ok';",
        ),
    ]);
    let local: Vec<&String> = got
        .iter()
        .filter(|e| e.starts_with("app/main.js") && !e.contains(" :ref_"))
        .collect();
    assert_eq!(local, ["app/main.js:main.js imports_from src/ok.js:ok.js"]);
}

/// Each `**` of a `workspaces` glob tried every split of the directory again: no end in sight.
#[test]
fn a_glob_of_many_double_stars_is_matched_fast() {
    let dir = TempDir::new();
    let deep = "a/".repeat(20);
    let stars = "**/".repeat(12);
    let root = format!("{{\"workspaces\":[\"{stars}z\",\"{stars}a\"]}}");
    dir.write("package.json", root.as_bytes());
    dir.write(&format!("{deep}package.json"), b"{\"name\":\"p\"}");
    let manifests = collect_manifests(dir.path()).expect("manifests");
    let start = std::time::Instant::now();
    let r = introspect_manifests(dir.path(), &manifests);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    let member = format!(".\t{}\tp\t", deep.trim_end_matches('/'));
    assert!(r.js_workspaces.iter().any(|l| l.starts_with(&member)));
}

/// Each glob that matches a package copied its whole package.json again.
#[test]
fn a_package_of_several_globs_is_one_member() {
    let dir = TempDir::new();
    dir.write("package.json", b"{\"workspaces\":[\"a\",\"a\",\"*\"]}");
    dir.write("a/package.json", b"{\"name\":\"p\"}");
    let manifests = collect_manifests(dir.path()).expect("manifests");
    let r = introspect_manifests(dir.path(), &manifests);
    let members: Vec<&String> = (r.js_workspaces.iter())
        .filter(|l| l.starts_with(".\ta\tp\t"))
        .collect();
    assert_eq!(members.len(), 1, "{members:?}");
}
