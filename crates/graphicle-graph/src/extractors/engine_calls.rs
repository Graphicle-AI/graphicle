// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py
//! Call traversal, scoped receivers, indirect dispatch and final graph assembly.
use super::{
    base::{file_stem, is_language_builtin, make_id, read_text},
    engine::{Engine, MAX_ANCESTORS, Table, next_bases},
    engine_cpp::*,
    engine_ruby,
    engine_scope::*,
    engine_types::*,
    resolution_js as js,
    scala_scopes::{Receiver, ScalaScopes},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::Rc,
};
use tree_sitter::Node;

// PHP language constructs written like functions. `empty($x)`, `isset($a)`,
// `eval($s)` and `die($m)` parse as an ordinary function_call_expression, but a
// reserved word can only ever be a method name (`public function empty()`), so
// binding the bare call by name tied every `empty($x)` to that method (#3830).
// Bare calls only: `$bag->empty()` is a member call and still resolves.
const PHP_LANGUAGE_CONSTRUCTS: [&str; 8] = [
    "array", "die", "empty", "eval", "exit", "isset", "list", "unset",
];

#[derive(Default)]
pub(crate) struct Receivers {
    java: Table,
    csharp: Option<CsharpReceiverTable>,
    ruby: BTreeMap<String, Option<String>>,
    ruby_locals: BTreeSet<String>,
}
#[derive(Default)]
struct Call {
    name: Option<String>,
    member: bool,
    receiver: Option<String>,
    this_field: bool,
    qualified: Option<String>,
    kotlin_object: Option<String>,
    /// Kotlin `x.m()` / `this.x.m()`: the receiver variable, and its
    /// declared type (`Some("")` when a binding hides it untyped), Graphify
    /// 0.9.114.
    kotlin_receiver: Option<String>,
    kotlin_receiver_type: Option<String>,
    /// Kotlin `f().m()`: the receiver call (by node id), its name segments
    /// and, for `Q.f()`, the type `Q` names (Graphify 0.9.131, #6106).
    kotlin_call_receiver: Option<(usize, Vec<String>, Option<String>)>,
    /// `self`/`this`/`super` receiver of a self-call (0.9.75).
    self_receiver: Option<&'static str>,
    /// PHP `Helper::format()`: a member call on the scope, always deferred
    /// to the corpus PHP resolver (0.9.87, #3872).
    scoped: bool,
    /// C# `x.F.M()` / `xs[i].M()`: the receiver's type, then the member read
    /// on it (0.9.83, #4246).
    csharp_chain: Option<Vec<String>>,
    /// C# `T.P.M()`: the chain is a type path, not a value's members
    /// (`receiver_path`, Graphify 0.9.115, #5376).
    csharp_path: Option<Vec<String>>,
    /// C# `this.x.M()`: the receiver is the field, whatever local or
    /// parameter is named `x` (Graphify 0.9.133, #6262).
    csharp_this_field: bool,
    /// Java: a receiver that is itself an expression (0.9.88, #4304).
    java_chain: Option<Value>,
    /// Python `Cls().m()`: the class its constructor receiver names and the
    /// module a function's own import takes it from ("" for none), Graphify
    /// 0.9.129, #5927.
    python_ctor: Option<(String, String)>,
    /// C++ `a.b->m()`: the callee is a `field_expression`, with its receiver
    /// chain and the local binding the chain's root names (Graphify 0.9.105).
    cpp_field: bool,
    cpp_chain: Vec<(String, String)>,
    cpp_binding: Option<CppBinding>,
    /// C++ `x.template m<T>()`: the member is not a plain field name.
    cpp_templated_member: bool,
    /// TypeScript `const r = port.reader; r.read()`: the alias's declared
    /// type and whether it is imported (Graphify 0.9.122, #5529).
    ts_property_receiver: Option<(String, bool)>,
    /// TypeScript `deps.port.inspect()` off an explicitly typed parameter:
    /// `[shape, [[property, asserted], ...]]` (Graphify 0.9.123, #5585).
    ts_property_path: Option<Value>,
    /// TypeScript `const { m } = param; m()`: a member call through a
    /// destructured method (Graphify 0.9.124, #5612).
    ts_destructured_method: bool,
    /// JS/TS `new X().m()` / `new ns.X().m()`: the receiver is the
    /// constructed type, and the namespace that qualifies it (Graphify
    /// 0.9.132, #6057).
    ts_new_receiver: bool,
    ts_new_namespace: Option<String>,
    /// Python `pkg.mod.f()`: the dotted module path the receiver spells
    /// (Graphify 0.9.132, #6168).
    python_dotted: Option<String>,
    /// PHP: the receiver is the `$this` variable itself (`$this->m()`), not
    /// a property called `this` (Graphify 0.9.132, #6125).
    php_this: bool,
    /// Scala `x.m()`: the class `x` is declared to be, "" when unknown
    /// (Graphify 0.9.134, #6338).
    scala_receiver_type: String,
    /// Ruby `self.class.m()` directly inside a class (Graphify 0.9.134,
    /// #6319).
    ruby_self_class: bool,
}
fn upper(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}
fn python_values(n: Node<'_>) -> Vec<Node<'_>> {
    if n.kind_name() == "dictionary" {
        children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "pair")
            .filter_map(|p| p.child_by_field_name("value"))
            .filter(|v| v.kind_name() == "identifier")
            .collect()
    } else {
        children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "identifier")
            .collect()
    }
}
/// `_python_dispatch_value_attrs` (Graphify 0.9.99, #1566): the
/// `module.func` values of a dict/list/set/tuple literal, at the value
/// positions of [`python_values`]; only a bare-name receiver qualifies.
fn python_value_attrs(n: Node<'_>) -> Vec<Node<'_>> {
    let values: Vec<Node<'_>> = if n.kind_name() == "dictionary" {
        children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "pair")
            .filter_map(|p| p.child_by_field_name("value"))
            .collect()
    } else {
        children(n)
    };
    values
        .into_iter()
        .filter(|v| v.kind_name() == "attribute")
        .filter(|v| {
            v.child_by_field_name("object")
                .is_some_and(|o| o.kind_name() == "identifier")
                && v.child_by_field_name("attribute").is_some()
        })
        .collect()
}
fn ref_values(n: Option<Node<'_>>) -> Vec<Node<'_>> {
    match n {
        Some(n) if n.kind_name() == "identifier" => vec![n],
        Some(n) if n.kind_name() == "expression_list" => children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "identifier")
            .collect(),
        _ => vec![],
    }
}
/// `_lexical_class_bases` (0.9.83, #4252): the supertypes of each class, for
/// [`Engine::lexical_call_target`]. Targets named in `interfaces` (C#: those
/// the file declares) are left out. A base declared further down the file is
/// still a sourceless stub during the call walk, so it is read as the one
/// class of this file that bears its name; an anonymous class (a class inside
/// a method) is labelled with the type after its `new`, read the same way.
#[allow(clippy::too_many_arguments)]
fn lexical_class_bases(
    edges: &[Value],
    relations: &[&str],
    label_by_id: &BTreeMap<&str, &str>,
    nid_to_sf: &BTreeMap<&str, &str>,
    method_owner: &Table,
    methods_by_owner: &BTreeMap<(String, String), String>,
    class_parent: &Table,
    interfaces: &BTreeSet<String>,
) -> BTreeMap<String, Vec<String>> {
    let supers: Vec<(&str, &str)> = edges
        .iter()
        .filter(|e| relations.contains(&e["relation"].as_str().unwrap_or("")))
        .filter_map(|e| Some((e["source"].as_str()?, e["target"].as_str()?)))
        .filter(|(_, target)| {
            !label_by_id
                .get(target)
                .is_some_and(|label| interfaces.contains(*label))
        })
        .collect();
    let mut by_name: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut listed = BTreeSet::new();
    for id in methods_by_owner
        .keys()
        .map(|(owner, _)| owner.as_str())
        .chain(supers.iter().map(|(source, _)| *source))
    {
        // An anonymous class is labelled with its base, not its own name.
        if !listed.insert(id)
            || class_parent
                .get(id)
                .is_some_and(|outer| method_owner.contains_key(outer))
        {
            continue;
        }
        by_name
            .entry(label_by_id.get(id).copied().unwrap_or(""))
            .or_default()
            .push(id);
    }
    let unique = |label: &str| {
        by_name
            .get(label)
            .filter(|named| named.len() == 1)
            .map(|named| named[0].to_string())
    };
    let mut bases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (source, target) in &supers {
        let mut target = target.to_string();
        if nid_to_sf
            .get(target.as_str())
            .is_none_or(|sf| sf.is_empty())
            && let Some(local) = unique(label_by_id.get(target.as_str()).copied().unwrap_or(""))
        {
            target = local;
        }
        bases.entry(source.to_string()).or_default().push(target);
    }
    for (id, outer) in class_parent {
        if method_owner.contains_key(outer) {
            let label = label_by_id.get(id.as_str()).copied().unwrap_or("");
            let base = label
                .split('<')
                .next()
                .unwrap_or("")
                .trim_matches(crate::dedup_strings::whitespace);
            if let Some(local) = unique(base) {
                bases.entry(id.clone()).or_default().push(local);
            }
        }
    }
    bases
}
impl<'a, 't> Engine<'a, 't> {
    /// `_LEXICAL_CALL_LANGUAGES` (0.9.83, #4252) with the relations that
    /// bring a supertype's methods into a class: a Java interface's and a
    /// Scala trait's are inherited, a C# interface's are not.
    /// The in-file target of a Kotlin member call (Graphify 0.9.114): through
    /// the receiver's declared type when this file declares exactly one type
    /// of that name, else by the bare name only when one declaration here
    /// carries it.
    /// Kotlin: each method's owner by its `method` edge, the first winning.
    fn kotlin_method_owners(&mut self) -> &BTreeMap<String, String> {
        if self.kotlin_method_owner.is_none() {
            let mut owners = BTreeMap::new();
            for e in &self.edges {
                if e["relation"] == "method" {
                    owners
                        .entry(e["target"].as_str().unwrap_or("").to_string())
                        .or_insert_with(|| e["source"].as_str().unwrap_or("").to_string());
                }
            }
            self.kotlin_method_owner = Some(owners);
        }
        self.kotlin_method_owner.as_ref().unwrap()
    }
    /// Kotlin's pick among the overloads a call's name found (Graphify
    /// 0.9.132, #6118): inside a companion only its own functions are in
    /// scope; inside the class, `this` wins over the companion, which is
    /// tried only when nothing fits. Each pool drops the overloads the
    /// arguments cannot bind to, then picks by count, by literal argument
    /// types among same-count overloads, then the first that fits; a spread
    /// fills only a `vararg`. Returns the pick and the peers the fallback
    /// reads (the companion's own inside a companion).
    fn kotlin_pick_overload(
        &self,
        call: Node<'_>,
        peers: &[KotlinOverload],
        call_argc: Option<i64>,
    ) -> (Option<String>, Vec<KotlinOverload>) {
        let in_companion = kotlin_in_companion(call);
        let scoped = peers
            .iter()
            .filter(|(_, _, meta)| {
                meta["signature"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("companion ")
                    == in_companion
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut peers = peers.to_vec();
        let mut pools = vec![];
        if !scoped.is_empty() && scoped.len() < peers.len() {
            if in_companion {
                peers = scoped.clone();
            }
            pools.push(scoped);
        }
        pools.push(peers.clone());
        let params = &self.kotlin_params;
        for pool in pools {
            let applicable = kotlin_applicable(&pool, call, self.source, params);
            let pool = if applicable.is_empty() {
                pool
            } else {
                applicable
            };
            let ids = |list: &[KotlinOverload]| -> Vec<(String, Value)> {
                list.iter()
                    .map(|(_, id, meta)| (id.clone(), meta.clone()))
                    .collect()
            };
            let pool_ids = ids(&pool);
            fn as_refs(list: &[(String, Value)]) -> Vec<(&str, &Value)> {
                list.iter().map(|(id, meta)| (id.as_str(), meta)).collect()
            }
            let argc_fits = if call_argc.is_some() {
                pool.iter()
                    .filter(|(_, id, meta)| {
                        first_fitting_overload([(id.as_str(), meta)], call_argc).is_some()
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                pool.clone()
            };
            let mut picked = csharp_pick_overload(as_refs(&pool_ids), call_argc)
                .map(str::to_string)
                .or_else(|| {
                    (argc_fits.len() > 1)
                        .then(|| kotlin_pick_by_literals(&argc_fits, call, self.source, params))
                        .flatten()
                })
                .or_else(|| {
                    first_fitting_overload(as_refs(&pool_ids), call_argc).map(str::to_string)
                });
            if picked.is_none() && call_argc.is_none() && call.kind_name() == "call_expression" {
                // Only a spread leaves the count unknown, and it can only
                // fill a vararg; named arguments must name real parameters.
                let named = kotlin_named_args(call, self.source);
                let spread_fits = pool
                    .iter()
                    .filter(|(_, id, meta)| {
                        crate::build::truthy(&meta["variadic"])
                            && named
                                .iter()
                                .all(|name| params.get(id).is_some_and(|p| p.names.contains(name)))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                picked = (spread_fits.len() > 1)
                    .then(|| kotlin_pick_by_literals(&spread_fits, call, self.source, params))
                    .flatten()
                    .or_else(|| spread_fits.first().map(|(_, id, _)| id.clone()));
            }
            if picked.is_some() {
                return (picked, peers);
            }
        }
        (None, peers)
    }
    /// Whether `caller`'s call of its own name through the receiver call
    /// `factory` is real recursion (Graphify 0.9.131, #6106): the factory
    /// is one method, of the caller's class (or of the one type `Q` names
    /// in `Q.f()`), not overloaded, and returns the caller's class. The
    /// factory call is settled here too, so it cannot fall back to a bare
    /// name.
    fn kotlin_recursion_through_factory(
        &mut self,
        caller: &str,
        factory: usize,
        parts: &[String],
        qualifier_type: Option<&str>,
    ) -> bool {
        let Some(owner) = self.kotlin_method_owners().get(caller).cloned() else {
            return false;
        };
        self.ensure_kotlin_tables();
        self.ensure_kotlin_returns();
        let (types, methods, _) = self.kotlin_tables.as_ref().unwrap();
        let factory_owner = match parts {
            [_] => Some(owner.clone()),
            [_, _] => qualifier_type
                .and_then(|t| types.get(t))
                .filter(|found| found.len() == 1)
                .map(|found| found[0].clone()),
            _ => None,
        };
        let Some(factory_owner) = factory_owner else {
            return false;
        };
        let Some(found) = methods
            .get(&(factory_owner, parts.last().cloned().unwrap_or_default()))
            .cloned()
        else {
            return false;
        };
        let mut method = Some(found);
        let (returns, overloaded) = self.kotlin_returns.as_ref().unwrap();
        if method.as_ref().is_some_and(|m| overloaded.contains(m)) {
            method = None;
        }
        let proven = method
            .as_ref()
            .is_some_and(|m| returns.get(m) == Some(&owner));
        self.kotlin_factory_targets.insert(factory, method);
        proven
    }
    /// The Kotlin return-type and overload tables of
    /// [`Engine::kotlin_returns`].
    fn ensure_kotlin_returns(&mut self) {
        if self.kotlin_returns.is_some() {
            return;
        }
        let owners = self.kotlin_method_owners().clone();
        let labels: BTreeMap<&str, &str> = self
            .nodes
            .iter()
            .map(|n| {
                (
                    n["id"].as_str().unwrap_or(""),
                    n["label"].as_str().unwrap_or(""),
                )
            })
            .collect();
        let mut first: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut overloaded = BTreeSet::new();
        let mut returns: BTreeMap<String, String> = BTreeMap::new();
        for e in &self.edges {
            let source = e["source"].as_str().unwrap_or("");
            let target = e["target"].as_str().unwrap_or("");
            if e["relation"] == "method" {
                // Overloads can share a node id: a repeated method edge on
                // one owner marks the method.
                let name = labels
                    .get(target)
                    .copied()
                    .unwrap_or("")
                    .trim_matches(['(', ')'])
                    .trim_start_matches('.')
                    .to_string();
                match first.get(&(source.to_string(), name.clone())) {
                    Some(found) => {
                        overloaded.insert(found.clone());
                    }
                    None => {
                        first.insert((source.to_string(), name), target.to_string());
                    }
                }
            } else if e["context"] == "return_type" {
                // Aliases are followed by name, for call resolution only.
                let mut resolved_target = target.to_string();
                let name = self
                    .type_paths
                    .get(target)
                    .map(String::as_str)
                    .or_else(|| labels.get(target).copied())
                    .unwrap_or("")
                    .to_string();
                if self.kotlin_aliases.contains_key(&name)
                    && let Some(expanded) = kotlin_alias_target(&name, &self.kotlin_aliases)
                    && let Some(resolved) = self.decl.lookup_in(expanded, &["type"])
                    && self.type_paths.get(&resolved).map(String::as_str) == Some(expanded)
                {
                    resolved_target = resolved;
                }
                returns.insert(source.to_string(), resolved_target);
            }
        }
        let owner_labels: BTreeMap<&str, &str> = self
            .nodes
            .iter()
            .map(|n| {
                (
                    n["id"].as_str().unwrap_or(""),
                    n["label"].as_str().unwrap_or(""),
                )
            })
            .collect();
        for (method, body) in &self.bodies {
            if let Some(owner) = owners.get(method) {
                let owner_label = owner_labels.get(owner.as_str()).copied().unwrap_or("");
                if kotlin_returns_this(*body, owner_label, self.source) {
                    returns.insert(method.clone(), owner.clone());
                }
            }
        }
        self.kotlin_returns = Some((returns, overloaded));
    }
    fn kotlin_member_target(
        &mut self,
        receiver: &str,
        receiver_type: &str,
        callee: &str,
    ) -> Option<String> {
        self.ensure_kotlin_tables();
        let (types, methods, counts) = self.kotlin_tables.as_ref().unwrap();
        let local_object = self.kotlin_file_objects.contains(receiver);
        if !receiver_type.is_empty() {
            let found = types
                .get(receiver_type)
                .filter(|owners| owners.len() == 1)
                .and_then(|owners| methods.get(&(owners[0].clone(), callee.to_string())))
                .cloned();
            if found.is_none() && receiver_type == receiver && local_object {
                return self.kotlin_object_fallback(receiver_type, callee);
            }
            return found;
        }
        // An untyped receiver: the bare name, only when nothing else here
        // shares it. A local object's name hidden by an untyped value is no
        // evidence at all (Graphify 0.9.133, #6234).
        if !local_object && counts.get(callee) == Some(&1) {
            return self.labels.get(callee).cloned();
        }
        None
    }
    /// `_kotlin_object_fallback` (Graphify 0.9.133, #6234): a member a local
    /// object inherits in this file, or an extension on it or a supertype:
    /// the one callable of that name, never a method of an unrelated type.
    fn kotlin_object_fallback(&mut self, receiver: &str, name: &str) -> Option<String> {
        self.ensure_kotlin_tables();
        if self.kotlin_tables.as_ref().unwrap().2.get(name) != Some(&1) {
            return None;
        }
        let target = self.labels.get(name).cloned()?;
        let owner = self
            .kotlin_method_owners()
            .get(&target)
            .cloned()
            .and_then(|owner| self.type_paths.get(&owner).cloned());
        let extended = self.kotlin_extensions.get(&target);
        let mut pending = vec![receiver];
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        while let Some(current) = pending.pop() {
            if seen.contains(current) {
                continue;
            }
            if owner.as_deref() == Some(current)
                || extended.is_some_and(|types| types.contains(current))
            {
                return Some(target);
            }
            seen.insert(current);
            pending.extend(
                self.kotlin_type_bases
                    .get(current)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
        None
    }
    /// The Kotlin tables of [`Engine::kotlin_tables`].
    fn ensure_kotlin_tables(&mut self) {
        if self.kotlin_tables.is_none() {
            let labels = self
                .nodes
                .iter()
                .map(|n| {
                    (
                        n["id"].as_str().unwrap_or(""),
                        n["label"].as_str().unwrap_or(""),
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let bare = |label: &str| {
                label
                    .trim_matches(['(', ')'])
                    .trim_start_matches('.')
                    .to_string()
            };
            let mut methods: BTreeMap<(String, String), String> = BTreeMap::new();
            for e in &self.edges {
                if e["relation"] == "method" {
                    let source = e["source"].as_str().unwrap_or("");
                    let target = e["target"].as_str().unwrap_or("");
                    let name = bare(labels.get(target).copied().unwrap_or(""));
                    methods
                        .entry((source.to_string(), name))
                        .or_insert_with(|| target.to_string());
                }
            }
            let mut types: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for owner in methods.keys().map(|(o, _)| o).collect::<BTreeSet<_>>() {
                types
                    .entry(
                        labels
                            .get(owner.as_str())
                            .copied()
                            .unwrap_or("")
                            .to_string(),
                    )
                    .or_default()
                    .push(owner.clone());
            }
            let mut counts: BTreeMap<String, usize> = BTreeMap::new();
            for n in &self.nodes {
                let label = n["label"].as_str().unwrap_or("");
                if label.ends_with("()") {
                    *counts.entry(bare(label)).or_default() += 1;
                }
            }
            self.kotlin_tables = Some((types, methods, counts));
        }
    }
    pub(crate) fn lexical_relations(&self) -> Option<&'static [&'static str]> {
        match self.config.ts_module.as_str() {
            "tree_sitter_java" | "tree_sitter_c_sharp" => Some(&["inherits", "implements"]),
            "tree_sitter_scala" => Some(&["inherits", "mixes_in"]),
            "tree_sitter_cpp" => Some(&["inherits"]),
            _ => None,
        }
    }
    pub(crate) fn lexical_language(&self) -> bool {
        self.lexical_relations().is_some()
    }
    /// The in-file target of a Scala member call (Graphify 0.9.134, #6338):
    /// the method of the caller's own class, or of the one class of this file
    /// the receiver is declared to be, or a class nested in it.
    fn scala_member_target(
        &mut self,
        caller: &str,
        callee: &str,
        own: Option<&str>,
        receiver_type: &str,
    ) -> Option<String> {
        let owner = match (own, self.method_owner.get(caller)) {
            (Some(_), Some(owner)) => owner.clone(),
            _ => match self.scala_members.types.get(receiver_type)?.as_slice() {
                [only] if !receiver_type.is_empty() => only.clone(),
                _ => return None,
            },
        };
        self.scala_members
            .target(
                &owner,
                callee,
                &self.methods_by_owner,
                &self.lexical_bases,
                own == Some("super"),
            )
            .or_else(|| {
                self.scala_members
                    .nested
                    .get(&(owner, callee.to_string()))
                    .cloned()
            })
    }
    /// `_lexical_call_target` (0.9.83, #4252): the in-file target of an
    /// unqualified `m()`. The nearest class that has an `m`: the caller's
    /// own class and its in-file bases (nearest first), then the class around
    /// it, outward; an anonymous class steps out through the method holding
    /// it. Two hits on one level tie and bind nothing; a name no class on the
    /// path declares keeps the file-wide lookup.
    fn lexical_call_target(&self, caller: &str, callee: &str) -> Option<String> {
        let mut class = Some(
            self.method_owner
                .get(caller)
                .cloned()
                .unwrap_or_else(|| caller.to_string()),
        );
        let mut visited = BTreeSet::new();
        while let Some(current) = class.filter(|c| !c.is_empty() && !visited.contains(c)) {
            visited.insert(current.clone());
            let mut level = vec![current.clone()];
            let mut seen = BTreeSet::new();
            while !level.is_empty() {
                seen.extend(level.iter().cloned());
                let hits: BTreeSet<&String> = level
                    .iter()
                    .filter_map(|c| self.methods_by_owner.get(&(c.clone(), callee.to_string())))
                    .collect();
                if !hits.is_empty() {
                    return if hits.len() == 1 {
                        hits.into_iter().next().cloned()
                    } else {
                        None
                    };
                }
                level = next_bases(&self.lexical_bases, &level, &seen);
            }
            class = self
                .class_parent
                .get(&current)
                .filter(|outer| !outer.is_empty())
                .map(|outer| self.method_owner.get(outer).unwrap_or(outer).clone());
        }
        self.labels.get(callee).cloned()
    }
    /// Python member-call stamps for the corpus resolvers: `self.X.m()`'s
    /// class (0.9.80, #2860), a typed receiver (#4198) and
    /// `super(Cls, obj).m()`, whose MRO starts after `Cls` (0.9.81).
    fn python_member_stamps(&mut self, n: Node<'t>, caller: &str, call: &Call, raw: &mut Value) {
        let object = n
            .child_by_field_name("function")
            .and_then(|f| f.child_by_field_name("object"));
        if let Some(attr) = python_self_attr(object, self.source)
            && let Some(Some(class)) = self
                .method_owner
                .get(caller)
                .and_then(|owner| self.python_attr_types.get(owner))
                .and_then(|fields| fields.get(&attr))
        {
            raw["_python_self_attr_type"] = json!(class);
        }
        if let Some(receiver) = call.receiver.as_deref().filter(|r| !r.is_empty()) {
            if let Some(Some(class)) = self
                .python_var_types
                .get(caller)
                .and_then(|table| table.get(receiver))
            {
                raw["receiver_type"] = json!(class);
            } else if let Some(site) = self
                .python_factory_bindings
                .get(caller)
                .and_then(|table| table.get(receiver))
            {
                // A member-call result: the resolver types it from the
                // producer's return annotation (Graphify 0.9.96).
                raw["_python_receiver_factory"] = json!(site);
            } else if self
                .python_fixture_params
                .get(caller)
                .is_some_and(|params| params.contains(receiver))
            {
                // A fixture parameter: typed by the resolver from the fixture
                // pytest would pick for it (0.9.92, #4332).
                raw["_python_fixture_param"] = json!(true);
            } else if let Some((class, shadow)) = self.python_module_instances.get_mut(receiver)
                && !shadow.is_shadowed(n, receiver, self.source)
            {
                // A module-level instance of a proved class (Graphify 0.9.102).
                raw["receiver_type"] = json!(class);
                raw["_python_module_instance"] = json!(true);
            }
        }
        if call.receiver.as_deref() == Some("super")
            && object
                .and_then(|o| o.child_by_field_name("arguments"))
                .is_some_and(|args| !named(args).is_empty())
        {
            raw["_python_super_args"] = json!(true);
        }
    }
    /// `class` and its in-file ancestors through `inherits` edges, nearest
    /// first (`_fields_up_chain`'s walk). The bases come from
    /// `Engine::local_bases`, and the [`MAX_ANCESTORS`] nearest are read: this
    /// runs for every class of the file.
    fn up_chain(&self, class: &str) -> Vec<String> {
        let mut order = vec![];
        let mut queue = VecDeque::from([class]);
        let mut seen = BTreeSet::new();
        while let Some(cls) = queue.pop_front() {
            if cls.is_empty() || !seen.insert(cls) {
                continue;
            }
            order.push(cls.to_string());
            if order.len() >= MAX_ANCESTORS {
                break;
            }
            queue.extend(
                self.local_bases
                    .get(cls)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
        order
    }
    pub(crate) fn scan_external(&mut self, n: Node<'t>) {
        for c in children(n) {
            if c.kind_name() == "import_statement" {
                if let Some(src) = c.child_by_field_name("source") {
                    let raw = self.text(src);
                    let raw = raw.trim_matches(['\'', '"', '`']);
                    let external =
                        js::resolve_js_import_target(raw, &self.path).is_some_and(|(_, p)| {
                            p.is_none_or(|p| {
                                p.components().any(|c| c.as_os_str() == "node_modules")
                            })
                        });
                    if external && let Some(clause) = first_child(c, &["import_clause"]) {
                        for c in children(clause) {
                            if c.kind_name() == "identifier" {
                                self.external.insert(self.text(c));
                            } else if c.kind_name() == "namespace_import" {
                                for c in children(c)
                                    .into_iter()
                                    .filter(|c| c.kind_name() == "identifier")
                                {
                                    self.external.insert(self.text(c));
                                }
                            } else if c.kind_name() == "named_imports" {
                                for spec in children(c)
                                    .into_iter()
                                    .filter(|c| c.kind_name() == "import_specifier")
                                {
                                    if let Some(ident) = children(spec)
                                        .into_iter()
                                        .rfind(|c| c.kind_name() == "identifier")
                                    {
                                        self.external.insert(self.text(ident));
                                    }
                                }
                            }
                        }
                    }
                }
                continue;
            }
            self.scan_external(c);
        }
    }
    pub(crate) fn require_js(&mut self, n: Node<'t>, caller: &str) -> bool {
        if !matches!(
            n.kind_name(),
            "lexical_declaration" | "variable_declaration"
        ) {
            return false;
        }
        let mut found = false;
        for d in children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "variable_declarator")
        {
            let value = d.child_by_field_name("value");
            let Some(call) = find_require_call(value) else {
                continue;
            };
            if call
                .child_by_field_name("function")
                .is_none_or(|c| self.text(c) != "require")
            {
                continue;
            }
            let line = n.start_position().row + 1;
            let Some(path) = self.require_import_edge(call, caller, line) else {
                continue;
            };
            found = true;
            let mut names = vec![];
            if let Some(name) = d
                .child_by_field_name("name")
                .filter(|n| n.kind_name() == "object_pattern")
            {
                for prop in children(name) {
                    if prop.kind_name() == "shorthand_property_identifier_pattern" {
                        names.push(self.text(prop));
                    } else if prop.kind_name() == "pair_pattern"
                        && let Some(k) = prop.child_by_field_name("key")
                    {
                        names.push(self.text(k));
                    }
                }
            } else if let Some(v) = value.filter(|v| v.kind_name() == "member_expression")
                && let Some(p) = v.child_by_field_name("property")
            {
                names.push(self.text(p));
            }
            if let Some(path) = path {
                let stem = file_stem(&path);
                for name in names {
                    self.edge(
                        caller,
                        &make_id([stem.as_str(), name.as_str()]),
                        "imports",
                        line,
                        Some("import"),
                        Value::Null,
                    );
                    // Followed through a barrel to the declaring file by the
                    // symbol pass, which drops both keys (Graphify 0.9.105,
                    // #5034).
                    let edge = self.edges.last_mut().unwrap();
                    edge["_require_target_file"] = json!(crate::fsutil::path_string(&path));
                    edge["_require_imported_name"] = json!(name);
                }
            }
        }
        found
    }
    /// `_js_require_import_edge` (Graphify 0.9.127, #5731): the
    /// `imports_from` edge for a `require('<string>')` call. Returns the
    /// resolved target path (None when unresolved), or None when the call
    /// has no string-literal specifier or it cannot be resolved at all (no
    /// edge then).
    #[allow(clippy::option_option)]
    pub(crate) fn require_import_edge(
        &mut self,
        call: Node<'t>,
        caller: &str,
        line: usize,
    ) -> Option<Option<std::path::PathBuf>> {
        let arg = call
            .child_by_field_name("arguments")
            .and_then(|a| first_child(a, &["string"]))?;
        let raw = self.text(arg);
        let raw = raw.trim_matches(['\'', '"', '`', ' ']);
        if raw.is_empty() {
            return None;
        }
        let (mut target, mut path) = js::resolve_js_import_target(raw, &self.path)?;
        // A relative specifier with no file behind it resolves to the
        // attempted absolute path; minting an id from that bakes the
        // checkout location into the graph (0.9.78, #4155).
        if path.as_ref().is_some_and(|p| !crate::inputs::is_file(p)) {
            target = make_id(["ref", raw]);
            path = None;
        }
        self.edge(
            caller,
            &target,
            "imports_from",
            line,
            Some("import"),
            Value::Null,
        );
        if let Some(path) = &path {
            self.edges.last_mut().unwrap()["target_file"] = json!(path);
        }
        Some(path)
    }
    fn dynamic_import(&mut self, n: Node<'t>, caller: &str) -> bool {
        let function = n
            .child_by_field_name("function")
            .or_else(|| n.child(0).filter(|c| self.text(*c) == "import"));
        if function.is_none_or(|f| self.text(f) != "import") {
            return false;
        }
        // A TypeScript import type is no runtime dependency (Graphify
        // 0.9.103, #4992).
        if super::engine_scope::js_import_is_type_only(n) {
            return true;
        }
        if let Some(args) = n.child_by_field_name("arguments") {
            for a in children(args) {
                let raw = match a.kind_name() {
                    "template_string" => {
                        if first_child(a, &["template_substitution"]).is_some() {
                            break;
                        }
                        self.text(a).trim_matches('`').to_string()
                    }
                    "string" => self.text(a).trim_matches(['\'', '"', ' ']).into(),
                    _ => continue,
                };
                if let Some((target, path)) = js::resolve_js_import_target(&raw, &self.path)
                    && self.seen_dynamic.insert((caller.into(), target.clone()))
                {
                    self.edge(
                        caller,
                        &target,
                        "imports_from",
                        n.start_position().row + 1,
                        Some("import"),
                        Value::Null,
                    );
                    let e = self.edges.last_mut().unwrap();
                    e["deferred"] = json!(true);
                    if let Some(p) = path {
                        e["target_file"] = json!(p);
                    }
                }
                break;
            }
        }
        true
    }
    fn call_name(&self, n: Node<'t>, receivers: &Receivers) -> Call {
        let mut c = Call::default();
        let text = |n: Node<'_>| self.text(n);
        if self.is("swift") && n.kind_name() == "macro_invocation" {
            // A freestanding macro call `#stringify(...)` (0.9.93, #4551) names a
            // free top-level macro, never a method on `self`: it resolves by bare
            // name, and an unknown `#name` stays unresolved.
            c.name = first_child(n, &["simple_identifier"]).map(text);
            return c;
        }
        if self.is("swift") || self.is("kotlin") || self.is("scala") {
            let mut first = n.child(0);
            // Kotlin parses `!isEmpty()` / `-bonus()` as `(!isEmpty)()`: the
            // call belongs to the operand (Graphify 0.9.113).
            while self.is("kotlin")
                && let Some(f) = first.filter(|f| f.kind_name() == "unary_expression")
            {
                first = f.child_by_field_name("argument");
            }
            // Swift parses `a + f()` as `(a + f)()` and `!f()` as `(!f)()`
            // (Graphify 0.9.113).
            if self.is("swift") {
                first = swift_operand_tail(first);
            }
            if let Some(first) = first {
                if ["identifier", "simple_identifier"].contains(&first.kind_name()) {
                    c.name = Some(text(first));
                    if self.is("swift") && first.kind_name() == "simple_identifier" {
                        // Inside a method a bare `save()` is `self.save()`.
                        c.self_receiver = Some("self");
                    }
                } else if matches!(
                    first.kind_name(),
                    "navigation_expression" | "field_expression"
                ) {
                    c.member = true;
                    c.name = first.child_by_field_name("field").map(text).or_else(|| {
                        children(first).into_iter().rev().find_map(|c| {
                            if ["simple_identifier", "identifier"].contains(&c.kind_name()) {
                                Some(text(c))
                            } else if c.kind_name() == "navigation_suffix" {
                                first_child(c, &["simple_identifier"]).map(text)
                            } else {
                                None
                            }
                        })
                    });
                    if self.is("swift") {
                        let recv = swift_operand_tail(first.child(0));
                        c.receiver = swift_receiver_name(recv, self.source);
                        c.self_receiver = match recv.map(|r| r.kind_name()) {
                            Some("self_expression") => Some("self"),
                            Some("super_expression") => Some("super"),
                            _ => None,
                        };
                    } else if self.is("kotlin") {
                        // The chain's identifier segments, read from the tree
                        // (`_kotlin_nav_identifier_segments`): a safe call
                        // `x?.m()` and a negated `!X.m()` keep theirs
                        // (Graphify 0.9.131, #6112).
                        let segments = kotlin_nav_identifier_segments(first, self.source);
                        if let Some(seg) = segments.as_ref().filter(|seg| seg.len() >= 3) {
                            c.qualified = Some(seg[..seg.len() - 1].join("."));
                        }
                        // `x.m()` / `this.x.m()` names a method of x's
                        // declared type (Graphify 0.9.114).
                        let mut this_field = false;
                        if let Some(seg) = segments.as_ref().filter(|s| s.len() == 2) {
                            // A local object resolves through its owner,
                            // after checking for a shadowing value (Graphify
                            // 0.9.133, #6234); any other capitalized name is
                            // an object or class of another file.
                            if upper(&seg[0]) && !self.kotlin_file_objects.contains(&seg[0]) {
                                c.kotlin_object = Some(seg[0].clone());
                            } else {
                                c.kotlin_receiver = Some(seg[0].clone());
                            }
                        } else if let Some(head) = named(first).into_iter().next()
                            && head.kind_name() == "super_expression"
                        {
                            // `super.m()` names a method of the base chain,
                            // never the caller's own (Graphify 0.9.133,
                            // #6238).
                            c.self_receiver = Some("super");
                        } else if let Some(head) = named(first).into_iter().next() {
                            if let Some((factory, parts)) =
                                kotlin_receiver_call_parts(Some(head), self.source)
                            {
                                let qualifier_type = (parts.len() == 2)
                                    .then(|| {
                                        kotlin_receiver_type(factory, &parts[0], self.source, false)
                                            .or_else(|| upper(&parts[0]).then(|| parts[0].clone()))
                                    })
                                    .flatten();
                                c.kotlin_call_receiver =
                                    Some((factory.id(), parts, qualifier_type));
                            }
                            let parts = named(head);
                            if head.kind_name() == "navigation_expression"
                                && parts.len() == 2
                                && parts[0].kind_name() == "this_expression"
                                && KOTLIN_IDENTIFIERS.contains(&parts[1].kind_name())
                            {
                                c.kotlin_receiver = Some(text(parts[1]));
                                this_field = true;
                            }
                        }
                        if let Some(receiver) = c.kotlin_receiver.clone().filter(|r| !r.is_empty())
                        {
                            c.kotlin_receiver_type =
                                kotlin_receiver_type(n, &receiver, self.source, this_field);
                            if c.kotlin_receiver_type.is_none()
                                && !this_field
                                && self.kotlin_file_objects.contains(&receiver)
                            {
                                c.kotlin_receiver_type = Some(receiver);
                            }
                        }
                    }
                }
            }
            return c;
        }
        if self.is("php") {
            match n.kind_name() {
                "object_creation_expression" => {
                    c.name = first_child(n, &["name", "qualified_name"])
                        .map(text)
                        .map(|s| s.rsplit('\\').next().unwrap_or("").to_string())
                        .filter(|s| {
                            !["self", "static", "parent"].contains(&s.to_lowercase().as_str())
                        });
                }
                "function_call_expression" => {
                    // PHP names are case-insensitive, so `EMPTY($x)` is the same
                    // construct; dropping the name skips the in-file bind and
                    // keeps it out of raw_calls.
                    c.name = n
                        .child_by_field_name("function")
                        .map(text)
                        .filter(|s| !PHP_LANGUAGE_CONSTRUCTS.contains(&s.to_lowercase().as_str()));
                }
                "scoped_call_expression" => {
                    // `Helper::format()` calls `format` on `Helper`, not
                    // `Helper` (0.9.87, #3872).
                    c.member = true;
                    c.scoped = true;
                    c.name = n.child_by_field_name("name").map(text);
                    c.receiver = n.child_by_field_name("scope").map(text);
                }
                _ => {
                    c.member = true;
                    c.name = n.child_by_field_name("name").map(text);
                    // A builtin-named method on a known `$this` receiver
                    // resolves against its owning class (0.9.77).
                    if n.child_by_field_name("object")
                        .is_some_and(|r| text(r) == "$this")
                        && c.name.as_deref().is_some_and(|s| {
                            !s.is_empty() && is_language_builtin(&crate::dedup_strings::casefold(s))
                        })
                    {
                        c.self_receiver = Some("this");
                    }
                    // `$this->greeter->greet()` types the receiver by the
                    // property name, `$greeter->greet()` by the variable; a
                    // longer chain names neither (0.9.89).
                    let object = n.child_by_field_name("object");
                    match object.map(|o| o.kind_name()) {
                        Some("variable_name") => {
                            c.receiver = php_variable_text(object, self.source);
                            c.php_this = c.receiver.as_deref() == Some("this");
                        }
                        // `$this?->p->m()` reads the property as `->` does
                        // (Graphify 0.9.132, #6125).
                        Some("member_access_expression" | "nullsafe_member_access_expression") => {
                            let o = object.unwrap();
                            if php_variable_text(o.child_by_field_name("object"), self.source)
                                .as_deref()
                                == Some("this")
                            {
                                c.receiver = o.child_by_field_name("name").map(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            return c;
        }
        if self.is("c_sharp") {
            if n.kind_name() == "object_creation_expression" {
                if let Some((name, q, qual)) =
                    read_csharp_type_name(n.child_by_field_name("type"), self.source)
                {
                    c.name = Some(name);
                    if q && !qual.is_empty() {
                        c.qualified = Some(qual);
                    }
                }
            } else if let Some(f) = n.child_by_field_name("function") {
                match f.kind_name() {
                    _ if csharp_member_call_parts(f).is_some() => {
                        let (name, receiver) = csharp_member_call_parts(f).unwrap();
                        c.member = true;
                        c.name = name.map(|m| csharp_bare_call_name(m, self.source));
                        if let Some(r) = receiver {
                            if matches!(
                                r.kind_name(),
                                "identifier"
                                    | "this"
                                    | "this_expression"
                                    | "base"
                                    | "base_expression"
                            ) {
                                c.receiver = Some(match r.kind_name() {
                                    "this_expression" => "this".into(),
                                    "base_expression" => "base".into(),
                                    _ => text(r),
                                });
                            } else if r.kind_name() == "member_access_expression" {
                                let inner = r.child_by_field_name("expression");
                                let field = r
                                    .child_by_field_name("name")
                                    .filter(|n| n.kind_name() == "identifier");
                                match (inner, field) {
                                    (Some(inner), Some(field))
                                        if matches!(
                                            inner.kind_name(),
                                            "this" | "this_expression"
                                        ) =>
                                    {
                                        c.receiver = Some(text(field));
                                        c.csharp_this_field = true;
                                    }
                                    // x.F.M(): x's declared type, then its member F,
                                    // resolved cross-file (0.9.83, #4246).
                                    (Some(inner), Some(field))
                                        if inner.kind_name() == "identifier" =>
                                    {
                                        match csharp_scoped_receiver_type(
                                            receivers.csharp.as_ref(),
                                            Some(&text(inner)),
                                            n.start_byte() as i64,
                                        ) {
                                            Some(CsharpBinding::Type(root)) => {
                                                c.csharp_chain = Some(vec![root, text(field)]);
                                            }
                                            // `T.P.M()` / `T.P?.M()` (0.9.115,
                                            // #5376): nothing named T is in
                                            // scope, so T is a type and P a
                                            // static member of it.
                                            None if receivers.csharp.is_some()
                                                && !csharp_receiver_is_declared(
                                                    receivers.csharp.as_ref(),
                                                    &text(inner),
                                                    n.start_byte() as i64,
                                                ) =>
                                            {
                                                c.csharp_chain =
                                                    Some(vec![text(inner), text(field)]);
                                                c.csharp_path = c.csharp_chain.clone();
                                            }
                                            _ => {}
                                        }
                                    }
                                    // `Acme.Audio.Mixer.Reset()`: a dotted
                                    // receiver whose head no local, parameter,
                                    // field or property names is a qualified
                                    // type path, resolved cross-file
                                    // (Graphify 0.9.121, #5473).
                                    (Some(inner), Some(field))
                                        if inner.kind_name() == "member_access_expression"
                                            && field.kind_name() == "identifier"
                                            && receivers.csharp.is_some() =>
                                    {
                                        if let Some(path) =
                                            csharp_identifier_path(Some(r), self.source)
                                            && !csharp_receiver_is_declared(
                                                receivers.csharp.as_ref(),
                                                &path[0],
                                                n.start_byte() as i64,
                                            )
                                        {
                                            c.csharp_path = Some(path);
                                        }
                                    }
                                    _ => {}
                                }
                            } else if r.kind_name() == "element_access_expression" {
                                // xs[i].M() on a `T[]` / `List<T>`: an element is a T.
                                if let Some(inner) = r
                                    .child_by_field_name("expression")
                                    .filter(|i| i.kind_name() == "identifier")
                                    && let Some(CsharpBinding::Type(elem)) =
                                        csharp_scoped_receiver_type(
                                            receivers.csharp.as_ref(),
                                            Some(&format!("{}[]", text(inner))),
                                            n.start_byte() as i64,
                                        )
                                {
                                    c.csharp_chain = Some(vec![elem]);
                                }
                            } else if r.kind_name() == "object_creation_expression" {
                                // new X(...).M(): the receiver is the
                                // constructed X (#1770), typed here now that a
                                // nameless receiver defers (0.9.90).
                                if let Some((name, _, _)) = read_csharp_type_name(
                                    r.child_by_field_name("type"),
                                    self.source,
                                )
                                .filter(|(name, _, _)| !name.is_empty())
                                {
                                    c.csharp_chain = Some(vec![name]);
                                }
                            } else if r.kind_name() == "parenthesized_expression" {
                                // ((IStore)x).M() / (x as IStore).M(): the cast
                                // names the receiver's type (0.9.78, #3797).
                                let inner = named(r).into_iter().next();
                                let cast = inner.and_then(|i| match i.kind_name() {
                                    "cast_expression" => i.child_by_field_name("type"),
                                    "as_expression" => i.child_by_field_name("right"),
                                    _ => None,
                                });
                                if let Some((name, _, _)) = read_csharp_type_name(cast, self.source)
                                    .filter(|(name, _, _)| !name.is_empty())
                                {
                                    c.receiver = Some(name);
                                }
                            }
                        }
                    }
                    "identifier" => c.name = Some(text(f)),
                    "generic_name" => c.name = Some(csharp_bare_call_name(f, self.source)),
                    _ => {
                        c.name = n
                            .child_by_field_name("name")
                            .or_else(|| named(n).into_iter().next())
                            .map(text);
                        if let Some(raw) = c.name.clone()
                            && raw.contains('.')
                        {
                            c.member = true;
                            c.name = raw.rsplit('.').next().map(str::to_string);
                            if raw.matches('.').count() == 1 {
                                c.receiver = raw.split('.').next().map(str::to_string);
                            }
                        }
                    }
                }
            }
            return c;
        }
        if self.is("java") {
            if n.kind_name() == "object_creation_expression" {
                c.name = n
                    .child_by_field_name("type")
                    .map(|ty| java_creation_type(ty, self.source));
                // `new Outer.Inner()`: a qualified name is left to the Java
                // member pass's lexical type lookup (Graphify 0.9.133,
                // #6254).
                c.member = c.name.as_deref().is_some_and(|name| name.contains('.'));
            } else {
                c.name = n.child_by_field_name("name").map(text);
                if let Some(r) = n.child_by_field_name("object") {
                    c.member = true;
                    // `super.m()` records its receiver so resolution can bind
                    // it to the unique superclass (0.9.73).
                    let (receiver, this_field, chain) = java_member_receiver(r, self.source);
                    c.receiver = receiver;
                    c.this_field = this_field;
                    c.java_chain = chain;
                }
            }
            return c;
        }
        if self.is("ruby") {
            c.name = n.child_by_field_name("method").map(text);
            let recv = n.child_by_field_name("receiver");
            if recv.is_none_or(|r| r.kind_name() == "self") {
                // `save(x)` and `self.save` both send to the current object.
                c.self_receiver = Some("self");
            }
            if let Some(r) = recv {
                c.member = true;
                if matches!(
                    r.kind_name(),
                    "identifier" | "constant" | "scope_resolution"
                ) {
                    c.receiver = Some(text(r).trim().into());
                } else {
                    c.ruby_self_class = engine_ruby::is_own_class(r, self.source);
                }
            }
            return c;
        }
        if self.is("cpp") {
            // C++ (Graphify 0.9.105 to 0.9.106): a template argument list is
            // not part of the callee's name, a member call keeps its whole
            // receiver chain, and a scope that names a template parameter
            // (`T::make()`) is no call evidence.
            let Some(f) = n.child_by_field_name("function") else {
                return c;
            };
            match f.kind_name() {
                "identifier" | "template_function" => c.name = cpp_call_name(f, self.source),
                "field_expression" => {
                    c.member = true;
                    c.cpp_field = true;
                    if let Some(field) = f.child_by_field_name("field") {
                        c.name = cpp_call_name(field, self.source);
                        c.cpp_templated_member = field.kind_name() != "field_identifier";
                    }
                    c.cpp_chain = cpp_receiver_chain(f, self.source);
                    if let Some((root, _)) = c.cpp_chain.first() {
                        c.receiver = Some(root.clone());
                    }
                }
                "qualified_identifier" => {
                    c.member = true;
                    if let Some(name) = f.child_by_field_name("name") {
                        c.name = cpp_call_name(name, self.source);
                    }
                    if let Some(scope) = f.child_by_field_name("scope") {
                        c.receiver = Some(text(scope));
                        if cpp_type_is_dependent(scope, self.source) {
                            c.name = None;
                        }
                    }
                }
                _ => {}
            }
            return c;
        }
        let f = if matches!(
            n.kind_name(),
            "jsx_opening_element" | "jsx_self_closing_element"
        ) {
            // JSX's transform invokes a bare component tag. Lowercase tags are
            // DOM intrinsics; member/namespaced tags are conservatively skipped
            // because reducing them to a property name can bind an unrelated
            // local function (#3854).
            n.child_by_field_name("name").filter(|name| {
                name.kind_name() == "identifier"
                    && !text(*name).chars().next().is_some_and(char::is_lowercase)
            })
        } else {
            n.child_by_field_name(&self.config.call_function_field)
                .or_else(|| {
                    if n.kind_name() == "new_expression" {
                        n.child_by_field_name("constructor")
                    } else {
                        None
                    }
                })
        };
        if let Some(f) = f {
            if f.kind_name() == "identifier" {
                c.name = Some(text(f));
            } else if self.is("c") && f.kind_name() == "field_expression" {
                // A C field callee is an indirect function-pointer call; its
                // field name is no evidence for a free function (Graphify
                // 0.9.118).
                c.name = None;
            } else if self.config.call_accessor_node_types.contains(f.kind_name()) {
                c.member = true;
                let field = if self.is("cpp") && f.kind_name() == "qualified_identifier" {
                    "name"
                } else {
                    &self.config.call_accessor_field
                };
                c.name = f.child_by_field_name(field).map(text);
                let object = if self.is("cpp") {
                    if f.kind_name() == "qualified_identifier" {
                        "scope"
                    } else {
                        "argument"
                    }
                } else {
                    &self.config.call_accessor_object_field
                };
                if let Some(obj) = f.child_by_field_name(object) {
                    if obj.kind_name() == "identifier"
                        || (self.is("cpp")
                            && (matches!(obj.kind_name(), "this" | "namespace_identifier")
                                || f.kind_name() == "qualified_identifier"))
                    {
                        c.receiver = Some(text(obj));
                        // `const { creator } = this; creator.m()` reads the
                        // field as `this.creator.m()` does (0.9.91).
                        if self.js()
                            && obj.kind_name() == "identifier"
                            && let Some(field) =
                                ts_field_destructured_from_this(obj, &text(obj), self.source)
                        {
                            c.receiver = Some(field);
                            c.this_field = true;
                        }
                    } else if matches!(obj.kind_name(), "this" | "super")
                        && self.self_call_language()
                    {
                        c.self_receiver = Some(if obj.kind_name() == "this" {
                            "this"
                        } else {
                            "super"
                        });
                    } else if self.is("python") && obj.kind_name() == "attribute" {
                        // `pkg.mod.f()` after `import pkg.mod`: the dotted
                        // path for the module arm; the receiver stays unset
                        // (Graphify 0.9.132, #6168).
                        c.python_dotted = python_dotted_name(obj, self.source);
                    } else if self.js() && obj.kind_name() == "new_expression" {
                        // `new X().m()`: `.m()` on the constructed type
                        // (Graphify 0.9.132, #6057).
                        let ctor = obj.child_by_field_name("constructor");
                        if let Some(ctor) = ctor.filter(|c| c.kind_name() == "identifier") {
                            c.receiver = Some(text(ctor));
                        } else if let Some(ctor) =
                            ctor.filter(|c| c.kind_name() == "member_expression")
                            && let Some(ns) = ctor
                                .child_by_field_name("object")
                                .filter(|o| o.kind_name() == "identifier")
                            && let Some(prop) = ctor.child_by_field_name("property")
                        {
                            c.ts_new_namespace = Some(text(ns));
                            c.receiver = Some(text(prop));
                        }
                        if c.receiver.as_deref().is_some_and(|r| !r.is_empty()) {
                            c.ts_new_receiver = true;
                        }
                    } else if self.is("python")
                        && obj.kind_name() == "call"
                        && obj
                            .child_by_field_name("function")
                            .is_some_and(|f| f.kind_name() == "identifier" && text(f) == "super")
                    {
                        c.receiver = Some("super".into());
                    } else if self
                        .config
                        .call_accessor_node_types
                        .contains(obj.kind_name())
                        && obj
                            .child_by_field_name(object)
                            .is_some_and(|o| o.kind_name() == "this")
                    {
                        c.receiver = obj
                            .child_by_field_name(&self.config.call_accessor_field)
                            .map(text);
                        c.this_field = true;
                    }
                }
            } else {
                c.name = Some(text(f));
            }
        }
        c
    }
    fn indirect_name(&mut self, name: &str, n: Node<'t>, caller: &str, context: &str) {
        self.indirect_name_to(name, n, caller, context, None);
    }
    /// `_emit_indirect_by_name`; a caller that already knows which
    /// same-file definition is meant passes it as `known` (Graphify
    /// 0.9.129, #5926).
    fn indirect_name_to(
        &mut self,
        name: &str,
        n: Node<'t>,
        caller: &str,
        context: &str,
        known: Option<String>,
    ) {
        // JS/TS: a nested function in scope wins over the file-wide map
        // (Graphify 0.9.97).
        let mut target = known;
        // Python too since Graphify 0.9.132 (#6166).
        if (self.js() || self.is("python")) && target.is_none() {
            let mut scope = Some(caller.to_string());
            let mut seen = BTreeSet::new();
            while let Some(s) = scope.filter(|s| !s.is_empty() && seen.insert(s.clone())) {
                if let Some(id) = self.lexical.get(&s).and_then(|m| m.get(name)) {
                    target = Some(id.clone());
                    break;
                }
                scope = self.parents.get(&s).cloned();
            }
        }
        let labels = if self.js() {
            &self.free_labels
        } else {
            &self.labels
        };
        let target = target.or_else(|| labels.get(name).cloned());
        let external = target.as_ref().is_none_or(|id| {
            !self.callable.contains(id)
                && !self
                    .nodes
                    .iter()
                    .any(|n| n["id"] == *id && n["source_file"] == self.path)
        });
        if external {
            self.raw.push(json!({"caller_nid":caller,"callee":name,"is_member_call":false,"indirect":true,"context":context,"source_file":self.path,"source_location":format!("L{}",n.start_position().row+1)}));
            return;
        }
        let target = target.unwrap();
        // With every call site kept, a repeated reference is another edge
        // (Graphify 0.9.130, #5969).
        if target == caller
            || !self.callable.contains(&target)
            || self.classes.contains(&target)
            || self.seen_calls.contains(&(caller.into(), target.clone()))
            || (!self.seen_indirect.insert((caller.into(), target.clone()))
                && !self.preserve_call_sites)
        {
            return;
        }
        self.edge(
            caller,
            &target,
            "indirect_call",
            n.start_position().row + 1,
            Some(context),
            Value::Null,
        );
        let e = self.edges.last_mut().unwrap();
        e["confidence"] = json!("INFERRED");
        e["confidence_score"] = json!(0.85);
    }
    /// `_emit_indirect_member_ref` (Graphify 0.9.99, #1566): `module.func` in
    /// a dispatch table goes to the Python member resolver as an `indirect`
    /// member raw call; a receiver bound as a local (or `self`/`cls`) names a
    /// value, not a module.
    fn indirect_member(
        &mut self,
        attr: Node<'t>,
        caller: &str,
        locals: &BTreeSet<String>,
        context: &str,
    ) {
        let (Some(object), Some(attribute)) = (
            attr.child_by_field_name("object"),
            attr.child_by_field_name("attribute"),
        ) else {
            return;
        };
        let receiver = self.text(object);
        if locals.contains(&receiver) || receiver == "self" || receiver == "cls" {
            return;
        }
        self.raw.push(json!({
            "caller_nid": caller,
            "callee": self.text(attribute),
            "is_member_call": true,
            "receiver": receiver,
            "indirect": true,
            "context": context,
            "source_file": self.path,
            "source_location": format!("L{}", attr.start_position().row + 1),
        }));
    }
    fn indirect(
        &mut self,
        n: Option<Node<'t>>,
        caller: &str,
        locals: &BTreeSet<String>,
        context: &str,
    ) {
        if let Some(n) = n.filter(|n| {
            matches!(
                n.kind_name(),
                "identifier" | "shorthand_property_identifier"
            )
        }) {
            let name = self.text(n);
            // A lambda parameter is no function reference (Graphify 0.9.119).
            let lambda_param =
                self.is("python") && self.python_lambda_shadow.shadows(n, &name, self.source);
            // A function-local import binds the name for this scope: a
            // same-named definition of this file is not what it names, so
            // fail closed as the direct-call path does (Graphify 0.9.132,
            // #6166).
            let local_import = self.is("python")
                && !lambda_param
                && self.labels.contains_key(&name)
                && self.python_call_shadowed_by_local_import(n, &name);
            if !locals.contains(&name)
                && !["self", "cls"].contains(&name.as_str())
                && !self.external.contains(&name)
                && !lambda_param
                && !local_import
            {
                self.indirect_name(&name, n, caller, context);
            }
        }
    }
    fn getattr(&mut self, n: Node<'t>, caller: &str) {
        if !n
            .child_by_field_name("function")
            .is_some_and(|f| f.kind_name() == "identifier" && self.text(f) == "getattr")
        {
            return;
        }
        if let Some(args) = n.child_by_field_name("arguments") {
            let pos = named(args)
                .into_iter()
                .filter(|a| !matches!(a.kind_name(), "keyword_argument" | "comment"))
                .collect::<Vec<_>>();
            if let Some(name) = pos.get(1).filter(|n| {
                n.kind_name() == "string" && first_child(**n, &["interpolation"]).is_none()
            }) && let Some(content) = first_child(*name, &["string_content"])
            {
                self.indirect_name(&self.text(content), *name, caller, "getattr");
            }
        }
    }
    fn walk_calls(
        &mut self,
        n: Node<'t>,
        caller: &str,
        receivers: &Receivers,
        extra: &BTreeSet<String>,
    ) {
        // Every syntax node of a body passes through here: read its kind and
        // the language once.
        let kind = n.kind_name();
        let python = self.is("python");
        let js = self.js();
        if self.config.function_boundary_types.contains(kind) {
            if js
                && [
                    "arrow_function",
                    "function_expression",
                    "function_declaration",
                    "generator_function_declaration",
                    "generator_function",
                ]
                .contains(&kind)
                && let Some(b) = n.child_by_field_name("body")
                && !self.bodies.iter().any(|(_, body)| body.id() == b.id())
            {
                let mut locals = extra.clone();
                locals.extend(js_local_bound_names(n, self.source));
                for c in children(n) {
                    self.walk_calls(c, caller, receivers, &locals);
                }
            } else if (self.is("c") || self.is("cpp"))
                && kind == "function_definition"
                && n.parent()
                    .is_some_and(|p| p.kind_name() == "compound_statement")
                && let Some(b) = n.child_by_field_name("body")
                && !self.bodies.iter().any(|(_, body)| body.id() == b.id())
            {
                // C/C++: a block macro (`FOR_EACH_ITEM(it) { work(it); }`)
                // in a function body can parse as a nested function
                // definition, which gets no node: its body's calls belong
                // to the enclosing caller. Only a definition directly in a
                // block qualifies, so a local class's method keeps its own
                // boundary (Graphify 0.9.130, #6006).
                self.walk_calls(b, caller, receivers, extra);
            } else if self.is("kotlin")
                && kind == "function_declaration"
                && n.parent()
                    .is_some_and(|p| matches!(p.kind_name(), "block" | "statements"))
                && super::engine_scope::find_body(n, self.config)
                    .is_none_or(|b| !self.bodies.iter().any(|(_, body)| body.id() == b.id()))
            {
                // Kotlin: a local function inside another function's body
                // gets no node of its own; its calls belong to the
                // enclosing caller. A class member or a top-level function
                // is tracked and keeps its boundary (Graphify 0.9.132,
                // #6186).
                for c in children(n) {
                    self.walk_calls(c, caller, receivers, extra);
                }
            }
            return;
        }
        if js {
            self.require_js(n, caller);
        }
        // Ruby paren-less self-send (0.9.74 #3960): a bare `identifier` is a
        // call on `self` unless a local of that name is in scope. The
        // `method`/`receiver` of a `call` node belong to the call branch.
        let ruby_bare_self_send = kind == "identifier"
            && self.is("ruby")
            && !n.parent().is_some_and(|p| {
                p.kind_name() == "call"
                    && [
                        p.child_by_field_name("method"),
                        p.child_by_field_name("receiver"),
                    ]
                    .contains(&Some(n))
            })
            && {
                let name = self.text(n);
                !name.is_empty() && !receivers.ruby_locals.contains(&name) && !extra.contains(&name)
            };
        let is_call = self.config.call_types.contains(kind) || ruby_bare_self_send;
        // Only calls, collection literals and Python assignments/returns read
        // the caller's locals; other nodes skip building the set.
        let locals = if is_call
            || (python
                && matches!(
                    kind,
                    "dictionary" | "list" | "set" | "tuple" | "assignment" | "return_statement"
                ))
            || (js && matches!(kind, "object" | "array"))
        {
            let mut locals = self.locals.get(caller).cloned().unwrap_or_default();
            locals.extend(extra.iter().cloned());
            locals
        } else {
            BTreeSet::new()
        };
        if is_call {
            // A require() inside a body that is not a declaration's value
            // (`return require('./a')`, `[require('./a')]`) belongs to the
            // enclosing callable, like the declared form (0.9.127, #5731).
            if js && js_free_require_call(n, self.source) {
                let line = n.start_position().row + 1;
                self.require_import_edge(n, caller, line);
            }
            if js && self.dynamic_import(n, caller) {
                for c in children(n) {
                    self.walk_calls(c, caller, receivers, extra);
                }
                return;
            }
            let call = if ruby_bare_self_send {
                Call {
                    name: Some(self.text(n)),
                    self_receiver: Some("self"),
                    ..Default::default()
                }
            } else {
                self.call_name(n, receivers)
            };
            let mut call = call;
            if self.is("scala")
                && call.member
                && let Some(receiver) = n.child(0).and_then(|f| f.child_by_field_name("value"))
            {
                let source = self.source;
                let scopes = self
                    .scala_scopes
                    .get_or_insert_with(|| ScalaScopes::new(n, source));
                match scopes.receiver(n, receiver) {
                    Receiver::Own(own) => call.self_receiver = Some(own),
                    Receiver::Type(class) => call.scala_receiver_type = class,
                }
            }
            // Kotlin: a function parameter named like the callee hides the
            // class's method (Graphify 0.9.133, #6237). When only a class of
            // another file can rule the callback out, the call is left to
            // the corpus pass.
            if self.is("kotlin")
                && !call.member
                && let Some(name) = call.name.clone()
                && let Some(inputs) = kotlin_callback_inputs(
                    n,
                    &name,
                    self.source,
                    &self.kotlin_local_types,
                    &self.kotlin_aliases,
                )
            {
                if !inputs.is_empty()
                    && let Some(owner) = self.kotlin_method_owners().get(caller).cloned()
                {
                    self.ensure_kotlin_tables();
                    let methods = &self.kotlin_tables.as_ref().unwrap().1;
                    if methods.contains_key(&(owner, name.clone())) {
                        self.raw.push(json!({
                            "lang": "kotlin",
                            "caller_nid": caller,
                            "callee": name,
                            "is_member_call": true,
                            "kotlin_callback_inputs": inputs,
                            "source_file": self.path,
                            "source_location": format!("L{}", n.start_position().row + 1),
                        }));
                    }
                }
                call.name = None;
            }
            if python && call.member && call.receiver.is_none() {
                call.python_ctor = self.python_ctor_receiver(n);
            }
            // TypeScript typed property alias (Graphify 0.9.122, a6f205d2):
            // read before the `const { x } = this` destructuring, which it
            // replaces.
            if self.is("typescript")
                && n.kind_name() == "call_expression"
                && call.member
                && let Some(f) = n.child_by_field_name(&self.config.call_function_field)
                && self.config.call_accessor_node_types.contains(f.kind_name())
                && let Some(obj) = f
                    .child_by_field_name(&self.config.call_accessor_object_field)
                    .filter(|o| o.kind_name() == "identifier")
            {
                let name = self.text(obj);
                if let Some(hit) = self.ts_property_receiver_at(obj, &name) {
                    call.receiver = Some(name);
                    call.this_field = false;
                    call.ts_property_receiver = Some(hit);
                }
            }
            // A bare call of a name object destructuring binds (Graphify
            // 0.9.124, 0da66db2, #5612): through `const { m } = param`
            // directly in a block it is a member call of the parameter's
            // declared type; any non-module binding is a local binding.
            let mut ts_destructured_scope = None;
            if self.is("typescript")
                && !call.member
                && let Some(func) = n
                    .child_by_field_name("function")
                    .or_else(|| n.child_by_field_name("constructor"))
                && func.kind_name() == "identifier"
            {
                if self.ts_destructuring.is_none() {
                    let mut root = n;
                    while let Some(p) = root.parent() {
                        root = p;
                    }
                    self.ts_destructuring = Some(super::engine_scope::ts_destructuring_facts(
                        root,
                        self.source,
                    ));
                }
                let name = self.text(func);
                if self
                    .ts_destructuring
                    .as_ref()
                    .is_some_and(|(names, _)| names.contains(&name))
                {
                    let scope =
                        self.ts_property_receiver_bindings
                            .binding_scope(func, &name, self.source);
                    if n.kind_name() == "call_expression"
                        && let Some(block) = scope.filter(|s| s.kind_name() == "statement_block")
                        && let Some((end, member, type_name, imported)) =
                            self.ts_destructured_method_at(block, &name)
                        && func.start_byte() >= end
                    {
                        call.name = Some(member);
                        call.ts_property_receiver = Some((type_name, imported));
                        call.ts_destructured_method = true;
                        call.member = true;
                    }
                    if let Some(scope) = scope.filter(|s| s.kind_name() != "program") {
                        ts_destructured_scope = Some(scope);
                        self.ts_scopes.local_call_offsets.insert(n.start_byte());
                    }
                }
            }
            // A dotted property path from an explicitly typed parameter
            // (Graphify 0.9.123, 809666e5, #5585).
            if self.is("typescript")
                && n.kind_name() == "call_expression"
                && call.receiver.is_none()
                && let Some(f) = n.child_by_field_name(&self.config.call_function_field)
                && self.config.call_accessor_node_types.contains(f.kind_name())
                && let Some(obj) = f
                    .child_by_field_name(&self.config.call_accessor_object_field)
                    .filter(|o| {
                        matches!(o.kind_name(), "member_expression" | "non_null_expression")
                    })
            {
                // An optional call guards its receiver (Graphify 0.9.126,
                // #5655).
                let guarded = f.child_by_field_name("optional_chain").is_some();
                call.ts_property_path = self.ts_direct_property_receiver(obj, guarded);
            }
            if self.is("c_sharp")
                && let Some(f) = n.child_by_field_name("function")
            {
                let f = csharp_member_call_parts(f)
                    .map(|(name, _)| name.unwrap_or(f))
                    .unwrap_or(f);
                if f.kind_name() == "generic_name"
                    && let Some(args) = first_child(f, &["type_argument_list"])
                {
                    for arg in named(args) {
                        self.refs(
                            caller,
                            Some(arg),
                            n.start_position().row + 1,
                            "generic_arg",
                            true,
                        );
                    }
                }
            }
            let mut call = call;
            // C++: a call of a local or parameter in scope is a callable value,
            // never a corpus function (Graphify 0.9.101).
            if self.is("cpp")
                && n.child_by_field_name("function")
                    .is_some_and(|f| matches!(f.kind_name(), "identifier" | "template_function"))
                && let Some(name) = call.name.as_deref()
                && self
                    .cpp_local_bindings
                    .get(caller)
                    .and_then(|b| b.get(name))
                    .is_some_and(|ranges| {
                        ranges
                            .iter()
                            .any(|b| b.start <= n.start_byte() && n.start_byte() < b.end)
                    })
            {
                call.name = None;
            }
            // C++: the innermost binding of the chain's root in scope at the
            // call (Graphify 0.9.105).
            if self.is("cpp")
                && let Some((root, _)) = call.cpp_chain.first()
            {
                call.cpp_binding = self
                    .cpp_local_bindings
                    .get(caller)
                    .and_then(|b| b.get(root))
                    .and_then(|ranges| {
                        ranges
                            .iter()
                            .filter(|b| b.start <= n.start_byte() && n.start_byte() < b.end)
                            .max_by_key(|b| b.start)
                            .cloned()
                    });
            }
            // Lua: `self:other()` in a method body calls a sibling on the same
            // table; only the literal `self` receiver is rewritten (#3991).
            let mut lua_self_qualified = false;
            if self.is("lua")
                && call.member
                && call.receiver.as_deref() == Some("self")
                && let Some(callee) = call.name.clone().filter(|s| !s.is_empty())
                && let Some(table) = self.lua_self_table.get(caller).cloned()
            {
                let colon = format!("{table}:{callee}");
                let dot = format!("{table}.{callee}");
                call.name = Some(
                    if !self.labels.contains_key(&colon) && self.labels.contains_key(&dot) {
                        dot
                    } else {
                        colon
                    },
                );
                call.receiver = None;
                lua_self_qualified = true;
            }
            if let Some(name) = call.name.as_deref().filter(|s| !s.is_empty()) {
                let builtin = is_language_builtin(name);
                let php_builtin_self_call = self.is("php") && call.self_receiver == Some("this");
                // A bare Python call through a parameter of an enclosing
                // function or lambda has an unknown target: neither the
                // same-file nor the cross-file lookup may name one (Graphify
                // 0.9.119, #5418).
                let python_param_call = self.is("python")
                    && !call.member
                    && (self.python_param_shadow.is_shadowed(n, name, self.source)
                        || self.python_lambda_shadow.shadows(n, name, self.source));
                if (!builtin || call.member) && !python_param_call {
                    // Upstream keeps a Swift call's receiver apart
                    // (`swift_receiver`): the raw call records it, but only
                    // the other languages' receivers defer a member call.
                    let receiver = if self.is("swift") {
                        None
                    } else {
                        call.receiver.as_deref()
                    };
                    let defer = (self.is("python")
                        && call.member
                        && !call
                            .receiver
                            .as_deref()
                            .is_some_and(|s| ["self", "cls", "super"].contains(&s)))
                        || (self.is("java") && call.member)
                        // A Swift member call off `self` names a method of
                        // its receiver's type, never the caller's own
                        // same-named one (Graphify 0.9.110, #5185).
                        || (self.is("swift") && call.member && call.self_receiver.is_none())
                        || (self.is("lua") && call.member && !lua_self_qualified)
                        // PHP `$x->m()` / `$this->inner->m()` names a method
                        // of the receiver's class, never whatever `m` this
                        // file declares: deferred to the PHP member pass,
                        // which types the receiver. Only `$this->m()` binds
                        // in the file (Graphify 0.9.132, #6125).
                        || (self.is("php")
                            && matches!(
                                n.kind_name(),
                                "member_call_expression" | "nullsafe_member_call_expression"
                            )
                            && !call.php_this)
                        || (call.member && builtin && !php_builtin_self_call)
                        || call.scoped
                        // A C# member call defers even without a capturable
                        // receiver name (`run.Sequence.Apply()`, `Make().M()`):
                        // the bare-name map would bind the caller's own
                        // same-named method (0.9.90).
                        || (self.is("c_sharp") && call.member)
                        // C++ `x.m()` names a method of x's type: a receiver the
                        // type table types defers to the member resolver
                        // instead of the file's same-named method (0.9.101).
                        // A chain, `this`, a typed or dependent local, a
                        // templated member and a field of unknown type defer
                        // too: bare-name matching is unsafe (0.9.105, 0.9.106).
                        || (self.is("cpp")
                            && call.member
                            && !call.scoped
                            && call.cpp_field
                            && (call.cpp_chain.len() != 1
                                || call.receiver.as_deref().is_some_and(|r| {
                                    r == "this" || self.type_table.contains_key(r)
                                })
                                || call.cpp_templated_member
                                || call
                                    .cpp_binding
                                    .as_ref()
                                    .is_some_and(|b| !b.declared.is_empty() || b.dependent)
                                || (call.cpp_binding.is_none()
                                    && call.receiver.as_deref().is_some_and(|r| {
                                        self.method_owner
                                            .get(caller)
                                            .and_then(|o| self.cpp_unknown_fields.get(o))
                                            .is_some_and(|f| f.contains(r))
                                    }))))
                        || (call.member
                            && receiver.is_some_and(|r| {
                                upper(r) || call.this_field || self.is("c_sharp")
                            }));
                    // JS/TS (0.9.94, #4598): a member call on a receiver other
                    // than `this` defers to receiver-typed resolution instead
                    // of binding by bare name (a wrapper `appendFrame(e) {
                    // return history.appendFrame(e); }` bound to itself). The
                    // exception is the factory object the caller's own method
                    // hangs off (`store.get()` inside `store.set = ...`): the
                    // receiver rebuilds the caller's owner id exactly.
                    let js_factory_sibling = self.js()
                        && call.member
                        && call.ts_property_receiver.is_none()
                        && call.receiver.as_deref().is_some_and(|r| {
                            !r.is_empty()
                                && self.method_owner.get(caller).is_some_and(|owner| {
                                    make_id([
                                        self.js_factory_scope.get(owner).map_or("", String::as_str),
                                        r,
                                    ]) == *owner
                                })
                        });
                    let defer = defer
                        || (self.js()
                            && call.member
                            && call.self_receiver.is_none()
                            && !js_factory_sibling);
                    // Kotlin `x.m()` names a method of x's type, not whichever
                    // `m` this file declares last (Graphify 0.9.114).
                    let kotlin_member_defer =
                        self.is("kotlin") && call.member && call.kotlin_receiver.is_some();
                    let defer = defer || kotlin_member_defer;
                    // Scala `x.m()` names a method of x's type: the bare name
                    // bound `def save(r) = repo.save(r)` to itself, and
                    // `this.save(r)` to whichever class declared `save` last
                    // (Graphify 0.9.134, #6338).
                    let scala_member_defer = self.is("scala") && call.member;
                    // Ruby `x.m()` names a method of x's class: the bare name
                    // bound a delegating `def save(rec) = rec.save` to itself.
                    // The corpus pass binds it by the receiver's class. A bare
                    // or `self.` call still binds in the file, and so does
                    // `self.class.m()` (Graphify 0.9.134, #6319).
                    let ruby_member_defer =
                        self.is("ruby") && call.member && call.self_receiver.is_none();
                    let defer = defer || scala_member_defer || ruby_member_defer;
                    let mut target = None;
                    if scala_member_defer && !builtin {
                        target = self.scala_member_target(
                            caller,
                            name,
                            call.self_receiver,
                            &call.scala_receiver_type,
                        );
                    }
                    if call.ruby_self_class {
                        target = self.ruby_self_class_target(caller, name);
                    }
                    if kotlin_member_defer && !builtin {
                        target = self.kotlin_member_target(
                            call.kotlin_receiver.as_deref().unwrap_or(""),
                            call.kotlin_receiver_type.as_deref().unwrap_or(""),
                            name,
                        );
                    }
                    // A function-local import shadows a same-named module
                    // definition in its own body: neither the lexical walk
                    // nor the file-wide fallback may name a target (Graphify
                    // 0.9.120, #5421).
                    let local_import_shadow = self.is("python")
                        && !call.member
                        && self.python_call_shadowed_by_local_import(n, name);
                    // TypeScript (Graphify 0.9.123, #5593): a bare call
                    // inside an owned callable, or naming a local callable,
                    // binds the lexical binding when a non-module scope
                    // holds one; nothing else may name a target for it.
                    let mut ts_local_binding = None;
                    // Whether the call goes through the indexed nested
                    // bodies (upstream's first branch, Graphify 0.9.123).
                    // A JSX tag names the component it calls.
                    let ts_func = if matches!(
                        n.kind_name(),
                        "jsx_opening_element" | "jsx_self_closing_element"
                    ) {
                        n.child_by_field_name("name")
                    } else {
                        n.child_by_field_name("function")
                            .or_else(|| n.child_by_field_name("constructor"))
                    }
                    .filter(|f| f.kind_name() == "identifier");
                    let ts_indexed = ts_destructured_scope.is_none()
                        && self.is("typescript")
                        && !call.member
                        && ts_func.is_some()
                        && (self.ts_scopes.body_owners.contains_key(caller)
                            || self.ts_scopes.local_names.contains(name));
                    if !call.member && ts_destructured_scope.is_some() {
                        ts_local_binding = ts_destructured_scope;
                    } else if self.is("typescript")
                        && !call.member
                        && let Some(func) = ts_func
                        && (self.ts_scopes.body_owners.contains_key(caller)
                            || self.ts_scopes.local_names.contains(name))
                        && let Some(binding) = self.ts_property_receiver_bindings.binding_scope(
                            func,
                            name,
                            self.source,
                        )
                        && binding.kind_name() != "program"
                    {
                        ts_local_binding = Some(binding);
                        self.ts_scopes.local_call_offsets.insert(n.start_byte());
                    }
                    // A `const alias = localFn` call outside the indexed
                    // nested bodies: the alias binds in a nested scope, the
                    // target is a module-level function declaration
                    // (Graphify 0.9.125, 3532f01e).
                    if !ts_indexed
                        && self.is("typescript")
                        && !call.member
                        && n.kind_name() == "call_expression"
                        && let Some(func) = ts_func
                        && let Some(binding) = self.ts_property_receiver_bindings.binding_scope(
                            func,
                            name,
                            self.source,
                        )
                        && binding.kind_name() != "program"
                        && let Some(local) = self.ts_local_alias_at(binding, name, n)
                    {
                        self.ts_scopes.local_alias_calls.push((
                            caller.to_string(),
                            local,
                            (n.start_position().row + 1) as i64,
                        ));
                    }
                    // A factory call its receiving call already settled
                    // (Graphify 0.9.131, #6106): `None` means local
                    // overloads, which the cross-file pass would pick
                    // between by name again.
                    let factory_hit = if self.is("kotlin") {
                        self.kotlin_factory_targets.remove(&n.id())
                    } else {
                        None
                    };
                    let drop_call = factory_hit.as_ref().is_some_and(Option::is_none);
                    if let Some(found) = factory_hit {
                        target = found;
                    } else if let Some(binding) = ts_local_binding {
                        target = self
                            .ts_scopes
                            .bindings
                            .get(&binding.id())
                            .and_then(|m| m.get(name))
                            .cloned();
                        // A scoped `const alias = imported` binding is
                        // resolved later through the import (Graphify
                        // 0.9.124, #5614).
                        if target.is_none()
                            && self.ts_scopes.body_owners.contains_key(caller)
                            && n.kind_name() == "call_expression"
                        {
                            let line = (n.start_position().row + 1) as i64;
                            if let Some(imported) = self.ts_import_alias_at(binding, name, n) {
                                self.ts_scopes.import_alias_calls.push((
                                    caller.to_string(),
                                    imported,
                                    line,
                                ));
                            } else if let Some(local) = self.ts_local_alias_at(binding, name, n) {
                                self.ts_scopes.local_alias_calls.push((
                                    caller.to_string(),
                                    local,
                                    line,
                                ));
                            }
                        }
                    } else if !defer {
                        if (self.is("python") || self.js()) && !call.member && !local_import_shadow
                        {
                            let mut scope = Some(caller.to_string());
                            let mut seen = BTreeSet::new();
                            while let Some(s) = scope {
                                if !seen.insert(s.clone()) {
                                    break;
                                }
                                if let Some(id) = self.lexical.get(&s).and_then(|m| m.get(name)) {
                                    target = Some(id.clone());
                                    break;
                                }
                                scope = self.parents.get(&s).cloned();
                            }
                        }
                        let self_receiver = call.self_receiver.or_else(|| {
                            if self.is("python") && call.member {
                                match call.receiver.as_deref() {
                                    Some("self") => Some("self"),
                                    Some("cls") => Some("cls"),
                                    Some("super") => Some("super"),
                                    _ => None,
                                }
                            } else {
                                None
                            }
                        });
                        if (self.is("python") || self.js()) && !call.member {
                            if target.is_none() && !local_import_shadow {
                                target = self.labels.get(name).cloned();
                            }
                            // A class-body call may name the class's own
                            // method; a method body's bare call may not
                            // (Graphify 0.9.101), and no JS/TS bare call may
                            // (Graphify 0.9.134, #6298).
                            if let Some(owner) =
                                target.as_ref().and_then(|t| self.method_owner.get(t))
                                && (self.js() || owner != caller)
                            {
                                target = self.free_labels.get(name).cloned();
                            }
                        } else if self_receiver.is_none() && self.lexical_language() && !call.member
                        {
                            // Unqualified `m()` binds through the caller's class
                            // chain, then the enclosing classes (0.9.83, #4252).
                            target = self.lexical_call_target(caller, name);
                        } else if let Some(receiver) = self_receiver {
                            let callee = if php_builtin_self_call {
                                crate::dedup_strings::casefold(name)
                            } else {
                                name.to_string()
                            };
                            target = self.self_call_target(
                                caller,
                                &callee,
                                receiver,
                                !self.js(),
                                php_builtin_self_call,
                            );
                            if php_builtin_self_call
                                && target
                                    .as_ref()
                                    .is_some_and(|t| !self.method_owner.contains_key(t))
                            {
                                target = None;
                            }
                        } else if js_factory_sibling {
                            // Off the caller's own owner, never the file-wide map.
                            target = self.method_owner.get(caller).and_then(|owner| {
                                self.methods_by_owner
                                    .get(&(owner.clone(), name.to_string()))
                                    .cloned()
                            });
                        } else {
                            target = self.labels.get(name).cloned();
                            // The file-wide name cannot prove that a call's
                            // result is one particular anonymous object
                            // (Graphify 0.9.133, #6235); the same-owner
                            // factory check below still applies.
                            if call.kotlin_call_receiver.is_some()
                                && let Some(found) = target.clone()
                            {
                                let owners = self.kotlin_method_owners();
                                let owner = owners.get(&found).cloned();
                                let own = owners.get(caller).cloned();
                                if owner != own
                                    && owner.is_some_and(|owner| {
                                        self.kotlin_anonymous_owners.contains(&owner)
                                    })
                                {
                                    target = None;
                                }
                            }
                            // In `value() = active().value()` the last name
                            // alone cannot prove recursion: kept only for a
                            // unique local factory known to return the
                            // caller's class (Graphify 0.9.131, #6106).
                            // With per-overload nodes the bare name can
                            // name a sibling overload, so the guard fires
                            // for any member of the caller's own class
                            // (Graphify 0.9.132, #6118).
                            let own_class = self.is("kotlin")
                                && target.as_deref().is_some_and(|t| {
                                    t == caller || {
                                        let owners = self.kotlin_method_owners();
                                        owners
                                            .get(caller)
                                            .is_some_and(|owner| owners.get(t) == Some(owner))
                                    }
                                });
                            if own_class
                                && let Some((factory, parts, qualifier_type)) =
                                    &call.kotlin_call_receiver
                                && !self.kotlin_recursion_through_factory(
                                    caller,
                                    *factory,
                                    parts,
                                    qualifier_type.as_deref(),
                                )
                            {
                                target = None;
                            }
                        }
                        if self.is("c_sharp")
                            && call.qualified.is_some()
                            && target.as_ref().is_some_and(|id| {
                                !self.nodes.iter().any(|n| {
                                    n["id"] == *id
                                        && n["source_file"].as_str().is_some_and(|s| !s.is_empty())
                                })
                            })
                        {
                            target = None;
                        }
                        // `new X()` constructs a type, never a method that
                        // shares X's name; the cross-file pass looks for the
                        // type itself (0.9.90).
                        if self.is("c_sharp")
                            && n.kind_name() == "object_creation_expression"
                            && target
                                .as_ref()
                                .is_some_and(|t| self.method_owner.contains_key(t))
                        {
                            target = None;
                        }
                    }
                    // C#: the name found one overload; the argument count picks
                    // the one this call means, else the first declared
                    // (0.9.95, #4584).
                    // Java overloads pick theirs the same way (0.9.112, #5251).
                    if (self.is("c_sharp") || self.is("java") || self.is("kotlin"))
                        && let Some(found) = target.clone()
                        && let Some(peers) = self.csharp_overloads.values().find(|group| {
                            group.len() > 1 && group.iter().any(|(_, id, _)| *id == found)
                        })
                        && let peers = peers
                            .iter()
                            .filter(|(_, _, meta)| {
                                !crate::build::truthy(&meta["explicit_interface"])
                            })
                            .cloned()
                            .collect::<Vec<_>>()
                        && peers.len() > 1
                    {
                        let mut peers = peers;
                        let mut picked: Option<String> = None;
                        let call_argc = if self.is("java") {
                            java_argc(n)
                        } else if self.is("kotlin") {
                            let call_argc = kotlin_argc(n);
                            let (found, scoped_peers) =
                                self.kotlin_pick_overload(n, &peers, call_argc);
                            picked = found;
                            peers = scoped_peers;
                            call_argc
                        } else {
                            csharp_argc(n)
                        };
                        // Else the first declared that fits the call
                        // (Graphify 0.9.130, #5968).
                        let picked = picked.or_else(|| {
                            csharp_pick_overload(
                                peers.iter().map(|(_, id, meta)| (id.as_str(), meta)),
                                call_argc,
                            )
                            .or_else(|| {
                                first_fitting_overload(
                                    peers.iter().map(|(_, id, meta)| (id.as_str(), meta)),
                                    call_argc,
                                )
                            })
                            .map(str::to_string)
                        });
                        target = Some(picked.unwrap_or_else(|| peers[0].1.clone()));
                    }
                    if self.is("c_sharp")
                        && n.kind_name() == "object_creation_expression"
                        && !name.is_empty()
                    {
                        // Which constructor runs is picked corpus-wide once
                        // the type is bound (Graphify 0.9.104, #5054).
                        self.csharp_ctor_records.push(json!({
                            "caller_nid": caller,
                            "lang": "csharp",
                            "csharp_ctor_site": name,
                            "arity": csharp_creation_argc(n),
                            "source_file": self.path,
                            "source_location": format!("L{}", n.start_position().row + 1),
                        }));
                    }
                    let external = target.as_ref().is_some_and(|id| {
                        !self.nodes.iter().any(|n| {
                            n["id"] == *id
                                && n["source_file"].as_str().is_some_and(|s| !s.is_empty())
                        })
                    });
                    if let Some(target) = target.as_ref().filter(|_| !external) {
                        // PHP keeps every call site, not one per pair: the
                        // build folds repeats into `also_seen` (Graphify
                        // 0.9.115, #5362).
                        let new_pair = self.seen_calls.insert((caller.into(), target.clone()));
                        if new_pair || self.is("php") || self.preserve_call_sites {
                            self.edge(
                                caller,
                                target,
                                "calls",
                                n.start_position().row + 1,
                                Some("call"),
                                Value::Null,
                            );
                        }
                    } else if (target.is_none() || external)
                        && !drop_call
                        && ts_local_binding.is_none()
                        && !(self.is("python") && !call.member && locals.contains(name))
                        // Shadowed by a local import with a same-named
                        // definition here: dropped rather than left for the
                        // cross-file pass to bind the twin (#5421).
                        && !(local_import_shadow && self.labels.contains_key(name))
                    {
                        let mut raw = json!({"caller_nid":caller,"callee":name,"is_member_call":call.member,"source_file":self.path,"source_location":format!("L{}",n.start_position().row+1),"receiver":call.receiver});
                        if call.member
                            && let Some(shadow) = self.python_shadow.as_mut()
                        {
                            let receiver = call.receiver.as_deref().unwrap_or("");
                            if let Some(dotted) = call
                                .python_dotted
                                .as_deref()
                                .filter(|_| receiver.is_empty())
                            {
                                // The chain's root name is the binding the
                                // import made; it must not be rebound.
                                raw["_python_dotted_receiver"] = json!(dotted);
                                let root = dotted.split('.').next().unwrap_or("");
                                raw["_python_receiver_shadowed"] =
                                    json!(shadow.is_shadowed_with(n, root, self.source, true));
                            } else {
                                let shadowed = shadow.is_shadowed(n, receiver, self.source);
                                raw["_python_receiver_shadowed"] = json!(shadowed);
                                // Graphicle: the caller's own parameter or
                                // local, apart from a binding the guard only
                                // cannot prove.
                                if shadowed
                                    && !receiver.is_empty()
                                    && shadow.is_rebound_locally(n, receiver, self.source)
                                {
                                    raw["_python_receiver_rebound"] = json!(true);
                                }
                            }
                        }
                        // A parameter or local of the calling function (or one
                        // it closes over): a value, never the module or class
                        // of that name (Graphify 0.9.133, #6169).
                        if python
                            && call.member
                            && let Some(receiver) =
                                call.receiver.as_deref().filter(|r| !r.is_empty())
                            && (self.python_lambda_shadow.shadows(n, receiver, self.source)
                                || python_receiver_bound_locally(
                                    n,
                                    receiver,
                                    self.source,
                                    &mut self.python_receiver_locals,
                                ))
                        {
                            raw["_python_receiver_local"] = json!(true);
                        }
                        if python && call.member {
                            self.python_member_stamps(n, caller, &call, &mut raw);
                        }
                        if python {
                            // The exact call, so the resolver links a factory
                            // receiver to its own producer (Graphify 0.9.96).
                            raw["_python_call_site"] = json!([n.start_byte(), n.end_byte()]);
                        }
                        if let Some((class, module)) = &call.python_ctor
                            && call.member
                        {
                            raw["_python_ctor_receiver"] = json!(class);
                            if !module.is_empty() {
                                raw["_python_ctor_module"] = json!(module);
                            }
                        }
                        // The stub may stand in for a definition in another
                        // file; extract() binds it only with evidence (#3888).
                        if external {
                            raw["via_stub"] = json!(true);
                        }
                        if self.is("ruby")
                            && let Some(r) = &call.receiver
                        {
                            raw["receiver_type"] = json!(receivers.ruby.get(r).cloned().flatten());
                        }
                        // TS/JS `this.x.m()`: the receiver is a field of the
                        // caller's own class, which its field table types.
                        if call.this_field && self.js() {
                            raw["ts_this_field"] = json!(true);
                            if ts_in_static_method(n) {
                                raw["ts_static_this"] = json!(true);
                            }
                        }
                        // JS/TS (Graphify 0.9.102, #4963): whether a lexical
                        // ancestor rebinds the receiver, and whether this is a
                        // `new`, for the default-exported object pass.
                        if self.js() && call.member {
                            // `super.m()` binds through the caller's class's
                            // base chain (Graphify 0.9.132, #6055).
                            if call.self_receiver == Some("super") {
                                raw["receiver"] = json!("super");
                                raw["_ts_super"] = json!(true);
                            }
                            // `this.m()` in a class method binds through the
                            // class and its bases, static matched to static
                            // (Graphify 0.9.132, #6056).
                            if call.self_receiver == Some("this")
                                && ts_this_owner_is_class_method(n)
                            {
                                raw["receiver"] = json!("this");
                                raw["_ts_this"] = json!(true);
                                if ts_in_static_method(n) {
                                    raw["ts_static_this"] = json!(true);
                                }
                            }
                            raw["_js_receiver_shadowed"] =
                                json!(self.js_receiver_bindings.shadowed(
                                    n,
                                    call.receiver.as_deref(),
                                    self.source,
                                ));
                            // A `new X()` receiver is shadowed by an external
                            // import of `X` too (Graphify 0.9.132, #6057).
                            if let Some(receiver) = call
                                .receiver
                                .as_deref()
                                .filter(|r| !r.is_empty() && call.ts_new_namespace.is_none())
                                .filter(|r| upper(r) || call.ts_new_receiver)
                                && ((call.ts_new_receiver
                                    && self.js_external_imports_of(n).contains(receiver))
                                    || self.js_receiver_bindings.type_receiver_shadowed(
                                        n,
                                        receiver,
                                        self.source,
                                    ))
                            {
                                // A parameter, local or module value of the
                                // class's name: `Name.m()` is not the class
                                // (Graphify 0.9.129, #5928).
                                raw["_js_type_receiver_shadowed"] = json!(true);
                            }
                            raw["_js_construct"] = json!(n.kind_name() == "new_expression");
                            if let Some((ty, imported)) = &call.ts_property_receiver {
                                raw["_ts_property_receiver"] = json!([ty, imported]);
                            }
                            if let Some(path) = &call.ts_property_path {
                                raw["_ts_property_path"] = path.clone();
                            }
                            if call.ts_destructured_method {
                                raw["_ts_destructured_method"] = json!(true);
                            }
                            if call.ts_new_receiver {
                                raw["_ts_new_receiver"] = json!(true);
                                if let Some(ns) = &call.ts_new_namespace {
                                    raw["_ts_new_namespace"] = json!(ns);
                                    if self.js_external_imports_of(n).contains(ns)
                                        || self.js_receiver_bindings.type_receiver_shadowed(
                                            n,
                                            ns,
                                            self.source,
                                        )
                                    {
                                        raw["_ts_new_namespace_shadowed"] = json!(true);
                                    }
                                }
                            }
                        }
                        if self.is("cpp") {
                            raw["lang"] = json!("cpp");
                            raw["cpp_call_byte"] = json!(n.start_byte());
                            raw["cpp_call_scope"] = json!(cpp_lookup_scope(n, self.source));
                            raw["cpp_scoped_call"] = json!(
                                n.child_by_field_name("function")
                                    .is_some_and(|f| f.kind_name() == "qualified_identifier")
                            );
                            if call.cpp_field {
                                raw["cpp_receiver_chain"] = json!(
                                    call.cpp_chain
                                        .iter()
                                        .map(|(m, o)| json!([m, o]))
                                        .collect::<Vec<_>>()
                                );
                                if let Some(b) = &call.cpp_binding {
                                    raw["cpp_receiver_type"] = json!(b.declared);
                                    raw["cpp_receiver_scope"] = json!(b.scope);
                                    raw["cpp_receiver_byte"] = json!(b.start);
                                }
                            }
                        }
                        // PHP: a scoped class call (`Helper::m()`) apart from an
                        // instance member call (`$g->m()`), whose receiver the
                        // resolver types through the file's table (0.9.89).
                        if self.is("php") {
                            raw["php_scoped"] = json!(call.scoped);
                            if matches!(
                                n.kind_name(),
                                "member_call_expression" | "nullsafe_member_call_expression"
                            ) {
                                // Typed after the walk, by the call's own
                                // scope (Graphify 0.9.132, #6125).
                                raw["php_this"] = json!(call.php_this);
                                raw["php_call_byte"] = json!(n.start_byte());
                            }
                        }
                        if self.is("c_sharp") {
                            raw["lang"] = json!("csharp");
                            // The argument count picks an overload (0.9.95, #4584).
                            if let Some(argc) = csharp_argc(n) {
                                raw["arity"] = json!(argc);
                            }
                            if n.kind_name() == "object_creation_expression" {
                                raw["csharp_new"] = json!(true);
                            }
                            if let Some(q) = &call.qualified {
                                raw["qualified_prefix"] = json!(q);
                            }
                            if let Some(chain) = &call.csharp_chain {
                                raw["receiver_chain"] = json!(chain);
                            }
                            if let Some(path) = &call.csharp_path {
                                raw["receiver_path"] = json!(path);
                            }
                            let at = if call.csharp_this_field {
                                -1
                            } else {
                                n.start_byte() as i64
                            };
                            match csharp_scoped_receiver_type(
                                receivers.csharp.as_ref(),
                                call.receiver.as_deref(),
                                at,
                            ) {
                                // `var v = R.M<A>(); v.X()` (#4266): R is typed
                                // here, M's return type in the cross-file pass.
                                Some(CsharpBinding::Call(recv, method, targs)) => {
                                    let recv = if recv.is_empty() || recv == "this" {
                                        Some(recv)
                                    } else {
                                        match csharp_scoped_receiver_type(
                                            receivers.csharp.as_ref(),
                                            Some(&recv),
                                            at,
                                        ) {
                                            Some(CsharpBinding::Type(t)) => Some(t),
                                            // An untyped local: no guess.
                                            Some(
                                                CsharpBinding::Call(..) | CsharpBinding::Member(..),
                                            ) => None,
                                            None if !upper(&recv) => None,
                                            None => Some(recv),
                                        }
                                    };
                                    if let Some(recv) = recv {
                                        raw["receiver_call"] = json!([recv, method, targs]);
                                    }
                                }
                                Some(CsharpBinding::Type(ty)) if !ty.is_empty() => {
                                    raw["receiver_type"] = json!(ty);
                                }
                                // `var a = T.P; a.M()` (0.9.115, #5376): `a` has
                                // P's declared type. T is a typed value here,
                                // else a type when nothing named T is in scope.
                                // `var a = N.T.P; a.M()` (Graphify 0.9.121,
                                // #5473): `N.T` is a qualified type path
                                // unless a value named like its head is in
                                // scope.
                                Some(CsharpBinding::Member(recv, member)) if recv.contains('.') => {
                                    let mut path =
                                        recv.split('.').map(str::to_string).collect::<Vec<_>>();
                                    if receivers.csharp.is_some()
                                        && !csharp_receiver_is_declared(
                                            receivers.csharp.as_ref(),
                                            &path[0],
                                            at,
                                        )
                                    {
                                        path.push(member);
                                        raw["receiver_var_path"] = json!(path);
                                    }
                                }
                                Some(CsharpBinding::Member(recv, member)) => {
                                    match csharp_scoped_receiver_type(
                                        receivers.csharp.as_ref(),
                                        Some(&recv),
                                        at,
                                    ) {
                                        Some(CsharpBinding::Type(t)) => {
                                            raw["receiver_var_chain"] = json!([t, member]);
                                        }
                                        None if receivers.csharp.is_some()
                                            && !csharp_receiver_is_declared(
                                                receivers.csharp.as_ref(),
                                                &recv,
                                                at,
                                            ) =>
                                        {
                                            raw["receiver_var_chain"] = json!([recv, member]);
                                        }
                                        _ => {}
                                    }
                                }
                                // Not a value in scope: `_Pair.Make()` and
                                // `pair.Create()` name a type, whatever its
                                // case (Graphify 0.9.108, #5174).
                                _ => {
                                    if let Some(r) =
                                        call.receiver.as_deref().filter(|r| !r.is_empty())
                                        && !csharp_receiver_is_declared(
                                            receivers.csharp.as_ref(),
                                            r,
                                            at,
                                        )
                                    {
                                        raw["receiver_undeclared"] = json!(true);
                                    }
                                }
                            }
                        }
                        if self.is("java") {
                            raw["lang"] = json!("java");
                            if call.member && n.kind_name() == "object_creation_expression" {
                                raw["java_constructor"] = json!(true);
                            }
                            if let Some(argc) = java_argc(n) {
                                raw["arity"] = json!(argc);
                            }
                            self.java_stamp_receiver(
                                &mut raw,
                                caller,
                                call.this_field,
                                call.java_chain.as_ref(),
                                receivers,
                                extra,
                            );
                            // `app.MathUtil.add()` names a type by package
                            // (Graphify 0.9.131, #6099).
                            if call.member && n.kind_name() == "method_invocation" {
                                self.java_stamp_qualified_type(
                                    &mut raw,
                                    n.child_by_field_name("object"),
                                    caller,
                                    receivers,
                                    extra,
                                );
                            }
                        }
                        if self.is("kotlin") {
                            if let Some(q) = &call.qualified {
                                raw["lang"] = json!("kotlin");
                                raw["qualified_prefix"] = json!(q);
                            }
                            if let Some(o) = &call.kotlin_object {
                                raw["lang"] = json!("kotlin");
                                raw["kotlin_object_receiver"] = json!(o);
                            }
                            if let Some(t) =
                                call.kotlin_receiver_type.as_ref().filter(|t| !t.is_empty())
                            {
                                raw["lang"] = json!("kotlin");
                                raw["kotlin_receiver_type"] = json!(t);
                            }
                            if call.self_receiver == Some("super") {
                                raw["lang"] = json!("kotlin");
                                raw["kotlin_super"] = json!(true);
                            }
                        }
                        self.raw.push(raw);
                    }
                }
            }
            if python || js {
                if let Some(args) = n.child_by_field_name("arguments") {
                    for arg in children(args) {
                        if arg.kind_name() == "identifier" {
                            self.indirect(Some(arg), caller, &locals, "argument");
                        } else if python && arg.kind_name() == "keyword_argument" {
                            self.indirect(
                                arg.child_by_field_name("value"),
                                caller,
                                &locals,
                                "argument",
                            );
                        }
                    }
                }
                if python {
                    self.getattr(n, caller);
                }
            }
            self.php_call_extras(n, caller, call.name.as_deref());
        }
        if self.is("php")
            && (self.config.static_prop_types.contains(kind)
                || kind == "class_constant_access_expression")
            && let Some(scope) = n
                .child_by_field_name("scope")
                .or_else(|| first_child(n, &["name", "qualified_name", "identifier"]))
        {
            let name = self.text(scope);
            if let Some(target) = self.labels_ci.get(&name.to_lowercase()).cloned() {
                let relation = if kind == "class_constant_access_expression" {
                    "references_constant"
                } else {
                    "uses_static_prop"
                };
                self.special(caller, &target, relation, n);
            }
        }
        // Java method reference (`this::run`, `svc::build`): the method is
        // handed over to be called later, so it is an `indirect_call` like a
        // callback passed by name, always left to the Java member resolver,
        // which types the receiver as for `svc.build()` (Graphify 0.9.129,
        // #5924).
        if kind == "method_reference"
            && self.is("java")
            && let Some((target, method)) = java_method_reference(n, self.source)
        {
            let (receiver, this_field, chain) = java_member_receiver(target, self.source);
            let mut raw = json!({"caller_nid":caller,"callee":method,"is_member_call":true,"indirect":true,"context":"method_reference","source_file":self.path,"source_location":format!("L{}",n.start_position().row+1),"receiver":receiver,"lang":"java"});
            self.java_stamp_receiver(
                &mut raw,
                caller,
                this_field,
                chain.as_ref(),
                receivers,
                extra,
            );
            // `demo.Svc::stat` parses like a field read. It can name a type
            // unless a local, parameter or field has its first name.
            self.java_stamp_qualified_type(&mut raw, Some(target), caller, receivers, extra);
            self.raw.push(raw);
        }
        // Kotlin function reference (`xs.filter(::isOk)`): the function is
        // handed over to be called later, like a callback passed by name.
        // Only the unqualified form parses as a callable_reference with a
        // lone identifier (Graphify 0.9.129, #5926).
        if kind == "callable_reference" && self.is("kotlin") {
            let parts = named(n);
            if parts.len() == 1 && parts[0].kind_name() == "identifier" {
                let name = self.text(parts[0]);
                self.kotlin_function_reference(&name, n, caller);
            }
        }
        let vals = if python && ["dictionary", "list", "set", "tuple"].contains(&kind) {
            python_values(n)
        } else if js && matches!(kind, "object" | "array") {
            js_dispatch_value_idents(n)
        } else {
            vec![]
        };
        for v in vals {
            self.indirect(Some(v), caller, &locals, "collection");
        }
        if python && ["dictionary", "list", "set", "tuple"].contains(&kind) {
            for attr in python_value_attrs(n) {
                self.indirect_member(attr, caller, &locals, "collection");
            }
        }
        if python {
            let (v, ctx) = if kind == "assignment" {
                (n.child_by_field_name("right"), "assignment")
            } else if kind == "return_statement" {
                (named(n).into_iter().next(), "return")
            } else {
                (None, "")
            };
            for v in ref_values(v) {
                self.indirect(Some(v), caller, &locals, ctx);
            }
        }
        // JS scopes extend the names bound below them; elsewhere the set is
        // passed down as it is.
        let extended;
        let extra = if js
            && matches!(
                kind,
                "catch_clause" | "for_in_statement" | "statement_block" | "for_statement"
            ) {
            let mut more = extra.clone();
            if matches!(kind, "catch_clause" | "for_in_statement") {
                if let Some(p) = n.child_by_field_name(if kind == "catch_clause" {
                    "parameter"
                } else {
                    "left"
                }) {
                    js_collect_pattern_idents(p, self.source, &mut more);
                }
            } else {
                more.extend(js_direct_lexical_names(n, self.source));
            }
            extended = more;
            &extended
        } else {
            extra
        };
        // Java: a lambda's parameters and a nested class body's fields are in
        // scope only inside it (Graphify 0.9.131, #6132).
        let subtree_names = if self.is("java")
            && (kind == "lambda_expression" || JAVA_TYPE_BODIES.contains(&kind))
        {
            java_subtree_names(n, self.source)
        } else {
            BTreeSet::new()
        };
        let scoped;
        let extra = if subtree_names.is_empty() {
            extra
        } else {
            let mut more = extra.clone();
            more.extend(subtree_names);
            scoped = more;
            &scoped
        };
        for c in children(n) {
            self.walk_calls(c, caller, receivers, extra);
        }
    }
    /// Python `Cls().m()` / `mod.Cls().m()` (Graphify 0.9.129, #5927): a
    /// fresh instance of the class its constructor names, as `obj = Cls()`.
    /// A parameter, local or module value of that name is not the class; a
    /// local import may not be. `(class, module of a local import or "")`.
    fn python_ctor_receiver(&mut self, n: Node<'t>) -> Option<(String, String)> {
        let f = n.child_by_field_name("function")?;
        let obj = f
            .child_by_field_name("object")
            .filter(|o| o.kind_name() == "call")?;
        let receiver_func = obj
            .child_by_field_name("function")
            .filter(|r| matches!(r.kind_name(), "identifier" | "attribute"))?;
        if receiver_func.kind_name() == "identifier" && self.text(receiver_func) == "super" {
            return None;
        }
        let mut ctor_root = Some(receiver_func);
        while let Some(r) = ctor_root.filter(|r| r.kind_name() == "attribute") {
            ctor_root = r.child_by_field_name("object");
        }
        let root_name = ctor_root
            .filter(|r| r.kind_name() == "identifier")
            .map(|r| self.text(r));
        if let Some(name) = &root_name
            && self.python_ctor_name_shadowed(n, name)
        {
            return None;
        }
        let mut local_module = Some(String::new());
        if let Some(name) = &root_name {
            local_module = self.python_ctor_local_import(n, name);
            if local_module.as_deref().is_some_and(|m| !m.is_empty())
                && ctor_root != Some(receiver_func)
            {
                // `mod.Cls()` on a locally imported name.
                local_module = None;
            }
        }
        let module = local_module?;
        let class = python_class_ref(Some(receiver_func), self.source)?;
        Some((class, module))
    }
    /// `_python_ctor_name_shadowed` (Graphify 0.9.129, #5927): whether a
    /// parameter or local around `n`, or a module rebinding, binds `name`.
    fn python_ctor_name_shadowed(&mut self, n: Node<'t>, name: &str) -> bool {
        if matches!(name, "self" | "cls") {
            return false;
        }
        if self.python_lambda_shadow.shadows(n, name, self.source) {
            return true;
        }
        let mut nearest = true;
        let mut func = n.parent();
        while let Some(f) = func {
            if f.kind_name() == "function_definition" {
                if python_local_bound_names_with(f, self.source, nearest).contains(name) {
                    return true;
                }
                nearest = false;
            }
            func = f.parent();
        }
        let slot = usize::from(!nearest);
        if self.python_module_rebound[slot].is_none() {
            let mut root = n;
            while let Some(p) = root.parent() {
                root = p;
            }
            self.python_module_rebound[slot] =
                Some(python_module_bound_names_with(root, self.source, nearest));
        }
        self.python_module_rebound[slot]
            .as_ref()
            .is_some_and(|names| names.contains(name))
    }
    /// `_emit_kotlin_function_reference` (Graphify 0.9.129, #5926): `::name`
    /// is a method of the caller's own class, else one it inherits, else a
    /// top-level function of this file, else one in another file. The
    /// cross-file pass, which sees every base class, decides what this file
    /// cannot. A name that fits several overloads, or only another class's
    /// method, is no edge.
    fn kotlin_function_reference(&mut self, name: &str, n: Node<'t>, caller: &str) {
        self.kotlin_method_owners();
        let owners = self.kotlin_method_owner.as_ref().unwrap();
        let same_name: Vec<String> = self
            .nodes
            .iter()
            .filter(|v| {
                let label = v["label"].as_str().unwrap_or("");
                label.ends_with("()")
                    && label.trim_matches(['(', ')']).trim_start_matches('.') == name
            })
            .filter_map(|v| v["id"].as_str().map(str::to_string))
            .collect();
        let own_class = owners.get(caller).cloned();
        let mut hits: Vec<String> = same_name
            .iter()
            .filter(|id| own_class.is_some() && owners.get(id.as_str()) == own_class.as_ref())
            .cloned()
            .collect();
        let inherits = own_class.as_ref().is_some_and(|own| {
            self.edges.iter().any(|e| {
                e["source"] == own.as_str()
                    && matches!(e["relation"].as_str(), Some("inherits" | "implements"))
            })
        }) && !is_language_builtin(name);
        if hits.is_empty() && !inherits {
            hits = same_name
                .into_iter()
                .filter(|id| !owners.contains_key(id.as_str()))
                .collect();
        }
        if hits.len() == 1 {
            let target = hits.pop();
            self.indirect_name_to(name, n, caller, "function_reference", target);
        } else if hits.is_empty() {
            self.raw.push(json!({"caller_nid":caller,"callee":name,"is_member_call":false,"indirect":true,"kotlin_function_reference":true,"context":"function_reference","source_file":self.path,"source_location":format!("L{}",n.start_position().row+1)}));
        }
    }
    /// `_java_stamp_receiver` (Graphify 0.9.129, #5924): what types a Java
    /// raw call's receiver, recorded on it for the resolver: the field it
    /// reads, its declared type, that it is bound nowhere here, or the chain
    /// that types it. Shared by calls and method references.
    fn java_stamp_receiver(
        &mut self,
        raw: &mut Value,
        caller: &str,
        is_this_field: bool,
        chain: Option<&Value>,
        receivers: &Receivers,
        extra: &BTreeSet<String>,
    ) {
        let receiver_owned = raw["receiver"].as_str().unwrap_or("").to_string();
        let receiver = receiver_owned.as_str();
        // The fields this class and its enclosing classes
        // declare, less the names a closure rebinds: a call
        // through one is typed in the declaring class
        // (Graphify 0.9.110, #5185).
        let owner = self
            .method_owner
            .get(caller)
            .cloned()
            .unwrap_or_else(|| caller.to_string());
        if !self.java_owner_fields.contains_key(&owner) {
            let names: BTreeSet<String> = self
                .up_chain(&owner)
                .iter()
                .flat_map(|class| self.java_field_names.get(class).into_iter().flatten())
                .cloned()
                .collect();
            self.java_owner_fields.insert(owner.clone(), names);
        }
        let field_names: BTreeSet<String> = self.java_owner_fields[&owner]
            .iter()
            .filter(|name| !extra.contains(*name))
            .cloned()
            .collect();
        if !receiver.is_empty() && (is_this_field || field_names.contains(receiver)) {
            raw["receiver_field"] = json!(receiver.strip_prefix("this.").unwrap_or(receiver));
        }
        if let Some(ty) = receivers.java.get(receiver).filter(|t| !t.is_empty()) {
            raw["receiver_type"] = json!(ty);
        } else if raw["is_member_call"] == true
            && !receiver.is_empty()
            && crate::extract_python::is_identifier(receiver)
            && !self
                .java_bound
                .get(caller)
                .is_some_and(|names| names.contains(receiver))
            && !extra.contains(receiver)
        {
            // Not a local, a parameter or a field of this
            // class: a field it inherits from another file,
            // whose type only the resolver sees (#4307).
            raw["receiver_unbound"] = json!(true);
        }
        // The scope's own names (an initializer's locals, a lambda's
        // parameters) bind as well as the caller's (Graphify 0.9.131, #6132).
        let mut bound = self.java_bound.get(caller).cloned().unwrap_or_default();
        bound.extend(extra.iter().cloned());
        if let Some(chain) = chain
            .and_then(|chain| java_type_chain_leaf(chain, &receivers.java, &bound, &field_names))
        {
            raw["java_receiver_chain"] = chain;
        }
    }
    /// `_java_enclosing_field` (Graphify 0.9.131, #6099): whether a class
    /// enclosing the caller's own class (or one of its bases) declares a
    /// field `name`.
    fn java_enclosing_field(&self, caller: &str, name: &str) -> bool {
        let owner = self.method_owner.get(caller).map_or("", String::as_str);
        let mut class = self.class_parent.get(owner).cloned().unwrap_or_default();
        let mut seen = BTreeSet::new();
        while !class.is_empty() && seen.insert(class.clone()) {
            if self.up_chain(&class).iter().any(|c| {
                self.java_field_names
                    .get(c)
                    .is_some_and(|f| f.contains(name))
            }) {
                return true;
            }
            class = self.class_parent.get(&class).cloned().unwrap_or_default();
        }
        false
    }
    /// `_java_stamp_qualified_type` (Graphify 0.9.131, #6099): stamp
    /// `java_qualified_type` for `pkg.Type.m()` / `pkg.Type::m` when no
    /// local, parameter, field or enclosing class's field has the first
    /// name.
    fn java_stamp_qualified_type(
        &self,
        raw: &mut Value,
        expr: Option<Node<'_>>,
        caller: &str,
        receivers: &Receivers,
        extra: &BTreeSet<String>,
    ) {
        let Some(expr) = expr else { return };
        if crate::build::truthy(&raw["receiver"]) {
            return;
        }
        let Some(dotted) = java_dotted_name(expr, self.source) else {
            return;
        };
        let head = dotted.split('.').next().unwrap_or("");
        if head != "this"
            && !extra.contains(head)
            && !receivers.java.contains_key(head)
            && !self
                .java_bound
                .get(caller)
                .is_some_and(|names| names.contains(head))
            && !self.java_enclosing_field(caller, head)
        {
            raw["java_qualified_type"] = json!(dotted);
        }
    }
    fn special(&mut self, src: &str, target: &str, rel: &str, n: Node<'t>) {
        if src == target
            || self
                .edges
                .iter()
                .any(|e| e["source"] == src && e["target"] == target && e["relation"] == rel)
        {
            return;
        }
        self.edge(
            src,
            target,
            rel,
            n.start_position().row + 1,
            None,
            Value::Null,
        );
        self.edges.last_mut().unwrap()["confidence_score"] = json!(1.0);
    }
    fn php_call_extras(&mut self, n: Node<'t>, caller: &str, name: Option<&str>) {
        if !self.is("php") {
            return;
        }
        let Some(name) = name else { return };
        if self.config.helper_fn_names.contains(name)
            && let Some(args) = n.child_by_field_name("arguments")
            && let Some(content) = super::engine_config::descendant(args, "string_content")
        {
            let key = self.text(content);
            let segment = key.split('.').next().unwrap_or("").to_lowercase();
            if let Some(target) = self
                .labels_ci
                .get(&segment)
                .or_else(|| self.labels_ci.get(&format!("{segment}.php")))
                .cloned()
            {
                self.special(caller, &target, &format!("uses_{name}"), n);
            }
        }
        if matches!(
            n.kind_name(),
            "member_call_expression" | "nullsafe_member_call_expression"
        ) && self.config.container_bind_methods.contains(name)
        {
            let classes = n
                .child_by_field_name("arguments")
                .map(children)
                .unwrap_or_default()
                .into_iter()
                .filter(|a| a.kind_name() == "argument")
                .filter_map(|a| first_child(a, &["class_constant_access_expression"]))
                .filter_map(|c| {
                    c.child_by_field_name("scope")
                        .or_else(|| first_child(c, &["name", "qualified_name", "identifier"]))
                })
                .take(2)
                .map(|n| self.text(n).to_lowercase())
                .collect::<Vec<_>>();
            if classes.len() == 2
                && let (Some(a), Some(b)) = (
                    self.labels_ci.get(&classes[0]).cloned(),
                    self.labels_ci.get(&classes[1]).cloned(),
                )
            {
                self.special(&a, &b, "bound_to", n);
            }
        }
    }
    /// Python (Graphify 0.9.127, #5658): the parameters and locals each
    /// nested function sees from its enclosing functions (LEGB; class
    /// scopes are skipped, as Python skips them). A captured variable passed
    /// as an argument is a value, never a same-named corpus function.
    /// Walking outward, a name a nearer scope imports, defines with `def` or
    /// declares `global` hides the same name further out; a nested `def` is
    /// not a variable binding here, so it still resolves through the lexical
    /// scope map; a comprehension target stays inside its comprehension.
    fn python_enclosing_locals(&self) -> BTreeMap<String, BTreeSet<String>> {
        let funcs: BTreeMap<&str, Node<'t>> = self
            .bodies
            .iter()
            .filter_map(|(id, body)| {
                body.parent()
                    .filter(|f| f.kind_name() == "function_definition")
                    .map(|f| (id.as_str(), f))
            })
            .collect();
        let mut claims_cache: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut visible_cache: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut claims = |scope: &str| -> BTreeSet<String> {
            claims_cache
                .entry(scope.to_string())
                .or_insert_with(|| {
                    let mut out = self
                        .lexical
                        .get(scope)
                        .map(|m| m.keys().cloned().collect::<BTreeSet<_>>())
                        .unwrap_or_default();
                    if let Some(func) = funcs.get(scope) {
                        out.extend(self.python_local_imports(*func).iter().cloned());
                        out.extend(python_global_names(*func, self.source));
                    }
                    out
                })
                .clone()
        };
        let mut visible = |scope: &str| -> BTreeSet<String> {
            visible_cache
                .entry(scope.to_string())
                .or_insert_with(|| match funcs.get(scope) {
                    None => self.locals.get(scope).cloned().unwrap_or_default(),
                    Some(func) => {
                        let globals = python_global_names(*func, self.source);
                        python_local_bound_names_with(*func, self.source, false)
                            .into_iter()
                            .filter(|n| !globals.contains(n))
                            .collect()
                    }
                })
                .clone()
        };
        let mut out = BTreeMap::new();
        for (caller, _) in &self.bodies {
            let mut bound = BTreeSet::new();
            let mut claimed = claims(caller.as_str());
            let mut seen = BTreeSet::from([caller.clone()]);
            let mut scope = self.parents.get(caller).filter(|s| !s.is_empty()).cloned();
            while let Some(s) = scope {
                if !seen.insert(s.clone()) {
                    break;
                }
                let scope_locals = visible(s.as_str());
                bound.extend(scope_locals.difference(&claimed).cloned());
                claimed.extend(scope_locals);
                claimed.extend(claims(s.as_str()));
                scope = self.parents.get(&s).filter(|p| !p.is_empty()).cloned();
            }
            if !bound.is_empty() {
                out.insert(caller.clone(), bound);
            }
        }
        out
    }
    fn module_dispatch(&mut self, n: Node<'t>, caller: &str, locals: &BTreeSet<String>) {
        if (self.is("python")
            && matches!(n.kind_name(), "function_definition" | "class_definition"))
            || (self.js() && set("_JS_SCOPE_BOUNDARY").contains(n.kind_name()))
        {
            return;
        }
        let vals = if self.is("python")
            && ["dictionary", "list", "set", "tuple"].contains(&n.kind_name())
        {
            python_values(n)
        } else if self.js() && matches!(n.kind_name(), "object" | "array") && {
            // The native parser can recover a malformed import's braces as
            // an object where the pinned binding produced a binding pattern.
            // Recovery nodes cannot establish a function-value reference.
            let mut parent = n.parent();
            let mut recovered = false;
            while let Some(p) = parent {
                recovered |= p.is_error();
                parent = p.parent();
            }
            !recovered
        } {
            js_dispatch_value_idents(n)
        } else {
            vec![]
        };
        for v in vals {
            self.indirect(Some(v), caller, locals, "collection");
        }
        if self.is("python") && ["dictionary", "list", "set", "tuple"].contains(&n.kind_name()) {
            for attr in python_value_attrs(n) {
                self.indirect_member(attr, caller, locals, "collection");
            }
        }
        if self.is("python") {
            if n.kind_name() == "assignment" {
                for v in ref_values(n.child_by_field_name("right")) {
                    self.indirect(Some(v), caller, locals, "assignment");
                }
            }
            if n.kind_name() == "call" {
                self.getattr(n, caller);
            }
        } else if self.js() && matches!(n.kind_name(), "call_expression" | "new_expression") {
            // A module-level require() outside a declaration
            // (`[require('./a')]`, `use(require('./a'))`, `require('./a');`)
            // is as much a dependency of the file as `const a =
            // require(...)` (Graphify 0.9.127, #5731).
            if js_free_require_call(n, self.source) {
                let line = n.start_position().row + 1;
                self.require_import_edge(n, caller, line);
            }
            if let Some(args) = n.child_by_field_name("arguments") {
                for a in children(args)
                    .into_iter()
                    .filter(|a| a.kind_name() == "identifier")
                {
                    self.indirect(Some(a), caller, locals, "argument");
                }
            }
        }
        for c in children(n) {
            self.module_dispatch(c, caller, locals);
        }
    }
    pub(crate) fn finish(mut self, root: Node<'t>) -> Value {
        // An enum member is never a call target (0.9.83, #4245).
        let case_of: BTreeSet<String> = self
            .edges
            .iter()
            .filter(|e| e["relation"] == "case_of")
            .filter_map(|e| e["target"].as_str().map(str::to_string))
            .collect();
        let free_labels = self.is("python") || self.js();
        let method_targets: BTreeSet<String> = if free_labels {
            self.edges
                .iter()
                .filter(|e| e["relation"] == "method")
                .filter_map(|e| e["target"].as_str().map(str::to_string))
                .collect()
        } else {
            BTreeSet::new()
        };
        for n in &self.nodes {
            if n["type"] == "namespace" {
                continue;
            }
            // Alias signatures are reachable through a typed receiver, not
            // by bare name (Graphify 0.9.121, f3382739).
            if n["metadata"]["kind"] == "type_alias_method" {
                continue;
            }
            let id = n["id"].as_str().unwrap_or("").to_string();
            if case_of.contains(&id) {
                continue;
            }
            // A C# constructor shares its type's name; it is reached through
            // `new` or an initializer, never a bare call, and must not shadow
            // the type (Graphify 0.9.104, #5054).
            if self.is("c_sharp") && n["metadata"]["kind"] == "constructor" {
                continue;
            }
            // An explicit interface implementation (`int IA.Get()`) is
            // called only through the interface (Graphify 0.9.109, #5193).
            if self.is("c_sharp") && crate::build::truthy(&n["metadata"]["explicit_interface"]) {
                continue;
            }
            let label = n["label"]
                .as_str()
                .unwrap_or("")
                .trim_matches(['(', ')'])
                .trim_start_matches('.')
                .to_string();
            if self.is("lua") {
                let sep = if label.contains(':') {
                    Some(':')
                } else if label.contains('.') {
                    Some('.')
                } else {
                    None
                };
                if let Some((table, _)) = sep.and_then(|sep| label.rsplit_once(sep)) {
                    self.lua_self_table.insert(id.clone(), table.to_string());
                }
            }
            if self.parents.contains_key(&id) && self.js() {
                // A JS/TS nested function is visible only inside its parent,
                // where the scoped lookup finds it: a same-named call
                // elsewhere never binds to it (Graphify 0.9.97).
                continue;
            } else if self.parents.contains_key(&id) {
                self.labels.entry(label.clone()).or_insert(id.clone());
                self.labels_ci.entry(label.to_lowercase()).or_insert(id);
            } else {
                if free_labels && !method_targets.contains(id.as_str()) {
                    self.free_labels.insert(label.clone(), id.clone());
                }
                self.labels.insert(label.clone(), id.clone());
                self.labels_ci.insert(label.to_lowercase(), id);
            }
        }
        for e in &self.edges {
            if e["relation"] == "inherits"
                && let (Some(src), Some(tgt)) = (e["source"].as_str(), e["target"].as_str())
            {
                self.local_bases
                    .entry(src.to_string())
                    .or_default()
                    .push(tgt.to_string());
            }
        }
        let lexical = self.lexical_relations();
        if self.self_call_language() || lexical.is_some() {
            let label_by_id: BTreeMap<&str, &str> = self
                .nodes
                .iter()
                .filter_map(|n| Some((n["id"].as_str()?, n["label"].as_str().unwrap_or(""))))
                .collect();
            // An explicit interface implementation (`int IA.Get()`) is no
            // unqualified call's target (Graphify 0.9.109, #5193).
            let explicit: BTreeSet<&str> = self
                .nodes
                .iter()
                .filter(|n| crate::build::truthy(&n["metadata"]["explicit_interface"]))
                .filter_map(|n| n["id"].as_str())
                .collect();
            for e in &self.edges {
                let (Some(src), Some(tgt)) = (e["source"].as_str(), e["target"].as_str()) else {
                    continue;
                };
                if e["relation"] == "contains" && lexical.is_some() {
                    // Two nested classes of one name are one node: which class
                    // lies around it is unknown.
                    match self.class_parent.get(tgt) {
                        None => {
                            self.class_parent.insert(tgt.to_string(), src.to_string());
                        }
                        Some(outer) if outer != src => {
                            self.class_parent.insert(tgt.to_string(), String::new());
                        }
                        Some(_) => {}
                    }
                    continue;
                }
                if e["relation"] == "contains" && self.js() {
                    self.js_factory_scope
                        .entry(tgt.to_string())
                        .or_insert_with(|| src.to_string());
                }
                if self.is("c_sharp") && e["relation"] == "defines" && e["context"] == "field" {
                    // A property or indexer whose accessors make calls: an
                    // unqualified call in them looks in its type first, like
                    // a method's; never a call target by name (Graphify
                    // 0.9.104, #5056).
                    self.method_owner
                        .entry(tgt.to_string())
                        .or_insert_with(|| src.to_string());
                }
                if e["relation"] != "method" {
                    continue;
                }
                // Returned arrows are object members but capture the
                // factory's `this`: the returned object is not their
                // receiver (Graphify 0.9.123, #5593).
                if !self.ts_scopes.returned_arrows.contains(tgt) {
                    self.method_owner.insert(tgt.to_string(), src.to_string());
                }
                if explicit.contains(tgt) {
                    continue;
                }
                let name = label_by_id
                    .get(tgt)
                    .copied()
                    .unwrap_or("")
                    .trim_matches(['(', ')'])
                    .trim_start_matches('.')
                    .to_string();
                let name = if self.is("php") {
                    crate::dedup_strings::casefold(&name)
                } else {
                    name
                };
                self.methods_by_owner
                    .entry((src.to_string(), name))
                    .or_insert_with(|| tgt.to_string());
            }
            if let Some(relations) = lexical {
                let nid_to_sf: BTreeMap<&str, &str> = self
                    .nodes
                    .iter()
                    .filter_map(|n| {
                        Some((n["id"].as_str()?, n["source_file"].as_str().unwrap_or("")))
                    })
                    .collect();
                self.lexical_bases = lexical_class_bases(
                    &self.edges,
                    relations,
                    &label_by_id,
                    &nid_to_sf,
                    &self.method_owner,
                    &self.methods_by_owner,
                    &self.class_parent,
                    &self.interfaces,
                );
            }
            if self.is("scala") {
                let label = |id: &str| label_by_id.get(id).copied().unwrap_or("").to_string();
                let members = &mut self.scala_members;
                let listed: BTreeSet<&String> = self
                    .method_owner
                    .values()
                    .chain(self.lexical_bases.keys())
                    .chain(self.class_parent.keys())
                    .collect();
                for id in listed {
                    members.types.entry(label(id)).or_default().push(id.clone());
                }
                for (id, outer) in &self.class_parent {
                    members
                        .nested
                        .insert((outer.clone(), label(id)), id.clone());
                }
                members.concrete = self.bodies.iter().map(|(id, _)| id.clone()).collect();
            }
        }
        if self.is("python") {
            // Typed parameters and locals per function (#4198), and locals
            // bound to a member-call result (Graphify 0.9.96); then `self.X`
            // per class from the bindings in its methods (#2860), where an
            // unchanged typed local carries its class. Conflicting or
            // untypable bindings poison the field.
            for (caller, body) in &self.bodies {
                let (bindings, factories) = python_local_class_bindings(*body, self.source);
                self.python_var_types.insert(caller.clone(), bindings);
                self.python_factory_bindings
                    .insert(caller.clone(), factories);
                let Some(owner) = self.method_owner.get(caller) else {
                    continue;
                };
                let fields = self.python_attr_types.entry(owner.clone()).or_default();
                for (attr, class) in
                    python_self_attr_bindings(*body, self.source, self.python_var_types.get(caller))
                {
                    let kept = match fields.get(&attr) {
                        Some(previous) if *previous != class => None,
                        _ => class,
                    };
                    fields.insert(attr, kept);
                }
            }
            // `@property` readers are marked for the attribute-read pass
            // (#4337), and a scalar class return annotation for the factory
            // receivers (Graphify 0.9.96).
            let mut properties = BTreeSet::new();
            let mut return_types: BTreeMap<String, String> = BTreeMap::new();
            // pytest fixtures (0.9.92, #4332): what each fixture returns, and
            // the parameters of tests and fixtures pytest fills, in test
            // modules and `conftest.py` only.
            let test_module = python_is_test_module(&self.path);
            let mut fixtures: BTreeMap<String, String> = BTreeMap::new();
            let mut fixture_params: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (caller, body) in &self.bodies {
                let empty = PythonBindings::new();
                let bindings = self.python_var_types.get(caller).unwrap_or(&empty);
                let func = body
                    .parent()
                    .filter(|f| f.kind_name() == "function_definition");
                if let Some(class) = func.and_then(|f| {
                    python_class_ref(f.child_by_field_name("return_type"), self.source)
                }) {
                    return_types.insert(caller.clone(), class);
                }
                if func.is_some_and(|f| python_is_property(f, self.source)) {
                    properties.insert(caller.clone());
                }
                if let Some(func) = func.filter(|_| test_module) {
                    let fixture = python_is_pytest_fixture(func, self.source);
                    if fixture {
                        fixtures.insert(
                            caller.clone(),
                            python_fixture_type(func, self.source, bindings),
                        );
                    }
                    if fixture
                        || func
                            .child_by_field_name("name")
                            .is_some_and(|n| self.text(n).starts_with("test"))
                    {
                        fixture_params
                            .insert(caller.clone(), python_untouched_params(func, self.source));
                    }
                }
            }
            self.python_fixture_params.extend(fixture_params);
            for n in &mut self.nodes {
                if let Some(class) = n["id"].as_str().and_then(|id| return_types.get(id)) {
                    n["_py_return_type"] = json!(class);
                }
                if n["id"].as_str().is_some_and(|id| properties.contains(id)) {
                    n["_py_property"] = json!(true);
                }
                if let Some(kind) = n["id"].as_str().and_then(|id| fixtures.get(id)) {
                    n["_py_fixture"] = json!(kind);
                }
            }
        }
        // Java: each body's own bound names are its locals for the call walk
        // (Graphify 0.9.110, #5185).
        let mut java_locals: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        if self.is("java") {
            for (body, (method, _)) in &self.method_scopes {
                java_locals.insert(*body, java_bound_names(*method, self.source));
            }
            // Names a receiver can be without being an inherited field, per
            // caller: overloads share one node, so their names are pooled.
            // A class's initializers share the class's node but not their
            // locals: each one's own names reach the call walk as its extra
            // locals instead (Graphify 0.9.131, #6132).
            let mut callers: BTreeMap<usize, String> = self
                .bodies
                .iter()
                .map(|(caller, body)| (body.id(), caller.clone()))
                .collect();
            let initializer_ids: BTreeSet<usize> = self
                .initializers
                .iter()
                .map(|(_, init)| init.id())
                .collect();
            callers.extend(
                self.initializers
                    .iter()
                    .map(|(owner, init)| (init.id(), owner.clone())),
            );
            for (body, (_, class)) in &self.method_scopes {
                let Some(caller) = callers.get(body) else {
                    continue;
                };
                let mut names = if initializer_ids.contains(body) {
                    BTreeSet::new()
                } else {
                    java_locals.get(body).cloned().unwrap_or_default()
                };
                for ancestor in self.up_chain(class) {
                    names.extend(
                        self.java_field_names
                            .get(&ancestor)
                            .into_iter()
                            .flatten()
                            .cloned(),
                    );
                }
                self.java_bound
                    .entry(caller.clone())
                    .or_default()
                    .extend(names);
            }
        }
        let mut receiver_tables = BTreeMap::new();
        // One table per class: a type can have thousands of initialized
        // fields, each a scope of its own.
        let mut class_fields: BTreeMap<&str, Rc<Table>> = BTreeMap::new();
        for (body, (method, owner)) in &self.method_scopes {
            let fields = class_fields.entry(owner.as_str()).or_insert_with(|| {
                let mut fields = Table::new();
                for cls in self.up_chain(owner) {
                    if let Some(f) = self.fields.get(&cls) {
                        for (k, v) in f {
                            fields.entry(k.clone()).or_insert(v.clone());
                        }
                    }
                }
                Rc::new(fields)
            });
            let mut table = Receivers::default();
            if self.is("java") {
                table.java = java_method_receiver_types(*method, self.source, fields);
            }
            if self.is("c_sharp") {
                table.csharp = Some(csharp_method_receiver_types(*method, self.source, fields));
            }
            receiver_tables.insert(*body, table);
        }
        if self.is("cpp") {
            // Each function's table (a local shadows a parameter there), then
            // the class fields; a name typed differently in two places is
            // ambiguous and dropped (Graphify 0.9.101, #3215).
            // A class field of unknown type still names a class member, so a
            // call on it defers (Graphify 0.9.106).
            self.cpp_unknown_fields = self
                .nodes
                .iter()
                .filter_map(|n| {
                    let fields = n.get("_cpp_fields")?.as_object()?;
                    Some((
                        n["id"].as_str().unwrap_or("").to_string(),
                        fields
                            .iter()
                            .filter(|(_, v)| v.as_str().is_none_or(str::is_empty))
                            .map(|(k, _)| k.clone())
                            .collect(),
                    ))
                })
                .collect();
            let mut conflicting = BTreeSet::new();
            let mut fold = |table: BTreeMap<String, String>, type_table: &mut Table| {
                for (var, ty) in table {
                    if ty.is_empty() || type_table.entry(var.clone()).or_insert(ty.clone()) != &ty {
                        conflicting.insert(var);
                    }
                }
            };
            for (caller, body) in &self.bodies {
                let mut table = BTreeMap::new();
                cpp_local_var_types(*body, self.source, &mut table);
                cpp_parameter_types(*body, self.source, &mut table);
                fold(table, &mut self.type_table);
                // Overloads share one id: their ranges are merged, each
                // covering only its own declaration (Graphify 0.9.131,
                // #6131).
                let merged = self.cpp_local_bindings.entry(caller.clone()).or_default();
                for (name, ranges) in cpp_local_binding_ranges(*body, self.source) {
                    merged.entry(name).or_default().extend(ranges);
                }
            }
            let mut fields = BTreeMap::new();
            cpp_field_types(root, self.source, &mut fields);
            fold(fields, &mut self.type_table);
            for var in conflicting {
                self.type_table.remove(&var);
            }
            // The file's lookup facts (Graphify 0.9.106).
            let facts = cpp_resolution_facts(root, self.source);
            let file = self.file.clone();
            if let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == file.as_str()) {
                node["_cpp_type_bindings"] = json!(facts.bindings);
                node["_cpp_include_positions"] = json!(facts.includes);
                node["_cpp_include_paths"] = json!(facts.include_paths);
            }
        }
        for (_, body) in &self.bodies {
            if self.is("swift") {
                swift_local_var_types(
                    *body,
                    self.source,
                    &mut self.type_table,
                    Some(&mut self.swift_factory),
                );
            }
        }
        if self.is("python") {
            self.python_shadow = Some(super::engine_scope::PythonReceiverShadow::new(
                root,
                self.source,
            ));
            self.python_module_instances = python_module_instance_types(root, self.source);
        }
        // An owned TypeScript callable's body is walked on its own: it sees
        // the names its enclosing scopes bind (Graphify 0.9.123, #5593).
        let owned: Vec<_> = self.ts_scopes.body_owners.values().copied().collect();
        for body in owned {
            if let Some(closure) = body.parent() {
                self.closure_locals
                    .insert(body.id(), js_enclosing_bound_names(closure, self.source));
            }
        }
        let python_enclosing = if self.is("python") {
            self.python_enclosing_locals()
        } else {
            BTreeMap::new()
        };
        for (caller, body) in self.bodies.clone() {
            let mut table = receiver_tables.remove(&body.id()).unwrap_or_default();
            if self.is("ruby") {
                table.ruby = engine_ruby::local_class_bindings(body, self.source);
                table.ruby_locals = engine_ruby::local_names(body, self.source);
            }
            let mut extra = self
                .closure_locals
                .get(&body.id())
                .cloned()
                .unwrap_or_default();
            extra.extend(java_locals.get(&body.id()).into_iter().flatten().cloned());
            extra.extend(python_enclosing.get(&caller).into_iter().flatten().cloned());
            self.walk_calls(body, &caller, &table, &extra);
        }
        for (caller, n) in self.initializers.clone() {
            // A Java initializer has a receiver table and locals of its own
            // (Graphify 0.9.131, #6132).
            let table = receiver_tables.remove(&n.id()).unwrap_or_default();
            let extra = java_locals.get(&n.id()).cloned().unwrap_or_default();
            self.walk_calls(n, &caller, &table, &extra);
        }
        let mut pairs = BTreeSet::new();
        for (event, listener, line) in self.listeners.clone() {
            if let (Some(a), Some(b)) = (
                self.labels_ci.get(&event.to_lowercase()).cloned(),
                self.labels_ci.get(&listener.to_lowercase()).cloned(),
            ) && a != b
                && pairs.insert((a.clone(), b.clone()))
            {
                self.edge(&a, &b, "listened_by", line, None, Value::Null);
                self.edges.last_mut().unwrap()["confidence_score"] = json!(1.0);
            }
        }
        let file = self.file.clone();
        if self.is("python") {
            self.module_dispatch(root, &file, &python_module_bound_names(root, self.source));
        } else if self.js() {
            self.module_dispatch(root, &file, &js_module_bound_names(root, self.source));
        }
        // Duplicate edges are dropped by their canonical JSON (sorted keys);
        // the bytes are written directly and the kept records move out.
        let mut payloads = BTreeSet::new();
        let edges = std::mem::take(&mut self.edges)
            .into_iter()
            .filter(|e| {
                self.seen.contains(e["source"].as_str().unwrap_or(""))
                    && (self.seen.contains(e["target"].as_str().unwrap_or(""))
                        || ["imports", "imports_from", "re_exports"]
                            .contains(&e["relation"].as_str().unwrap_or("")))
            })
            .filter(|e| payloads.insert(crate::extract_normalize::canonical_bytes(e)))
            .collect::<Vec<_>>();
        self.raw.extend(self.mixins.clone());
        if self.is("python") {
            // Attribute reads that may run a `@property` getter (#4337).
            let reads = python_property_reads(
                &self.bodies,
                self.source,
                &self.path,
                &self.python_var_types,
                &self.python_attr_types,
                &self.method_owner,
            );
            self.raw.extend(reads);
        }
        let ctor_records = std::mem::take(&mut self.csharp_ctor_records);
        self.raw.extend(ctor_records);
        // Per-file field tables for the corpus member-call resolvers, keyed
        // by class label and source file; C# also exports each class's method
        // return types (`csharp_returns`, #4266).
        let mut fields = vec![];
        let lang = if self.is("java") { "java" } else { "csharp" };
        let tables = self
            .field_order
            .iter()
            .filter_map(|class| Some((lang, class.as_str(), json!(self.fields.get(class)?))))
            .chain(
                self.java_static_fields
                    .iter()
                    .map(|(class, table)| ("java_static", class.as_str(), json!(table))),
            )
            .chain(
                self.csharp_returns
                    .iter()
                    .map(|(class, methods)| ("csharp_returns", class.as_str(), methods.clone())),
            );
        for (lang, class, table) in tables {
            if table.as_object().is_some_and(|t| !t.is_empty())
                && let Some(n) = self.nodes.iter().find(|n| n["id"] == class)
                && n["label"].as_str().is_some_and(|l| !l.is_empty())
            {
                // The type's path and namespace tell same-named nested types
                // apart (Graphify 0.9.110, #5185).
                let namespace = n["metadata"]
                    .get("namespace")
                    .cloned()
                    .unwrap_or_else(|| json!(""));
                fields.push(json!({"lang":lang,"class_label":n["label"],"source_file":n["source_file"],"fields":table,
                    "type_path":self.type_paths.get(class),"namespace":namespace}));
            }
        }
        for n in &mut self.nodes {
            if let Some(ret) = n["id"]
                .as_str()
                .and_then(|id| self.java_returns.get(id))
                .filter(|r| !r.is_empty())
            {
                n["_java_ret"] = json!(ret);
            }
        }
        if self.js() {
            ts_mark_public_twins(root, self.source, &mut self.nodes, &edges);
        }
        for n in &mut self.nodes {
            let id = n["id"].as_str().unwrap_or("");
            if let Some(qualified) = self.cpp_qualified.get(id) {
                n["_cpp_qualified"] = json!(qualified);
            }
            let id = n["id"].as_str().unwrap_or("");
            if self.callable.contains(id) {
                let class = self.classes.contains(id);
                // Its label names the base type (Graphify 0.9.131, #6108).
                let anonymous = class && self.java_anonymous.contains(id);
                n["_callable"] = json!(true);
                if class {
                    n["_callable_class"] = json!(true);
                }
                if anonymous {
                    n["_java_anonymous"] = json!(true);
                }
            }
        }
        // The records move into the result (`json!` would copy each through
        // the serializer); the keys keep their order.
        let mut out = serde_json::Map::new();
        out.insert(
            "nodes".into(),
            Value::Array(std::mem::take(&mut self.nodes)),
        );
        out.insert("edges".into(), Value::Array(edges));
        out.insert(
            "raw_calls".into(),
            Value::Array(std::mem::take(&mut self.raw)),
        );
        let mut out = Value::Object(out);
        if !self.ts_scopes.body_owners.is_empty() {
            out["_ts_owned_callable_bodies"] = Value::Object(
                self.ts_scopes
                    .body_owners
                    .iter()
                    .map(|(id, body)| (id.clone(), json!([body.start_byte(), body.end_byte()])))
                    .collect(),
            );
        }
        // Calls bound to a local binding, with or without owned callables
        // (Graphify 0.9.124, #5612: destructured names bind locally).
        if !self.ts_scopes.local_call_offsets.is_empty() {
            out["_ts_local_call_offsets"] = json!(self.ts_scopes.local_call_offsets);
            out["_ts_import_alias_calls"] = json!(self.ts_scopes.import_alias_calls);
        }
        // Graphify 0.9.125 (3532f01e).
        if !self.ts_scopes.import_alias_calls.is_empty()
            || !self.ts_scopes.local_alias_calls.is_empty()
        {
            out["_ts_local_alias_calls"] = json!(self.ts_scopes.local_alias_calls);
        }
        if !fields.is_empty() {
            out["member_field_tables"] = json!(fields);
        }
        if root.has_error() {
            // A missing anonymous token can set has_error() without appearing
            // in named_children(). Preserve the smallest containing error node
            // as the location when no named ERROR/MISSING child is available.
            let mut first_error = root;
            while !first_error.is_error() && !first_error.is_missing() {
                let Some(child) = children(first_error).into_iter().find(|n| n.has_error()) else {
                    break;
                };
                first_error = child;
            }
            let mut stack = vec![root];
            // The first ERROR spanning lines: the region the warning gate
            // selects on, not an earlier fully recovered one (Graphify
            // 0.9.96, #4711).
            let mut lossy: Option<Node<'_>> = None;
            while let Some(n) = stack.pop() {
                if n.is_error()
                    && n.end_position().row > n.start_position().row
                    && lossy.is_none_or(|b| n.start_byte() < b.start_byte())
                {
                    lossy = Some(n);
                }
                stack.extend(children(n).into_iter().rev());
            }
            out["parse_errors"] = json!({"first_error_line":first_error.start_position().row + 1,"multiline_error":lossy.is_some()});
            if let Some(lossy) = lossy {
                out["parse_errors"]["lossy_error_line"] = json!(lossy.start_position().row + 1);
            }
        }
        if self.is("kotlin")
            && let Some(p) = children(root)
                .into_iter()
                .find(|n| matches!(n.kind_name(), "package_header" | "package"))
        {
            let raw = self.text(p);
            let name = raw
                .trim()
                .trim_start_matches("package")
                .trim()
                .trim_end_matches(';')
                .trim();
            if !name.is_empty() {
                out["kotlin_package"] = json!(name);
                // Each callable carries its package, so an import resolves to
                // the declaration it names (Graphify 0.9.110, #5185).
                if let Some(nodes) = out["nodes"].as_array_mut() {
                    for n in nodes {
                        if self.callable.contains(n["id"].as_str().unwrap_or("")) {
                            let mut merged = n["metadata"].as_object().cloned().unwrap_or_default();
                            merged.insert("namespace".into(), json!(name));
                            n["metadata"] = Value::Object(crate::security::sanitize_metadata(
                                Some(&Value::Object(merged)),
                            ));
                        }
                    }
                }
                if let Some(tables) = out["member_field_tables"].as_array_mut() {
                    for entry in tables {
                        entry["namespace"] = json!(name);
                    }
                }
            }
        }
        if !self.swift_extensions.is_empty() {
            out["swift_extensions"] = json!(self.swift_extensions);
        }
        // `const x = Factory.make()` receivers and static factory returns
        // (Graphify 0.9.129, #5889).
        let mut ts_factory_pending = TsFactoryPending::new();
        let mut ts_static_returns = BTreeMap::new();
        if self.js() {
            // Class fields go on their class node (`_ts_fields`), never into
            // the file-wide table: `this.x` reads the caller's class and its
            // bases, which may live in files an incremental rebuild does not
            // re-extract (0.9.91).
            let mut fields = TsFieldTable::new();
            ts_receiver_type_table(
                root,
                self.source,
                &mut self.type_table,
                Some(&mut fields),
                Some(&mut ts_factory_pending),
            );
            ts_static_returns = ts_static_factory_returns(root, self.source);
            if let Some(nodes) = out["nodes"].as_array_mut() {
                ts_attach_class_fields(nodes, &fields, &self.path);
                ts_attach_static_returns(nodes, &ts_static_returns, &self.path);
            }
        }
        if self.is("php") {
            // Each member call's receiver typed by its own scope; "" is
            // untyped there, no edge (Graphify 0.9.132, #6125).
            let mut types_at = None;
            for raw in out["raw_calls"].as_array_mut().into_iter().flatten() {
                let Some(byte) = raw
                    .as_object_mut()
                    .and_then(|o| o.shift_remove("php_call_byte"))
                else {
                    continue;
                };
                let types =
                    types_at.get_or_insert_with(|| php_receiver_types_at_calls(root, self.source));
                let typed = byte
                    .as_u64()
                    .and_then(|b| types.get(&(b as usize)))
                    .filter(|(name, _)| raw["receiver"].as_str() == Some(name.as_str()))
                    .and_then(|(_, ty)| ty.clone())
                    .unwrap_or_default();
                raw["php_receiver_type"] = json!(typed);
            }
            // Each closure's context by its node's position in this file's
            // node list, checked against label and line, not by id: an id
            // that collides with another file's is salted later (Graphify
            // 0.9.132, #6084).
            if !self.php_closure_scopes.is_empty() {
                let nodes = out["nodes"].as_array().cloned().unwrap_or_default();
                let index = nodes
                    .iter()
                    .enumerate()
                    .map(|(i, n)| (n["id"].as_str().unwrap_or("").to_string(), i))
                    .collect::<BTreeMap<_, _>>();
                let node_ref = |id: &str| {
                    index
                        .get(id)
                        .map(|&i| json!([nodes[i]["label"], nodes[i]["source_location"], i]))
                };
                let mut closures = vec![];
                for (closure, records) in &self.php_closure_scopes {
                    for scope in records {
                        if let (Some(own), Some(parent)) =
                            (node_ref(closure), node_ref(&scope.parent))
                        {
                            closures.push(json!({"closure": own, "parent": parent,
                                "no_this": scope.no_this, "in_trait": scope.in_trait,
                                "rebound": scope.rebound, "lines": scope.lines}));
                        }
                    }
                }
                if !closures.is_empty() {
                    out["php_closure_scopes"] = json!({"path": self.path, "closures": closures});
                }
            }
        }
        let key = if self.is("swift") {
            Some("swift_type_table")
        } else if self.js() {
            Some("ts_type_table")
        } else if self.is("cpp") {
            Some("cpp_type_table")
        } else {
            None
        };
        if let Some(key) = key
            && (!self.type_table.is_empty()
                || !self.swift_factory.is_empty()
                || !ts_factory_pending.is_empty()
                || !ts_static_returns.is_empty())
        {
            out[key] = json!({"path":self.path,"table":self.type_table});
            if self.is("swift") && !self.swift_factory.is_empty() {
                out[key]["factory"] = json!(self.swift_factory);
            }
            if self.js() {
                if !ts_factory_pending.is_empty() {
                    out[key]["factory"] = Value::Object(
                        ts_factory_pending
                            .iter()
                            .map(|(name, (ty, method))| (name.clone(), json!([ty, method])))
                            .collect(),
                    );
                }
                // Pair keys joined with a character no identifier holds.
                if !ts_static_returns.is_empty() {
                    out[key]["static_returns"] = Value::Object(
                        ts_static_returns
                            .iter()
                            .map(|((class, method), ret)| {
                                (format!("{class}\u{0}{method}"), json!(ret))
                            })
                            .collect(),
                    );
                }
            }
        }
        out
    }
}
/// `_java_creation_type` (Graphify 0.9.133, #6254): the type path of
/// `new Outer.Inner<T>()`, without comments and type arguments.
fn java_creation_type(node: Node<'_>, source: &[u8]) -> String {
    if node.kind_name() == "type_identifier" {
        return read_text(node, source);
    }
    named(node)
        .into_iter()
        .filter(|child| {
            matches!(
                child.kind_name(),
                "type_identifier" | "scoped_type_identifier" | "generic_type"
            )
        })
        .map(|child| java_creation_type(child, source))
        .collect::<Vec<_>>()
        .join(".")
}
/// `_java_member_receiver` (Graphify 0.9.129, #5924): `(name, is this
/// field, chain)` of a Java member call's receiver: a plain name, `this`,
/// `super` or `this.field`, else the chain that types it.
fn java_member_receiver(r: Node<'_>, source: &[u8]) -> (Option<String>, bool, Option<Value>) {
    match r.kind_name() {
        "identifier" | "type_identifier" | "this" | "super" => {
            (Some(read_text(r, source)), false, None)
        }
        "field_access"
            if r.child_by_field_name("object")
                .is_some_and(|o| o.kind_name() == "this")
                && r.child_by_field_name("field").is_some() =>
        {
            let field = r.child_by_field_name("field").map(|f| read_text(f, source));
            (
                Some(format!("this.{}", field.unwrap_or_default())),
                true,
                None,
            )
        }
        // `Service.INSTANCE.get()`: typed from the static field, not a bare
        // `get()` (0.9.108, #5149); a call, `new` or cast receiver is typed
        // by the resolver from declared return types (0.9.88, #4304).
        _ => (None, false, java_receiver_chain(Some(r), source, 0)),
    }
}
/// `_java_method_reference` (Graphify 0.9.129, #5924): `(receiver node,
/// method name)` of `svc::run`, or `None` for `Type::new`.
fn java_method_reference<'t>(n: Node<'t>, source: &[u8]) -> Option<(Node<'t>, String)> {
    let parts: Vec<Node<'t>> = named(n)
        .into_iter()
        .filter(|c| !matches!(c.kind_name(), "line_comment" | "block_comment"))
        .collect();
    if parts.len() < 2 || parts[parts.len() - 1].kind_name() != "identifier" {
        return None;
    }
    let mut receiver = parts[0];
    if receiver.kind_name() == "generic_type" {
        // `Box<String>::get` names a method of `Box`.
        receiver = named(receiver).into_iter().next()?;
    }
    Some((receiver, read_text(parts[parts.len() - 1], source)))
}
/// `_java_dotted_name` (Graphify 0.9.129, #5924): `demo.Svc` when a
/// `field_access` is only names, which a type can also be.
/// `_kotlin_nav_identifier_segments`: a navigation chain's dotted
/// identifier segments (`com.example.Foo.bar`), or `None` when any segment
/// is not a plain identifier. A prefix `!` on the head is seen through
/// (Graphify 0.9.131, #6112).
fn kotlin_nav_identifier_segments(nav: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut segments = vec![];
    let mut node = nav;
    while node.kind_name() == "navigation_expression" {
        let parts = named(node);
        let [head, tail] = parts[..] else {
            return None;
        };
        if !matches!(tail.kind_name(), "simple_identifier" | "identifier") {
            return None;
        }
        segments.push(read_text(tail, source));
        node = head;
    }
    if node.kind_name() == "unary_expression"
        && node
            .child_by_field_name("operator")
            .is_some_and(|o| o.kind_name() == "!")
    {
        node = node.child_by_field_name("argument")?;
    }
    if !matches!(node.kind_name(), "simple_identifier" | "identifier") {
        return None;
    }
    segments.push(read_text(node, source));
    segments.reverse();
    Some(segments)
}
/// `_kotlin_receiver_call_parts` (Graphify 0.9.131, #6106): the receiver
/// call of `f().m()` (through parentheses and `!!`) and its name segments;
/// `None` for a receiver that is no call.
fn kotlin_receiver_call_parts<'t>(
    call: Option<Node<'t>>,
    source: &[u8],
) -> Option<(Node<'t>, Vec<String>)> {
    let mut call = call?;
    loop {
        match call.kind_name() {
            "parenthesized_expression" => {
                call = named(call).into_iter().find(|c| !c.is_extra())?;
            }
            "unary_expression" => {
                if call
                    .child_by_field_name("operator")
                    .is_none_or(|o| o.kind_name() != "!!")
                {
                    return None;
                }
                call = call.child_by_field_name("argument")?;
            }
            _ => break,
        }
    }
    if call.kind_name() != "call_expression" {
        return None;
    }
    let mut factory = named(call).into_iter().next();
    if let Some(f) = factory.filter(|f| f.kind_name() == "navigation_expression") {
        let parts = named(f);
        if parts.len() == 2 && parts[0].kind_name() == "this_expression" {
            factory = Some(parts[1]);
        } else {
            return Some((
                call,
                kotlin_nav_identifier_segments(f, source).unwrap_or_default(),
            ));
        }
    }
    if let Some(f) = factory.filter(|f| KOTLIN_IDENTIFIERS.contains(&f.kind_name())) {
        return Some((call, vec![read_text(f, source)]));
    }
    Some((call, vec![]))
}
/// `_kotlin_returns_this` (Graphify 0.9.131, #6106): an inferred
/// expression body returning the declaring instance. A label can name an
/// outer instance, and an extension's plain `this` is its receiver.
fn kotlin_returns_this(body: Node<'_>, owner_name: &str, source: &[u8]) -> bool {
    let Some(decl) = body
        .parent()
        .filter(|_| body.kind_name() == "function_body")
    else {
        return false;
    };
    let parts: Vec<_> = children(body)
        .into_iter()
        .filter(|c| !c.is_extra())
        .collect();
    if parts.len() != 2 || parts[0].kind_name() != "=" || parts[1].has_error() {
        return false;
    }
    let mut expr = parts[1];
    while expr.kind_name() == "parenthesized_expression" {
        let inner: Vec<_> = named(expr).into_iter().filter(|c| !c.is_extra()).collect();
        let [only] = inner[..] else {
            return false;
        };
        expr = only;
    }
    let text = read_text(expr, source);
    expr.kind_name() == "this_expression"
        && (text == "this" || text == format!("this@{owner_name}"))
        && !children(decl).iter().any(|c| c.kind_name() == ".")
        && kotlin_function_return_type_node(decl).is_none()
}
fn java_dotted_name(n: Node<'_>, source: &[u8]) -> Option<String> {
    let mut parts = vec![];
    let mut node = n;
    while node.kind_name() == "field_access" {
        let (Some(owner), Some(field)) = (
            node.child_by_field_name("object"),
            node.child_by_field_name("field"),
        ) else {
            return None;
        };
        if field.kind_name() != "identifier" {
            return None;
        }
        parts.push(read_text(field, source));
        node = owner;
    }
    if parts.is_empty() || node.kind_name() != "identifier" {
        return None;
    }
    parts.push(read_text(node, source));
    parts.reverse();
    Some(parts.join("."))
}
/// `_csharp_member_call_parts` (0.9.74 #3797): the name and receiver nodes
/// of `recv.M()` and of the null-conditional `recv?.M()`, whose receiver is
/// the `condition` and whose name sits in a `member_binding_expression`.
const KOTLIN_IDENTIFIERS: [&str; 3] = ["identifier", "simple_identifier", "type_identifier"];
/// `_kotlin_type_name`: the type `Greeter`, `Greeter?` or `Box<T>` names,
/// with its written qualifier, so `other.Title` cannot bind to a local alias
/// `Title` (Graphify 0.9.133, #6237); other types name nothing.
pub(crate) fn kotlin_type_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let mut node = node?;
    if node.kind_name() == "nullable_type" {
        node = children(node)
            .into_iter()
            .find(|c| c.kind_name() == "user_type")?;
    }
    if node.kind_name() != "user_type" {
        return None;
    }
    // Older grammars nest each dotted segment in a simple_user_type.
    let mut parts = children(node)
        .into_iter()
        .filter(|c| c.kind_name() == "simple_user_type")
        .collect::<Vec<_>>();
    if parts.is_empty() {
        parts.push(node);
    }
    let name = parts
        .into_iter()
        .flat_map(children)
        .filter(|c| KOTLIN_IDENTIFIERS.contains(&c.kind_name()))
        .map(|c| read_text(c, source))
        .collect::<Vec<_>>()
        .join(".");
    (!name.is_empty()).then_some(name)
}
/// `_kotlin_declared_type`: the type a binding declares, or `Name` for
/// `= Name(...)`; empty when neither says.
pub(crate) fn kotlin_declared_type(
    decl: Node<'_>,
    initializer: Option<Node<'_>>,
    source: &[u8],
) -> String {
    for c in children(decl) {
        if let Some(name) = kotlin_type_name(Some(c), source).filter(|n| !n.is_empty()) {
            return name;
        }
    }
    if let Some(init) = initializer.filter(|i| i.kind_name() == "call_expression")
        && let Some(callee) = init.child(0)
        && KOTLIN_IDENTIFIERS.contains(&callee.kind_name())
    {
        let text = read_text(callee, source);
        if upper(&text) {
            return text;
        }
    }
    String::new()
}
pub(crate) fn kotlin_binding_name(decl: Node<'_>, source: &[u8]) -> Option<String> {
    children(decl)
        .into_iter()
        .find(|c| KOTLIN_IDENTIFIERS.contains(&c.kind_name()))
        .map(|c| read_text(c, source))
}
/// `_kotlin_variable_binding`: the type of `name` when this (multi-)variable
/// declaration binds it (empty when untyped), else `None`.
fn kotlin_variable_binding(
    decl: Node<'_>,
    name: &str,
    initializer: Option<Node<'_>>,
    source: &[u8],
) -> Option<String> {
    if decl.kind_name() == "variable_declaration"
        && kotlin_binding_name(decl, source).as_deref() == Some(name)
    {
        return Some(kotlin_declared_type(decl, initializer, source));
    }
    if decl.kind_name() == "multi_variable_declaration"
        && children(decl).into_iter().any(|v| {
            v.kind_name() == "variable_declaration"
                && kotlin_binding_name(v, source).as_deref() == Some(name)
        })
    {
        return Some(String::new());
    }
    None
}
fn kotlin_property_binding(prop: Node<'_>, name: &str, source: &[u8]) -> Option<String> {
    let named = named(prop);
    for (i, child) in named.iter().enumerate() {
        if let Some(bound) =
            kotlin_variable_binding(*child, name, named.get(i + 1).copied(), source)
        {
            return Some(bound);
        }
    }
    None
}
/// `_kotlin_receiver_type`: [`kotlin_binding_type`] by its short name, which
/// member lookup uses even for a qualified declaration.
fn kotlin_receiver_type(
    call: Node<'_>,
    name: &str,
    source: &[u8],
    this_field: bool,
) -> Option<String> {
    kotlin_binding_type(call, name, source, this_field)
        .map(|ty| ty.rsplit('.').next().unwrap_or("").to_string())
}
/// `_kotlin_binding_type` (Graphify 0.9.114): the declared type of
/// receiver `name` at `call`, by Kotlin's lexical scoping. `Some("")`: a
/// binding in scope hides the name but gives no type; `None`: nothing in this
/// file binds it.
pub(crate) fn kotlin_binding_type(
    call: Node<'_>,
    name: &str,
    source: &[u8],
    this_field: bool,
) -> Option<String> {
    let mut node = call.parent();
    while let Some(n) = node {
        let t = n.kind_name();
        if !this_field {
            let mut bound: Option<String> = None;
            match t {
                "function_declaration" | "anonymous_function" | "secondary_constructor" => {
                    for params in children(n) {
                        if params.kind_name() != "function_value_parameters" {
                            continue;
                        }
                        for param in children(params) {
                            if param.kind_name() == "parameter"
                                && kotlin_binding_name(param, source).as_deref() == Some(name)
                            {
                                bound = Some(kotlin_declared_type(param, None, source));
                            }
                        }
                    }
                }
                "lambda_literal" => {
                    match children(n)
                        .into_iter()
                        .find(|c| c.kind_name() == "lambda_parameters")
                    {
                        None => {
                            if name == "it" {
                                bound = Some(String::new());
                            }
                        }
                        Some(params) => {
                            for decl in children(params) {
                                if bound.is_none() {
                                    bound = kotlin_variable_binding(decl, name, None, source);
                                }
                            }
                        }
                    }
                }
                "for_statement" => {
                    if let Some(decl) = named(n).into_iter().next() {
                        bound = kotlin_variable_binding(decl, name, None, source);
                    }
                }
                "catch_block" if kotlin_binding_name(n, source).as_deref() == Some(name) => {
                    bound = Some(String::new());
                }
                _ => {}
            }
            if bound.is_some() {
                return bound;
            }
            if matches!(t, "block" | "statements" | "source_file" | "lambda_literal") {
                // The nearest earlier declaration in this block wins.
                for stmt in children(n) {
                    if stmt.start_byte() >= call.start_byte() {
                        break;
                    }
                    if stmt.kind_name() == "property_declaration"
                        && let Some(found) = kotlin_property_binding(stmt, name, source)
                    {
                        bound = Some(found);
                    }
                }
                if bound.is_some() {
                    return bound;
                }
            }
        }
        if t == "class_body" {
            // Members are visible from every method, whatever their order.
            for stmt in children(n) {
                if stmt.kind_name() == "property_declaration"
                    && let Some(bound) = kotlin_property_binding(stmt, name, source)
                {
                    return Some(bound);
                }
            }
        } else if t == "class_declaration" {
            for ctor in children(n) {
                if ctor.kind_name() != "primary_constructor" {
                    continue;
                }
                for params in children(ctor) {
                    if params.kind_name() != "class_parameters" {
                        continue;
                    }
                    for param in children(params) {
                        // Only a `val`/`var` parameter is a property.
                        if param.kind_name() == "class_parameter"
                            && children(param)
                                .iter()
                                .any(|c| matches!(c.kind_name(), "val" | "var"))
                            && kotlin_binding_name(param, source).as_deref() == Some(name)
                        {
                            return Some(kotlin_declared_type(param, None, source));
                        }
                    }
                }
            }
            if this_field {
                return None;
            }
        }
        node = n.parent();
    }
    None
}
/// `_python_import_bound_names`: the local names an import statement binds
/// (`import x` -> `x`, `import x.y` -> `x`, an alias its alias; a wildcard
/// none).
fn python_import_bound_names(node: Node<'_>, source: &[u8]) -> Vec<String> {
    let mut names = vec![];
    let mut past_import = false;
    for item in children(node) {
        if item.kind_name() == "import" {
            past_import = true;
            continue;
        }
        if !past_import {
            continue;
        }
        if item.kind_name() == "aliased_import" {
            if let Some(alias) = item.child_by_field_name("alias") {
                names.push(read_text(alias, source));
            }
        } else if item.kind_name() == "dotted_name" {
            names.push(
                read_text(item, source)
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .to_string(),
            );
        }
    }
    names
}
impl<'a, 't> Engine<'a, 't> {
    /// [`python_local_import_names`] of a function or class, scanned once per
    /// file: every bare call in the body asks (upstream memoises it too,
    /// `_PYTHON_LOCAL_IMPORT_CACHE`).
    fn python_local_imports(&self, scope: Node<'_>) -> Rc<BTreeSet<String>> {
        if let Some(names) = self.python_local_import_memo.borrow().get(&scope.id()) {
            return names.clone();
        }
        let names = Rc::new(python_local_import_names(scope, self.source));
        self.python_local_import_memo
            .borrow_mut()
            .insert(scope.id(), names.clone());
        names
    }
    /// `_python_call_shadowed_by_local_import` (Graphify 0.9.120, #5421;
    /// 0.9.121): whether an enclosing function body, or a directly enclosing
    /// class body, imports `name` itself (not in a nested def, class or
    /// lambda). Reached through anything but a function's body (a default, a
    /// decorator), the call is left unshadowed and the climb stops.
    fn python_call_shadowed_by_local_import(&self, node: Node<'_>, name: &str) -> bool {
        let mut n = node;
        // A closure keeps an outer function's own import visible to a nested
        // `def`, so a miss climbs to the next enclosing function; a class body's
        // own bindings reach only code directly in it (Graphify 0.9.121,
        // 6383d5bd).
        let mut own_scope = true;
        while let Some(parent) = n.parent() {
            if parent.kind_name() == "class_definition" && !own_scope {
                n = parent;
                continue;
            }
            if matches!(
                parent.kind_name(),
                "function_definition" | "class_definition"
            ) {
                if parent.child_by_field_name("body") != Some(n) {
                    return false;
                }
                if self.python_local_imports(parent).contains(name) {
                    return true;
                }
                own_scope = false;
                n = parent;
                continue;
            }
            n = parent;
        }
        false
    }
    /// `_python_ctor_local_import` (Graphify 0.9.129, #5927): the module an
    /// import in a function around `node` takes class `name` from: `Some("")`
    /// when no function imports `name`; `None` when the import binds something
    /// else to it (an alias, a module) or several imports disagree.
    fn python_ctor_local_import(&self, node: Node<'_>, name: &str) -> Option<String> {
        let source = self.source;
        let mut func = node.parent();
        while let Some(f) = func {
            if f.kind_name() == "function_definition" && self.python_local_imports(f).contains(name)
            {
                break;
            }
            func = f.parent();
        }
        let Some(func) = func else {
            return Some(String::new());
        };
        let mut origins: BTreeSet<Option<String>> = BTreeSet::new();
        let mut pending: Vec<Node<'_>> = func.child_by_field_name("body").into_iter().collect();
        while let Some(current) = pending.pop() {
            if matches!(
                current.kind_name(),
                "function_definition" | "class_definition" | "lambda"
            ) {
                continue;
            }
            if matches!(
                current.kind_name(),
                "import_statement" | "import_from_statement"
            ) {
                if python_import_bound_names(current, source)
                    .iter()
                    .any(|b| b == name)
                {
                    let module = current.child_by_field_name("module_name");
                    let aliased = format!("{name} as {name}");
                    let plain = current
                        .children_by_field_name("name", &mut current.walk())
                        .any(|item| {
                            let text = read_text(item, source);
                            text == name || text == aliased
                        });
                    origins.insert(module.filter(|_| plain).map(|m| read_text(m, source)));
                }
                continue;
            }
            pending.extend(named(current));
        }
        if origins.len() == 1 {
            origins.into_iter().next().flatten()
        } else {
            None
        }
    }
}
/// `_python_local_import_names`: the names a Python function body's own
/// import statements bind (nested scopes excluded).
pub(crate) fn python_local_import_names(func: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = func
        .child_by_field_name("body")
        .map(children)
        .unwrap_or_default();
    while let Some(child) = stack.pop() {
        match child.kind_name() {
            "function_definition" | "class_definition" | "lambda" => {}
            "import_statement" | "import_from_statement" => {
                out.extend(python_import_bound_names(child, source));
                stack.extend(children(child));
            }
            _ => stack.extend(children(child)),
        }
    }
    out
}
/// `_swift_operand_tail` (Graphify 0.9.113): the operand a misplaced Swift
/// call suffix applies to, through additive and multiplicative right-hand
/// sides and prefix operators. An implicit member `.make()` is a prefix
/// expression too and names no receiver, so it is left as is.
fn swift_operand_tail(mut node: Option<Node<'_>>) -> Option<Node<'_>> {
    while let Some(n) = node {
        if matches!(
            n.kind_name(),
            "additive_expression" | "multiplicative_expression"
        ) {
            node = n.child_by_field_name("rhs");
        } else if n.kind_name() == "prefix_expression"
            && n.child(0).is_some_and(|c| c.kind_name() != ".")
        {
            node = n.child_by_field_name("target");
        } else {
            break;
        }
    }
    node
}
fn csharp_member_call_parts(f: Node<'_>) -> Option<(Option<Node<'_>>, Option<Node<'_>>)> {
    match f.kind_name() {
        "member_access_expression" => Some((
            f.child_by_field_name("name"),
            f.child_by_field_name("expression"),
        )),
        "conditional_access_expression" => named(f)
            .into_iter()
            .find(|c| c.kind_name() == "member_binding_expression")
            .map(|c| {
                (
                    c.child_by_field_name("name"),
                    f.child_by_field_name("condition"),
                )
            }),
        _ => None,
    }
}
