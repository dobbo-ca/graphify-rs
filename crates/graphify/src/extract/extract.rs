//! Port of `extract.go`: the `Result` types, `File`, `FileFromBytes`, the extension dispatch and
//! `toUTF8`. The cache form of `Result` (`resultjson.go`) is in `resultjson.rs`.
//!
//! `Result` here is Go's `extract.Result`; std's is written `std::result::Result`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use gostd::json::{DecodeState, EncodeState, Error as JsonError, Marshal, Unmarshal, write_field};

use super::builder::Builder;
use super::nulllabel::SegState;
use crate::langfamily::{has_ext, lang_ext};
use crate::model::{Edge, Loc, Node, Text};

/// Go `extract.Def`: a definition a call or reference can bind to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Def {
    pub id: Text,
    pub name: Text,
    pub file: Text,
    pub owner: Text,
    /// Go `Abstract`: a bodiless declaration. Python (D-235): a method under `if TYPE_CHECKING:`.
    pub is_abstract: bool,
    /// Go `Value`: a const, no markdown span names it.
    pub value: bool,
    /// Go `Export`: a member of an exported JS object.
    pub export: bool,
    /// A Rust trait method: `f()` and `module::f()` never call it.
    pub trait_method: bool,
    /// A Rust type declared inside an inline `mod`: a `crate::m::T` path does not name it. Python
    /// (D-235): a class nested in a class, its methods, and a method under a class-body `if`: no
    /// name alone reaches it. Kotlin (D-394): a type nested in a type, and its methods.
    pub nested: bool,
    /// A Rust free function inside inline `mod`s: their names joined by `::` (`b::c`).
    /// A PHP type (#869) or function (#927): its namespace.
    pub mods: Text,
    /// D-200: a SystemVerilog method or task whose label has no `()`; a bare markdown span
    /// still needs evidence to bind it. Or a PHP function, whose node a type can share (#927).
    pub func: bool,
    /// D-373 (#321): the class every `return` of a JS/TS function makes with `new`.
    pub returns: Text,
    /// D-394: a Kotlin `inner class`, which sees the instance of the type around it.
    /// Or a PHP function or type declared under a condition or in a function (#927).
    pub inner: bool,
    /// D-394: a Kotlin `object`, a `fun` of a companion, or a `static` method of Java or Groovy:
    /// reached without an instance. Or a `static` member of a JS or TS class (#862).
    /// Or a Ruby method called on its class or module (#928).
    pub is_static: bool,
    /// #862: an instance member of a JS or TS class. One node can be a static member too.
    pub is_instance: bool,
    /// D-394: a Kotlin extension function that a type declares (`fun Kind.isOp()`).
    pub extension: bool,
    /// #925: a JS/TS definition that its module does not export. #926: a Lua `local function`.
    pub private: bool,
}

impl Def {
    /// D-235, D-394: a nested Python or Kotlin definition is no rival of another language's type
    /// of its name.
    pub(crate) fn no_rival(&self) -> bool {
        self.nested && (has_ext(&self.file, ".py") || is_kotlin(&self.file))
    }
}

/// A Kotlin file.
pub(crate) fn is_kotlin(file: &str) -> bool {
    matches!(lang_ext(file), ".kt" | ".kts")
}

gostd::json_fields!(decode Def, "extract.Def", {
    id => "ID",
    name => "Name",
    file => "File",
    owner => "Owner",
    is_abstract => "Abstract",
    value => "Value",
    export => "Export",
    trait_method => "TraitMethod",
    nested => "Nested",
    mods => "Mods" omitempty,
    func => "Func" omitempty,
    returns => "Returns" omitempty,
    inner => "Inner" omitempty,
    is_static => "Static" omitempty,
    is_instance => "Instance" omitempty,
    extension => "Extension" omitempty,
    private => "Private" omitempty,
});

/// D-152: the mark on the receiver of a call that is a function passed or listed as a value
/// (`Wrap(s.Health)`, `{"a": mod.f}`); the resolver makes an `indirect_call` edge of it.
pub(crate) const INDIRECT_RECV: &str = "\x00ic:";

/// Go `extract.Call`: indexes into `Result::call_text`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub caller_id: u32,
    pub callee: u32,
    pub loc: Loc,
    pub recv: u32,
}

gostd::json_fields!(decode Call, "extract.Call", {
    caller_id => "CallerID",
    callee => "Callee",
    loc => "Loc",
    recv => "Recv",
});

/// Go `callText` (`extract.go:53`): a call with its texts looked up.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CallText {
    pub(crate) caller_id: String,
    pub(crate) callee: String,
    pub(crate) recv: String,
    pub(crate) loc: Loc,
}

/// Go `extract.ImportAlias`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportAlias {
    pub local: String,
    pub imported: String,
    pub module_stem: String,
    pub spec: String,
    pub loc: Loc,
    pub in_func: bool,
    /// Python (D-366): how the module leaves the name: 0, bound to this import, or one of
    /// [`PY_REBOUND`], [`PY_TYPE_ONLY`] and [`PY_FALLBACK`].
    pub lost: u32,
}

/// D-366: a later statement of the module binds the name again.
pub(crate) const PY_REBOUND: u32 = 1;
/// D-366: the import is under `if TYPE_CHECKING:` and never runs.
pub(crate) const PY_TYPE_ONLY: u32 = 2;
/// D-366: an `except` clause imports what the `try` body could not.
pub(crate) const PY_FALLBACK: u32 = 3;

gostd::json_fields!(decode ImportAlias, "extract.ImportAlias", {
    local => "Local",
    imported => "Imported",
    module_stem => "ModuleStem",
    spec => "Spec",
    loc => "Loc",
    in_func => "InFunc" omitempty,
    lost => "Lost" omitempty,
});

/// Go `extract.TypeRef`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TypeRef {
    pub from_id: Text,
    pub name: Text,
    pub relation: Text,
    pub file: Text,
    pub loc: Loc,
    pub stub: bool,
    pub deco: bool,
    /// C# (D-393): the qualifier as written, then `` `n`` for n type arguments. Kotlin (D-394): the
    /// types before the name, read only in a nested type.
    pub qual: Text,
    pub arg: bool,
    /// A C# stub shared by every file under the bare name's id.
    pub bare: bool,
    /// Python (D-235): the name, or the first one of `qual`, is a class nested in the class that
    /// holds `from_id`, or an import of its body binds it.
    pub scoped: bool,
    /// D-424: upstream's `context` of a `references` edge; empty when the position gives none.
    pub context: Text,
}

gostd::json_fields!(decode TypeRef, "extract.TypeRef", {
    from_id => "FromID",
    name => "Name",
    relation => "Relation",
    file => "File",
    loc => "Loc",
    stub => "Stub" omitempty,
    deco => "Deco" omitempty,
    qual => "Qual" omitempty,
    arg => "Arg" omitempty,
    bare => "Bare" omitempty,
    scoped => "Scoped" omitempty,
    context => "Context" omitempty,
});

/// Go `Imp.Dyn` values: a file's dynamic import, a function's deferred import.
pub(crate) const DYN_IMPORT: u8 = 1;
pub(crate) const DYN_DEFERRED: u8 = 2;

/// Go `extract.Imp`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Imp {
    pub file_id: String,
    pub file: String,
    pub spec: String,
    pub loc: Loc,
    pub type_only: bool,
    pub rel: bool,
    pub export: bool,
    /// Go `Dyn`: JS/TS `import(Spec)` ([`DYN_IMPORT`], [`DYN_DEFERRED`]).
    pub dynamic: u8,
    pub names: Vec<String>,
    /// Rust: the names a `use` binds that `names` leaves out, a `self` item of a list and an `as`
    /// alias (D-125). Python: the alias of `import m as x` (D-235).
    pub binds: Vec<String>,
    /// Python: a `from m import ...` statement (upstream `imports_from`, not `imports`). Bash: a
    /// `source` (D-238), which tells it from another language's extensionless script.
    pub from_import: bool,
    /// The module names upstream 0.9.126 mints an edge to for this import (D-181), where `spec`
    /// is not enough to derive them (Rust `use`, C# `using`, Lua `require`). A single empty
    /// name means upstream makes no edge. Empty: derive from `spec`.
    pub up: Vec<String>,
}

/// Go's struct encoding of `Imp` (`Dyn` as a number, omitempty).
impl Marshal for Imp {
    fn marshal_json(&self, e: &mut EncodeState) -> std::result::Result<(), JsonError> {
        let mut first = true;
        write_field(e, &mut first, "FileID", &self.file_id, false)?;
        write_field(e, &mut first, "File", &self.file, false)?;
        write_field(e, &mut first, "Spec", &self.spec, false)?;
        write_field(e, &mut first, "Loc", &self.loc, false)?;
        write_field(e, &mut first, "TypeOnly", &self.type_only, false)?;
        write_field(e, &mut first, "Rel", &self.rel, false)?;
        write_field(e, &mut first, "Export", &self.export, !self.export)?;
        write_field(
            e,
            &mut first,
            "Dyn",
            &u32::from(self.dynamic),
            self.dynamic == 0,
        )?;
        write_field(e, &mut first, "Names", &self.names, false)?;
        write_field(e, &mut first, "Binds", &self.binds, self.binds.is_empty())?;
        write_field(
            e,
            &mut first,
            "FromImport",
            &self.from_import,
            !self.from_import,
        )?;
        write_field(e, &mut first, "Up", &self.up, self.up.is_empty())?;
        e.write_raw(b"}");
        Ok(())
    }
}

/// Go's struct decoding of `Imp`; `Dyn` goes through a `uint32` (gostd has no `uint8`).
impl Unmarshal for Imp {
    const GO_TYPE: &'static str = "extract.Imp";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> std::result::Result<(), JsonError> {
        const KEYS: [&str; 12] = [
            "FileID",
            "File",
            "Spec",
            "Loc",
            "TypeOnly",
            "Rel",
            "Export",
            "Dyn",
            "Names",
            "Binds",
            "FromImport",
            "Up",
        ];
        d.read_struct(&KEYS, |d, key| match key {
            "FileID" => d.value(&mut self.file_id),
            "File" => d.value(&mut self.file),
            "Spec" => d.value(&mut self.spec),
            "Loc" => d.value(&mut self.loc),
            "TypeOnly" => d.value(&mut self.type_only),
            "Rel" => d.value(&mut self.rel),
            "Export" => d.value(&mut self.export),
            "Dyn" => {
                let mut v = u32::from(self.dynamic);
                d.value(&mut v)?;
                self.dynamic = v as u8;
                Ok(())
            }
            "Binds" => d.value(&mut self.binds),
            "FromImport" => d.value(&mut self.from_import),
            "Up" => d.value(&mut self.up),
            _ => d.value(&mut self.names),
        })
    }
}

/// Go `extract.ModRef`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModRef {
    pub from_id: String,
    pub source: String,
    pub file: String,
    pub loc: Loc,
    /// `source` is a plain quoted literal: the only kind that makes an edge (D-244).
    pub plain: bool,
}

gostd::json_fields!(decode ModRef, "extract.ModRef", {
    from_id => "FromID",
    source => "Source",
    file => "File",
    loc => "Loc",
    plain => "Plain" omitempty,
});

/// Go `labelInputs` (`nulllabel.go:25`). Its fields are unexported in Go, so Go caches `{}`; they
/// are written here so that `update` composes what `build` does (#542).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelInputs {
    pub(crate) scalars: BTreeMap<String, SegVal>,
    pub(crate) attrs: Vec<String>,
    pub(crate) attr_state: SegState,
    pub(crate) delimiter: String,
    pub(crate) label_order: Vec<String>,
    pub(crate) value_case: String,
    pub(crate) has_context: bool,
    pub(crate) unresolved: bool,
    pub(crate) var_refs: BTreeMap<String, String>,
    pub(crate) context_ref: String,
}

/// Go `segVal` (`nulllabel.go:19`), cached as [`LabelInputs`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegVal {
    pub(crate) val: String,
    pub(crate) state: SegState,
}

gostd::json_fields!(decode LabelInputs, "extract.labelInputs", {
    scalars => "scalars",
    attrs => "attrs",
    attr_state => "attrState",
    delimiter => "delimiter",
    label_order => "labelOrder",
    value_case => "valueCase",
    has_context => "hasContext",
    unresolved => "unresolved",
    var_refs => "varRefs",
    context_ref => "contextRef",
});

gostd::json_fields!(decode SegVal, "extract.segVal", {
    val => "val",
    state => "state",
});

impl Marshal for SegState {
    fn marshal_json(&self, e: &mut EncodeState) -> std::result::Result<(), JsonError> {
        (*self as i64).marshal_json(e)
    }
}

impl Unmarshal for SegState {
    const GO_TYPE: &'static str = "extract.segState";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> std::result::Result<(), JsonError> {
        let mut n = *self as i64;
        n.unmarshal_json(d)?;
        *self = match n {
            1 => Self::Known,
            2 => Self::Empty,
            _ => Self::Unknown,
        };
        Ok(())
    }
}

/// Go `extract.NullLabelRef`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NullLabelRef {
    pub node_id: String,
    pub scope: String,
    pub inputs: LabelInputs,
}

gostd::json_fields!(decode NullLabelRef, "extract.NullLabelRef", {
    node_id => "NodeID",
    scope => "Scope",
    inputs => "Inputs",
});

/// Go `extract.ModInvoke`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModInvoke {
    pub node_id: String,
    pub dir: String,
    pub args: BTreeMap<String, SegVal>,
    pub arg_var_refs: BTreeMap<String, String>,
}

gostd::json_fields!(decode ModInvoke, "extract.ModInvoke", {
    node_id => "NodeID",
    dir => "Dir",
    args => "Args",
    arg_var_refs => "ArgVarRefs",
});

/// Go `extract.MDRef` (`markdown.go`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MdRef {
    pub from_id: String,
    pub target: String,
    pub file: String,
    pub loc: Loc,
    /// D-158: the reference is a `[[wikilink]]`, which also resolves anywhere in the vault.
    pub wiki: bool,
    /// #567: the use of a reference definition: evidence for its section, and an edge only to a
    /// file that is no document (#934).
    pub cite_only: bool,
    /// A reference definition line: an edge to a document, no evidence.
    pub definition: bool,
    /// #872: the `predicate` of `predicate:: [[target]]`.
    pub predicate: String,
    /// #1015: an image embed `![alt](target)`, bound only to image nodes, which are added after
    /// resolve ([`super::bind_embeds`]).
    pub embed: bool,
}

gostd::json_fields!(decode MdRef, "extract.MDRef", {
    from_id => "FromID",
    target => "Target",
    file => "File",
    loc => "Loc",
    wiki => "Wiki" omitempty,
    cite_only => "CiteOnly" omitempty,
    definition => "Definition" omitempty,
    predicate => "Predicate" omitempty,
    embed => "Embed" omitempty,
});

/// Go `extract.Result`: one file's extraction plus the facts the resolver binds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Result {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub defs: Vec<Def>,
    pub calls: Vec<Call>,
    /// The texts of the calls; the first is empty.
    pub call_text: Vec<String>,
    /// The file the calls were made in.
    pub file: String,
    pub call_mods: Vec<String>,
    pub type_refs: Vec<TypeRef>,
    pub imps: Vec<Imp>,
    pub mod_refs: Vec<ModRef>,
    pub null_labels: Vec<NullLabelRef>,
    pub mod_invokes: Vec<ModInvoke>,
    pub import_aliases: Vec<ImportAlias>,
    pub md_refs: Vec<MdRef>,
    /// The manifests that were read and parsed, named or not (manifest pass only). The shrink
    /// guard lets their old nodes go.
    pub manifests_read: Vec<String>,
    /// A go.mod's directory to its module path (manifest pass only).
    pub go_mods: BTreeMap<String, String>,
    /// D-240: the JS workspaces (manifest pass only), the lines of `jsworkspace::members`.
    pub js_workspaces: Vec<String>,
    /// Go `Default`: the local name a JS/TS file exports as its default.
    pub default: String,
    /// graphify-rs-0gc.41: the node ids of the methods of an anonymous `export default {..}`.
    /// D-1280: in an OCaml file, the node ids that only an `open struct` declares.
    pub default_members: Vec<String>,
    pub exports: Vec<String>,
    pub java_rets: Vec<String>,
    /// D-128: Java overloads as `m first id arity` and each call's argument count as `c index n`.
    /// D-394: `p name` is a `package` clause of a Scala file. D-564: a Kotlin file also has, split
    /// by tabs, `t id` of each class and the lines of `KtSig::line` and `call_line`. D-566: `e id
    /// type` of each top-level extension function, `v id name` of each property of a type; `w package` of each wildcard import, as Java.
    pub java_ovl: Vec<String>,
    // A COBOL file's facts for `copybook_performs`: `K program`, `O paragraph owner label`,
    // `C owner copybook-path`, `P caller name line` (an unresolved `PERFORM`).
    pub cs_types: Vec<String>,
    /// A Go call whose receiver the walk typed, as `index path` (the index in `calls`, the
    /// import path of the package of the receiver's type: empty for a type of the file's own
    /// package, `?` for a qualifier no import of the file gives, and for any type of a file with a dot import).
    /// A trailing `GO_UNSURE` marks a receiver whose type may be another of that name.
    pub go_typed: Vec<String>,
    /// A Go struct's named field and its type, as `Owner field Type` (empty when unknown). #867:
    /// also `Type = ` for each declared type and `Owner +Name Type` for each type it embeds.
    pub go_fields: Vec<String>,
    /// D-261: a Go call on a plain name the walk left untyped, as `index Type` for a local
    /// `var x = T{}` and `index ` for a name neither the function nor an import declares.
    pub go_recvs: Vec<String>,
    /// D-261: a Go package-level `var` and its type, as `name Type` (empty when unknown). #867:
    /// also `name() Type` for the first result of a function.
    pub go_vars: Vec<String>,
    /// D-263: a Go method with type parameters of its own, as `id Owner name`. No `Def`, so that
    /// no name that bound without it is a tie; it satisfies no interface.
    pub go_generics: Vec<String>,
    /// D-263: the index of each Go call on `self` whose receiver may be another variable than
    /// the method's own.
    pub go_shadowed: Vec<String>,
    /// D-263: how many `nodes`, `edges`, `defs`, `calls`, `type_refs`, `imps`, `go_fields`,
    /// `go_vars` and `go_ifaces` the file has without what comes back when the type parameters of
    /// its methods are blanked; those follow. Empty when nothing was blanked.
    pub go_early: Vec<String>,
    /// #491: a TS/JS class's typed field, as `Class\tk\tfield\tType` (`k`: `i` instance, `s`
    /// static), for `this.field` calls in a class that inherits it.
    pub ts_fields: Vec<String>,
    /// #493: the C# nested types, as `T outer name id` (a type `name` nested in `outer`), and
    /// their methods, as `M type name id`, for calls through `Outer.Inner.M()`. D-392: for bare
    /// calls, `D id` a delegate, `I id` an interface, `O id` a type with a base or a half that is not read, and
    /// `H type name x` an event (`!`, private `-`) or a nested type's field of type `x`. #349:
    /// `P id ns path` a `partial` half, `N id ns path` a nested one whose outer types are all
    /// `partial`, `A id ns path` any other nested type, and `S type name id fewest most` the
    /// arguments a method of such a half takes. #674: `E` a file with a parse error, with a
    /// namespace, a type or an alias in an `#if`, or with an alias whose name is not read.
    pub cs_nested: Vec<String>,
    /// A Go interface declared in the file, as `Iface` (its own methods are `Def`s owned by
    /// it), `Iface +Embedded` for an embedded type name and `Iface !` for a type-set or other
    /// element that leaves its method set unknown.
    pub go_ifaces: Vec<String>,
    /// The name in the `package` clause of a Go file.
    pub go_pkg: String,
    /// C++ declared types of fields (`F\tClass\tfield\tType`), parameters and locals
    /// (`V\tcaller\tvar\tType`) and a method's class (`M\tcaller\tClass`), for the receivers
    /// of member calls.
    pub cpp_types: Vec<String>,
    /// graphify-rs-0gc.59 (D-137): the ids of the Python methods that are a `@property`.
    pub py_props: Vec<String>,
    /// D-236 (#345): the pytest fixtures of a Python module, as `id\tname\tType` (`Type` as
    /// written, empty when unknown).
    pub py_fixtures: Vec<String>,
    /// #861: the ids of the module-level Python classes whose name the module may bind again.
    pub py_rebound: Vec<String>,
    /// D-193: what a Pascal file leaves to the corpus (`pascal.rs`), as `u\tmodule id\tline\tunit`
    /// (a `uses` entry), `b\tclass id\tline\tbase` (a base class declared elsewhere) and
    /// `c\tcaller id\tline\tcallee` (a call the file cannot place).
    pub pas: Vec<String>,
    /// What an ObjC file leaves to the corpus (`objc.rs`), split by tabs: `K id name` a class,
    /// `F class field type` a property or ivar and `C caller f|r receiver type callee line` a
    /// message the file could not bind. Of a Swift file `E id`, a type it only extends.
    pub objc: Vec<String>,
    /// The parse budget stopped the parse, or the tree is too deep for the walks and `error_line` is
    /// not 0; only the file node is here.
    pub over_budget: bool,
    /// The line of the syntax error that lost symbols (upstream's `parse_errors` and the gate of
    /// its warning, #6182); 0 for none.
    pub error_line: u32,
    /// A `.c` file or a `.h` the C grammar reads: upstream makes no type node for it, so none is
    /// the target of a C-family reference.
    pub plain_c: bool,
    /// An R file, also one that only its shebang tells.
    pub r_lang: bool,
    /// A shell script that only its shebang tells (#977).
    pub sh_script: bool,
    /// The ids of the nodes upstream has no kind for (a Rust struct field, a Go package `var` or
    /// `const`, a C++ namespace or file-scope variable, a Ruby constant or `attr_*`): no C-family
    /// reference binds to them.
    pub rust_only: Vec<String>,
    /// D-266: the ids among `rust_only` of the Ruby constants that hold a new class
    /// (`Point = Struct.new(:x)`).
    pub rb_classes: Vec<String>,
    /// D-1231: the ids of the Ruby types whose body can change method lookup (`include`, `alias`,
    /// `define_method`), and `""` when the file can change that of another file's type (a
    /// refinement, `Other.class_eval`, a constant alias).
    pub rb_unsafe: Vec<String>,
    /// D-300: what a Rust file mounts and binds: `x` for a plain `mod x;` at the top, `!x` for a
    /// top-level mod that is inline or has `#[path]`, `a/b` for `mod b;` in an inline `mod a`,
    /// `?x` for one in a block, `~x` for a plain one in a macro, `=p` for a `#[path = "p"]`, `+n` for a name that a
    /// top-level `use` or `type` binds. D-410: `.m\tT.m\ti|t\tn|r|m|v\t0|1` for an `impl` method
    /// (inherent or trait, its `self`, `pub`), `.s\tT.m` for one of an `impl` that writes the
    /// type as a path and `.t\tT` for a type the file declares. D-411: of the top of the file,
    /// `.T\tT\tpub\tcfg` for a type, `.u\tname\tpath\torig\tpub\tcfg` for a `use` binding and
    /// `.g\tpath\tpub\tcfg` for a glob, `.G\tmark\tlist` for a long list of globs that the types
    /// name by its mark and `.x` for a macro call among its items. D-414:
    /// `.f\tT\tfield\ttype` for a typed field of a struct at the top, `.o\tT.m\ttype` for a method
    /// of an `impl` there of a `T` from another file (`type` as `rust.rs` keys it) and `.c\tx` for
    /// a `mod x;` under `cfg`.
    pub rs_mods: Vec<String>,
    /// #442: callers whose self call is not trusted: `id` when the parser recovered from an
    /// error in the function, `id\0callee` for a `::f()` or `\f()` call.
    pub no_recursion: Vec<String>,
    /// #489: a Razor file's `@inject` types, as `line name qualifier`.
    pub razor_injects: Vec<String>,
    /// #466: the names a Julia file imports from `Base`; a method of one extends `Base`.
    pub jl_base: Vec<String>,
    /// What an Elixir file binds across files, split by tabs: `m id name` a top-level module,
    /// `i line name` an import, `q line caller callee module` a call that names its module,
    /// `u line caller callee n..` a bare one that sees the scopes `n`, and before it `s n name..`
    /// for each: the modules that scope imports.
    pub ex_refs: Vec<String>,
    /// What [`super::solidity::bind`] reads of a Solidity file, split by tabs: `n` the facts of a
    /// node, `u` a `using` directive, `t` an edge to a type by name and `c` a call.
    pub sol_refs: Vec<String>,
    /// #976: what a Blade template names, `relation\tname`, for [`super::blade::bind`].
    pub blade_refs: Vec<String>,
    /// #975: the qualified calls of a Blood file, split by tabs: caller, line, callee, then the
    /// identifiers of the path (`blood.rs`).
    pub blood_refs: Vec<String>,
    /// What a VB.NET file binds across files (`vbnet.rs`), split by tabs: `i ns..` its imports,
    /// `t id kind name namespace nested..` a type, `m id kind type owner name fewest,most` a
    /// method, `d type name` a field, property or event, and
    /// `c caller callee arity kind receiver type line` a call the file does not bind.
    pub vb_refs: Vec<String>,
    /// #707: `<edge index>\t<path>` of each edge whose target is `make_id(path)`.
    pub path_refs: Vec<String>,
    /// #924: what a JSON config names by path, split by tabs: `e node loc path` for a relative
    /// `extends` of `nodes[node]`, `p loc target..` for an exact alias of `compilerOptions.paths`,
    /// `b path` for its `baseUrl` and `x name` for each `extends`.
    pub json_refs: Vec<String>,
}

gostd::json_fields!(decode Result, "extract.Result", {
    nodes => "Nodes",
    edges => "Edges",
    defs => "Defs",
    calls => "Calls",
    call_text => "CallText",
    file => "File",
    call_mods => "CallMods",
    type_refs => "TypeRefs",
    imps => "Imps",
    mod_refs => "ModRefs",
    null_labels => "NullLabels",
    mod_invokes => "ModInvokes",
    import_aliases => "ImportAliases",
    md_refs => "MDRefs",
    go_mods => "GoMods",
    js_workspaces => "JsWorkspaces" omitempty,
    default => "Default" omitempty,
    default_members => "DefaultMembers" omitempty,
    exports => "Exports" omitempty,
    java_rets => "JavaRets" omitempty,
    java_ovl => "JavaOvl" omitempty,
    cs_types => "CsTypes" omitempty,
    go_typed => "GoTyped" omitempty,
    go_fields => "GoFields" omitempty,
    go_recvs => "GoRecvs" omitempty,
    go_vars => "GoVars" omitempty,
    go_generics => "GoGenerics" omitempty,
    go_shadowed => "GoShadowed" omitempty,
    go_early => "GoEarly" omitempty,
    ts_fields => "TsFields" omitempty,
    cs_nested => "CsNested" omitempty,
    go_ifaces => "GoIfaces" omitempty,
    go_pkg => "GoPkg" omitempty,
    cpp_types => "CppTypes" omitempty,
    py_props => "PyProps" omitempty,
    py_fixtures => "PyFixtures" omitempty,
    py_rebound => "PyRebound" omitempty,
    pas => "Pas" omitempty,
    objc => "Objc" omitempty,
    over_budget => "OverBudget" omitempty,
    error_line => "ErrorLine" omitempty,
    plain_c => "PlainC" omitempty,
    r_lang => "RLang" omitempty,
    sh_script => "ShScript" omitempty,
    rust_only => "RustOnly" omitempty,
    rb_classes => "RbClasses" omitempty,
    rb_unsafe => "RbUnsafe" omitempty,
    rs_mods => "RsMods" omitempty,
    no_recursion => "NoRecursion" omitempty,
    razor_injects => "RazorInjects" omitempty,
    jl_base => "JlBase" omitempty,
    ex_refs => "ExRefs" omitempty,
    sol_refs => "SolRefs" omitempty,
    blade_refs => "BladeRefs" omitempty,
    blood_refs => "BloodRefs" omitempty,
    vb_refs => "VbRefs" omitempty,
    path_refs => "PathRefs" omitempty,
    json_refs => "JsonRefs" omitempty,
});

impl Result {
    /// D-263: the lengths that [`Result::go_early`] keeps.
    pub(crate) fn go_lens(&self) -> Vec<String> {
        let lens = [
            self.nodes.len(),
            self.edges.len(),
            self.defs.len(),
            self.calls.len(),
            self.type_refs.len(),
            self.imps.len(),
            self.go_fields.len(),
            self.go_vars.len(),
            self.go_ifaces.len(),
        ];
        lens.iter().map(usize::to_string).collect()
    }

    /// D-263: the file without what comes back when the type parameters of its methods are
    /// blanked.
    pub(crate) fn go_without_late(&self) -> Cow<'_, Result> {
        if self.go_early.is_empty() {
            return Cow::Borrowed(self);
        }
        let mut r = self.clone();
        let lens = std::mem::take(&mut r.go_early);
        let lens: Vec<usize> = lens.iter().filter_map(|n| n.parse().ok()).collect();
        if let [nodes, edges, defs, calls, refs, imps, fields, vars, ifaces] = lens[..] {
            r.nodes.truncate(nodes);
            r.edges.truncate(edges);
            r.defs.truncate(defs);
            r.calls.truncate(calls);
            r.type_refs.truncate(refs);
            r.imps.truncate(imps);
            r.go_fields.truncate(fields);
            r.go_vars.truncate(vars);
            r.go_ifaces.truncate(ifaces);
            r.go_generics.clear();
        }
        Cow::Owned(r)
    }

    /// Go `Result.call` (`extract.go:58`): the texts of `c`.
    pub(crate) fn call(&self, c: &Call) -> CallText {
        let t = &self.call_text;
        CallText {
            caller_id: t[c.caller_id as usize].clone(),
            callee: t[c.callee as usize].clone(),
            recv: t[c.recv as usize].clone(),
            loc: c.loc,
        }
    }

    /// Go `Result.CallsOK`: every call index is inside `call_text` and its first entry is empty.
    pub fn calls_ok(&self) -> bool {
        let n = self.call_text.len();
        let inside = |i: u32| (i as usize) < n;
        self.calls
            .iter()
            .all(|c| inside(c.caller_id) && inside(c.callee) && inside(c.recv))
            && (n == 0 || self.call_text[0].is_empty())
    }
}

/// Go `extract.File`: reads `root/rel` and extracts it. A read error is Go's `open <path>: ...`.
pub fn file(root: &Path, rel: &str) -> io::Result<Result> {
    let path = root.join(rel);
    // nosemgrep: rust.actix.path-traversal.tainted-path.tainted-path -- local CLI, the path is the caller's own argument
    let src = std::fs::read(&path).map_err(|e| {
        let shown = gostd::filepath::join(&[&*root.to_string_lossy(), rel]);
        crate::goerr::path_error("open", Path::new(&shown), &e) // nosemgrep: rust.actix.path-traversal.tainted-path.tainted-path -- local CLI, the path is the caller's own argument
    })?;
    Ok(file_from_bytes(rel, &src))
}

/// Go `extract.FileFromBytes`: extracts `src` as the file `rel` (slash-separated). A parse the
/// budget stops gives the file node alone with `over_budget` set (Go's `recover` of
/// `ts.ErrBudget`), and so does a tree that is too deep (D-1362). Unsupported extensions give an
/// empty result.
pub fn file_from_bytes(rel: &str, src: &[u8]) -> Result {
    let parsed = file_from_bytes_inner(rel, src).map(|mut r| {
        super::type_context::apply(&mut r.type_refs, &r.nodes);
        // All results stay in memory until the resolve, so the spare room of the large ones counts.
        r.nodes.shrink_to_fit();
        r.edges.shrink_to_fit();
        r.defs.shrink_to_fit();
        r.calls.shrink_to_fit();
        r.call_text.shrink_to_fit();
        r.type_refs.shrink_to_fit();
        r.go_typed.shrink_to_fit();
        r.imps.shrink_to_fit();
        r
    });
    match parsed {
        Some(r) => r,
        None => {
            super::type_context::apply(&mut [], &[]);
            let mut r = Builder::new(rel).res;
            r.over_budget = true;
            r.error_line = crate::ts::too_deep_line().unwrap_or(0);
            r
        }
    }
}

/// Go `fileFromBytes` (`extract.go:239-307`): `to_utf8`, the MCP config check, then the
/// extension (lowercased Go `filepath.Ext`, or the shebang's for an extensionless file or a
/// dotfile).
pub(crate) fn file_from_bytes_inner(rel: &str, src: &[u8]) -> Option<Result> {
    // D-193: a `.dfm` that starts `FF 0A` is a binary resource stream, which is not UTF-8.
    let binary_dfm = src.starts_with(&[0xff, 0x0a]);
    let raw = src;
    let src = to_utf8(src);
    let src: &[u8] = &src;
    if super::mcpconfig::is_mcp_config_path(rel) {
        return Some(super::mcpconfig::extract_mcp_config(rel, src));
    }
    let mut ext = gostd::strings::to_lower(lang_ext(rel));
    let by_shebang = ext.is_empty()
        || crate::detect::is_dotfile(rel)
            && !crate::detect::SUPPORTED_EXTENSIONS.contains(&ext.as_str());
    if by_shebang {
        ext = crate::detect::shebang_ext(src).to_string();
    }
    use arborist_grammars::{javascript, tsx, typescript};
    let mut out = super::idsalt::two_pass(rel, || match ext.as_str() {
        ".go" => super::golang::extract_go(rel, src),
        ".js" | ".jsx" | ".mjs" | ".cjs" => {
            super::javascript::extract_js_file(rel, src, javascript::language())
        }
        ".tsx" => super::javascript::extract_js_file(rel, src, tsx::language()),
        ".ts" | ".mts" | ".cts" => {
            super::javascript::extract_js_file(rel, src, typescript::language())
        }
        ".tf" | ".tfvars" | ".hcl" => super::terraform::extract_terraform(rel, src),
        // D-483: a theme's templates and section groups, before the config walker.
        ".json" if super::liquid::is_theme_json(rel) => {
            Some(super::shopify_json::extract_theme_json(rel, raw))
        }
        ".json" => super::json::extract_json(rel, src),
        ".liquid" => super::liquid::extract_liquid(rel, raw),
        // D-173: a package manifest (`manifest.rs`), never YAML keys (upstream routes it first).
        ".yaml" | ".yml"
            if matches!(
                gostd::filepath::base(rel).to_ascii_lowercase().as_str(),
                "apm.yml" | "apm.yaml"
            ) =>
        {
            Some(Result::default())
        }
        ".yaml" | ".yml" => super::yaml::extract_yaml(rel, src),
        ".py" => super::python::extract_python(rel, src),
        ".rs" => super::rust::extract_rust(rel, src),
        // A `.m` with no ObjC directive is MATLAB or Octave: no extractor reads it.
        ".m" if !super::objc::is_objc(src) => Some(Result::default()),
        ".m" | ".mm" => super::objc::extract_objc(rel, src),
        // ObjC first: an ObjC++ header holds C++ tokens too.
        ".h" if super::objc::is_objc(src) || super::objc::is_foundation_enum_header(src) => {
            super::objc::extract_objc(rel, src)
        }
        ".h" if is_cpp_header(src) => super::cpp::extract_cpp(rel, src),
        ".h" | ".c" => super::c::extract_c(rel, src),
        ".cpp" | ".cc" | ".cxx" | ".hpp" | ".hh" | ".hxx" | ".cu" | ".cuh" | ".metal" | ".ino" => {
            super::cpp::extract_cpp(rel, src)
        }
        ".java" => super::java::extract_java(rel, src),
        ".cbl" | ".cob" | ".cobol" | ".cpy" => super::cobol::extract_cobol(rel, src),
        ".groovy" | ".gradle" => super::groovy::extract_groovy(rel, src),
        ".cs" => super::csharp::extract_csharp(rel, src),
        ".css" => super::css::extract_css(rel, raw),
        ".rb" | ".rake" => super::ruby::extract_ruby(rel, src),
        ".php" | ".phtml" => super::php::extract_php(rel, src),
        ".sh" | ".bash" => super::bash::extract_bash(rel, src),
        ".robot" | ".resource" => super::robot::extract_robot(rel, src),
        ".scala" | ".sc" => super::scala::extract_scala(rel, src),
        ".jl" => super::julia::extract_julia(rel, src),
        ".v" | ".sv" | ".svh" | ".vh" => super::verilog::extract_verilog(rel, src),
        ".kt" | ".kts" => super::kotlin::extract_kotlin(rel, src),
        ".lua" | ".luau" | ".toc" => super::lua::extract_lua(rel, src),
        ".zig" => super::zig::extract_zig(rel, src),
        ".ex" | ".exs" => super::elixir::extract_elixir(rel, src),
        ".ml" => super::ocaml::extract_ocaml(rel, src, false),
        ".mli" => super::ocaml::extract_ocaml(rel, src, true),
        ".r" => super::r::extract_r(rel, src),
        ".ps1" | ".psm1" => super::powershell::extract_powershell(rel, src),
        ".psd1" => super::powershell::extract_powershell_manifest(rel, src),
        ".erl" | ".hrl" | ".escript" => super::erlang::extract_erlang(rel, src),
        ".f" | ".f90" | ".f95" | ".f03" | ".f08" => super::fortran::extract_fortran(rel, src),
        ".sol" => super::solidity::extract_solidity(rel, src),
        ".blood" => super::blood::extract_blood(rel, src),
        ".vb" => super::vbnet::extract_vbnet(rel, src),
        ".lisp" | ".cl" | ".lsp" | ".asd" => super::commonlisp::extract_commonlisp(rel, src),
        ".dm" | ".dme" => super::dm::extract_dm(rel, src),
        ".dmi" => Some(super::dm::extract_dmi(rel, raw)),
        ".dmm" => super::dm::extract_dmm(rel, src).or_else(|| Some(Result::default())),
        ".dmf" => Some(super::dm::extract_dmf(rel, src)),
        ".swift" => super::swift::extract_swift(rel, src),
        // The file's own bytes, decoded as upstream decodes them (the cp1252 fallback).
        ".dart" => Some(super::dart::extract_dart(rel, raw)),
        ".sql" => super::sql::extract_sql(rel, raw),
        ".md" | ".mdx" | ".qmd" | ".markdown" | ".skill" => {
            Some(super::markdown::extract_markdown(rel, src))
        }
        ".sln" => super::xmlproj::extract_sln(rel, src),
        // A file that does not parse gives no nodes at all, not the file node (upstream's `error`).
        ".slnx" => super::xmlproj::extract_slnx(rel, src).or_else(|| Some(Result::default())),
        ".csproj" | ".fsproj" | ".vbproj" => {
            super::xmlproj::extract_csproj(rel, src).or_else(|| Some(Result::default()))
        }
        ".lpk" => super::xmlproj::extract_lpk(rel, src).or_else(|| Some(Result::default())),
        ".xaml" => super::xaml::extract_xaml(rel, src).or_else(|| Some(Result::default())),
        ".razor" | ".cshtml" => Some(super::razor::extract_razor(rel, src)),
        ".cls" | ".trigger" => Some(super::apex::extract_apex(rel, src)),
        // D-193: upstream's regex Pascal path, and the form files that go with it. They read
        // the file's own bytes: `source_text` is upstream's cp1252 fallback, a form replaces.
        ".pas" | ".pp" | ".dpr" | ".dpk" | ".lpr" | ".inc" => {
            Some(super::pascal::extract_pascal(rel, raw))
        }
        ".dfm" => Some(super::pascal_forms::extract_form(
            rel, raw, binary_dfm, false,
        )),
        ".lfm" => Some(super::pascal_forms::extract_form(rel, raw, false, true)),
        ".vue" | ".svelte" => super::component::extract_component(rel, src, false),
        ".astro" => super::component::extract_component(rel, src, true),
        ".ejs" => super::component::extract_ejs(rel, src),
        _ => Some(Result::default()),
    })?;
    if let Some((line, multiline)) = super::builder::take_syntax_error()
        && is_generic(&ext)
        && (multiline || out.nodes.len() <= 1)
    {
        out.error_line = line;
    }
    out.sh_script = by_shebang && ext == ".sh";
    // #976: a Blade template is PHP too, and only its name tells.
    if gostd::strings::to_lower(rel).ends_with(".blade.php") {
        super::blade::add_blade(&mut out, src);
    }
    Some(out)
}

/// The languages of upstream's `_extract_generic`, the one extractor that records syntax errors.
fn is_generic(ext: &str) -> bool {
    matches!(
        ext,
        ".py"
            | ".js"
            | ".jsx"
            | ".mjs"
            | ".cjs"
            | ".ts"
            | ".tsx"
            | ".mts"
            | ".cts"
            | ".vue"
            | ".svelte"
            | ".astro"
            | ".java"
            | ".c"
            | ".h"
            | ".cpp"
            | ".cc"
            | ".cxx"
            | ".hpp"
            | ".hh"
            | ".hxx"
            | ".cu"
            | ".cuh"
            | ".metal"
            | ".ino"
            | ".toc"
            | ".ejs"
            | ".rb"
            | ".rake"
            | ".cs"
            | ".kt"
            | ".kts"
            | ".scala"
            | ".sc"
            | ".php"
            | ".phtml"
            | ".lua"
            | ".luau"
            | ".swift"
    )
}

/// Go `cppHeaderMarkers`: tokens no plain C header contains. `extern "C"` is D-140 (upstream
/// 0.9.126): the C grammar rejects the linkage block, so the header would extract no symbol.
const CPP_HEADER_MARKERS: [&[u8]; 8] = [
    b"class ",
    b"namespace ",
    b"template",
    b"::",
    b"public:",
    b"private:",
    b"protected:",
    b"extern \"C\"",
];

/// Go `isCppHeader`: a `.h` whose first 256 KiB hold a C++ token.
pub(crate) fn is_cpp_header(src: &[u8]) -> bool {
    let head = &src[..src.len().min(256 * 1024)];
    CPP_HEADER_MARKERS
        .iter()
        .any(|m| super::cpp_blank::find(head, m).is_some())
}

/// Go `toUTF8`: valid UTF-8 is kept; UTF-16 with a byte-order mark is decoded (an unpaired
/// surrogate becomes U+FFFD, an odd last byte is dropped); anything else keeps its valid UTF-8
/// sequences and reads each invalid byte as latin-1 (#328: Go read the whole file as latin-1).
pub(crate) fn to_utf8(src: &[u8]) -> Cow<'_, [u8]> {
    if std::str::from_utf8(src).is_ok() {
        return Cow::Borrowed(src);
    }
    if src.len() >= 2 && matches!((src[0], src[1]), (0xFF, 0xFE) | (0xFE, 0xFF)) {
        let le = src[0] == 0xFF;
        let units = src[2..].as_chunks::<2>().0.iter().map(|&[a, b]| {
            if le {
                u16::from_le_bytes([a, b])
            } else {
                u16::from_be_bytes([a, b])
            }
        });
        let s: String = char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        return Cow::Owned(s.into_bytes());
    }
    let mut out = String::with_capacity(src.len() + 16);
    for chunk in src.utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(chunk.invalid().iter().map(|&b| char::from(b)));
    }
    Cow::Owned(out.into_bytes())
}
