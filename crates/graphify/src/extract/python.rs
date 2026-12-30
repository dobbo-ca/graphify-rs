//! Port of `python.go`: functions, classes (+ methods), imports, and call edges out of a .py
//! file. Top-level functions/classes become definitions; methods are nested under their class.
//! Calls are recorded by the called name and resolved against the corpus by `resolve`.
//!
//! Go keeps `pyMods`, `pyTypeVars`, `pyOwn`, `pyBodies` and `jsLinked` on its one `builder`;
//! here they are the fields of [`Py`], beside a `Builder`.

use crate::fasthash::{HashMap, HashSet};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

use arborist::Node;
use gostd::path;
use gostd::regexp::Regexp;
use gostd::strings::{bytes_trim_space, trim_space};

use super::builder::{
    Builder, base_type_name, bind_type, go_text, line, node_text, parse_root, py_word, recv_text,
    walk_kinds,
};
use super::extract::{
    Def, INDIRECT_RECV, ImportAlias, PY_FALLBACK, PY_REBOUND, PY_TYPE_ONLY, Result,
};
use super::golang::field_text;
use super::javascript::TS_TYPED_RECV;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, PY_VALUE, Relation, rel};

/// Go `extractPython`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_python(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::python::language(), |root| {
        let (py_singletons, py_objects) = py_singletons(root, src);
        let bindings = py_module_bindings(root, src);
        let (py_mods, other) = py_modules(root, src).unzip();
        let py_reordered = py_reordered(other.unwrap_or_default(), &bindings);
        let mut p = Py {
            b: Builder::new(rel),
            py_mods,
            py_reordered,
            py_paths: py_module_paths(root, src),
            py_lost: py_lost_imports(&bindings),
            py_rebound: py_rebound_classes(root, src, &bindings),
            py_renamed: py_renamed(root, src),
            py_type_vars: py_type_var_names(root, src),
            py_own: HashSet::default(),
            py_defs: HashSet::default(),
            py_bodies: Vec::new(),
            py_tops: Vec::new(),
            py_classes: Vec::new(),
            py_singletons,
            py_objects,
            py_fields: HashMap::default(),
            py_stubs: HashMap::default(),
            in_err: false,
            py_scope: Vec::new(),
            py_scoped: PyScoped::default(),
            py_marks: if py_is_test_module(rel) {
                py_pytestmarks(root, src)
            } else {
                Vec::new()
            },
        };

        for i in 0..root.child_count() {
            if let Some(n) = root.child(i) {
                p.py_statement(n, src);
            }
        }
        // The names a module-level def, class or from-import of the file binds.
        for d in &p.b.res.defs {
            // D-235: `id` claims the module-level spelling of the name, which a nested member
            // must not take from a module's `_name`.
            if !d.nested && d.id == p.b.id(&[&d.name]) {
                p.py_own.insert(d.name.to_string());
            }
        }
        for (n, _) in p
            .py_tops
            .iter()
            .filter(|(n, _)| n.kind() == "function_definition")
        {
            p.py_defs.insert(field_text(*n, "name", src));
        }
        for a in &p.b.res.import_aliases {
            if !a.in_func {
                p.py_own.insert(a.local.clone());
            }
        }
        for d in &p.b.res.defs {
            if !d.nested && p.py_rebound.contains(&*d.name) && d.id == p.b.id(&[&d.name]) {
                p.b.res.py_rebound.push(d.id.to_string());
            }
        }
        let dyn_ = py_dynamic(root, src);
        for i in 0..p.py_bodies.len() {
            let (func, id, method) = (
                p.py_bodies[i].func,
                p.py_bodies[i].id.clone(),
                p.py_bodies[i].method,
            );
            p.py_calls(func, &id, !dyn_ && !method, src);
        }
        // After py_calls, which adds the aliases of function-level imports.
        p.py_uses(root, src);
        py_rationale(&mut p.b, root, src);
        py_fixture_shadows(root, "", src, &mut p.b.res.py_fixtures);
        p.py_values(root, src);
        p.b.res
    })
}

/// D-137: the mark on the receiver of an attribute read that may run a `@property` getter; the
/// resolver binds it as a member call, keeps only a property target and makes a `references`
/// edge.
pub(crate) const PY_PROP_RECV: &str = "\x00pr:";

/// D-235: the mark on a receiver typed by a class nested in the class of the caller; the resolver
/// binds it to that class's method or to nothing.
pub(crate) const PY_NESTED_RECV: &str = "\x00pn:";

/// D-235: the mark on a field of `self`, or on a receiver whose first name an `import m` in the
/// function around the call binds: it is not the class of that name.
pub(crate) const PY_LOCAL_RECV: &str = "\x00pl:";

/// #1020: before a receiver that a module import and another statement bind: `+` or `-`, what the
/// import binds, NUL, the receiver (`py_reordered`).
pub(crate) const PY_ORDER_RECV: &str = "\x00po:";

/// D-236: the mark on an untouched, unannotated parameter of a pytest test or fixture; the
/// resolver binds it through the class the visible fixture of that name gives, or to nothing.
pub(crate) const PY_FIXTURE_RECV: &str = "\x00fx:";

/// #861 (upstream #5927): the mark on the class `C` or `mod.C` of a receiver `C()` or `mod.C()`; the
/// resolver binds it to that class's method, or to nothing.
pub(crate) const PY_CTOR_RECV: &str = "\x00ct:";

/// Go `pyScope`: the function or class the pyCalls walk is inside. A class adds to the ids
/// below it alone: `func` and the body are those of the function around. `outer` is the function
/// a def is made in, which runs its defaults; `local` marks a method of a class made in a
/// function, where self is not that of `func`.
#[derive(Clone)]
struct PyScope {
    id: String,
    /// D-235: `id` as the names spell it, before a salt.
    plain: String,
    /// Go `fn`.
    func: String,
    outer: String,
    end: u32,
    body_lo: u32,
    body_hi: u32,
    local: bool,
}

/// Go `pyBody`: a function whose calls pyCalls records once the file's own definitions have
/// their ids.
struct PyBody<'t> {
    /// Go `fn`.
    func: Node<'t>,
    id: String,
    method: bool,
}

/// The Go `builder` fields python.go reads, beside the [`Builder`].
struct Py<'t> {
    b: Builder,
    /// Go `pyMods`: `None` is Go's nil map (a star import).
    py_mods: Option<HashMap<String, PyImported>>,
    /// #1020: see [`py_reordered`].
    py_reordered: HashMap<String, (bool, String)>,
    /// D-364: the `import a.b` paths of the module.
    py_paths: PyPaths,
    /// D-366: (start of an import, name) -> the `lost` of its alias, when not 0.
    py_lost: HashMap<(u32, String), u32>,
    /// #861: see [`py_rebound_classes`].
    py_rebound: HashSet<String>,
    /// D-366: an imported name -> the name or dotted name the module binds it to later.
    py_renamed: HashMap<String, String>,
    py_type_vars: HashSet<String>,
    py_own: HashSet<String>,
    /// #929: the names of the module-level functions of the file.
    py_defs: HashSet<String>,
    py_bodies: Vec<PyBody<'t>>,
    /// D-248: each module-level def and class with its id.
    py_tops: Vec<(Node<'t>, String)>,
    /// D-265: each class with its id and name.
    py_classes: Vec<(Node<'t>, String, String)>,
    /// D-137: a module-level `g = Ctor()` bound once in the file: name -> class.
    py_singletons: HashMap<String, String>,
    /// #679: the module-level names bound once, to an object (`py_is_object`).
    py_objects: HashSet<String>,
    /// D-137: the typed `self.x` fields of a class by the start of its node.
    py_fields: HashMap<u32, Rc<PyFields>>,
    /// #861: the id of a def that an `@overload` stub made -> the indexes of its node and of the
    /// edge from its owner.
    py_stubs: HashMap<String, (usize, usize)>,
    /// D-202: inside an `ERROR` node.
    in_err: bool,
    /// D-235: the nested classes (true) and the imports (false) each class body around the walk has
    /// so far, innermost last. A name in a class body sees those of that body alone.
    py_scope: Vec<HashMap<String, bool>>,
    py_scoped: PyScoped,
    /// D-236: the assignments of a test module to `pytestmark` or to a `parametrize` mark, each
    /// with the module or class around it.
    py_marks: Vec<(Node<'t>, Node<'t>)>,
}

impl<'t> Py<'t> {
    /// Go `pyStatement`: handles one module-level statement, unwrapping decorators first.
    fn py_statement(&mut self, n: Node<'t>, src: &[u8]) {
        if matches!(
            n.kind(),
            "expression_statement"
                | "if_statement"
                | "try_statement"
                | "with_statement"
                | "for_statement"
                | "while_statement"
                | "match_statement"
        ) {
            self.py_table_scan(n, src);
        }
        match n.kind() {
            "decorated_definition" => match n.child_by_field_name("definition") {
                Some(d) if d.kind() == "function_definition" => self.py_func(d, Some(n), src),
                Some(d) if d.kind() == "class_definition" => self.py_class(d, Some(n), None, src),
                _ => {}
            },
            "function_definition" => self.py_func(n, None, src),
            "class_definition" => self.py_class(n, None, None, src),
            // D-202: upstream's generic walk goes into an `ERROR` node (`engine.py:12596`). A class
            // found there has methods labelled `.name()` as upstream writes them (no `labels differ`).
            "ERROR" => {
                let was = std::mem::replace(&mut self.in_err, true);
                for i in 0..n.child_count() {
                    if let Some(c) = n.child(i) {
                        self.py_statement(c, src);
                    }
                }
                self.in_err = was;
            }
            "type_alias_statement" => {
                let name = field_text(n, "left", src);
                let name = trim_space(name.split('[').next().unwrap_or(""));
                let target = field_text(n, "right", src);
                self.py_type_node(name, &target, true, n);
            }
            "expression_statement" => {
                let Some(a) = n
                    .named_child(0)
                    .filter(|a| n.named_child_count() == 1 && a.kind() == "assignment")
                else {
                    return;
                };
                let (Some(l), Some(r)) = (
                    a.child_by_field_name("left"),
                    a.child_by_field_name("right"),
                ) else {
                    return;
                };
                if l.kind() != "identifier" {
                    return;
                }
                let name = node_text(l, src);
                let ann = a.child_by_field_name("type").map(|t| node_text(t, src));
                if ann.is_some_and(|t| base_type_name(&t) == "TypeAlias") {
                    self.py_type_node(&name, &node_text(r, src), true, n);
                } else if r.kind() == "call"
                    && base_type_name(&field_text(r, "function", src)) == "NewType"
                {
                    self.py_type_node(&name, "", false, n);
                }
            }
            "import_statement"
            | "import_from_statement"
            | "if_statement"
            | "try_statement"
            | "with_statement"
            | "for_statement"
            | "while_statement"
            | "match_statement" => self.py_nested_imports(n, src, false),
            _ => {}
        }
    }

    /// D-152: `mod.f` as an element or dict value of a dict, list, set or tuple anywhere in a
    /// module-level statement (an assignment of any form, a call argument, an `if`/`try` body) is
    /// an indirect call of the file. Defs, classes and lambdas are not entered.
    // ponytail: tables in function bodies are not scanned; that needs local-shadow tracking.
    fn py_table_scan(&mut self, n: Node<'t>, src: &[u8]) {
        match n.kind() {
            "function_definition" | "class_definition" | "lambda" => return,
            "dictionary" | "list" | "set" | "tuple" => {
                for i in 0..n.named_child_count() {
                    let Some(c) = n.named_child(i) else { continue };
                    let v = if c.kind() == "pair" {
                        c.child_by_field_name("value")
                    } else {
                        Some(c)
                    };
                    if let Some(v) = v.filter(|v| v.kind() == "attribute") {
                        self.py_table_attr(v, src);
                    }
                }
            }
            _ => {}
        }
        for i in 0..n.named_child_count() {
            if let Some(c) = n.named_child(i) {
                self.py_table_scan(c, src);
            }
        }
    }

    /// D-152: records `mod.f` of an imported module `mod` for the resolver, which binds it through
    /// the import to a function the module itself defines.
    fn py_table_attr(&mut self, n: Node<'t>, src: &[u8]) {
        let (Some(o), Some(a)) = (
            n.child_by_field_name("object"),
            n.child_by_field_name("attribute"),
        ) else {
            return;
        };
        if o.kind() != "identifier" {
            return;
        }
        let recv = node_text(o, src);
        let Some(val) = self
            .py_mods
            .as_ref()
            .and_then(|m| m.get(recv.as_ref()))
            // A table holds the attribute itself, which None does not have (D-367).
            .filter(|m| !m.fallback)
            .map(|m| m.val.clone())
            .filter(|v| !v.is_empty())
        else {
            return;
        };
        let id = self.b.file_id.clone();
        let recv = format!("{INDIRECT_RECV}{recv}");
        let k = self.b.res.calls.len();
        self.b.call_recv(&id, &node_text(a, src), &recv, line(n));
        if self.b.res.calls.len() > k {
            while self.b.res.call_mods.len() < k {
                self.b.res.call_mods.push(String::new());
            }
            self.b.res.call_mods.push(val);
        }
    }

    /// Go `pyNestedImports`: records the imports under n, including ones guarded by an
    /// if/try/with block. Imports in the body of `if TYPE_CHECKING:` (or
    /// `<x>.TYPE_CHECKING`) never run, so they are type-only; else branches are not.
    fn py_nested_imports(&mut self, n: Node<'t>, src: &[u8], type_only: bool) {
        let mut guard = false;
        match n.kind() {
            "import_statement" | "import_from_statement" => {
                self.py_imports(n, src, type_only);
                return;
            }
            // D-198: upstream's generic walk reaches a def or class under a module-level `if`,
            // `try`, `with`, `for`, `while` or `match`; it is the file's own.
            "function_definition" | "class_definition" | "decorated_definition" => {
                self.py_statement(n, src);
                return;
            }
            "if_statement" | "elif_clause" => guard = py_type_checking(n, src),
            _ => {}
        }
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            let consequence = n.field_name_for_child(i) == Some("consequence");
            self.py_nested_imports(c, src, type_only || (guard && consequence));
        }
    }

    /// Go `pyFunc`: takes the decorated_definition around n, or `None`.
    fn py_func(&mut self, n: Node<'t>, deco: Option<Node<'t>>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let id = self.b.id(&[&name]);
        let nodes = self.b.res.nodes.len();
        self.b.def(&id, &name, &format!("{name}()"), line(n));
        py_overload(&mut self.b.res, &mut self.py_stubs, &id, n, nodes, src);
        self.py_refs(&id, n, deco, src);
        self.py_tops.push((n, id.clone()));
        self.py_bodies.push(PyBody {
            func: n,
            id,
            method: false,
        });
    }

    /// D-094: a node for a type alias (`type X = ...`, `X: TypeAlias = ...`) or `X = NewType(...)`.
    /// A TypeAlias or type form whose target's last segment is its name re-exports that type and
    /// makes no node; NewType never skips.
    fn py_type_node(&mut self, name: &str, target: &str, skip_same: bool, n: Node<'t>) {
        let last = target.split('[').next().unwrap_or("").rsplit('.').next();
        if name.is_empty() || (skip_same && last.is_some_and(|l| trim_space(l) == name)) {
            return;
        }
        let id = self.b.id(&[name]);
        self.b.def(&id, name, name, line(n));
    }

    /// Go `pyClass`: takes the decorated_definition around n, or `None`. `owner` is the class
    /// whose body holds n (D-235).
    fn py_class(&mut self, n: Node<'t>, deco: Option<Node<'t>>, owner: Option<&str>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let class_id = if let Some(owner) = owner {
            self.py_member(owner, &name, &name, Relation::CONTAINS, true, line(n))
        } else {
            let id = self.b.id(&[&name]);
            self.b.def(&id, &name, &name, line(n));
            self.py_tops.push((n, id.clone()));
            id
        };
        self.py_decorators(&class_id, deco, src);
        self.py_superclasses(&class_id, n, src);
        if let Some(s) = self.py_scope.last_mut() {
            s.insert(name.clone(), true);
        }

        self.py_classes.push((n, class_id.clone(), name.clone()));
        if let Some(body) = n.child_by_field_name("body") {
            py_fixture_shadows(body, &class_id, src, &mut self.b.res.py_fixtures);
            self.py_scope.push(HashMap::default());
            self.py_members(body, &class_id, &name, owner.is_some(), src);
            self.py_scope.pop();
        }
    }

    /// The node, the edge from `owner` and the definition of a class member; its id.
    fn py_member(
        &mut self,
        owner: &str,
        name: &str,
        label: &str,
        relation: Relation,
        nested: bool,
        loc: Loc,
    ) -> String {
        let id = self.b.child_id(owner, name);
        self.b.add_node(&id, label, loc);
        self.b.res.edges.push(Edge {
            source: owner.into(),
            target: (&id).into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: loc,
            ..Edge::default()
        });
        self.b.res.defs.push(Def {
            id: (&id).into(),
            name: name.into(),
            file: (&self.b.file).into(),
            nested,
            ..Def::default()
        });
        id
    }

    /// The members of the class `class_id` in `block`: its body, or (D-235) an
    /// `if`/`try`/`with`/`for`/`while`/`match` of it. `nested`: the class is itself nested, or
    /// `block` is not its body.
    fn py_members(
        &mut self,
        block: Node<'t>,
        class_id: &str,
        name: &str,
        nested: bool,
        src: &[u8],
    ) {
        let in_body = (block.parent()).is_some_and(|p| p.kind() == "class_definition");
        for i in 0..block.child_count() {
            let Some(mut m) = block.child(i) else {
                continue;
            };
            let mut mdeco = None;
            if m.kind() == "decorated_definition" {
                mdeco = Some(m);
                let Some(d) = m.child_by_field_name("definition") else {
                    continue;
                };
                m = d;
            }
            match m.kind() {
                "function_definition" => {}
                "class_definition" => {
                    self.py_class(m, mdeco, Some(class_id), src);
                    continue;
                }
                "import_statement" | "import_from_statement" => {
                    py_import_names(m, src, &mut |local, val| {
                        py_in_func_alias(&mut self.b, local, val, line(m));
                        if let Some(s) = self.py_scope.last_mut() {
                            s.insert(local.to_string(), false);
                        }
                    });
                    continue;
                }
                "expression_statement" => continue,
                k => {
                    let was = self.in_err;
                    self.in_err |= k == "ERROR";
                    self.py_members(m, class_id, name, true, src);
                    self.in_err = was;
                    continue;
                }
            }
            let mname = field_text(m, "name", src);
            if mname.is_empty() {
                continue;
            }
            let owner = if self.in_err { "" } else { name };
            let label = format!("{owner}.{mname}()");
            let (plain, stub) = if in_body {
                (None, false)
            } else {
                py_conditional(m, &mname, src)
            };
            let loc = line(plain.unwrap_or(m));
            let nodes = self.b.res.nodes.len();
            let mid = self.py_member(class_id, &mname, &label, Relation::METHOD, nested, loc);
            py_overload(&mut self.b.res, &mut self.py_stubs, &mid, m, nodes, src);
            if let Some(d) = self.b.res.defs.last_mut() {
                d.is_abstract = stub;
            }
            self.py_refs(&mid, m, mdeco, src);
            for (t, _) in (self.py_scope.last().into_iter().flatten()).filter(|x| *x.1) {
                self.py_scoped.classes.insert((m.start_byte(), t.clone()));
            }
            if mdeco.is_some_and(|d| py_is_property(d, src)) {
                self.b.res.py_props.push(mid.clone());
            }
            self.py_bodies.push(PyBody {
                func: m,
                id: mid,
                method: true,
            });
        }
    }

    /// Go `pyImports`: records each imported module. `import a.b` and `from a.b import c`
    /// both record the module path a.b; a from-import also keeps its imported names, since
    /// `from . import b` names a module. Resolve binds them to corpus files.
    fn py_imports(&mut self, n: Node<'t>, src: &[u8], type_only: bool) {
        match n.kind() {
            "import_statement" => {
                for i in 0..n.child_count() {
                    let Some(c) = n.child(i) else { continue };
                    match c.kind() {
                        "dotted_name" => self.b.imp_typed(&node_text(c, src), line(n), type_only),
                        "aliased_import" => {
                            if let Some(name) = c.child_by_field_name("name") {
                                self.b.imp_typed(&node_text(name, src), line(n), type_only);
                                if let Some(imp) = self.b.res.imps.last_mut() {
                                    imp.binds = vec![field_text(c, "alias", src)];
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "import_from_statement" => {
                let Some(module) = n.child_by_field_name("module_name") else {
                    return;
                };
                self.b
                    .imp_typed(&node_text(module, src), line(n), type_only);
                if let Some(imp) = self.b.res.imps.last_mut() {
                    imp.from_import = true;
                    for i in 0..n.child_count() {
                        if n.field_name_for_child(i) != Some("name") {
                            continue;
                        }
                        let Some(mut c) = n.child(i) else { continue };
                        if c.kind() == "aliased_import" {
                            let Some(name) = c.child_by_field_name("name") else {
                                continue;
                            };
                            c = name;
                        }
                        imp.names.push(node_text(c, src).into_owned());
                    }
                }
                self.py_import_aliases(n, module, src);
            }
            _ => {}
        }
    }

    /// Go `pyImportAliases`: captures `from M import N [as L]` evidence for the import-guided
    /// call resolver. stem is the final component of the module name; each imported name
    /// records local -> imported under that stem. `import *` (wildcard_import, no name field)
    /// carries no usable alias and is skipped.
    fn py_import_aliases(&mut self, n: Node<'t>, module: Node<'t>, src: &[u8]) {
        let stem = py_module_stem(module, src); // "" for `from . import N`
        let loc = line(n);
        for i in 0..n.child_count() {
            if n.field_name_for_child(i) != Some("name") {
                continue;
            }
            let Some(c) = n.child(i) else { continue };
            let (local, imported);
            match c.kind() {
                "dotted_name" => {
                    imported = node_text(c, src).into_owned();
                    local = imported.clone();
                }
                "aliased_import" => {
                    let (Some(name), Some(alias)) = (
                        c.child_by_field_name("name"),
                        c.child_by_field_name("alias"),
                    ) else {
                        continue;
                    };
                    imported = node_text(name, src).into_owned();
                    local = node_text(alias, src).into_owned();
                }
                _ => continue,
            }
            if local.is_empty() || imported.is_empty() {
                continue;
            }
            let lost = self.py_lost.get(&(n.start_byte(), local.clone()));
            self.b.res.import_aliases.push(ImportAlias {
                lost: lost.copied().unwrap_or_default(),
                local,
                imported,
                module_stem: stem.clone(),
                spec: node_text(module, src).into_owned(),
                loc,
                ..ImportAlias::default()
            });
        }
    }

    /// D-265: a node for each module-level variable (`contains` from the file), class field
    /// (`Class.field`, `defines` from the class) and Enum member (`case_of` from the enum). Last of
    /// all, so each steps aside for every other node of the file. No `Def`: nothing binds to one.
    fn py_values(&mut self, root: Node<'t>, src: &[u8]) {
        // The ids of the stubs the resolver may make for a referenced type.
        let refs = self.b.res.type_refs.iter();
        let stubs: HashSet<String> = refs
            .filter(|t| t.stub && t.relation != "uses")
            .map(|t| make_id(&[&t.file, &t.name]))
            .collect();
        for v in py_scope_values(root, src) {
            let plain = self.b.plain_id(&[&v.name]);
            let id = self
                .b
                .value_node(plain, &v.name, PY_VALUE, "var", v.loc, &stubs);
            let kind = if v.alias {
                Some("alias")
            } else {
                self.py_objects.contains(&v.name).then_some("object")
            };
            if let Some(kind) = kind
                && let Some(n) = self.b.res.nodes.last_mut()
            {
                n.attributes.insert(PY_VALUE, kind);
            }
            self.b.res.rust_only.push(id.clone());
            self.b.contains(&id, v.loc);
        }
        for (n, class_id, class) in std::mem::take(&mut self.py_classes) {
            let Some(body) = n.child_by_field_name("body") else {
                continue;
            };
            let is_enum = py_is_enum(n, src);
            for v in py_scope_values(body, src) {
                let member = is_enum && v.plain && !v.name.starts_with('_');
                let kind = if member { "member" } else { "field" };
                let label = format!("{class}.{}", v.name);
                let plain = make_id(&[&class_id, &v.name]);
                let id = self
                    .b
                    .value_node(plain, &label, PY_VALUE, kind, v.loc, &stubs);
                self.b.res.edges.push(Edge {
                    source: (&class_id).into(),
                    target: id.into(),
                    relation: if member {
                        Relation::CASE_OF
                    } else {
                        rel("defines")
                    },
                    confidence: Confidence::EXTRACTED,
                    source_file: self.b.src,
                    source_location: v.loc,
                    ..Edge::default()
                });
            }
        }
    }

    /// D-248 (upstream `_resolve_cross_file_imports`): a `uses` reference from each module-level
    /// def or class to each from-imported name its code mentions; `qual` holds the imports that
    /// may bind it there, each as "module:name", and the resolver picks.
    // ponytail: the names a def binds or imports are one flat scope for it and all defs inside
    // it; add scopes if a repo shows a use lost to another method of the same class.
    fn py_uses(&mut self, root: Node<'t>, src: &[u8]) {
        if self.b.res.import_aliases.is_empty() {
            return;
        }
        let rebound = py_module_rebound(root, src);
        let mut module: HashMap<String, Vec<String>> = HashMap::default();
        for a in &self.b.res.import_aliases {
            if !a.in_func && !rebound.contains(&a.local) {
                let from = module.entry(a.local.clone()).or_default();
                from.push(format!("{}:{}", a.spec, a.imported));
            }
        }
        for (top, id) in std::mem::take(&mut self.py_tops) {
            let mut bound = HashSet::default();
            let mut local: HashMap<String, Vec<String>> = HashMap::default();
            let mut mentions: Vec<Node<'_>> = Vec::new();
            super::builder::walk(Some(top), |c| {
                match c.kind() {
                    "import_statement" | "import_from_statement" => {
                        py_import_names(c, src, &mut |name, val| {
                            if c.kind() == "import_statement" {
                                bound.insert(name.to_string());
                            } else {
                                local.entry(name.to_string()).or_default().push(val.into());
                            }
                        });
                        return false;
                    }
                    "identifier" => mentions.push(c),
                    "function_definition" | "class_definition" => {
                        py_plain_targets(c.child_by_field_name("name"), src, &mut bound);
                    }
                    "parameters" | "lambda_parameters" => {
                        for i in 0..c.named_child_count() {
                            let Some(p) = c.named_child(i) else { continue };
                            let name = match p.child_by_field_name("name") {
                                Some(name) => Some(name),
                                None if p.kind() == "typed_parameter" => p.named_child(0),
                                None => Some(p),
                            };
                            py_plain_targets(name, src, &mut bound);
                        }
                    }
                    "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                        py_plain_targets(c.child_by_field_name("left"), src, &mut bound);
                    }
                    "named_expression" => {
                        py_plain_targets(c.child_by_field_name("name"), src, &mut bound);
                    }
                    "as_pattern" | "except_clause" => {
                        py_plain_targets(c.child_by_field_name("alias"), src, &mut bound);
                    }
                    "splat_pattern" | "case_pattern" | "dotted_name" => {
                        py_case_targets(c, src, &mut bound);
                    }
                    _ => {}
                }
                true
            });
            for c in mentions {
                let name = node_text(c, src);
                // An import of the def's own hides the module's.
                let Some(from) = local.get(&*name).or_else(|| module.get(&*name)) else {
                    continue;
                };
                if bound.contains(&*name) {
                    continue;
                }
                // The `b` of `a.b` and of `f(b=1)`. `parent()` walks down from the root, so ask
                // it of the few names that an import binds.
                let skip = c.parent().is_some_and(|p| {
                    let field = match p.kind() {
                        "attribute" => "attribute",
                        "keyword_argument" => "name",
                        _ => return false,
                    };
                    p.child_by_field_name(field) == Some(c)
                });
                if !skip {
                    bound.insert(name.to_string());
                    let from = from.join(" ");
                    self.b.ref_q(&id, &name, "uses", &from, line(c));
                }
            }
        }
    }

    /// Go `pyCalls`: records each call site in the body of function `func`. Direct calls
    /// (`f()`) record the identifier; attribute calls (`x.f()`) record the attribute name, with
    /// the receiver's class in place of a typed local. One walk of `func` collects the local
    /// types, the bound names and the call sites. A def inside `func` is a node the function
    /// around it contains, and the caller of the calls in its own body. `ext` is false when no
    /// call of `func` can name an external module: upstream gives that edge to a function of the
    /// file alone, and to no function of a file pyDynamic holds for.
    // ponytail: the types are one flat scope for fn and the defs inside it; add scopes if a
    // repo shows wrong edges. A bound name hides only inside the def or lambda that binds it
    // (D-100).
    fn py_calls(&mut self, func: Node<'t>, caller_id: &str, ext: bool, src: &[u8]) {
        let Some(body) = func.child_by_field_name("body") else {
            return;
        };
        self.b.distrust_broken(Some(body), caller_id);
        let params = func.child_by_field_name("parameters");
        // D-236: a fixture of any module is recorded, for a star import; only the parameters
        // in a test module are typed.
        let fixture = py_fixture_name(func, src);
        let mut fix_params: HashSet<String> = HashSet::default();
        if py_is_test_module(&self.b.file)
            && (fixture.is_some() || field_text(func, "name", src).starts_with("test"))
        {
            fix_params = py_fixture_params(func, &self.py_marks, src);
        }
        if let Some(name) = fixture {
            let mut typ = py_fixture_type(func, src, &self.py_scoped);
            let first = typ.split('.').next().unwrap_or("");
            if !typ.is_empty() && py_reassigned(func, first, src) {
                typ.clear();
            }
            let mut record = format!("{caller_id}\t{name}\t{typ}");
            // an import of a `name=` fixture names its def
            let def = field_text(func, "name", src);
            if def != name {
                record = format!("{record}\t{def}");
            }
            self.b.res.py_fixtures.push(record);
        }
        fn within(c: Node<'_>, of: Option<Node<'_>>) -> bool {
            of.is_some_and(|of| c.start_byte() >= of.start_byte() && c.end_byte() <= of.end_byte())
        }
        let mut types: HashMap<String, String> = HashMap::default();
        // D-137: the typed fields of the class around, and the call of a def that returns a class.
        let fields = self.py_class_fields(func, src);
        let ret = |f: Node<'_>| py_call_ret(func, f, src, &self.py_scoped);
        // name -> the byte ranges of the def or lambda that bind it
        let mut bound: HashMap<String, Vec<(u32, u32)>> = HashMap::default();
        // the defs and lambdas around the node walked, innermost last
        let mut bscopes: Vec<(u32, u32)> = vec![(func.start_byte(), func.end_byte())];
        // function, name -> what an import inside it binds
        let mut mods: HashMap<(String, String), String> = HashMap::default();
        // D-364: the `import a.b` paths of each function inside fn.
        let mut paths: HashMap<String, PyPaths> = HashMap::default();
        // #679: (function, local) -> the function whose imports its class name is read with: a
        // parameter's annotation is read around the def, a return annotation in the module.
        let mut typed_in: HashMap<(String, String), Vec<String>> = HashMap::default();
        // ids of the defs inside fn
        let mut made: HashSet<String> = HashSet::default();
        // The defs inside fn by function and name, and the function around each. They are of
        // this walk alone: a later function can have the id of fn.
        let mut nested: HashMap<(String, String), String> = HashMap::default();
        let mut parent: HashMap<String, String> = HashMap::default();
        // Types and bound names cover the whole function, so a receiver is resolved only after
        // the walk.
        struct Site {
            caller: String,
            callee: String,
            recv: String,
            loc: Loc,
            member: bool,
            local: bool,
            at: u32,
            /// D-137: an attribute read, not a call.
            prop: bool,
            /// #929: a name passed as an argument.
            arg: bool,
        }
        let mut sites: Vec<Site> = Vec::new();
        let mut scopes = vec![PyScope {
            id: caller_id.to_string(),
            plain: self.b.unsalted(caller_id),
            func: caller_id.to_string(),
            outer: String::new(),
            end: func.end_byte(),
            body_lo: body.start_byte(),
            body_hi: body.end_byte(),
            local: false,
        }];
        let mask = *PY_CALL_KINDS.get().expect("register_kinds");
        walk_kinds(Some(func), mask, |c| {
            let named = py_local_typer(c, &mut types, src, &ret, &self.py_scoped);
            while scopes.len() > 1 && c.start_byte() >= scopes[scopes.len() - 1].end {
                scopes.pop();
            }
            let inn = scopes[scopes.len() - 1].clone();
            if let Some((n, own)) = named
                && inn.id == inn.func
            {
                let at = match c.kind() {
                    "assignment" if own => inn.func.clone(),
                    "assignment" => String::new(),
                    _ => inn.outer.clone(),
                };
                let key = (inn.func.clone(), node_text(n, src).into_owned());
                typed_in.entry(key).or_default().push(at);
            }
            if within(c, Some(body))
                && py_import_names(c, src, &mut |local, val| {
                    py_in_func_alias(&mut self.b, local, val, line(c));
                    // A name of a class body is no name of the functions.
                    if inn.id != inn.func {
                        return;
                    }
                    let key = (inn.func.clone(), local.to_string());
                    let mut val = val.to_string();
                    if mods.get(&key).is_some_and(|old| *old != val) {
                        val.clear();
                    }
                    mods.insert(key, val);
                })
            {
                if inn.id == inn.func {
                    py_add_paths(c, src, paths.entry(inn.func.clone()).or_default());
                }
                return true;
            }
            while bscopes.len() > 1 && c.start_byte() >= bscopes[bscopes.len() - 1].1 {
                bscopes.pop();
            }
            if within(c, Some(body)) || within(c, params) {
                let mut names: HashSet<String> = HashSet::default();
                py_bind(c, src, true, &mut names);
                let top = bscopes[bscopes.len() - 1];
                for n in names {
                    bound.entry(n).or_default().push(top);
                }
                // The names of a def or lambda are those of its parameters and body alone.
                if c.kind() == "lambda"
                    || (c.kind() == "function_definition" && c.start_byte() != func.start_byte())
                {
                    bscopes.push((c.start_byte(), c.end_byte()));
                }
            }
            if matches!(c.kind(), "function_definition" | "class_definition") {
                let name = field_text(c, "name", src);
                let cbody = c.child_by_field_name("body");
                let Some(cbody) =
                    cbody.filter(|_| c.start_byte() != func.start_byte() && !name.is_empty())
                else {
                    return true;
                };
                let mut sc = inn.clone();
                sc.id = make_id(&[&inn.id, &name]);
                sc.plain = make_id(&[&inn.plain, &name]);
                sc.end = c.end_byte();
                if c.kind() == "function_definition" {
                    super::idsalt::note(&sc.plain, "", "");
                    // ponytail: one more part keeps the def off the id of a
                    // module-level def or method `outer_name`; a def of that
                    // longer name still collides.
                    if self.b.seen.contains(&sc.id) && !made.contains(&sc.id) {
                        sc.id = make_id(&[&inn.id, &name, "nested"]);
                    }
                    sc.func = sc.id.clone();
                    sc.outer = inn.func.clone();
                    sc.body_lo = cbody.start_byte();
                    sc.body_hi = cbody.end_byte();
                    sc.local = inn.local || inn.id != inn.func;
                    let nodes = self.b.res.nodes.len();
                    if !self.b.seen.contains(&sc.id) {
                        made.insert(sc.id.clone());
                        self.b.add_node(&sc.id, &format!("{name}()"), line(c));
                        self.b.res.edges.push(Edge {
                            source: (&inn.func).into(),
                            target: (&sc.id).into(),
                            relation: Relation::CONTAINS,
                            confidence: Confidence::EXTRACTED,
                            source_file: self.b.src,
                            source_location: line(c),
                            ..Edge::default()
                        });
                    }
                    py_overload(&mut self.b.res, &mut self.py_stubs, &sc.id, c, nodes, src);
                    // A method of a local class is no name of the scope around it. Two names
                    // of one id (`_f`, `f`) both reach its node.
                    // `make_id` drops `_`: an inner `_` has the id of the def around
                    // it, and a node must not be its own parent.
                    if sc.id != inn.func {
                        parent.insert(sc.id.clone(), inn.func.clone());
                    }
                    if inn.id == inn.func {
                        nested.insert((inn.func.clone(), name), sc.id.clone());
                    }
                }
                scopes.push(sc);
                return true;
            }
            if c.kind() == "attribute" {
                // D-137: `x.a` that is no call and no store may run the getter of `a`.
                if c.start_byte() >= inn.body_lo
                    && c.end_byte() <= inn.body_hi
                    && !py_is_call_or_store(c)
                    && let (Some(o), Some(a)) = (
                        c.child_by_field_name("object"),
                        c.child_by_field_name("attribute"),
                    )
                    && (o.kind() == "identifier" || o.kind() == "attribute")
                {
                    sites.push(Site {
                        caller: inn.func.clone(),
                        callee: node_text(a, src).into_owned(),
                        recv: recv_text(Some(c), Some(a), src),
                        loc: line(c),
                        member: true,
                        local: inn.local,
                        at: c.start_byte(),
                        prop: true,
                        arg: false,
                    });
                }
                return true;
            }
            if c.kind() != "call" {
                return true;
            }
            let mut caller = inn.func.clone();
            if c.start_byte() < inn.body_lo || c.end_byte() > inn.body_hi {
                // A default or an annotation of a def runs in the function the def is made in;
                // fn itself has none here.
                caller = inn.outer.clone();
                if caller.is_empty() {
                    return true;
                }
            }
            // #929 (upstream `_emit_indirect_ref`): `map(work, xs)`, `sort(key=work)`.
            if let Some(args) = c.child_by_field_name("arguments") {
                for a in (0..args.named_child_count()).filter_map(|i| args.named_child(i)) {
                    let a = if a.kind() == "keyword_argument" {
                        a.child_by_field_name("value")
                    } else {
                        Some(a)
                    };
                    if let Some(a) = a.filter(|a| a.kind() == "identifier") {
                        sites.push(Site {
                            caller: caller.clone(),
                            callee: node_text(a, src).into_owned(),
                            recv: String::new(),
                            loc: line(a),
                            member: false,
                            local: false,
                            at: a.start_byte(),
                            prop: false,
                            arg: true,
                        });
                    }
                }
            }
            let Some(f) = c.child_by_field_name("function") else {
                return true;
            };
            match f.kind() {
                "identifier" => sites.push(Site {
                    caller,
                    callee: node_text(f, src).into_owned(),
                    recv: String::new(),
                    loc: line(c),
                    member: false,
                    local: false,
                    at: c.start_byte(),
                    prop: false,
                    arg: false,
                }),
                "attribute" => {
                    if let Some(a) = f.child_by_field_name("attribute") {
                        sites.push(Site {
                            caller,
                            callee: node_text(a, src).into_owned(),
                            recv: py_ctor_recv(f, src)
                                .unwrap_or_else(|| recv_text(Some(f), Some(a), src)),
                            loc: line(c),
                            member: true,
                            local: inn.local,
                            at: c.start_byte(),
                            prop: false,
                            arg: false,
                        });
                    }
                }
                _ => {}
            }
            true
        });
        let is_bound = |name: &str, at: u32| {
            let r = bound.get(name);
            r.is_some_and(|r| r.iter().any(|&(lo, hi)| lo <= at && at < hi))
        };
        // imported is what name names by an import no other binding hides: one inside the
        // caller or a function around it before one of the module.
        let imported = |caller: &str, name: &str, hidden: bool| -> (String, bool) {
            if hidden {
                return (String::new(), false);
            }
            for s in py_chain(&parent, caller) {
                if let Some(val) = mods.get(&(s.to_string(), name.to_string())) {
                    return (val.clone(), true);
                }
            }
            let val = self
                .py_mods
                .as_ref()
                .and_then(|m| m.get(name))
                .map(|m| m.val.clone())
                .unwrap_or_default();
            (val, false)
        };
        let mut reads: HashSet<(String, String, String)> = HashSet::default();
        // The (caller, nested function) pairs that a direct call links.
        let mut nested_called: HashSet<(String, String)> = HashSet::default();
        let shadows = py_shadows(func, src, false);
        let recv_shadows = py_shadows(func, src, true);
        // A call of a function comes before its use as an argument.
        let calls = sites.iter().filter(|c| !c.arg);
        'sites: for c in calls.chain(sites.iter().filter(|c| c.arg)) {
            let n = self.b.res.calls.len();
            let mut modname;
            if c.arg {
                if py_shadowed(&shadows, &c.callee, c.at as usize)
                    || py_shadowed(&shadows, &format!("={}", c.callee), c.at as usize)
                {
                    continue;
                }
                let mut up = py_chain(&parent, &c.caller);
                if let Some(id) = up.find_map(|s| nested.get(&(s.to_string(), c.callee.clone()))) {
                    // A direct call of the pair hides it. The model folds the repeats.
                    let pair = (c.caller.clone(), id.clone());
                    if c.caller != *id && !nested_called.contains(&pair) {
                        self.b.res.edges.push(Edge {
                            source: (&c.caller).into(),
                            target: id.into(),
                            relation: Relation::INDIRECT_CALL,
                            context: "argument",
                            confidence: Confidence::INFERRED,
                            confidence_score: 0.85,
                            source_file: self.b.src,
                            source_location: c.loc,
                            ..Edge::default()
                        });
                    }
                    continue;
                }
                let hidden = py_shadowed(&recv_shadows, &c.callee, c.at as usize);
                let (val, in_fn) = imported(&c.caller, &c.callee, hidden);
                // Only a def of the file or a from-import proves what the name is.
                if hidden || !(val.contains(':') || !in_fn && self.py_defs.contains(&c.callee)) {
                    continue;
                }
                self.b.call_recv(&c.caller, &c.callee, INDIRECT_RECV, c.loc);
                modname = if val.contains(':') {
                    val
                } else {
                    String::new()
                };
            } else if !c.member {
                // D-364: before the defs, as a nearer parameter hides an enclosing def.
                if py_shadowed(&shadows, &c.callee, c.at as usize) {
                    continue;
                }
                // A def of an enclosing function hides every other of its name.
                for s in py_chain(&parent, &c.caller) {
                    if let Some(id) = nested.get(&(s.to_string(), c.callee.clone())) {
                        if c.caller != *id {
                            nested_called.insert((c.caller.clone(), id.clone()));
                            self.b.res.edges.push(Edge {
                                source: (&c.caller).into(),
                                target: id.into(),
                                relation: Relation::CALLS,
                                confidence: Confidence::EXTRACTED,
                                source_file: self.b.src,
                                source_location: c.loc,
                                ..Edge::default()
                            });
                        }
                        continue 'sites;
                    }
                }
                let (val, in_fn) = imported(&c.caller, &c.callee, is_bound(&c.callee, c.at));
                // A builtin names nothing of another file unless an import or a def of this
                // file has its name. A star import can bind any name.
                if val.is_empty()
                    && PY_BUILTINS.contains(c.callee.as_str())
                    && self.py_mods.is_some()
                    && !self.py_own.contains(&c.callee)
                {
                    // An import of a function around the call can name it even when another
                    // binding hides which one does.
                    let own = py_chain(&parent, &c.caller)
                        .any(|s| mods.contains_key(&(s.to_string(), c.callee.clone())));
                    if !own {
                        continue;
                    }
                }
                self.b.call(&c.caller, &c.callee, c.loc);
                modname = if val.contains(':') {
                    val
                } else {
                    String::new()
                };
                // An import in the function binds the callee to that and to nothing else, even
                // when it names no definition.
                if in_fn {
                    modname.push(':');
                }
            } else {
                let mut recv = c.recv.clone();
                if let Some(class) = recv.strip_prefix(PY_CTOR_RECV) {
                    // The name must be bound by a class or an import, and by nothing nearer.
                    let first = class.split('.').next().unwrap_or("");
                    let hidden = py_shadowed(&recv_shadows, first, c.at as usize);
                    let (val, in_fn) = imported(&c.caller, first, hidden);
                    let bound = if in_fn {
                        // ponytail: `import m` in a function is not followed.
                        val.contains(':')
                    } else {
                        !hidden
                            && !self.py_rebound.contains(first)
                            && (!val.is_empty()
                                || self.py_mods.is_none()
                                || self.py_own.contains(first)
                                || (self.py_paths.get(first)).is_some_and(|p| !p.1))
                    };
                    if bound {
                        self.b.call_recv(&c.caller, &c.callee, &recv, c.loc);
                    }
                    continue;
                }
                // The self of a local class has no node to bind on.
                if is_self_recv(&recv) && c.local {
                    continue;
                }
                // D-364: a local value, never the module or class of that name.
                let first = recv.split('.').next().unwrap_or("").to_string();
                let hidden = py_shadowed(&recv_shadows, &first, c.at as usize);
                let (val, in_fn) = imported(&c.caller, &recv, hidden);
                // #1020: statement order says whether `M` is still the module.
                if !hidden
                    && !in_fn
                    && !c.prop
                    && val.is_empty()
                    && let Some((stays, module)) = self.py_reordered.get(&recv)
                {
                    let stays = if *stays { '+' } else { '-' };
                    let recv = format!("{PY_ORDER_RECV}{stays}{module}\0{recv}");
                    self.b.call_recv(&c.caller, &c.callee, &recv, c.loc);
                    continue;
                }
                if c.prop && !val.is_empty() {
                    continue;
                }
                // Upstream gives a call on an external module to a top-level function, and to a
                // plain module-level import, alone.
                modname = val.clone();
                let once = (self.py_mods.as_ref())
                    .and_then(|m| m.get(&recv))
                    .is_some_and(|m| m.once);
                if !modname.is_empty()
                    && (!ext
                        || in_fn
                        || !once
                        || c.caller != caller_id
                        || val.contains(':')
                        || is_bound(&recv, c.at))
                {
                    modname.push(':');
                }
                let mut typed = false;
                if let Some(t) = types.get(&recv).filter(|t| !t.is_empty()) {
                    let at = py_chain(&parent, &c.caller)
                        .find_map(|s| typed_in.get(&(s.to_string(), recv.clone())));
                    let mut vals = at
                        .into_iter()
                        .flatten()
                        .map(|at| imported(at, t, is_bound(t, c.at)));
                    let val = vals.next();
                    // Two bindings that read two classes of the name: which one is unknown.
                    if val.as_ref().is_some_and(|v| vals.any(|o| o != *v)) {
                        continue;
                    }
                    match val {
                        // #679: an import inside a function names the class.
                        Some((val, true)) if val.contains(':') => {
                            modname = format!("{val}:");
                            recv = format!("{TS_TYPED_RECV}{t}\0{t}");
                        }
                        _ => recv = t.clone(),
                    }
                    typed = true;
                } else if let Some((field, t)) = recv
                    .strip_prefix("self.")
                    .and_then(|f| Some((f, fields.types.get(f)?)))
                    .filter(|(_, t)| !t.is_empty())
                {
                    // D-137: `self.repo.m()` with `repo` bound to one class.
                    recv = if t.starts_with(PY_NESTED_RECV) {
                        t.clone()
                    } else if let Some(val) = fields.froms.get(field) {
                        // #741: an import inside the method names the class.
                        modname = format!("{val}:");
                        format!("{TS_TYPED_RECV}{t}\0{t}")
                    } else {
                        format!("{TS_TYPED_RECV}{t}\0{recv}")
                    };
                    typed = true;
                } else if let Some(t) = self
                    .py_singletons
                    .get(&recv)
                    // ponytail: any binding of the name in the function hides the singleton.
                    .filter(|_| !bound.contains_key(&recv))
                {
                    typed = true;
                    recv.clone_from(t);
                } else if !c.prop
                    && c.caller == caller_id
                    && fix_params.contains(&recv)
                    && !mods.contains_key(&(c.caller.clone(), recv.clone()))
                    // no lambda around the call binds it
                    && !bound.get(&recv).is_some_and(|r| {
                        (r.iter()).any(|&(lo, hi)| lo != func.start_byte() && lo <= c.at && c.at < hi)
                    })
                {
                    recv.insert_str(0, PY_FIXTURE_RECV);
                } else if !is_self_recv(&recv) {
                    let own = is_self_recv(&first);
                    if hidden && !own {
                        continue;
                    }
                    let (val, in_fn) = imported(&c.caller, &first, own);
                    let name = |s: &str| s.chars().all(py_word);
                    if !own && recv.contains('.') && recv.split('.').all(name) {
                        // `a.b.f()`: `a.b` is the path of an `import a.b`, or an attribute of
                        // what `a` names. With no one binding of `a` it is neither.
                        let scope = py_chain(&parent, &c.caller)
                            .find(|s| mods.contains_key(&(s.to_string(), first.clone())))
                            .and_then(|s| paths.get(s));
                        let at = if in_fn { scope } else { Some(&self.py_paths) };
                        let under = |p: &String| {
                            let rest = recv.strip_prefix(p.as_str());
                            rest.is_some_and(|r| r.starts_with('.'))
                        };
                        match at.and_then(|p| p.get(&first)).filter(|p| !p.0.is_empty()) {
                            Some((_, true)) => continue,
                            Some((p, _)) if p.contains(&recv) => modname = format!("{recv}:"),
                            Some((p, _)) if p.iter().any(under) => {}
                            Some(_) => continue,
                            None if val.is_empty()
                                && self.py_mods.is_some()
                                && !self.py_own.contains(&first) =>
                            {
                                continue;
                            }
                            None => {}
                        }
                    }
                    if own || in_fn && !val.contains(':') {
                        recv.insert_str(0, PY_LOCAL_RECV);
                    }
                }
                if c.prop {
                    // Only a receiver typed as a call's is; `self` is, but not for a field the
                    // class assigns.
                    if !(typed || recv == "self" && !fields.types.contains_key(&c.callee))
                        || !reads.insert((c.caller.clone(), c.callee.clone(), recv.clone()))
                    {
                        continue;
                    }
                    recv.insert_str(0, PY_PROP_RECV);
                }
                self.b.call_recv(&c.caller, &c.callee, &recv, c.loc);
            }
            if self.b.res.calls.len() > n && !modname.is_empty() {
                while self.b.res.call_mods.len() < n {
                    self.b.res.call_mods.push(String::new());
                }
                self.b.res.call_mods.push(modname);
            }
        }
    }

    /// Go `pySuperclasses`: records an inherits edge per positional base class. Keyword
    /// arguments (`metaclass=M`) are not bases and are skipped.
    fn py_superclasses(&mut self, class_id: &str, n: Node<'t>, src: &[u8]) {
        let Some(args) = n.child_by_field_name("superclasses") else {
            return;
        };
        for i in 0..args.named_child_count() {
            let Some(arg) = args.named_child(i) else {
                continue;
            };
            if arg.kind() == "keyword_argument" {
                continue;
            }
            // Only a plain name gets a stub when no definition binds it.
            if arg.kind() == "identifier" {
                let before = self.b.res.type_refs.len();
                self.b
                    .ref_(class_id, &node_text(arg, src), "inherits", false, line(n));
                self.py_qual(before, arg, src);
                continue;
            }
            let before = self.b.res.type_refs.len();
            self.b.type_ref(
                class_id,
                &base_type_name(&node_text(arg, src)),
                "inherits",
                line(n),
            );
            self.py_qual(before, arg, src);
        }
    }

    /// Go `pyRefs`: records a references edge from the function or method id to each type its
    /// parameter and return annotations name, and to its decorators.
    fn py_refs(&mut self, id: &str, func: Node<'t>, deco: Option<Node<'t>>, src: &[u8]) {
        self.py_decorators(id, deco, src);
        if let Some(params) = func.child_by_field_name("parameters") {
            for i in 0..params.named_child_count() {
                if let Some(p) = params.named_child(i)
                    && matches!(p.kind(), "typed_parameter" | "typed_default_parameter")
                {
                    self.py_type_names(id, p.child_by_field_name("type"), src, line(func));
                }
            }
        }
        self.py_type_names(id, func.child_by_field_name("return_type"), src, line(func));
    }

    /// Go `pyTypeNames`: walks an annotation. A string annotation names nothing.
    fn py_type_names(&mut self, id: &str, n: Option<Node<'t>>, src: &[u8], loc: Loc) {
        let Some(n) = n else { return };
        match n.kind() {
            "identifier" | "attribute" => {
                // A module variable made by TypeVar is a type parameter, not a type.
                // `(ns).M` names M; `mk().M` is no annotation and names nothing.
                let name = if n.kind() == "attribute" && !py_has_call(n) {
                    field_text(n, "attribute", src)
                } else {
                    base_type_name(&node_text(n, src))
                };
                if !PY_TYPE_SKIP.contains(name.as_str())
                    && !self.py_type_vars.contains(&name)
                    && !py_is_tparam(n, &name, src)
                {
                    let before = self.b.res.type_refs.len();
                    self.b.ref_(id, &name, "references", false, loc);
                    self.py_qual(before, n, src);
                    self.py_rename(before);
                }
                return;
            }
            "keyword_argument" => {
                // Annotated[int, Field(gt=0)]: gt is no type.
                self.py_type_names(id, n.child_by_field_name("value"), src, loc);
                return;
            }
            _ => {}
        }
        for i in 0..n.named_child_count() {
            self.py_type_names(id, n.named_child(i), src, loc);
        }
    }

    /// Go `pyDecorators`: records a references edge from id to each decorator of the
    /// decorated_definition n.
    fn py_decorators(&mut self, id: &str, n: Option<Node<'t>>, src: &[u8]) {
        let Some(n) = n else { return };
        for i in 0..n.named_child_count() {
            let Some(d) = n.named_child(i) else { continue };
            if d.kind() != "decorator" || d.named_child_count() == 0 {
                continue;
            }
            let Some(mut expr) = d.named_child(0) else {
                continue;
            };
            // @x.setter is the property protocol.
            let text = node_text(expr, src);
            if text.ends_with(".setter") || text.ends_with(".getter") || text.ends_with(".deleter")
            {
                continue;
            }
            if expr.kind() == "call"
                && let Some(f) = expr.child_by_field_name("function")
            {
                expr = f;
            }
            let attr = expr;
            let mut name_node = Some(expr);
            if expr.kind() == "attribute" {
                name_node = expr.child_by_field_name("attribute");
            }
            let Some(name_node) = name_node.filter(|e| e.kind() == "identifier") else {
                continue;
            };
            let name = node_text(name_node, src);
            if !PY_DECO_SKIP.contains(&*name) {
                let before = self.b.res.type_refs.len();
                self.b.ref_(id, &name, "references", true, line(d));
                self.py_qual(before, attr, src);
                if let Some(t) = self.b.res.type_refs.get_mut(before) {
                    t.context = "decorator".into();
                }
            }
        }
    }
}

/// Go `(*builder).pyRationale` (`python.go:721`), a function of the `Builder` alone: a
/// deterministic post-pass mirroring upstream `_extract_python_rationale`: it captures
/// module/class/function docstrings and `# NOTE:`-style comments as "rationale" nodes, each with a
/// rationale_for edge to the file or the enclosing definition. No LLM is involved.
pub(crate) fn py_rationale(b: &mut Builder, root: Node<'_>, src: &[u8]) {
    let file_id = b.file_id.clone();
    // Module docstring: skipped for auto-generated files (Alembic, Django migrations, protobuf
    // stubs) whose module docstring is a revision annotation, not architectural rationale.
    if !is_autogenerated_python(src)
        && let Some((text, ln)) = py_docstring(Some(root), src)
    {
        b.add_rationale(&text, ln, &file_id);
    }
    // Class and function docstrings.
    py_walk_docstrings(b, root, &file_id, src);

    // Rationale comments (# NOTE:, # IMPORTANT:, ...).
    for (idx, raw) in src.split(|&c| c == b'\n').enumerate() {
        let t = bytes_trim_space(raw);
        if t.first() == Some(&b'#') {
            let stripped = go_text(t);
            if PY_RATIONALE_PREFIXES
                .iter()
                .any(|p| stripped.starts_with(*p))
            {
                b.add_rationale(&stripped, idx as i64 + 1, &file_id);
            }
        }
    }
}

/// D-111: whether name is a PEP 695 type parameter (`class C[T]`, `def f[T]()`) of a def or class
/// around n.
fn py_is_tparam(n: Node<'_>, name: &str, src: &[u8]) -> bool {
    let mut cur = n.parent();
    while let Some(a) = cur {
        if matches!(a.kind(), "function_definition" | "class_definition")
            && let Some(tp) = a.child_by_field_name("type_parameters")
        {
            for i in 0..tp.named_child_count() {
                // `T`, `T: int`, `*Ts`, `**P`: the name is the first identifier down the first child.
                let mut p = tp.named_child(i);
                while let Some(c) = p.filter(|c| c.kind() != "identifier") {
                    p = c.named_child(0);
                }
                if p.is_some_and(|p| node_text(p, src) == name) {
                    return true;
                }
            }
        }
        cur = a.parent();
    }
    false
}

/// Go `pyWalkDocstrings`: recurses the AST attaching each class/function docstring to its
/// definition node (rationale_for), mirroring upstream walk_docstrings. It descends into class
/// bodies but not function bodies, so nested definitions inside a method are not visited
/// (matching upstream).
fn py_walk_docstrings(b: &mut Builder, n: Node<'_>, parent_id: &str, src: &[u8]) {
    let mask = *PY_DEF_KINDS.get().expect("register_kinds");
    walk_kinds(Some(n), mask, |n| {
        match n.kind() {
            "class_definition" => {
                let name = field_text(n, "name", src);
                let body = n.child_by_field_name("body");
                if let Some(body) = body.filter(|_| !name.is_empty()) {
                    let nid = if parent_id == b.file_id {
                        b.id(&[&name])
                    } else {
                        b.child_id(parent_id, &name)
                    };
                    if let Some((text, ln)) = py_docstring(Some(body), src) {
                        b.add_rationale(&text, ln, &nid);
                    }
                    for i in 0..body.child_count() {
                        if let Some(c) = body.child(i) {
                            py_walk_docstrings(b, c, &nid, src);
                        }
                    }
                }
                return false;
            }
            "function_definition" => {
                let name = field_text(n, "name", src);
                let body = n.child_by_field_name("body");
                if let Some(body) = body.filter(|_| !name.is_empty()) {
                    let nid = if parent_id == b.file_id {
                        b.id(&[&name])
                    } else {
                        b.child_id(parent_id, &name)
                    };
                    if let Some((text, ln)) = py_docstring(Some(body), src) {
                        b.add_rationale(&text, ln, &nid);
                    }
                }
                return false;
            }
            _ => {}
        }
        true
    });
}

/// Go `pyModuleStem`: the final component of a `from ... import` module name, mirroring upstream
/// `_module_stem`: `util.math` -> `math`, `.helper` -> `helper`.
fn py_module_stem(module: Node<'_>, src: &[u8]) -> String {
    py_spec_stem(&node_text(module, src))
}

/// Go `pySpecStem`.
pub(crate) fn py_spec_stem(spec: &str) -> String {
    let text = spec.trim_matches('.');
    match text.rfind('.') {
        Some(i) => text[i + 1..].to_string(),
        None => text.to_string(),
    }
}

/// Go `pyBuiltins`: the functions and types of the Python builtins module. A bare call of one
/// names the builtin unless its file defines or imports the name. exit and quit are those of
/// the site module.
static PY_BUILTINS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    set(&[
        "abs",
        "aiter",
        "all",
        "anext",
        "any",
        "ascii",
        "bin",
        "bool",
        "breakpoint",
        "bytearray",
        "bytes",
        "callable",
        "chr",
        "classmethod",
        "compile",
        "complex",
        "delattr",
        "dict",
        "dir",
        "divmod",
        "enumerate",
        "eval",
        "exec",
        "filter",
        "float",
        "format",
        "frozenset",
        "getattr",
        "globals",
        "hasattr",
        "hash",
        "help",
        "hex",
        "id",
        "input",
        "int",
        "isinstance",
        "issubclass",
        "iter",
        "len",
        "list",
        "locals",
        "map",
        "max",
        "memoryview",
        "min",
        "next",
        "object",
        "oct",
        "open",
        "ord",
        "pow",
        "print",
        "property",
        "range",
        "repr",
        "reversed",
        "round",
        "set",
        "setattr",
        "slice",
        "sorted",
        "staticmethod",
        "str",
        "sum",
        "super",
        "tuple",
        "type",
        "vars",
        "zip",
        "__import__",
        "exit",
        "quit",
        // D-093: license, credits, copyright and the builtin exception and warning classes.
        "license",
        "credits",
        "copyright",
        "BaseException",
        "BaseExceptionGroup",
        "Exception",
        "ExceptionGroup",
        "GeneratorExit",
        "KeyboardInterrupt",
        "SystemExit",
        "ArithmeticError",
        "AssertionError",
        "AttributeError",
        "BufferError",
        "EOFError",
        "ImportError",
        "LookupError",
        "MemoryError",
        "NameError",
        "OSError",
        "ReferenceError",
        "RuntimeError",
        "StopAsyncIteration",
        "StopIteration",
        "SyntaxError",
        "SystemError",
        "TypeError",
        "ValueError",
        "FloatingPointError",
        "OverflowError",
        "ZeroDivisionError",
        "ModuleNotFoundError",
        "IndexError",
        "KeyError",
        "UnboundLocalError",
        "BlockingIOError",
        "ChildProcessError",
        "ConnectionError",
        "BrokenPipeError",
        "ConnectionAbortedError",
        "ConnectionRefusedError",
        "ConnectionResetError",
        "FileExistsError",
        "FileNotFoundError",
        "InterruptedError",
        "IsADirectoryError",
        "NotADirectoryError",
        "PermissionError",
        "ProcessLookupError",
        "TimeoutError",
        "NotImplementedError",
        "RecursionError",
        "IndentationError",
        "TabError",
        "UnicodeError",
        "UnicodeDecodeError",
        "UnicodeEncodeError",
        "UnicodeTranslateError",
        "EnvironmentError",
        "IOError",
        "WindowsError",
        "EncodingWarning",
        "Warning",
        "UserWarning",
        "DeprecationWarning",
        "PendingDeprecationWarning",
        "SyntaxWarning",
        "RuntimeWarning",
        "FutureWarning",
        "ImportWarning",
        "UnicodeWarning",
        "BytesWarning",
        "ResourceWarning",
        "PythonFinalizationError",
    ])
});

/// Go `pyClassName`: matches a bare capitalized name, the only annotation or callee taken as a
/// class.
static PY_CLASS_NAME: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^[A-Z]\w*$"));

/// D-236: [`PY_CLASS_NAME`], by itself or after dotted names (`mod.X`).
static PY_DOTTED_CLASS: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^(\w+\.)*[A-Z]\w*$"));

/// Go `pyLocalTyper` (`python.go:259`), as a function of the node: run over every node of a
/// function, it maps the locals to their class in `types`, from a parameter annotation
/// (`c: Client`) or a constructor binding (`c = Client()`). A local also bound by anything else
/// (assignment, unpacking, for, with, except, `:=`) maps to "". A parameter annotation in `scoped`
/// names a nested class of the class around: its class has the mark [`PY_NESTED_RECV`] (D-235), as
/// has one that `ret` finds so.
fn py_local_typer<'t>(
    c: Node<'t>,
    types: &mut HashMap<String, String>,
    src: &[u8],
    ret: &dyn Fn(Node<'_>) -> String,
    scoped: &PyScoped,
) -> Option<(Node<'t>, bool)> {
    let mut name: Option<Node<'t>> = None;
    match c.kind() {
        "typed_parameter" => name = c.named_child(0),
        "typed_default_parameter" => name = c.child_by_field_name("name"),
        "assignment" => {
            name = c.child_by_field_name("left");
            if let Some(nm) = name.filter(|nm| nm.kind() != "identifier") {
                py_untype(Some(nm), types, src);
            }
        }
        "for_statement" | "for_in_clause" => {
            py_untype(c.child_by_field_name("left"), types, src);
        }
        "as_pattern_target" => py_untype(Some(c), types, src),
        "named_expression" => py_untype(c.child_by_field_name("name"), types, src),
        _ => {}
    }
    let name = name.filter(|nm| nm.kind() == "identifier")?;
    let mut typ = field_text(c, "type", src);
    // #679: the class name is written in this statement, not in a return annotation.
    let mut own = true;
    if let Some(r) = c.child_by_field_name("right").filter(|_| typ.is_empty()) {
        if r.kind() == "none" {
            return None;
        }
        if r.kind() == "call" {
            typ = field_text(r, "function", src);
            // D-137: a call of a def whose return annotation names a class.
            if !PY_CLASS_NAME.match_string(&typ)
                && let Some(f) = r.child_by_field_name("function")
            {
                typ = ret(f);
                own = false;
            }
        }
    }
    if !PY_CLASS_NAME.match_string(typ.strip_prefix(PY_NESTED_RECV).unwrap_or(&typ)) {
        typ = String::new();
    } else if matches!(c.kind(), "typed_parameter" | "typed_default_parameter")
        && let Some(f) = c.parent().and_then(|p| p.parent())
        && (scoped.classes).contains(&(f.start_byte(), typ.clone()))
    {
        typ.insert_str(0, PY_NESTED_RECV);
    }
    bind_type(types, &node_text(name, src), &typ);
    Some((name, own))
}

/// D-137: the class a call of `f` returns, from the return annotation of the one def of that
/// name: a module-level def for `f()`, a method of the class around `func` for `self.f()`. A class
/// `scoped` gives the def is marked as in [`py_local_typer`].
fn py_call_ret(func: Node<'_>, f: Node<'_>, src: &[u8], scoped: &PyScoped) -> String {
    let mut memo = scoped.defs.borrow_mut();
    let (name, defs) = match f.kind() {
        // No class body starts at 0, so that is the key of the module.
        "identifier" => {
            let defs = memo.entry(0).or_insert_with(|| {
                let mut top = func;
                while let Some(p) = top.parent() {
                    top = p;
                }
                py_defs(top, src)
            });
            (node_text(f, src).into_owned(), defs)
        }
        "attribute"
            if f.child_by_field_name("object")
                .is_some_and(|o| node_text(o, src) == "self") =>
        {
            let mut p = func.parent();
            while let Some(n) = p.filter(|n| n.kind() != "class_definition") {
                p = n.parent();
            }
            let Some(body) = p.and_then(|k| k.child_by_field_name("body")) else {
                return String::new();
            };
            let defs = (memo.entry(body.start_byte())).or_insert_with(|| py_defs(body, src));
            (field_text(f, "attribute", src), defs)
        }
        _ => return String::new(),
    };
    match defs.get(&name).map(Vec::as_slice) {
        Some([d]) if scoped.classes.contains(d) => format!("{PY_NESTED_RECV}{}", d.1),
        Some([(_, t)]) if PY_CLASS_NAME.match_string(t) => t.clone(),
        _ => String::new(),
    }
}

/// The defs right in `scope`, a module or a class body, by name: the start and the return
/// annotation of each.
fn py_defs(scope: Node<'_>, src: &[u8]) -> PyDefs {
    let mut out = PyDefs::default();
    let mut kids = Vec::new();
    scope.named_children(&mut kids);
    for mut d in kids {
        if d.kind() == "decorated_definition" {
            let Some(x) = d.child_by_field_name("definition") else {
                continue;
            };
            d = x;
        }
        if d.kind() == "function_definition" {
            (out.entry(field_text(d, "name", src)).or_default())
                .push((d.start_byte(), field_text(d, "return_type", src)));
        }
    }
    out
}

/// [`py_defs`].
type PyDefs = HashMap<String, Vec<(u32, String)>>;

/// What [`py_local_typer`] and [`py_call_ret`] know of the file.
#[derive(Default)]
struct PyScoped {
    /// D-235: the nested classes an annotation of a method sees, by the start of its def.
    classes: HashSet<(u32, String)>,
    /// The [`py_defs`] of each scope asked for so far, by its start: a scan of the module for
    /// each `x = f()` is quadratic (#371).
    defs: RefCell<HashMap<u32, PyDefs>>,
}

/// D-236: whether pytest collects the file (upstream `_python_is_test_module`).
fn py_is_test_module(file: &str) -> bool {
    let base = path::base(file);
    base == "conftest.py"
        || base.ends_with("_test.py")
        || base.starts_with("test_") && base.ends_with(".py")
}

/// The decorators of the decorated_definition around `n`, each as its expression.
fn py_decorator_exprs(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let deco = n.parent().filter(|p| p.kind() == "decorated_definition");
    deco.into_iter().flat_map(|d| {
        (0..d.named_child_count())
            .filter_map(move |i| d.named_child(i))
            .filter(|c| c.kind() == "decorator")
            .filter_map(|c| c.named_child(0))
    })
}

/// The value of the keyword argument `name` of the call `call`.
fn py_keyword<'t>(call: Node<'t>, name: &str, src: &[u8]) -> Option<Node<'t>> {
    let args = call.child_by_field_name("arguments")?;
    (0..args.named_child_count())
        .filter_map(|i| args.named_child(i))
        .find(|a| a.kind() == "keyword_argument" && field_text(*a, "name", src) == name)
        .and_then(|a| a.child_by_field_name("value"))
}

/// The texts of the string literals under `n`.
fn py_strings(n: Node<'_>, src: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    super::builder::walk(Some(n), |c| {
        if c.kind() == "string_content" {
            out.push(node_text(c, src).into_owned());
        }
        true
    });
    out
}

/// D-236: the fixture name `func` defines: its own, or the `name=` of its decorator.
fn py_fixture_name(func: Node<'_>, src: &[u8]) -> Option<String> {
    py_decorator_exprs(func).find_map(|e| {
        let call = Some(e).filter(|e| e.kind() == "call");
        let f = call.map_or(Some(e), |c| c.child_by_field_name("function"))?;
        if !matches!(
            &*node_text(f, src),
            "pytest.fixture" | "fixture" | "pytest_asyncio.fixture"
        ) {
            return None;
        }
        let name = call.and_then(|c| py_keyword(c, "name", src));
        let name = name.and_then(|n| py_strings(n, src).pop());
        Some(name.unwrap_or_else(|| field_text(func, "name", src)))
    })
}

/// D-236: what `block`, the body of a module (`scope` "") or class, binds that is no fixture the
/// extractor knows: a def under a decorator, or `name = call()`. Each hides a farther fixture of
/// that name; recorded as `scope\tname`.
fn py_fixture_shadows(block: Node<'_>, scope: &str, src: &[u8], out: &mut Vec<String>) {
    super::builder::walk(Some(block), |c| {
        let name = match c.kind() {
            "function_definition" => (py_decorator_exprs(c).next().is_some()
                && py_fixture_name(c, src).is_none())
            .then(|| c.child_by_field_name("name"))
            .flatten(),
            "assignment" => (c.child_by_field_name("right"))
                .filter(|r| r.kind() == "call")
                .and_then(|_| c.child_by_field_name("left"))
                .filter(|l| l.kind() == "identifier"),
            _ => None,
        };
        if let Some(n) = name {
            out.push(format!("{scope}\t{}", node_text(n, src)));
        }
        !matches!(c.kind(), "function_definition" | "class_definition")
    });
}

/// D-236: whether the module around `func` assigns `name`: it is then not the class imported
/// under that name.
fn py_reassigned(func: Node<'_>, name: &str, src: &[u8]) -> bool {
    let mut root = func;
    while let Some(p) = root.parent() {
        root = p;
    }
    let mut found = false;
    super::builder::walk(Some(root), |c| {
        found |= c.kind() == "assignment" && field_text(c, "left", src) == name;
        !matches!(c.kind(), "function_definition" | "class_definition")
    });
    found
}

/// D-248: the names a module-level statement assigns. An assignment in a `try` that imports the
/// name is its fallback, not a rebind.
fn py_module_rebound(root: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    super::builder::walk(Some(root), |c| {
        match c.kind() {
            "lambda" => return false,
            "assignment"
            | "augmented_assignment"
            | "for_statement"
            | "function_definition"
            | "class_definition" => {
                // `N: T` binds nothing.
                if c.kind() == "assignment" && c.child_by_field_name("right").is_none() {
                    return true;
                }
                let mut names = HashSet::default();
                let def = matches!(c.kind(), "function_definition" | "class_definition");
                let target = c.child_by_field_name(if def { "name" } else { "left" });
                py_plain_targets(target, src, &mut names);
                let mut at = c.parent();
                while let Some(p) = at {
                    if p.kind() == "try_statement" {
                        super::builder::walk(Some(p), |i| {
                            py_import_names(i, src, &mut |name, val| {
                                if val.contains(':') {
                                    names.remove(name);
                                }
                            });
                            true
                        });
                    }
                    at = p.parent();
                }
                out.extend(names);
                // What a body binds is its own.
                return !def;
            }
            _ => {}
        }
        true
    });
    out
}

/// D-265: a name a module or class body assigns or annotates.
struct PyValue {
    name: String,
    loc: Loc,
    /// `N = value`, without an annotation: what makes an Enum member.
    plain: bool,
    /// D-366: every value it takes is a type, so the name is a type alias.
    alias: bool,
}

fn py_has_call(n: Node<'_>) -> bool {
    let mut call = false;
    super::builder::walk(Some(n), |c| {
        call |= c.kind() == "call";
        true
    });
    call
}

/// D-366: whether `r` makes `name` a type alias: a `typing` form or a builtin generic with a
/// subscript, or a `|` union, that does not mean `name` itself.
fn py_is_type_form(r: Node<'_>, name: &str, src: &[u8]) -> bool {
    let form = match r.kind() {
        "subscript" => PY_TYPE_SKIP.contains(base_type_name(&field_text(r, "value", src)).as_str()),
        // a union with a set, dict or number literal is arithmetic
        "binary_operator" => {
            field_text(r, "operator", src) == "|"
                && !["left", "right"].iter().any(|side| {
                    r.child_by_field_name(side)
                        .is_some_and(|o| matches!(o.kind(), "set" | "dictionary" | "integer"))
                })
        }
        _ => false,
    };
    // `N = Optional[b.N]` does mean N, quoted or not; a bare `"N"` inside is recursion.
    let mut own = false;
    let dotted = format!(".{name}");
    super::builder::walk(Some(r), |c| {
        own |= match c.kind() {
            "identifier" => node_text(c, src) == name,
            "string" => {
                let text = node_text(c, src);
                text.match_indices(&dotted).any(|(i, _)| {
                    let next = text[i + dotted.len()..].chars().next();
                    !next.is_some_and(|n| n.is_ascii_alphanumeric() || n == '_')
                })
            }
            _ => false,
        };
        true
    });
    form && !own
}

/// D-265: the names the assignments of `block`, a module or class body, bind, each at its first,
/// also those under an `if`, `try`, `with`, `for`, `while` or `match`. Not a name a def, class,
/// type alias or import of `block` binds too, which has its node there, nor a `TypeAlias` or
/// `NewType` (D-094), nor one of underscores alone. An `ERROR` is not entered: what it holds may
/// be the body of a function.
fn py_scope_values(block: Node<'_>, src: &[u8]) -> Vec<PyValue> {
    let mut out: Vec<PyValue> = Vec::new();
    let mut seen = HashSet::default();
    let mut other = HashSet::default();
    // names that some assignment gives a value
    let mut values = HashSet::default();
    super::builder::walk(Some(block), |c| {
        match c.kind() {
            "function_definition" | "class_definition" => {
                other.insert(field_text(c, "name", src));
                return false;
            }
            "type_alias_statement" => {
                let left = field_text(c, "left", src);
                let name = trim_space(left.split('[').next().unwrap_or(""));
                other.insert(name.to_string());
                return false;
            }
            "import_statement" | "import_from_statement" => {
                py_import_names(c, src, &mut |name, _| {
                    other.insert(name.to_string());
                });
                return false;
            }
            "lambda" | "ERROR" => return false,
            "assignment" => {
                let ann = c.child_by_field_name("type");
                let right = c.child_by_field_name("right");
                if ann.is_some_and(|t| base_type_name(&node_text(t, src)) == "TypeAlias")
                    || right.is_some_and(|r| {
                        r.kind() == "call"
                            && base_type_name(&field_text(r, "function", src)) == "NewType"
                    })
                {
                    other.insert(field_text(c, "left", src));
                }
                super::builder::walk(c.child_by_field_name("left"), |t| {
                    if t.kind() == "identifier" {
                        let name = node_text(t, src).into_owned();
                        let alias = right.is_some_and(|r| py_is_type_form(r, &name, src));
                        if right.is_some() && !alias {
                            values.insert(name.clone());
                        }
                        if name.bytes().any(|b| b != b'_') && seen.insert(name.clone()) {
                            out.push(PyValue {
                                name,
                                loc: line(t),
                                plain: ann.is_none(),
                                alias,
                            });
                        }
                    }
                    !matches!(t.kind(), "attribute" | "subscript")
                });
            }
            _ => {}
        }
        true
    });
    out.retain(|v| !other.contains(&v.name));
    for v in &mut out {
        v.alias = v.alias && !values.contains(&v.name);
    }
    out
}

/// D-265: whether a base of the class `n` is one of the stdlib `enum` module.
// ponytail: by name alone, and not through an Enum subclass of the corpus: its members are fields.
fn py_is_enum(n: Node<'_>, src: &[u8]) -> bool {
    let Some(bases) = n.child_by_field_name("superclasses") else {
        return false;
    };
    (0..bases.named_child_count())
        .filter_map(|i| bases.named_child(i))
        .filter(|b| matches!(b.kind(), "identifier" | "attribute"))
        .any(|b| {
            matches!(
                node_text(b, src).rsplit('.').next().unwrap_or(""),
                "Enum" | "IntEnum" | "StrEnum" | "Flag" | "IntFlag" | "ReprEnum"
            )
        })
}

/// The plain names a binding target binds: `x.a = ...` and `x[0] = ...` bind none.
fn py_plain_targets(t: Option<Node<'_>>, src: &[u8], out: &mut HashSet<String>) {
    let Some(t) = t else { return };
    match t.kind() {
        "identifier" => {
            out.insert(node_text(t, src).into_owned());
        }
        "attribute" | "subscript" => {}
        _ => {
            for i in 0..t.named_child_count() {
                py_plain_targets(t.named_child(i), src, out);
            }
        }
    }
}

/// The names that `c`, a node of a `case` pattern, captures.
fn py_case_targets(c: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    match c.kind() {
        "splat_pattern" => py_plain_targets(Some(c), src, out),
        // The N of `case [x] as N:` has no field.
        "case_pattern" => {
            for i in 0..c.named_child_count() {
                let Some(a) = c.named_child(i).filter(|a| a.kind() == "as_pattern") else {
                    continue;
                };
                let last = a.named_child(a.named_child_count().saturating_sub(1));
                py_plain_targets(last, src, out);
            }
        }
        // `case N:` captures N; `case N.x:` and `case N():` read it.
        "dotted_name" if c.named_child_count() == 1 => {
            let kind = c.parent().map_or("", |p| p.kind());
            if matches!(kind, "case_pattern" | "keyword_pattern" | "dict_pattern") {
                py_plain_targets(c.named_child(0), src, out);
            }
        }
        _ => {}
    }
}

/// D-364: for one name, the byte ranges where a binding of it starts to decide what a bare call
/// reads: `true`, a parameter or local that hides every definition; `false`, a def, import or
/// `global` that the ordinary lookup reads.
type PyShadows = HashMap<String, Vec<(usize, usize, bool)>>;

/// D-364 (#389, upstream #5418 for parameters): the ranges of every def, lambda and
/// comprehension of `func`, in one walk. A parameter hides a name; so does a local or
/// comprehension variable, unless an assignment takes it from that very name
/// (`core = nx.core`). Defaults and decorators are outside the range of their def. With `recv` the
/// name is the receiver of a member call (upstream #6163), which every local hides, a def and a
/// `match` capture too. Without `recv`, the key `=name` holds the scopes that bind a def or an import
/// of the name and assign it something else too (#929).
fn py_shadows(func: Node<'_>, src: &[u8], recv: bool) -> PyShadows {
    let mut out = PyShadows::default();
    super::builder::walk(Some(func), |c| {
        match c.kind() {
            "function_definition" | "lambda" => py_scope_shadows(c, src, recv, &mut out),
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                let mut targets = HashSet::default();
                let mut first = None;
                for i in 0..c.named_child_count() {
                    let Some(f) = c.named_child(i) else { continue };
                    if f.kind() == "for_in_clause" {
                        py_plain_targets(f.child_by_field_name("left"), src, &mut targets);
                        first = first.or_else(|| f.child_by_field_name("right"));
                    }
                }
                // The first iterable is read outside the comprehension.
                let (lo, hi) = (c.start_byte() as usize, c.end_byte() as usize);
                let skip = first.map_or((hi, hi), |f| {
                    (f.start_byte() as usize, f.end_byte() as usize)
                });
                for n in targets {
                    let r = out.entry(n).or_default();
                    r.push((lo, skip.0, true));
                    r.push((skip.1, hi, true));
                }
            }
            _ => {}
        }
        true
    });
    out
}

/// The ranges of the def or lambda `scope`, over its body.
fn py_scope_shadows(scope: Node<'_>, src: &[u8], recv: bool, out: &mut PyShadows) {
    let Some(body) = scope.child_by_field_name("body") else {
        return;
    };
    let (mut rebound, mut hidden, mut same) =
        (HashSet::default(), HashSet::default(), HashSet::default());
    let mut global = HashSet::default();
    if let Some(p) = scope.child_by_field_name("parameters") {
        py_bind(p, src, true, &mut hidden);
    }
    let params = hidden.clone();
    super::builder::walk(Some(body), |c| {
        let target = match c.kind() {
            "function_definition" | "class_definition" => {
                let names = if recv { &mut hidden } else { &mut rebound };
                py_plain_targets(c.child_by_field_name("name"), src, names);
                return false;
            }
            "lambda" => return false,
            // A `:=` in a comprehension binds in the function around it.
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => return recv,
            "splat_pattern" | "case_pattern" | "dotted_name" if recv => {
                py_case_targets(c, src, &mut hidden);
                None
            }
            "delete_statement" if recv => {
                for i in 0..c.named_child_count() {
                    py_plain_targets(c.named_child(i), src, &mut hidden);
                }
                None
            }
            "global_statement" => {
                py_plain_targets(Some(c), src, &mut global);
                None
            }
            "import_statement" | "import_from_statement" => {
                py_bind(c, src, true, &mut rebound);
                None
            }
            "assignment" | "augmented_assignment" | "for_statement" => {
                c.child_by_field_name("left")
            }
            "named_expression" => c.child_by_field_name("name"),
            "as_pattern" => c.child_by_field_name("alias"),
            _ => None,
        };
        if target.is_none() {
            return true;
        }
        let mut names = HashSet::default();
        py_plain_targets(target, src, &mut names);
        if let Some(value) = c
            .child_by_field_name("right")
            .or_else(|| c.child_by_field_name("value"))
            && !names.is_empty()
        {
            super::builder::walk(Some(value), |v| {
                if v.kind() == "identifier" && names.contains(node_text(v, src).as_ref()) {
                    same.insert(node_text(v, src).into_owned());
                }
                true
            });
        }
        hidden.extend(names);
        true
    });
    let range = (body.start_byte() as usize, body.end_byte() as usize);
    if recv {
        hidden.retain(|n| !global.contains(n));
        rebound.retain(|n| !hidden.contains(n));
    }
    rebound.extend(global);
    for n in &hidden {
        if !recv && rebound.contains(n) && !params.contains(n) && !same.contains(n) {
            let r = out.entry(format!("={n}")).or_default();
            r.push((range.0, range.1, true));
        }
        if !rebound.contains(n) && (recv || params.contains(n) || !same.contains(n)) {
            out.entry(n.clone())
                .or_default()
                .push((range.0, range.1, true));
        }
    }
    for n in rebound {
        out.entry(n).or_default().push((range.0, range.1, false));
    }
}

/// Whether the innermost binding around the byte `at` hides `name`.
fn py_shadowed(shadows: &PyShadows, name: &str, at: usize) -> bool {
    let around = shadows.get(name).into_iter().flatten();
    around
        .filter(|(lo, hi, _)| *lo <= at && at < *hi)
        .min_by_key(|(lo, hi, _)| hi - lo)
        .is_some_and(|r| r.2)
}

/// D-236: the names the body of `func` binds anew in its own scope. Imports are not among them.
fn py_rebound(func: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    super::builder::walk(func.child_by_field_name("body"), |c| {
        match c.kind() {
            "lambda" => return false,
            "function_definition" => {
                py_plain_targets(c.child_by_field_name("name"), src, &mut out);
                super::builder::walk(Some(c), |g| {
                    if g.kind() == "nonlocal_statement" {
                        py_plain_targets(Some(g), src, &mut out);
                    }
                    true
                });
                return false;
            }
            "class_definition" => py_plain_targets(c.child_by_field_name("name"), src, &mut out),
            "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                py_plain_targets(c.child_by_field_name("left"), src, &mut out);
            }
            "named_expression" => py_plain_targets(c.child_by_field_name("name"), src, &mut out),
            "as_pattern" => py_plain_targets(c.child_by_field_name("alias"), src, &mut out),
            "global_statement" | "nonlocal_statement" | "delete_statement" | "case_pattern" => {
                py_plain_targets(Some(c), src, &mut out);
            }
            _ => {}
        }
        true
    });
    out
}

/// The identifier parameters of `func` (no annotation, no default, no star), but self and cls.
fn py_plain_params(func: Node<'_>, src: &[u8]) -> Vec<String> {
    let params = func.child_by_field_name("parameters");
    (0..params.map_or(0, |p| p.named_child_count()))
        .filter_map(|i| params.and_then(|p| p.named_child(i)))
        .filter(|p| p.kind() == "identifier")
        .map(|p| node_text(p, src).into_owned())
        .filter(|n| n != "self" && n != "cls")
        .collect()
}

/// D-236: the `pytestmark = ...` and `... = ...parametrize(...)` assignments outside the defs,
/// each with the module or class around it.
fn py_pytestmarks<'t>(root: Node<'t>, src: &[u8]) -> Vec<(Node<'t>, Node<'t>)> {
    let mut out = Vec::new();
    super::builder::walk(Some(root), |c| {
        if c.kind() == "assignment"
            && (field_text(c, "left", src) == "pytestmark"
                || field_text(c, "right", src).contains("parametrize"))
        {
            let mut scope = c;
            while let Some(p) = scope.parent() {
                scope = p;
                if p.kind() == "class_definition" {
                    break;
                }
            }
            out.push((scope, c));
        }
        c.kind() != "function_definition"
    });
    out
}

/// D-236: the parameters of the test or fixture `func` that a fixture of their name fills: not one
/// the body rebinds, a `parametrize` without `indirect` gives a value, or `@patch` passes a mock.
/// ponytail: `pytest_generate_tests` and hypothesis `@given` are not read.
fn py_fixture_params(
    func: Node<'_>,
    assigns: &[(Node<'_>, Node<'_>)],
    src: &[u8],
) -> HashSet<String> {
    // The decorators of the def and of the classes around it, and their `pytestmark`s.
    let mut marks: Vec<Node<'_>> = py_decorator_exprs(func).collect();
    let mut at = func.parent();
    while let Some(n) = at {
        if n.kind() == "class_definition" {
            marks.extend(py_decorator_exprs(n));
        }
        at = n.parent();
    }
    let named = |name: &str| {
        let name = name.to_string();
        (assigns.iter())
            .filter(move |(_, a)| field_text(*a, "left", src) == name)
            .filter_map(|&(s, a)| Some((s, a.child_by_field_name("right")?)))
    };
    marks.extend(
        named("pytestmark")
            .filter(|(s, _)| s.start_byte() <= func.start_byte() && func.end_byte() <= s.end_byte())
            .map(|(_, m)| m),
    );
    // a mark held in a variable of the module
    let mut held: Vec<Node<'_>> = Vec::new();
    for &m in &marks {
        super::builder::walk(Some(m), |c| {
            if c.kind() == "identifier" {
                held.extend(named(&node_text(c, src)).map(|(_, v)| v));
            }
            true
        });
    }
    marks.extend(held);
    let mut patched = 0;
    let mut given: HashSet<String> = HashSet::default();
    let mut unread = false;
    for m in marks {
        super::builder::walk(Some(m), |c| {
            if c.kind() != "call" {
                return true;
            }
            let f = field_text(c, "function", src);
            if f == "patch" || f.ends_with(".patch") || f.ends_with("patch.object") {
                patched += 1;
            }
            if !f.ends_with("parametrize") {
                return true;
            }
            let first = c
                .child_by_field_name("arguments")
                .and_then(|a| a.named_child(0))
                .filter(|a| a.kind() != "keyword_argument");
            let names = first.or_else(|| py_keyword(c, "argnames", src));
            let indirect = py_keyword(c, "indirect", src);
            if indirect.is_some_and(|i| i.kind() == "true") {
                return false;
            }
            let indirect = indirect.map_or_else(Vec::new, |i| py_strings(i, src));
            match names.filter(|n| matches!(n.kind(), "string" | "list" | "tuple")) {
                Some(n) => given.extend(
                    (py_strings(n, src).iter())
                        .flat_map(|s| s.split(','))
                        .map(|s| trim_space(s).to_string())
                        .filter(|s| !indirect.contains(s)),
                ),
                None => unread = true,
            }
            false
        });
    }
    if unread {
        return HashSet::default();
    }
    let rebound = py_rebound(func, src);
    (py_plain_params(func, src).into_iter())
        .skip(patched)
        .filter(|n| !rebound.contains(n) && !given.contains(n))
        .collect()
}

/// The class a return annotation names, as upstream `_python_annotation_class`: `X`, `mod.X`, or
/// that of `Iterator[...]` and its like.
fn py_annotation_class(n: Node<'_>, src: &[u8]) -> Option<String> {
    match n.kind() {
        "type" => py_annotation_class(n.named_child(0)?, src),
        "identifier" | "attribute" => Some(node_text(n, src).into_owned()),
        "generic_type" => {
            let head = node_text(n.named_child(0)?, src);
            if !matches!(
                &*head,
                "Iterator"
                    | "Iterable"
                    | "Generator"
                    | "AsyncIterator"
                    | "AsyncIterable"
                    | "AsyncGenerator"
            ) {
                return None;
            }
            py_annotation_class(n.named_child(1)?.named_child(0)?, src)
        }
        _ => None,
    }
}

/// D-236: the class the fixture `func` gives, as written (`X`, `mod.X`), or "" when that is not
/// one class. A return annotation alone decides; else every `return` and `yield` of a value must
/// name it, as `X()`, `mod.X()` or a local of one class.
fn py_fixture_type(func: Node<'_>, src: &[u8], scoped: &PyScoped) -> String {
    let class = |t: &str| PY_DOTTED_CLASS.match_string(t);
    let first = |t: &str| t.split('.').next().unwrap_or("").to_string();
    if let Some(ann) = func.child_by_field_name("return_type") {
        return py_annotation_class(ann, src)
            .filter(|t| class(t) && !scoped.classes.contains(&(func.start_byte(), first(t))))
            .unwrap_or_default();
    }
    // The locals of the fixture's own scope, as py_local_typer types them; a parameter without
    // an annotation and a `+=` leave none.
    let mut types: HashMap<String, String> = HashMap::default();
    for p in py_plain_params(func, src) {
        bind_type(&mut types, &p, "");
    }
    let ret = |f: Node<'_>| py_call_ret(func, f, src, scoped);
    let mut returned: Vec<Node<'_>> = Vec::new();
    let mut from = false;
    for part in ["parameters", "body"] {
        super::builder::walk(func.child_by_field_name(part), |c| {
            match c.kind() {
                "function_definition" | "class_definition" | "lambda" => return false,
                "return_statement" => returned.extend(c.named_child(0)),
                "yield" => {
                    from |= (0..c.child_count())
                        .any(|i| c.child(i).is_some_and(|k| k.kind() == "from"));
                    returned.extend(c.named_child(0));
                }
                "augmented_assignment" => {
                    py_untype(c.child_by_field_name("left"), &mut types, src);
                }
                _ => {}
            }
            py_local_typer(c, &mut types, src, &ret, scoped);
            true
        });
    }
    let mut own = py_rebound(func, src);
    own.extend(py_plain_params(func, src));
    let mut found: HashSet<String> = HashSet::default();
    for v in returned {
        let t = match v.kind() {
            "call" => Some(field_text(v, "function", src)).filter(|t| !own.contains(&first(t))),
            "identifier" => types
                .get(node_text(v, src).as_ref())
                // a class the fixture defines or assigns is not the module's
                .filter(|t| !own.contains(*t))
                .cloned(),
            _ => None,
        };
        found.insert(t.filter(|t| class(t)).unwrap_or_default());
    }
    match found.into_iter().collect::<Vec<_>>().as_slice() {
        [t] if !from => t.clone(),
        _ => String::new(),
    }
}

/// D-137: whether a decorator of the def reads as a getter (upstream `_python_is_property`).
fn py_is_property(deco: Node<'_>, src: &[u8]) -> bool {
    (0..deco.named_child_count())
        .filter_map(|i| deco.named_child(i))
        .filter(|d| d.kind() == "decorator")
        .filter_map(|d| d.named_child(0))
        .any(|e| {
            let t = node_text(e, src);
            matches!(
                &*t,
                "property" | "cached_property" | "functools.cached_property"
            ) || t.ends_with(".getter")
        })
}

/// #861 (upstream #5892, #5955): Python discards an `@overload` stub, so its node and the edge from
/// its owner move to the def that follows. `n` is a def of `id`, and `nodes` the number of nodes
/// before it added its own.
fn py_overload(
    res: &mut Result,
    stubs: &mut HashMap<String, (usize, usize)>,
    id: &str,
    n: Node<'_>,
    nodes: usize,
    src: &[u8],
) {
    if py_is_overload(n, src) {
        if res.nodes.len() > nodes {
            stubs.insert(id.to_string(), (res.nodes.len() - 1, res.edges.len() - 1));
        }
    } else if let Some((node, edge)) = stubs.remove(id) {
        res.nodes[node].source_location = line(n).to_string().into();
        res.edges[edge].source_location = line(n);
    }
}

/// #861: whether the decorators of the def `n` have `@overload`, `@typing.overload` or their like.
fn py_is_overload(n: Node<'_>, src: &[u8]) -> bool {
    let Some(deco) = n.parent().filter(|p| p.kind() == "decorated_definition") else {
        return false;
    };
    (0..deco.named_child_count())
        .filter_map(|i| deco.named_child(i))
        .filter(|d| d.kind() == "decorator")
        .filter_map(|d| d.named_child(0))
        .any(|e| {
            let t = node_text(e, src);
            t == "overload" || t.ends_with(".overload")
        })
}

/// #861: the receiver of the method call `f` when it is `C()` or `mod.C()`: the class, marked.
fn py_ctor_recv(f: Node<'_>, src: &[u8]) -> Option<String> {
    let made = f.child_by_field_name("object")?;
    let class = field_text(made, "function", src);
    (made.kind() == "call" && PY_DOTTED_CLASS.match_string(&class))
        .then(|| format!("{PY_CTOR_RECV}{class}"))
}

/// D-137: `x.a(...)` is a call and `x.a = ...`, `for x.a in ...`, `del x.a` store; neither reads
/// `a`. `x.a += ...` does.
fn py_is_call_or_store(a: Node<'_>) -> bool {
    let mut child = a;
    let mut parent = a.parent();
    while let Some(p) = parent.filter(|p| {
        matches!(
            p.kind(),
            "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern"
        )
    }) {
        child = p;
        parent = p.parent();
    }
    let Some(p) = parent else { return false };
    let is = |f: &str| {
        p.child_by_field_name(f).is_some_and(|n| {
            (n.start_byte(), n.end_byte()) == (child.start_byte(), child.end_byte())
        })
    };
    match p.kind() {
        "call" => is("function"),
        "assignment" | "for_statement" | "for_in_clause" => is("left"),
        "delete_statement" => true,
        _ => false,
    }
}

/// D-137: the module-level `g = Ctor()` whose name the file binds nowhere else (upstream's
/// module singleton): name -> `Ctor`.
/// The second set is the names bound once, to an object (`py_is_object`).
fn py_singletons(root: Node<'_>, src: &[u8]) -> (HashMap<String, String>, HashSet<String>) {
    let mut count: HashMap<String, u32> = HashMap::default();
    let mut typ: HashMap<String, String> = HashMap::default();
    let mut objects: HashSet<String> = HashSet::default();
    for i in 0..root.child_count() {
        let Some(st) = root.child(i) else { continue };
        let mut names: HashSet<String> = HashSet::default();
        py_binds(st, src, false, &mut names);
        for n in names {
            *count.entry(n).or_default() += 1;
        }
        if let Some(a) = st
            .named_child(0)
            .filter(|a| st.kind() == "expression_statement" && a.kind() == "assignment")
            && let (Some(l), Some(r)) = (
                a.child_by_field_name("left"),
                a.child_by_field_name("right"),
            )
            && l.kind() == "identifier"
        {
            let name = node_text(l, src).into_owned();
            if py_is_object(r, src) {
                objects.insert(name.clone());
            }
            if r.kind() == "call" {
                let t = field_text(r, "function", src);
                if PY_CLASS_NAME.match_string(&t) {
                    typ.insert(name, t);
                }
            }
        }
    }
    typ.retain(|n, _| count.get(n) == Some(&1));
    objects.retain(|n| count.get(n) == Some(&1));
    (typ, objects)
}

/// #679: the value r is an object the file makes itself, so no module. A call with a string
/// argument can be a lazy loader (`LazyLoader('pkg.sub')`).
fn py_is_object(r: Node<'_>, src: &[u8]) -> bool {
    match r.kind() {
        "string" | "integer" | "float" | "true" | "false" | "list" | "dictionary" | "set"
        | "tuple" => true,
        "call" => {
            let f = field_text(r, "function", src);
            (f == "object" || PY_CLASS_NAME.match_string(&f))
                && !field_text(r, "arguments", src).contains(['\'', '"'])
        }
        _ => false,
    }
}

impl Py<'_> {
    /// Go `pyQual`: marks the type reference added since `before` as qualified when n is `q.Name`,
    /// `q.Name[...]` or `q.Name(...)`, and (D-235) as scoped when its first name is a class or an
    /// import of the class body that holds n.
    fn py_qual(&mut self, before: usize, n: Node<'_>, src: &[u8]) {
        let n = match n.kind() {
            "subscript" => n.child_by_field_name("value"),
            "call" => n.child_by_field_name("function"),
            _ => Some(n),
        };
        let Some(t) = self.b.res.type_refs.get_mut(before) else {
            return;
        };
        if let Some(o) = n
            .filter(|n| n.kind() == "attribute")
            .and_then(|n| n.child_by_field_name("object"))
        {
            // `(ns).M` is `ns.M`; the parentheses of a call stay.
            let text = node_text(o, src);
            t.qual = if py_has_call(o) {
                text.into_owned().into()
            } else {
                text.replace(['(', ')'], "").into()
            };
        }
        let first = t.qual.split('.').next().filter(|f| !f.is_empty());
        t.scoped = self
            .py_scope
            .last()
            .is_some_and(|s| s.contains_key(first.unwrap_or(&t.name)));
    }

    /// D-366: an annotation reads what the module binds an imported name to later (`Config = Local`).
    fn py_rename(&mut self, before: usize) {
        let refs = &mut self.b.res.type_refs;
        let Some(t) = refs.get_mut(before).filter(|t| {
            t.qual.is_empty() && !t.scoped && self.py_renamed.contains_key(t.name.as_str())
        }) else {
            return;
        };
        let to = &self.py_renamed[t.name.as_str()];
        let (qual, name) = to.rsplit_once('.').unwrap_or(("", to));
        if PY_TYPE_SKIP.contains(name) || self.py_type_vars.contains(name) {
            refs.truncate(before);
        } else {
            // The syntax has the context under the name as written.
            t.context = super::type_context::context_at(t.loc, &t.name).into();
            (t.qual, t.name) = (qual.into(), name.into());
        }
    }

    /// D-137: the `self.x` fields the methods of the class around `func` give one class each
    /// (an annotation, `Ctor()`, or a parameter an annotation types); `""` for a field they
    /// bind to anything else or to two classes. `func` outside a class has none.
    fn py_class_fields(&mut self, func: Node<'_>, src: &[u8]) -> Rc<PyFields> {
        let mut p = func.parent();
        while let Some(n) = p.filter(|n| n.kind() != "class_definition") {
            p = n.parent();
        }
        let Some(class) = p else {
            return Rc::default();
        };
        if let Some(f) = self.py_fields.get(&class.start_byte()) {
            return Rc::clone(f);
        }
        let mut fields: HashMap<String, String> = HashMap::default();
        // #741: field -> what its class name is read as
        let mut froms: HashMap<String, PyRead> = HashMap::default();
        // what the class name is read as outside the methods: the import of the module
        let outer = |name: &str| PyRead {
            val: (self.py_mods.as_ref().and_then(|m| m.get(name)))
                .map(|m| m.val.clone())
                .unwrap_or_default(),
            inner: false,
        };
        let body = class.child_by_field_name("body");
        for i in 0..body.map_or(0, |b| b.named_child_count()) {
            let Some(mut m) = body.and_then(|b| b.named_child(i)) else {
                continue;
            };
            if m.kind() == "decorated_definition" {
                let Some(d) = m.child_by_field_name("definition") else {
                    continue;
                };
                m = d;
            }
            if m.kind() != "function_definition" {
                continue;
            }
            // The method's locals as py_local_typer types them: a name bound twice is "".
            let mut params: HashMap<String, String> = HashMap::default();
            let ret = |f: Node<'_>| py_call_ret(m, f, src, &self.py_scoped);
            let mods = py_body_imports(m, src);
            let read = |name: &str| match mods.get(name).filter(|v| v.contains(':')) {
                Some(val) => PyRead {
                    val: val.clone(),
                    inner: true,
                },
                None => outer(name),
            };
            // local -> what its class name is read as
            let mut locals: HashMap<String, PyRead> = HashMap::default();
            for part in ["parameters", "body"] {
                super::builder::walk(m.child_by_field_name(part), |c| {
                    if matches!(
                        c.kind(),
                        "function_definition" | "class_definition" | "lambda"
                    ) {
                        return false;
                    }
                    let named = py_local_typer(c, &mut params, src, &ret, &self.py_scoped);
                    if let Some((n, own)) = named {
                        let n = node_text(n, src).into_owned();
                        let t = params.get(&n).cloned().unwrap_or_default();
                        // A parameter's annotation and a return annotation are read outside.
                        let from = if part == "body" && own {
                            read(&t)
                        } else {
                            outer(&t)
                        };
                        if !py_read_merge(&mut locals, &n, from) {
                            params.insert(n, String::new());
                        }
                    }
                    true
                });
            }
            super::builder::walk(m.child_by_field_name("body"), |c| {
                if matches!(
                    c.kind(),
                    "function_definition" | "class_definition" | "lambda"
                ) {
                    return false;
                }
                if c.kind() != "assignment" {
                    return true;
                }
                let Some(left) = c.child_by_field_name("left") else {
                    return true;
                };
                let multi = left.kind() != "attribute";
                let targets: Vec<Node<'_>> = if multi {
                    (0..left.named_child_count())
                        .filter_map(|k| left.named_child(k))
                        .collect()
                } else {
                    vec![left]
                };
                let mut typ = field_text(c, "type", src);
                // The local whose type the field takes, if it takes one.
                let mut local = None;
                if let Some(r) = c.child_by_field_name("right").filter(|_| typ.is_empty()) {
                    match r.kind() {
                        "none" => return true,
                        "call" => typ = field_text(r, "function", src),
                        "identifier" => {
                            local = Some(node_text(r, src));
                            typ = params
                                .get(node_text(r, src).as_ref())
                                .cloned()
                                .unwrap_or_default();
                        }
                        _ => {}
                    }
                }
                let class = typ.strip_prefix(PY_NESTED_RECV).unwrap_or(&typ);
                if multi || !PY_CLASS_NAME.match_string(class) {
                    typ = String::new();
                }
                for t in targets {
                    if t.kind() == "attribute"
                        && t.child_by_field_name("object")
                            .is_some_and(|o| node_text(o, src) == "self")
                    {
                        let field = field_text(t, "attribute", src);
                        let from = match &local {
                            Some(l) => locals.get(l.as_ref()).cloned().unwrap_or_default(),
                            None => read(&typ),
                        };
                        // Two methods that read two classes of the name: which one is unknown.
                        let one = py_read_merge(&mut froms, &field, from);
                        bind_type(&mut fields, &field, if one { &typ } else { "" });
                    }
                }
                true
            });
        }
        // A field also read through the module's import binds by that, as it did.
        let froms = (froms.into_iter())
            .filter(|(_, r)| r.inner)
            .map(|(f, r)| (f, r.val))
            .collect();
        let fields = Rc::new(PyFields {
            types: fields,
            froms,
        });
        self.py_fields
            .insert(class.start_byte(), Rc::clone(&fields));
        fields
    }
}

/// Go `untype` (inside `pyLocalTyper`): clears every name a binding target rebinds.
fn py_untype(n: Option<Node<'_>>, types: &mut HashMap<String, String>, src: &[u8]) {
    let Some(n) = n else { return };
    match n.kind() {
        "identifier" => bind_type(types, &node_text(n, src), ""),
        "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern"
        | "as_pattern_target" => {
            for i in 0..n.named_child_count() {
                py_untype(n.named_child(i), types, src);
            }
        }
        _ => {}
    }
}

/// Maps each local name that the imports of the module, those in a block included, bind to one
/// thing, and that nothing else binds there, to what it names (`py_import_names`); true when that
/// is one import outside any block (D-367). `None` is Go's nil map. The second map names what the
/// imports of each name left out for another binding bind, when they all agree.
fn py_modules(
    root: Node<'_>,
    src: &[u8],
) -> Option<(HashMap<String, PyImported>, HashMap<String, String>)> {
    let mut mods: HashMap<String, PyImported> = HashMap::default();
    // #742: the names an `except` clause sets to None.
    let mut fallback: HashSet<String> = HashSet::default();
    let mut bound: HashSet<String> = HashSet::default();
    // The names that two imports bind to two things.
    let mut mixed: HashSet<String> = HashSet::default();
    let mask = *PY_BIND_KINDS.get().expect("register_kinds");
    walk_kinds(Some(root), mask, |c| {
        // `parent()` walks down from the root: ask it of imports alone, or it is quadratic.
        let top = matches!(c.kind(), "import_statement" | "import_from_statement")
            && c.parent() == Some(root);
        if let Some(name) = py_except_none(c, src) {
            fallback.insert(name);
            return false;
        }
        let named = py_import_names(c, src, &mut |local, val| {
            let old = mods.get(local);
            // The same import twice (`try`/`else`) still names one thing.
            let other = old.is_some_and(|m| m.val != val);
            if other {
                mixed.insert(local.to_string());
            }
            if val.is_empty() || other {
                bound.insert(local.to_string());
            }
            let once = top && old.is_none();
            let m = PyImported {
                val: val.to_string(),
                once,
                fallback: false,
            };
            mods.insert(local.to_string(), m);
        });
        !named && py_bind(c, src, false, &mut bound)
    });
    // `from m import *` can bind any name.
    if bound.contains("*") {
        return None;
    }
    let mut left_out = HashMap::default();
    for name in &bound {
        if let Some(m) = mods.remove(name)
            && !m.val.is_empty()
            && !mixed.contains(name)
        {
            left_out.insert(name.clone(), m.val);
        }
    }
    for name in &fallback {
        if let Some(m) = mods.get_mut(name) {
            (m.once, m.fallback) = (false, true);
        }
    }
    Some((mods, left_out))
}

/// #1020 (upstream `_python_import_rebound`): what `M.f()` can mean for a capitalised name `M`
/// that an `import x` or a `from p import x as M` binds and another statement of the module binds
/// too. `(true, val)`: the import is what leaves `M` bound. `(false, val)`: either may be bound, or
/// what rebinds it is no class or def. The resolver knows whether `val` is a module of the corpus.
/// A name not in the map binds as any receiver does, as a class that a from-import names.
fn py_reordered(
    imports: HashMap<String, String>,
    bindings: &HashMap<String, Vec<PyBinding>>,
) -> HashMap<String, (bool, String)> {
    let mut out = HashMap::default();
    for (name, val) in imports {
        let Some(all) = bindings.get(&name) else {
            continue;
        };
        // `from m import Engine` binds what `m` calls `Engine`, most often a class.
        if !name.starts_with(gostd::unicode::is_upper)
            || val.split_once(':').is_some_and(|(_, n)| n == name)
        {
            continue;
        }
        let one = |all: Vec<PyBinding>| py_lost_imports(&HashMap::from_iter([(name.clone(), all)]));
        let lost = one(all.clone());
        let of = |b: &PyBinding| lost.get(&(b.at, name.clone())).copied();
        if all.iter().any(|b| b.import && of(b).is_none()) {
            out.insert(name, (true, val));
            continue;
        }
        // Rebound only in another branch than the import's: either may be bound.
        // ponytail: each import reads every binding again, so not for a name bound over 64 times.
        // CPython takes no more than 100 levels of indentation (#1048).
        let branch = all.len() <= 64
            && all.iter().all(|b| b.place.parts.len() <= 100)
            && all.iter().filter(|b| of(b) == Some(PY_REBOUND)).any(|i| {
                let same = all.iter().filter(|b| !i.place.other_branch(&b.place));
                !one(same.cloned().collect()).contains_key(&(i.at, name.clone()))
            });
        let rebound = all.iter().all(|b| !b.import || of(b) == Some(PY_REBOUND));
        if branch || rebound && !all.iter().any(|b| b.class || b.def) {
            out.insert(name, (false, val));
        }
    }
    out
}

/// D-364: a name to the paths of the unaliased `import a.b` that bind it, and whether something
/// else binds it too.
type PyPaths = HashMap<String, (HashSet<String>, bool)>;

/// Adds what the import statement `st` binds to `out`.
fn py_add_paths(st: Node<'_>, src: &[u8], out: &mut PyPaths) {
    for i in 0..st.named_child_count() {
        let Some(c) = st.named_child(i) else { continue };
        if st.kind() == "import_statement" && c.kind() == "dotted_name" {
            let path = node_text(c, src).into_owned();
            let first = path.split('.').next().unwrap_or("").to_string();
            out.entry(first).or_default().0.insert(path);
        }
    }
    py_import_names(st, src, &mut |local, val| {
        if !val.is_empty() && val != local {
            out.entry(local.to_string()).or_default().1 = true;
        }
    });
}

/// The [`PyPaths`] of the module.
fn py_module_paths(root: Node<'_>, src: &[u8]) -> PyPaths {
    let mut out = PyPaths::default();
    let mut bound: HashSet<String> = HashSet::default();
    let mask = *PY_BIND_KINDS.get().expect("register_kinds");
    walk_kinds(Some(root), mask, |c| {
        if matches!(c.kind(), "import_statement" | "import_from_statement") {
            py_add_paths(c, src, &mut out);
            return false;
        }
        // `a.b.x = 1` leaves `a` as it is.
        let left = c.child_by_field_name("left").map_or("", |l| l.kind());
        if matches!(left, "attribute" | "subscript") || c.kind() == "for_in_clause" {
            return true;
        }
        py_except_none(c, src).is_none() && py_bind(c, src, false, &mut bound)
    });
    for n in &bound {
        if let Some(p) = out.get_mut(n) {
            p.1 = true;
        }
    }
    out
}

/// D-366: the part of an `if`, `match` or `try` that holds a statement.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PyPart {
    /// One of the branches of an `if` or `match`, by its start.
    Branch(u32),
    /// The body of a `try`.
    Try,
    /// An `except` clause, by its start.
    Except(u32),
    /// The `else` or `finally` of a `try`.
    After,
}

/// D-366: where a module-level statement is.
#[derive(Clone, Default)]
struct PyPlace {
    /// Under `if TYPE_CHECKING:`.
    type_only: bool,
    /// Each `if`, `match` and `try` around it, by its start.
    parts: Vec<(u32, PyPart)>,
}

impl PyPlace {
    /// Whether `other` is in another branch of an `if` or `match` around this place.
    fn other_branch(&self, other: &Self) -> bool {
        // Both run outermost first, and past the first difference no statement is shared (#1048).
        (self.parts.iter().zip(&other.parts))
            .find(|(a, b)| a != b)
            .is_some_and(|(&(st, own), &(o, _))| st == o && matches!(own, PyPart::Branch(_)))
    }
}

/// D-366: a module-level statement that binds a name.
#[derive(Clone)]
struct PyBinding {
    at: u32,
    import: bool,
    class: bool,
    def: bool,
    place: Rc<PyPlace>,
}

/// D-366 (upstream `_python_module_bindings`): the statements that bind each name of the module,
/// those in blocks included. A def, class and lambda are scopes of their own.
fn py_module_bindings(root: Node<'_>, src: &[u8]) -> HashMap<String, Vec<PyBinding>> {
    let mut out: HashMap<String, Vec<PyBinding>> = HashMap::default();
    let mut stack = vec![(root, Rc::new(PyPlace::default()))];
    while let Some((n, place)) = stack.pop() {
        let mut names = HashSet::default();
        let (mut import, mut enter) = (false, true);
        match n.kind() {
            "function_definition" | "class_definition" => {
                py_plain_targets(n.child_by_field_name("name"), src, &mut names);
                enter = false;
            }
            "lambda" => continue,
            "import_statement" | "import_from_statement" => {
                py_import_names(n, src, &mut |local, _| {
                    names.insert(local.to_string());
                });
                (import, enter) = (true, false);
            }
            // `x: int` binds nothing.
            "assignment" if n.child_by_field_name("right").is_none() => {}
            "assignment" | "augmented_assignment" | "for_statement" => {
                py_plain_targets(n.child_by_field_name("left"), src, &mut names);
            }
            "type_alias_statement" => {
                let left = field_text(n, "left", src);
                names.insert(trim_space(left.split('[').next().unwrap_or("")).to_string());
            }
            "named_expression" => {
                py_plain_targets(n.child_by_field_name("name"), src, &mut names);
            }
            "as_pattern_target" | "delete_statement" => {
                py_plain_targets(Some(n), src, &mut names);
            }
            "splat_pattern" | "case_pattern" | "dotted_name" => {
                py_case_targets(n, src, &mut names);
            }
            _ => {}
        }
        for name in names {
            out.entry(name).or_default().push(PyBinding {
                at: n.start_byte(),
                import,
                class: n.kind() == "class_definition",
                def: n.kind() == "function_definition",
                place: Rc::clone(&place),
            });
        }
        if !enter {
            continue;
        }
        let branch = matches!(n.kind(), "if_statement" | "match_statement");
        let guard = matches!(n.kind(), "if_statement" | "elif_clause") && py_type_checking(n, src);
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            // The cases of a `match` are in a block.
            if n.kind() == "match_statement" && c.kind() == "block" {
                for k in 0..c.named_child_count() {
                    let Some(case) = c.named_child(k) else {
                        continue;
                    };
                    let mut at = (*place).clone();
                    let part = PyPart::Branch(case.start_byte());
                    at.parts.push((n.start_byte(), part));
                    stack.push((case, Rc::new(at)));
                }
                continue;
            }
            let part = match c.kind() {
                "block" | "elif_clause" | "else_clause" if branch => {
                    Some(PyPart::Branch(c.start_byte()))
                }
                "block" if n.kind() == "try_statement" => Some(PyPart::Try),
                "except_clause" | "except_group_clause" => Some(PyPart::Except(c.start_byte())),
                "else_clause" | "finally_clause" if n.kind() == "try_statement" => {
                    Some(PyPart::After)
                }
                _ => None,
            };
            let guarded = guard && n.field_name_for_child(i) == Some("consequence");
            if part.is_none() && !guarded {
                stack.push((c, Rc::clone(&place)));
                continue;
            }
            let mut at = (*place).clone();
            at.type_only |= guarded;
            at.parts.extend(part.map(|p| (n.start_byte(), p)));
            stack.push((c, Rc::new(at)));
        }
    }
    out
}

/// D-366: how many bindings of one name are in a part of the module, and how many are imports.
#[derive(Clone, Copy, Default)]
struct PyCount {
    all: usize,
    imports: usize,
}

impl PyCount {
    fn add(&mut self, b: &PyBinding) {
        self.all += 1;
        self.imports += usize::from(b.import);
    }
}

/// D-366 (upstream `_python_import_stays_bound`): each import of the module that is not what
/// leaves its name bound, as `ImportAlias::lost`.
fn py_lost_imports(bindings: &HashMap<String, Vec<PyBinding>>) -> HashMap<(u32, String), u32> {
    let mut out = HashMap::default();
    for (name, all) in bindings {
        let mut all: Vec<&PyBinding> = all.iter().collect();
        if !all.iter().any(|b| b.import) {
            continue;
        }
        // The `try` statements whose body binds the name.
        let tried: HashSet<u32> = (all.iter().flat_map(|b| &b.place.parts))
            .filter(|(_, part)| *part == PyPart::Try)
            .map(|(st, _)| *st)
            .collect();
        // The bindings after the one in work that run: all, those in each part of a statement,
        // those in all its branches or `except` clauses.
        let mut later = 0;
        let mut in_part: HashMap<(u32, PyPart), PyCount> = HashMap::default();
        let mut in_all: HashMap<u32, PyCount> = HashMap::default();
        all.sort_by_key(|b| std::cmp::Reverse(b.at));
        for b in &all {
            let parts = &b.place.parts;
            if b.import {
                // Two places differ in the part of one statement at most, so none counts twice.
                let excused = parts.iter().map(|(st, own)| {
                    let all = in_all.get(st).copied().unwrap_or_default();
                    let same = in_part.get(&(*st, *own)).copied().unwrap_or_default();
                    match own {
                        // One branch of two runs.
                        PyPart::Branch(_) => all.imports - same.imports,
                        PyPart::Except(_) => all.all - same.all,
                        // The `except` of the import's own `try` runs when the import fails.
                        PyPart::Try | PyPart::After => all.all,
                    }
                });
                let rebound = later > excused.sum::<usize>();
                let fallback = (parts.iter())
                    .any(|(st, own)| matches!(own, PyPart::Except(_)) && tried.contains(st));
                let lost = if b.place.type_only {
                    PY_TYPE_ONLY
                } else if rebound {
                    PY_REBOUND
                } else if fallback {
                    PY_FALLBACK
                } else {
                    0
                };
                if lost != 0 {
                    out.insert((b.at, name.clone()), lost);
                }
            }
            if b.place.type_only {
                continue;
            }
            later += 1;
            for (st, part) in parts {
                in_part.entry((*st, *part)).or_default().add(b);
                if matches!(part, PyPart::Branch(_) | PyPart::Except(_)) {
                    in_all.entry(*st).or_default().add(b);
                }
            }
        }
    }
    out
}

/// #861: the names that may not be the class of that name when a function runs: a function binds the
/// name as a `global`, or the module binds it to a class and to something else, and does not end
/// with the class.
fn py_rebound_classes(
    root: Node<'_>,
    src: &[u8],
    bindings: &HashMap<String, Vec<PyBinding>>,
) -> HashSet<String> {
    let mut out = HashSet::default();
    let mask = *PY_BIND_KINDS.get().expect("register_kinds");
    walk_kinds(Some(root), mask, |c| {
        let def = matches!(c.kind(), "function_definition" | "class_definition");
        if def {
            py_global_binds(c, src, &mut out);
        }
        !def
    });
    for (name, all) in bindings {
        let last = all.iter().max_by_key(|b| b.at);
        if all.iter().any(|b| b.class)
            && !all.iter().all(|b| b.class)
            && !last.is_some_and(|b| b.class && b.place.parts.is_empty())
        {
            out.insert(name.clone());
        }
    }
    out
}

/// D-366 (upstream `_python_annotation_bindings`): each name of a top-level import that the last
/// top-level statement binding it sets to a name or a dotted name.
fn py_renamed(root: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut imported = HashSet::default();
    let mut out: HashMap<String, String> = HashMap::default();
    for i in 0..root.named_child_count() {
        let Some(st) = root.named_child(i) else {
            continue;
        };
        if py_import_names(st, src, &mut |local, _| {
            out.remove(local);
            imported.insert(local.to_string());
        }) {
            continue;
        }
        let mut names = HashSet::default();
        py_binds(st, src, false, &mut names);
        let to = st
            .named_child(0)
            .filter(|a| st.kind() == "expression_statement" && a.kind() == "assignment")
            .filter(|a| {
                a.child_by_field_name("left")
                    .is_some_and(|l| l.kind() == "identifier")
            })
            .and_then(|a| a.child_by_field_name("right"))
            .filter(|r| matches!(r.kind(), "identifier" | "attribute") && !py_has_call(*r))
            .map(|r| node_text(r, src).into_owned());
        for name in names {
            match &to {
                Some(to) if imported.contains(&name) => out.insert(name, to.clone()),
                _ => out.remove(&name),
            };
        }
    }
    out
}

/// What an import of the module binds a name to (`py_modules`).
struct PyImported {
    /// As `py_import_names` gives it.
    val: String,
    /// One import outside any block.
    once: bool,
    /// #742: an `except` clause sets the name to None, the fallback of a failed import.
    fallback: bool,
}

/// The name of an `m = None` that is a statement of an `except` clause.
fn py_except_none(n: Node<'_>, src: &[u8]) -> Option<String> {
    if n.kind() != "assignment" || n.child_by_field_name("right")?.kind() != "none" {
        return None;
    }
    let left = n
        .child_by_field_name("left")
        .filter(|l| l.kind() == "identifier")?;
    let clause = n.parent()?.parent()?.parent()?;
    (clause.kind() == "except_clause").then(|| node_text(left, src).into_owned())
}

/// Go `pyImportNames`: calls `f` for each name the import statement st binds, with what it
/// names: "a.b" for the module of `import a.b as x`, "a.b:n" for the n of `from a.b import n`,
/// and "" for `import a.b`, which binds a alone. It returns false, and calls nothing, for
/// another statement or a star import.
fn py_import_names(st: Node<'_>, src: &[u8], f: &mut impl FnMut(&str, &str)) -> bool {
    let mut from = String::new();
    match st.kind() {
        "import_statement" => {}
        "import_from_statement" => {
            from = field_text(st, "module_name", src) + ":";
            for i in 0..st.child_count() {
                if st.child(i).is_some_and(|c| c.kind() == "wildcard_import") {
                    return false;
                }
            }
        }
        _ => return false,
    }
    for i in 0..st.child_count() {
        if st.field_name_for_child(i) != Some("name") {
            continue;
        }
        let Some(c) = st.child(i) else { continue };
        match c.kind() {
            "dotted_name" => {
                // `import a.b` binds a, which is not the module imported.
                let mut local = c
                    .named_child(0)
                    .map(|x| node_text(x, src).into_owned())
                    .unwrap_or_default();
                let mut val = String::new();
                if c.named_child_count() == 1 || !from.is_empty() {
                    local = node_text(c, src).into_owned();
                    val = format!("{from}{local}");
                }
                f(&local, &val);
            }
            "aliased_import" => f(
                &field_text(c, "alias", src),
                &format!("{from}{}", field_text(c, "name", src)),
            ),
            _ => {}
        }
    }
    true
}

// The kinds pyBind acts on, then those of the pyCalls walk: pyBind's, the local typer's and the
// call itself.
static PY_BIND_KINDS: OnceLock<u32> = OnceLock::new();
static PY_CALL_KINDS: OnceLock<u32> = OnceLock::new();
static PY_DEF_KINDS: OnceLock<u32> = OnceLock::new();
static PY_DYN_KINDS: OnceLock<u32> = OnceLock::new();

/// The typed `self` fields of a class (D-137).
#[derive(Default)]
struct PyFields {
    /// field -> class, "" for two of them.
    types: HashMap<String, String>,
    /// #741: field -> the from-import inside a method that names its class.
    froms: HashMap<String, String>,
}

/// What a class name is read as where it is written.
#[derive(Clone, Default)]
struct PyRead {
    /// What the import that reads it binds it to (`py_import_names`), "" for none.
    val: String,
    /// The import is inside the function.
    inner: bool,
}

/// Adds the read of key; false when an earlier one reads another class. `.a` and `p.a` are one
/// module.
fn py_read_merge(reads: &mut HashMap<String, PyRead>, key: &str, read: PyRead) -> bool {
    let class = |v: &str| {
        let (module, name) = v.split_once(':').unwrap_or((v, ""));
        (
            module.rsplit('.').next().map(str::to_string),
            name.to_string(),
        )
    };
    let Some(old) = reads.get_mut(key) else {
        reads.insert(key.to_string(), read);
        return true;
    };
    let same = class(&old.val) == class(&read.val);
    old.inner &= read.inner;
    same
}

/// What the imports inside the body of func, not in a def or class of it, bind each name to; ""
/// for two things.
fn py_body_imports(func: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut mods: HashMap<String, String> = HashMap::default();
    super::builder::walk(func.child_by_field_name("body"), |c| {
        if matches!(c.kind(), "function_definition" | "class_definition") {
            return false;
        }
        !py_import_names(c, src, &mut |local, val| {
            let old = mods
                .entry(local.to_string())
                .or_insert_with(|| val.to_string());
            if old != val {
                old.clear();
            }
        })
    });
    mods
}

/// Go `pyBinds`: adds the names bound under n to bound. Unless deep, the body of a def, class or
/// lambda is skipped: it is another scope, and only a `global` reaches out of it.
fn py_binds(n: Node<'_>, src: &[u8], deep: bool, bound: &mut HashSet<String>) {
    let mask = *PY_BIND_KINDS.get().expect("register_kinds");
    walk_kinds(Some(n), mask, |c| py_bind(c, src, deep, bound));
}

/// Go `pyBind`: `py_binds` for the single node c; false means skip its children.
fn py_bind(c: Node<'_>, src: &[u8], deep: bool, bound: &mut HashSet<String>) -> bool {
    match c.kind() {
        "function_definition" | "class_definition" | "lambda" => {
            py_targets(c.child_by_field_name("name"), src, bound);
            if !deep {
                py_global_binds(c, src, bound);
                return false;
            }
        }
        "parameters" | "lambda_parameters" => {
            for i in 0..c.named_child_count() {
                let Some(p) = c.named_child(i) else { continue };
                let p = if let Some(name) = p.child_by_field_name("name") {
                    Some(name)
                } else if p.kind() == "typed_parameter" {
                    p.named_child(0)
                } else {
                    Some(p)
                };
                py_targets(p, src, bound);
            }
        }
        "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
            py_targets(c.child_by_field_name("left"), src, bound);
        }
        "named_expression" => py_targets(c.child_by_field_name("name"), src, bound),
        "as_pattern" => py_targets(c.child_by_field_name("alias"), src, bound),
        "global_statement" | "nonlocal_statement" | "delete_statement" | "case_pattern" => {
            py_targets(Some(c), src, bound);
        }
        "import_statement" | "import_from_statement" => {
            for i in 0..c.child_count() {
                if c.field_name_for_child(i) != Some("name") {
                    continue;
                }
                // `import a.b` binds a alone.
                let Some(name) = c.child(i) else { continue };
                let name = match name.child_by_field_name("alias") {
                    Some(alias) => Some(alias),
                    None => name.named_child(0),
                };
                py_targets(name, src, bound);
            }
        }
        "wildcard_import" => {
            bound.insert("*".to_string());
        }
        _ => {}
    }
    true
}

/// Adds the names that a def or class in `scope`, itself included, declares `global` and binds. A
/// scope that only reads such a name binds nothing. Each body is read once, whatever the nesting.
fn py_global_binds(scope: Node<'_>, src: &[u8], bound: &mut HashSet<String>) {
    let mask = *PY_BIND_KINDS.get().expect("register_kinds");
    let mut scopes = vec![scope];
    while let Some(scope) = scopes.pop() {
        let (mut own, mut global) = (HashSet::default(), HashSet::default());
        let body = scope.child_by_field_name("body");
        walk_kinds(body, mask, |n| match n.kind() {
            "function_definition" | "class_definition" => {
                py_targets(n.child_by_field_name("name"), src, &mut own);
                scopes.push(n);
                false
            }
            "global_statement" => {
                py_targets(Some(n), src, &mut global);
                false
            }
            "lambda" => false,
            _ => py_bind(n, src, false, &mut own),
        });
        bound.extend(global.into_iter().filter(|n| own.contains(n)));
    }
}

/// Go `pyTargets`: adds the names an assignment target t rebinds or mutates: the identifiers of
/// a pattern, and the root object of an attribute or subscript.
fn py_targets(t: Option<Node<'_>>, src: &[u8], bound: &mut HashSet<String>) {
    let Some(t) = t else { return };
    match t.kind() {
        "identifier" => {
            bound.insert(node_text(t, src).into_owned());
        }
        "attribute" => py_targets(t.child_by_field_name("object"), src, bound),
        "subscript" => py_targets(t.child_by_field_name("value"), src, bound),
        _ => {
            for i in 0..t.named_child_count() {
                py_targets(t.named_child(i), src, bound);
            }
        }
    }
}

/// Go `pyDynNames`: the identifiers upstream takes as a way to rebind a module name without an
/// assignment (`_python_receiver_shadow_checker`).
static PY_DYN_NAMES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    set(&[
        "exec", "eval", "globals", "locals", "vars", "setattr", "delattr",
    ])
});

/// Go `pyDynamic`: whether the file has a global or nonlocal statement or an identifier of
/// `PY_DYN_NAMES`, anywhere. Upstream then gives no call the node of an external module.
fn py_dynamic(root: Node<'_>, src: &[u8]) -> bool {
    let mut found = false;
    let mask = *PY_DYN_KINDS.get().expect("register_kinds");
    walk_kinds(Some(root), mask, |c| {
        found = found || c.kind() != "identifier" || PY_DYN_NAMES.contains(&*node_text(c, src));
        !found
    });
    found
}

/// Go `pyInFuncAlias`: records the name a from-import inside a function or class binds, for the
/// edge from the file to what it names.
fn py_in_func_alias(b: &mut Builder, local: &str, val: &str, loc: Loc) {
    if let Some((module, name)) = val.split_once(':') {
        b.res.import_aliases.push(ImportAlias {
            local: local.to_string(),
            imported: name.to_string(),
            spec: module.to_string(),
            loc,
            in_func: true,
            ..ImportAlias::default()
        });
    }
}

/// Go's `for s, ok := start, true; ok; s, ok = parent[s]` walk up the enclosing functions.
fn py_chain<'a>(
    parent: &'a HashMap<String, String>,
    start: &'a str,
) -> impl Iterator<Item = &'a str> {
    std::iter::successors(Some(start), move |s| parent.get(*s).map(String::as_str))
}

/// Whether the `if_statement` or `elif_clause` n is `if TYPE_CHECKING:` or `<x>.TYPE_CHECKING`,
/// also as an operand of `and`.
fn py_type_checking(n: Node<'_>, src: &[u8]) -> bool {
    let mut conds: Vec<Node<'_>> = n.child_by_field_name("condition").into_iter().collect();
    while let Some(c) = conds.pop() {
        match c.kind() {
            "parenthesized_expression" => conds.extend(c.named_child(0)),
            "boolean_operator" if field_text(c, "operator", src) == "and" => {
                conds.extend(c.child_by_field_name("left"));
                conds.extend(c.child_by_field_name("right"));
            }
            "attribute" if field_text(c, "attribute", src) == "TYPE_CHECKING" => return true,
            "identifier" if node_text(c, src) == "TYPE_CHECKING" => return true,
            _ => {}
        }
    }
    false
}

/// Whether the `if` n tests a name that every module-level assignment sets to `False` or `0`.
fn py_off_flag(n: Node<'_>, src: &[u8]) -> bool {
    let Some(c) = n.child_by_field_name("condition") else {
        return false;
    };
    if c.kind() != "identifier" {
        return false;
    }
    let mut root = n;
    while let Some(p) = root.parent() {
        root = p;
    }
    let flag = node_text(c, src);
    let mut off = (0..root.named_child_count())
        .filter_map(|i| root.named_child(i)?.named_child(0))
        .filter(|a| a.kind() == "assignment" && field_text(*a, "left", src) == flag)
        .map(|a| matches!(field_text(a, "right", src).as_str(), "False" | "0"))
        .peekable();
    off.peek().is_some() && off.all(|v| v)
}

/// D-235: for the def `m` under a block of a class body: the first def `name` that the body itself
/// holds, which gives the location, and whether `m` is under an `if TYPE_CHECKING:` of the body,
/// or under an `if` of a name that the module sets to `False`.
fn py_conditional<'t>(m: Node<'t>, name: &str, src: &[u8]) -> (Option<Node<'t>>, bool) {
    let (mut at, mut stub) = (m, false);
    while let Some(p) = at.parent() {
        if p.kind() == "class_definition" {
            let body = (0..at.child_count()).filter_map(|i| at.child(i));
            let def = body
                .map(|d| d.child_by_field_name("definition").unwrap_or(d))
                .find(|d| d.kind() == "function_definition" && field_text(*d, "name", src) == name);
            return (def, stub);
        }
        stub |= matches!(p.kind(), "if_statement" | "elif_clause")
            && p.child_by_field_name("consequence")
                .is_some_and(|c| c.start_byte() == at.start_byte())
            && (py_type_checking(p, src) || py_off_flag(p, src));
        at = p;
    }
    (None, stub)
}

/// Whether `recv` is a key of Go `selfRecv` (`resolve.go:1187`): a receiver that names the
/// caller's own instance or type, or its parent.
fn is_self_recv(recv: &str) -> bool {
    matches!(
        recv,
        "self"
            | "this"
            | "cls"
            | "$this"
            | "@self"
            | "Self"
            | "static"
            | "super"
            | "super()"
            | "parent"
            | "base"
    )
}

/// Go `pyRationalePrefixes`: the leading comment tokens that mark an explanatory comment worth
/// capturing as a rationale node (mirrors upstream `_RATIONALE_PREFIXES`).
const PY_RATIONALE_PREFIXES: [&str; 7] = [
    "# NOTE:",
    "# IMPORTANT:",
    "# HACK:",
    "# WHY:",
    "# RATIONALE:",
    "# TODO:",
    "# FIXME:",
];

/// Go `pyRevisionRe`: matches an Alembic/Flask-Migrate `revision = "..."` header line.
static PY_REVISION_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(?m)^revision\s*[:=]"));

/// Go `pyDocstring`: a module/class/function body's leading docstring and its 1-based line. It
/// mirrors upstream `_get_docstring`: only the first statement is inspected, it must be a bare
/// string expression, and the unquoted text must exceed 20 characters.
fn py_docstring(body: Option<Node<'_>>, src: &[u8]) -> Option<(String, i64)> {
    let body = body?;
    // Find the first non-comment statement. tree-sitter includes comment nodes as body
    // children, whereas upstream's AST body[0] omits them; skip leading comments so a comment
    // before the docstring does not hide it.
    let mut stmt = None;
    for i in 0..body.child_count() {
        let Some(child) = body.child(i) else { continue };
        if child.kind() == "comment" {
            continue;
        }
        stmt = Some(child);
        break;
    }
    let stmt = stmt.filter(|s| s.kind() == "expression_statement")?;
    for j in 0..stmt.child_count() {
        let Some(sub) = stmt.child(j) else { continue };
        if matches!(sub.kind(), "string" | "concatenated_string") {
            let text = strip_docstring(&node_text(sub, src));
            if text.chars().count() > 20 {
                return Some((text, i64::from(stmt.start_position().row) + 1));
            }
        }
    }
    None
}

/// Go `stripDocstring`: peels surrounding quote characters and whitespace off a raw tree-sitter
/// string node, mirroring upstream's strip chain.
fn strip_docstring(s: &str) -> String {
    let s = s.trim_matches(['"', '\'']);
    let s = s.trim_matches('"');
    let s = s.trim_matches('\'');
    trim_space(s).to_string()
}

/// Go `isAutogeneratedPython`: whether a file's first 2 KiB marks it as generated
/// (protobuf/gRPC/OpenAPI) or a migration/revision (Alembic, Django), whose module docstring is
/// boilerplate rather than rationale. Mirrors upstream `_is_autogenerated_python`.
fn is_autogenerated_python(src: &[u8]) -> bool {
    let head = &src[..src.len().min(2048)];
    let h = go_text(head);
    for m in [
        "DO NOT EDIT",
        "@generated",
        "Generated by the protocol buffer",
    ] {
        if h.contains(m) {
            return true;
        }
    }
    if h.contains("def upgrade(") && h.contains("down_revision") && PY_REVISION_RE.match_string(&h)
    {
        return true;
    }
    h.contains("class Migration(migrations.Migration)") && h.contains("operations")
}

/// Go `pyTypeSkip`: the names an annotation mentions that are not corpus symbols: typing
/// containers, scalar builtins and unittest.mock.
static PY_TYPE_SKIP: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    set(&[
        "list",
        "dict",
        "set",
        "tuple",
        "frozenset",
        "type",
        "List",
        "Dict",
        "Set",
        "Tuple",
        "FrozenSet",
        "Type",
        "Optional",
        "Union",
        "Sequence",
        "Iterable",
        "Mapping",
        "MutableMapping",
        "Iterator",
        "Callable",
        "Awaitable",
        "AsyncIterable",
        "AsyncIterator",
        "Coroutine",
        "Generator",
        "AsyncGenerator",
        "ContextManager",
        "AsyncContextManager",
        "Annotated",
        "ClassVar",
        "Final",
        "Literal",
        "Concatenate",
        "ParamSpec",
        "TypeVar",
        "None",
        "Ellipsis",
        "Self",
        "str",
        "int",
        "float",
        "bool",
        "bytes",
        "bytearray",
        "complex",
        "object",
        "True",
        "False",
        "MagicMock",
        "Mock",
        "AsyncMock",
        "NonCallableMock",
        "NonCallableMagicMock",
        "PropertyMock",
        "patch",
        "sentinel",
    ])
});

/// Go `pyDecoSkip`: the builtin and stdlib decorators.
static PY_DECO_SKIP: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    set(&[
        "property",
        "staticmethod",
        "classmethod",
        "abstractmethod",
        "abstractproperty",
        "cached_property",
        "wraps",
        "lru_cache",
        "cache",
        "singledispatch",
        "singledispatchmethod",
        "total_ordering",
        "contextmanager",
        "asynccontextmanager",
        "overload",
        "override",
        "final",
        "no_type_check",
        "runtime_checkable",
        "dataclass",
    ])
});

/// Go `set` (`python.go:901`): a lookup set of `names` (Go's `map[string]bool` of trues), shared
/// by golang.go and javascript.go.
pub(crate) fn set(names: &[&'static str]) -> HashSet<&'static str> {
    names.iter().copied().collect()
}

/// Go `pyTypeVarNames`: the module-level names bound by `T = TypeVar(...)`, ParamSpec or
/// TypeVarTuple.
fn py_type_var_names(root: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    for i in 0..root.named_child_count() {
        let Some(a) = root.named_child(i) else {
            continue;
        };
        if a.kind() != "expression_statement" || a.named_child_count() != 1 {
            continue;
        }
        let Some(a) = a.named_child(0) else { continue };
        let (Some(l), Some(r)) = (
            a.child_by_field_name("left"),
            a.child_by_field_name("right"),
        ) else {
            continue;
        };
        if a.kind() != "assignment" || l.kind() != "identifier" || r.kind() != "call" {
            continue;
        }
        if matches!(
            base_type_name(&field_text(r, "function", src)).as_str(),
            "TypeVar" | "ParamSpec" | "TypeVarTuple"
        ) {
            out.insert(node_text(l, src).into_owned());
        }
    }
    out
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let lang = arborist_grammars::python::language();
    let bind = lang.kind_mask(&[
        "function_definition",
        "class_definition",
        "lambda",
        "parameters",
        "lambda_parameters",
        "assignment",
        "augmented_assignment",
        "for_statement",
        "for_in_clause",
        "named_expression",
        "as_pattern",
        "global_statement",
        "nonlocal_statement",
        "delete_statement",
        "case_pattern",
        "import_statement",
        "import_from_statement",
        "wildcard_import",
    ]);
    let _ = PY_BIND_KINDS.set(bind);
    let _ = PY_CALL_KINDS.set(
        bind | lang.kind_mask(&[
            "typed_parameter",
            "typed_default_parameter",
            "as_pattern_target",
            "call",
            "attribute",
        ]),
    );
    let _ = PY_DEF_KINDS.set(lang.kind_mask(&["function_definition", "class_definition"]));
    let _ =
        PY_DYN_KINDS.set(lang.kind_mask(&["global_statement", "nonlocal_statement", "identifier"]));
}

#[cfg(test)]
#[path = "tests/pycalls.rs"]
mod pycalls_tests;

#[cfg(test)]
#[path = "tests/python_nested.rs"]
mod python_nested_tests;

#[cfg(test)]
#[path = "tests/python_nested_class.rs"]
mod python_nested_class_tests;

#[cfg(test)]
#[path = "tests/python.rs"]
mod python_tests;

#[cfg(test)]
#[path = "tests/python_rebound.rs"]
mod python_rebound_tests;

#[cfg(test)]
#[path = "tests/python_recv_props.rs"]
mod python_recv_props_tests;

#[cfg(test)]
#[path = "tests/python_scope_imports.rs"]
mod python_scope_imports_tests;

#[cfg(test)]
#[path = "tests/python_type_only.rs"]
mod python_type_only_tests;

#[cfg(test)]
#[path = "tests/python_pep695.rs"]
mod python_pep695_tests;
