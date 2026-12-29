//! Port of `javascript.go`: functions, classes (+ methods), interfaces, type aliases, enums,
//! imports, and call edges out of a JS/TS/TSX file. The same walker serves all three because
//! TypeScript's grammar is a superset of JavaScript's.
//!
//! Go keeps `jsExp`, `jsBare`, `jsExpObjs`, `jsProto`, `jsOwners`, `jsBodySeen`, `jsBodies`,
//! `jsNested`, `jsParent`, `jsLinked` and `jsOwned` on its one `builder`; here they are the
//! fields of [`Js`], beside a `Builder`. Go's `jsChild` is `lua::child_by_kind`.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::{LazyLock, OnceLock};

use arborist::{Language, Node};
use gostd::regexp::Regexp;
use gostd::strings::{bytes_trim_space, fields, to_upper};

use super::builder::{Builder, go_text, line, node_text, parse_root, recv_text, walk, walk_kinds};
use super::extract::{DYN_IMPORT, Def, Imp, Result};
use super::golang::{field_text, unquote};
use super::jsnew::{JsNews, is_class_name, unparen};
use super::lua::{child_by_kind, first_named};
use super::python::set;
use super::resolve::recv_tail;
use crate::idutil::{make_id, normalize_id};
use crate::model::{
    Confidence, Edge, JS_VALUE, Loc, Node as ModelNode, Relation, line as model_line, rel,
};

/// Go `init()` (`javascript.go:22`): the masks of `call_expression`, `new_expression`,
/// `method_definition` and `export_statement` for js, ts and tsx, in that order, then (D-229)
/// the JSX element kinds.
static JS_MASKS: OnceLock<[[u32; 5]; 3]> = OnceLock::new();

/// The masks of the language `lang` (Go `langPtr.KindMask(...)`, named by `register_kinds`):
/// call, new, method, export, jsx.
fn js_masks(lang: &'static Language) -> [u32; 5] {
    let m = JS_MASKS.get().expect("register_kinds");
    if std::ptr::eq(lang, arborist_grammars::typescript::language()) {
        m[1]
    } else if std::ptr::eq(lang, arborist_grammars::tsx::language()) {
        m[2]
    } else {
        m[0]
    }
}

/// Go `jsPrimitive`: the type names that are no symbols.
static JS_PRIMITIVE: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    set(&[
        "string",
        "number",
        "boolean",
        "any",
        "unknown",
        "void",
        "never",
        "object",
        "null",
        "undefined",
        "bigint",
        "symbol",
        "this",
    ])
});

/// Go `jsNewBuiltins`: the names upstream never binds a `new` to: its one builtin list for
/// every language, Swift types included.
static JS_NEW_BUILTINS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    fields(
        "String Number Boolean Object Array Symbol BigInt Date RegExp Error
		TypeError RangeError SyntaxError ReferenceError EvalError URIError Promise Map Set WeakMap
		WeakSet JSON Math Reflect Proxy Intl parseInt parseFloat isNaN isFinite encodeURIComponent
		decodeURIComponent encodeURI decodeURI URL URLSearchParams FormData Blob File Headers
		Request Response AbortController AbortSignal TextEncoder TextDecoder console str int float
		bool list dict set tuple bytes len range enumerate zip map filter sum min max print open
		isinstance type super sorted reversed any all abs round next iter hash id repr callable
		getattr setattr hasattr delattr vars dir Int Int8 Int16 Int32 Int64 UInt UInt8 UInt16
		UInt32 UInt64 Double Float Bool Character Sendable Codable Decodable Encodable Equatable
		Hashable Identifiable Comparable CaseIterable RawRepresentable CustomStringConvertible
		CustomDebugStringConvertible AnyObject LocalizedError Data UUID Decimal Calendar Locale
		TimeZone Bundle IndexPath IndexSet NotificationCenter UserDefaults FileManager URLSession
		URLRequest URLComponents JSONDecoder JSONEncoder DateFormatter NumberFormatter
		ISO8601DateFormatter NSObject NSString NSError NSLock NSAttributedString DispatchQueue
		DispatchGroup OperationQueue RunLoop View Color Font",
    )
    .into_iter()
    .collect()
});

/// Prefix of a call receiver `this.field` whose declared type is known: `\0ty:` + type name +
/// `\0` + the receiver text. The resolver strips it and falls back to the text.
pub(crate) const TS_TYPED_RECV: &str = "\x00ty:";

/// As [`TS_TYPED_RECV`], for a method destructured from the receiver (D-262): the call binds
/// through the declared type or not at all.
pub(crate) const TS_DESTRUCTURED_RECV: &str = "\x00td:";

/// The receiver of a bare call in a method of a returned object (D-262): the call binds to what
/// the file declares or imports by name, or not at all.
pub(crate) const TS_RETURNED_RECV: &str = "\x00rt:";

/// The receiver of a bare call of a file's variable that holds what a module gives (#925): `\0`
/// and a specifier for each module follow. After [`TS_RETURNED_RECV`] they do for a local.
pub(crate) const JS_GIVEN_RECV: &str = "\x00gv:";

/// Prefix of a call receiver `this.field` that the class does not type: `\0tb:` + `s` (static)
/// or `i` + the field name + `\0` + the receiver text. The resolver looks the field up in the
/// classes the class inherits from (#491).
pub(crate) const TS_BASE_RECV: &str = "\x00tb:";

/// Prefix of a call receiver that holds what a function returns (D-373): `\0fr:` + the
/// function's name + `\0` + the receiver.
pub(crate) const JS_FACTORY_RECV: &str = "\x00fr:";

/// Prefix of a call receiver a function binds by `require('./m')` (#569): `\0rq:` + the
/// specifier + `\0` + the receiver text.
pub(crate) const JS_REQUIRE_RECV: &str = "\x00rq:";

/// Go `jsNewRecv`: marks the call of a `new X()`, which binds only with import evidence.
pub(crate) const JS_NEW_RECV: &str = "\x00new";

/// Go `jsRationalePrefixes`: the leading comment tokens that mark an explanatory comment worth
/// capturing as a rationale node (mirrors upstream `_JS_RATIONALE_PREFIXES`; covers `//` line
/// comments and `*`-prefixed lines inside block comments).
const JS_RATIONALE_PREFIXES: [&str; 14] = [
    "// NOTE:",
    "// IMPORTANT:",
    "// HACK:",
    "// WHY:",
    "// RATIONALE:",
    "// TODO:",
    "// FIXME:",
    "* NOTE:",
    "* IMPORTANT:",
    "* HACK:",
    "* WHY:",
    "* RATIONALE:",
    "* TODO:",
    "* FIXME:",
];

/// Go `jsCommentLineRe`: a line that begins (after optional indent) with a comment marker, so
/// doc references are only harvested from comments.
static JS_COMMENT_LINE_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^\s*(//|/\*|\*)"));

/// Go `jsDocRefRe`: architecture-decision / RFC references (ADR-0011, RFC 793) in a comment.
static JS_DOC_REF_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(?i)\b(ADR[- ]?\d{1,5}|RFC[- ]?\d{1,5})\b"));

/// Go `jsDocRefParseRe`: splits a matched token into its kind and number.
static JS_DOC_REF_PARSE_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"([A-Za-z]+)[- ]?(\d+)"));

/// Go `jsProto`: a prototype member; its owner may be declared further down.
#[derive(Default)]
struct JsProto {
    id: String,
    owner: String,
    name: String,
    oid: String,
    loc: Loc,
}

/// Go `jsBody`: a function body whose calls belong to `caller_id`.
#[derive(Clone, Default)]
struct JsBody {
    start: u32,
    end: u32,
    caller_id: String,
    /// Namespaces around the body.
    ns: Vec<String>,
    /// A method of the object the caller returns: its `this` is not the caller's.
    returned: bool,
}

/// An interface method signature waiting for its node: its type refs carry `placeholder` as
/// their `from_id` until the final id is known.
struct IfacePending {
    iface_id: String,
    id: String,
    label: String,
    placeholder: String,
    loc: Loc,
}

/// The declared types of one class's fields: instance fields (read by `this.x` in a method) and
/// static fields (read by `this.x` in a static method).
#[derive(Default)]
struct TsFields {
    inst: HashMap<String, String>,
    stat: HashMap<String, String>,
}

/// The Go `builder` fields javascript.go reads, beside the [`Builder`].
struct Js {
    b: Builder,
    /// Go `jsExp`: the ids of the exported declarations of a namespace.
    js_exp: HashSet<String>,
    /// Go `jsBare`: the ids of the exported variables of a namespace.
    js_bare: HashSet<String>,
    /// Go `jsExpObjs`: `None` is Go's nil map.
    js_exp_objs: Option<HashSet<String>>,
    js_proto: Vec<JsProto>,
    js_owners: Vec<JsProto>,
    /// D-343: the methods a class field holds, as `(class id, field, method id)`; the field's
    /// node, their owner, is made last.
    js_field_methods: Vec<(String, String, String)>,
    /// D-340: the consts to make nodes of last, as `(id, name, location)`.
    js_values: Vec<(String, String, Loc)>,
    js_body_seen: HashSet<u32>,
    js_bodies: Vec<JsBody>,
    /// Go `jsNested`: (parent, name) to the id of the function declared inside parent.
    js_nested: HashMap<(String, String), String>,
    js_parent: HashMap<String, String>,
    /// Go `jsLinked`: the `calls` edges of [`js_nested_call`] already made.
    js_linked: HashSet<(String, String)>,
    /// Go `jsOwned`: `None` until first asked.
    js_owned: Option<HashSet<String>>,
    /// Enum id, member name and line of each enum member, until [`Js::flush_enum_members`].
    js_enum_pending: Vec<(String, String, Loc)>,
    /// Type id, type name, property name and line, until [`Js::flush_props`].
    js_prop_pending: Vec<(String, String, String, Loc)>,
    /// Class id, class name, field name, natural id and line of each field, until
    /// [`Js::flush_field_nodes`].
    js_field_pending: Vec<(String, String, String, String, Loc)>,
    /// The file is parsed with the JavaScript grammar.
    js_plain: bool,
    /// graphify-rs-a9n.15: receivers bound by `new T()`.
    js_news: JsNews,
    /// The ids of method nodes an interface signature made. A class method with the same id
    /// (declaration merging) takes the node's location and the def.
    js_iface_ids: HashSet<String>,
    /// Interface method signatures, made into nodes by [`Js::flush_iface_methods`] once every
    /// other declaration of the file has its id.
    js_iface_pending: Vec<IfacePending>,
    /// Class id to field name to declared type name (a TS field, parameter property or
    /// `this.x = new T()`), for calls through `this.field`.
    ts_fields: HashMap<String, TsFields>,
    /// Method id to the id of its class and whether the method is static.
    ts_class_of: HashMap<String, (String, bool)>,
    /// Start bytes of the `import(...)` calls in a type position (graphify-rs-0gc.4, D-045).
    js_type_imports: HashSet<u32>,
}

/// Go `extractJS`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_js(rel: &str, src: &[u8], lang: &'static Language) -> Option<Result> {
    extract_js_typed(rel, src, lang).map(|r| r.0)
}

/// D-262 (#494): `src` with the type arguments of each tagged template blanked
/// (`` sql<Row>`..` `` to `` sql     `..` ``), which the TypeScript grammar reads as comparisons in
/// several shapes. Offsets and lines stay. A span counts only when it parses as type arguments, it
/// is no JSX tag and, in the text the caller gets, the template is the argument of a call whose
/// function ends where the span starts.
fn blank_tag_types<'s>(src: &'s [u8], lang: &'static Language) -> Cow<'s, [u8]> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (tick, _) in src.iter().enumerate().filter(|(_, c)| **c == b'`') {
        if let Some(lt) = tag_types_start(src, tick)
            && !jsx_opens(src, lt, tick)
            && is_type_args(src[lt..tick].trim_ascii_end(), lang)
        {
            spans.push((lt, tick));
        }
    }
    // Each round drops spans, so the last one checks the text that is returned.
    while !spans.is_empty() {
        let mut out = src.to_vec();
        for &(a, b) in &spans {
            for c in out[a..b].iter_mut().filter(|c| **c != b'\n') {
                *c = b' ';
            }
        }
        let mut found: HashSet<(usize, usize)> = HashSet::default();
        let _ = parse_root(&out, lang, |root| {
            walk_kinds(Some(root), js_masks(lang)[0], |c| {
                if let (Some(f), Some(a)) = (
                    c.child_by_field_name("function"),
                    c.child_by_field_name("arguments"),
                ) && a.kind() == "template_string"
                {
                    found.insert((f.end_byte() as usize, a.start_byte() as usize));
                }
                true
            });
        });
        let n = spans.len();
        spans.retain(|s| found.contains(s));
        if spans.len() == n {
            return Cow::Owned(out);
        }
    }
    Cow::Borrowed(src)
}

/// Whether `args` (`<A, B[]>`) is one whole list of type arguments.
fn is_type_args(args: &[u8], lang: &'static Language) -> bool {
    let head = b"type _ = X";
    let text = [head, args, b";"].concat();
    parse_root(&text, lang, |root| {
        !root.has_error()
            && root
                .named_child(0)
                .and_then(|t| t.child_by_field_name("value"))
                .and_then(|v| v.child_by_field_name("type_arguments"))
                .is_some_and(|a| {
                    a.start_byte() as usize == head.len()
                        && a.end_byte() as usize == head.len() + args.len()
                })
    }) == Some(true)
}

/// Whether the `<Foo>` at `lt`, which a backtick at `tick` follows, can be a JSX tag before text:
/// a `</Foo>` comes later.
fn jsx_opens(src: &[u8], lt: usize, tick: usize) -> bool {
    let name = |at: usize| {
        let s = src[at..].trim_ascii_start();
        let part = |c: &u8| c.is_ascii_alphanumeric() || *c >= 0x80 || b"_$.-:".contains(c);
        &s[..s.iter().position(|c| !part(c)).unwrap_or(s.len())]
    };
    let tag = name(lt + 1);
    !tag.is_empty() && (tick..src.len()).any(|i| src[i..].starts_with(b"</") && name(i + 2) == tag)
}

/// The `<` of the type arguments that end right before the backtick at `tick`, when the text
/// between can be a type list: brackets balance, and it has no `;` outside them, no backtick and
/// no `&&` or `||` (the grammar takes `A && B` as a type). An `import(...)` type is left to the
/// walk, which draws its edge.
fn tag_types_start(src: &[u8], tick: usize) -> Option<usize> {
    let end = src[..tick].iter().rposition(|c| !c.is_ascii_whitespace())?;
    if src[end] != b'>' {
        return None;
    }
    let mut open: Vec<u8> = Vec::new();
    for i in (1..=end).rev() {
        let prev = src[i - 1];
        match src[i] {
            // The arrow of a function type.
            b'>' if prev == b'=' => {}
            b'>' => open.push(b'<'),
            b')' => open.push(b'('),
            b']' => open.push(b'['),
            b'}' => open.push(b'{'),
            c @ (b'<' | b'(' | b'[' | b'{') if open.pop() != Some(c) => return None,
            b'`' => return None,
            b';' if open.len() == 1 => return None,
            b'&' | b'|' if prev == src[i] => return None,
            _ => {}
        }
        if open.is_empty() {
            let named = prev.is_ascii_alphanumeric() || prev >= 0x80 || b"_$)".contains(&prev);
            let import = src[i..end].windows(7).any(|w| w == b"import(");
            return (named && !import).then_some(i);
        }
    }
    None
}

/// [`extract_js`] plus the start bytes of the `import(...)` calls in a type position.
fn extract_js_typed(
    rel: &str,
    src: &[u8],
    lang: &'static Language,
) -> Option<(Result, HashSet<u32>)> {
    let plain = std::ptr::eq(lang, arborist_grammars::javascript::language());
    let src = &*if plain {
        Cow::Borrowed(src)
    } else {
        blank_tag_types(src, lang)
    };
    parse_root(src, lang, |root| {
        let mut js = Js {
            b: Builder::new(rel),
            js_exp: HashSet::default(),
            js_bare: HashSet::default(),
            js_exp_objs: None,
            js_proto: Vec::new(),
            js_owners: Vec::new(),
            js_field_methods: Vec::new(),
            js_values: Vec::new(),
            js_body_seen: HashSet::default(),
            js_bodies: Vec::new(),
            js_nested: HashMap::default(),
            js_parent: HashMap::default(),
            js_linked: HashSet::default(),
            js_owned: None,
            js_enum_pending: Vec::new(),
            js_prop_pending: Vec::new(),
            js_field_pending: Vec::new(),
            js_plain: plain,
            js_news: JsNews::build(root, src),
            js_iface_ids: HashSet::default(),
            js_iface_pending: Vec::new(),
            ts_fields: HashMap::default(),
            ts_class_of: HashMap::default(),
            js_type_imports: HashSet::default(),
        };
        let [call, new, method, export, jsx] = js_masks(lang);

        for i in 0..root.child_count() {
            if let Some(n) = root.child(i) {
                js.js_statement(n, root, src, "");
            }
        }
        // One walk serves the import calls and every body jsCalls registered. The
        // bodies are in source order and nest, so a stack holds the open ones and
        // its top is the innermost body of the call.
        js.js_bodies.sort_by_key(|b| b.start);
        let mut next = 0;
        let mut open: Vec<JsBody> = Vec::new();
        // Open method_definition spans.
        let mut meths: Vec<(u32, u32)> = Vec::new();
        let mask = call | new | method | jsx;
        walk_kinds(Some(root), mask, |c| {
            while meths.last().is_some_and(|m| c.start_byte() >= m.1) {
                meths.pop();
            }
            if c.kind() == "method_definition" {
                meths.push((c.start_byte(), c.end_byte()));
                return true;
            }
            while open.last().is_some_and(|o| c.start_byte() >= o.end) {
                open.pop();
            }
            while next < js.js_bodies.len() && c.start_byte() >= js.js_bodies[next].start {
                if c.start_byte() < js.js_bodies[next].end {
                    open.push(js.js_bodies[next].clone());
                }
                next += 1;
            }
            let body = open.last().cloned().unwrap_or_default();
            js.js_call_import(c, src, body.caller_id.clone(), &body);
            if !open.is_empty() {
                let in_method = meths
                    .last()
                    .is_some_and(|m| m.0 >= body.start && *m != (body.start, body.end));
                if c.kind().starts_with("jsx_") {
                    if !in_method {
                        js.js_jsx(c, &body, src);
                    }
                } else {
                    js.js_call(c, &body, src, in_method);
                }
            }
            true
        });
        // An exported namespace member is no call target of plain code when the file has a plain one.
        for d in std::mem::take(&mut js.b.js_ns_defs) {
            if js.js_exp.contains(d.id.as_str()) && !js.b.res.defs.iter().any(|p| p.name == d.name)
            {
                js.b.res.defs.push(d);
            }
        }
        js.js_export_orphans(root, src, export);
        js.js_private(root, src);
        // An owner node never takes the id of a declaration.
        for o in std::mem::take(&mut js.js_owners) {
            if !js.b.seen.contains(&o.id) {
                js.const_node(&o.id, &o.owner, o.loc);
            }
        }
        js.js_proto_owners();
        js.flush_enum_members();
        js.flush_props();
        js.flush_iface_methods();
        js_rationale(&mut js.b, src);
        js.flush_field_nodes();
        // A field that got no node: the file holds its methods.
        for (_, _, mid) in std::mem::take(&mut js.js_field_methods) {
            js.b.contains(&mid, Loc::default());
        }
        for (id, name, loc) in std::mem::take(&mut js.js_values) {
            // The name has its node already (a class expression owns its methods).
            let fun = format!("{name}()");
            if js
                .b
                .res
                .nodes
                .iter()
                .any(|n| n.id == id && (n.label == name || n.label == fun))
            {
                continue;
            }
            // Another spelling or a decorator's stub holds the id: step aside.
            let Some(id) = js.b.member_id(id, "const") else {
                continue;
            };
            js.const_node(&id, &name, loc);
            if let Some(n) = js.b.res.nodes.last_mut() {
                n.attributes.insert(JS_VALUE, "const");
            }
        }
        (js.b.res, js.js_type_imports)
    })
}

/// Go `extractJSFile`: [`extract_js`] plus the dynamic_import edges, found by regex as upstream
/// does. `None` when the parse budget stops the parse.
pub(crate) fn extract_js_file(rel: &str, src: &[u8], lang: &'static Language) -> Option<Result> {
    let (mut res, type_imports) = extract_js_typed(rel, src, lang)?;
    let file_id = make_id(&[rel]);
    let is_word = |c: u8| c == b'_' || c.is_ascii_alphanumeric() || c >= 0x80;
    let skip_space = |mut i: usize| {
        while i < src.len() && b" \t\n\r\x0c\x0b".contains(&src[i]) {
            i += 1;
        }
        i
    };
    // slash: // seen on this line
    let (mut line_no, mut prev, mut slash) = (1i64, 0usize, false);
    let mut i = 0;
    while let Some(j) = src[i..].windows(6).position(|w| w == b"import") {
        let at = i + j;
        i = at + "import".len();
        if at > 0 && is_word(src[at - 1]) {
            continue;
        }
        let mut k = skip_space(i);
        if k >= src.len() || src[k] != b'(' {
            continue;
        }
        k = skip_space(k + 1);
        if k >= src.len() || (src[k] != b'\'' && src[k] != b'"' && src[k] != b'`') {
            continue;
        }
        let q = src[k];
        let mut end = k + 1;
        while end < src.len()
            && src[end] != q
            && src[end] != b'\n'
            && (q != b'`' || src[end] != b'$')
        {
            end += 1;
        }
        if end == k + 1 || end >= src.len() || src[end] != q {
            continue;
        }
        let c = skip_space(end + 1);
        if c >= src.len() || src[c] != b')' {
            continue;
        }
        // incremental, keeps it linear
        let mut seg = &src[prev..at];
        prev = at;
        let n = seg.iter().filter(|&&c| c == b'\n').count();
        if n > 0 {
            line_no += n as i64;
            slash = false;
            if let Some(p) = seg.iter().rposition(|&c| c == b'\n') {
                seg = &seg[p + 1..];
            }
        }
        slash = slash || seg.windows(2).any(|w| w == b"//");
        if slash {
            continue;
        }
        // upstream drops an empty package name
        if src[k + 1] == b'/' {
            continue;
        }
        // an import type is no runtime dependency (D-045)
        if type_imports.contains(&(at as u32)) {
            continue;
        }
        res.imps.push(Imp {
            file_id: file_id.clone(),
            file: rel.to_string(),
            spec: go_text(&src[k + 1..end]).into_owned(),
            loc: model_line(line_no),
            dynamic: DYN_IMPORT,
            ..Imp::default()
        });
    }
    Some(res)
}

/// Whether `block` is the body of a namespace or module.
fn js_in_namespace(block: Option<Node<'_>>) -> bool {
    block
        .filter(|b| b.kind() == "statement_block")
        .and_then(|b| b.parent())
        .is_some_and(|g| g.kind() == "internal_module" || g.kind() == "module")
}

/// Go `degenerateName`: whether a symbol name carries no identifier signal; it normalizes to
/// an empty ID (a minified `$`, a JSONC `//` comment key). MakeID would collapse such a name to
/// the bare file stem, producing a label-only noise node that can also collide with an
/// extensionless sibling file. Skip it (#1899).
pub(super) fn degenerate_name(name: &str) -> bool {
    normalize_id(name).is_empty()
}

/// The `contains` edge literal Go writes out in `jsClass`, `jsMethodNode`, `jsMemberScan` and
/// `jsNestedFuncs`: `source` contains `target`.
fn push_contains(b: &mut Builder, source: &str, target: &str, loc: Loc) {
    push_rel(b, Relation::CONTAINS, source, target, loc);
}

/// D-167: a `method` edge from a type or object to a method it owns (Go writes `contains`).
fn push_method(b: &mut Builder, source: &str, target: &str, loc: Loc) {
    push_rel(b, Relation::METHOD, source, target, loc);
}

fn push_rel(b: &mut Builder, relation: Relation, source: &str, target: &str, loc: Loc) {
    b.res.edges.push(Edge {
        source: source.into(),
        target: target.into(),
        relation,
        confidence: Confidence::EXTRACTED,
        source_file: b.src,
        source_location: loc,
        ..Edge::default()
    });
}

/// The names in the expression `n` that its value can be or hold: not a function it calls, nor
/// what a function in it reads.
fn js_wrapped(n: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    match n.kind() {
        "identifier" | "shorthand_property_identifier" => {
            out.insert(node_text(n, src).into_owned());
        }
        "arrow_function"
        | "function_expression"
        | "generator_function"
        | "class"
        | "member_expression" => {}
        kind => {
            for c in (0..n.named_child_count()).filter_map(|i| n.named_child(i)) {
                let callee = matches!(kind, "call_expression" | "new_expression")
                    && c.kind() == "identifier";
                if !callee {
                    js_wrapped(c, src, out);
                }
            }
        }
    }
}

impl Js {
    /// #925: marks the definitions that an ES module (a file with a top-level `import` or
    /// `export`) does not export. What an `export default` wraps or casts (`observer(Obs)`) is
    /// exported.
    // ponytail: a function a module hangs on `window` or `globalThis` counts as not exported.
    fn js_private(&mut self, root: Node<'_>, src: &[u8]) {
        let mut module = false;
        let mut names: HashSet<String> = HashSet::from_iter([self.b.res.default.clone()]);
        for st in (0..root.named_child_count()).filter_map(|i| root.named_child(i)) {
            module |= matches!(st.kind(), "import_statement" | "export_statement");
            if st.kind() != "export_statement" {
                continue;
            }
            if let Some(v) = st.child_by_field_name("value") {
                js_wrapped(v, src, &mut names);
            }
            let Some(d) = st.child_by_field_name("declaration") else {
                // `export = f`
                names.extend(child_by_kind(st, "identifier").map(|n| node_text(n, src).into()));
                continue;
            };
            names.insert(field_text(d, "name", src));
            let decls = (0..d.named_child_count()).filter_map(|i| d.named_child(i));
            names.extend(decls.map(|v| field_text(v, "name", src)));
        }
        if !module {
            return;
        }
        let clause = self.b.res.exports.iter();
        names.extend(clause.map(|e| e.split(" as ").next().unwrap_or(e).to_string()));
        for d in &mut self.b.res.defs {
            d.private = d.owner.is_empty() && !d.export && !names.contains(d.name.as_str());
        }
    }

    /// Go `jsExportOrphans`: gives every exported declarator that has no node yet a node with no
    /// edge, as upstream's export facts do. Any export statement counts, nested or under a parse
    /// error. A const or let with an identifier value also names its whole pattern.
    fn js_export_orphans(&mut self, root: Node<'_>, src: &[u8], mask: u32) {
        walk_kinds(Some(root), mask, |ev| {
            let Some(d) = ev.child_by_field_name("declaration") else {
                return true;
            };
            if d.kind() != "lexical_declaration" && d.kind() != "variable_declaration" {
                return true;
            }
            for i in 0..d.named_child_count() {
                let Some(dc) = d.named_child(i) else { continue };
                let nm = dc.child_by_field_name("name");
                let val = dc.child_by_field_name("value");
                let Some(nm) = nm.filter(|_| dc.kind() == "variable_declarator") else {
                    continue;
                };
                let alias = val.is_some_and(|v| {
                    d.kind() == "lexical_declaration"
                        && (v.kind() == "identifier" || v.kind() == "type_identifier")
                });
                if !alias && nm.kind() != "identifier" {
                    continue;
                }
                // `js_var_funcs` made this one, under its namespace's name (#563).
                if nm.kind() == "identifier" && js_in_namespace(ev.parent()) {
                    continue;
                }
                let name = node_text(nm, src).into_owned();
                let id = make_id(&[&self.b.stem, &name]);
                if !degenerate_name(&name) && !self.b.seen.contains(&id) {
                    self.b.add_node(&id, &name, line(ev));
                }
            }
            true
        });
    }

    /// Go `jsStatement`: handles one node, unwrapping `export ...` first, and recurses into
    /// anything it has no case for: a declaration in an IIFE, a callback or an `if` is a
    /// file-level one. `owner` is the caller of the closures met on the way, empty for none.
    /// `up` is the parent of `n`: a `Node::parent` walks down from the root each time.
    fn js_statement(&mut self, n: Node<'_>, up: Node<'_>, src: &[u8], owner: &str) {
        match n.kind() {
            "export_statement" => {
                let d = n.child_by_field_name("declaration");
                let s = n.child_by_field_name("source");
                if js_has_default(n) {
                    self.js_default(n, d, src);
                }
                if let Some(d) = d {
                    self.js_statement(d, n, src, owner);
                    if !self.b.js_ns.is_empty() {
                        let id = self.b.id(&[&field_text(d, "name", src)]);
                        self.js_exp.insert(id);
                    }
                } else if s.is_none() {
                    self.js_children(n, src, owner);
                }
                if let Some(s) = s {
                    self.js_imp(n, &unquote(&node_text(s, src)), src, true);
                } else if let Some(c) = child_by_kind(n, "export_clause") {
                    for i in 0..c.named_child_count() {
                        let Some(sp) = c.named_child(i) else { continue };
                        let mut e = field_text(sp, "name", src);
                        let a = field_text(sp, "alias", src);
                        if a == "default" {
                            // `export { Foo as default }`
                            self.b.res.default = e.clone();
                        }
                        if !a.is_empty() && a != e {
                            e.push_str(" as ");
                            e.push_str(&a);
                        }
                        self.b.res.exports.push(e);
                    }
                }
            }
            "import_statement" => {
                if let Some(s) = n.child_by_field_name("source") {
                    self.js_imp(n, &unquote(&node_text(s, src)), src, false);
                } else if let Some(s) = child_by_kind(n, "import_require_clause")
                    .and_then(|c| child_by_kind(c, "string"))
                {
                    // D-181: TS `import x = require("m")` (upstream `extract.py:1163-1176`).
                    self.js_imp(n, &unquote(&node_text(s, src)), src, false);
                }
            }
            "function_declaration" | "generator_function_declaration" => self.js_func(n, src),
            "class_declaration" | "abstract_class_declaration" => self.js_class(n, src),
            "interface_declaration" | "type_alias_declaration" | "enum_declaration" => {
                self.js_named_type(n, src)
            }
            "lexical_declaration" | "variable_declaration" => self.js_var_funcs(n, up, src, owner),
            "expression_statement" => {
                self.js_module_exports(n, up, src);
                if !self.js_member_assign(n, src) {
                    // Only a closure in a call statement is the file's call.
                    let mut owner = owner.to_string();
                    for i in 0..n.child_count() {
                        let Some(c) = n.child(i) else { continue };
                        if c.kind() == "call_expression" || c.kind() == "new_expression" {
                            owner = self.b.file_id.clone();
                            // Its closures' members belong to the file.
                            let mut cs = Vec::new();
                            js_top_closures(c, &mut cs);
                            for cl in cs {
                                let fid = self.b.file_id.clone();
                                self.js_member_scan(
                                    cl.child_by_field_name("body"),
                                    &fid,
                                    "",
                                    &fid,
                                    src,
                                );
                            }
                        }
                    }
                    self.js_children(n, src, &owner);
                }
            }
            "internal_module" | "module" => self.js_namespace(n, src, owner),
            "method_definition" | "method_signature" => self.js_lit_method(n, src),
            "arrow_function" | "function_expression" | "function" | "generator_function" => {
                if !owner.is_empty() {
                    self.js_calls(n.child_by_field_name("body"), owner);
                }
                self.js_children(n, src, owner);
            }
            _ => self.js_children(n, src, owner),
        }
    }

    /// Go `jsNamespace`: makes a node for a namespace or module and walks its body with the
    /// name in member ids, so equal names in two namespaces both survive.
    fn js_namespace(&mut self, n: Node<'_>, src: &[u8], owner: &str) {
        let name = unquote(&field_text(n, "name", src));
        if !degenerate_name(&name) {
            let id = self.b.id(&[&name]);
            self.const_node(&id, &name, line(n));
        }
        self.b.js_ns.push(name);
        self.js_children(n, src, owner);
        self.b.js_ns.pop();
    }

    /// Go `jsChildren`.
    fn js_children(&mut self, n: Node<'_>, src: &[u8], owner: &str) {
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i) {
                self.js_statement(c, n, src, owner);
            }
        }
    }

    /// Go `jsMaskedImport`: reports an import() in the type arguments of a generic call that
    /// tree-sitter takes for `a < b > (c)`. Upstream blanks it before parsing.
    fn js_masked_import(&self, n: Node<'_>, src: &[u8]) -> bool {
        let e = crate::langfamily::lang_ext(&self.b.file);
        if e == ".js" || e == ".jsx" || e == ".mjs" || e == ".cjs" {
            return false;
        }
        let mut bin: Option<Node<'_>> = None;
        let mut parens = 0i32;
        let (mut p, mut q) = (n, n.parent());
        while let Some(qq) = q {
            let k = qq.kind();
            if k == "binary_expression" {
                let r = qq.child_by_field_name("right");
                let op = qq.child_by_field_name("operator");
                if let (Some(r), Some(op)) = (r, op)
                    && op.kind() == "<"
                    && r.start_byte() == p.start_byte()
                    && r.end_byte() == p.end_byte()
                {
                    bin = Some(qq);
                }
                break;
            }
            if k == "parenthesized_expression" {
                parens += 1;
            }
            if k != "unary_expression"
                && k != "member_expression"
                && k != "subscript_expression"
                && k != "parenthesized_expression"
                && k != "array"
            {
                break;
            }
            (p, q) = (qq, qq.parent());
        }
        let Some(bin) = bin else {
            return false;
        };
        let mut end = n.end_byte() as usize;
        while end < src.len()
            && src[end] != b'>'
            && ((src[end] == b')' && parens > 0) || !b"();{}".contains(&src[end]))
        {
            if src[end] == b')' {
                parens -= 1;
            }
            end += 1;
        }
        if end >= src.len() || src[end] != b'>' {
            return false;
        }
        end += 1;
        // only failed generics leave ERROR
        let mut a = bin;
        while let Some(par) = a.parent() {
            let mut kids = Vec::new();
            par.children(&mut kids);
            for ch in kids {
                if ch.kind() == "ERROR"
                    && ch.start_byte() as usize <= end + 2
                    && ch.end_byte() as usize + 1 >= end
                {
                    return true;
                }
            }
            a = par;
        }
        false
    }

    /// Go `jsCallImport`: records `require("m")` and `import("m")` as imports; `caller` is the
    /// function holding the call. A computed spec names no file. A `require` in a function is
    /// that function's import (#428, #862, upstream `_js_require_import_edge`).
    fn js_call_import(&mut self, n: Node<'_>, src: &[u8], mut caller: String, body: &JsBody) {
        if n.kind() != "call_expression" {
            return;
        }
        let (Some(f), Some(args)) = (
            n.child_by_field_name("function"),
            n.child_by_field_name("arguments"),
        ) else {
            return;
        };
        if args.named_child_count() == 0 {
            return;
        }
        // The one argument, when it is the only one and a string.
        let one = args
            .named_child(0)
            .filter(|a| args.named_child_count() == 1 && a.kind() == "string");
        if f.kind() == "identifier" && node_text(f, src) == "require" {
            if let Some(a) = one {
                self.b.imp(&unquote(&node_text(a, src)), line(n));
                self.js_require_names(n, src);
                if let Some(im) = self.b.res.imps.last_mut()
                    && !caller.is_empty()
                {
                    im.file_id = caller;
                }
            }
        } else if f.kind() == "import" {
            if js_in_type_position(n) {
                self.js_type_imports.insert(f.start_byte());
                return;
            }
            // TS import-equals parses as a call
            let between = go_text(&src[f.end_byte() as usize..args.start_byte() as usize]);
            if !gostd::strings::trim_space(&between).is_empty()
                && let Some(a) = one
            {
                self.b.imp(&unquote(&node_text(a, src)), line(n));
            }
            if !caller.is_empty() && (js_in_signature(n, body) || self.js_masked_import(n, src)) {
                caller.clear();
            }
            self.b
                .imp_deferred(&js_import_spec(args, src), line(n), &caller);
        }
    }

    /// graphify-rs-0gc.3: names what the `require` call `n`, the last import recorded, binds at
    /// module level. `const X = require('m')` takes the module as `X` (its default export and
    /// its namespace), `const { A, B: C } = require('m')` takes `A` and `B as C`. A `require`
    /// in a function binds no module-level name: its `{ A, B: C }` goes to `binds` as `A` and
    /// `B`, which draws the `imports` edges and nothing else (#637).
    fn js_require_names(&mut self, n: Node<'_>, src: &[u8]) {
        let Some(d) = n.parent().filter(|d| d.kind() == "variable_declarator") else {
            return;
        };
        let top = d
            .parent()
            .and_then(|x| x.parent())
            .is_some_and(|x| x.kind() == "program");
        let Some(nm) = d.child_by_field_name("name") else {
            return;
        };
        let mut names: Vec<String> = Vec::new();
        match nm.kind() {
            "identifier" => {
                let l = node_text(nm, src);
                names.push(format!("default as {l}"));
                names.push(format!("* as {l}"));
            }
            "object_pattern" => {
                for i in 0..nm.named_child_count() {
                    let Some(p) = nm.named_child(i) else { continue };
                    match p.kind() {
                        "shorthand_property_identifier_pattern" => {
                            names.push(node_text(p, src).into_owned());
                        }
                        "pair_pattern" => {
                            let k = p.child_by_field_name("key");
                            let v = p.child_by_field_name("value");
                            if let (Some(k), Some(v)) = (k, v)
                                && k.kind() == "property_identifier"
                                && v.kind() == "identifier"
                            {
                                let (k, v) = (node_text(k, src), node_text(v, src));
                                names.push(if k == v {
                                    k.into_owned()
                                } else {
                                    format!("{k} as {v}")
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        if let Some(im) = self.b.res.imps.last_mut() {
            if top {
                im.names.extend(names);
            } else if nm.kind() == "object_pattern" {
                // Upstream takes every key, whatever its value binds (`a: { x }`, `a: b = 1`).
                for i in 0..nm.named_child_count() {
                    let Some(p) = nm.named_child(i) else { continue };
                    let key = match p.kind() {
                        "shorthand_property_identifier_pattern" => Some(p),
                        "pair_pattern" => p.child_by_field_name("key"),
                        _ => None,
                    };
                    if let Some(k) = key {
                        im.binds.push(node_text(k, src).into_owned());
                    }
                }
            }
        }
    }

    /// graphify-rs-0gc.3: a module-level `module.exports = Foo` is the default export, and
    /// `module.exports = { A, B: b }` exports `A` and `b as B`, as `export { A, b as B }` does.
    fn js_module_exports(&mut self, n: Node<'_>, up: Node<'_>, src: &[u8]) {
        if up.kind() != "program" {
            return;
        }
        let Some(a) = first_named(n).filter(|a| a.kind() == "assignment_expression") else {
            return;
        };
        let (Some(l), Some(r)) = (
            a.child_by_field_name("left"),
            a.child_by_field_name("right"),
        ) else {
            return;
        };
        if l.kind() != "member_expression" || node_text(l, src) != "module.exports" {
            return;
        }
        if r.kind() == "identifier" {
            self.b.res.default = node_text(r, src).into_owned();
        } else if r.kind() == "object" {
            for i in 0..r.named_child_count() {
                let Some(p) = r.named_child(i) else { continue };
                match p.kind() {
                    "shorthand_property_identifier" => {
                        self.b.res.exports.push(node_text(p, src).into_owned());
                    }
                    "pair" => {
                        let (k, v) = (p.child_by_field_name("key"), p.child_by_field_name("value"));
                        if let (Some(k), Some(v)) = (k, v)
                            && k.kind() == "property_identifier"
                            && v.kind() == "identifier"
                        {
                            let (k, v) = (node_text(k, src), node_text(v, src));
                            self.b.res.exports.push(if k == v {
                                k.into_owned()
                            } else {
                                format!("{v} as {k}")
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Go `jsDefault`: records the local name `export default` exports: a declaration's name or
    /// a bare identifier. An anonymous default has none.
    fn js_default(&mut self, n: Node<'_>, d: Option<Node<'_>>, src: &[u8]) {
        if let Some(d) = d {
            self.b.res.default = field_text(d, "name", src);
        } else if let Some(v) = n.child_by_field_name("value")
            && v.kind() == "identifier"
        {
            self.b.res.default = node_text(v, src).into_owned();
        } else if let Some(v) = n.child_by_field_name("value")
            && v.kind() == "object"
        {
            self.js_default_members(v, src);
        }
    }

    /// graphify-rs-0gc.41: records the methods of `export default { foo() {} }` so `m.foo()`
    /// through `import m` binds. A spread, a computed key, a getter or setter, or a name
    /// defined twice makes the object's members uncertain: none is recorded.
    fn js_default_members(&mut self, obj: Node<'_>, src: &[u8]) {
        let mut names: Vec<String> = Vec::new();
        for i in 0..obj.named_child_count() {
            let Some(m) = obj.named_child(i) else {
                continue;
            };
            match m.kind() {
                "method_definition" => {
                    let plain = (0..m.child_count())
                        .filter_map(|j| m.child(j))
                        .all(|c| !matches!(c.kind(), "get" | "set" | "computed_property_name"));
                    let nm = field_text(m, "name", src);
                    if !plain || nm.is_empty() || names.contains(&nm) {
                        return;
                    }
                    names.push(nm);
                }
                "pair" | "shorthand_property_identifier" => {
                    let k = m.child_by_field_name("key");
                    if k.is_some_and(|k| k.kind() == "computed_property_name") {
                        return;
                    }
                    let nm = k.map_or_else(
                        || node_text(m, src).into_owned(),
                        |k| node_text(k, src).into_owned(),
                    );
                    if names.contains(&nm) {
                        return;
                    }
                    names.push(nm);
                }
                _ => return,
            }
        }
        for i in 0..obj.named_child_count() {
            let Some(m) = obj.named_child(i) else {
                continue;
            };
            if m.kind() == "method_definition" {
                let nm = field_text(m, "name", src);
                if !degenerate_name(&nm) {
                    let id = self.b.id(&[&nm]);
                    // A top-level declaration of the same name came first and owns the id:
                    // the method has no node of its own, so no call can bind to it.
                    if !self.b.seen.contains(&id) {
                        self.b.res.default_members.push(id);
                    }
                }
            }
        }
    }

    /// Go `jsImp`: records an import or `export ... from` and the names it binds. An import
    /// entry is "name" or "name as local" (name "default" for the default clause); a re-export
    /// entry is "name" or "name as exported", name being the one in the source module, "* as ns"
    /// for `export * as ns`, which is a node as a const is (#863). A plain `export *` has none.
    fn js_imp(&mut self, n: Node<'_>, spec: &str, src: &[u8], export: bool) {
        self.b.imp_typed(spec, line(n), js_type_only_import(n));
        if spec.is_empty() {
            return;
        }
        let mut names: Vec<String> = Vec::new();
        if let Some(ns) = child_by_kind(n, "namespace_export") {
            names = vec!["*".to_string()];
            if let Some(ns) = child_by_kind(ns, "identifier") {
                let ns = node_text(ns, src);
                names = vec![format!("* as {ns}")];
                if !degenerate_name(&ns) {
                    let id = self.b.id(&[&ns]);
                    self.const_def(&id, &ns, line(n));
                    // Upstream's `context` of the `contains` edge to the namespace.
                    if let Some(e) = self.b.res.edges.last_mut()
                        && e.relation == Relation::CONTAINS
                        && e.target == id.as_str()
                    {
                        e.context = "namespace_export";
                    }
                }
            }
        }
        if let Some(c) = child_by_kind(n, "export_clause") {
            for i in 0..c.named_child_count() {
                if let Some(sp) = c.named_child(i) {
                    js_imp_spec(sp, src, &mut names);
                }
            }
        }
        if let Some(c) = child_by_kind(n, "import_clause") {
            for i in 0..c.named_child_count() {
                let Some(k) = c.named_child(i) else { continue };
                match k.kind() {
                    "identifier" => names.push(format!("default as {}", node_text(k, src))),
                    // graphify-rs-0gc.2: `import * as ns` binds the module to `ns`.
                    "namespace_import" => {
                        if let Some(id) = child_by_kind(k, "identifier") {
                            names.push(format!("* as {}", node_text(id, src)));
                        }
                    }
                    "named_imports" => {
                        for j in 0..k.named_child_count() {
                            if let Some(sp) = k.named_child(j) {
                                js_imp_spec(sp, src, &mut names);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(im) = self.b.res.imps.last_mut() {
            im.export = export;
            im.names.extend(names);
        }
    }

    /// Go `jsHeritage`: records the bases of a class or interface from its extends, implements
    /// or bare JS heritage clause. Only a plain or generic name is bound, or one a module
    /// qualifies (`ns.Base`, #863): a call names no declaration.
    fn js_heritage(&mut self, from_id: &str, clause: Node<'_>, src: &[u8]) {
        let rel = if clause.kind() == "implements_clause" {
            "implements"
        } else {
            "inherits"
        };
        for i in 0..clause.named_child_count() {
            let Some(mut c) = clause.named_child(i) else {
                continue;
            };
            if c.kind() == "generic_type" {
                let Some(g) = c.named_child(0) else { continue };
                c = g;
            }
            if c.kind() == "identifier" || c.kind() == "type_identifier" {
                self.b
                    .type_ref(from_id, &node_text(c, src), rel, line(clause));
            }
            let (ns, name) = match c.kind() {
                "member_expression" => ("object", "property"),
                "nested_type_identifier" => ("module", "name"),
                _ => continue,
            };
            let ns = c
                .child_by_field_name(ns)
                .filter(|q| q.kind() == "identifier");
            let Some(ns) = ns.map(|q| node_text(q, src)) else {
                continue;
            };
            if self.js_news.shadows(c, &ns) {
                continue;
            }
            let before = self.b.res.type_refs.len();
            self.b
                .type_ref(from_id, &field_text(c, name, src), rel, line(clause));
            if let Some(t) = self.b.res.type_refs.get_mut(before) {
                t.qual = ns.as_ref().into();
            }
        }
    }

    /// D-373: records on the def `id` the class the function `f`, called `name`, returns.
    fn js_returns(&mut self, id: &str, f: Node<'_>, name: &str, src: &[u8]) {
        if let Some(class) = self.js_news.returned_class(f, name, src)
            && !JS_NEW_BUILTINS.contains(class.as_str())
            && let Some(d) = self.b.res.defs.last_mut().filter(|d| d.id == id)
        {
            d.returns = class.into();
        }
    }

    /// D-373 (#863): the class the static method `m` returns: the one its return type names, else
    /// the one it makes.
    fn js_static_returns(&self, m: Node<'_>, src: &[u8]) -> Option<String> {
        let is = |k| child_by_kind(m, k).is_some();
        if m.kind() != "method_definition" || is("get") || is("set") || is("async") || is("*") {
            return None;
        }
        m.child_by_field_name("return_type")
            .and_then(|t| ts_type_name(t, src))
            .filter(|t| !js_type_param_in_scope(m, t, src) && !js_binds_type_param(m, t, src))
            .or_else(|| self.js_news.returned_class(m, "", src))
            .filter(|t| !JS_NEW_BUILTINS.contains(t.as_str()))
    }

    /// Go `jsFunc`.
    fn js_func(&mut self, n: Node<'_>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if degenerate_name(&name) {
            return;
        }
        let id = self.b.id(&[&name]);
        self.b.def(&id, &name, &format!("{name}()"), line(n));
        self.js_returns(&id, n, &name, src);
        self.js_fn_body(n.child_by_field_name("body"), &id, src);
        self.js_member_scan(n.child_by_field_name("body"), &id, &name, &id, src);
    }

    /// Go `jsClass`.
    fn js_class(&mut self, n: Node<'_>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if degenerate_name(&name) {
            return;
        }
        let class_id = self.b.id(&[&name]);
        self.b.def(&class_id, &name, &name, line(n));
        if let Some(h) = child_by_kind(n, "class_heritage") {
            self.js_heritage(&class_id, h, src);
            for i in 0..h.named_child_count() {
                if let Some(c) = h.named_child(i)
                    && (c.kind() == "extends_clause" || c.kind() == "implements_clause")
                {
                    self.js_heritage(&class_id, c, src);
                }
            }
        }

        // `@D export class X {}` hangs the decorator on the export statement.
        self.js_decorators(&class_id, n, src);
        if let Some(p) = n.parent()
            && p.kind() == "export_statement"
        {
            self.js_decorators(&class_id, p, src);
        }

        let Some(body) = n.child_by_field_name("body") else {
            return;
        };
        let fields = ts_class_fields(body, src);
        for (k, fs) in [('i', &fields.inst), ('s', &fields.stat)] {
            for (f, t) in fs.iter().collect::<std::collections::BTreeMap<_, _>>() {
                self.b
                    .res
                    .ts_fields
                    .push(format!("{class_id}\t{k}\t{f}\t{t}"));
            }
        }
        if !(fields.inst.is_empty() && fields.stat.is_empty()) {
            self.ts_fields.insert(class_id.clone(), fields);
        }
        // D-343: the objects and type literals its fields hold, read after its own members, which
        // keep the plain ids: (data field, owner id, owner label, members).
        let mut lits: Vec<(Option<String>, String, String, Node<'_>)> = Vec::new();
        // Decorators written before the next member.
        let mut pending: Vec<Node<'_>> = Vec::new();
        // Method bodies to scan once every member has its node.
        let mut scans: Vec<(Option<Node<'_>>, String)> = Vec::new();
        // `abstract f() {}` parses as an ERROR holding the signatures (graphify-go-vi5.49). D-202:
        // upstream's walk keeps the class for whatever an ERROR holds (`engine.py:12596`), so a
        // `method_signature` or `method_definition` there is a member too, labelled `.name()` as
        // upstream writes it (flag `true`: no `labels differ`).
        let mut members: Vec<(Node<'_>, bool)> = Vec::new();
        for i in 0..body.child_count() {
            let Some(m) = body.child(i) else { continue };
            if m.kind() == "ERROR" {
                for j in 0..m.child_count() {
                    if let Some(c) = m.child(j)
                        && matches!(
                            c.kind(),
                            "abstract_method_signature" | "method_signature" | "method_definition"
                        )
                    {
                        members.push((c, c.kind() != "abstract_method_signature"));
                    }
                }
            } else {
                members.push((m, false));
            }
        }
        for (m, in_err) in members {
            if m.kind() == "class_static_block" {
                self.js_children(m, src, "");
                continue;
            }
            if m.kind() == "decorator" {
                pending.push(m);
                continue;
            }
            // A comment or a `;` does not part a decorator from its member.
            if !m.is_named() || m.kind() == "comment" {
                continue;
            }
            let mut decos = std::mem::take(&mut pending);
            // The node with the parameters and the body; `field_fn` is Go's `fn != m`.
            let mut func = m;
            let mut field_fn = false;
            if m.kind() == "public_field_definition" || m.kind() == "field_definition" {
                // A field is no node: its type and its decorators are the class's.
                self.js_type_names(&class_id, m.child_by_field_name("type"), src, line(m));
                self.js_decorators(&class_id, m, src);
                for d in &decos {
                    self.js_decorator(&class_id, *d, src);
                }
                // A function value makes the field a method too.
                match m.child_by_field_name("value") {
                    Some(v) if js_func_value(v) => {
                        func = v;
                        field_fn = true;
                    }
                    v => {
                        if let Some(fname) = js_field_name(m, src) {
                            let owner_id = self.b.plain_id(&[&name, &fname]);
                            let owner = format!("{name}.{fname}");
                            for members in
                                v.and_then(js_members).into_iter().chain(js_type_literal(m))
                            {
                                lits.push((
                                    Some(fname.clone()),
                                    owner_id.clone(),
                                    owner.clone(),
                                    members,
                                ));
                            }
                        }
                        continue;
                    }
                }
                decos.clear();
            } else if m.kind() != "method_definition"
                && m.kind() != "abstract_method_signature"
                && m.kind() != "method_signature"
            {
                continue;
            }
            let mut mname = field_text(m, "name", src);
            if mname.is_empty() {
                mname = field_text(m, "property", src);
            }
            // `override abstract h()` parses as name "abstract" then ERROR "h".
            if mname == "abstract"
                && let Some(e) = child_by_kind(m, "ERROR")
                && e.named_child_count() == 1
                && let Some(c) = e.named_child(0)
                && c.kind() == "identifier"
            {
                mname = node_text(c, src).into_owned();
            }
            if degenerate_name(&mname) {
                continue;
            }
            let mid = self.b.id(&[&name, &mname]);
            // The class owns an id another symbol took first too, as upstream.
            push_method(&mut self.b, &class_id, &mid, line(m));
            let is_static = child_by_kind(m, "static").is_some();
            self.ts_class_of
                .insert(mid.clone(), (class_id.clone(), is_static));
            // An overload's node sits at its first signature.
            if !self.b.seen.contains(&mid) {
                let owner = if in_err { "" } else { &name };
                let returns = is_static.then(|| self.js_static_returns(m, src)).flatten();
                self.b
                    .add_node(&mid, &format!("{owner}.{mname}()"), line(m));
                self.b.res.defs.push(Def {
                    id: (&mid).into(),
                    name: (&mname).into(),
                    file: (&self.b.file).into(),
                    is_abstract: m.kind() != "method_definition" && !field_fn,
                    is_static,
                    is_instance: !is_static,
                    returns: returns.unwrap_or_default().into(),
                    ..Def::default()
                });
            } else if let Some(d) = self.b.res.defs.iter_mut().rev().find(|d| d.id == mid) {
                // The implementation after overload signatures is no abstract method.
                if m.kind() == "method_definition" || field_fn {
                    d.is_abstract = false;
                }
                // Overloads can return one class each.
                if is_static {
                    d.returns = String::new().into();
                }
                d.is_static |= is_static;
                d.is_instance |= !is_static;
            }
            if !field_fn {
                self.js_decorators(&mid, m, src);
            }
            for d in &decos {
                self.js_decorator(&mid, *d, src);
            }
            if !field_fn {
                self.js_signature(&mid, func, src);
            } else if let Some(members) = js_type_literal(m) {
                // D-343: `f: { m(): void } = () => {}`: the signatures are the field's.
                lits.push((None, mid.clone(), format!("{name}.{mname}"), members));
            }
            // D-341 (#399): a field's function declares its nested functions too, so a bare call
            // there binds to them, not to another file's function of the same name.
            self.js_fn_body(func.child_by_field_name("body"), &mid, src);
            if !field_fn {
                scans.push((func.child_by_field_name("body"), mid));
            }
        }
        // `this.x = fn` is the class's; a local object stays the method's.
        for (bd, id) in scans {
            self.js_member_scan(bd, &class_id, &name, &id, src);
        }
        for (field, owner_id, owner, members) in lits {
            for (id, at) in self.js_member_nodes(&owner_id, &owner, members, src) {
                match &field {
                    Some(f) => self
                        .js_field_methods
                        .push((class_id.clone(), f.clone(), id)),
                    None => push_method(&mut self.b, &owner_id, &id, at),
                }
            }
        }
        self.js_field_nodes(&class_id, &name, body, src);
    }

    /// D-343 (#401): a node `owner.m()` for each method directly in `members`, with its calls.
    /// Returns `(id, location)` of each node made, for the caller to hang on its owner.
    fn js_member_nodes(
        &mut self,
        owner_id: &str,
        owner: &str,
        members: Node<'_>,
        src: &[u8],
    ) -> Vec<(String, Loc)> {
        let mut made = Vec::new();
        for i in 0..members.named_child_count() {
            let Some(m) = members.named_child(i) else {
                continue;
            };
            if m.kind() != "method_definition" && m.kind() != "method_signature" {
                continue;
            }
            let name = field_text(m, "name", src);
            if degenerate_name(&name) {
                continue;
            }
            let id = make_id(&[owner_id, &name]);
            let label = format!("{owner}.{name}()");
            // A getter and its setter are one node.
            if self
                .b
                .res
                .nodes
                .iter()
                .any(|n| n.id == id && n.label == label)
            {
                continue;
            }
            let Some(id) = self.b.member_id(id, "member") else {
                continue;
            };
            self.b.add_node(&id, &label, line(m));
            self.js_fn_body(m.child_by_field_name("body"), &id, src);
            made.push((id, line(m)));
        }
        made
    }

    /// Keeps each data field and constructor parameter property of a class for
    /// [`Js::flush_field_nodes`]. A field with a function value is a method already.
    fn js_field_nodes(&mut self, class_id: &str, class: &str, body: Node<'_>, src: &[u8]) {
        // After a parse error before the JavaScript grammar's class body, the body can be the braces
        // of a later statement.
        // The grammar can also read a Flow `extends Base<T> {` with its real body into the heritage.
        if self.js_plain
            && body.parent().is_some_and(|c| {
                child_by_kind(c, "ERROR").is_some()
                    || child_by_kind(c, "class_heritage").is_some_and(|h| {
                        let h = node_text(h, src);
                        h.split('>')
                            .skip(1)
                            .any(|t| gostd::strings::trim_space(t).starts_with('{'))
                    })
            })
        {
            return;
        }
        let mut found: Vec<Node<'_>> = Vec::new();
        // A statement spilled out of a method body is in the class body: a later `field_definition`
        // can be an assignment to a local.
        let mut spilled = false;
        // Every child: a missing `;` is no named one.
        for i in 0..body.child_count() {
            let Some(m) = body.child(i) else {
                continue;
            };
            spilled |= match m.kind() {
                "field_definition" => matches!(
                    field_text(m, "property", src).as_str(),
                    "const" | "let" | "var" | "return"
                ),
                "method_definition" => matches!(
                    field_text(m, "name", src).as_str(),
                    "if" | "for" | "while" | "switch"
                ),
                _ => false,
            };
            match m.kind() {
                // The JavaScript grammar says `field_definition` and `property`.
                "public_field_definition" | "field_definition"
                    if !m.child_by_field_name("value").is_some_and(js_func_value)
                        && !(m.kind() == "field_definition"
                            && (spilled || js_field_garbled(body, i, src))) =>
                {
                    found.extend(
                        m.child_by_field_name("name")
                            .or_else(|| m.child_by_field_name("property")),
                    );
                }
                "method_definition" if field_text(m, "name", src) == "constructor" => {
                    let Some(ps) = m.child_by_field_name("parameters") else {
                        continue;
                    };
                    for j in 0..ps.named_child_count() {
                        let Some(p) = ps.named_child(j) else { continue };
                        if (p.kind() == "required_parameter" || p.kind() == "optional_parameter")
                            && (child_by_kind(p, "accessibility_modifier").is_some()
                                || child_by_kind(p, "readonly").is_some())
                        {
                            found.extend(p.child_by_field_name("pattern"));
                        }
                    }
                }
                _ => {}
            }
        }
        // Last, so a declared field keeps its declaration's line.
        if self.js_plain {
            found.extend(js_ctor_fields(body, src));
        }
        for nn in found {
            // A string key loses its quotes; a computed or numeric key is no field name.
            let fname = match nn.kind() {
                "property_identifier" | "private_property_identifier" | "identifier" => {
                    node_text(nn, src).into_owned()
                }
                "string" => unquote(&node_text(nn, src)),
                _ => continue,
            };
            if degenerate_name(&fname) {
                continue;
            }
            let fid = self.b.plain_id(&[class, &fname]);
            self.js_field_pending.push((
                class_id.to_string(),
                class.to_string(),
                fname,
                fid,
                line(nn),
            ));
        }
    }

    /// A node `Class.field` with a `defines` edge from the class for each field
    /// [`Js::js_field_nodes`] kept (beyond upstream; as the C++ members of a9n.16). It runs after
    /// every other node of the file: a field never takes an id another declaration has, nor one
    /// a later declaration needs, but steps aside to `<id>_field`. The same name twice in one
    /// class (a field and a parameter property) is one node. No Def: no call binds to a field.
    fn flush_field_nodes(&mut self) {
        let mut done: HashSet<(String, String)> = HashSet::default();
        for (class_id, class, fname, fid, loc) in std::mem::take(&mut self.js_field_pending) {
            if !done.insert((class_id.clone(), fname.clone())) {
                continue;
            }
            // Taken: a node, or the stub of an unresolved decorator (id `make_id(file, name)`).
            let taken = |b: &Builder, id: &str| {
                b.seen.contains(id)
                    || b.res
                        .type_refs
                        .iter()
                        .any(|t| t.stub && make_id(&[&b.file, &t.name]) == id)
            };
            let fid_base = fid.clone();
            let mut id = fid;
            let mut n = 1;
            while taken(&self.b, &id) {
                n += 1;
                id = make_id(&[
                    &fid_base,
                    "field",
                    &(if n > 2 { n.to_string() } else { String::new() }),
                ]);
                if n > 50 {
                    break;
                }
            }
            if taken(&self.b, &id) {
                continue;
            }
            self.b.add_node(&id, &format!("{class}.{fname}"), loc);
            for (c, f, mid) in std::mem::take(&mut self.js_field_methods) {
                if c == class_id && f == fname {
                    push_method(&mut self.b, &id, &mid, loc);
                } else {
                    self.js_field_methods.push((c, f, mid));
                }
            }
            self.b.res.edges.push(Edge {
                source: class_id.into(),
                target: id.into(),
                relation: rel("defines"),
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: loc,
                ..Edge::default()
            });
        }
    }

    /// Go `jsSignature`: records the types the parameters and the return type of the method
    /// `m` name, and the decorators of its parameters.
    fn js_signature(&mut self, id: &str, m: Node<'_>, src: &[u8]) {
        if let Some(ps) = m.child_by_field_name("parameters") {
            for i in 0..ps.named_child_count() {
                let Some(p) = ps.named_child(i) else { continue };
                self.js_type_names(id, p.child_by_field_name("type"), src, line(m));
                self.js_decorators(id, p, src);
            }
        }
        self.js_type_names(id, m.child_by_field_name("return_type"), src, line(m));
    }

    /// Go `jsTypeNames`: records each name under the type annotation `n` as a type reference of
    /// `id`. Resolve keeps only the names the file imports.
    fn js_type_names(&mut self, id: &str, n: Option<Node<'_>>, src: &[u8], loc: Loc) {
        walk(n, |c| match c.kind() {
            "nested_type_identifier" => {
                let name = field_text(c, "name", src);
                if !JS_PRIMITIVE.contains(name.as_str()) {
                    self.b.type_ref(id, &name, "references", loc);
                }
                false
            }
            "type_identifier" | "identifier" => {
                let name = node_text(c, src);
                // No climb for a name that is no type parameter anywhere in the file.
                if !JS_PRIMITIVE.contains(&*name)
                    && !(self.js_news.type_params.contains(&*name)
                        && js_type_param_in_scope(c, &name, src))
                {
                    self.b.type_ref(id, &name, "references", loc);
                }
                true
            }
            _ => true,
        });
    }

    /// Go `jsDecorators`: records the decorators that are children of `n`.
    fn js_decorators(&mut self, id: &str, n: Node<'_>, src: &[u8]) {
        for i in 0..n.child_count() {
            if let Some(d) = n.child(i)
                && d.kind() == "decorator"
            {
                self.js_decorator(id, d, src);
            }
        }
    }

    /// Go `jsDecorator`: records a references edge from `id` to the name of decorator `d`:
    /// `@D`, `@D(x)`, and the last name of `@ns.D`.
    fn js_decorator(&mut self, id: &str, d: Node<'_>, src: &[u8]) {
        let mut e = first_named(d);
        // `@(Link().toMany())`: the parenthesised chain names its last call
        // (upstream `_ts_decorator_target_name`: the last call_expression child;
        // without a call, none when an ERROR is present, else the first child
        // that is neither ERROR nor comment).
        if let Some(x) = e
            && x.kind() == "parenthesized_expression"
        {
            let kids: Vec<Node<'_>> = (0..x.named_child_count())
                .filter_map(|i| x.named_child(i))
                .collect();
            e = kids
                .iter()
                .rev()
                .find(|c| c.kind() == "call_expression")
                .copied()
                .or_else(|| {
                    if kids.iter().any(|c| c.kind() == "ERROR") {
                        None
                    } else {
                        kids.iter().find(|c| c.kind() != "comment").copied()
                    }
                });
        }
        if let Some(x) = e
            && x.kind() == "call_expression"
        {
            e = x.child_by_field_name("function");
        }
        if let Some(x) = e
            && x.kind() == "member_expression"
        {
            e = x.child_by_field_name("property");
        }
        if let Some(x) = e
            && (x.kind() == "identifier" || x.kind() == "property_identifier")
        {
            let before = self.b.res.type_refs.len();
            self.b
                .ref_(id, &node_text(x, src), "references", true, line(d));
            // D-424: the position of the decorator says nothing about it
            if let Some(t) = self.b.res.type_refs.get_mut(before) {
                t.context = "decorator".to_string().into();
            }
        }
    }

    /// Go `jsNamedType`.
    fn js_named_type(&mut self, n: Node<'_>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if degenerate_name(&name) {
            return;
        }
        let id = self.b.id(&[&name]);
        self.b.def(&id, &name, &name, line(n));
        if let Some(c) = child_by_kind(n, "extends_type_clause") {
            self.js_heritage(&id, c, src);
        }
        if n.kind() == "enum_declaration"
            && let Some(body) = n.child_by_field_name("body")
        {
            self.js_enum_members(&id, body, src);
        }
        // An interface references its property types; its method signatures
        // wait for their nodes (graphify-go-vi5.9).
        // An interface references its property types and owns its method signatures.
        if let Some(body) = n.child_by_field_name("body")
            && n.kind() == "interface_declaration"
        {
            for i in 0..body.named_child_count() {
                let Some(m) = body.named_child(i) else {
                    continue;
                };
                if m.kind() == "property_signature" {
                    self.js_type_names(&id, m.child_by_field_name("type"), src, line(m));
                    self.js_prop_node(&id, &name, m, false, src);
                } else if m.kind() == "method_signature" {
                    self.js_iface_method(&id, &name, m, src);
                }
            }
        }
        // `type T = { a: number }` (also unqualified `Readonly<{..}>`): the literal's direct
        // method signatures and function-typed properties are methods, as an interface's
        // signatures; its other properties are the alias's.
        if n.kind() == "type_alias_declaration"
            && let Some(value) = n.child_by_field_name("value")
            && let Some(v) = js_alias_literal(value, src)
        {
            for i in 0..v.named_child_count() {
                let Some(m) = v.named_child(i) else { continue };
                if m.kind() == "method_signature" || js_fn_property(m) {
                    self.js_iface_method(&id, &name, m, src);
                } else if m.kind() == "property_signature" && value.kind() == "object_type" {
                    self.js_prop_node(&id, &name, m, true, src);
                }
            }
        }
    }

    /// Keeps the property `m` of `type_id` for [`Js::flush_props`]. A string key loses its
    /// quotes; a numeric or computed key is no node. `literal` is an alias's type literal, whose
    /// function-typed properties are methods upstream (`engine.py:11014`): not made here.
    fn js_prop_node(
        &mut self,
        type_id: &str,
        type_name: &str,
        m: Node<'_>,
        literal: bool,
        src: &[u8],
    ) {
        let Some(k) = m.child_by_field_name("name") else {
            return;
        };
        let pname = match k.kind() {
            "property_identifier" => node_text(k, src).into_owned(),
            "string" => unquote(&node_text(k, src)),
            _ => return,
        };
        if degenerate_name(&pname) {
            return;
        }
        if literal && js_fn_property(m) {
            return;
        }
        self.js_prop_pending
            .push((type_id.to_string(), type_name.to_string(), pname, line(m)));
    }

    /// A node `Type.prop` with a `defines` edge from the interface or type alias for each kept
    /// property (beyond upstream; as the class fields of #323), made after every other node
    /// of the file so it never takes an id a declaration needs: a taken id steps aside to
    /// `<id>_field`. A property a merged interface repeats is one node. No Def.
    fn flush_props(&mut self) {
        let mut made: HashSet<String> = HashSet::default();
        for (type_id, type_name, pname, loc) in std::mem::take(&mut self.js_prop_pending) {
            let mut pid = self.b.plain_id(&[&type_name, &pname]);
            if made.contains(&pid) {
                continue;
            }
            if self.b.seen.contains(&pid) {
                pid = make_id(&[&pid, "field"]);
                if self.b.seen.contains(&pid) {
                    continue;
                }
            }
            made.insert(pid.clone());
            self.b.add_node(&pid, &format!("{type_name}.{pname}"), loc);
            self.b.res.edges.push(Edge {
                source: type_id.into(),
                target: pid.into(),
                relation: rel("defines"),
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: loc,
                ..Edge::default()
            });
        }
    }

    /// The members of an enum body, `case_of` the enum (upstream `engine.py:7820`), kept for
    /// [`Js::flush_enum_members`]. A bare member is a `property_identifier`; `A = 1` is an
    /// `enum_assignment` whose name may be a quoted string.
    fn js_enum_members(&mut self, enum_id: &str, body: Node<'_>, src: &[u8]) {
        for i in 0..body.named_child_count() {
            let Some(m) = body.named_child(i) else {
                continue;
            };
            let name_node = match m.kind() {
                "property_identifier" => Some(m),
                "enum_assignment" => m.child_by_field_name("name"),
                _ => None,
            };
            let Some(nn) = name_node else { continue };
            let text = node_text(nn, src);
            let name = text.trim_matches(['\'', '"', '`']);
            if !name.is_empty() {
                self.js_enum_pending
                    .push((enum_id.to_string(), name.to_string(), line(m)));
            }
        }
    }

    /// Makes the nodes of the members [`Js::js_enum_members`] kept, after every other node of
    /// the file has its id. A member that repeats an earlier one (`Value`, `value`), has a
    /// punctuation-only name or has the enum's own id adds nothing, as upstream. A member whose
    /// id another declaration took (`enum Color { Green }` and `class Color_Green {}`) steps
    /// aside to `<id>_case` once every member has its own id, and only if that is free too.
    fn flush_enum_members(&mut self) {
        let mut members: HashSet<String> = HashSet::default();
        let mut aside: Vec<(String, String, String, Loc)> = Vec::new();
        for (enum_id, name, loc) in std::mem::take(&mut self.js_enum_pending) {
            let mid = make_id(&[&enum_id, &name]);
            if degenerate_name(&name) || mid == enum_id || members.contains(&mid) {
                continue;
            }
            if self.b.seen.contains(&mid) {
                aside.push((enum_id, name, mid, loc));
            } else {
                members.insert(mid.clone());
                self.enum_member(&enum_id, &mid, &name, loc);
            }
        }
        for (enum_id, name, mid, loc) in aside {
            if members.contains(&mid) {
                continue;
            }
            // `<id>_case`, then `<id>_case2`, ... the first free id.
            let free = (0..8)
                .map(|k| match k {
                    0 => make_id(&[&mid, "case"]),
                    k => make_id(&[&mid, &format!("case{}", k + 1)]),
                })
                .find(|a| !self.b.seen.contains(a));
            let Some(alt) = free else { continue };
            members.insert(mid);
            self.enum_member(&enum_id, &alt, &name, loc);
        }
    }

    fn enum_member(&mut self, enum_id: &str, mid: &str, name: &str, loc: Loc) {
        self.b.add_node(mid, name, loc);
        self.b.res.edges.push(Edge {
            source: enum_id.into(),
            target: mid.into(),
            relation: Relation::CASE_OF,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: loc,
            ..Edge::default()
        });
    }

    /// A method node for the signature `m` of interface `iface` (upstream `extract.py:1616`
    /// lists `method_signature` among the TS function types).
    fn js_iface_method(&mut self, iface_id: &str, iface: &str, m: Node<'_>, src: &[u8]) {
        let mname = field_text(m, "name", src);
        if degenerate_name(&mname) {
            return;
        }
        let id = self.b.plain_id(&[iface, &mname]);
        let placeholder = format!("\0iface{}", self.js_iface_pending.len());
        self.js_iface_pending.push(IfacePending {
            iface_id: iface_id.to_string(),
            id,
            label: format!("{iface}.{mname}()"),
            placeholder: placeholder.clone(),
            loc: line(m),
        });
        // No Def: until a call can be typed, an interface method is no call or markdown
        // target (a name-based bind to it would be wrong).
        self.js_signature(&placeholder, m, src);
    }

    /// Makes the nodes of the interface signatures [`Js::js_iface_method`] kept, after every
    /// other declaration of the file: a signature never takes another node's id. An id held by
    /// a node of the same label (a merged class method, an earlier overload) is shared; any
    /// other holder makes the signature step aside to `<id>_sig`.
    fn flush_iface_methods(&mut self) {
        let mut fin: HashMap<String, Option<String>> = HashMap::default();
        for p in std::mem::take(&mut self.js_iface_pending) {
            let same = |b: &Builder, id: &str| {
                b.res.nodes.iter().any(|n| n.id == id && n.label == p.label)
            };
            let mut id = p.id.clone();
            let mut res = Some(id.clone());
            if self.b.seen.contains(&id) && !same(&self.b, &id) {
                id = make_id(&[&id, "sig"]);
                res = if self.b.seen.contains(&id) && !same(&self.b, &id) {
                    None
                } else {
                    Some(id.clone())
                };
            }
            if let Some(id) = &res
                && !self.b.seen.contains(id)
            {
                self.b.add_node(id, &p.label, p.loc);
                push_method(&mut self.b, &p.iface_id, id, p.loc);
            }
            fin.insert(p.placeholder, res);
        }
        self.b
            .res
            .type_refs
            .retain_mut(|r| match fin.get(r.from_id.as_str()) {
                Some(Some(id)) => {
                    r.from_id = id.into();
                    true
                }
                Some(None) => false,
                None => true,
            });
        self.b.stub_ids.take(); // some of its references are gone
    }

    /// Go `jsVarFuncs`: captures `const foo = () => {}` and `const foo = function() {}`, the
    /// dominant way functions are defined in modern JS/TS. Below module level it makes no node
    /// and only walks the value, as upstream's #1077 guard.
    fn js_var_funcs(&mut self, n: Node<'_>, up: Node<'_>, src: &[u8], owner: &str) {
        let mut p = Some(up);
        let exported = p.is_some_and(|x| x.kind() == "export_statement");
        if exported {
            p = p.and_then(|x| x.parent());
        }
        let top = p.is_some_and(|x| x.kind() == "program");
        // An exported variable of a namespace body is an orphan node.
        let in_ns = exported && js_in_namespace(p);
        for i in 0..n.child_count() {
            let Some(d) = n.child(i) else { continue };
            if d.kind() != "variable_declarator" {
                continue;
            }
            if let Some(nm) = d.child_by_field_name("name")
                && in_ns
                && nm.kind() == "identifier"
                && !degenerate_name(&node_text(nm, src))
            {
                let t = node_text(nm, src).into_owned();
                let id = self.b.id(&[&t]);
                self.b.add_node(&id, &t, line(d));
                self.js_bare.insert(id);
            }
            let val = d.child_by_field_name("value");
            // D-340 (#561): a module-level const or let that nothing else makes a node is one,
            // with no Def: it is no call target. It waits for the end of the file, so any other node
            // of the same id wins.
            if top
                && n.kind() == "lexical_declaration"
                && val.is_none_or(|v| {
                    !js_func_value(v)
                        && !js_const_value(d, v, exported, src)
                        && !js_requires(v, src)
                })
                && let Some(nm) = d.child_by_field_name("name")
                && nm.kind() == "identifier"
                && !degenerate_name(&node_text(nm, src))
            {
                let name = node_text(nm, src).into_owned();
                let id = self.b.plain_id(&[&name]);
                self.js_values.push((id, name, line(d)));
            }
            // A type literal's method signatures are the walk's too, where no
            // value takes the declarator.
            if let Some(t) = d.child_by_field_name("type") {
                let skip = val.is_some_and(|v| {
                    js_func_value(v)
                        || (top
                            && n.kind() == "lexical_declaration"
                            && js_const_value(d, v, exported, src))
                });
                if !skip {
                    self.js_statement(t, d, src, owner);
                }
            }
            let Some(val) = val else { continue };
            let func = val.kind() == "arrow_function"
                || val.kind() == "function_expression"
                || val.kind() == "function"
                || (val.kind() == "generator_function" && n.kind() == "lexical_declaration");
            if top
                && !func
                && n.kind() == "lexical_declaration"
                && self.js_const(d, val, exported, src)
            {
                // D-342 (#396): the methods of the object or class expression the const holds.
                let mut v = val;
                while matches!(v.kind(), "as_expression" | "satisfies_expression")
                    && let Some(c) = v.named_child(0)
                {
                    v = c;
                }
                let name = d
                    .child_by_field_name("name")
                    .filter(|n| n.kind() == "identifier" && !degenerate_name(&node_text(*n, src)));
                if let Some(members) = js_members(v).filter(|_| name.is_some()) {
                    for i in 0..members.named_child_count() {
                        if let Some(m) = members
                            .named_child(i)
                            .filter(|m| m.kind() == "method_definition")
                        {
                            self.js_lit_method(m, src);
                        }
                    }
                }
                continue;
            }
            if !top || !func {
                self.js_statement(val, d, src, owner);
                continue;
            }
            let name = field_text(d, "name", src);
            if degenerate_name(&name) {
                continue;
            }
            let id = self.b.id(&[&name]);
            self.b.def(&id, &name, &format!("{name}()"), line(d));
            self.js_returns(&id, val, &name, src);
            self.js_fn_body(val.child_by_field_name("body"), &id, src);
            // D-343 (#401): `var a: { m(): void } = () => {}`. After the body: a nested function
            // of the same name keeps the id.
            if let Some(members) = js_type_literal(d) {
                for (m, at) in self.js_member_nodes(&id, &name, members, src) {
                    push_method(&mut self.b, &id, &m, at);
                }
            }
            if n.kind() == "lexical_declaration" {
                self.js_member_scan(val.child_by_field_name("body"), &id, &name, &id, src);
            }
        }
    }

    /// Go `jsConst`: makes a node for a module-level const or let that is no function: an
    /// object, array, cast, call or new value, or any value of an exported plain name. A closure
    /// in a call is called by the const. It reports whether the value was taken.
    fn js_const(&mut self, d: Node<'_>, val: Node<'_>, exported: bool, src: &[u8]) -> bool {
        let Some(nm) = d.child_by_field_name("name") else {
            return false;
        };
        if !js_const_value(d, val, exported, src) {
            return false;
        }
        let req = js_require_call(val, src);
        if nm.kind() == "object_pattern" && exported {
            for i in 0..nm.named_child_count() {
                let Some(pr) = nm.named_child(i) else {
                    continue;
                };
                let mut name = String::new();
                match pr.kind() {
                    "shorthand_property_identifier_pattern" => {
                        name = node_text(pr, src).into_owned();
                    }
                    "pair_pattern" => {
                        if let Some(k) = pr.child_by_field_name("key") {
                            name = node_text(k, src).into_owned();
                        }
                    }
                    _ => {}
                }
                if !degenerate_name(&name) {
                    let id = self.b.id(&[&name]);
                    self.const_or_require(&id, &name, line(d), req);
                }
            }
            return true;
        }
        let name = node_text(nm, src).into_owned();
        if degenerate_name(&name) {
            return true;
        }
        let id = self.b.id(&[&name]);
        self.const_or_require(&id, &name, line(d), req);
        let mut inner = val;
        while inner.kind() == "as_expression" || inner.kind() == "satisfies_expression" {
            let Some(c) = inner.named_child(0) else {
                return true;
            };
            inner = c;
        }
        if inner.kind() == "call_expression" || inner.kind() == "new_expression" {
            self.js_closures(inner, &id, src);
        }
        true
    }

    /// Go `constNode`: adds a node the file contains, with no Def: a namespace marker is no call
    /// target.
    fn const_node(&mut self, id: &str, name: &str, loc: Loc) {
        self.b.add_node(id, name, loc);
        self.b.contains(id, loc);
    }

    /// Go `constDef`: `const_node` for a const, which a call can bind.
    /// D-198: a `require('pkg')` const is a node but no call target (upstream binds no call to it).
    fn const_or_require(&mut self, id: &str, name: &str, loc: Loc, req: bool) {
        if req {
            self.const_node(id, name, loc);
        } else {
            self.const_def(id, name, loc);
        }
    }

    fn const_def(&mut self, id: &str, name: &str, loc: Loc) {
        self.const_node(id, name, loc);
        // Abstract: a function of the same name wins the call.
        self.b.res.defs.push(Def {
            id: id.into(),
            name: name.into(),
            file: (&self.b.file).into(),
            is_abstract: true,
            value: true,
            ..Def::default()
        });
    }

    /// Go `jsClosures`: registers the outermost closures under `n` as bodies of `id`. They share
    /// `id`, so only a lone closure declares its nested functions (D-370): a sibling's bare call
    /// of that name is not the nested one.
    fn js_closures(&mut self, n: Node<'_>, id: &str, src: &[u8]) {
        let mut closures = Vec::new();
        js_top_closures(n, &mut closures);
        match closures.as_slice() {
            [c] => self.js_calls_and_nested(c.child_by_field_name("body"), id, src),
            _ => {
                for c in closures {
                    self.js_calls(c.child_by_field_name("body"), id);
                }
            }
        }
    }

    /// Go `jsMemberAssign`: captures `exports.x = fn`, `module.exports.x = fn` as a file
    /// function, `Foo.prototype.x = fn` as a method of Foo and `o.x = fn` as a method of o when
    /// the file exports o. Any other receiver names no owner: no node. It reports whether the
    /// statement was one.
    fn js_member_assign(&mut self, n: Node<'_>, src: &[u8]) -> bool {
        let Some(a) = first_named(n) else {
            return false;
        };
        if a.kind() != "assignment_expression" {
            return false;
        }
        let (Some(l), Some(r)) = (
            a.child_by_field_name("left"),
            a.child_by_field_name("right"),
        ) else {
            return false;
        };
        if l.kind() != "member_expression" {
            return false;
        }
        let name = field_text(l, "property", src);
        let Some(o) = l.child_by_field_name("object") else {
            return false;
        };
        if degenerate_name(&name) {
            return false;
        }
        let (kind, owner) = js_receiver(o, src);
        if !js_func_value(r) {
            if kind == "exports" {
                self.js_export_wrapped(&name, r, line(n), src);
            }
            // The walk still reads the value: its classes, functions and methods keep nodes.
            return false;
        }
        let id;
        if kind == "exports" {
            id = self.b.id(&[&name]);
            self.b.def(&id, &name, &format!("{name}()"), line(n));
        } else if kind == "prototype" {
            id = self.b.id(&[&owner, &name]);
            let oid = self.b.id(&[&owner]);
            self.js_proto.push(JsProto {
                id: id.clone(),
                owner,
                name: name.clone(),
                loc: line(n),
                oid,
            });
            self.b.res.defs.push(Def {
                id: (&id).into(),
                name: name.into(),
                file: (&self.b.file).into(),
                is_instance: true,
                ..Def::default()
            });
        } else if kind == "object"
            && let Some(prog) = n.parent()
            && prog.kind() == "program"
            && self.js_exported_obj(prog, &owner, src)
        {
            let oid = self.b.id(&[&owner]);
            self.js_owners.push(JsProto {
                id: oid.clone(),
                owner: owner.clone(),
                loc: line(n),
                ..JsProto::default()
            });
            id = self.b.id(&[&owner, &name]);
            self.js_method_node(&oid, &id, &owner, &name, line(n));
            self.b.res.defs.push(Def {
                id: (&id).into(),
                name: name.into(),
                file: (&self.b.file).into(),
                export: true,
                ..Def::default()
            });
        } else {
            return false;
        }
        self.js_calls_and_nested(r.child_by_field_name("body"), &id, src);
        true
    }

    /// #400: `exports.x = wrap(async () => {})` is a file function `x` that makes the calls of
    /// the closures (upstream `engine.py:7381-7413`). A closure that declares `x` itself (an IIFE
    /// that returns its class) keeps that node, and no other is made.
    fn js_export_wrapped(&mut self, name: &str, value: Node<'_>, loc: Loc, src: &[u8]) {
        let mut inner = value;
        while matches!(inner.kind(), "as_expression" | "satisfies_expression")
            && let Some(c) = inner.named_child(0)
        {
            inner = c;
        }
        if !matches!(inner.kind(), "call_expression" | "new_expression") {
            return;
        }
        let mut closures = Vec::new();
        js_top_closures(inner, &mut closures);
        closures.retain(|c| c.child_by_field_name("body").is_some());
        let declares = |c: &Node<'_>| {
            c.child_by_field_name("body").is_some_and(|b| {
                (0..b.named_child_count())
                    .filter_map(|i| b.named_child(i))
                    .any(|d| field_text(d, "name", src) == name)
            })
        };
        if closures.is_empty() || closures.iter().any(declares) {
            return;
        }
        let id = self.b.id(&[name]);
        self.b.def(&id, name, &format!("{name}()"), loc);
        for c in closures {
            self.js_calls(c.child_by_field_name("body"), &id);
        }
    }

    /// Go `jsProtoOwners`: hangs each prototype member on its owner, or on the file when the
    /// file declares no such owner.
    fn js_proto_owners(&mut self) {
        for p in std::mem::take(&mut self.js_proto) {
            // The namespace's own owner first, then the file's.
            for oid in [p.oid.clone(), make_id(&[&self.b.stem, &p.owner])] {
                if self.b.seen.contains(&oid) {
                    self.js_method_node(&oid, &p.id, &p.owner, &p.name, p.loc);
                    break;
                }
            }
            if self.b.seen.contains(&p.id) {
                continue;
            }
            self.b
                .add_node(&p.id, &format!("{}.{}()", p.owner, p.name), p.loc);
            self.b.contains(&p.id, p.loc);
            // No call target: a bare name never reaches a prototype member.
            self.b.res.defs.retain(|d| d.id != p.id);
        }
    }

    /// Go `jsMethodNode`: adds the method node `id` of the owner node `owner_id`.
    fn js_method_node(&mut self, owner_id: &str, id: &str, owner: &str, name: &str, loc: Loc) {
        if self.b.seen.contains(id) {
            return;
        }
        self.b.add_node(id, &format!("{owner}.{name}()"), loc);
        push_method(&mut self.b, owner_id, id, loc);
    }

    /// Go `jsExportedObj`: reports whether a module-level statement of `prog` exports `name`, as
    /// upstream's `_js_find_exported_objects` reads them.
    fn js_exported_obj(&mut self, prog: Node<'_>, name: &str, src: &[u8]) -> bool {
        if let Some(objs) = &self.js_exp_objs {
            return objs.contains(name);
        }
        let mut objs: HashSet<String> = HashSet::default();
        fn add(objs: &mut HashSet<String>, n: Option<Node<'_>>, src: &[u8]) {
            if let Some(n) = n
                && n.kind() == "identifier"
            {
                objs.insert(node_text(n, src).into_owned());
            }
        }
        fn is_exports(t: &str) -> bool {
            t == "module.exports"
                || t == "exports"
                || t.starts_with("module.exports.")
                || t.starts_with("exports.")
        }
        for i in 0..prog.named_child_count() {
            let Some(st) = prog.named_child(i) else {
                continue;
            };
            match st.kind() {
                "export_statement" => {
                    for j in 0..st.child_count() {
                        let Some(c) = st.child(j) else { continue };
                        match c.kind() {
                            "identifier" => add(&mut objs, Some(c), src),
                            "export_clause" => {
                                for k in 0..c.named_child_count() {
                                    let f = c
                                        .named_child(k)
                                        .and_then(|x| x.child_by_field_name("name"));
                                    add(&mut objs, f, src);
                                }
                            }
                            "lexical_declaration" | "variable_declaration" => {
                                for k in 0..c.named_child_count() {
                                    let f = c
                                        .named_child(k)
                                        .and_then(|x| x.child_by_field_name("name"));
                                    add(&mut objs, f, src);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "lexical_declaration" | "variable_declaration" => {
                    // `var x = module.exports = ...` or `var x = exports`.
                    for k in 0..st.named_child_count() {
                        let Some(d) = st.named_child(k) else { continue };
                        let (Some(nm), Some(v)) = (
                            d.child_by_field_name("name"),
                            d.child_by_field_name("value"),
                        ) else {
                            continue;
                        };
                        if nm.kind() != "identifier" {
                            continue;
                        }
                        let mut cur = Some(v);
                        while let Some(vv) = cur
                            && vv.kind() == "assignment_expression"
                        {
                            if let Some(l) = vv.child_by_field_name("left")
                                && is_exports(&node_text(l, src))
                            {
                                add(&mut objs, Some(nm), src);
                                break;
                            }
                            cur = vv.child_by_field_name("right");
                        }
                        if let Some(vv) = cur {
                            let t = node_text(vv, src);
                            if vv.kind() != "assignment_expression"
                                && (t == "module.exports" || t == "exports")
                            {
                                add(&mut objs, Some(nm), src);
                            }
                        }
                    }
                }
                "expression_statement" => {
                    let Some(a) = first_named(st) else { continue };
                    if a.kind() != "assignment_expression" {
                        continue;
                    }
                    let Some(l) = a.child_by_field_name("left") else {
                        continue;
                    };
                    if !is_exports(&node_text(l, src)) {
                        continue;
                    }
                    let mut v = a.child_by_field_name("right");
                    while let Some(vv) = v
                        && vv.kind() == "assignment_expression"
                    {
                        add(&mut objs, vv.child_by_field_name("left"), src);
                        v = vv.child_by_field_name("right");
                    }
                    if let Some(v) = v
                        && v.kind() == "identifier"
                    {
                        add(&mut objs, Some(v), src);
                    } else if let Some(v) = v
                        && v.kind() == "object"
                    {
                        for k in 0..v.named_child_count() {
                            let Some(pr) = v.named_child(k) else { continue };
                            match pr.kind() {
                                "shorthand_property_identifier" => {
                                    objs.insert(node_text(pr, src).into_owned());
                                }
                                "pair" => add(&mut objs, pr.child_by_field_name("value"), src),
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let found = objs.contains(name);
        self.js_exp_objs = Some(objs);
        found
    }

    /// Go `jsMemberScan`: makes the members a function body assigns in its own statements:
    /// `this.x = fn` a method of `this_id` (`owner` its label, "" for the file: then x() is a
    /// file function), `o.x = fn` a method of o when o is an object literal the body declares, o
    /// itself under `scope`.
    fn js_member_scan(
        &mut self,
        body: Option<Node<'_>>,
        this_id: &str,
        owner: &str,
        scope: &str,
        src: &[u8],
    ) {
        let Some(body) = body else {
            return;
        };
        let mut objs: HashMap<String, Node<'_>> = HashMap::default();
        for i in 0..body.named_child_count() {
            let Some(st) = body.named_child(i) else {
                continue;
            };
            if st.kind() != "lexical_declaration" && st.kind() != "variable_declaration" {
                continue;
            }
            for j in 0..st.named_child_count() {
                let Some(d) = st.named_child(j) else { continue };
                let nm = d.child_by_field_name("name");
                let v = d.child_by_field_name("value");
                if d.kind() == "variable_declarator"
                    && let (Some(nm), Some(v)) = (nm, v)
                    && nm.kind() == "identifier"
                    && v.kind() == "object"
                {
                    objs.insert(node_text(nm, src).into_owned(), d);
                }
            }
        }
        for i in 0..body.named_child_count() {
            let Some(st) = body.named_child(i) else {
                continue;
            };
            let a = first_named(st);
            let Some(a) = a.filter(|a| {
                st.kind() == "expression_statement" && a.kind() == "assignment_expression"
            }) else {
                continue;
            };
            let (Some(l), Some(r)) = (
                a.child_by_field_name("left"),
                a.child_by_field_name("right"),
            ) else {
                continue;
            };
            if l.kind() != "member_expression" || !js_func_value(r) {
                continue;
            }
            let name = field_text(l, "property", src);
            let Some(o) = l.child_by_field_name("object") else {
                continue;
            };
            if degenerate_name(&name) {
                continue;
            }
            let (kind, on) = js_receiver(o, src);
            let id;
            // #621: a new method sees the functions of the scope that assigns it. Only a new
            // node gets a parent, so the parent chain cannot loop.
            let fresh = |b: &Builder, id: &str| !b.seen.contains(id);
            let new;
            if kind == "this" && owner.is_empty() {
                id = make_id(&[this_id, &name]);
                new = fresh(&self.b, &id);
                self.b.add_node(&id, &format!("{name}()"), line(st));
                push_contains(&mut self.b, this_id, &id, line(st));
            } else if kind == "this" {
                id = make_id(&[this_id, &name]);
                new = fresh(&self.b, &id);
                self.js_method_node(this_id, &id, owner, &name, line(st));
            } else if kind == "object"
                && let Some(od) = objs.get(&on).copied()
            {
                let oid = make_id(&[scope, &on]);
                if !self.b.seen.contains(&oid) {
                    self.b.add_node(&oid, &on, line(od));
                    push_contains(&mut self.b, scope, &oid, line(od));
                }
                id = make_id(&[&oid, &name]);
                new = fresh(&self.b, &id);
                self.js_method_node(&oid, &id, &on, &name, line(st));
            } else {
                continue;
            }
            if new {
                self.js_parent.insert(id.clone(), scope.to_string());
            }
            self.js_calls(r.child_by_field_name("body"), &id);
        }
    }

    /// Go `jsLitMethod`: makes a node for a method the walk meets outside a class declaration:
    /// one of an object literal, a class expression or a type literal. Its owner is the
    /// module-level name the value is bound to, else the class expression's name, else the file.
    fn js_lit_method(&mut self, n: Node<'_>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if degenerate_name(&name) {
            return;
        }
        // No Def: a literal's method is no call target of other files.
        let (mut owner, at) = js_lit_owner(n, src);
        let (id, this_id) = if owner.is_empty() {
            let id = self.b.id(&[&name]);
            if !self.b.seen.contains(&id) {
                self.b.add_node(&id, &format!("{name}()"), line(n));
                self.b.contains(&id, line(n));
            }
            (id.clone(), id)
        } else {
            let oid = self.b.id(&[&owner]);
            self.js_owners.push(JsProto {
                id: oid.clone(),
                owner: owner.clone(),
                loc: at,
                ..JsProto::default()
            });
            let id = self.b.id(&[&owner, &name]);
            self.js_method_node(&oid, &id, &owner, &name, line(n));
            (id, oid)
        };
        let body = n.child_by_field_name("body");
        self.js_fn_body(body, &id, src);
        if owner.is_empty() {
            owner = name;
        }
        self.js_member_scan(body, &this_id, &owner, &id, src);
    }

    /// Go `jsFnBody`: registers a function body and the functions declared inside it.
    fn js_fn_body(&mut self, body: Option<Node<'_>>, caller_id: &str, src: &[u8]) {
        self.js_calls(body, caller_id);
        self.js_returned_methods(body, caller_id);
        self.js_nested_funcs(body, caller_id, src);
    }

    /// #621: [`Self::js_fn_body`] without the returned object's methods, which stay a boundary
    /// in a member assignment or a const's closure.
    fn js_calls_and_nested(&mut self, body: Option<Node<'_>>, caller_id: &str, src: &[u8]) {
        self.js_calls(body, caller_id);
        self.js_nested_funcs(body, caller_id, src);
    }

    /// D-262 (#494): in TS the methods of the object a function returns, by its one `return` or as
    /// a concise arrow body, call for the function, as arrows in that object do. A bare name there
    /// needs a binding: see [`TS_RETURNED_RECV`].
    fn js_returned_methods(&mut self, body: Option<Node<'_>>, caller_id: &str) {
        let Some(body) = body.filter(|_| !self.js_plain) else {
            return;
        };
        let mut obj = Some(body);
        if body.kind() == "statement_block" {
            let mut rets = (0..body.named_child_count())
                .filter_map(|i| body.named_child(i))
                .filter(|c| c.kind() == "return_statement");
            obj = rets.next().and_then(first_named);
            if rets.next().is_some() {
                return;
            }
        }
        while let Some(o) = obj.filter(|o| o.kind() == "parenthesized_expression") {
            obj = first_named(o);
        }
        let Some(obj) = obj.filter(|o| o.kind() == "object") else {
            return;
        };
        for i in 0..obj.named_child_count() {
            if let Some(m) = obj
                .named_child(i)
                .filter(|m| m.kind() == "method_definition")
            {
                let n = self.js_bodies.len();
                self.js_calls(m.child_by_field_name("body"), caller_id);
                for b in &mut self.js_bodies[n..] {
                    b.returned = true;
                }
            }
        }
    }

    /// Go `jsNestedFuncs`: makes a node for each function declared inside `n`, under `parent`;
    /// a closure passes through, so its declarations keep the parent. A method of a class or
    /// object met here is no tracked body: its calls drop.
    fn js_nested_funcs(&mut self, n: Option<Node<'_>>, parent: &str, src: &[u8]) {
        let Some(n) = n else {
            return;
        };
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            match c.kind() {
                "function_declaration" | "generator_function_declaration" => {
                    let name = field_text(c, "name", src);
                    if degenerate_name(&name) {
                        continue;
                    }
                    let id = make_id(&[parent, &name]);
                    if !self.b.seen.contains(&id) {
                        self.b.add_node(&id, &format!("{name}()"), line(c));
                        push_contains(&mut self.b, parent, &id, line(c));
                        self.js_scope(parent, &name, &id);
                    }
                    self.js_fn_body(c.child_by_field_name("body"), &id, src);
                }
                "method_definition" => {
                    self.js_calls(c.child_by_field_name("body"), "");
                    self.js_nested_funcs(Some(c), parent, src);
                }
                _ => self.js_nested_funcs(Some(c), parent, src),
            }
        }
    }

    /// Go `jsScope`: records that `id` is the function `name` declared inside `parent`. Such a
    /// function stays out of the global index: only calls from inside `parent` bind to it.
    fn js_scope(&mut self, parent: &str, name: &str, id: &str) {
        self.js_nested
            .insert((parent.to_string(), name.to_string()), id.to_string());
        self.js_parent.insert(id.to_string(), parent.to_string());
    }

    /// Go `jsCalls`: registers a function body; [`extract_js`] records its call sites in the one
    /// walk it makes over the file.
    fn js_calls(&mut self, body: Option<Node<'_>>, caller_id: &str) {
        let Some(body) = body else {
            return;
        };
        // The first owner of a body keeps it: a member scan runs before the walk.
        if !self.js_body_seen.insert(body.start_byte()) {
            return;
        }
        self.js_bodies.push(JsBody {
            start: body.start_byte(),
            end: body.end_byte(),
            caller_id: caller_id.to_string(),
            ns: self.b.js_ns.clone(),
            returned: false,
        });
    }

    /// D-229 (#327): `<MyButton/>` in a body calls the component `MyButton`, a capitalised
    /// identifier tag (upstream `extract.py` call types include `jsx_*`); an intrinsic tag
    /// (`<div>`) and a member tag (`<Nav.Item>`) call nothing.
    fn js_jsx(&mut self, c: Node<'_>, body: &JsBody, src: &[u8]) {
        let Some(tag) = c.child_by_field_name("name") else {
            return;
        };
        let name = node_text(tag, src);
        if tag.kind() != "identifier"
            || body.caller_id.is_empty()
            || !name.starts_with(|ch: char| ch.is_ascii_uppercase() || ch == '_')
        {
            return;
        }
        if body.returned {
            if !self.js_news.shadows(c, &name) {
                self.b
                    .call_recv(&body.caller_id, &name, TS_RETURNED_RECV, line(c));
            }
            return;
        }
        if let Some(recv) = self.js_news.local_recv(c, &name, src) {
            self.b.call_recv(&body.caller_id, &name, &recv, line(c));
            return;
        }
        self.b.call(&body.caller_id, &name, line(c));
    }

    /// Go `jsCall`: records the call site `c`, a call_expression or new_expression, for the
    /// body's caller.
    fn js_call(&mut self, c: Node<'_>, body: &JsBody, src: &[u8], in_method: bool) {
        let caller_id = &body.caller_id;
        let is_new = c.kind() == "new_expression";
        let f = if is_new {
            c.child_by_field_name("constructor")
        } else {
            c.child_by_field_name("function")
        };
        let Some(f) = f else {
            return;
        };
        if caller_id.is_empty() {
            return;
        }
        // A method body is a boundary: its calls are no caller's.
        if in_method {
            return;
        }
        match f.kind() {
            "identifier" => {
                let mut name = node_text(f, src).into_owned();
                // `const { m } = o; m()` also calls the `m` of o's declared type.
                if !is_new && let Some((recv, m)) = self.js_news.method_of(c, &name) {
                    self.b.call_recv(caller_id, m, recv, line(c));
                }
                // `const h = helper; h()` calls helper.
                if !is_new && let Some(a) = self.js_news.alias_of(c, &name) {
                    name = a;
                }
                // In a method of a returned object a local that is no function names nothing.
                let local = body.returned && self.js_news.shadows(c, &name);
                if local && !self.js_news.is_fn(c, &name) {
                    return;
                }
                // new binds in the resolver
                let mut s = caller_id.clone();
                while !s.is_empty() && !is_new {
                    if let Some(id) = self.js_nested.get(&(s.clone(), name.clone())).cloned() {
                        js_nested_call(&mut self.b, &mut self.js_linked, caller_id, &id, line(c));
                        return;
                    }
                    s = self.js_parent.get(&s).cloned().unwrap_or_default();
                }
                if local || is_new && JS_NEW_BUILTINS.contains(name.as_str()) {
                    return;
                }
                // Innermost namespace first; a name in none is a plain global call.
                for k in (1..=body.ns.len()).rev() {
                    let mut parts: Vec<&str> = vec![self.b.stem.as_str(), "ns"];
                    parts.extend(body.ns[..k].iter().map(String::as_str));
                    parts.push(&name);
                    let id = make_id(&parts);
                    if self.b.seen.contains(&id) && !self.js_bare.contains(&id) {
                        // Own-member new X() makes no edge
                        if !is_new
                            || !self.b.res.edges.iter().any(|e| {
                                e.source == id
                                    && e.target == *caller_id
                                    && matches!(e.relation, Relation::CONTAINS | Relation::METHOD)
                            })
                        {
                            js_nested_call(
                                &mut self.b,
                                &mut self.js_linked,
                                caller_id,
                                &id,
                                line(c),
                            );
                        }
                        return;
                    }
                }
                // A function that binds an imported name to a value of its own calls no import.
                if !is_new && self.is_import(&name) && self.js_news.own_value(c, &name, src) {
                    return;
                }
                if is_new {
                    // contains edge already links the pair
                    if *caller_id != self.b.file_id || !self.js_file_owns(&name) {
                        self.b.call_recv(caller_id, &name, JS_NEW_RECV, line(c));
                    }
                    return;
                }
                // The file's contains edge to its own function hides this call upstream.
                if *caller_id == self.b.file_id && self.js_file_owns(&name) {
                    return;
                }
                if body.returned {
                    self.b
                        .call_recv(caller_id, &name, TS_RETURNED_RECV, line(c));
                    return;
                }
                if let Some(recv) = self.js_news.local_recv(c, &name, src) {
                    self.b.call_recv(caller_id, &name, &recv, line(c));
                    return;
                }
                self.b.call(caller_id, &name, line(c));
            }
            "member_expression" => {
                if let Some(p) = f.child_by_field_name("property")
                    && !is_new
                    && !(body.returned && js_this_rooted(f))
                {
                    let mut recv = recv_text(Some(f), Some(p), src);
                    let mut hidden = self.js_hides_class(c, f, &recv, &node_text(p, src));
                    // `s.get()` with `const s = new Store()`: the receiver is the class.
                    if f.child_by_field_name("object")
                        .is_some_and(|o| o.kind() == "identifier")
                        && let Some(t) = self.js_news.type_of(c, &recv)
                        && (t.starts_with(TS_TYPED_RECV) || !JS_NEW_BUILTINS.contains(t))
                    {
                        // An annotation keeps the typed encoding: the resolver then needs the
                        // type declared or imported by this file.
                        recv = if t.starts_with(TS_TYPED_RECV) {
                            format!("{t}\x00{recv}")
                        } else {
                            hidden = false;
                            t.to_string()
                        };
                    } else if f
                        .child_by_field_name("object")
                        .is_some_and(|o| o.kind() == "identifier")
                        && self.js_news.shadows(c, &recv)
                        && self.is_import(&recv)
                    {
                        // A local of the same name hides the import: `#` keeps
                        // resolve from binding it through the import (the qualifier is the
                        // same, `recv_tail` skips the mark).
                        recv.insert(0, '#');
                    }
                    // #862: only the type of the receiver binds it. A text with no last
                    // identifier (`Repo()`) names nothing in the resolver.
                    if hidden {
                        recv.push_str("()");
                    }
                    // D-373 (#321): `const s = makeSvc(); s.run()`: the resolver reads what
                    // `makeSvc` returns.
                    if let Some(o) = f
                        .child_by_field_name("object")
                        .filter(|o| o.kind() == "identifier")
                        && let Some(g) = self.js_news.factory_of(c, &node_text(o, src))
                    {
                        recv = format!("{JS_FACTORY_RECV}{g}\0{recv}");
                    }
                    // #569: `const k = require('./g'); k.go()` in a function binds through
                    // the module, as a module-level `require` does.
                    if let Some(o) = f
                        .child_by_field_name("object")
                        .filter(|o| o.kind() == "identifier")
                        && let Some(spec) = self.js_news.require_of(c, &node_text(o, src))
                    {
                        // `recv` keeps its `#`, so a default import of the name stays hidden.
                        recv = format!("{JS_REQUIRE_RECV}{spec}\0{recv}");
                    }
                    // #863: `new C().m()` and `new ns.C().m()`.
                    if let Some(t) = f
                        .child_by_field_name("object")
                        .and_then(|o| self.js_made_class(unparen(o), src))
                    {
                        recv = format!("{TS_TYPED_RECV}{t}\0{recv}");
                    }
                    // `this.field.m()` (also `this.field!.m()`): the resolver binds to the
                    // declared type's `m`.
                    let mut o = f.child_by_field_name("object");
                    if let Some(x) = o.filter(|x| x.kind() == "non_null_expression") {
                        o = x.named_child(0);
                    }
                    let field = o.and_then(|o| match o.kind() {
                        "member_expression" => o
                            .child_by_field_name("object")
                            .filter(|t| t.kind() == "this")
                            .and_then(|_| o.child_by_field_name("property"))
                            .map(|p| node_text(p, src).into_owned()),
                        // #430: `const { repo } = this; repo.save()` is `this.repo.save()`.
                        "identifier" if !body.returned => self
                            .js_news
                            .field_of(c, &node_text(o, src))
                            .map(str::to_string),
                        _ => None,
                    });
                    if let Some(f) = field
                        && !(self.js_news.function_within(c, body.start)
                            && js_this_rebound(c, body.start, src))
                        && let Some((cls, st)) = self.ts_class_of.get(caller_id)
                    {
                        match self
                            .ts_fields
                            .get(cls)
                            .and_then(|fs| (if *st { &fs.stat } else { &fs.inst }).get(&f))
                        {
                            Some(ty) => recv = format!("{TS_TYPED_RECV}{ty}\x00{recv}"),
                            None => {
                                let k = if *st { 's' } else { 'i' };
                                recv = format!("{TS_BASE_RECV}{k}{f}\x00{recv}");
                            }
                        }
                    }
                    self.b
                        .call_recv(caller_id, &node_text(p, src), &recv, line(c));
                }
            }
            _ => {}
        }
    }

    /// #862: whether the capitalised name that ends the receiver of `recv.method()`, the callee
    /// `f` of `c`, is no class of that name: a field (`this.Host`), or a parameter, a local or a
    /// module-level value (upstream `_js_type_receiver_shadowed`). A module-level value still
    /// names the members this file gives it (`Api.get = function () {}`).
    fn js_hides_class(&self, c: Node<'_>, f: Node<'_>, recv: &str, method: &str) -> bool {
        let name = recv_tail(recv);
        if !is_class_name(name) {
            return false;
        }
        let Some(o) = f.child_by_field_name("object") else {
            return false;
        };
        if o.kind() != "identifier" {
            return js_this_rooted(o);
        }
        match self.js_news.hides(c, name) {
            Some(true) => {
                let id = self.b.plain_id(&[name, method]);
                !(self.b.seen.contains(&id) && self.b.res.defs.iter().any(|d| d.id == id))
            }
            hidden => hidden.is_some(),
        }
    }

    /// The class `C` or `ns.C` that `n`, a `new C()`, makes, when no function or block around it
    /// binds the name.
    fn js_made_class(&self, n: Node<'_>, src: &[u8]) -> Option<String> {
        let c = n
            .child_by_field_name("constructor")
            .filter(|_| n.kind() == "new_expression")?;
        let root = match c.kind() {
            "identifier" => c,
            "member_expression" => c
                .child_by_field_name("object")
                .filter(|o| o.kind() == "identifier")?,
            _ => return None,
        };
        let name = node_text(root, src);
        if self.js_news.shadows(n, &name) {
            return None;
        }
        if root != c {
            return Some(format!("{name}.{}", field_text(c, "property", src)));
        }
        (!JS_NEW_BUILTINS.contains(name.as_ref())).then(|| name.into_owned())
    }

    /// Whether `name` is the local name of an import of this file.
    fn is_import(&self, name: &str) -> bool {
        self.b.res.imps.iter().any(|im| {
            !im.export
                // The local name is a suffix of `n`, so this drops most before the search.
                && (im.names.iter()).any(|n| {
                    n.ends_with(name)
                        && n.split_once(" as ").map_or(n.as_str(), |(_, l)| l) == name
                })
        })
    }

    /// Go `jsFileOwns`: reports whether the file contains a definition called `name`.
    fn js_file_owns(&mut self, name: &str) -> bool {
        if self.js_owned.is_none() {
            let own: HashSet<&str> = self
                .b
                .res
                .edges
                .iter()
                .filter(|e| e.source == self.b.file_id && e.relation == Relation::CONTAINS)
                .map(|e| e.target.as_str())
                .collect();
            let mut owned = HashSet::default();
            for ds in [&self.b.res.defs, &self.b.js_ns_defs] {
                for d in ds {
                    if own.contains(d.id.as_str()) {
                        owned.insert(d.name.to_string());
                    }
                }
            }
            self.js_owned = Some(owned);
        }
        self.js_owned.as_ref().is_some_and(|o| o.contains(name))
    }
}

/// The class a type annotation names, as upstream's `_ts_receiver_type_table` reads it: `T`,
/// `T<A>`, or `T | null | undefined`. None for a primitive, a builtin (`Response`, `Map`, ...),
/// an array, a qualified name or a union of several types.
fn ts_type_name(n: Node<'_>, src: &[u8]) -> Option<String> {
    match n.kind() {
        "type_annotation" => ts_type_name(n.named_child(0)?, src),
        "type_identifier" => {
            let t = node_text(n, src).into_owned();
            (!JS_PRIMITIVE.contains(t.as_str()) && !JS_NEW_BUILTINS.contains(t.as_str()))
                .then_some(t)
        }
        "generic_type" => ts_type_name(n.child_by_field_name("name")?, src),
        "union_type" => {
            let mut found = None;
            for i in 0..n.named_child_count() {
                let m = n.named_child(i)?;
                if matches!(node_text(m, src).as_ref(), "null" | "undefined") {
                    continue;
                }
                if found.is_some() {
                    return None;
                }
                found = Some(ts_type_name(m, src)?);
            }
            found
        }
        _ => None,
    }
}

/// Whether `this` inside `n` is no longer that of the enclosing method.
fn js_rebinds_this(n: Node<'_>) -> bool {
    matches!(
        n.kind(),
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "function"
            | "generator_function"
            | "method_definition"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class"
    )
}

/// Whether the JavaScript grammar lost its place at the `field_definition` that is child `i` of
/// the class body, so its `property` may be a Flow type or a statement keyword (#320).
fn js_field_garbled(body: Node<'_>, i: u32, src: &[u8]) -> bool {
    let Some(m) = body.child(i) else {
        return false;
    };
    let code = |j: u32| body.child(j).filter(|c| c.kind() != "comment");
    let prev = (0..i).rev().find_map(code);
    let mut after = (i + 1..body.child_count()).filter_map(code);
    let (next, second) = (after.next(), after.next());
    // A missing `;` shows a split line only when the members on both sides of it share a row.
    let one_row = |a: Node<'_>, b: Node<'_>| a.end_position().row == b.start_position().row;
    // An ERROR that is a type annotation after the name leaves the name right.
    let annotation = |e: Node<'_>| node_text(e, src).starts_with([':', '?', '!']);
    let property = m.child_by_field_name("property");
    let name = property.map(|p| p.start_byte());
    // A bare `return;` spilled from a method body is valid as a field: take it for the spill.
    if m.child_by_field_name("value").is_none()
        && property.is_some_and(|p| node_text(p, src) == "return")
    {
        return true;
    }
    (0..m.child_count())
        .filter_map(|j| m.child(j))
        .any(|e| e.kind() == "ERROR" && (Some(e.start_byte()) < name || !annotation(e)))
        || prev.is_some_and(|p| {
            p.is_missing() && one_row(p, m)
                || p.kind() == "ERROR"
                    && (p.end_position().row == m.start_position().row
                        || node_text(p, src)
                            .ends_with([':', '?', '|', '&', '<', ',', '=', '.', '(', '{']))
        })
        || next.is_some_and(|n| {
            n.is_missing() && second.is_some_and(|s| one_row(m, s))
                || n.kind() == "ERROR"
                    && n.start_position().row == m.end_position().row
                    && !annotation(n)
        })
}

/// The `x` of each `this.x = v` in the constructor of a JavaScript class body (#320). A name the
/// class has as a method or accessor, or gives a function value anywhere, is left out.
fn js_ctor_fields<'t>(body: Node<'t>, src: &[u8]) -> Vec<Node<'t>> {
    let mut found: Vec<Node<'t>> = Vec::new();
    let mut funcs: HashSet<String> = HashSet::default();
    for i in 0..body.named_child_count() {
        let Some(m) = body.named_child(i) else {
            continue;
        };
        if m.kind() == "field_definition"
            && m.child_by_field_name("value").is_some_and(js_func_value)
        {
            funcs.insert(unquote(&field_text(m, "property", src)));
        }
        if m.kind() != "method_definition" {
            continue;
        }
        let mname = field_text(m, "name", src);
        let ctor = mname == "constructor";
        funcs.insert(unquote(&mname));
        walk(m.child_by_field_name("body"), |c| {
            if js_rebinds_this(c) {
                return false;
            }
            if c.kind() == "assignment_expression"
                && let Some(l) = c.child_by_field_name("left")
                && l.kind() == "member_expression"
                && l.child_by_field_name("object")
                    .is_some_and(|o| o.kind() == "this")
                && let Some(p) = l.child_by_field_name("property")
            {
                if c.child_by_field_name("right").is_some_and(js_func_value) {
                    funcs.insert(node_text(p, src).into_owned());
                } else if ctor {
                    found.push(p);
                }
            }
            true
        });
    }
    found.retain(|p| !funcs.contains(node_text(*p, src).as_ref()));
    found
}

/// Field types of one class body, in upstream's tiers: declared (type, else `= new T()`), then
/// constructor parameter properties, then `this.x = new T()` in the constructor, then in other
/// methods (a `get`/`set` accessor types its name as a declaration; `this.x = p` takes the type
/// of a typed parameter `p`). A field takes the type of the first tier that has one; assignments
/// of different types in that tier give it none. Static fields are kept apart.
fn ts_class_fields(body: Node<'_>, src: &[u8]) -> TsFields {
    let new_type = |v: Node<'_>| {
        let c = v.child_by_field_name("constructor")?;
        (v.kind() == "new_expression" && c.kind() == "identifier")
            .then(|| node_text(c, src).into_owned())
            .filter(|t| !JS_NEW_BUILTINS.contains(t.as_str()))
    };
    let is_static = |m: Node<'_>| child_by_kind(m, "static").is_some();
    // (tier, static, field, type)
    let mut found: Vec<(u8, bool, String, String)> = Vec::new();
    for i in 0..body.named_child_count() {
        let Some(m) = body.named_child(i) else {
            continue;
        };
        match m.kind() {
            "public_field_definition" | "field_definition" => {
                let mut name = field_text(m, "name", src);
                if name.is_empty() {
                    name = field_text(m, "property", src);
                }
                let ty = m
                    .child_by_field_name("type")
                    .and_then(|t| ts_type_name(t, src))
                    .or_else(|| m.child_by_field_name("value").and_then(new_type));
                if let Some(ty) = ty {
                    found.push((0, is_static(m), name, ty));
                }
            }
            "method_definition" => {
                let mname = field_text(m, "name", src);
                let ctor = mname == "constructor";
                let (tier, st) = (if ctor { 2 } else { 3 }, is_static(m));
                // Typed parameters: a property in a constructor, and what `this.x = p` assigns.
                let mut typed: HashMap<String, String> = HashMap::default();
                let mut first_ty = None;
                if let Some(ps) = m.child_by_field_name("parameters") {
                    for j in 0..ps.named_child_count() {
                        let Some(p) = ps.named_child(j) else { continue };
                        if p.kind() != "required_parameter" && p.kind() != "optional_parameter" {
                            continue;
                        }
                        let ty = p
                            .child_by_field_name("type")
                            .and_then(|t| ts_type_name(t, src));
                        if first_ty.is_none() {
                            first_ty = Some(ty.clone());
                        }
                        let Some(ty) = ty else { continue };
                        if ctor
                            && (child_by_kind(p, "accessibility_modifier").is_some()
                                || child_by_kind(p, "readonly").is_some())
                        {
                            found.push((1, false, field_text(p, "pattern", src), ty.clone()));
                        }
                        if p.child_by_field_name("pattern")
                            .is_some_and(|x| x.kind() == "identifier")
                        {
                            typed.insert(field_text(p, "pattern", src), ty);
                        }
                    }
                }
                // `get f(): T` and `set f(v: T)` type `this.f` as a declared field does.
                let acc = if child_by_kind(m, "get").is_some() {
                    m.child_by_field_name("return_type")
                        .and_then(|t| ts_type_name(t, src))
                } else if child_by_kind(m, "set").is_some() {
                    first_ty.flatten()
                } else {
                    None
                };
                if let Some(ty) = acc {
                    found.push((0, st, mname, ty));
                }
                // `this` is the class's only outside nested functions, methods and classes.
                walk(m.child_by_field_name("body"), |c| {
                    if js_rebinds_this(c) {
                        return false;
                    }
                    if c.kind() == "assignment_expression"
                        && let Some(l) = c.child_by_field_name("left")
                        && l.kind() == "member_expression"
                        && l.child_by_field_name("object")
                            .is_some_and(|o| o.kind() == "this")
                        && let Some(r) = c.child_by_field_name("right")
                        && let Some(ty) = (if r.kind() == "identifier" {
                            typed.get(node_text(r, src).as_ref()).cloned()
                        } else {
                            new_type(r)
                        })
                    {
                        found.push((tier, st, field_text(l, "property", src), ty));
                    }
                    true
                });
            }
            _ => {}
        }
    }
    let mut out = TsFields::default();
    for (_, st, name, _) in &found {
        let tier = found
            .iter()
            .filter(|f| f.1 == *st && f.2 == *name)
            .map(|f| f.0)
            .min();
        let mut tys = found
            .iter()
            .filter(|f| f.1 == *st && f.2 == *name && Some(f.0) == tier)
            .map(|f| &f.3);
        let first = tys.next();
        if let Some(t) = first
            && !name.is_empty()
            && tys.all(|x| x == t)
        {
            (if *st { &mut out.stat } else { &mut out.inst }).insert(name.clone(), t.clone());
        }
    }
    out
}

/// Whether the member chain `n` (`this.a!.b().c`) starts at `this` or `super`.
fn js_this_rooted(mut n: Node<'_>) -> bool {
    while let Some(o) = match n.kind() {
        "member_expression" | "subscript_expression" => n.child_by_field_name("object"),
        "call_expression" => n.child_by_field_name("function"),
        "non_null_expression" | "parenthesized_expression" | "as_expression" => n.named_child(0),
        _ => None,
    } {
        n = o;
    }
    matches!(n.kind(), "this" | "super")
}

/// Reports whether `n`, inside a body starting at `body_start`, sits in a function whose `this`
/// is no longer the class's, as upstream's own-node rule: a function expression bound to a
/// variable or used as an object-literal property value, or any function whose first
/// parameter is `this: T`.
fn js_this_rebound(n: Node<'_>, body_start: u32, src: &[u8]) -> bool {
    let mut p = n.parent();
    while let Some(a) = p {
        if a.start_byte() <= body_start {
            return false;
        }
        if matches!(
            a.kind(),
            "function_expression" | "function" | "function_declaration" | "generator_function"
        ) {
            let this_param = a
                .child_by_field_name("parameters")
                .and_then(|ps| ps.named_child(0))
                .is_some_and(|first| {
                    let t = node_text(first, src);
                    t.strip_prefix("this").is_some_and(|r| {
                        !r.starts_with(|c: char| {
                            c == '_' || gostd::unicode::is_letter(c) || gostd::unicode::is_number(c)
                        })
                    })
                });
            let own_node = a
                .parent()
                .is_some_and(|q| q.kind() == "variable_declarator" || q.kind() == "pair");
            if this_param || own_node {
                return true;
            }
        }
        p = a.parent();
    }
    false
}

/// Go `jsInSignature`: reports whether `n` lies in the params or type of a nested callable,
/// which upstream's closure walk skips.
fn js_in_signature(n: Node<'_>, body: &JsBody) -> bool {
    let (mut c, mut p) = (n, Some(n));
    while let Some(pp) = p {
        if pp.start_byte() == body.start && pp.end_byte() == body.end {
            break;
        }
        match pp.kind() {
            "method_definition" => return true,
            "function_declaration" | "generator_function_declaration" => {
                match pp.child_by_field_name("body") {
                    Some(bd)
                        if bd.start_byte() == c.start_byte() && bd.end_byte() == c.end_byte() => {}
                    _ => return true,
                }
            }
            _ => {}
        }
        (c, p) = (pp, pp.parent());
    }
    false
}

/// A property signature with an explicit function type, through parentheses: `read: () => T`.
fn js_fn_property(m: Node<'_>) -> bool {
    if m.kind() != "property_signature" {
        return false;
    }
    let mut t = m.child_by_field_name("type");
    while let Some(x) = t
        && matches!(x.kind(), "type_annotation" | "parenthesized_type")
    {
        let mut kids = (0..x.named_child_count())
            .filter_map(|i| x.named_child(i))
            .filter(|c| c.kind() != "comment");
        t = kids.next().filter(|_| kids.next().is_none());
    }
    t.is_some_and(|x| x.kind() == "function_type")
}

/// The object type of an alias value: `{..}` itself or the one literal argument of an
/// unqualified `Readonly<{..}>` that no declaration in scope shadows.
fn js_alias_literal<'t>(v: Node<'t>, src: &[u8]) -> Option<Node<'t>> {
    if v.kind() == "object_type" {
        return Some(v);
    }
    let name = v.child_by_field_name("name")?;
    let args = v.child_by_field_name("type_arguments")?;
    if v.kind() != "generic_type"
        || name.kind() != "type_identifier"
        || node_text(name, src) != "Readonly"
    {
        return None;
    }
    let mut kids = (0..args.named_child_count())
        .filter_map(|i| args.named_child(i))
        .filter(|c| c.kind() != "comment");
    let lit = kids.next().filter(|c| c.kind() == "object_type")?;
    if kids.next().is_some() || js_type_shadowed(v, "Readonly", src) {
        return None;
    }
    Some(lit)
}

/// Whether a type named `name` is bound at `n` by an enclosing generic's type parameter, or by
/// a type, class, enum or import declared in an enclosing block, namespace or the program.
/// ponytail: a namespace reopened in another block or `A.B` form is not merged; add when seen.
fn js_type_shadowed(n: Node<'_>, name: &str, src: &[u8]) -> bool {
    let mut p = n.parent();
    while let Some(a) = p {
        if js_binds_type_param(a, name, src) {
            return true;
        }
        if matches!(a.kind(), "program" | "statement_block") {
            for i in 0..a.named_child_count() {
                let Some(mut d) = a.named_child(i) else {
                    continue;
                };
                if d.kind() == "export_statement" {
                    let Some(x) = d.child_by_field_name("declaration") else {
                        continue;
                    };
                    d = x;
                }
                let bound = match d.kind() {
                    "type_alias_declaration"
                    | "interface_declaration"
                    | "class_declaration"
                    | "abstract_class_declaration"
                    | "enum_declaration" => field_text(d, "name", src) == name,
                    "import_statement" => js_import_binds(d, name, src),
                    _ => false,
                };
                if bound {
                    return true;
                }
            }
        }
        p = a.parent();
    }
    false
}

/// Whether the declaration `a` is generic over a type parameter called `name`.
fn js_binds_type_param(a: Node<'_>, name: &str, src: &[u8]) -> bool {
    a.child_by_field_name("type_parameters").is_some_and(|tp| {
        (0..tp.named_child_count())
            .filter_map(|i| tp.named_child(i))
            .any(|t| t.kind() == "type_parameter" && field_text(t, "name", src) == name)
    })
}

/// Whether an enclosing generic declaration of `n` binds `name` as a type parameter, so the
/// name is no reference to a type of that name (`class Box<Item> { item: Item }`).
fn js_type_param_in_scope(n: Node<'_>, name: &str, src: &[u8]) -> bool {
    std::iter::successors(n.parent(), |a| a.parent()).any(|a| js_binds_type_param(a, name, src))
}

/// Whether the import statement `d` binds the local name `name`.
fn js_import_binds(d: Node<'_>, name: &str, src: &[u8]) -> bool {
    let mut hit = false;
    walk(Some(d), |c| {
        match c.kind() {
            "import_specifier" => {
                let local = c
                    .child_by_field_name("alias")
                    .or_else(|| c.child_by_field_name("name"));
                hit |= local.is_some_and(|l| node_text(l, src) == name);
            }
            "import_clause" | "namespace_import" => {
                hit |= (0..c.named_child_count())
                    .filter_map(|i| c.named_child(i))
                    .any(|x| x.kind() == "identifier" && node_text(x, src) == name);
            }
            _ => {}
        }
        !hit
    });
    hit
}

/// Whether `n` sits in a type annotation, alias, query, interface, constraint or default type
/// below the nearest statement block or program (upstream's list; `type_arguments` is not one).
fn js_in_type_position(n: Node<'_>) -> bool {
    let mut p = n.parent();
    while let Some(a) = p {
        match a.kind() {
            "statement_block" | "program" => return false,
            "type_annotation"
            | "type_alias_declaration"
            | "type_query"
            | "interface_declaration"
            | "constraint"
            | "default_type" => return true,
            _ => {}
        }
        p = a.parent();
    }
    false
}

/// Go `jsImportSpec`: the first literal argument of an import(), "" if computed.
fn js_import_spec(args: Node<'_>, src: &[u8]) -> String {
    for i in 0..args.named_child_count() {
        let Some(a) = args.named_child(i) else {
            continue;
        };
        match a.kind() {
            "string" => return node_text(a, src).trim_matches(['\'', '"', ' ']).to_string(),
            "template_string" => {
                for j in 0..a.named_child_count() {
                    if a.named_child(j)
                        .is_some_and(|c| c.kind() == "template_substitution")
                    {
                        return String::new();
                    }
                }
                return node_text(a, src).trim_matches('`').to_string();
            }
            _ => {}
        }
    }
    String::new()
}

/// Go `jsTypeOnlyImport`: whether an import or re-export statement is a whole-statement
/// `import type { T } from "m"`. The `type` keyword is a direct child only in that form; for a
/// mixed `import { type A, B }` tree-sitter nests it inside the specifier, so a direct-child
/// check keeps mixed imports as value imports.
fn js_type_only_import(n: Node<'_>) -> bool {
    (0..n.child_count()).any(|i| n.child(i).is_some_and(|c| c.kind() == "type"))
}

/// Go `jsHasDefault`.
fn js_has_default(n: Node<'_>) -> bool {
    child_by_kind(n, "default").is_some()
}

/// The `spec1` closure of Go `jsImp`: the entry one specifier `sp` adds to `names`.
fn js_imp_spec(sp: Node<'_>, src: &[u8], names: &mut Vec<String>) {
    let Some(name) = sp.child_by_field_name("name") else {
        return;
    };
    if name.kind() == "string" {
        return;
    }
    let mut e = node_text(name, src).into_owned();
    let a = field_text(sp, "alias", src);
    if !a.is_empty() && a != e {
        e.push_str(" as ");
        e.push_str(&a);
    }
    names.push(e);
}

/// Go `jsFuncValue`: whether `n` is a function value.
fn js_func_value(n: Node<'_>) -> bool {
    matches!(
        n.kind(),
        "arrow_function" | "function_expression" | "function" | "generator_function"
    )
}

/// Go `jsConstValue`: whether jsConst takes the declarator `d`.
/// graphify-rs-0gc.3: `const X = require('./m')` binds an import, it is no const node. D-198:
/// upstream (`engine.py:7523`, `_js_require_resolves_locally`) suppresses it only when the
/// specifier resolves to a file; `require('pkg')` of an external package keeps its const node.
fn js_const_value(d: Node<'_>, val: Node<'_>, exported: bool, src: &[u8]) -> bool {
    if js_require_call(val, src)
        && val
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0))
            .is_some_and(|a| {
                node_text(a, src)
                    .trim_matches(['\'', '"', '`', ' '])
                    .starts_with('.')
            })
    {
        return false;
    }
    if matches!(
        val.kind(),
        "object"
            | "array"
            | "as_expression"
            | "satisfies_expression"
            | "call_expression"
            | "new_expression"
    ) {
        return d.child_by_field_name("name").is_some();
    }
    exported
        && d.child_by_field_name("name")
            .is_some_and(|nm| nm.kind() == "identifier")
}

/// Whether `v` is `require('lit')`, the call `js_call_import` records as an import.
fn js_require_call(v: Node<'_>, src: &[u8]) -> bool {
    v.kind() == "call_expression"
        && v.child_by_field_name("function")
            .is_some_and(|f| f.kind() == "identifier" && node_text(f, src) == "require")
        && v.child_by_field_name("arguments").is_some_and(|a| {
            a.named_child_count() == 1 && a.named_child(0).is_some_and(|x| x.kind() == "string")
        })
}

/// Whether `v` is `require('lit')` or a member of one: the declarator binds an import.
fn js_requires(mut v: Node<'_>, src: &[u8]) -> bool {
    while v.kind() == "member_expression"
        && let Some(o) = v.child_by_field_name("object")
    {
        v = o;
    }
    js_require_call(v, src)
}

/// The node that holds the methods of the value `v`: an object or a class expression's body.
fn js_members(v: Node<'_>) -> Option<Node<'_>> {
    match v.kind() {
        "object" => Some(v),
        "class" => v.child_by_field_name("body"),
        _ => None,
    }
}

/// The name of the class field `m`, as [`Js::js_field_nodes`] reads it.
fn js_field_name(m: Node<'_>, src: &[u8]) -> Option<String> {
    let n = m
        .child_by_field_name("name")
        .or_else(|| m.child_by_field_name("property"))?;
    let name = match n.kind() {
        "property_identifier" | "private_property_identifier" | "identifier" => {
            node_text(n, src).into_owned()
        }
        "string" => unquote(&node_text(n, src)),
        _ => return None,
    };
    (!degenerate_name(&name)).then_some(name)
}

/// The type literal that annotates `n` (`x: { m(): void }`).
fn js_type_literal(n: Node<'_>) -> Option<Node<'_>> {
    first_named(n.child_by_field_name("type")?).filter(|t| t.kind() == "object_type")
}

/// Go `jsReceiver`: classifies the object of a member assignment: "this", "exports" (also
/// module.exports), "prototype" with the owner of Foo.prototype, "object" with an identifier's
/// name, or "" for any other.
fn js_receiver(o: Node<'_>, src: &[u8]) -> (&'static str, String) {
    match o.kind() {
        "this" => ("this", String::new()),
        "identifier" => {
            let t = node_text(o, src);
            if t != "exports" {
                ("object", t.into_owned())
            } else {
                ("exports", String::new())
            }
        }
        "member_expression" => {
            let io = o.child_by_field_name("object");
            let p = field_text(o, "property", src);
            let Some(io) = io.filter(|x| x.kind() == "identifier") else {
                return ("", String::new());
            };
            let t = node_text(io, src);
            if t == "module" && p == "exports" {
                ("exports", String::new())
            } else if p == "prototype" {
                ("prototype", t.into_owned())
            } else {
                ("", String::new())
            }
        }
        _ => ("", String::new()),
    }
}

/// Go `jsTopClosures`: collects the outermost closures under `n`.
fn js_top_closures<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if js_func_value(c) {
            out.push(c);
        } else {
            js_top_closures(c, out);
        }
    }
}

/// Go `jsLitOwner`: names the owner of the method `n` and the line of its binding. Only a
/// module-level binding owns: a local one is not seen from outside.
fn js_lit_owner(n: Node<'_>, src: &[u8]) -> (String, Loc) {
    let Some(mut cur) = n.parent() else {
        return (String::new(), Loc::default());
    };
    let mut cls = String::new();
    if cur.kind() == "class_body" {
        let Some(g) = cur.parent() else {
            return (String::new(), Loc::default());
        };
        cur = g;
        cls = field_text(cur, "name", src);
    }
    let mut p = cur.parent();
    while let Some(pp) = p {
        match pp.kind() {
            "pair"
            | "object"
            | "array"
            | "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "ternary_expression"
            | "type_annotation"
            | "object_type" => {
                (cur, p) = (pp, pp.parent());
                continue;
            }
            "variable_declarator" => {
                let mut d = pp.parent();
                if let Some(dd) = d
                    && let Some(g) = dd.parent()
                    && g.kind() == "export_statement"
                {
                    d = Some(g);
                }
                if let Some(nm) = pp.child_by_field_name("name")
                    && nm.kind() == "identifier"
                    && d.and_then(|x| x.parent())
                        .is_some_and(|g| g.kind() == "program")
                {
                    return (node_text(nm, src).into_owned(), line(pp));
                }
            }
            "assignment_expression" => {
                let l = pp.child_by_field_name("left");
                let st = pp.parent();
                if let Some(l) = l
                    && let Some(st) = st
                    && st.kind() == "expression_statement"
                    && st.parent().is_some_and(|g| g.kind() == "program")
                {
                    if l.kind() == "identifier" {
                        return (node_text(l, src).into_owned(), line(pp));
                    }
                    if let Some(o) = l.child_by_field_name("object")
                        && l.kind() == "member_expression"
                    {
                        match js_receiver(o, src) {
                            ("exports", _) => {
                                return (field_text(l, "property", src), line(pp));
                            }
                            ("prototype", on) => return (on, line(pp)),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        break;
    }
    if !degenerate_name(&cls) {
        return (cls, line(cur));
    }
    (String::new(), Loc::default())
}

/// Go `(*builder).jsRationale`: a deterministic post-pass mirroring upstream
/// `_extract_js_rationale`: `// NOTE:`-style comments become "rationale" nodes (rationale_for
/// edge to the file) and ADR/RFC tokens in comments become "doc_ref" nodes (cites edge from the
/// file). No LLM is involved.
pub(crate) fn js_rationale(b: &mut Builder, src: &[u8]) {
    let mut seen_doc_refs = BTreeSet::new();
    for (i, text) in src.split(|&c| c == b'\n').enumerate() {
        let line_num = i as i64 + 1;
        // Every prefix and comment marker starts with / or * after the indent.
        let t = bytes_trim_space(text);
        if !t.is_empty() && (t[0] == b'/' || t[0] == b'*') {
            let stripped = go_text(t);
            for p in JS_RATIONALE_PREFIXES {
                if stripped.starts_with(p) {
                    let file_id = b.file_id.clone();
                    b.add_rationale(
                        stripped.trim_start_matches(['/', '*', ' ']),
                        line_num,
                        &file_id,
                    );
                    break;
                }
            }
            if may_cite_doc(&stripped) && JS_COMMENT_LINE_RE.match_string(&go_text(text)) {
                for m in JS_DOC_REF_RE.find_all_string_submatch(&stripped, -1) {
                    add_doc_ref(b, m[1].unwrap_or(""), line_num, &mut seen_doc_refs);
                }
            }
        }
    }
}

/// Go `mayCiteDoc`: reports whether `s` holds "adr" or "rfc" in any case, as every jsDocRefRe
/// match does.
fn may_cite_doc(s: &str) -> bool {
    let s = s.as_bytes();
    for i in 1..s.len().saturating_sub(1) {
        match s[i] | 0x20 {
            b'd' if s[i - 1] | 0x20 == b'a' && s[i + 1] | 0x20 == b'r' => return true,
            b'f' if s[i - 1] | 0x20 == b'r' && s[i + 1] | 0x20 == b'c' => return true,
            _ => {}
        }
    }
    false
}

/// Go `(*builder).addDocRef`: records a "doc_ref" node for a normalized ADR/RFC reference and a
/// cites edge from the file to it. Labels are normalized (ADR-0011, RFC-793) and deduped per
/// file so repeated citations collapse to one node. Mirrors upstream `_add_doc_ref`.
pub(crate) fn add_doc_ref(
    b: &mut Builder,
    token: &str,
    line_num: i64,
    seen_doc_refs: &mut BTreeSet<String>,
) {
    let Some(m) = JS_DOC_REF_PARSE_RE.find_string_submatch(token) else {
        return;
    };
    let (kind, num) = (to_upper(m[1].unwrap_or("")), m[2].unwrap_or(""));
    let mut label = format!("{kind}-{num}");
    if kind == "ADR" {
        label = format!("{kind}-{}", zfill(num, 4));
    }
    if !seen_doc_refs.insert(label.clone()) {
        return;
    }
    let rid = make_id(&["docref", &label]);
    let loc = model_line(line_num);
    if b.seen.insert(rid.clone()) {
        b.res.nodes.push(ModelNode {
            id: (&rid).into(),
            label: label.into(),
            file_type: "doc_ref".into(),
            source_file: (&b.file).into(),
            source_location: loc.to_string().into(),
            ..ModelNode::default()
        });
    }
    b.res.edges.push(Edge {
        source: (&b.file_id).into(),
        target: rid.into(),
        relation: Relation::CITES,
        confidence: Confidence::EXTRACTED,
        source_file: b.src,
        source_location: loc,
        ..Edge::default()
    });
}

/// Go `zfill`: left-pads `s` with zeros to at least `width` characters (Python `str.zfill` for
/// unsigned numeric strings).
fn zfill(s: &str, width: usize) -> String {
    if s.len() >= width {
        return s.to_string();
    }
    "0".repeat(width - s.len()) + s
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let names = [
        "call_expression",
        "new_expression",
        "method_definition",
        "export_statement",
    ];
    let masks = [
        arborist_grammars::javascript::language(),
        arborist_grammars::typescript::language(),
        arborist_grammars::tsx::language(),
    ]
    .map(|l| {
        let [a, b, c, d] = names.map(|k| l.kind_mask(&[k]));
        [
            a,
            b,
            c,
            d,
            l.kind_mask(&["jsx_opening_element", "jsx_self_closing_element"]),
        ]
    });
    let _ = JS_MASKS.set(masks);
}

/// Go `jsNestedCall` (`javascript.go:1401`): binds a call to a nested function seen from its
/// scope, once per (caller, callee). Go keeps `jsLinked` on the builder; here each language
/// passes its own set. Shared with python.go.
pub(crate) fn js_nested_call(
    b: &mut super::builder::Builder,
    linked: &mut crate::fasthash::HashSet<(String, String)>,
    caller_id: &str,
    id: &str,
    loc: crate::model::Loc,
) {
    if caller_id == id || !linked.insert((caller_id.to_string(), id.to_string())) {
        return;
    }
    b.res.edges.push(crate::model::Edge {
        source: caller_id.into(),
        target: id.into(),
        relation: crate::model::Relation::CALLS,
        confidence: crate::model::Confidence::EXTRACTED,
        source_file: b.src,
        source_location: loc,
        ..crate::model::Edge::default()
    });
}

#[cfg(test)]
#[path = "tests/jsts_parity.rs"]
mod jsts_parity_tests;

#[cfg(test)]
#[path = "tests/javascript.rs"]
mod javascript_tests;

#[cfg(test)]
#[path = "tests/jscalls.rs"]
mod jscalls_tests;

#[cfg(test)]
#[path = "tests/jsts_imports.rs"]
mod jsts_imports_tests;

#[cfg(test)]
#[path = "tests/js_type_only.rs"]
mod js_type_only_tests;

#[cfg(test)]
#[path = "tests/jsts_gaps.rs"]
mod jsts_gaps_tests;
