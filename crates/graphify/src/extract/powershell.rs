//! Port of upstream `extractors/powershell.py` (0.9.134): functions, classes, methods, enums,
//! `using` / `Import-Module` / dot-source imports and calls of a `.ps1` or `.psm1` file, and the
//! module dependencies of a `.psd1` manifest.
//!
//! PowerShell ignores case, so ids are plain (`Get-Data` and `get-data` are one function).

use crate::fasthash::{HashMap, HashSet};
use std::rc::Rc;

use arborist::Node;
use gostd::strings::{to_lower, trim_space};

use super::builder::{Builder, line, node_text, parse_root, walk};
use super::extract::{Def, Result};
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Relation};

/// Commands that are no call.
const SKIP: [&str; 22] = [
    "using",
    "return",
    "if",
    "else",
    "elseif",
    "foreach",
    "for",
    "while",
    "do",
    "switch",
    "try",
    "catch",
    "finally",
    "throw",
    "break",
    "continue",
    "exit",
    "param",
    "begin",
    "process",
    "end",
    "import-module",
];

/// File-scope advanced-function blocks parse as commands; their `{ }` holds declarations.
const NAMED_BLOCKS: [&str; 5] = ["begin", "process", "end", "dynamicparam", "clean"];

fn child<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    children(n).find(|c| c.kind() == kind)
}

/// In one read: `Node::child(i)` reads the siblings before it again.
fn children<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out.into_iter()
}

/// `name` without a leading `global:`, `local:`, `script:` or `private:`, when a name follows:
/// `function script:Foo` declares `Foo`. Any other prefix (`env:`) stays.
fn unscoped(name: &str) -> &str {
    match name.split_once(':') {
        Some((scope, rest))
            if !rest.is_empty()
                && ["global", "local", "script", "private"]
                    .iter()
                    .any(|s| scope.eq_ignore_ascii_case(s)) =>
        {
            rest
        }
        _ => name,
    }
}

fn is_global(name: &str) -> bool {
    name.get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("global:"))
}

/// The lowercased names of the script-scope functions of the file level: not those a function,
/// class or script block declares, which a bare call at file level cannot reach.
fn file_level_names(root: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    walk(Some(root), |n| match n.kind() {
        "function_statement" => {
            if let Some(name) = child(n, "function_name") {
                let name = node_text(name, src);
                if !is_global(&name) {
                    out.insert(to_lower(unscoped(&name)));
                }
            }
            false
        }
        "class_statement" => false,
        "command" => child(n, "command_name")
            .is_some_and(|c| NAMED_BLOCKS.contains(&to_lower(&node_text(c, src)).as_str())),
        _ => true,
    });
    out
}

fn body_of(n: Node<'_>) -> Option<Node<'_>> {
    let block = child(n, "script_block")?;
    Some(child(block, "script_block_body").unwrap_or(block))
}

/// The name in `[Name]`; `None` for an array or generic type.
fn type_name(n: Node<'_>, src: &[u8]) -> Option<String> {
    let spec = child(child(n, "type_literal")?, "type_spec")?;
    let id = child(child(spec, "type_name")?, "type_identifier")?;
    Some(node_text(id, src).into_owned())
}

/// `name` without its last extension.
fn no_ext(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i + 1 < name.len() => &name[..i],
        _ => name,
    }
}

fn last_segment(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or_default()
}

/// A reference or supertype, resolved once every type of the file is known.
struct Ref {
    from: String,
    name: String,
    relation: &'static str,
    context: &'static str,
    loc: Loc,
}

#[derive(Default)]
struct Decls<'t> {
    /// (caller, body, class of the method)
    bodies: Vec<(String, Node<'t>, Option<String>)>,
    /// Lowercased class name -> the id of each declaration.
    class_ids: HashMap<String, Vec<String>>,
    class_names: HashMap<String, String>,
    methods: HashMap<String, HashMap<String, String>>,
    /// The id of a class or enum name -> as declared.
    types: HashMap<String, String>,
    refs: Vec<Ref>,
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_powershell(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::powershell::language(), |root| {
        let mut b = Builder::new(rel);
        // `Build-Docs.ps1 -Force` runs the script.
        b.res.defs.push(Def {
            id: (&b.file_id).into(),
            name: gostd::filepath::base(rel).into(),
            file: rel.into(),
            ..Def::default()
        });
        let mut d = Decls::default();
        declare(&mut b, &mut d, root, src);

        for r in std::mem::take(&mut d.refs) {
            // A type of the file as declared, any other as the file first writes it.
            let name = (d.types.entry(make_id(&[&r.name]))).or_insert_with(|| r.name.clone());
            b.ref_(&r.from, name, r.relation, false, r.loc);
            if let Some(t) = b.res.type_refs.last_mut() {
                t.context = r.context.into();
            }
        }

        let labels: HashMap<String, String> = (b.res.nodes.iter())
            .map(|n| {
                let name = n.label.trim_matches(['(', ')']).trim_start_matches('.');
                (to_lower(name), n.id.to_string())
            })
            .collect();
        let mut seen = HashSet::default();
        let file_id = b.file_id.clone();
        for (caller, body, class) in &d.bodies {
            calls(
                &mut b,
                &d,
                &labels,
                &mut seen,
                *body,
                caller,
                class.as_deref(),
                src,
            );
        }
        calls(&mut b, &d, &labels, &mut seen, root, &file_id, None, src);
        b.res
    })
}

/// A function or class the walk is in.
struct Scope {
    end: u32,
    /// The part the walk reads: the body of a function, all of a class.
    part: (u32, u32),
    class: Option<Rc<str>>,
}

/// The declarations and imports of the file. One walk, no recursion: functions nest without limit.
fn declare<'t>(b: &mut Builder, d: &mut Decls<'t>, root: Node<'t>, src: &[u8]) {
    let mut scopes: Vec<Scope> = Vec::new();
    let script_names = file_level_names(root, src);
    walk(Some(root), |n| {
        let (start, end) = (n.start_byte(), n.end_byte());
        while scopes.last().is_some_and(|s| s.end <= start) {
            scopes.pop();
        }
        let mut class = None;
        if let Some(s) = scopes.last() {
            if end <= s.part.0 || start >= s.part.1 {
                return false;
            }
            class = s.class.clone();
        }
        match n.kind() {
            "function_statement" => {
                let Some(name) = child(n, "function_name") else {
                    return false;
                };
                let written = node_text(name, src);
                let mut name = unscoped(&written);
                // `function global:Foo` beside a script-scope `Foo` is a function of its own.
                if is_global(&written) && script_names.contains(&to_lower(name)) {
                    name = &written;
                }
                let id = b.plain_id(&[name]);
                b.def(&id, name, &format!("{name}()"), line(n));
                let Some(body) = body_of(n) else {
                    return false;
                };
                d.bodies.push((id, body, None));
                scopes.push(Scope {
                    end,
                    part: (body.start_byte(), body.end_byte()),
                    class,
                });
                true
            }
            "enum_statement" => {
                let Some(name) = child(n, "simple_name") else {
                    return false;
                };
                let name = node_text(name, src);
                let id = b.plain_id(&[&name]);
                d.types
                    .entry(make_id(&[&name]))
                    .or_insert_with(|| name.to_string());
                b.def(&id, &name, &name, line(n));
                for m in children(n).filter(|c| c.kind() == "enum_member") {
                    if let Some(member) = child(m, "simple_name") {
                        b.enum_member(&id, &node_text(member, src), line(m), false, false);
                    }
                }
                false
            }
            "class_statement" => {
                let Some(name) = child(n, "simple_name") else {
                    return false;
                };
                let name = node_text(name, src);
                let id = b.plain_id(&[&name]);
                let lower = to_lower(&name);
                d.class_ids
                    .entry(lower.clone())
                    .or_default()
                    .push(id.clone());
                d.class_names.insert(id.clone(), lower.clone());
                d.types
                    .entry(make_id(&[&name]))
                    .or_insert_with(|| name.to_string());
                b.def(&id, &name, &name, line(n));
                // The first base is the superclass, the rest are interfaces.
                let bases = children(n)
                    .skip_while(|c| c.kind() != ":")
                    .filter(|c| c.kind() == "simple_name");
                for (i, base) in bases.enumerate() {
                    d.refs.push(Ref {
                        from: id.clone(),
                        name: node_text(base, src).into_owned(),
                        relation: if i == 0 { "inherits" } else { "implements" },
                        context: "",
                        loc: line(n),
                    });
                }
                scopes.push(Scope {
                    end,
                    part: (start, end),
                    class: Some(id.into()),
                });
                true
            }
            "class_property_definition" if class.is_some() => {
                if let (Some(class), Some(name)) = (class, type_name(n, src)) {
                    d.refs.push(Ref {
                        from: class.to_string(),
                        name,
                        relation: "references",
                        context: "field",
                        loc: line(n),
                    });
                }
                false
            }
            "class_method_definition" => {
                method(b, d, n, class.as_deref(), src);
                false
            }
            "command" => command(b, n, src),
            _ => true,
        }
    });
}

fn method<'t>(b: &mut Builder, d: &mut Decls<'t>, n: Node<'t>, class: Option<&str>, src: &[u8]) {
    let Some(name) = child(n, "simple_name") else {
        return;
    };
    let name = node_text(name, src);
    let id = match class {
        Some(class) => {
            let id = make_id(&[class, &name]);
            b.add_node(&id, &format!(".{name}()"), line(n));
            b.res.edges.push(Edge {
                source: class.into(),
                target: (&id).into(),
                relation: Relation::METHOD,
                confidence: Confidence::EXTRACTED,
                source_file: b.src,
                source_location: line(n),
                ..Edge::default()
            });
            b.res.defs.push(Def {
                id: (&id).into(),
                name: (&*name).into(),
                file: (&b.file).into(),
                ..Def::default()
            });
            d.methods
                .entry(class.to_string())
                .or_default()
                .insert(to_lower(&name), id.clone());
            id
        }
        None => {
            let id = b.plain_id(&[&name]);
            b.def(&id, &name, &format!("{name}()"), line(n));
            id
        }
    };
    let mut refer = |name: Option<String>, context, loc| {
        if let Some(name) = name {
            d.refs.push(Ref {
                from: id.clone(),
                name,
                relation: "references",
                context,
                loc,
            });
        }
    };
    refer(type_name(n, src), "return_type", line(n));
    if let Some(params) = child(n, "class_method_parameter_list") {
        for p in children(params).filter(|p| p.kind() == "class_method_parameter") {
            refer(type_name(p, src), "parameter_type", line(p));
        }
    }
    if let Some(body) = body_of(n) {
        d.bodies.push((id, body, class.map(str::to_string)));
    }
}

/// The import a command makes, if any; whether the walk goes into it.
fn command(b: &mut Builder, n: Node<'_>, src: &[u8]) -> bool {
    // Dot-sourcing: `. ./Shared.psm1`, `. "$PSScriptRoot\x.ps1"`.
    if child(n, "command_invokation_operator")
        .is_some_and(|op| trim_space(&node_text(op, src)) == ".")
    {
        let path = child(n, "command_name_expr").and_then(|e| {
            children(e).find(|c| {
                matches!(
                    c.kind(),
                    "command_name" | "path_command_name" | "string_literal"
                )
            })
        });
        if let Some(path) = path {
            let text = node_text(path, src);
            let raw = trim_space(&text).trim_matches(['\'', '"']);
            let stem = no_ext(raw.trim_start_matches(['.', '/', '\\']));
            b.imp(last_segment(stem), line(n));
        }
        return false;
    }
    let Some(name) = child(n, "command_name") else {
        return false;
    };
    let name = to_lower(&node_text(name, src));
    let elements = || {
        children(n)
            .filter(|c| c.kind() == "command_elements")
            .flat_map(children)
    };
    match name.as_str() {
        "using" => {
            let tokens: Vec<_> = elements()
                .filter(|e| e.kind() == "generic_token")
                .map(|e| node_text(e, src))
                .collect();
            let raw = tokens
                .iter()
                .rfind(|t| !["namespace", "module", "assembly"].contains(&to_lower(t).as_str()));
            if let Some(raw) = raw {
                let module = if tokens[0].eq_ignore_ascii_case("namespace") {
                    raw.rsplit('.').next().unwrap_or_default()
                } else {
                    // Only a module or assembly extension: `Az.Accounts` keeps its name.
                    let known = raw.rsplit_once('.').filter(|(_, ext)| {
                        ["psm1", "psd1", "ps1", "dll", "exe"].contains(&to_lower(ext).as_str())
                    });
                    last_segment(known.map_or(raw, |(stem, _)| stem))
                };
                b.imp(module, line(n));
            }
        }
        "import-module" => {
            // The first bare word, or the one after `-Name`.
            let mut module = None;
            let mut expect_name = false;
            for e in elements() {
                if e.kind() == "command_parameter" {
                    let p = to_lower(node_text(e, src).trim_start_matches('-'));
                    expect_name = p == "name" || p == "n";
                } else if e.kind() == "generic_token" && (module.is_none() || expect_name) {
                    module = Some(node_text(e, src));
                    expect_name = false;
                }
            }
            if let Some(module) = module {
                b.imp(last_segment(no_ext(&module)), line(n));
            }
        }
        name => return NAMED_BLOCKS.contains(&name),
    }
    false
}

/// The calls under `body`, made by `caller`; `class` is the class of a method.
#[allow(clippy::too_many_arguments)]
fn calls(
    b: &mut Builder,
    d: &Decls<'_>,
    labels: &HashMap<String, String>,
    seen: &mut HashSet<(String, String)>,
    body: Node<'_>,
    caller: &str,
    class: Option<&str>,
    src: &[u8],
) {
    let mut edge = |b: &mut Builder, target: &str, loc: Loc| {
        if seen.insert((caller.to_string(), target.to_string())) {
            b.res.edges.push(Edge {
                source: caller.into(),
                target: target.into(),
                relation: Relation::CALLS,
                confidence: Confidence::EXTRACTED,
                source_file: b.src,
                source_location: loc,
                ..Edge::default()
            });
        }
    };
    walk(Some(body), |n| {
        match n.kind() {
            "function_statement" | "class_statement" => return false,
            "command" => {
                if let Some(name) = child(n, "command_name") {
                    let name = node_text(name, src);
                    let bare = unscoped(&name);
                    let lower = to_lower(bare);
                    if !SKIP.contains(&lower.as_str()) {
                        // `global:Foo` reaches a `global:Foo` kept as a node of its own.
                        match labels.get(&to_lower(&name)).or_else(|| labels.get(&lower)) {
                            Some(t) if t != caller => edge(b, t, line(n)),
                            Some(_) => {}
                            None => b.call(caller, bare, line(n)),
                        }
                    }
                }
            }
            // `$this.M()` and `[Class]::M()`. A method call on any other receiver binds nothing.
            "invokation_expression" => {
                let target = (|| {
                    let member = child(n, "member_name")?;
                    let receiver = n.child(0)?;
                    let owner = match (receiver.kind(), n.child(1)?.kind()) {
                        ("variable", ".")
                            if node_text(receiver, src).eq_ignore_ascii_case("$this") =>
                        {
                            let class = class?;
                            let name = d.class_names.get(class)?;
                            (d.class_ids.get(name)?.len() == 1).then_some(class)?
                        }
                        ("type_literal", "::") if !receiver.has_error() => {
                            let text = node_text(receiver, src);
                            let name = to_lower(trim_space(text.get(1..text.len() - 1)?));
                            match d.class_ids.get(&name)?.as_slice() {
                                [one] => one.as_str(),
                                _ => return None,
                            }
                        }
                        _ => return None,
                    };
                    let literal = member.named_child_count() == 1
                        && member.named_child(0)?.kind() == "simple_name";
                    let name = to_lower(&node_text(member, src));
                    d.methods.get(owner)?.get(&name).filter(|_| literal)
                })();
                if let Some(t) = target.filter(|t| *t != caller) {
                    edge(b, t, line(n));
                }
            }
            _ => {}
        }
        true
    });
}

/// The `string_literal`s under `n`, unquoted; `keys` false leaves out those of a hash entry.
fn strings(n: Node<'_>, keys: bool, src: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    walk(Some(n), |c| match c.kind() {
        "string_literal" => {
            out.push(node_text(c, src).trim_matches(['\'', '"']).to_string());
            false
        }
        "hash_entry" => keys,
        _ => true,
    });
    out
}

/// The imports of a module manifest: `RootModule`, `NestedModules` and `RequiredModules`, the
/// last as names or `@{ ModuleName = ... }`.
pub(crate) fn extract_powershell_manifest(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::powershell::language(), |root| {
        let mut b = Builder::new(rel);
        walk(Some(root), |n| {
            if n.kind() != "hash_entry" {
                return true;
            }
            let (Some(key), Some(value)) = (child(n, "key_expression"), child(n, "pipeline"))
            else {
                return false;
            };
            let names = match trim_space(&node_text(key, src)) {
                "RootModule" | "NestedModules" => strings(value, true, src),
                "RequiredModules" => {
                    let mut names = strings(value, false, src);
                    walk(Some(value), |e| {
                        if e.kind() != "hash_entry" {
                            return true;
                        }
                        if child(e, "key_expression")
                            .is_some_and(|k| trim_space(&node_text(k, src)) == "ModuleName")
                            && let Some(v) = child(e, "pipeline")
                        {
                            names.extend(strings(v, true, src));
                        }
                        false
                    });
                    names
                }
                _ => return false,
            };
            for name in names {
                b.imp(trim_space(no_ext(last_segment(&name))), line(n));
            }
            false
        });
        b.res
    })
}

#[cfg(test)]
#[path = "tests/powershell.rs"]
mod powershell_tests;
