//! D-483: the references of a Shopify theme's `.liquid` and page `.json` files, through the
//! binary.

mod common;

use common::{TempDir, ok_in, s};

const SECTION: &str = r#"{% render 'card' %}{% include "gone" %}
{% comment %}{% render 'skipped' %}{% endcomment %}
{{ 'base.js' | asset_url }} {{ 'a.b' | t }} {{ settings.color }} {{ section.settings.title }}
<my-el class="card"></my-el> {{ product.metafields.custom.size }}
{% content_for 'blocks' %}
{% liquid
  section 'other'
%}
{% schema %}
{"name":"t:names.main","settings":[{"type":"text","id":"title"}],"blocks":[{"type":"@theme"}],
 "enabled_on":{"templates":["index"]}}
{% endschema %}
"#;

fn graph(root: &TempDir) -> String {
    ok_in(root.path(), &["build", s(root.path())], &[]);
    std::fs::read_to_string(root.path().join("graphify-out/graph.json")).expect("graph.json")
}

/// The `(source, relation, target, confidence)` of every link.
fn links(graph: &str) -> Vec<String> {
    let links = &graph[graph.find("\"links\"").expect("links")..];
    links
        .split('{')
        .skip(1)
        .map(|l| {
            let field = |k: &str| {
                let at = l.find(&format!("\"{k}\":\"")).map(|i| i + k.len() + 4);
                at.map_or("", |i| &l[i..i + l[i..].find('"').unwrap_or(0)])
            };
            format!(
                "{} {} {} {}",
                field("source"),
                field("relation"),
                field("target"),
                field("confidence")
            )
        })
        .collect()
}

#[test]
fn liquid_theme_references() {
    let root = TempDir::new();
    root.write("sections/main.liquid", SECTION);
    root.write("sections/other.liquid", "");
    root.write("snippets/card.liquid", "{{ section.settings.title }}\n");
    root.write("blocks/text.liquid", "");
    root.write("assets/base.js", "export const a = 1;\n");
    root.write(
        "assets/el.js",
        "// customElements.define('no-el', X)\ncustomElements.define('my-el', X);\n",
    );
    root.write("assets/base.css", ".card { color: red }\n");
    root.write(
        "assets/dyn.js.liquid",
        "import a from './base';\nimport l from 'lodash';\nfunction f() { g(); }\nfunction g() { return {{ 1 }}; }\n",
    );
    root.write("locales/en.default.json", "/* c */ {\"a\": {\"b\": \"x\"}}");
    root.write(
        "locales/en.default.schema.json",
        "{\"names\": {\"main\": \"x\"}}",
    );
    root.write(
        "config/settings_schema.json",
        "[{\"settings\": [{\"type\": \"color\", \"id\": \"color\"}]}]",
    );
    root.write(
        ".shopify/metafields.json",
        "{\"product\": [{\"namespace\": \"custom\", \"key\": \"size\"}]}",
    );
    root.write(
        "templates/index.json",
        "{\"sections\": {\"a\": {\"type\": \"main\", \"blocks\": {\"b\": {\"type\": \"text\"}}}}}",
    );

    // Not a theme yet: file nodes alone.
    let out = graph(&root);
    assert!(
        !links(&out)
            .iter()
            .any(|l| l.starts_with("sections_main_liquid ")),
        "{out}"
    );

    // The theme marker alone re-extracts the cached files.
    root.write("layout/theme.liquid", "");
    let out = graph(&root);
    let got = links(&out);
    for want in [
        "sections_main_liquid imports snippets_card_liquid EXTRACTED",
        "sections_main_liquid imports ref_liquid_snippet_gone AMBIGUOUS",
        "sections_main_liquid imports sections_other_liquid EXTRACTED",
        "sections_main_liquid imports blocks_text_liquid INFERRED",
        "sections_main_liquid references assets_base_js EXTRACTED",
        "sections_main_liquid references liquid_t_a_b EXTRACTED",
        "sections_main_liquid references liquid_t_schema_names_main EXTRACTED",
        "sections_main_liquid references liquid_setting_color EXTRACTED",
        "sections_main_liquid references liquid_schema_setting_sections_main_liquid_section_title EXTRACTED",
        "snippets_card_liquid references liquid_schema_setting_sections_main_liquid_section_title INFERRED",
        "sections_main_liquid references liquid_ce_my_el EXTRACTED",
        "assets_el_js contains liquid_ce_my_el EXTRACTED",
        "sections_main_liquid references liquid_metafield_custom_size EXTRACTED",
        "liquid_metafield_custom_size references liquid_metafield_def_product_custom_size EXTRACTED",
        "sections_main_liquid references templates_index_json EXTRACTED",
        "templates_index_json imports sections_main_liquid EXTRACTED",
        "templates_index_json imports blocks_text_liquid EXTRACTED",
        "assets_dyn_js_liquid_f calls assets_dyn_js_liquid_g EXTRACTED",
        "assets_dyn_js_liquid imports_from assets_base_js EXTRACTED",
        "assets_dyn_js_liquid imports_from ref_lodash EXTRACTED",
    ] {
        assert!(got.iter().any(|l| l == want), "{want}: {got:#?}");
    }
    assert!(
        got.iter().any(|l| {
            l.starts_with("sections_main_liquid references css_selector_assets_base_css_card")
                && l.ends_with(" INFERRED")
        }),
        "{got:#?}"
    );
    assert!(
        !out.contains("skipped") && !out.contains("<no-el>"),
        "{out}"
    );

    // A target that appears clears its unresolved reference.
    root.write("snippets/gone.liquid", "");
    let out = graph(&root);
    assert!(!out.contains("ref_liquid_snippet_gone"), "{out}");
}

/// A theme folder linked out of the theme is neither indexed nor walked for the cache key.
#[cfg(unix)]
#[test]
fn liquid_linked_folder_outside() {
    let outside = TempDir::new();
    outside.write("x.js", "customElements.define('my-el', X);\n");
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    root.write(
        "sections/a.liquid",
        "<my-el></my-el>\n{% schema %}\n{% schema %}\n",
    );
    std::os::unix::fs::symlink(outside.path(), root.path().join("assets")).expect("symlink");
    let out = graph(&root);
    assert!(!out.contains("assets/x.js"), "{out}");
}

/// A fixed path that is a link out of the theme is not read.
#[cfg(unix)]
#[test]
fn liquid_linked_file_outside() {
    let outside = TempDir::new();
    outside.write(
        "schema.json",
        "[{\"settings\": [{\"type\": \"color\", \"id\": \"color\"}]}]",
    );
    outside.write(
        "meta.json",
        "{\"product\": [{\"namespace\": \"custom\", \"key\": \"size\", \"name\": \"SECRET\"}]}",
    );
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    root.write(
        "sections/a.liquid",
        "{{ settings.color }} {{ product.metafields.custom.size }}\n",
    );
    for (link, target) in [
        ("config/settings_schema.json", "schema.json"),
        (".shopify/metafields.json", "meta.json"),
    ] {
        let link = root.path().join(link);
        std::fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
        std::os::unix::fs::symlink(outside.path().join(target), link).expect("symlink");
    }
    let out = graph(&root);
    assert!(out.contains("ref_liquid_setting_settings_color"), "{out}");
    assert!(
        !out.contains("SECRET") && !out.contains("liquid_setting_color"),
        "{out}"
    );
}

/// A theme file over the read cap is not indexed.
#[test]
fn liquid_read_is_bounded() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    root.write("sections/a.liquid", "<big-el></big-el>\n");
    let pad = " ".repeat(8 * 1024 * 1024);
    root.write(
        "assets/big.js",
        &format!("customElements.define('big-el', X);\n{pad}"),
    );
    let out = graph(&root);
    assert!(out.contains("ref_liquid_custom_element_big_el"), "{out}");
}

/// Openers with no end are searched once each; every case here took minutes when quadratic.
#[test]
fn liquid_repeated_openers_are_linear() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    root.write("sections/a.liquid", "<x-y class=\"a\"></x-y>\n");
    root.write("sections/raw.liquid", &"{%raw%}".repeat(60_000));
    let js = "{%javascript%}".repeat(20_000);
    root.write("snippets/js.liquid", &format!("customElements {js}"));
    let css = "{%stylesheet%}".repeat(20_000);
    root.write("snippets/css.liquid", &format!("{css}{{%endstylesheet%}}"));
    let comments = "/*\"\"".repeat(200_000);
    root.write("templates/x.json", &comments);
    let body = format!("customElements {{%javascript%}}{comments}");
    root.write("snippets/noise.liquid", &body);
    let quotes = "\\\"".repeat(200_000);
    root.write("templates/y.json", &format!("\"{quotes}"));
    let start = std::time::Instant::now();
    graph(&root);
    assert!(start.elapsed().as_secs() < 90, "{:?}", start.elapsed());
}

/// Entries of one file are not looked up by rescanning it; every case here took minutes when
/// quadratic.
#[test]
fn liquid_many_entries_are_linear() {
    let root = TempDir::new();
    let each = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let list = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<Vec<_>>().join(",");
    root.write("layout/theme.liquid", "");
    let defines = each(40_000, &|i| format!("customElements.define('a-{i}',X);\n"));
    root.write("assets/app.js", &defines);
    let keys = list(60_000, &|_| "{\"key\":\"b\"}".to_string());
    let defs = list(20_000, &|i| {
        format!("{{\"namespace\":\"a\",\"key\":\"k{i}\"}}")
    });
    root.write(
        ".shopify/metafields.json",
        &format!("{{\"product\":[{keys},{defs}]}}"),
    );
    let locale = list(40_000, &|i| format!("\"k{i}\":\"v\""));
    root.write("locales/en.default.json", &format!("{{{locale}}}"));
    root.write("locales/en.default.schema.json", &format!("{{{locale}}}"));
    let ids = list(20_000, &|i| {
        format!("{{\"type\":\"text\",\"id\":\"s{i}\"}}")
    });
    root.write(
        "config/settings_schema.json",
        &format!("[{{\"settings\":[{ids}]}}]"),
    );
    let blocks = list(30_000, &|i| format!("{{\"type\":\"b{i}\"}}"));
    let names = list(30_000, &|i| format!("\"t:k{i}\""));
    let templates = list(30_000, &|i| format!("\"p{i}\""));
    root.write(
        "sections/a.liquid",
        &format!(
            "<x-y></x-y>\n{{% schema %}}\n{{\"blocks\":[{blocks}],\"names\":[{names}],\
             \"presets\":[{{\"blocks\":[{blocks}]}}],\
             \"enabled_on\":{{\"templates\":[{templates}]}}}}\n{{% endschema %}}\n"
        ),
    );
    let uses = each(20_000, &|i| {
        format!(" settings.s{i} x.metafields.a.k{i} 'k{i}'|t")
    });
    root.write("snippets/uses.liquid", &format!("{{{{{uses} }}}}"));
    let start = std::time::Instant::now();
    graph(&root);
    assert!(start.elapsed().as_secs() < 90, "{:?}", start.elapsed());
}

/// A lone quote or backtick, as in a regex literal, hides no comment after it.
#[test]
fn liquid_lone_quote_keeps_comments() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    root.write(
        "sections/a.liquid",
        "<old-a></old-a><old-b></old-b><old-c></old-c><new-el></new-el>\n",
    );
    root.write(
        "assets/a.js",
        "s.replace(/`/g, '');\n// customElements.define('old-a', A);\n\
         customElements.define('new-el', N);\n",
    );
    root.write(
        "assets/b.js",
        "s.replace(/'/g, '-'); /* disabled:\ncustomElements.define('old-b', B);\n*/\n",
    );
    root.write(
        "assets/c.js",
        "/\\\"/.test(x); // customElements.define('old-c', C);\n",
    );
    let out = graph(&root);
    for name in ["old_a", "old_b", "old_c"] {
        assert!(
            out.contains(&format!("ref_liquid_custom_element_{name}")),
            "{out}"
        );
    }
    assert!(!out.contains("ref_liquid_custom_element_new_el"), "{out}");
}

#[test]
fn liquid_update_drops_the_last_reference() {
    let root = TempDir::new();
    let full = "{% render 'x' %}{{ 'logo.png' | asset_url }}{{ 'a.b' | t }}\n\
{{ product.metafields.custom.size }}\n";
    root.write("layout/theme.liquid", full);
    root.write("snippets/x.liquid", "");
    root.write("assets/logo.png", "png");
    root.write("locales/en.default.json", "{\"a\": {\"b\": \"x\"}}");
    let defs = ".shopify/metafields.json";
    let size = "{\"product\": [{\"namespace\": \"custom\", \"key\": \"size\"}]}";
    root.write(defs, size);
    let update = || {
        ok_in(root.path(), &["update", s(root.path())], &[]);
        std::fs::read_to_string(root.path().join("graphify-out/graph.json")).expect("graph.json")
    };
    let out = graph(&root);
    for id in ["assets_logo_png", "liquid_t_a_b", "liquid_metafield_def_"] {
        assert!(out.contains(id), "{id}: {out}");
    }
    // One at a time: each drop must shrink the graph on its own.
    root.write(defs, "{}");
    let out = update();
    assert!(!out.contains("liquid_metafield_def_"), "{out}");
    let no_logo = full.replace("{{ 'logo.png' | asset_url }}", "");
    root.write("layout/theme.liquid", &no_logo);
    let out = update();
    assert!(!out.contains("assets_logo_png"), "{out}");
    root.write(
        "layout/theme.liquid",
        &no_logo.replace("{{ 'a.b' | t }}", ""),
    );
    let out = update();
    assert!(!out.contains("liquid_t_a_b"), "{out}");
}

#[test]
fn liquid_update_sees_a_theme_file_outside_the_walk() {
    let root = TempDir::new();
    root.write(
        "layout/theme.liquid",
        "{{ 'logo.png' | asset_url }} <my-el></my-el>\n",
    );
    root.write("assets/logo.png", "png");
    root.write(".gitignore", "assets/bundle.js\n");
    let update = || {
        let env = [("GRAPHIFY_MTIME_GRANULARITY_MS", "0")];
        let log = ok_in(root.path(), &["update", s(root.path())], &env);
        let graph = std::fs::read_to_string(root.path().join("graphify-out/graph.json"));
        (log.stdout, graph.expect("graph.json"))
    };
    let out = graph(&root);
    assert!(out.contains("assets_logo_png"), "{out}");
    update();
    let (log, _) = update();
    assert!(log.contains("(0 reparsed"), "{log}");
    let assets = root.path().join("assets");
    std::fs::rename(assets.join("logo.png"), assets.join("brand.png")).expect("rename");
    let (_, out) = update();
    assert!(!out.contains("assets_logo_png"), "{out}");
    update();
    assert!(update().0.contains("(0 reparsed"));
    root.write("assets/bundle.js", "customElements.define('my-el', X);\n");
    let (_, out) = update();
    assert!(out.contains("assets_bundle_js"), "{out}");
}

#[test]
fn js_liquid_named_imports() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    root.write("assets/helper.js", "export function h() {}\n");
    root.write(
        "assets/dyn.js.liquid",
        "import {h} from './helper';\nexport function run() {}\n",
    );
    root.write(
        "assets/user.js",
        "import {run} from './dyn.js.liquid';\nfunction z() { run(); }\n",
    );
    let out = links(&graph(&root));
    for link in [
        "assets_dyn_js_liquid imports assets_helper_js_h EXTRACTED",
        "assets_user_js_z calls assets_dyn_js_liquid_run EXTRACTED",
    ] {
        assert!(out.iter().any(|l| l == link), "{link}: {out:#?}");
    }
}

#[test]
fn liquid_update_drops_the_last_reference_to_an_uncollected_asset() {
    for asset in ["tokens.json", "package-lock.json", "LICENSE"] {
        let root = TempDir::new();
        let theme = format!("{{{{ '{asset}' | asset_url }}}}{{% render 'x' %}}\n");
        root.write("layout/theme.liquid", &theme);
        root.write("snippets/x.liquid", "");
        root.write(&format!("assets/{asset}"), "{}");
        let id = format!(
            "assets_{}",
            gostd::strings::to_lower(asset).replace(['.', '-'], "_")
        );
        let update = || {
            let env = [("GRAPHIFY_MTIME_GRANULARITY_MS", "0")];
            ok_in(root.path(), &["update", s(root.path())], &env);
            std::fs::read_to_string(root.path().join("graphify-out/graph.json")).expect("graph")
        };
        let out = update();
        assert!(out.contains(&id), "{id}: {out}");
        root.write("layout/theme.liquid", "{% render 'x' %}\n");
        let out = update();
        assert!(!out.contains(&id), "{id}: {out}");
    }
}
