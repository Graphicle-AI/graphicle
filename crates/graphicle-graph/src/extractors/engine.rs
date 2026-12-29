// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py
//! Generic, statically linked AST extraction engine.
use super::{
    base::{file_stem, make_id, read_text},
    engine_config, engine_parser,
    engine_scope::*,
    engine_types::*,
    models::LanguageConfig,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::Rc,
};
use tree_sitter::Node;

/// The most classes of one file that a name is looked for in, from a class up
/// through its bases: the walk runs for every call and every class, and a
/// class keeps the field names of all of them.
pub(crate) const MAX_ANCESTORS: usize = 200;
/// The bases of the classes of `level` that are not `seen`, each once, up to
/// [`MAX_ANCESTORS`] classes in all.
pub(crate) fn next_bases(
    bases: &BTreeMap<String, Vec<String>>,
    level: &[String],
    seen: &BTreeSet<String>,
) -> Vec<String> {
    let mut listed = BTreeSet::new();
    level
        .iter()
        .filter_map(|class| bases.get(class))
        .flatten()
        .filter(|base| !seen.contains(*base) && listed.insert(*base))
        .take(MAX_ANCESTORS.saturating_sub(seen.len()))
        .cloned()
        .collect()
}
pub type Table = BTreeMap<String, String>;
/// `_TsCallableScopes` (Graphify 0.9.123, #5593): per scope node (by id) the
/// local callables it binds, the bodies of the explicitly owned callables,
/// every local callable name, the byte offsets of calls bound to a local
/// binding, and returned arrow members (which capture the factory's `this`).
#[derive(Default)]
pub struct TsCallableScopes<'t> {
    pub bindings: BTreeMap<usize, BTreeMap<String, String>>,
    pub body_owners: BTreeMap<String, Node<'t>>,
    pub local_names: BTreeSet<String>,
    pub local_call_offsets: BTreeSet<usize>,
    pub returned_arrows: BTreeSet<String>,
    /// Calls of an owned callable through a scoped `const alias = imported`
    /// binding, as (caller, imported local name, line) (Graphify 0.9.124,
    /// #5614).
    pub import_alias_calls: Vec<(String, String, i64)>,
    /// Calls through a scoped `const alias = localFn` binding of a
    /// module-level function, as (caller, function name, line) (Graphify
    /// 0.9.125, 3532f01e).
    pub local_alias_calls: Vec<(String, String, i64)>,
}
/// `_ts_module_function_name` (Graphify 0.9.125, 3532f01e): exactly one
/// module-level function declaration bears `name`.
fn ts_module_function_name(root: Node<'_>, name: &str, source: &[u8]) -> bool {
    named(root)
        .into_iter()
        .filter(|c| {
            matches!(
                c.kind_name(),
                "function_declaration" | "generator_function_declaration"
            )
        })
        .filter(|c| {
            c.child_by_field_name("name")
                .is_some_and(|n| read_text(n, source) == name)
        })
        .count()
        == 1
}
/// `_ts_import_alias_initializer` (Graphify 0.9.124, #5614): the
/// initializer of the one direct `const name = identifier` declaration of
/// `block`, a statement block; `None` for any other shape or when the block
/// declares `name` more than once.
fn ts_import_alias_initializer<'t>(block: Node<'t>, name: &str, source: &[u8]) -> Option<Node<'t>> {
    if block.kind_name() != "statement_block" {
        return None;
    }
    let mut declarations = vec![];
    for statement in named(block) {
        if statement.kind_name() != "lexical_declaration" {
            continue;
        }
        for declaration in named(statement) {
            let Some(target) = declaration.child_by_field_name("name") else {
                continue;
            };
            let mut names = BTreeSet::new();
            js_collect_pattern_idents(target, source, &mut names);
            if names.contains(name) {
                declarations.push((statement, declaration, target));
            }
        }
    }
    let [(statement, declaration, target)] = declarations[..] else {
        return None;
    };
    let value = declaration.child_by_field_name("value")?;
    let kind = statement.child_by_field_name("kind")?;
    (kind.kind_name() == "const"
        && target.kind_name() == "identifier"
        && value.kind_name() == "identifier")
        .then_some(value)
}
/// `_ts_rebound_aliases` (Graphify 0.9.124, #5614): every (binding scope,
/// name) an assignment, update or bare `for ... in/of` target writes, so a
/// write to a `const` is honoured even when the parser accepts it.
fn ts_rebound_aliases(
    root: Node<'_>,
    source: &[u8],
    bindings: &mut JsReceiverBindings,
) -> BTreeSet<(Option<usize>, String)> {
    let mut rebound = BTreeSet::new();
    for node in super::resolution_facts::walk(root) {
        let target = match node.kind_name() {
            "assignment_expression" | "augmented_assignment_expression" => {
                node.child_by_field_name("left")
            }
            "update_expression" => node.child_by_field_name("argument"),
            "for_in_statement" if node.child_by_field_name("kind").is_none() => {
                node.child_by_field_name("left")
            }
            _ => continue,
        };
        let Some(target) = target.filter(|t| {
            matches!(
                t.kind_name(),
                "identifier" | "object_pattern" | "array_pattern"
            )
        }) else {
            continue;
        };
        let mut names = BTreeSet::new();
        js_collect_pattern_idents(target, source, &mut names);
        for name in names {
            let binding = bindings.binding_scope(node, &name, source).map(|b| b.id());
            rebound.insert((binding, name));
        }
    }
    rebound
}
/// `_ts_direct_callables` (Graphify 0.9.123, #5593): the function-valued
/// `const` bindings of a block, and the inline members of the one object it
/// returns (a concise arrow body is that object), as (name, function,
/// relation). Accessors and members with a repeated name are left out.
fn ts_direct_callables<'t>(
    body: Node<'t>,
    source: &[u8],
) -> Vec<(Node<'t>, Node<'t>, &'static str)> {
    let mut out = vec![];
    let mut returned = vec![];
    if body.kind_name() == "statement_block" {
        for statement in named(body) {
            if statement.kind_name() == "lexical_declaration"
                && statement.child(0).is_some_and(|c| c.kind_name() == "const")
            {
                for declaration in named(statement) {
                    if let (Some(name), Some(function)) = (
                        declaration.child_by_field_name("name"),
                        declaration.child_by_field_name("value"),
                    ) && name.kind_name() == "identifier"
                        && set("_JS_FUNCTION_VALUE_TYPES").contains(function.kind_name())
                    {
                        out.push((name, function, "contains"));
                    }
                }
            }
            if statement.kind_name() == "return_statement" {
                returned.extend(named(statement).into_iter().filter(|c| !c.is_extra()));
            }
        }
    } else {
        returned.push(body);
    }
    if returned.len() != 1 {
        return out;
    }
    let mut obj = returned[0];
    while obj.kind_name() == "parenthesized_expression" {
        let inner: Vec<_> = named(obj).into_iter().filter(|c| !c.is_extra()).collect();
        if inner.len() != 1 {
            return out;
        }
        obj = inner[0];
    }
    if obj.kind_name() != "object" {
        return out;
    }
    let mut member_names: Vec<(String, Vec<(Node<'t>, Node<'t>)>)> = vec![];
    for member in named(obj) {
        let (name, function) = match member.kind_name() {
            "method_definition" => {
                if children(member)
                    .iter()
                    .any(|c| matches!(c.kind_name(), "get" | "set"))
                {
                    continue;
                }
                (member.child_by_field_name("name"), member)
            }
            "pair" => match member.child_by_field_name("value") {
                Some(function)
                    if set("_JS_FUNCTION_VALUE_TYPES").contains(function.kind_name()) =>
                {
                    (member.child_by_field_name("key"), function)
                }
                _ => continue,
            },
            _ => continue,
        };
        if let Some(name) = name.filter(|n| n.kind_name() == "property_identifier") {
            let text = read_text(name, source);
            match member_names.iter_mut().find(|(t, _)| *t == text) {
                Some((_, candidates)) => candidates.push((name, function)),
                None => member_names.push((text, vec![(name, function)])),
            }
        }
    }
    for (_, candidates) in member_names {
        if let [(name, function)] = candidates[..] {
            out.push((name, function, "method"));
        }
    }
    out
}
pub(crate) struct Engine<'a, 't> {
    pub config: &'a LanguageConfig,
    pub source: &'a [u8],
    pub path: String,
    pub stem: String,
    pub file: String,
    /// Unique declaration ids of the file, the file id reserved (Graphify
    /// 0.9.98, #4854).
    pub decl: crate::ids::DeclIdRegistry,
    pub nodes: Vec<Value>,
    pub edges: Vec<Value>,
    pub raw: Vec<Value>,
    pub seen: BTreeSet<String>,
    pub callable: BTreeSet<String>,
    pub classes: BTreeSet<String>,
    /// Java anonymous classes (`new Listener() { ... }`): labelled with
    /// their base type, never a named type (Graphify 0.9.131, #6108).
    pub java_anonymous: BTreeSet<String>,
    pub namespace: Vec<String>,
    pub scopes: Vec<String>,
    pub bodies: Vec<(String, Node<'t>)>,
    pub initializers: Vec<(String, Node<'t>)>,
    /// C++ classes by normalized name, for matching an out-of-line template
    /// member to its primary template (Graphify 0.9.106, 7d978cdf).
    pub cpp_classes: BTreeMap<String, Vec<Node<'t>>>,
    /// TypeScript: local `Readonly` bindings, built at the first
    /// `Readonly<{...}>` alias (Graphify 0.9.121).
    pub ts_readonly_bindings: Option<super::engine_scope::TsReadonlyBindings>,
    /// TypeScript: local `Pick` bindings, built at the first `Pick<...>`
    /// parameter annotation (Graphify 0.9.123, 809666e5).
    pub ts_pick_bindings: Option<super::engine_scope::TsReadonlyBindings>,
    /// C++ class body `(class, start, end)` -> member-function collision
    /// groups, filled lazily (Graphify 0.9.109, 8511aff1).
    #[allow(clippy::type_complexity)]
    pub cpp_member_groups: BTreeMap<(String, usize, usize), BTreeMap<String, BTreeSet<String>>>,
    pub locals: BTreeMap<String, BTreeSet<String>>,
    pub closure_locals: BTreeMap<usize, BTreeSet<String>>,
    pub parents: Table,
    pub lexical: BTreeMap<String, Table>,
    pub type_table: Table,
    pub swift_factory: BTreeMap<String, (String, String)>,
    pub swift_extensions: Vec<Value>,
    pub fields: BTreeMap<String, Table>,
    pub method_scopes: BTreeMap<usize, (Node<'t>, String)>,
    pub interfaces: BTreeSet<String>,
    pub protocols: BTreeSet<String>,
    pub swift_classes: BTreeSet<String>,
    pub underscore: BTreeMap<String, BTreeSet<String>>,
    /// C# names that differ only by `_` or case (#4415): types, members.
    pub csharp_type_groups: BTreeMap<String, BTreeSet<String>>,
    pub csharp_member_groups: BTreeMap<String, BTreeSet<String>>,
    pub labels: Table,
    pub labels_ci: Table,
    /// C++: per function, the in-scope byte ranges of its named locals and
    /// parameters (Graphify 0.9.101).
    pub cpp_local_bindings: BTreeMap<String, BTreeMap<String, Vec<super::engine_cpp::CppBinding>>>,
    /// C++ class id -> the fields whose type is unknown (Graphify 0.9.106).
    pub cpp_unknown_fields: BTreeMap<String, BTreeSet<String>>,
    /// C++: the literal qualified identity of each class and out-of-line
    /// definition, `""` when two disagree (Graphify 0.9.101).
    pub cpp_qualified: BTreeMap<String, String>,
    /// C++: the file's `namespace N = outer::net;` aliases, read on the
    /// first qualified type reference (Graphify 0.9.127, #5219).
    pub cpp_namespace_aliases: Option<BTreeMap<String, String>>,
    /// Python: callable ids an `@overload` stub claimed first; the
    /// implementation moves them (Graphify 0.9.128, 124796a4).
    pub python_overload_stubs: BTreeSet<String>,
    /// Python and JS/TS: the labels of the file's non-method definitions; a
    /// bare `f()` in a method body never names a method (Graphify 0.9.101;
    /// JS/TS and its indirect references since 0.9.134, #6298).
    pub free_labels: Table,
    pub seen_calls: BTreeSet<(String, String)>,
    /// Every call site keeps its edge, not one per pair: a C++ conditional
    /// branch view checks each site's guard (Graphify 0.9.106, 53cc9278).
    pub preserve_call_sites: bool,
    pub seen_indirect: BTreeSet<(String, String)>,
    pub external: BTreeSet<String>,
    pub seen_dynamic: BTreeSet<(String, String)>,
    pub ruby_namespace: Vec<String>,
    pub ruby_lexical: Vec<String>,
    pub singleton_depth: usize,
    pub ruby_kinds: BTreeMap<String, Vec<String>>,
    pub mixins: Vec<Value>,
    pub listeners: Vec<(String, String, usize)>,
    /// The corpus scan root handed to Python import resolution (#3729).
    pub scan_root: Option<PathBuf>,
    /// PHP closure ordinals per enclosing class or file (#3409).
    pub php_closures: BTreeMap<String, usize>,
    /// PHP: each closure node's records of the callable it is declared in
    /// (several when route closures share a node), in first-seen order;
    /// the stack of callables whose bodies are walked for nested closures,
    /// `(id, has no $this, in a trait)`; and the rebinding memo (Graphify
    /// 0.9.132, #6084).
    pub php_closure_scopes: Vec<(String, Vec<PhpClosureScope>)>,
    pub php_closure_index: BTreeMap<String, usize>,
    pub php_callable_stack: Vec<(String, bool, bool)>,
    pub php_rebind_cache: PhpRebindCache<'t>,
    /// Lua: method id -> the table it is attached to (`Animal` for
    /// `Animal:speak`), so `self:other()` resolves to a sibling (#3991).
    pub lua_self_table: Table,
    /// Self-call binding (0.9.75): method id -> owning class,
    /// `(owner, name)` -> method id and in-file `inherits` bases, so
    /// `self.m()` stays on the caller's own class chain.
    pub method_owner: Table,
    pub methods_by_owner: BTreeMap<(String, String), String>,
    pub local_bases: BTreeMap<String, Vec<String>>,
    /// Receiver-shadow guard for plain external module calls (Python only).
    pub python_shadow: Option<super::engine_scope::PythonReceiverShadow>,
    /// Python parameter and lambda-parameter shadowing of bare names
    /// (Graphify 0.9.119, #5418).
    pub python_param_shadow: super::engine_scope::PythonParamShadow,
    pub python_lambda_shadow: super::engine_scope::PythonLambdaShadow,
    pub python_receiver_locals: super::engine_scope::PythonReceiverLocals,
    /// What this Python file's annotations name through its imports, read
    /// once one needs it (Graphify 0.9.133, #6176).
    pub python_annotations: Option<PythonAnnotationBindings>,
    /// Python: module-level `name = Ctor(...)` instances and their checkers
    /// (Graphify 0.9.102).
    pub python_module_instances:
        BTreeMap<String, (String, super::engine_scope::PythonReceiverShadow)>,
    /// JS/TS: names the module exports (#3778), computed on first use;
    /// upstream rescans the program for every `Obj.m = fn` assignment.
    pub js_exported: Option<BTreeSet<String>>,
    /// JS/TS: the names each lexical scope binds, asked again by every
    /// member call inside it (`_js_receiver_shadowed`, Graphify 0.9.102).
    pub js_receiver_bindings: super::engine_scope::JsReceiverBindings,
    /// TypeScript typed property aliases (`const r = port.reader;
    /// r.read()`, Graphify 0.9.122, #5529): the property-alias scope index,
    /// and per `(block, name)` the alias's end byte, type and whether the
    /// type is imported.
    pub ts_property_receiver_bindings: super::engine_scope::JsReceiverBindings,
    pub ts_property_receiver_types: BTreeMap<(usize, String), Option<PropertyReceiverType>>,
    /// TypeScript local callables and returned factory methods (Graphify
    /// 0.9.123, #5593).
    pub ts_scopes: TsCallableScopes<'t>,
    /// TypeScript: the rebound (scope, name) pairs of the file, computed on
    /// first use (Graphify 0.9.124, #5614).
    pub ts_rebound_aliases: Option<BTreeSet<(Option<usize>, String)>>,
    /// TypeScript calls through destructured methods (Graphify 0.9.124,
    /// #5612): the file's destructured names and the potential writes to
    /// them (computed on first use), per `(block, name)` the binding read,
    /// and per merged-interface member node its owner id and member name.
    pub ts_destructuring: Option<(BTreeSet<String>, super::engine_scope::TsAliasWrites<'t>)>,
    pub ts_destructured_methods: BTreeMap<(usize, String), Option<DestructuredMethod>>,
    pub ts_merged_methods: BTreeMap<usize, (String, String)>,
    /// JS/TS: names an import binds to a module outside the corpus
    /// (`_js_external_import_names`), computed on first use.
    pub js_external_imports: Option<BTreeSet<String>>,
    /// Python: the names each function's or class's own import statements
    /// bind, by its node id (`_PYTHON_LOCAL_IMPORT_CACHE`).
    pub python_local_import_memo: RefCell<BTreeMap<usize, Rc<BTreeSet<String>>>>,
    /// Classes in the order their member field table was first opened, the
    /// order `member_field_tables` lists them (upstream dict order).
    pub field_order: Vec<String>,
    /// Java static field types per class, in first-opened order
    /// (`java_static_field_types`, Graphify 0.9.108, #5149).
    pub java_static_fields: Vec<(String, Table)>,
    /// Swift: method names under each type name in the file (Graphify
    /// 0.9.109).
    pub swift_methods_by_owner: Option<BTreeMap<String, BTreeSet<String>>>,
    /// Kotlin: this file's types by label, `(owner, method name)` -> method
    /// and how many callables share each name, built at the first member
    /// call (Graphify 0.9.114).
    #[allow(clippy::type_complexity)]
    pub kotlin_tables: Option<(
        BTreeMap<String, Vec<String>>,
        BTreeMap<(String, String), String>,
        BTreeMap<String, usize>,
    )>,
    /// Python names rebound at module scope, with and without comprehension
    /// targets (`[with, without]`), read at the first `Cls().m()`
    /// (Graphify 0.9.129, #5927).
    pub python_module_rebound: [Option<BTreeSet<String>>; 2],
    /// Kotlin: each method's owner by its `method` edge (the first wins),
    /// built at the first function reference (Graphify 0.9.129, #5926).
    pub kotlin_method_owner: Option<BTreeMap<String, String>>,
    /// Kotlin: top-level `typealias Name = Type` -> `Type`, unqualified
    /// targets only (Graphify 0.9.131, #6106).
    pub kotlin_aliases: BTreeMap<String, String>,
    /// Kotlin: this file's top-level `object`s, each type's written
    /// supertypes by its path, and each extension function's receiver types
    /// (Graphify 0.9.133, #6234).
    pub kotlin_file_objects: BTreeSet<String>,
    pub kotlin_type_bases: BTreeMap<String, BTreeSet<String>>,
    pub kotlin_extensions: BTreeMap<String, BTreeSet<String>>,
    /// Kotlin: the nodes of `object : T { ... }` literals (Graphify 0.9.133,
    /// #6235).
    pub kotlin_anonymous_owners: BTreeSet<String>,
    /// Kotlin: each top-level type of this file, and whether it is a `fun
    /// interface` (Graphify 0.9.133, #6237).
    pub kotlin_local_types: BTreeMap<String, bool>,
    /// Kotlin: method -> the type it returns (aliases followed; an
    /// expression body returning `this` names its owner) and the methods
    /// that share an owner and name, built at the first receiver-call
    /// check (Graphify 0.9.131, #6106).
    #[allow(clippy::type_complexity)]
    pub kotlin_returns: Option<(BTreeMap<String, String>, BTreeSet<String>)>,
    /// Kotlin: a factory call (by node id) already settled by the call it
    /// receives (`active()` in `active().value()`); `None` drops it.
    pub kotlin_factory_targets: std::collections::HashMap<usize, Option<String>>,
    /// #4334: the id of the file's bare stem (`widget` for `pkg/widget.py`)
    /// and the stub a forward reference minted with it -> the same-named
    /// class's local id, settled after the walk.
    pub stem_id: String,
    pub stem_forward_refs: Table,
    /// Java: every field name each class declares, typed or not (0.9.88).
    pub java_field_names: BTreeMap<String, BTreeSet<String>>,
    /// Java: per class, the field names up its chain (memo for the call
    /// walk, Graphify 0.9.110).
    pub java_owner_fields: BTreeMap<String, BTreeSet<String>>,
    /// Java: method id -> the return type all its overloads declare.
    pub java_returns: Table,
    /// Java: per caller, the names a receiver can be without being an
    /// inherited field (`_java_bound_names` and the class's own fields).
    pub java_bound: BTreeMap<String, BTreeSet<String>>,
    /// A type's path within its namespace or package, enclosing types first
    /// (`` Outer`1.Inner ``), by type id (Graphify 0.9.110, #5185).
    pub type_paths: BTreeMap<String, String>,
    /// Java: the file's package and imports, the context a type name is
    /// resolved in (Graphify 0.9.110, #5185).
    pub java_package: String,
    pub java_imports: Vec<String>,
    /// C#: class id -> method name -> `[return type, type-param count]` per
    /// overload, exported as `csharp_returns` (#4266); insertion order.
    pub csharp_returns: serde_json::Map<String, Value>,
    /// Lexical-call languages (0.9.83): the class around each class
    /// (empty when two nested classes of one name share a node) and each
    /// class's supertypes.
    pub class_parent: Table,
    pub lexical_bases: BTreeMap<String, Vec<String>>,
    /// Scala: the scopes a receiver's type is read from, and the file's types
    /// and methods (Graphify 0.9.134, #6338).
    pub(crate) scala_scopes: Option<super::scala_scopes::ScalaScopes<'t, 'a>>,
    pub(crate) scala_members: super::scala_scopes::ScalaMembers,
    /// Python: per function, `name -> class` of typed parameters and locals;
    /// per class, `self.X -> class` (0.9.80).
    pub python_var_types: BTreeMap<String, PythonBindings>,
    pub python_attr_types: BTreeMap<String, PythonBindings>,
    /// Python: per function, locals bound to a member-call result, by that
    /// call's byte span (Graphify 0.9.96).
    pub python_factory_bindings: BTreeMap<String, PythonFactories>,
    /// C#: plain method id -> `(signature, id, metadata)` of the overloads of
    /// one name on one type, in declaration order (0.9.95, #4584).
    pub csharp_overloads: BTreeMap<String, Vec<(String, String, Value)>>,
    /// Kotlin: method id -> parameter names, types and which lack a default
    /// (Graphify 0.9.132, #6118); its overloads share `csharp_overloads`.
    pub kotlin_params: BTreeMap<String, KotlinParams>,
    /// C#: every member's plain id (a constructor's id must not take one),
    /// the signatures of each plain constructor id, and the `new X(...)` and
    /// `: base(...)` / `: this(...)` records for the constructor pass
    /// (Graphify 0.9.104, #5054).
    pub csharp_member_ids: BTreeSet<String>,
    pub csharp_ctor_overloads: BTreeMap<String, BTreeSet<String>>,
    /// C#: the signatures of each plain indexer id (`this[]`).
    pub csharp_indexer_overloads: BTreeMap<String, BTreeSet<String>>,
    pub csharp_ctor_records: Vec<Value>,
    /// JS/TS: the enclosing scope of each `contains` target (a factory
    /// object `const store = {}` inside `makeStore()`), so `store.get()`
    /// inside `store.set = ...` is a sibling call (0.9.94, #4598).
    pub js_factory_scope: Table,
    /// Python: caller -> the parameters pytest may fill with a fixture (tests
    /// and fixtures in test modules and `conftest.py`, 0.9.92, #4332).
    pub python_fixture_params: BTreeMap<String, BTreeSet<String>>,
    /// JS/TS: class body -> member names grouped by the id they would get,
    /// filled on first use (0.9.92, #4475).
    pub js_member_groups: BTreeMap<(String, usize, usize), BTreeMap<String, BTreeSet<String>>>,
}
// Scoped thread-local state replaces `_safe_extract(..., scan_root=root)`:
// `extract_file` enters the corpus root for each file so the Python import
// handler resolves absolute imports against it. Direct extraction of one file
// has none and falls back to the file's own directory, as upstream does.
thread_local! { static SCAN_ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) }; }
pub struct ScanRootGuard(Option<PathBuf>);
impl Drop for ScanRootGuard {
    fn drop(&mut self) {
        SCAN_ROOT.with(|root| *root.borrow_mut() = self.0.take());
    }
}
pub fn enter_scan_root(root: Option<&Path>) -> ScanRootGuard {
    ScanRootGuard(SCAN_ROOT.with(|old| old.replace(root.map(Path::to_path_buf))))
}
/// This thread's scan root ([`enter_scan_root`]).
pub(crate) fn active_scan_root() -> Option<PathBuf> {
    SCAN_ROOT.with(|root| root.borrow().clone())
}
impl<'a, 't> Engine<'a, 't> {
    /// `ts_import_alias_at` (Graphify 0.9.124, #5614): the imported local
    /// name a call of `name` reaches through the scoped `const name =
    /// imported` of `binding`, when the alias is declared before the call,
    /// `imported` is bound by no enclosing scope (a module import), and
    /// neither is ever rebound.
    pub fn ts_import_alias_at(
        &mut self,
        binding: Node<'t>,
        name: &str,
        call: Node<'t>,
    ) -> Option<String> {
        let initializer = ts_import_alias_initializer(binding, name, self.source)?;
        if initializer.end_byte() > call.start_byte() {
            return None;
        }
        let imported = read_text(initializer, self.source);
        if self
            .ts_property_receiver_bindings
            .binding_scope(initializer, &imported, self.source)
            .is_some()
        {
            return None;
        }
        if self.ts_rebound_aliases.is_none() {
            let mut root = call;
            while let Some(p) = root.parent() {
                root = p;
            }
            self.ts_rebound_aliases = Some(ts_rebound_aliases(
                root,
                self.source,
                &mut self.ts_property_receiver_bindings,
            ));
        }
        let rebound = self.ts_rebound_aliases.as_ref()?;
        if rebound.contains(&(Some(binding.id()), name.to_string()))
            || rebound.contains(&(None, imported.clone()))
        {
            return None;
        }
        Some(imported)
    }
    /// `ts_local_alias_at` (Graphify 0.9.125, 3532f01e): the module-level
    /// function a call of `name` reaches through the scoped `const name =
    /// localFn` of `binding`, when the alias is declared before the call,
    /// `localFn` binds in the module scope itself (not a shadow in a nested
    /// block, nor an import), exactly one module-level function declaration
    /// bears it, and neither name is ever rebound.
    pub fn ts_local_alias_at(
        &mut self,
        binding: Node<'t>,
        name: &str,
        call: Node<'t>,
    ) -> Option<String> {
        let initializer = ts_import_alias_initializer(binding, name, self.source)?;
        if initializer.end_byte() > call.start_byte() {
            return None;
        }
        let target = read_text(initializer, self.source);
        let scope =
            self.ts_property_receiver_bindings
                .binding_scope(initializer, &target, self.source)?;
        let mut root = call;
        while let Some(p) = root.parent() {
            root = p;
        }
        if (scope.start_byte(), scope.end_byte()) != (root.start_byte(), root.end_byte())
            || !ts_module_function_name(root, &target, self.source)
        {
            return None;
        }
        if self.ts_rebound_aliases.is_none() {
            self.ts_rebound_aliases = Some(ts_rebound_aliases(
                root,
                self.source,
                &mut self.ts_property_receiver_bindings,
            ));
        }
        let rebound = self.ts_rebound_aliases.as_ref()?;
        if rebound.contains(&(Some(binding.id()), name.to_string()))
            || rebound.contains(&(Some(scope.id()), target.clone()))
            || rebound.contains(&(None, target.clone()))
        {
            return None;
        }
        Some(target)
    }
    pub fn is(&self, lang: &str) -> bool {
        // `ts_module == format!("tree_sitter_{lang}")` without allocating:
        // this runs for every syntax node.
        self.config.ts_module.strip_prefix("tree_sitter_") == Some(lang)
    }
    /// The local names the file binds to external (package) imports,
    /// read once per file from the tree `node` belongs to.
    pub fn js_external_imports_of(&mut self, node: Node<'_>) -> &BTreeSet<String> {
        if self.js_external_imports.is_none() {
            let mut root = node;
            while let Some(p) = root.parent() {
                root = p;
            }
            self.js_external_imports =
                Some(js_external_import_names(root, self.source, &self.path));
        }
        self.js_external_imports.as_ref().unwrap()
    }
    pub fn js(&self) -> bool {
        self.is("javascript") || self.is("typescript")
    }
    /// TypeScript: the `[type, imported]` a receiver identifier holds when
    /// it is a `const alias = parameter.property` of a typed parameter
    /// (Graphify 0.9.122, a6f205d2, #5529). Both scope indexes must find a
    /// statement block binding it; the use must follow the alias, and the
    /// type must not be an import from outside the corpus.
    pub fn ts_property_receiver_at(
        &mut self,
        ident: Node<'t>,
        name: &str,
    ) -> Option<(String, bool)> {
        let block = self
            .js_receiver_bindings
            .binding_scope(ident, name, self.source)?;
        if block.kind_name() != "statement_block" {
            return None;
        }
        let block = self
            .ts_property_receiver_bindings
            .binding_scope(ident, name, self.source)?;
        if block.kind_name() != "statement_block" {
            return None;
        }
        let key = (block.id(), name.to_string());
        if !self.ts_property_receiver_types.contains_key(&key) {
            let mut root = ident;
            while let Some(p) = root.parent() {
                root = p;
            }
            let declaration_file = [".d.ts", ".d.mts", ".d.cts"]
                .iter()
                .any(|s| self.path.ends_with(s));
            if self.ts_readonly_bindings.is_none() {
                self.ts_readonly_bindings = Some(super::engine_scope::ts_readonly_binding_scopes(
                    root,
                    self.source,
                    &self.config.class_types,
                    declaration_file,
                ));
            }
            let source = self.source;
            let readonly = self.ts_readonly_bindings.as_ref().unwrap();
            let class_types = &self.config.class_types;
            let hit = super::engine_scope::ts_property_receiver_type(
                block,
                name,
                source,
                &mut self.ts_property_receiver_bindings,
                &|body| {
                    !(body.parent().is_some_and(|p| p.kind() == "type_arguments")
                        && super::engine_scope::ts_has_readonly_binding(
                            body,
                            source,
                            declaration_file,
                            readonly,
                        ))
                },
                &|kind| class_types.contains(kind),
            );
            self.ts_property_receiver_types.insert(key.clone(), hit);
        }
        let (end, type_name, imported) = self.ts_property_receiver_types[&key].clone()?;
        if ident.start_byte() < end {
            return None;
        }
        if self.js_external_imports_of(ident).contains(&type_name) {
            return None;
        }
        Some((type_name, imported))
    }
    fn ts_declaration_file(&self) -> bool {
        [".d.ts", ".d.mts", ".d.cts"]
            .iter()
            .any(|s| self.path.ends_with(s))
    }
    /// Build the `Readonly` (and with `pick`, the `Pick`) binding indexes
    /// of this file once.
    fn ts_utility_bindings(&mut self, node: Node<'t>, pick: bool) {
        let mut root = node;
        while let Some(p) = root.parent() {
            root = p;
        }
        let declaration_file = self.ts_declaration_file();
        if self.ts_readonly_bindings.is_none() {
            self.ts_readonly_bindings = Some(super::engine_scope::ts_readonly_binding_scopes(
                root,
                self.source,
                &self.config.class_types,
                declaration_file,
            ));
        }
        if pick && self.ts_pick_bindings.is_none() {
            self.ts_pick_bindings = Some(super::engine_scope::ts_type_binding_scopes(
                root,
                self.source,
                &self.config.class_types,
                declaration_file,
                "Pick",
            ));
        }
    }
    /// `ts_indexed_callable_property` (Graphify 0.9.124, a15de948, #5604):
    /// a TypeScript property typed through same-file indexed access to a
    /// callable member, with the Readonly shadowing of
    /// `ts_object_literal_type`.
    pub fn ts_indexed_callable_property(&mut self, member: Node<'t>) -> bool {
        if !self.is("typescript") || member.kind_name() != "property_signature" {
            return false;
        }
        self.ts_utility_bindings(member, false);
        let declaration_file = self.ts_declaration_file();
        let source = self.source;
        let readonly = self.ts_readonly_bindings.as_ref().unwrap();
        let class_types = &self.config.class_types;
        let object_literal_type = |value: Node<'t>| {
            super::engine_scope::ts_object_literal_type(value, source).filter(|body| {
                !(body.parent().is_some_and(|p| p.kind() == "type_arguments")
                    && super::engine_scope::ts_has_readonly_binding(
                        *body,
                        source,
                        declaration_file,
                        readonly,
                    ))
            })
        };
        super::ts_indexed::ts_indexed_callable_property(
            member,
            &super::ts_indexed::Lookup {
                source,
                object_literal_type: &object_literal_type,
                class_types: &|kind| class_types.contains(kind),
            },
        )
    }
    /// `_ts_property_shape` of a declaration or annotation node, with the
    /// Readonly shadowing of `ts_object_literal_type` (Graphify 0.9.123,
    /// 809666e5).
    pub fn ts_property_shape(&mut self, node: Option<Node<'t>>) -> Option<Value> {
        let node = node?;
        self.ts_utility_bindings(node, false);
        let declaration_file = self.ts_declaration_file();
        let source = self.source;
        let readonly = self.ts_readonly_bindings.as_ref().unwrap();
        let class_types = &self.config.class_types;
        super::engine_scope::ts_property_shape(
            Some(node),
            source,
            &|body| {
                !(body.parent().is_some_and(|p| p.kind() == "type_arguments")
                    && super::engine_scope::ts_has_readonly_binding(
                        body,
                        source,
                        declaration_file,
                        readonly,
                    ))
            },
            &|kind| class_types.contains(kind),
            0,
        )
    }
    /// The extractor's `ts_object_literal_type`: the object type `value`
    /// holds, unless it is the argument of a shadowed `Readonly`.
    pub fn ts_object_literal_body(&mut self, value: Node<'t>) -> Option<Node<'t>> {
        self.ts_utility_bindings(value, false);
        let declaration_file = self.ts_declaration_file();
        let source = self.source;
        let readonly = self.ts_readonly_bindings.as_ref().unwrap();
        super::engine_scope::ts_object_literal_type(value, source).filter(|body| {
            !(body.parent().is_some_and(|p| p.kind() == "type_arguments")
                && super::engine_scope::ts_has_readonly_binding(
                    *body,
                    source,
                    declaration_file,
                    readonly,
                ))
        })
    }
    /// The `(end byte, member, type, imported)` of a call of `name` through
    /// a `const { name } = param` destructuring in `block` (Graphify
    /// 0.9.124, #5612).
    pub fn ts_destructured_method_at(
        &mut self,
        block: Node<'t>,
        name: &str,
    ) -> Option<DestructuredMethod> {
        let key = (block.id(), name.to_string());
        if !self.ts_destructured_methods.contains_key(&key) {
            let source = self.source;
            let class_types = &self.config.class_types;
            let writes = &self.ts_destructuring.as_ref()?.1;
            let hit = super::engine_scope::ts_destructured_call_binding(
                block,
                name,
                source,
                &mut self.ts_property_receiver_bindings,
                writes,
                &|kind| class_types.contains(kind),
            );
            self.ts_destructured_methods.insert(key.clone(), hit);
        }
        self.ts_destructured_methods[&key].clone()
    }
    /// `ts_direct_property_receiver` (Graphify 0.9.123, 809666e5, #5585):
    /// `[shape, [[property, asserted], ...]]` for a call receiver
    /// `param.a.b` whose base is an explicitly typed parameter; an
    /// unshadowed `Pick` of literal keys keeps only the picked first hop.
    pub fn ts_direct_property_receiver(
        &mut self,
        receiver: Node<'t>,
        guarded: bool,
    ) -> Option<Value> {
        let (ident, path) =
            super::engine_scope::ts_receiver_property_path(receiver, self.source, guarded)?;
        let mut annotation = super::engine_scope::ts_parameter_annotation(
            ident,
            self.source,
            &mut self.ts_property_receiver_bindings,
        );
        if let Some(a) = annotation.filter(|a| a.kind_name() == "generic_type")
            && a.child_by_field_name("name").is_some_and(|n| {
                n.kind_name() == "type_identifier" && read_text(n, self.source) == "Pick"
            })
        {
            self.ts_utility_bindings(a, true);
            if super::engine_scope::ts_has_readonly_binding(
                a,
                self.source,
                self.ts_declaration_file(),
                self.ts_pick_bindings.as_ref().unwrap(),
            ) {
                return None;
            }
            annotation = super::engine_scope::ts_pick_property(a, &path[0].0, self.source);
        }
        let shape = self.ts_property_shape(annotation)?;
        Some(json!([
            shape,
            path.iter()
                .map(|(name, asserted)| json!([name, asserted]))
                .collect::<Vec<_>>()
        ]))
    }
    /// Languages whose `self`/`this` member calls bind through
    /// [`Engine::self_call_target`] (0.9.75 `_SELF_CALL_LANGUAGES`; PHP since
    /// 0.9.77 for builtin-named `$this->m()` calls).
    pub fn self_call_language(&self) -> bool {
        self.is("python") || self.js() || self.is("swift") || self.is("ruby") || self.is("php")
    }
    /// In-file target of `self.m()` / `cls.m()` / `super().m()` (Python),
    /// `this.m()` / `super.m()` (JS/TS), `self.m()` / bare `m()` /
    /// `super.m()` (Swift) and self-sends (Ruby), else None.
    ///
    /// The lookup starts at the caller's enclosing class (skipped for
    /// `super`) and walks its in-file bases one level at a time, nearest
    /// first; two hits on one level are a multiple-inheritance tie and bind
    /// nothing. A method of a class outside that chain is never the target,
    /// while a file-wide hit that is not a method still binds. With
    /// `walk_bases` false (JS/TS, whose `extends` edges come later) an
    /// inherited `this.m()` keeps the plain lookup and `super.m()` fails
    /// closed. `require_method_owner` (PHP builtin-named `$this->m()`, 0.9.77)
    /// refuses the file-wide fallback when the caller has no owning class.
    pub fn self_call_target(
        &self,
        caller: &str,
        callee: &str,
        receiver: &str,
        walk_bases: bool,
        require_method_owner: bool,
    ) -> Option<String> {
        self.self_call_target_among(
            caller,
            callee,
            receiver,
            walk_bases,
            require_method_owner,
            |_| true,
        )
    }
    /// [`Engine::self_call_target`] over the methods `among` accepts.
    fn self_call_target_among(
        &self,
        caller: &str,
        callee: &str,
        receiver: &str,
        walk_bases: bool,
        require_method_owner: bool,
        among: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let mut scope = Some(caller.to_string());
        let mut climbed = BTreeSet::new();
        while let Some(s) = scope.as_ref() {
            if self.method_owner.contains_key(s) || !climbed.insert(s.clone()) {
                break;
            }
            scope = self.parents.get(s).cloned();
        }
        let fallback = self.labels.get(callee).cloned();
        let Some(owner) = scope.and_then(|s| self.method_owner.get(&s).cloned()) else {
            // `super.m()` never means a file-wide namesake (Graphify 0.9.133,
            // #6238).
            return if require_method_owner || receiver == "super" {
                None
            } else {
                fallback
            };
        };
        let mut level = vec![owner];
        let mut seen = BTreeSet::new();
        let mut skip_own = receiver == "super";
        while !level.is_empty() {
            seen.extend(level.iter().cloned());
            if !skip_own {
                let hits: BTreeSet<&String> = level
                    .iter()
                    .filter_map(|c| self.methods_by_owner.get(&(c.clone(), callee.to_string())))
                    .filter(|id| among(id))
                    .collect();
                if !hits.is_empty() {
                    return if hits.len() == 1 {
                        hits.into_iter().next().cloned()
                    } else {
                        None
                    };
                }
            }
            if !walk_bases {
                return if skip_own { None } else { fallback };
            }
            skip_own = false;
            level = next_bases(&self.local_bases, &level, &seen);
        }
        fallback.filter(|f| receiver != "super" && !self.method_owner.contains_key(f))
    }
    /// Whether every Ruby definition behind the method `id` is an instance
    /// method.
    fn ruby_instance_only(&self, id: &str) -> bool {
        self.ruby_kinds
            .get(id)
            .is_some_and(|kinds| kinds.iter().all(|kind| kind == "instance"))
    }
    /// The singleton method `self.class.m()` names in an instance method
    /// (Graphify 0.9.134, #6319): the receiver is the caller's own class, so
    /// only its singleton methods, own or inherited, can be meant. An
    /// instance `m` is skipped, so that it cannot hide an inherited singleton
    /// `m`; a name a class declares both ways stays in: its one node stands
    /// for the singleton method too, as for `Klass.m()`.
    pub fn ruby_self_class_target(&self, caller: &str, callee: &str) -> Option<String> {
        if !self.ruby_instance_only(caller) {
            return None;
        }
        self.self_call_target_among(caller, callee, "self", true, false, |id| {
            !self.ruby_instance_only(id)
        })
        .filter(|own| {
            self.ruby_kinds
                .get(own)
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "singleton"))
        })
    }
    pub fn text(&self, n: Node<'_>) -> String {
        read_text(n, self.source)
    }
    /// `csharp_add_constructor` (Graphify 0.9.104, #5054): mint the node for
    /// one C# constructor and own it from its type. The id is the one a
    /// method named after the type would get, so the first declared
    /// constructor keeps it and each other signature is salted like a method
    /// overload; a member spelled like the type in another case already owns
    /// that id, and the constructor takes a salted one. A static constructor
    /// is its own signature.
    pub fn csharp_add_constructor(
        &mut self,
        type_id: &str,
        type_name: &str,
        decl: Node<'_>,
        params: Option<Node<'_>>,
        line: usize,
        is_static: bool,
    ) -> String {
        use sha1::Digest;
        let (mut signature, mut meta) =
            super::engine_types::csharp_signature_of(decl, self.source, params);
        if is_static {
            (signature, meta) = ("static".into(), json!({"arity": 0}));
        }
        let mut base = make_id([type_id, type_name]);
        if self.csharp_member_ids.contains(&base) {
            let salt = format!("{:x}", sha1::Sha1::digest(b".ctor"));
            base = make_id([base.as_str(), &salt[..6]]);
        }
        let group = self.csharp_ctor_overloads.entry(base.clone()).or_default();
        let known = group.contains(&signature);
        let mut id = base.clone();
        if !group.is_empty() && !known {
            let salt = format!("{:x}", sha1::Sha1::digest(signature.as_bytes()));
            id = make_id([base.as_str(), &salt[..6]]);
        }
        meta["signature"] = json!(signature);
        meta["kind"] = json!("constructor");
        let fresh = !self.seen.contains(&id);
        self.add_node(&id, &format!(".{type_name}()"), line, None, meta);
        if !known && fresh {
            self.csharp_ctor_overloads
                .entry(base)
                .or_default()
                .insert(signature);
        }
        self.edge(type_id, &id, "method", line, None, Value::Null);
        id
    }
    /// `csharp_queue_member_bodies` (Graphify 0.9.104, #5056): walk a C#
    /// property's or indexer's accessor bodies as its calls. `get { ... }` /
    /// `set => ...` and an expression body (`int P => F();`) run code like a
    /// method; an auto-accessor and an initializer have no body here. The
    /// declaration is the scope, so an indexer's parameters type receivers in
    /// every accessor.
    pub fn csharp_queue_member_bodies(&mut self, member: &str, decl: Node<'t>, class: &str) {
        let mut bodies = vec![];
        if let Some(accessors) = decl.child_by_field_name("accessors") {
            for accessor in super::engine_types::children(accessors) {
                if accessor.kind() == "accessor_declaration"
                    && let Some(body) = accessor.child_by_field_name("body")
                {
                    bodies.push(body);
                }
            }
        }
        if let Some(value) = decl.child_by_field_name("value")
            && value.kind() == "arrow_expression_clause"
        {
            bodies.push(value);
        }
        for body in bodies {
            self.method_scopes.insert(body.id(), (decl, class.into()));
            self.bodies.push((member.into(), body));
        }
    }
    pub fn add_node(
        &mut self,
        id: &str,
        label: &str,
        line: usize,
        kind: Option<&str>,
        mut meta: Value,
    ) {
        if !self.seen.insert(id.into()) {
            return;
        }
        if !meta.is_object() {
            meta = json!({});
        }
        if !self.namespace.is_empty() {
            meta.as_object_mut()
                .unwrap()
                .entry("namespace")
                .or_insert(json!(self.namespace.join(".")));
        }
        if !self.scopes.is_empty() && kind != Some("namespace") {
            meta.as_object_mut()
                .unwrap()
                .entry("scope_chain")
                .or_insert(json!(self.scopes));
        }
        let mut n = json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")});
        if let Some(k) = kind {
            n["type"] = json!(k);
        }
        if meta.as_object().is_some_and(|m| !m.is_empty()) {
            n["metadata"] = Value::Object(crate::security::sanitize_metadata(Some(&meta)));
        }
        self.nodes.push(n);
    }
    pub fn edge(
        &mut self,
        src: &str,
        tgt: &str,
        rel: &str,
        line: usize,
        context: Option<&str>,
        meta: Value,
    ) {
        let mut e = json!({"source":src,"target":tgt,"relation":rel,"confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{line}"),"weight":1.0});
        if let Some(c) = context.filter(|s| !s.is_empty()) {
            e["context"] = json!(c);
        }
        if meta.as_object().is_some_and(|m| !m.is_empty()) {
            e["metadata"] = Value::Object(crate::security::sanitize_metadata(Some(&meta)));
        }
        self.edges.push(e);
    }
    /// `decl_registry.resolve`: the unique id of a declaration that would use
    /// `nid` (Graphify 0.9.98, #4854).
    pub fn decl_id(&mut self, nid: &str, name: &str, kind: &str) -> String {
        let seen = &self.seen;
        self.decl.resolve(nid, name, kind, |id| seen.contains(id))
    }
    /// One identity per id; two that disagree make it unknown (Graphify
    /// 0.9.101).
    /// Append a `_cpp_member_record` to the node `id` (Graphify 0.9.106).
    pub fn push_cpp_member_record(&mut self, id: &str, record: Value) {
        if let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == id) {
            match node
                .get_mut("_cpp_member_records")
                .and_then(Value::as_array_mut)
            {
                Some(records) => records.push(record),
                None => node["_cpp_member_records"] = json!([record]),
            }
        }
    }
    pub fn note_cpp_qualified(&mut self, id: &str, qualified: String) {
        let kept = match self.cpp_qualified.get(id) {
            Some(previous) if *previous != qualified => String::new(),
            _ => qualified,
        };
        self.cpp_qualified.insert(id.to_string(), kept);
    }
    pub fn ensure(&mut self, name: &str, origin: bool) -> String {
        // A name the file declares once binds that declaration (Graphify
        // 0.9.98, #4854).
        if let Some(declared) = self.decl.lookup(name) {
            return declared;
        }
        let mut local = make_id([self.stem.as_str(), self.namespace.join(".").as_str(), name]);
        if self.is("c_sharp") {
            local = python_underscore_salted_nid(&local, name, &self.csharp_type_groups);
        } else if self.is("python") {
            // A salted module-level class (0.9.92, #2810).
            local = python_underscore_salted_nid(&local, name, &self.underscore);
        }
        // Never the file's own id for a reference (#4854).
        if self.seen.contains(&local) && local != self.file {
            return local;
        }
        let id = make_id([name]);
        if origin && id == self.stem_id {
            // #4334: `Widget` in widget.py slugs to the file-stem id, so the
            // stub can swallow the file node. Decided after the walk.
            self.stem_forward_refs
                .insert(id.clone(), make_id([self.stem.as_str(), name]));
        }
        if self.seen.insert(id.clone()) {
            let mut n = json!({"id":id,"label":name,"file_type":"code","source_file":"","source_location":""});
            if origin {
                n["origin_file"] = json!(self.path);
            }
            self.nodes.push(n);
        }
        id
    }
    /// `python_annotation_target` (Graphify 0.9.133, #6176): the node a type
    /// name `written` in an annotation at `at` stands for. A name qualified
    /// by an imported module is a stub of its own that remembers the module:
    /// two modules can supply one type name in a single signature, and an
    /// external module's never binds to a project class.
    pub fn python_annotation_target(&mut self, written: &str, at: Node<'_>) -> String {
        let source = self.source;
        let (modules, replacements) = self.python_annotations.get_or_insert_with(|| {
            let mut root = at;
            while let Some(p) = root.parent() {
                root = p;
            }
            python_annotation_bindings(root, source)
        });
        let written = if written.contains('.') {
            written
        } else {
            replacements.get(written).map_or(written, String::as_str)
        };
        let Some((qualifier, name)) = written.rsplit_once('.') else {
            let written = written.to_string();
            return self.ensure(&written, true);
        };
        let name = name.to_string();
        let (head, rest) = match qualifier.split_once('.') {
            Some((head, rest)) => (head, format!(".{rest}")),
            None => (qualifier, String::new()),
        };
        let Some(module) = modules.get(head).map(|module| format!("{module}{rest}")) else {
            return self.ensure(&name, true);
        };
        use sha1::Digest;
        let digest = format!(
            "{:x}",
            sha1::Sha1::digest(format!("{module}.{name}").as_bytes())
        );
        let id = make_id([
            "python_qualified",
            module.as_str(),
            name.as_str(),
            &digest[..8],
        ]);
        if self.seen.insert(id.clone()) {
            self.nodes.push(
                json!({"id":id,"label":name,"file_type":"code","source_file":"",
                "source_location":"","origin_file":self.path,"_python_annotation_module":module}),
            );
        }
        id
    }
    /// A `std::`-qualified C++ type is the standard library's, not a name
    /// this file or the corpus declares: its own stub (`std_<name>`,
    /// `_cpp_std`), which the rewire skips, so a project `seconds` never
    /// captures `std::chrono::seconds` (Graphify 0.9.112, #5219). The label
    /// stays the tail.
    pub fn ensure_cpp_std(&mut self, name: &str) -> String {
        let id = make_id(["std", name]);
        if self.seen.insert(id.clone()) {
            self.nodes.push(
                json!({"id":id,"label":name,"file_type":"code","source_file":"",
                "source_location":"","origin_file":self.path,"_cpp_std":true}),
            );
        }
        id
    }
    /// A C++ type written with a project qualifier (`Clock::duration`,
    /// `_CppQualifiedName`, Graphify 0.9.127, #5219). A qualifier that is a
    /// namespace alias of this file is expanded first (`std` then means the
    /// standard library's stub). A local declaration of the same tail under
    /// another qualifier is not this type. Not declared here: a stub of its
    /// own remembering the qualifier, so the rewire binds it only to
    /// `...::Clock::duration`. The slug alone folds `::`, `_` and case, so a
    /// digest of the exact written path keeps each qualified name apart.
    pub fn ensure_cpp_qualified(&mut self, name: &str, qualifier: &str, at: Node<'_>) -> String {
        if self.cpp_namespace_aliases.is_none() {
            let mut root = at;
            while let Some(p) = root.parent() {
                root = p;
            }
            self.cpp_namespace_aliases = Some(cpp_namespace_aliases(root, self.source));
        }
        let expanded = cpp_expand_namespace_alias(
            qualifier,
            self.cpp_namespace_aliases
                .as_ref()
                .expect("aliases read above"),
        );
        if expanded == "std" || expanded.starts_with("std::") {
            return self.ensure_cpp_std(name);
        }
        if let Some(declared) = self.decl.lookup(name) {
            let known = self.cpp_qualified.get(&declared).filter(|q| !q.is_empty());
            if known.is_none_or(|q| cpp_qualified_matches(q, &expanded, name)) {
                return declared;
            }
        }
        use sha1::Digest;
        let exact = format!("{expanded}::{name}");
        let digest = format!("{:x}", sha1::Sha1::digest(exact.as_bytes()));
        let id = make_id([
            "cpp_qualified",
            expanded.replace("::", "_").as_str(),
            name,
            &digest[..8],
        ]);
        if self.seen.insert(id.clone()) {
            self.nodes.push(
                json!({"id":id,"label":name,"file_type":"code","source_file":"",
                "source_location":"","origin_file":self.path,"_cpp_qualifier":expanded}),
            );
        }
        id
    }
    /// #4334: a forward reference to a class defined later in this file whose
    /// id equals the file stem's resolves to that class, and the sourceless
    /// stub goes. Anything else keeps the stub for the cross-file rewire.
    pub fn settle_stem_forward_refs(&mut self) {
        for (stub, local) in std::mem::take(&mut self.stem_forward_refs) {
            if !self.classes.contains(&local) {
                continue;
            }
            for e in &mut self.edges {
                if e["target"] == stub.as_str() {
                    e["target"] = json!(local);
                }
            }
            self.nodes
                .retain(|n| !(n["id"] == stub.as_str() && n["source_file"] == ""));
            self.seen.remove(&stub);
        }
    }
    pub fn name(&self, n: Node<'_>) -> Option<String> {
        n.child_by_field_name(&self.config.name_field)
            .or_else(|| {
                children(n).into_iter().find(|c| {
                    self.config
                        .name_fallback_child_types
                        .iter()
                        .any(|t| t == c.kind_name())
                })
            })
            .map(|n| self.text(n))
    }
    pub fn refs(
        &mut self,
        owner: &str,
        n: Option<Node<'t>>,
        line: usize,
        context: &str,
        generic: bool,
    ) {
        self.type_refs(owner, n, line, context, generic, true);
    }
    /// [`Engine::refs`] with the self-reference guard optional: upstream
    /// keeps a type argument that names the declaring type itself in C#
    /// base lists, Kotlin delegation specifiers and Swift inheritance clauses
    /// (`class ObjectDetails : IComparer<ObjectDetails>`), and skips it
    /// everywhere else.
    pub fn type_refs(
        &mut self,
        owner: &str,
        n: Option<Node<'t>>,
        line: usize,
        context: &str,
        generic: bool,
        skip_self: bool,
    ) {
        let mut refs = vec![];
        let s = self.source;
        if self.is("c_sharp") {
            let mut refs = vec![];
            csharp_collect_type_refs(n, s, generic, &mut refs, None);
            for (name, role, qualified, qualifier) in refs {
                let target = self.ensure(&name, true);
                if !skip_self || target != owner {
                    let ctx = if role == "generic_arg" {
                        "generic_arg"
                    } else {
                        context
                    };
                    let mut m = json!({"ref_token":name});
                    if qualified {
                        m["qualified"] = json!(true);
                    }
                    if !qualifier.is_empty() {
                        m["ref_qualifier"] = json!(qualifier);
                    }
                    self.edge(owner, &target, "references", line, Some(ctx), m);
                }
            }
            return;
        }
        match self.config.ts_module.as_str() {
            "tree_sitter_python" => python_collect_type_refs(n, s, generic, &mut refs),
            "tree_sitter_java" | "tree_sitter_groovy" => {
                java_collect_type_refs(n, s, generic, &mut refs, None, false)
            }
            "tree_sitter_php" => php_collect_type_refs(n, s, generic, &mut refs),
            "tree_sitter_kotlin" => kotlin_collect_type_refs(n, s, generic, &mut refs),
            "tree_sitter_swift" => swift_collect_type_refs(n, s, generic, &mut refs),
            "tree_sitter_c" => c_collect_type_refs(n, s, generic, &mut refs),
            "tree_sitter_cpp" => {
                cpp_collect_type_refs(n, s, generic, &mut refs, cpp_dialect_qualifiers(&self.path))
            }
            "tree_sitter_scala" => scala_collect_type_refs(n, s, generic, &mut refs),
            _ => {}
        }
        for (name, role) in refs {
            let (target, role) = if let Some(role) = role.strip_prefix(CPP_STD_ROLE) {
                (self.ensure_cpp_std(&name), role.to_string())
            } else if let Some((role, qualifier)) = role
                .strip_prefix(CPP_QUALIFIED_ROLE)
                .and_then(|rest| rest.split_once(':'))
            {
                let target = match n {
                    Some(at) => self.ensure_cpp_qualified(&name, qualifier, at),
                    None => self.ensure(&name, true),
                };
                (target, role.to_string())
            } else {
                (self.ensure(&name, true), role)
            };
            if !skip_self || target != owner {
                self.edge(
                    owner,
                    &target,
                    "references",
                    line,
                    Some(if role == "generic_arg" {
                        "generic_arg"
                    } else {
                        context
                    }),
                    Value::Null,
                );
            }
        }
    }
    pub fn walk(&mut self, n: Node<'t>, parent: Option<&str>) {
        let t = n.kind_name();
        let line = n.start_position().row + 1;
        if self.config.import_types.contains(t)
            || (self.is("lua")
                && t == "function_call"
                && n.child_by_field_name("name")
                    .is_some_and(|v| self.text(v) == "require"))
        {
            if let Some(import) = &self.config.import_handler
                && let Some(modules) = import(
                    n,
                    self.source,
                    &self.file,
                    &self.stem,
                    &mut self.edges,
                    &self.path,
                    Some(&self.scopes),
                    self.scan_root.as_deref(),
                )
            {
                for (id, name) in modules {
                    if self.seen.insert(id.clone()) {
                        self.nodes.push(json!({"id":id,"label":name,"file_type":"code","type":"module","source_file":self.path,"source_location":format!("L{line}")}));
                    }
                }
            }
            if t == "export_statement" && first_child(n, &["string"]).is_none() {
                for c in children(n) {
                    self.walk(c, parent);
                }
            }
            return;
        }
        if self.config.class_types.contains(t) {
            self.class(n, parent);
            return;
        }
        if self.field(n, parent) {
            return;
        }
        // An interface property typed through same-file indexed access to a
        // callable member is a method (Graphify 0.9.124, a15de948, #5604).
        if self.is("typescript")
            && t == "property_signature"
            && let Some(class) = parent.filter(|p| !p.is_empty())
            && n.parent()
                .is_some_and(|p| p.kind_name() == "interface_body")
            && self.ts_indexed_callable_property(n)
        {
            let name = n
                .child_by_field_name("name")
                .map(|m| self.text(m))
                .unwrap_or_default();
            if !name.is_empty() {
                let sanitized = self
                    .config
                    .sanitize_symbol_name_fn
                    .as_ref()
                    .map(|f| f(&name))
                    .unwrap_or_else(|| name.clone());
                if !crate::ids::normalize_id(&sanitized).is_empty() {
                    let class = class.to_string();
                    let id = self.js_member_nid_indexed(&class, n, &sanitized, false);
                    let line = n.start_position().row + 1;
                    self.add_node(&id, &format!(".{name}()"), line, None, Value::Null);
                    self.edge(&class, &id, "method", line, None, Value::Null);
                }
            }
            return;
        }
        if self.config.function_types.contains(t) {
            self.function(n, parent);
            return;
        }
        if self.extra(n, parent) {
            return;
        }
        // An explicit module-level type alias declares a type name (0.9.95,
        // #4578): a node, so annotations using it reference it instead of
        // minting a sourceless stub. The statement is then walked as usual.
        if self.is("python")
            && parent.is_none()
            && matches!(t, "type_alias_statement" | "expression_statement")
            && n.parent().is_some_and(|p| p.kind_name() == "module")
            && let Some(alias) = python_alias_name(n, self.source)
        {
            let id = python_underscore_salted_nid(
                &make_id([self.stem.as_str(), alias.as_str()]),
                &alias,
                &self.underscore,
            );
            self.add_node(&id, &alias, line, None, Value::Null);
            let file = self.file.clone();
            self.edge(&file, &id, "contains", line, None, Value::Null);
        }
        if t == "decorated_definition" {
            if self.is("python")
                && let Some(inner) = n.child_by_field_name("definition")
                && let Some(name) = self
                    .name(inner)
                    .filter(|s| !crate::ids::normalize_id(s).is_empty())
            {
                let id = if self.config.class_types.contains(inner.kind_name()) {
                    // Nested classes are qualified by their class (0.9.81, #4228).
                    match parent {
                        Some(parent) => make_id([parent, name.as_str()]),
                        None => make_id([
                            self.stem.as_str(),
                            self.namespace.join(".").as_str(),
                            name.as_str(),
                        ]),
                    }
                } else {
                    make_id([parent.unwrap_or(&self.stem), name.as_str()])
                };
                for d in children(n)
                    .into_iter()
                    .filter(|c| c.kind_name() == "decorator")
                {
                    // `@x.setter` / `@x.getter` / `@x.deleter` is the
                    // property-descriptor protocol, not a reference to a
                    // corpus symbol (0.9.88, #4380).
                    let expr = named(d).into_iter().next().map(|e| self.text(e));
                    if expr.is_some_and(|e| {
                        [".setter", ".getter", ".deleter"]
                            .iter()
                            .any(|s| e.ends_with(s))
                    }) {
                        continue;
                    }
                    if let Some(name) = decorator_name(d, self.source)
                        && !set("_PYTHON_DECORATOR_NOISE").contains(&name)
                    {
                        let target = self.ensure(&name, true);
                        if id != target {
                            self.edge(
                                &id,
                                &target,
                                "references",
                                d.start_position().row + 1,
                                Some("decorator"),
                                Value::Null,
                            );
                        }
                    }
                }
            }
            for c in children(n) {
                self.walk(c, parent);
            }
            return;
        }
        if (self.is("kotlin") && t == "companion_object")
            || t == "enum_body_declarations"
            || t == "ERROR"
        {
            for c in children(n) {
                if t == "companion_object" && c.kind_name() == "class_body" {
                    for m in children(c) {
                        self.walk(m, parent);
                    }
                } else {
                    self.walk(c, parent);
                }
            }
            return;
        }
        // A C++ template wraps its declaration without introducing a class
        // scope (Graphify 0.9.106, c848ea2a).
        if self.is("cpp") && t == "template_declaration" {
            for c in children(n) {
                self.walk(c, parent);
            }
            return;
        }
        // Ruby `private def x` / `private_class_method def self.x` pass the
        // definition as a call argument: still a member of the class body it
        // sits in (Graphify 0.9.113).
        if self.is("ruby")
            && t == "call"
            && parent.is_some()
            && n.child_by_field_name("receiver").is_none()
            && let Some(args) = n.child_by_field_name("arguments")
            && children(args)
                .iter()
                .any(|c| self.config.function_types.contains(c.kind_name()))
        {
            for c in children(n) {
                if c == args {
                    for arg in children(args) {
                        let keep = self.config.function_types.contains(arg.kind_name());
                        self.walk(arg, if keep { parent } else { None });
                    }
                } else {
                    self.walk(c, None);
                }
            }
            return;
        }
        for c in children(n) {
            self.walk(c, None);
        }
    }
    pub fn function(&mut self, n: Node<'t>, parent: Option<&str>) {
        let name = if n.kind_name() == "deinit_declaration" {
            Some("deinit".into())
        } else if n.kind_name() == "subscript_declaration" {
            Some("subscript".into())
        } else if let Some(f) = &self.config.resolve_function_name_fn {
            n.child_by_field_name("declarator")
                .and_then(|d| f(d, self.source))
        } else {
            self.name(n)
        };
        let name = match name.filter(|s| !s.is_empty()) {
            Some(name) => name,
            // PHP closures (#3409): a routing closure is named `VERB /path`;
            // any other gets an ordinal that is stable across line-only edits.
            None if self.is("php")
                && matches!(n.kind_name(), "anonymous_function" | "arrow_function") =>
            {
                php_route_name(n, self.source).unwrap_or_else(|| {
                    let count = self
                        .php_closures
                        .entry(parent.unwrap_or(&self.stem).to_string())
                        .or_default();
                    *count += 1;
                    format!("{{closure#{count}}}")
                })
            }
            None => return,
        };
        // `Box<T>::Get` defines the member of the primary template `Box`
        // when that is proven here (Graphify 0.9.106, 7d978cdf).
        let mut name = name;
        if self.is("cpp")
            && name.contains('<')
            && let Some(primary) = super::engine_cpp::cpp_primary_template_function_name(
                n,
                self.source,
                &self.cpp_classes,
            )
        {
            let qualified = cpp_qualified_name(n, &primary, self.source);
            if !qualified.is_empty()
                && self
                    .cpp_qualified
                    .get(&make_id([self.stem.as_str(), primary.as_str()]))
                    == Some(&qualified)
            {
                name = primary;
            }
        }
        let sanitized = self
            .config
            .sanitize_symbol_name_fn
            .as_ref()
            .map(|f| f(&name))
            .unwrap_or_else(|| name.clone());
        if crate::ids::normalize_id(&sanitized).is_empty() {
            return;
        }
        let line = n.start_position().row + 1;
        let mut id = make_id([parent.unwrap_or(&self.stem), &sanitized]);
        // C# overloads (0.9.95, #4584): `(plain id, signature, metadata)`.
        let mut overload = None;
        // A C# explicit interface implementation's metadata (#5193).
        let mut explicit_meta: Option<Value> = None;
        if self.is("python") {
            id = python_underscore_salted_nid(&id, &sanitized, &self.underscore);
        } else if self.is("lua") && self.underscore.contains_key(&id) {
            // `M._load` / `M.load`: the one public field keeps the plain id.
            id = underscore_salted_nid_with(
                &id,
                &sanitized.replace(':', "."),
                &self.underscore,
                &['_'],
                &[],
                Some(lua_field_leaf),
            );
        } else if self.is("c_sharp") && parent.is_some() {
            // `Put()` / `_Put()` are two C# methods (#4415).
            id = python_underscore_salted_nid(&id, &sanitized, &self.csharp_member_groups);
            if n.kind_name() == "method_declaration" {
                // Overloads shared one id, and every later one vanished into
                // the first: the first declaration keeps the plain id, each
                // other signature is salted like #3302/#4415.
                let (signature, mut meta) = csharp_method_signature(n, self.source);
                // `int IA.Get()` is reachable only through IA: never the same
                // member as a public `Get()`, so it always takes a salted id
                // keyed by its specifier, and is no one's overload peer
                // (Graphify 0.9.109, #5193).
                let explicit = children(n)
                    .into_iter()
                    .find(|c| c.kind_name() == "explicit_interface_specifier")
                    .map(|c| self.text(c).split_whitespace().collect::<String>());
                let key = format!("{}{signature}", explicit.as_deref().unwrap_or(""));
                if let Some(spec) = &explicit {
                    meta["explicit_interface"] = json!(csharp_explicit_interface_name(spec));
                }
                let group = self.csharp_overloads.entry(id.clone()).or_default();
                let plain = id.clone();
                if explicit.is_some()
                    || (!group.is_empty() && !group.iter().any(|(sig, _, _)| *sig == key))
                {
                    use sha1::Digest;
                    let salt = format!("{:x}", sha1::Sha1::digest(key.as_bytes()));
                    id = make_id([id.as_str(), &salt[..6]]);
                }
                meta["signature"] = json!(signature);
                // An explicit implementation stays out of the group, so it
                // cannot push a later ordinary method onto a salted id.
                overload = (explicit.is_none()).then_some((plain, key, meta.clone()));
                if explicit.is_some() {
                    explicit_meta = Some(meta);
                }
            }
        } else if self.js()
            && let Some(class) = parent
            && matches!(
                n.kind_name(),
                "method_definition" | "method_signature" | "abstract_method_signature"
            )
        {
            id = if self.is("typescript") {
                self.js_member_nid_indexed(class, n, &sanitized, false)
            } else {
                self.js_member_nid(class, n, &sanitized)
            };
        } else if self.is("php")
            && let Some(class) = parent
            && n.kind_name() == "method_declaration"
        {
            id = self.php_member_nid(class, n, &sanitized);
        } else if self.is("java")
            && let Some(class) = parent
            && matches!(
                n.kind_name(),
                "method_declaration" | "constructor_declaration"
            )
        {
            id = self.java_member_nid(class, n, &sanitized);
            if n.kind_name() == "method_declaration" {
                // Overloads shared one id and every later one vanished into
                // the first (Graphify 0.9.112, #5251): as for C#, the first
                // declaration keeps the plain id and each other signature is
                // salted.
                let (signature, mut meta) = java_method_signature(n, self.source);
                let group = self.csharp_overloads.entry(id.clone()).or_default();
                let plain = id.clone();
                if !group.is_empty() && !group.iter().any(|(sig, _, _)| *sig == signature) {
                    use sha1::Digest;
                    let salt = format!("{:x}", sha1::Sha1::digest(signature.as_bytes()));
                    id = make_id([id.as_str(), &salt[..6]]);
                }
                meta["signature"] = json!(signature);
                overload = Some((plain, signature, meta));
            }
        } else if self.is("kotlin")
            && let Some(class) = parent
            && n.kind_name() == "function_declaration"
        {
            id = self.kotlin_member_nid(class, n, &sanitized);
            // Overloads shared one id and the later ones vanished into the
            // first, taking their calls with them: as for Java, the first
            // declaration keeps the plain id and each other signature is
            // salted (Graphify 0.9.132, #6118).
            let (signature, mut meta) = kotlin_function_signature(n, self.source);
            let group = self.csharp_overloads.entry(id.clone()).or_default();
            let plain = id.clone();
            if !group.is_empty() && !group.iter().any(|(sig, _, _)| *sig == signature) {
                use sha1::Digest;
                let salt = format!("{:x}", sha1::Sha1::digest(signature.as_bytes()));
                id = make_id([id.as_str(), &salt[..6]]);
            }
            meta["signature"] = json!(signature);
            overload = Some((plain, signature, meta));
        } else if self.is("ruby")
            && let Some(class) = parent
            && matches!(n.kind_name(), "method" | "singleton_method")
        {
            id = self.ruby_member_nid(class, n, &sanitized);
        } else if self.is("swift")
            && let Some(class) = parent
            && matches!(
                n.kind_name(),
                "function_declaration" | "protocol_function_declaration"
            )
        {
            id = self.swift_member_nid(class, n, &sanitized);
        } else if self.is("scala")
            && let Some(class) = parent
            && matches!(
                n.kind_name(),
                "function_definition" | "function_declaration"
            )
        {
            id = self.scala_member_nid(class, n, &sanitized);
        } else if self.is("cpp")
            && let Some(class) = parent
            && n.kind_name() == "function_definition"
        {
            id = self.cpp_member_nid(class, n, &sanitized);
        }
        if self.is("cpp") && name.contains("::") {
            // `void Foo::_bar() {}` beside a class body whose `_bar` was
            // salted away from `bar` lands on that salted member (8511aff1).
            let qualified = cpp_qualified_name(n, &name, self.source);
            if self.cpp_qualified.get(&id) != Some(&qualified) {
                use sha1::Digest;
                let leaf = name.rsplit("::").next().unwrap_or(&name);
                let hash = format!("{:x}", sha1::Sha1::digest(leaf.as_bytes()));
                let salted = make_id([id.as_str(), &hash[..6]]);
                if self.cpp_qualified.get(&salted) == Some(&qualified) {
                    id = salted;
                }
            }
        }
        // An out-of-line `Foo::bar` whose literal identity is the member it
        // defines in this file keeps that member's id (Graphify 0.9.106,
        // a5e19b59).
        let cpp_member_family = self.is("cpp")
            && name.contains("::")
            && self.cpp_qualified.get(&id).map(String::as_str)
                == Some(cpp_qualified_name(n, &name, self.source).as_str());
        if parent.is_none() && !cpp_member_family {
            // A top-level function whose id is the file's (Graphify 0.9.98,
            // #4854).
            id = self.decl_id(&id, &sanitized, "fn");
        }
        let cpp_member = self.is("cpp") && (parent.is_some() || name.contains("::"));
        if cpp_member {
            let qualified = cpp_qualified_name(n, &name, self.source);
            self.note_cpp_qualified(&id, qualified);
        } else if self.is("cpp") {
            // A free function in a namespace keeps its qualified name, so
            // `util::greet()` in another file can name it (Graphify 0.9.131,
            // #6098).
            let qualified = cpp_qualified_name(n, &name, self.source);
            if qualified.contains("::") {
                self.note_cpp_qualified(&id, qualified);
            }
        }
        let mut meta = Value::Null;
        if let Some((_, _, overload_meta)) = &overload {
            meta = overload_meta.clone();
        }
        if let Some(explicit) = explicit_meta.take() {
            meta = explicit;
        }
        // A Java constructor is marked, so interface dispatch never pairs it
        // with an interface method (Graphify 0.9.126, #5323).
        if self.is("java") && parent.is_some() && n.kind_name() == "constructor_declaration" {
            meta = json!({"kind": "constructor"});
        }
        if self.is("ruby") && parent.is_some() {
            let kind = if n.kind_name() == "singleton_method" {
                if self.singleton_depth == 0
                    && n.child_by_field_name("object")
                        .is_some_and(|c| self.text(c) == "self")
                {
                    "singleton"
                } else {
                    "ambiguous"
                }
            } else {
                match self.singleton_depth {
                    0 => "instance",
                    1 => "singleton",
                    _ => "ambiguous",
                }
            };
            let kinds = self.ruby_kinds.entry(id.clone()).or_default();
            kinds.push(kind.into());
            let kind = if kinds.len() == 1 { kind } else { "ambiguous" };
            meta = json!({"ruby_method_kind":kind});
            if let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == id) {
                if !node["metadata"].is_object() {
                    node["metadata"] = json!({});
                }
                node["metadata"]["ruby_method_kind"] = json!(kind);
            }
        }
        let fresh = !self.seen.contains(&id);
        // A merged interface's member owns its emitted node only when no
        // same-named method claimed the id first (Graphify 0.9.124, #5612).
        if fresh
            && let Some((owner, member)) = self.ts_merged_methods.get(&n.id()).cloned()
            && let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == owner.as_str())
        {
            if !node["_ts_required_direct_methods"].is_array() {
                node["_ts_required_direct_methods"] = json!([]);
            }
            node["_ts_required_direct_methods"]
                .as_array_mut()
                .unwrap()
                .push(json!(member));
        }
        self.add_node(
            &id,
            &format!("{}{name}()", if parent.is_some() { "." } else { "" }),
            line,
            None,
            meta,
        );
        // A static JS/TS member method is marked, so an inherited
        // `this.m()` matches its kind (Graphify 0.9.132, #6056).
        if self.js()
            && matches!(
                n.kind_name(),
                "method_definition" | "method_signature" | "abstract_method_signature"
            )
            && children(n).iter().any(|c| c.kind_name() == "static")
            && let Some(node) = self.nodes.last_mut().filter(|v| v["id"] == id.as_str())
        {
            node["_ts_static_method"] = json!(true);
        }
        if let Some((plain, signature, meta)) = overload {
            // Upstream keeps the node emitted last when it carries this id: the
            // method's own, or, just before it, the member that already took
            // the id (a Kotlin enum constant `ADD` before `fun add()`), whose
            // metadata then stands for the method's.
            let meta = if fresh {
                Some(meta)
            } else {
                self.nodes
                    .last()
                    .filter(|v| v["id"] == id.as_str())
                    .map(|v| v["metadata"].clone())
            };
            let group = self.csharp_overloads.entry(plain).or_default();
            if let Some(meta) = meta
                && !group.iter().any(|(sig, _, _)| *sig == signature)
            {
                group.push((signature, id.clone(), meta));
                if self.is("kotlin") {
                    self.kotlin_params
                        .insert(id.clone(), kotlin_params(n, self.source));
                }
            }
        }
        let owner = parent.unwrap_or(&self.file).to_string();
        self.edge(
            &owner,
            &id,
            if parent.is_some() {
                "method"
            } else {
                "contains"
            },
            line,
            None,
            Value::Null,
        );
        if self.is("c_sharp") && parent.is_some() && n.kind_name() == "method_declaration" {
            // Per overload, for typing `var v = R.M<A>()` cross-file (#4266).
            let info = csharp_return_info(n, self.source);
            let methods = self
                .csharp_returns
                .entry(owner.clone())
                .or_insert_with(|| json!({}));
            let overloads = methods
                .as_object_mut()
                .unwrap()
                .entry(name.clone())
                .or_insert_with(|| json!([]));
            overloads.as_array_mut().unwrap().push(info);
        }
        if self.is("kotlin")
            && parent.is_none()
            && n.parent().is_some_and(|p| p.parent().is_none())
            && let Some(dot) = n
                .child_by_field_name("name")
                .and_then(|c| c.prev_sibling())
                .filter(|c| c.kind_name() == ".")
            && let Some(receiver) = dot.prev_named_sibling()
        {
            let receiver = self.text(receiver);
            self.kotlin_extensions
                .entry(id.clone())
                .or_default()
                .insert(receiver);
        }
        self.callable.insert(id.clone());
        // A PHP closure's node hangs off the file, but its `self::`/`$this`
        // are the enclosing method's class: record which callable it sits
        // in, whether it has a `$this` at all, and how it is rebound
        // (Graphify 0.9.132, #6084).
        let mut php_own_scope: Option<PhpClosureScope> = None;
        if self.is("php")
            && matches!(n.kind_name(), "anonymous_function" | "arrow_function")
            && let Some((parent_id, parent_no_this, parent_in_trait)) =
                self.php_callable_stack.last().cloned()
        {
            let record = PhpClosureScope {
                parent: parent_id,
                no_this: parent_no_this
                    || children(n)
                        .iter()
                        .any(|c| c.kind_name() == "static_modifier"),
                in_trait: parent_in_trait,
                rebound: php_closure_rebinding(n, self.source, &mut self.php_rebind_cache),
                lines: [n.start_position().row + 1, n.end_position().row + 1],
            };
            match self.php_closure_index.get(&id) {
                Some(&at) => self.php_closure_scopes[at].1.push(record.clone()),
                None => {
                    self.php_closure_index
                        .insert(id.clone(), self.php_closure_scopes.len());
                    self.php_closure_scopes
                        .push((id.clone(), vec![record.clone()]));
                }
            }
            php_own_scope = Some(record);
        }
        if self.is("python") {
            self.python_overload_place(n, &id, line, fresh);
        }
        if cpp_member && let Some(declarator) = n.child_by_field_name("declarator") {
            let record = super::engine_cpp::cpp_member_record(n, declarator, &name, self.source);
            self.push_cpp_member_record(&id, record);
        }
        if self.is("python") {
            self.locals
                .insert(id.clone(), python_local_bound_names(n, self.source));
        } else if self.js() {
            self.locals
                .insert(id.clone(), js_local_bound_names(n, self.source));
        }
        self.function_types(n, &id, parent);
        if self.is("java") && parent.is_some() && n.kind_name() == "method_declaration" {
            // Overloads share one node: keep a return type they all declare.
            let ret = java_receiver_type_name(n.child_by_field_name("type"), self.source)
                .unwrap_or_default();
            let kept = match self.java_returns.get(&id) {
                Some(previous) if *previous != ret => String::new(),
                _ => ret,
            };
            self.java_returns.insert(id.clone(), kept);
        }
        let mut body = find_body(n, self.config);
        // C++: a constructor's member-initializer list (`S() : v(make()) {}`)
        // sits beside the body; it is walked as an initializer owned by the
        // constructor, not as a second body. A function-try-block
        // constructor leaves its `try_statement` off the `body` field: that
        // statement is the body (Graphify 0.9.131, #6131).
        if self.is("cpp") && n.kind_name() == "function_definition" {
            for c in children(n) {
                if c.kind_name() == "field_initializer_list" {
                    self.initializers.push((id.clone(), c));
                } else if body.is_none() && c.kind_name() == "try_statement" {
                    body = Some(c);
                }
            }
        }
        if let Some(body) = body {
            if self.js() {
                self.js_members(body, parent.unwrap_or(&id), true);
            }
            if (self.is("java") || self.is("c_sharp"))
                && let Some(parent) = parent
            {
                self.method_scopes.insert(body.id(), (n, parent.into()));
            }
            self.bodies.push((id.clone(), body));
            if self.js() || self.is("python") {
                self.nested(body, &id);
            }
            if self.is("php") {
                // Closures nested in the body become their own functions,
                // each knowing the callable it sits in (Graphify 0.9.132,
                // #6084): a plain function, or a static method, has no
                // `$this`.
                let (no_this, in_trait) = match &php_own_scope {
                    Some(scope) => (scope.no_this, scope.in_trait),
                    None => {
                        let no_this = n.kind_name() != "method_declaration"
                            || children(n)
                                .iter()
                                .any(|c| c.kind_name() == "static_modifier");
                        let mut owner = n.parent();
                        while let Some(o) = owner {
                            if matches!(
                                o.kind_name(),
                                "class_declaration"
                                    | "trait_declaration"
                                    | "interface_declaration"
                                    | "enum_declaration"
                                    | "anonymous_class"
                                    | "program"
                            ) {
                                break;
                            }
                            owner = o.parent();
                        }
                        (
                            no_this,
                            owner.is_some_and(|o| o.kind_name() == "trait_declaration"),
                        )
                    }
                };
                self.php_callable_stack
                    .push((id.clone(), no_this, in_trait));
                self.walk(body, parent);
                self.php_callable_stack.pop();
            }
            if self.is("kotlin") {
                self.kotlin_literals(body, &id);
            }
            if self.is("java") || self.is("groovy") {
                self.java_anonymous_classes(body, &id);
            }
        }
    }
    /// `_js_member_nid` (0.9.92, #4475): `make_id` drops `_`, `$` and `#`, so
    /// `updateHash` / `_updateHash`, `close` / `#close` and `set` / `$set` in
    /// one class body minted one id and the second vanished. The member names
    /// of the class body (methods, signatures and function-valued fields) are
    /// grouped by the id they would get; a unique public name keeps the plain
    /// id and every other colliding name is salted. Getter/setter pairs and
    /// overloads share one name, so they are no collision.
    pub fn js_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        self.js_member_nid_with(class, member, name, false)
    }
    /// `_js_member_nid(..., extra_member_predicate=ts_indexed_callable_property)`
    /// (Graphify 0.9.124, #5604): properties typed through indexed access
    /// to a callable member are members too.
    pub fn js_member_nid_indexed(
        &mut self,
        class: &str,
        member: Node<'t>,
        name: &str,
        include_function_properties: bool,
    ) -> String {
        self.js_member_nid_full(class, member, name, include_function_properties, true)
    }
    /// `_js_member_nid(..., include_function_properties=...)`: object type
    /// aliases also count function-typed properties as members (Graphify
    /// 0.9.122, 859f56ea, #5525).
    pub fn js_member_nid_with(
        &mut self,
        class: &str,
        member: Node<'t>,
        name: &str,
        include_function_properties: bool,
    ) -> String {
        self.js_member_nid_full(class, member, name, include_function_properties, false)
    }
    fn js_member_nid_full(
        &mut self,
        class: &str,
        member: Node<'t>,
        name: &str,
        include_function_properties: bool,
        indexed_properties: bool,
    ) -> String {
        let plain = make_id([class, name]);
        let Some(body) = member.parent() else {
            return plain;
        };
        let key = (class.to_string(), body.start_byte(), body.end_byte());
        if !self.js_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for c in children(body) {
                let name_node = match c.kind_name() {
                    "method_definition" | "method_signature" | "abstract_method_signature" => {
                        c.child_by_field_name("name")
                    }
                    _ if include_function_properties && ts_function_property(c) => {
                        c.child_by_field_name("name")
                    }
                    _ if indexed_properties && self.ts_indexed_callable_property(c) => {
                        c.child_by_field_name("name")
                    }
                    "field_definition" | "public_field_definition" => {
                        if !c.child_by_field_name("value").is_some_and(|v| {
                            set("_JS_FUNCTION_VALUE_TYPES").contains(v.kind_name())
                        }) {
                            continue;
                        }
                        c.child_by_field_name("property")
                            .or_else(|| c.child_by_field_name("name"))
                    }
                    _ => continue,
                };
                let text = name_node.map(|n| self.text(n)).unwrap_or_default();
                if !text.is_empty() {
                    names
                        .entry(make_id([class, text.as_str()]))
                        .or_default()
                        .insert(text);
                }
            }
            names.retain(|_, names| names.len() >= 2);
            self.js_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid(&plain, name, &self.js_member_groups[&key], &['_', '$', '#'])
    }
    /// `_php_member_nid` (Graphify 0.9.107, #2810): a PHP method's id,
    /// salted when a sibling method of the same class, trait, interface or
    /// enum body differs only by `_`. PHP method names are case-insensitive,
    /// so names are case-folded first: `Foo()` / `foo()` are one method.
    pub fn php_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        let plain = make_id([class, name]);
        let Some(body) = member
            .parent()
            .filter(|b| matches!(b.kind_name(), "declaration_list" | "enum_declaration_list"))
        else {
            return plain;
        };
        let key = (class.to_string(), body.start_byte(), body.end_byte());
        if !self.js_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for c in children(body) {
                if c.kind_name() != "method_declaration" {
                    continue;
                }
                let text = c
                    .child_by_field_name("name")
                    .map(|n| self.text(n))
                    .unwrap_or_default();
                if !text.is_empty() {
                    names
                        .entry(make_id([class, text.as_str()]))
                        .or_default()
                        .insert(crate::dedup_strings::casefold(&text));
                }
            }
            names.retain(|_, names| names.len() >= 2);
            self.js_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid(
            &plain,
            &crate::dedup_strings::casefold(name),
            &self.js_member_groups[&key],
            &['_'],
        )
    }
    /// `_java_member_nid` (Graphify 0.9.107): a Java method's or
    /// constructor's id, salted when a sibling of the same body mints the
    /// same id (`_testFoo()` / `testFoo()`, `getId()` / `getID()`, a
    /// constructor `HashCode()` / method `hashCode()`); overloads share one
    /// name and are no collision.
    pub fn java_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        let plain = make_id([class, name]);
        let Some(body) = member.parent() else {
            return plain;
        };
        let key = (class.to_string(), body.start_byte(), body.end_byte());
        if !self.js_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for c in children(body) {
                if !matches!(
                    c.kind_name(),
                    "method_declaration" | "constructor_declaration"
                ) {
                    continue;
                }
                let text = c
                    .child_by_field_name("name")
                    .map(|n| self.text(n))
                    .unwrap_or_default();
                if !text.is_empty() {
                    names
                        .entry(make_id([class, text.as_str()]))
                        .or_default()
                        .insert(text);
                }
            }
            names.retain(|_, names| names.len() >= 2);
            self.js_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid(&plain, name, &self.js_member_groups[&key], &['_'])
    }
    /// `_kotlin_member_nid` (Graphify 0.9.109): a Kotlin method's id, salted
    /// when a sibling of the class body or its companion object mints the
    /// same id (`_bar()` / `bar()`, `run()` / `Run()`); a backticked name is
    /// judged by its text.
    pub fn kotlin_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        const BODIES: [&str; 2] = ["class_body", "enum_class_body"];
        let plain = make_id([class, name]);
        let Some(mut body) = member
            .parent()
            .filter(|b| BODIES.contains(&b.kind_name()) && b.parent().is_some())
        else {
            return plain;
        };
        if let Some(owner) = body.parent()
            && owner.kind_name() == "companion_object"
            && let Some(outer) = owner.parent().filter(|o| BODIES.contains(&o.kind_name()))
        {
            body = outer;
        }
        let key = (class.to_string(), body.start_byte(), body.end_byte());
        if !self.js_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut bodies = vec![body];
            while let Some(b) = bodies.pop() {
                for c in children(b) {
                    if c.kind_name() == "function_declaration" {
                        let text = c
                            .child_by_field_name("name")
                            .or_else(|| first_child(c, &["simple_identifier"]))
                            .map(|n| self.text(n))
                            .unwrap_or_default();
                        if !text.is_empty() && !crate::ids::normalize_id(&text).is_empty() {
                            names
                                .entry(make_id([class, text.as_str()]))
                                .or_default()
                                .insert(text.trim_matches('`').to_string());
                        }
                    } else if c.kind_name() == "companion_object" {
                        bodies.extend(
                            children(c)
                                .into_iter()
                                .filter(|x| BODIES.contains(&x.kind_name())),
                        );
                    }
                }
            }
            names.retain(|_, names| names.len() >= 2);
            self.js_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid(
            &plain,
            name.trim_matches('`'),
            &self.js_member_groups[&key],
            &['_'],
        )
    }
    /// `_ruby_member_nid` (Graphify 0.9.113): a Ruby method's id, salted
    /// when a sibling collides. The methods of a class or module body (its
    /// own `def`s and those of a `class << self` in it) are grouped by the
    /// id their sanitized name gets; a unique public name keeps the plain
    /// id, every other colliding name is salted. An instance and a singleton
    /// method of one name are one name, not a collision.
    pub fn ruby_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        let plain = make_id([class, name]);
        let mut body = member.parent();
        if let Some(b) = body
            && let Some(sc) = b.parent().filter(|p| p.kind_name() == "singleton_class")
        {
            body = sc.parent();
        }
        let Some(body) = body else {
            return plain;
        };
        let key = (class.to_string(), body.start_byte(), body.end_byte());
        if !self.js_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut stack = children(body);
            while let Some(c) = stack.pop() {
                if c.kind_name() == "singleton_class" {
                    if let Some(inner) = c.child_by_field_name("body") {
                        stack.extend(children(inner));
                    }
                    continue;
                }
                if !matches!(c.kind_name(), "method" | "singleton_method") {
                    continue;
                }
                let raw = c
                    .child_by_field_name("name")
                    .map(|n| self.text(n))
                    .unwrap_or_default();
                let text = self
                    .config
                    .sanitize_symbol_name_fn
                    .as_ref()
                    .map(|f| f(&raw))
                    .unwrap_or(raw);
                if !text.is_empty() && !crate::ids::normalize_id(&text).is_empty() {
                    names
                        .entry(make_id([class, text.as_str()]))
                        .or_default()
                        .insert(text);
                }
            }
            names.retain(|_, names| names.len() >= 2);
            self.js_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid(&plain, name, &self.js_member_groups[&key], &['_'])
    }
    /// `_scala_member_nid` (Graphify 0.9.113): a Scala method's id, salted
    /// when a sibling collides (`_enter`/`enter`, getter `size` / setter
    /// `size_=`, `forEach`/`foreach`). A class and its companion object share
    /// an id, so the methods of the type's body and of its same-named
    /// companions in one scope are grouped; the setter is the private one.
    pub fn scala_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        const OWNERS: [&str; 5] = [
            "class_definition",
            "object_definition",
            "trait_definition",
            "enum_definition",
            "given_definition",
        ];
        let plain = make_id([class, name]);
        let owner = member.parent().and_then(|b| b.parent());
        let Some(owner) = owner.filter(|o| OWNERS.contains(&o.kind_name())) else {
            return plain;
        };
        let Some(scope) = owner.parent() else {
            return plain;
        };
        let owner_name = owner
            .child_by_field_name("name")
            .map(|n| self.text(n))
            .unwrap_or_default();
        // The owner's name is part of the key: two types of one scope.
        let key = (
            format!("{class}\u{0}{owner_name}"),
            scope.start_byte(),
            scope.end_byte(),
        );
        if !self.js_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for decl in children(scope) {
                if !OWNERS.contains(&decl.kind_name()) {
                    continue;
                }
                if decl != owner
                    && decl
                        .child_by_field_name("name")
                        .is_none_or(|n| self.text(n) != owner_name)
                {
                    continue;
                }
                for b in children(decl).into_iter().filter(|b| {
                    matches!(
                        b.kind_name(),
                        "template_body" | "enum_body" | "with_template_body"
                    )
                }) {
                    for c in children(b) {
                        if !matches!(
                            c.kind_name(),
                            "function_definition" | "function_declaration"
                        ) {
                            continue;
                        }
                        let text = c
                            .child_by_field_name("name")
                            .map(|n| self.text(n))
                            .unwrap_or_default();
                        if !text.is_empty() && !crate::ids::normalize_id(&text).is_empty() {
                            names
                                .entry(make_id([class, text.as_str()]))
                                .or_default()
                                .insert(text);
                        }
                    }
                }
            }
            names.retain(|_, names| names.len() >= 2);
            self.js_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid_with(
            &plain,
            name,
            &self.js_member_groups[&key],
            &['_'],
            &["_="],
            None,
        )
    }
    /// `_cpp_member_nid` (Graphify 0.9.109, 8511aff1): a C++ member
    /// function's id, salted when a sibling in the same class body collides
    /// (`find`/`find_`, `_bar`/`bar`, `Run`/`run`, `Foo`/`~Foo`). The inline
    /// definitions and the prototypes of the body (also under `template`)
    /// are grouped by the id they would get; a unique public name keeps the
    /// plain id. Overloads share one name; operators are left alone.
    pub fn cpp_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        let plain = make_id([class, name]);
        let mut body = member.parent();
        while let Some(b) = body.filter(|b| b.kind_name() == "template_declaration") {
            body = b.parent();
        }
        let Some(body) = body.filter(|b| b.kind_name() == "field_declaration_list") else {
            return plain;
        };
        let key = (class.to_string(), body.start_byte(), body.end_byte());
        if !self.cpp_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut stack = children(body);
            while let Some(c) = stack.pop() {
                let mut texts = vec![];
                match c.kind_name() {
                    "function_definition" => texts.extend(
                        c.child_by_field_name("declarator")
                            .and_then(|d| get_cpp_func_name(d, self.source)),
                    ),
                    "template_declaration" => stack.extend(children(c)),
                    kind if kind == "field_declaration"
                        || (kind == "declaration"
                            && c.parent()
                                .is_some_and(|p| p.kind_name() == "template_declaration")) =>
                    {
                        texts.extend(
                            c.children_by_field_name("declarator", &mut c.walk())
                                .filter(|d| cpp_is_method_declarator(*d))
                                .filter_map(|d| get_cpp_func_name(d, self.source)),
                        )
                    }
                    _ => {}
                }
                for text in texts {
                    if !text.contains("::")
                        && !text.starts_with("operator")
                        && !crate::ids::normalize_id(&text).is_empty()
                    {
                        names
                            .entry(make_id([class, text.as_str()]))
                            .or_default()
                            .insert(text);
                    }
                }
            }
            names.retain(|_, ns| ns.len() >= 2);
            self.cpp_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid_with(
            &plain,
            name,
            &self.cpp_member_groups[&key],
            &['_', '~'],
            &["_"],
            None,
        )
    }
    /// `_swift_member_nid` (Graphify 0.9.109): a Swift method's id, salted
    /// when a sibling collides (`_flatMap`/`flatMap`, `run`/`Run`). A type
    /// and its same-file extensions share an id, so the methods of all of
    /// them are grouped by the id their names get.
    pub fn swift_member_nid(&mut self, class: &str, member: Node<'t>, name: &str) -> String {
        const DECLS: [&str; 2] = ["class_declaration", "protocol_declaration"];
        let plain = make_id([class, name]);
        let decl_name = |decl: Node<'_>, source: &[u8]| {
            decl.child_by_field_name("name")
                .or_else(|| {
                    children(decl).into_iter().find(|c| {
                        matches!(
                            c.kind_name(),
                            "simple_identifier" | "type_identifier" | "user_type"
                        )
                    })
                })
                .map(|n| read_text(n, source))
                .unwrap_or_default()
        };
        let mut owner = member.parent();
        while let Some(o) = owner.filter(|o| !DECLS.contains(&o.kind_name())) {
            owner = o.parent();
        }
        let Some(owner) = owner else {
            return plain;
        };
        let owner_name = decl_name(owner, self.source);
        if self.swift_methods_by_owner.is_none() {
            let mut root = owner;
            while let Some(p) = root.parent() {
                root = p;
            }
            let mut by_owner: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut stack = vec![(root, None::<Node<'_>>)];
            while let Some((n, decl)) = stack.pop() {
                if matches!(
                    n.kind_name(),
                    "function_declaration" | "protocol_function_declaration"
                ) {
                    let text = n
                        .child_by_field_name("name")
                        .or_else(|| first_child(n, &["simple_identifier"]))
                        .map(|x| read_text(x, self.source))
                        .unwrap_or_default();
                    if let Some(decl) = decl
                        && !text.is_empty()
                        && !crate::ids::normalize_id(&text).is_empty()
                    {
                        by_owner
                            .entry(decl_name(decl, self.source))
                            .or_default()
                            .insert(text);
                    }
                    continue;
                }
                let decl = if DECLS.contains(&n.kind_name()) {
                    Some(n)
                } else {
                    decl
                };
                stack.extend(children(n).into_iter().map(|c| (c, decl)));
            }
            self.swift_methods_by_owner = Some(by_owner);
        }
        let key = (format!("{class}\u{0}swift\u{0}{owner_name}"), 0, 0);
        if !self.js_member_groups.contains_key(&key) {
            let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for text in self
                .swift_methods_by_owner
                .as_ref()
                .and_then(|m| m.get(&owner_name))
                .into_iter()
                .flatten()
            {
                names
                    .entry(make_id([class, text.as_str()]))
                    .or_default()
                    .insert(text.clone());
            }
            names.retain(|_, names| names.len() >= 2);
            self.js_member_groups.insert(key.clone(), names);
        }
        underscore_salted_nid(&plain, name, &self.js_member_groups[&key], &['_'])
    }
    /// `@overload` stubs mint the implementation's id, so the first stub
    /// claimed the node and it pointed at a body that never runs. Python
    /// keeps the undecorated `def` that follows: move the node there.
    /// Overloads with no implementation stay (Graphify 0.9.128, 124796a4;
    /// nested functions too since 0.9.129, #5955). Only a stub that claimed
    /// the node (`fresh`) moves it: a second overload group of the same id,
    /// or a stub after a real definition, leaves it where it is.
    fn python_overload_place(&mut self, n: Node<'t>, id: &str, line: usize, fresh: bool) {
        if python_is_overload(n, self.source) {
            if fresh {
                self.python_overload_stubs.insert(id.to_string());
            }
        } else if self.python_overload_stubs.remove(id)
            && let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == id)
        {
            node["source_location"] = json!(format!("L{line}"));
        }
    }
    /// `_scan_python_nested_function_declarations`, and for JS/TS
    /// `_scan_js_nested_function_declarations` (Graphify 0.9.123, #5593).
    pub fn nested(&mut self, n: Node<'t>, parent: &str) {
        if self.js() {
            let mut planned = BTreeMap::new();
            self.js_nested(n, parent, true, false, &mut planned);
            return;
        }
        for c in children(n) {
            let target = if c.kind_name() == "decorated_definition" {
                c.child_by_field_name("definition").unwrap_or(c)
            } else {
                c
            };
            if self.is("python") && target.kind_name() == "function_definition" {
                if let Some(name) = self
                    .name(target)
                    .filter(|s| !crate::ids::normalize_id(s).is_empty())
                {
                    let id = make_id([parent, name.as_str()]);
                    let line = target.start_position().row + 1;
                    let fresh = !self.seen.contains(&id);
                    self.add_node(&id, &format!("{name}()"), line, None, Value::Null);
                    self.python_overload_place(target, &id, line, fresh);
                    self.edge(parent, &id, "contains", line, None, Value::Null);
                    self.callable.insert(id.clone());
                    self.locals
                        .insert(id.clone(), python_local_bound_names(target, self.source));
                    // The nesting, so a call binds the nearest `inner` in
                    // scope (#3405).
                    self.parents.insert(id.clone(), parent.into());
                    self.lexical
                        .entry(parent.into())
                        .or_default()
                        .insert(name.clone(), id.clone());
                    self.lexical
                        .entry(id.clone())
                        .or_default()
                        .insert(name, id.clone());
                    if let Some(b) = find_body(target, self.config) {
                        self.bodies.push((id.clone(), b));
                        self.nested(b, &id);
                    }
                }
            } else {
                self.nested(c, parent);
            }
        }
    }
    /// One named JS/TS callable nested under `owner`; a TypeScript local or
    /// returned one (`scoped`) gets an id salted apart from class methods,
    /// ordinary nested declarations and case or underscore twins.
    fn js_nested_emit(
        &mut self,
        function: Node<'t>,
        owner: &str,
        name: &str,
        line: usize,
        relation: &str,
        scoped: bool,
    ) -> String {
        let mut id = make_id([owner, name]);
        if scoped {
            let kind = if relation == "contains" {
                "local"
            } else {
                "returned"
            };
            let salt = crate::ids::decl_salt(&format!("typescript_{kind}:{name}"));
            id = make_id([id.as_str(), salt.as_str()]);
            let dot = if relation == "method" { "." } else { "" };
            self.add_node(
                &id,
                &format!("{dot}{name}()"),
                line,
                None,
                json!({"kind": "ts_scoped_callable"}),
            );
        } else {
            self.add_node(&id, &format!("{name}()"), line, None, Value::Null);
        }
        self.edge(owner, &id, relation, line, None, Value::Null);
        self.callable.insert(id.clone());
        // A nested declaration is walked from its own body, so the enclosing
        // functions' parameters, vars and block consts come with it: a const
        // of the enclosing function read inside `function inner()` is not a
        // free name (Graphify 0.9.129, #5935).
        let mut locals = js_local_bound_names(function, self.source);
        locals.extend(js_enclosing_bound_names(function, self.source));
        self.locals.insert(id.clone(), locals);
        // The nesting, so a call binds the nearest `inner` in scope
        // (Graphify 0.9.97).
        self.parents.insert(id.clone(), owner.into());
        id
    }
    /// Named nested declarations, and (TypeScript, `named` scopes) the
    /// directly owned callables. Anonymous callbacks keep their enclosing
    /// owner: their named declarations are visited, their local consts and
    /// returned objects stay anonymous.
    fn js_nested(
        &mut self,
        container: Node<'t>,
        owner: &str,
        named_scope: bool,
        scoped: bool,
        planned: &mut BTreeMap<usize, String>,
    ) {
        let ts = self.is("typescript");
        if named_scope && ts {
            for (name_node, function, relation) in ts_direct_callables(container, self.source) {
                let name = read_text(name_node, self.source);
                if crate::ids::normalize_id(&name).is_empty() {
                    continue;
                }
                let line = name_node.start_position().row + 1;
                let id = self.js_nested_emit(function, owner, &name, line, relation, true);
                planned.insert(function.id(), id.clone());
                if relation == "method" && function.kind_name() == "arrow_function" {
                    self.ts_scopes.returned_arrows.insert(id.clone());
                }
                if relation == "contains" {
                    self.ts_scopes
                        .bindings
                        .entry(container.id())
                        .or_default()
                        .insert(name.clone(), id.clone());
                    self.ts_scopes.local_names.insert(name);
                    if let Some(own) = function.child_by_field_name("name") {
                        let own = read_text(own, self.source);
                        if !js_local_bound_names(function, self.source).contains(&own) {
                            self.ts_scopes
                                .bindings
                                .entry(function.id())
                                .or_default()
                                .insert(own.clone(), id.clone());
                            self.ts_scopes.local_names.insert(own);
                        }
                    }
                }
            }
        }
        for child in children(container) {
            let kind = child.kind_name();
            if let Some(id) = planned.get(&child.id()).cloned() {
                if let Some(body) = find_body(child, self.config) {
                    self.bodies.push((id.clone(), body));
                    self.ts_scopes.body_owners.insert(id.clone(), body);
                    self.js_nested(body, &id, true, true, planned);
                }
            } else if matches!(
                kind,
                "function_declaration" | "generator_function_declaration"
            ) {
                let Some(name) = self
                    .name(child)
                    .filter(|s| !crate::ids::normalize_id(s).is_empty())
                else {
                    continue;
                };
                let line = child.start_position().row + 1;
                let id = self.js_nested_emit(child, owner, &name, line, "contains", false);
                self.lexical
                    .entry(owner.into())
                    .or_default()
                    .insert(name.clone(), id.clone());
                self.lexical
                    .entry(id.clone())
                    .or_default()
                    .insert(name.clone(), id.clone());
                if ts {
                    self.ts_scopes
                        .bindings
                        .entry(container.id())
                        .or_default()
                        .insert(name.clone(), id.clone());
                    if !js_local_bound_names(child, self.source).contains(&name) {
                        self.ts_scopes
                            .bindings
                            .entry(child.id())
                            .or_default()
                            .insert(name, id.clone());
                    }
                }
                if let Some(body) = find_body(child, self.config) {
                    self.bodies.push((id.clone(), body));
                    if scoped && ts {
                        self.ts_scopes.body_owners.insert(id.clone(), body);
                    }
                    self.js_nested(body, &id, true, scoped, planned);
                }
            } else if set("_JS_FUNCTION_VALUE_TYPES").contains(kind) {
                if let Some(body) = find_body(child, self.config) {
                    self.js_nested(body, owner, false, scoped, planned);
                }
            } else {
                self.js_nested(child, owner, false, scoped, planned);
            }
        }
    }
}
/// `_read_source_bytes` (0.9.78): the bytes tree-sitter parses, decoded by
/// [`super::base::read_source_bytes`] (UTF-16/UTF-32 with a byte-order mark,
/// cp1252/latin-1 fallback, the not-UTF-8 warning once per path).
fn read_source_bytes(path: &Path) -> std::io::Result<super::parse_cache::Source> {
    super::base::read_source_bytes(path, true)
}
/// Python's `Path(path).stem`: the file name without its final suffix.
fn python_path_stem(path: &str) -> String {
    use crate::path_syntax::{posix_name, posix_parts, suffix};
    let parts = posix_parts(&path.replace(std::path::MAIN_SEPARATOR, "/"));
    let name = posix_name(&parts);
    name[..name.len() - suffix(name).len()].to_string()
}
pub fn decorator_name(n: Node<'_>, s: &[u8]) -> Option<String> {
    let mut target = named(n).into_iter().next()?;
    if matches!(target.kind_name(), "call" | "call_expression") {
        target = target.child_by_field_name("function").unwrap_or(target);
    }
    match target.kind_name() {
        "attribute" => target
            .child_by_field_name("attribute")
            .map(|n| read_text(n, s)),
        "member_expression" => target
            .child_by_field_name("property")
            .map(|n| read_text(n, s)),
        "identifier" => Some(read_text(target, s)),
        _ => None,
    }
}
/// `_ts_decorator_name` (Graphify 0.9.96, #4711): the symbol a TS
/// decorator applies, which is the outermost call's name. `@(Link().toMany())`
/// is a call chain the grammar cannot parse in decorator position: `Link().`
/// lands in an ERROR and `toMany()` beside it, so the applied decorator is
/// the last named call inside the parentheses.
pub fn ts_decorator_name(n: Node<'_>, s: &[u8]) -> Option<String> {
    ts_decorator_target(named(n).into_iter().next()?, s)
}
fn ts_decorator_target(expr: Node<'_>, s: &[u8]) -> Option<String> {
    let property = |n: Node<'_>| n.child_by_field_name("property").map(|p| read_text(p, s));
    match expr.kind_name() {
        "parenthesized_expression" => {
            let inner = named(expr);
            if let Some(call) = inner
                .iter()
                .rev()
                .find(|c| c.kind_name() == "call_expression")
            {
                return ts_decorator_target(*call, s);
            }
            // A recovered non-call (`@(A, B)`) names no decorator.
            if inner.iter().any(|c| c.kind_name() == "ERROR") {
                return None;
            }
            ts_decorator_target(*inner.first()?, s)
        }
        "call_expression" => {
            let function = expr.child_by_field_name("function")?;
            match function.kind_name() {
                "member_expression" => property(function),
                "identifier" => Some(read_text(function, s)),
                _ => None,
            }
        }
        "member_expression" => property(expr),
        "identifier" => Some(read_text(expr, s)),
        _ => None,
    }
}
pub fn extract_generic(path: &Path, config: &LanguageConfig, source: Option<&[u8]>) -> Value {
    extract_generic_with(path, config, source, false)
}
/// [`extract_generic`], keeping every call site's edge when
/// `preserve_call_sites` (Graphify 0.9.106, 53cc9278).
pub fn extract_generic_with(
    path: &Path,
    config: &LanguageConfig,
    source: Option<&[u8]>,
    preserve_call_sites: bool,
) -> Value {
    let loaded;
    let from_file = source.is_none();
    // Taken before the file is read: facts and a tree derived from its bytes
    // are kept under it (`parse_cache::keep_facts`, `hand_off`).
    let generation = super::parse_cache::generation();
    let source: &[u8] = match source {
        Some(s) => s,
        None => match read_source_bytes(path) {
            Ok(s) => {
                loaded = s;
                &loaded
            }
            Err(e) => {
                return json!({"nodes":[],"edges":[],"error":crate::io_compat::read_error(&e, path)});
            }
        },
    };
    // The tree can serve the run's later parses of this file only when it is
    // the file's own bytes: not a rewritten source, and no newline appended.
    let shareable = from_file
        && (source.is_empty() || source.ends_with(b"\n"))
        && !(config.ts_module == "tree_sitter_cpp" && source.windows(2).any(|w| w == b"\r\n"));
    let parsed = match engine_parser::parse(config, source) {
        Ok(p) => p,
        Err(e) => return json!({"nodes":[],"edges":[],"error":e}),
    };
    let root = parsed.tree.root_node();
    let source = &parsed.source;
    let path_str = path.to_string_lossy().into_owned();
    let stem_id = make_id([python_path_stem(&path_str).as_str()]);
    let stem = file_stem(path);
    let file = make_id([path_str.as_str()]);
    let mut e = Engine {
        config,
        source,
        path: path_str,
        stem: stem.clone(),
        file: file.clone(),
        decl: crate::ids::DeclIdRegistry::new([file.as_str()]),
        nodes: vec![],
        edges: vec![],
        raw: vec![],
        seen: BTreeSet::new(),
        callable: BTreeSet::new(),
        classes: BTreeSet::new(),
        java_anonymous: BTreeSet::new(),
        namespace: vec![],
        scopes: vec![],
        bodies: vec![],
        initializers: vec![],
        locals: BTreeMap::new(),
        closure_locals: BTreeMap::new(),
        parents: Table::new(),
        lexical: BTreeMap::new(),
        type_table: Table::new(),
        swift_factory: BTreeMap::new(),
        swift_extensions: vec![],
        fields: BTreeMap::new(),
        method_scopes: BTreeMap::new(),
        interfaces: BTreeSet::new(),
        protocols: BTreeSet::new(),
        swift_classes: BTreeSet::new(),
        underscore: BTreeMap::new(),
        csharp_type_groups: BTreeMap::new(),
        csharp_member_groups: BTreeMap::new(),
        labels: Table::new(),
        labels_ci: Table::new(),
        cpp_local_bindings: BTreeMap::new(),
        cpp_unknown_fields: BTreeMap::new(),
        cpp_qualified: BTreeMap::new(),
        cpp_namespace_aliases: None,
        python_overload_stubs: BTreeSet::new(),
        free_labels: Table::new(),
        seen_calls: BTreeSet::new(),
        preserve_call_sites,
        cpp_classes: BTreeMap::new(),
        ts_readonly_bindings: None,
        ts_pick_bindings: None,
        cpp_member_groups: BTreeMap::new(),
        seen_indirect: BTreeSet::new(),
        external: BTreeSet::new(),
        seen_dynamic: BTreeSet::new(),
        ruby_namespace: vec![],
        ruby_lexical: vec![],
        singleton_depth: 0,
        ruby_kinds: BTreeMap::new(),
        mixins: vec![],
        listeners: vec![],
        scan_root: if config.ts_module == "tree_sitter_python" {
            SCAN_ROOT.with(|root| root.borrow().clone())
        } else {
            None
        },
        php_closures: BTreeMap::new(),
        php_closure_scopes: vec![],
        php_closure_index: BTreeMap::new(),
        php_callable_stack: vec![],
        php_rebind_cache: PhpRebindCache::default(),
        lua_self_table: Table::new(),
        method_owner: Table::new(),
        methods_by_owner: BTreeMap::new(),
        local_bases: BTreeMap::new(),
        python_shadow: None,
        python_param_shadow: Default::default(),
        python_lambda_shadow: Default::default(),
        python_receiver_locals: Default::default(),
        python_annotations: None,
        python_module_instances: BTreeMap::new(),
        js_exported: None,
        js_receiver_bindings: Default::default(),
        ts_property_receiver_bindings: super::engine_scope::JsReceiverBindings::for_property_alias(
        ),
        ts_property_receiver_types: BTreeMap::new(),
        ts_scopes: TsCallableScopes::default(),
        ts_rebound_aliases: None,
        ts_destructuring: None,
        ts_destructured_methods: BTreeMap::new(),
        ts_merged_methods: BTreeMap::new(),
        js_external_imports: None,
        python_local_import_memo: RefCell::default(),
        field_order: vec![],
        java_static_fields: vec![],
        kotlin_tables: None,
        kotlin_method_owner: None,
        kotlin_aliases: BTreeMap::new(),
        kotlin_file_objects: BTreeSet::new(),
        kotlin_type_bases: BTreeMap::new(),
        kotlin_extensions: BTreeMap::new(),
        kotlin_anonymous_owners: BTreeSet::new(),
        kotlin_local_types: BTreeMap::new(),
        kotlin_returns: None,
        kotlin_factory_targets: Default::default(),
        python_module_rebound: [None, None],
        swift_methods_by_owner: None,
        stem_id,
        stem_forward_refs: Table::new(),
        java_field_names: BTreeMap::new(),
        java_owner_fields: BTreeMap::new(),
        java_returns: Table::new(),
        java_bound: BTreeMap::new(),
        type_paths: BTreeMap::new(),
        java_package: String::new(),
        java_imports: vec![],
        csharp_returns: serde_json::Map::new(),
        class_parent: Table::new(),
        scala_scopes: None,
        scala_members: Default::default(),
        lexical_bases: BTreeMap::new(),
        python_var_types: BTreeMap::new(),
        python_attr_types: BTreeMap::new(),
        python_factory_bindings: BTreeMap::new(),
        csharp_overloads: BTreeMap::new(),
        kotlin_params: BTreeMap::new(),
        csharp_member_ids: BTreeSet::new(),
        csharp_ctor_overloads: BTreeMap::new(),
        csharp_indexer_overloads: BTreeMap::new(),
        csharp_ctor_records: vec![],
        python_fixture_params: BTreeMap::new(),
        js_factory_scope: Table::new(),
        js_member_groups: BTreeMap::new(),
    };
    if e.is("c_sharp") {
        e.interfaces = csharp_pre_scan_interfaces(root, source);
        (
            e.csharp_type_groups,
            e.csharp_member_groups,
            e.csharp_member_ids,
        ) = csharp_pre_scan_name_collisions(root, source, &stem);
    }
    if e.is("cpp") {
        let mut pending = vec![root];
        while let Some(current) = pending.pop() {
            if e.config.class_types.contains(current.kind_name())
                && let Some(name) = current.child_by_field_name("name")
            {
                e.cpp_classes
                    .entry(crate::ids::normalize_id(&read_text(name, source)))
                    .or_default()
                    .push(current);
            }
            pending.extend(named(current));
        }
    }
    if e.is("swift") {
        (e.protocols, e.swift_classes) = swift_pre_scan(root, source);
    }
    if e.is("java") {
        for child in children(root) {
            let text = read_text(child, source);
            let strip = |text: &str, keyword: &str| {
                let rest = text.strip_prefix(keyword).unwrap_or(text);
                rest.trim().trim_end_matches(';').trim().to_string()
            };
            match child.kind_name() {
                "package_declaration" => e.java_package = strip(&text, "package"),
                "import_declaration" => {
                    let imported = strip(&text, "import");
                    let imported = imported.strip_prefix("static ").unwrap_or(&imported);
                    e.java_imports.push(imported.trim().to_string());
                }
                _ => {}
            }
        }
    }
    if e.is("python") {
        e.underscore = python_pre_scan_underscore_collisions(root, source, &stem);
    }
    // Lua table-field twins (Graphify 0.9.113) use the same map.
    if e.is("lua") {
        e.underscore = lua_pre_scan_field_collisions(root, source, &stem);
    }
    if e.js() {
        e.scan_external(root);
    }
    e.add_node(
        &file,
        &path.file_name().unwrap_or_default().to_string_lossy(),
        1,
        None,
        Value::Null,
    );
    if source.is_empty()
        && let Some(n) = e.nodes.iter_mut().find(|n| n["id"] == file.as_str())
    {
        // A zero-byte file has no line 1: the node stays (an empty
        // `__init__.py` is still importable) but is unanchored (0.9.77).
        n["source_location"] = Value::Null;
    }
    if e.is("ruby") {
        e.ruby_file_metadata(root);
    }
    e.walk(root, None);
    e.settle_stem_forward_refs();
    let result = e.finish(root);
    // The run's symbol-resolution pass reads a JS/TS file's declarations,
    // imports, exports, calls and members from its tree; they are derived now
    // from this tree when that pass would parse the same bytes the same way.
    if shareable
        && super::parse_cache::run_active()
        && let Some(tag) = engine_parser::js_tag(config)
        && let Some(syntax) = super::resolution_facts::js_syntax(
            path,
            tag,
            &parsed,
            super::resolution_facts::TsCallableScope::from_result(
                result.get("_ts_owned_callable_bodies"),
                result.get("_ts_local_call_offsets"),
                result.get("_ts_import_alias_calls"),
                result.get("_ts_local_alias_calls"),
            )
            .as_ref(),
        )
    {
        super::parse_cache::keep_facts(
            super::resolution_facts::JS_SYNTAX,
            path,
            Box::new(syntax),
            generation,
        );
    }
    // Likewise for the Java and PHP type passes, which parse with the same
    // grammar the extractor used.
    if shareable && super::parse_cache::run_active() {
        use super::resolution_types as types;
        match (config.ts_module.as_str(), config.ts_language_fn.as_str()) {
            ("tree_sitter_java", _) => super::parse_cache::keep_facts(
                types::JAVA_SYNTAX,
                path,
                Box::new(types::java_syntax(&parsed)),
                generation,
            ),
            ("tree_sitter_php", "language_php") => super::parse_cache::keep_facts(
                types::PHP_SYNTAX,
                path,
                Box::new(types::php_syntax(&parsed)),
                generation,
            ),
            _ => {}
        }
    }
    // Python's rationale pass parses the file again right after this, on this
    // thread; it takes this tree instead. The run's symbol-resolution pass
    // reads the same tree later; it takes the syntax it needs, kept now.
    if shareable && config.ts_module == "tree_sitter_python" {
        if super::parse_cache::run_active() {
            super::parse_cache::keep_facts(
                super::resolution_facts::PYTHON_SYNTAX,
                path,
                Box::new(super::resolution_facts::python_syntax(path, &parsed)),
                generation,
            );
        }
        super::parse_cache::hand_off(path, "python", std::sync::Arc::new(parsed), generation);
    }
    result
}
pub fn dispatch(r: &Value) -> crate::Result<Value> {
    let path = Path::new(r["path"].as_str().ok_or("Expected path")?);
    let c = if r["config"].is_object() {
        let mut c: LanguageConfig =
            serde_json::from_value(r["config"].clone()).map_err(crate::Error::from)?;
        let callbacks = &r["config"]["_callbacks"];
        if callbacks["import_handler"].is_string() {
            let module = c.ts_module.clone();
            c.import_handler = Some(std::sync::Arc::new(move |n, s, f, _st, e, p, sc, root| {
                engine_config::import(&module, n, s, f, e, p, sc, root)
            }));
        }
        if callbacks["resolve_function_name_fn"] == "_get_cpp_func_name" {
            c.resolve_function_name_fn = Some(std::sync::Arc::new(get_cpp_func_name));
        }
        if callbacks["resolve_function_name_fn"] == "_get_c_func_name" {
            c.resolve_function_name_fn = Some(std::sync::Arc::new(engine_config::c_func_name));
        }
        if callbacks["sanitize_symbol_name_fn"] == "_ruby_sanitize_method_name" {
            c.sanitize_symbol_name_fn = Some(std::sync::Arc::new(engine_config::ruby_sanitize));
        }
        c
    } else {
        engine_config::config(r["language"].as_str().unwrap_or("python"))?
    };
    let source = r["source"].as_str().map(str::as_bytes);
    let _root = enter_scan_root(r["scan_root"].as_str().map(Path::new));
    if r["action"] == "tree" {
        return Ok(json!(
            engine_parser::parse(&c, r["source"].as_str().unwrap_or("").as_bytes())?
                .tree
                .root_node()
                .to_sexp()
        ));
    }
    // One file through this operation is a run of its own: `extract()` clears
    // the per-run tsconfig/jsconfig alias, baseUrl and package-imports caches
    // when it starts, and a long-lived process must not answer a later file
    // from an earlier run's `paths` (Graphify 0.9.87 language-override tests).
    super::resolution_js::clear();
    Ok(extract_generic(path, &c, source))
}

/// `_ts_function_property` (Graphify 0.9.122, 859f56ea, #5525): a
/// `property_signature` whose type is a function type, through type
/// annotations and parentheses.
pub fn ts_function_property(member: Node<'_>) -> bool {
    if member.kind() != "property_signature" {
        return false;
    }
    // Through annotations and parentheses holding one type (Graphify
    // 0.9.124, a15de948).
    super::ts_indexed::ts_unwrap_type(member.child_by_field_name("type"))
        .is_some_and(|a| a.kind() == "function_type")
}

/// The destructuring declarator's end byte, the member, its type name and
/// whether the type is imported (Graphify 0.9.124, #5612).
pub type DestructuredMethod = (usize, String, String, bool);
/// The alias end byte, type name and whether the type is imported.
pub type PropertyReceiverType = (usize, String, bool);
/// `_js_external_import_names`: names an `import` binds to a module the
/// corpus cannot hold (unresolved, or resolved under `node_modules`).
pub fn js_external_import_names(root: Node<'_>, source: &[u8], path: &str) -> BTreeSet<String> {
    fn clause_names(clause: Node<'_>, source: &[u8], bound: &mut BTreeSet<String>) {
        let mut cursor = clause.walk();
        for c in clause.children(&mut cursor) {
            match c.kind() {
                "identifier" => {
                    bound.insert(read_text(c, source));
                }
                "namespace_import" => {
                    let mut cursor = c.walk();
                    for ident in c.children(&mut cursor).filter(|i| i.kind() == "identifier") {
                        bound.insert(read_text(ident, source));
                    }
                }
                "named_imports" => {
                    let mut cursor = c.walk();
                    for spec in c
                        .children(&mut cursor)
                        .filter(|s| s.kind() == "import_specifier")
                    {
                        let mut cursor = spec.walk();
                        let last = spec
                            .children(&mut cursor)
                            .filter(|g| g.kind() == "identifier")
                            .last();
                        if let Some(last) = last {
                            bound.insert(read_text(last, source));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fn walk(n: Node<'_>, source: &[u8], path: &str, bound: &mut BTreeSet<String>) {
        let mut cursor = n.walk();
        for c in n.children(&mut cursor) {
            if c.kind() == "import_statement" {
                if let Some(src) = c.child_by_field_name("source") {
                    let raw = read_text(src, source);
                    let raw = raw.trim_matches(|ch| matches!(ch, '"' | '\'' | '`'));
                    let external = match super::resolution_js::resolve_js_import_target(raw, path) {
                        None => false,
                        Some((_, None)) => true,
                        Some((_, Some(p))) => {
                            p.components().any(|c| c.as_os_str() == "node_modules")
                        }
                    };
                    if external {
                        let mut cursor = c.walk();
                        for clause in c
                            .children(&mut cursor)
                            .filter(|k| k.kind() == "import_clause")
                        {
                            clause_names(clause, source, bound);
                        }
                    }
                }
                continue;
            }
            walk(c, source, path, bound);
        }
    }
    let mut bound = BTreeSet::new();
    walk(root, source, path, &mut bound);
    bound
}
