//! Port of `ruby.go`: top-level methods, classes/modules (+ their methods), require-style
//! imports and call edges out of a .rb (or .rake) file. Top-level methods and classes/modules
//! become definitions; methods defined inside a class/module are nested under it. Calls are
//! recorded by the called method name and resolved against the corpus by `resolve`.
//!
//! Go keeps `rubyMethods` on its one `builder`; here it is a field of [`Rb`], beside a `Builder`.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::sync::OnceLock;

use arborist::Node;
use arborist_grammars::ruby;

use super::builder::{Builder, line, node_text, parse_root, recv_text, walk, walk_kinds};
use super::extract::{Def, Result};
use super::golang::field_text;
use super::lua::first_named;
use crate::langfamily;
use crate::model::{Confidence, Edge, Relation, file_of, rel};
use gostd::strings::{to_lower, trim_space};

/// Go `rubyMethodKinds` (`ruby.go:168`): the mask of `method`.
static RUBY_METHOD_KINDS: OnceLock<u32> = OnceLock::new();
/// Go `rubyLocalKinds` (`ruby.go:169`): the nodes that bind a local.
static RUBY_LOCAL_KINDS: OnceLock<u32> = OnceLock::new();
/// Go `rubyCallKinds` (`ruby.go:171`): `call` and `identifier`.
static RUBY_CALL_KINDS: OnceLock<u32> = OnceLock::new();

fn mask(m: &OnceLock<u32>) -> u32 {
    *m.get().expect("kinds::register_kinds was not called")
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let lang = ruby::language();
    RUBY_METHOD_KINDS.get_or_init(|| lang.kind_mask(&["method", "singleton_method"]));
    RUBY_LOCAL_KINDS.get_or_init(|| {
        lang.kind_mask(&[
            "assignment",
            "operator_assignment",
            "left_assignment_list",
            "block_parameters",
            "lambda_parameters",
            "exception_variable",
            "for",
        ])
    });
    RUBY_CALL_KINDS.get_or_init(|| lang.kind_mask(&["call", "identifier"]));
}

/// Go `rubyRequires`: the method names that act like imports; their first string argument
/// names the required file/library.
fn ruby_requires(name: &str) -> bool {
    matches!(name, "require" | "require_relative" | "load" | "autoload")
}

/// Go `extractRuby`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_ruby(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, ruby::language(), |root| {
        let mut ruby_methods = HashSet::default();
        let mut own = HashSet::default();
        let mut members = HashSet::default();
        walk_kinds(Some(root), mask(&RUBY_METHOD_KINDS), |nv| {
            let name = field_text(nv, "name", src);
            if let Some(t) = enclosing_type(nv) {
                members.insert(name.clone());
                own.insert((qualified_name(t, src), name.clone()));
            }
            ruby_methods.insert(name);
            true
        });
        let mut rb = Rb {
            b: Builder::new(rel),
            ruby_methods,
            own,
            members,
            ns: Vec::new(),
            singleton: false,
            module_fn: false,
            types: HashMap::default(),
        };
        rb.walk(root, None, false, src);
        rb.late_nodes(root, src);
        // D-1231: a script known by its shebang only: no extension tells that it is Ruby.
        if langfamily::of(rel) != "ruby" {
            rb.b.res.rb_unsafe.push(RB_SCRIPT.to_string());
        }
        if ruby_unsafe_file(root, src) {
            rb.b.res.rb_unsafe.push(String::new());
        }
        rb.b.res
    })
}

/// Go's `builder` with its Ruby field.
struct Rb {
    b: Builder,
    /// Go `rubyMethods`: method names defined in the file (bare self-sends).
    ruby_methods: HashSet<String>,
    /// (qualified name of the enclosing class or module, method name) of every def in it, so a
    /// reopened class has the methods of each of its bodies.
    own: HashSet<(String, String)>,
    /// Names that some class or module defines (the others are free functions of the file).
    members: HashSet<String>,
    /// Upstream `ruby_namespace`: the `::` segments of the enclosing classes and modules.
    ns: Vec<String>,
    /// Inside `class << self`: its methods are class methods.
    singleton: bool,
    /// Inside a module with `module_function` or `extend self`: its methods are called on it.
    module_fn: bool,
    /// The start byte of each class and module -> its node id and qualified name.
    types: HashMap<usize, (String, String)>,
}

/// The name of the class or module `t`, qualified as `ruby_type` does it.
fn qualified_name(t: Node<'_>, src: &[u8]) -> String {
    let outer = enclosing_type(t).map(|o| qualified_name(o, src));
    let name = ruby_name_node(t).map_or_else(Default::default, |x| node_text(x, src));
    outer.map_or_else(|| name.to_string(), |o| format!("{o}::{name}"))
}

/// The nearest class or module around `n`.
fn enclosing_type(n: Node<'_>) -> Option<Node<'_>> {
    let mut p = n.parent();
    while let Some(x) = p {
        if matches!(x.kind(), "class" | "module") {
            return Some(x);
        }
        p = x.parent();
    }
    None
}

/// The enclosing type of a member: its node id and its qualified name.
type Owner<'a> = Option<(&'a str, &'a str)>;

/// Upstream `config.name_field` with `name_fallback_child_types`: the `name` field, else the first
/// child that is a constant, a scope resolution or an identifier.
fn ruby_name_node(n: Node<'_>) -> Option<Node<'_>> {
    n.child_by_field_name("name").or_else(|| {
        (0..n.child_count())
            .filter_map(|i| n.child(i))
            .find(|c| matches!(c.kind(), "constant" | "scope_resolution" | "identifier"))
    })
}

/// Upstream `_find_body`: the `body` field, else the first `body_statement` child.
fn ruby_body(n: Node<'_>) -> Option<Node<'_>> {
    n.child_by_field_name("body").or_else(|| {
        (0..n.child_count())
            .filter_map(|i| n.child(i))
            .find(|c| c.kind() == "body_statement")
    })
}

impl Rb {
    /// Upstream `walk`: any node, at any depth (a def inside a block, an `unless` or a parse
    /// error is still a def). `top` is a direct child of the program or of a class body, where a
    /// `require` counts as an import.
    fn walk(&mut self, n: Node<'_>, owner: Owner<'_>, top: bool, src: &[u8]) {
        match n.kind() {
            "class" | "module" => return self.ruby_type(n, owner, src),
            "method" | "singleton_method" => return self.ruby_method(n, owner, src),
            // `class << self` keeps its methods on the lexical class.
            "singleton_class" if owner.is_some() => {
                if let Some(v) = n.child_by_field_name("value")
                    && node_text(v, src) == "self"
                    && let Some(body) = n.child_by_field_name("body")
                {
                    self.singleton = true;
                    for i in 0..body.child_count() {
                        if let Some(c) = body.child(i) {
                            self.walk(c, owner, false, src);
                        }
                    }
                    self.singleton = false;
                    return;
                }
            }
            "call" => {
                // require/include inside a class body still counts as a file import.
                if top {
                    ruby_require(&mut self.b, n, owner.map_or("", |o| o.0), src);
                }
                // `private def x`: the definition is an argument, still a class member.
                if owner.is_some()
                    && n.child_by_field_name("receiver").is_none()
                    && let Some(args) = n.child_by_field_name("arguments")
                    && (0..args.child_count())
                        .filter_map(|i| args.child(i))
                        .any(|d| matches!(d.kind(), "method" | "singleton_method"))
                {
                    for i in 0..n.child_count() {
                        let Some(c) = n.child(i) else {
                            continue;
                        };
                        if c == args {
                            for j in 0..args.child_count() {
                                if let Some(d) = args.child(j) {
                                    let o = matches!(d.kind(), "method" | "singleton_method")
                                        .then_some(owner)
                                        .flatten();
                                    self.walk(d, o, false, src);
                                }
                            }
                        } else {
                            self.walk(c, None, false, src);
                        }
                    }
                    return;
                }
            }
            _ => {}
        }
        let top = n.kind() == "program";
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i) {
                self.walk(c, None, top, src);
            }
        }
    }

    /// Go `rubyMethod` / the member branch of `rubyType`: a def, a member of `owner` when it has
    /// one. Upstream does not look inside the body for more defs.
    fn ruby_method(&mut self, n: Node<'_>, owner: Owner<'_>, src: &[u8]) {
        let name = ruby_name_node(n).map_or_else(String::new, |x| node_text(x, src).into_owned());
        if name.is_empty() {
            return;
        }
        let Some((type_id, type_name)) = owner else {
            let id = self.b.id(&[&name]);
            self.b.def(&id, &name, &format!("{name}()"), line(n));
            self.ruby_calls(ruby_body(n), &id, false, false, src);
            return;
        };
        let class_method = self.singleton || n.kind() == "singleton_method";
        let mid = self.b.id(&[type_name, &name]);
        self.b
            .add_node(&mid, &format!("{type_name}.{name}()"), line(n));
        self.b.res.edges.push(Edge {
            source: type_id.into(),
            target: (&mid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(n),
            ..Edge::default()
        });
        self.b.res.defs.push(Def {
            id: (&mid).into(),
            name: name.into(),
            file: (&self.b.file).into(),
            is_static: class_method || self.module_fn,
            ..Def::default()
        });
        self.ruby_calls(ruby_body(n), &mid, true, class_method, src);
    }

    /// Go `rubyType`: a class or module, qualified by the enclosing ones (`Rack::Auth`, and
    /// `module A::B` splits into the segments `A`, `B`), contained by its enclosing type or the
    /// file, and the members of its body.
    fn ruby_type(&mut self, n: Node<'_>, owner: Owner<'_>, src: &[u8]) {
        let Some(name_node) = ruby_name_node(n) else {
            return;
        };
        let segments: Vec<String> = node_text(name_node, src)
            .split("::")
            .map(str::to_string)
            .collect();
        let name = self
            .ns
            .iter()
            .chain(&segments)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("::");
        let type_id = self.b.id(&[&name]);
        self.types
            .insert(n.start_byte() as usize, (type_id.clone(), name.clone()));
        let bare = segments.last().map_or("", String::as_str);
        match owner {
            Some((parent_id, _)) if parent_id != type_id => {
                self.b.add_node(&type_id, &name, line(n));
                self.b.res.edges.push(Edge {
                    source: parent_id.into(),
                    target: (&type_id).into(),
                    relation: Relation::CONTAINS,
                    confidence: Confidence::EXTRACTED,
                    source_file: self.b.src,
                    source_location: line(n),
                    ..Edge::default()
                });
                self.b.res.defs.push(Def {
                    id: (&type_id).into(),
                    name: bare.into(),
                    file: (&self.b.file).into(),
                    ..Def::default()
                });
            }
            _ => self.b.def(&type_id, bare, &name, line(n)),
        }
        // The superclass lets an inherited self-send walk the chain.
        if let Some(sup) = n.child_by_field_name("superclass") {
            let sup_name = ruby_const_name(first_named(sup), src);
            self.b.ref_(&type_id, &sup_name, "inherits", false, line(n));
        }

        let Some(body) = ruby_body(n) else {
            return;
        };
        if (0..body.child_count())
            .filter_map(|i| body.child(i))
            .any(|s| {
                matches!(s.kind(), "alias" | "undef")
                    || s.kind() == "call"
                        && s.child_by_field_name("receiver").is_none()
                        && changes_lookup(&field_text(s, "method", src))
            })
        {
            self.b.res.rb_unsafe.push(type_id.clone());
        }
        // D-231: `include`/`extend`/`prepend <Const>` in the body, or in its `class << self`, mixes
        // the module in; resolve binds the full path lexically, as upstream.
        let sing = (0..body.child_count())
            .filter_map(|i| body.child(i))
            .filter(|c| {
                c.kind() == "singleton_class"
                    && c.child_by_field_name("value")
                        .is_some_and(|v| v.kind() == "self")
            })
            .filter_map(|c| c.child_by_field_name("body"));
        for b in std::iter::once(body).chain(sing) {
            for s in (0..b.child_count()).filter_map(|i| b.child(i)) {
                if s.kind() != "call"
                    || s.child_by_field_name("receiver").is_some()
                    || !s.child_by_field_name("method").is_some_and(|m| {
                        matches!(&*node_text(m, src), "include" | "extend" | "prepend")
                    })
                {
                    continue;
                }
                let Some(args) = s.child_by_field_name("arguments") else {
                    continue;
                };
                for a in (0..args.child_count()).filter_map(|i| args.child(i)) {
                    if matches!(a.kind(), "constant" | "scope_resolution") {
                        self.b
                            .type_ref(&type_id, &node_text(a, src), "mixes_in", line(s));
                    }
                }
            }
        }
        let depth = self.ns.len();
        self.ns.extend(segments);
        let module_fn = n.kind() == "module"
            && (0..body.child_count())
                .filter_map(|i| body.child(i))
                .any(|c| match c.kind() {
                    "identifier" => node_text(c, src) == "module_function",
                    "call" => match &*field_text(c, "method", src) {
                        "module_function" => true,
                        "extend" => {
                            field_text(c, "arguments", src).trim_matches(['(', ')']) == "self"
                        }
                        _ => false,
                    },
                    _ => false,
                });
        let outer_fn = std::mem::replace(&mut self.module_fn, module_fn);
        for i in 0..body.child_count() {
            if let Some(m) = body.child(i) {
                self.walk(m, Some((&type_id, &name)), true, src);
            }
        }
        self.module_fn = outer_fn;
        self.ns.truncate(depth);
    }

    /// D-266: a node per constant (`LIMIT = 5`) and `attr_*` name, `defines` from its class or
    /// module, else (a constant) from the file. Made after every other node of the file, so an id
    /// another one holds stays with it, and without a `Def`, so nothing binds to one by name. None
    /// for a script known only by its shebang: the lookups tell these nodes by the file extension.
    fn late_nodes(&mut self, root: Node<'_>, src: &[u8]) {
        if langfamily::of(&self.b.file) != "ruby" {
            return;
        }
        // the name's node, its text, `const` or `attr`, whether it holds a new class
        let mut found: Vec<(Node<'_>, String, &str, bool)> = Vec::new();
        walk(Some(root), |n| {
            match n.kind() {
                "method" | "singleton_method" => return false,
                "assignment" | "operator_assignment" => {
                    if let Some(l) = n.child_by_field_name("left") {
                        let class = n.kind() == "assignment" && makes_class(n, src);
                        let list = (0..l.named_child_count())
                            .filter_map(|i| l.named_child(i))
                            .filter(|_| l.kind() == "left_assignment_list");
                        for c in std::iter::once(l).chain(list) {
                            if c.kind() == "constant" {
                                found.push((c, node_text(c, src).into_owned(), "const", class));
                            }
                        }
                    }
                }
                "call"
                    if n.child_by_field_name("receiver").is_none()
                        && matches!(
                            &*field_text(n, "method", src),
                            "attr_reader" | "attr_writer" | "attr_accessor"
                        ) =>
                {
                    let args = n.child_by_field_name("arguments");
                    for a in args.into_iter().flat_map(|a| {
                        (0..a.named_child_count()).filter_map(move |i| a.named_child(i))
                    }) {
                        let t = node_text(a, src);
                        let name = match a.kind() {
                            "simple_symbol" => t.trim_start_matches(':'),
                            "string" => t.trim_matches(['"', '\'']),
                            _ => "",
                        };
                        if !name.is_empty() {
                            found.push((a, name.to_string(), "attr", false));
                        }
                    }
                }
                _ => {}
            }
            true
        });
        let mut labels: HashSet<String> = self
            .b
            .res
            .nodes
            .iter()
            .map(|n| n.label.to_string())
            .collect();
        for (n, name, kind, class) in found {
            let Some(at) = late_owner(n, kind == "attr", src) else {
                continue;
            };
            let (owner_id, owner) = match at {
                Some(t) => match self.types.get(&t) {
                    Some((id, name)) => (id.clone(), name.as_str()),
                    None => continue,
                },
                None => (self.b.file_id.clone(), ""),
            };
            // A new class is labelled as a class is.
            let path = [owner, &name].join(if owner.is_empty() { "" } else { "::" });
            let label = if class || owner.is_empty() {
                path.clone()
            } else {
                format!("{owner}.{name}")
            };
            // The class `Point` that reopens `Point = Struct.new`, and a `def name` beside
            // `attr_reader :name`, are that name's node already. A label that is the file's
            // name would pass for the file node.
            if labels.contains(&path)
                || labels.contains(&format!("{label}()"))
                || gostd::strings::equal_fold(&label, &gostd::path::base(&self.b.file))
                || !labels.insert(label.clone())
            {
                continue;
            }
            let plain = if owner.is_empty() {
                self.b.plain_id(&[&name])
            } else {
                self.b.plain_id(&[owner, &name])
            };
            let Some(id) = self.b.member_id(plain, kind) else {
                continue;
            };
            self.b.add_node(&id, &label, line(n));
            self.b.res.rust_only.push(id.clone());
            if class {
                self.b.res.rb_classes.push(id.clone());
            }
            self.b.res.edges.push(Edge {
                source: owner_id.into(),
                target: id.into(),
                relation: rel("defines"),
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: line(n),
                ..Edge::default()
            });
        }
    }

    /// Go `rubyCalls`: walks a method body and records each call site. `in_type`: the method is
    /// a member of a class or module; `class_method`: it is a class method, whose receiver-less call
    /// of a name this file does not define is not bound (upstream never crosses the method kind,
    /// and the name alone cannot tell the kind of a definition in another file).
    fn ruby_calls(
        &mut self,
        body: Option<Node<'_>>,
        caller_id: &str,
        in_type: bool,
        class_method: bool,
        src: &[u8],
    ) {
        let Some(body) = body else {
            return;
        };
        // Parameters and assigned locals shadow same-named methods.
        let mut locals: HashSet<String> = HashSet::default();
        if let Some(m) = body.parent() {
            add_idents(m.child_by_field_name("parameters"), src, &mut locals);
        }
        // D-1231: the class of a local whose every binding is `K.new` of one `K`.
        let mut types: HashMap<String, Option<String>> =
            locals.iter().map(|l| (l.clone(), None)).collect();
        walk_kinds(Some(body), mask(&RUBY_LOCAL_KINDS), |c| {
            match c.kind() {
                "assignment" | "operator_assignment" => {
                    if let Some(l) = c.child_by_field_name("left")
                        && l.kind() == "identifier"
                    {
                        let name = node_text(l, src).into_owned();
                        let class = (c.kind() == "assignment")
                            .then(|| c.child_by_field_name("right"))
                            .flatten()
                            .and_then(|r| ruby_new_class(r, src));
                        let t = types.entry(name.clone()).or_insert_with(|| class.clone());
                        if *t != class {
                            *t = None;
                        }
                        locals.insert(name);
                    }
                }
                "left_assignment_list"
                | "block_parameters"
                | "lambda_parameters"
                | "exception_variable" => {
                    add_idents(Some(c), src, &mut locals);
                    let mut bound = HashSet::default();
                    add_idents(Some(c), src, &mut bound);
                    types.extend(bound.into_iter().map(|l| (l, None)));
                }
                "for" => {
                    let mut bound = HashSet::default();
                    add_idents(c.child_by_field_name("pattern"), src, &mut bound);
                    types.extend(bound.iter().map(|l| (l.clone(), None)));
                    locals.extend(bound);
                }
                _ => {}
            }
            true
        });
        let around = body.parent().and_then(enclosing_type);
        let own_class = !class_method && around.is_some_and(|t| t.kind() == "class");
        let own_type = around.map(|t| qualified_name(t, src));
        let b = &mut self.b;
        let ruby_methods = &self.ruby_methods;
        let own = &self.own;
        let members = &self.members;
        walk_kinds(Some(body), mask(&RUBY_CALL_KINDS), |c| {
            match c.kind() {
                "call" => {
                    let bare = c.child_by_field_name("receiver").is_none();
                    let foreign = c
                        .child_by_field_name("method")
                        .is_some_and(|m| !ruby_methods.contains(&*node_text(m, src)));
                    if !(class_method && bare && foreign) {
                        match c.child_by_field_name("method") {
                            // A receiver-less call of a method the caller's own class defines
                            // binds there, even when a subclass overrides it.
                            Some(m)
                                if own_type.as_ref().is_some_and(|t| {
                                    in_type
                                        && bare
                                        && matches!(m.kind(), "identifier" | "constant")
                                        && own
                                            .contains(&(t.clone(), node_text(m, src).into_owned()))
                                }) =>
                            {
                                b.call_recv(caller_id, &node_text(m, src), "self", line(c));
                            }
                            _ => ruby_record_call(b, c, caller_id, &types, own_class, src),
                        }
                    }
                }
                // Paren-less self-send parses as a bare identifier, unless it is the method or
                // receiver of a call.
                "identifier" if !c.parent().is_some_and(|p| ruby_call_part(p, c)) => {
                    let name = node_text(c, src);
                    if ruby_methods.contains(&*name) && !locals.contains(&*name) {
                        // Inside a class it binds to that class, not by bare name, unless
                        // only a free function of the file has the name.
                        if in_type && members.contains(&*name) {
                            b.call_recv(caller_id, &name, "self", line(c));
                        } else {
                            b.call(caller_id, &name, line(c));
                        }
                    }
                }
                _ => {}
            }
            true
        });
    }
}

/// Upstream `_RUBY_CLASS_FACTORIES`: whether the assignment `n` gives its constant a class made by
/// `Struct.new`, `Class.new` or `Data.define`.
fn makes_class(n: Node<'_>, src: &[u8]) -> bool {
    n.child_by_field_name("right")
        .filter(|r| r.kind() == "call")
        .is_some_and(|r| {
            matches!(
                (
                    &*field_text(r, "receiver", src),
                    &*field_text(r, "method", src)
                ),
                ("Struct" | "Class", "new") | ("Data", "define")
            )
        })
}

/// The class or module (its start byte) a constant or an `attr_*` name at `n` belongs to,
/// `Some(None)` for a constant of the file, `None` for no node: a constant of a singleton class, an
/// `attr_*` in a block (of another class) or of the file, and anything in a parse error.
fn late_owner(n: Node<'_>, attr: bool, src: &[u8]) -> Option<Option<usize>> {
    let mut p = n.parent();
    while let Some(x) = p {
        match x.kind() {
            "class" | "module" => return Some(Some(x.start_byte() as usize)),
            "ERROR" => return None,
            "block" | "do_block" | "lambda" if attr => return None,
            "singleton_class" if !attr || field_text(x, "value", src) != "self" => return None,
            _ => {}
        }
        p = x.parent();
    }
    (!attr).then_some(None)
}

/// Go `rubyCalls`' `addIdents` (and its parameters walk): every identifier under `n`.
fn add_idents(n: Option<Node<'_>>, src: &[u8], locals: &mut HashSet<String>) {
    walk(n, |c| {
        if c.kind() == "identifier" {
            locals.insert(node_text(c, src).into_owned());
        }
        true
    });
}

/// Go `rubyRequire`: `require 'x'` / `require_relative 'x'` record the quoted path as the import
/// spec. If `caller_id` is non-empty, a non-require call is a call site (a call in a class body).
fn ruby_require(b: &mut Builder, n: Node<'_>, caller_id: &str, src: &[u8]) {
    let Some(method) = n.child_by_field_name("method") else {
        return;
    };
    let name = node_text(method, src);
    if ruby_requires(&name) {
        let spec = ruby_first_string_arg(n, src);
        if name == "require_relative" {
            b.imp_rel(&spec, line(n));
        } else {
            b.imp(&spec, line(n));
        }
        return;
    }
    // #928: `include Mod` in a class body is `Module#include` (D-231), no method of the corpus.
    let mixin = matches!(&*name, "include" | "extend" | "prepend")
        && n.child_by_field_name("receiver").is_none();
    if !caller_id.is_empty() && !mixin {
        ruby_record_call(b, n, caller_id, &HashMap::default(), false, src);
    }
}

/// D-231: the Ruby classes and modules of the corpus by their `::` path (upstream
/// `fq_label_map` / `last_segment_map`), for `include`/`extend`/`prepend`.
#[derive(Default)]
pub(crate) struct RbConsts {
    label: HashMap<String, String>,
    fq: HashMap<Vec<String>, Vec<String>>,
    last: HashMap<String, Vec<String>>,
    /// (source, target) of every edge of a Ruby file: upstream draws no mixin over one.
    pairs: HashSet<(String, String)>,
}

/// Upstream `_BARE_CONST_RE`: `A::B`, each segment a capitalised constant.
fn is_const(l: &str) -> bool {
    l.split("::").all(|s| {
        s.starts_with(|ch: char| ch.is_ascii_uppercase())
            && s.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

/// Upstream `_segment_path`: the lower-case `::` segments of a name.
fn rb_segments(s: &str) -> Vec<String> {
    s.split("::")
        .map(trim_space)
        .filter(|x| !x.is_empty())
        .map(to_lower)
        .collect()
}

impl RbConsts {
    pub(crate) fn new(results: &[Cow<'_, Result>]) -> Self {
        let mut c = RbConsts::default();
        for r in results.iter().filter(|r| langfamily::of(&r.file) == "ruby") {
            for e in &r.edges {
                c.pairs.insert((e.source.to_string(), e.target.to_string()));
            }
            // A constant is no module (D-266).
            let consts: HashSet<&str> = r.rust_only.iter().map(String::as_str).collect();
            for n in
                (r.nodes.iter()).filter(|n| is_const(&n.label) && !consts.contains(n.id.as_str()))
            {
                let segs = rb_segments(&n.label);
                let Some(last) = segs.last() else {
                    continue;
                };
                c.label.insert(n.id.to_string(), n.label.to_string());
                let v = c.last.entry(last.clone()).or_default();
                if !v.iter().any(|x| n.id == *x) {
                    v.push(n.id.to_string());
                }
                let v = c.fq.entry(segs).or_default();
                if !v.iter().any(|x| n.id == *x) {
                    v.push(n.id.to_string());
                }
            }
        }
        c
    }

    /// The module `name` mixed into `from`: under each enclosing scope of `from`, innermost
    /// first, then top level (`::Name` only there); else the one corpus module with that last
    /// segment, for a bare name. A tie at any step binds nothing.
    pub(crate) fn mixin(&self, from: &str, name: &str) -> Option<String> {
        let absolute = name.starts_with("::");
        let refs = rb_segments(name);
        let scope = if absolute {
            Vec::new()
        } else {
            rb_segments(self.label.get(from).map_or("", String::as_str))
        };
        let mut tgt = None;
        for i in (0..=scope.len()).rev() {
            let key: Vec<String> = scope[..i].iter().chain(&refs).cloned().collect();
            match self.fq.get(&key).map_or(&[][..], Vec::as_slice) {
                [one] => {
                    tgt = Some(one.clone());
                    break;
                }
                [] => {}
                _ => break,
            }
        }
        if tgt.is_none()
            && !absolute
            && let [one] = refs.as_slice()
            && let Some([id]) = self.last.get(one).map(Vec::as_slice)
        {
            tgt = Some(id.clone());
        }
        tgt.filter(|t| t != from && !self.pairs.contains(&(from.to_string(), t.clone())))
    }
}

/// D-1231: (class, name) to the methods, and whether an instance and whether the class answers.
type Typed<'a> = HashMap<(&'a str, &'a str), Vec<(&'a str, bool, bool)>>;

/// D-266: `Repo.new` in a method or function is a call of the class `Repo` (upstream
/// `ruby_resolution.py`): the one class of the corpus whose path is, or ends with, the written
/// one (`::Repo` is it). None or several bind nothing, nor does one in a namespace that does not
/// enclose the caller: a bare `File` is Ruby's own, not `Rack::File`, but inside `Rack`. In
/// `class Rack::Request` only that class encloses it, not `Rack` (`Module.nesting`, #928).
/// #928: `App::Utils.clean` is likewise a call of the class or module method `clean` of the one
/// path found; a method that only an instance has gives no edge.
/// D-1231 (#996): `K.new.m` and `x.m` after `x = K.new` call the instance method `m` of that one
/// class or of its bases, `self.class.m` the singleton method `m` of the caller's class or of its
/// bases; `supers` and `open_super` are the `inherits` edges of the corpus.
pub(crate) fn ruby_const_calls(
    results: &[Cow<'_, Result>],
    supers: &std::collections::HashMap<String, Vec<String>, impl std::hash::BuildHasher>,
    open_super: &std::collections::HashSet<String, impl std::hash::BuildHasher>,
) -> Vec<Edge> {
    let ruby = || {
        results.iter().filter(|r| {
            langfamily::of(&r.file) == "ruby" || r.rb_unsafe.iter().any(|u| u == RB_SCRIPT)
        })
    };
    // last segment -> (path, id) of each class
    let mut classes: HashMap<&str, Vec<(&str, &str)>> = HashMap::default();
    for r in ruby() {
        let mut consts: HashSet<&str> = r.rust_only.iter().map(String::as_str).collect();
        for id in &r.rb_classes {
            consts.remove(id.as_str());
        }
        for n in (r.nodes.iter()).filter(|n| is_const(&n.label) && !consts.contains(n.id.as_str()))
        {
            let last = n.label.rsplit("::").next().unwrap_or_default();
            let v = classes.entry(last).or_default();
            if !v.contains(&(&n.label, &n.id)) {
                v.push((&n.label, &n.id));
            }
        }
    }
    // (class or module, name) -> the method it is called on for
    let mut methods: HashMap<(&str, &str), &str> = HashMap::default();
    for r in ruby() {
        let fns: HashMap<&str, &str> = (r.defs.iter().filter(|d| d.is_static))
            .map(|d| (d.id.as_str(), d.name.as_str()))
            .collect();
        for e in r.edges.iter().filter(|e| e.relation == Relation::METHOD) {
            if let Some(name) = fns.get(e.target.as_str()) {
                methods.insert((&e.source, name), &e.target);
            }
        }
    }
    let mut typed: Typed<'_> = HashMap::default();
    let mut label_of: HashMap<&str, &str> = HashMap::default();
    // path -> its nodes: one, or one per file that reopens it.
    let mut by_path: HashMap<&str, Vec<&str>> = HashMap::default();
    let mut unsafe_types: HashSet<&str> = HashSet::default();
    for r in ruby() {
        unsafe_types.extend(r.rb_unsafe.iter().map(String::as_str));
        let mut kinds: HashMap<&str, (&str, bool, bool)> = HashMap::default();
        for d in &r.defs {
            let k = kinds
                .entry(d.id.as_str())
                .or_insert((&d.name, false, false));
            k.1 |= !d.is_static;
            k.2 |= d.is_static;
        }
        for e in r.edges.iter().filter(|e| e.relation == Relation::METHOD) {
            if let Some(&(name, inst, stat)) = kinds.get(e.target.as_str()) {
                let v = typed.entry((&e.source, name)).or_default();
                v.push((&e.target, inst, stat));
            }
        }
    }
    // A factory class (`Struct.new`, `Class.new`) has its block's defs as functions of the file
    // (D-191) and no base: the one def of the name in its file answers. So for any class that a
    // script without the extension does not list.
    let mut factory: HashMap<&str, &str> = HashMap::default();
    // (file, name) -> the def, or `None` for several.
    let mut only: HashMap<(&str, &str), Option<&str>> = HashMap::default();
    for r in ruby() {
        let script = r.rb_unsafe.iter().any(|u| u == RB_SCRIPT);
        if r.rb_classes.is_empty() && !script {
            continue;
        }
        factory.extend(r.rb_classes.iter().map(|c| (c.as_str(), r.file.as_str())));
        for d in r.defs.iter().filter(|d| !d.is_static) {
            let at = only.entry((&r.file, &d.name)).or_insert(Some(&d.id));
            if *at != Some(&d.id) {
                *at = None;
            }
        }
    }
    for &(path, id) in classes.values().flatten() {
        label_of.insert(id, path);
        by_path.entry(path).or_default().push(id);
    }
    // The method `name` of the class `path`, else of its one base, and so on up. `None` when two
    // answer, or a base is not surely the one looked up.
    // `own` is the caller's class, when the call is on it: its node answers before a namesake.
    let inherited = |path: &str, name: &str, instance: bool, own: Option<&str>| -> Option<&str> {
        if let Some(own) = own {
            let mut hits = (typed.get(&(own, name)).into_iter().flatten()).filter(|m| m.2);
            if let Some(&(m, ..)) = hits.next() {
                return Some(m);
            }
        }
        let mut path = path;
        // Bounded so a cyclic chain can't hang.
        for depth in 0..16 {
            let mut found: Option<&str> = None;
            let mut base: Option<&str> = None;
            let mut shut = false;
            for &id in by_path.get(path).into_iter().flatten() {
                for &(m, inst, stat) in typed.get(&(id, name)).into_iter().flatten() {
                    if if instance { inst } else { stat } {
                        if found.is_some_and(|f| f != m) {
                            return None;
                        }
                        found = Some(m);
                    }
                }
                // `include` and `attr_*` change the lookup of an instance only.
                shut |= open_super.contains(id) || instance && unsafe_types.contains(id);
                for b in supers.get(id).into_iter().flatten() {
                    let b = label_of.get(b.as_str()).copied()?;
                    shut |= base.is_some_and(|old| old != b);
                    base = Some(b);
                }
            }
            if found.is_none() && instance {
                let file = (by_path.get(path).into_iter().flatten()).find_map(|id| factory.get(id));
                if let Some(&file) = file {
                    return only.get(&(file, name)).copied().flatten();
                }
            }
            if let Some(m) = found {
                return (depth == 0 || !instance || !unsafe_types.contains("")).then_some(m);
            }
            if shut {
                return None;
            }
            path = base?;
        }
        None
    };
    let mut out = Vec::new();
    for r in ruby() {
        let labels: HashMap<&str, &str> = r
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        // class or module, method -> the one around it; "" when bodies of it are in two.
        let mut outer: HashMap<&str, &str> = HashMap::default();
        for e in
            (r.edges.iter()).filter(|e| matches!(e.relation, Relation::CONTAINS | Relation::METHOD))
        {
            let at = outer.entry(&e.target).or_insert(&e.source);
            if *at != e.source.as_str() {
                *at = "";
            }
        }
        for c in &r.calls {
            let c = r.call(c);
            // A call in a class body has no function to come from.
            let in_def = labels
                .get(c.caller_id.as_str())
                .is_some_and(|l| l.ends_with("()"));
            let mut edge = |target: &str| {
                if target != c.caller_id {
                    out.push(Edge {
                        source: c.caller_id.as_str().into(),
                        target: target.into(),
                        relation: Relation::CALLS,
                        confidence: Confidence::EXTRACTED,
                        source_file: file_of(&r.file),
                        source_location: c.loc,
                        ..Edge::default()
                    });
                }
            };
            if in_def && c.recv == RB_CLASS_RECV {
                let own = outer.get(c.caller_id.as_str()).copied();
                let class = own.and_then(|t| labels.get(t));
                if let Some(m) = class.and_then(|p| inherited(p, &c.callee, false, own)) {
                    edge(m);
                }
                continue;
            }
            let typed_recv = c.recv.strip_prefix(RB_NEW_RECV);
            let written = typed_recv.unwrap_or(&c.recv);
            let name = written.strip_prefix("::").unwrap_or(written);
            if !in_def || !is_const(name) {
                continue;
            }
            let last = name.rsplit("::").next().unwrap_or_default();
            let hits = classes.get(last).into_iter().flatten().filter(|(p, _)| {
                p.strip_suffix(name)
                    .is_some_and(|ns| ns.is_empty() || name == written && ns.ends_with("::"))
            });
            let hits: Vec<_> = hits.collect();
            let Some((path, _)) = hits.first() else {
                if typed_recv.is_some()
                    && let Some(&Some(m)) = only.get(&(r.file.as_str(), c.callee.as_str()))
                    && r.rb_unsafe.iter().any(|u| u == RB_SCRIPT)
                {
                    edge(m);
                }
                continue;
            };
            // A type reopened in another file is a node there too.
            let targets: Vec<&str> = if typed_recv.is_some() {
                (hits.iter().all(|(p, _)| p == path))
                    .then(|| inherited(path, &c.callee, true, None))
                    .flatten()
                    .into_iter()
                    .collect()
            } else if c.callee == "new" {
                hits.iter().map(|(_, id)| *id).collect()
            } else if hits.iter().all(|(p, _)| p == path) {
                (hits.iter())
                    .filter_map(|(_, id)| methods.get(&(*id, c.callee.as_str())).copied())
                    .collect()
            } else {
                Vec::new()
            };
            let [target] = targets[..] else {
                continue;
            };
            let ns = path.strip_suffix(name).unwrap_or_default();
            let mut nesting = std::iter::successors(outer.get(c.caller_id.as_str()), |t| {
                outer.get(**t).filter(|o| *o != *t)
            });
            if !ns.is_empty() && !nesting.any(|t| labels.get(t).copied() == ns.strip_suffix("::")) {
                continue;
            }
            edge(target);
        }
    }
    out
}

/// Go `rubyConstName`: the bare name of a class/module's name node, the trailing constant of a
/// `scope_resolution` (`Bar` for `Foo::Bar`).
fn ruby_const_name(n: Option<Node<'_>>, src: &[u8]) -> String {
    let Some(n) = n else {
        return String::new();
    };
    match n.kind() {
        "constant" => node_text(n, src).into_owned(),
        "scope_resolution" => n
            .child_by_field_name("name")
            .map_or_else(String::new, |name| node_text(name, src).into_owned()),
        _ => String::new(),
    }
}

/// Go `rubyFirstStringArg`: the text of the first string-literal argument of a call, without
/// its quotes.
fn ruby_first_string_arg(n: Node<'_>, src: &[u8]) -> String {
    let Some(args) = n.child_by_field_name("arguments") else {
        return String::new();
    };
    for i in 0..args.child_count() {
        let Some(a) = args.child(i) else {
            continue;
        };
        if a.kind() != "string" {
            continue;
        }
        for j in 0..a.child_count() {
            if let Some(c) = a.child(j)
                && c.kind() == "string_content"
            {
                return node_text(c, src).into_owned();
            }
        }
        // Empty string literal.
        return String::new();
    }
    String::new()
}

/// D-1231: the receiver code of `K.new.m`, or of `x.m` after `x = K.new`: the path of `K` follows.
pub(crate) const RB_NEW_RECV: &str = "\x00rbnew:";
/// D-1231: the receiver code of `self.class.m` in an instance method of a class.
pub(crate) const RB_CLASS_RECV: &str = "\x00rbclass";

/// D-1231: the entry of `Result::rb_unsafe` that marks a Ruby script without the extension.
const RB_SCRIPT: &str = "#!";

/// The path of `K` when `n` is `K.new(...)`.
fn ruby_new_class(n: Node<'_>, src: &[u8]) -> Option<String> {
    if n.kind() != "call" || field_text(n, "method", src) != "new" {
        return None;
    }
    n.child_by_field_name("receiver")
        .filter(|r| matches!(r.kind(), "constant" | "scope_resolution"))
        .map(|r| node_text(r, src).into_owned())
}

/// Upstream `_RUBY_LOOKUP_MUTATORS`.
fn changes_lookup(name: &str) -> bool {
    matches!(
        name,
        "alias_method"
            | "attr"
            | "attr_accessor"
            | "attr_reader"
            | "attr_writer"
            | "define_method"
            | "define_singleton_method"
            | "include"
            | "extend"
            | "module_function"
            | "prepend"
            | "refine"
            | "remove_method"
            | "undef_method"
            | "using"
    )
}

/// Whether the file can change the method lookup of a type from outside its body.
fn ruby_unsafe_file(root: Node<'_>, src: &[u8]) -> bool {
    let is_path = |n: Option<Node<'_>>| {
        n.is_some_and(|n| matches!(n.kind(), "constant" | "scope_resolution"))
    };
    let mut found = false;
    walk(Some(root), |n| {
        found |= match n.kind() {
            "call" => {
                let m = field_text(n, "method", src);
                matches!(&*m, "refine" | "using")
                    || is_path(n.child_by_field_name("receiver"))
                        && (changes_lookup(&m)
                            || matches!(
                                &*m,
                                "class_eval" | "class_exec" | "module_eval" | "module_exec"
                            ))
            }
            "assignment" | "operator_assignment" => {
                is_path(n.child_by_field_name("left")) && is_path(n.child_by_field_name("right"))
            }
            _ => false,
        };
        !found
    });
    found
}

/// Go `rubyRecordCall`: a `call` node's callee. Both bare calls (`f(...)`) and method calls
/// (`x.f(...)`) record the method name from the `method` field.
/// A receiver is a constant, `self`, or (D-1231) typed: `K.new`, a local that holds one, or
/// `self.class` (`own_class`: the caller is an instance method of a class). Any other receiver
/// names no class, so the call is not recorded.
fn ruby_record_call(
    b: &mut Builder,
    c: Node<'_>,
    caller_id: &str,
    types: &HashMap<String, Option<String>>,
    own_class: bool,
    src: &[u8],
) {
    let Some(method) = c.child_by_field_name("method") else {
        return;
    };
    if !matches!(method.kind(), "identifier" | "constant") {
        return;
    }
    let name = node_text(method, src);
    let recv = match c.child_by_field_name("receiver") {
        None => String::new(),
        Some(r) => match r.kind() {
            "self" | "constant" | "scope_resolution" => recv_text(Some(c), Some(method), src),
            "identifier" => match types.get(&*node_text(r, src)) {
                Some(Some(class)) => format!("{RB_NEW_RECV}{class}"),
                _ => return,
            },
            "call" => match ruby_new_class(r, src) {
                Some(class) => format!("{RB_NEW_RECV}{class}"),
                None if own_class
                    && field_text(r, "method", src) == "class"
                    && r.child_by_field_name("receiver")
                        .is_some_and(|s| s.kind() == "self") =>
                {
                    RB_CLASS_RECV.to_string()
                }
                None => return,
            },
            _ => return,
        },
    };
    b.call_recv(caller_id, &name, &recv, line(c));
}

/// Whether `c` is the `method` or the `receiver` field of the `call` node `p`.
fn ruby_call_part(p: Node<'_>, c: Node<'_>) -> bool {
    p.kind() == "call"
        && ["method", "receiver"]
            .iter()
            .any(|f| p.child_by_field_name(f) == Some(c))
}

#[cfg(test)]
#[path = "tests/ruby.rs"]
mod ruby_tests;

#[cfg(test)]
#[path = "tests/rake_resolve.rs"]
mod rake_resolve_tests;

#[cfg(test)]
#[path = "tests/rake_skill.rs"]
mod rake_skill_tests;
