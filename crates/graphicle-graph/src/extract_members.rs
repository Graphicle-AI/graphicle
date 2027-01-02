// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extract.py
//! Cross-file receiver binding for the application extraction pipeline.
use crate::{
    build::truthy,
    extract::per_file::PerFile,
    extract_merge::{family, label_key, rewire_unique_stub_edges},
    extractors::{
        base::{is_language_builtin, make_id},
        csharp::{CsharpNameResolver, is_cs_file},
        resolution::{is_type_like_definition, s},
    },
    python_compat::string,
    resolver_registry::{Rec, rs},
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
type Index = BTreeMap<String, Vec<String>>;
type Fields = BTreeMap<String, BTreeMap<String, String>>;
/// A field's (type, declaring class) by (class, field).
type FieldLookup<'a> = dyn Fn(&str, &str) -> Option<(String, String)> + 'a;
fn key(s: &str, lang: &str) -> String {
    if lang == "java" {
        java_key(s)
    } else {
        label_key(s, true)
    }
}
/// The member resolver's method key. An ObjC selector strips only the
/// method sigil: case and underscores are significant when a header and an
/// implementation declare similar selectors (Graphify 0.9.131, #6104).
fn method_key(s: &str, lang: &str) -> String {
    if lang == "objc" {
        s.trim_start_matches(['+', '-']).to_string()
    } else {
        key(s, lang)
    }
}
/// Python's `str.strip()`.
fn py_strip(s: &str) -> &str {
    s.trim_matches(crate::dedup_strings::whitespace)
}
/// The Java resolver's key: `label.strip().removeprefix(".").removesuffix("()")`.
fn java_key(s: &str) -> String {
    let s = py_strip(s);
    let s = s.strip_prefix('.').unwrap_or(s);
    s.strip_suffix("()").unwrap_or(s).to_string()
}
fn upper(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}
/// `_names_its_type` (Graphify 0.9.129, #5928): a JS/TS `Type.method()`
/// names the receiver's type in source, so it needs no type table: a corpus
/// with no annotation (plain JS) still resolves it. In `this.Type.method()`
/// `Type` is a field, whatever its case (Graphify 0.9.133, #6124).
fn names_its_type<R: Rec>(raw: &R) -> bool {
    upper(rs(raw, "receiver"))
        && !truthy(at(raw, "ts_this_field"))
        && family(rs(raw, "source_file")) == Some("jsts")
}
pub fn park<R: Rec>(node: Option<&mut Value>, callee: &str, receiver: &str, lang: &str, raw: &R) {
    let Some(n) = node else { return };
    if callee.is_empty() || receiver.is_empty() {
        return;
    }
    if n.get("metadata").is_none() {
        n["metadata"] = json!({});
    }
    let Some(meta) = n["metadata"].as_object_mut() else {
        return;
    };
    let calls = meta.entry("unresolved_calls").or_insert(json!([]));
    let Some(calls) = calls.as_array_mut() else {
        return;
    };
    // The argument count tells overloads of one name apart after the merge
    // (Graphify 0.9.112, #5251); calls without one keep the old key.
    let arity = raw.rec_get("arity").and_then(Value::as_i64);
    if calls.len() >= 64
        || calls.iter().any(|v| {
            s(v, "callee") == callee
                && s(v, "receiver_type") == receiver
                && v.get("arity").and_then(Value::as_i64) == arity
        })
    {
        return;
    }
    let mut v = json!({"callee":callee,"receiver_type":receiver,"lang":lang});
    if let Some(arity) = arity {
        v["arity"] = json!(arity);
    }
    if !rs(raw, "source_location").is_empty() {
        v["line"] = raw
            .rec_get("source_location")
            .cloned()
            .unwrap_or(Value::Null);
    }
    // The call-site file (0.9.94, #4668): the line above is in it, which is not
    // always the caller node's own file (an Objective-C method declared in a
    // `.h` and called from its `.m`).
    if let Some(file) = raw
        .rec_get("source_file")
        .filter(|file| crate::build::truthy(file))
    {
        v["file"] = json!(crate::python_compat::string(file));
    }
    calls.push(v);
}
/// Calls to park on their callers' metadata: (caller, callee, receiver type,
/// raw call), in a resolver's loop order.
type Parked<'a, R> = Vec<(String, String, String, &'a R)>;
/// Apply the parks a resolver collected, in its loop order: nothing a
/// resolver reads changes when a call is parked on its caller's metadata.
/// The caller is the last node with its id, as the reference's
/// `node_by_id` map has it; the index is built once, not searched per park.
fn apply_parks<R: Rec>(nodes: &mut [Value], parked: Parked<'_, R>, lang: &str) {
    if parked.is_empty() {
        return;
    }
    let wanted = parked
        .iter()
        .map(|(caller, ..)| caller.as_str())
        .collect::<FxHashSet<_>>();
    let mut index: FxHashMap<String, usize> = FxHashMap::default();
    for (i, n) in nodes.iter().enumerate() {
        if wanted.contains(s(n, "id")) {
            index.insert(s(n, "id").to_string(), i);
        }
    }
    drop(wanted);
    for (caller, callee, ty, raw) in parked {
        let node = index.get(&caller).map(|&i| &mut nodes[i]);
        park(node, &callee, &ty, lang, raw);
    }
}
/// Emitted (caller, target) pairs; membership only, so hashed. Each distinct
/// id text is numbered once and a pair is two integers, not two string
/// copies: the table starts with every edge (Kubernetes: 1.6 million pairs,
/// about 300 MB as strings). Equal texts get equal numbers, so every answer
/// is the one the strings would give. The id texts are owned (`Box<str>`) by
/// default; a resolver whose ids all borrow from the records, nodes and
/// edges it reads keys them by `&str` instead and copies no text at all.
struct Seen<K = Box<str>> {
    ids: FxHashMap<K, u32>,
    pairs: FxHashSet<(u32, u32)>,
}
/// An id text as a [`Seen`] key: an owned copy, or the borrowed text itself.
trait SeenKey<'a>: std::borrow::Borrow<str> + std::hash::Hash + Eq {
    fn make(text: &'a str) -> Self;
}
impl<'a> SeenKey<'a> for Box<str> {
    fn make(text: &'a str) -> Self {
        text.into()
    }
}
impl<'a> SeenKey<'a> for &'a str {
    fn make(text: &'a str) -> Self {
        text
    }
}
impl<K> Default for Seen<K> {
    fn default() -> Self {
        Self {
            ids: FxHashMap::default(),
            pairs: FxHashSet::default(),
        }
    }
}
impl<K: std::borrow::Borrow<str> + std::hash::Hash + Eq> Seen<K> {
    fn id<'a>(&mut self, text: &'a str) -> u32
    where
        K: SeenKey<'a>,
    {
        if let Some(&id) = self.ids.get(text) {
            return id;
        }
        let id = u32::try_from(self.ids.len()).expect("fewer than 2^32 distinct ids");
        self.ids.insert(K::make(text), id);
        id
    }
    /// Adds the pair; `true` when it was not there before.
    fn insert<'a>(&mut self, source: &'a str, target: &'a str) -> bool
    where
        K: SeenKey<'a>,
    {
        let pair = (self.id(source), self.id(target));
        self.pairs.insert(pair)
    }
    fn contains(&self, source: &str, target: &str) -> bool {
        match (self.ids.get(source), self.ids.get(target)) {
            (Some(&source), Some(&target)) => self.pairs.contains(&(source, target)),
            _ => false,
        }
    }
}
/// Collects a call edge into `added`. The resolvers append `added` to the
/// edge list once their tables are gone, growing it by exactly that many
/// edges: one push at a time would double the whole list for a few calls.
fn emit<R: Rec>(
    added: &mut Vec<Value>,
    seen: &mut Seen,
    raw: &R,
    target: &str,
    relation: &str,
    exact: bool,
) {
    emit_with(added, seen, raw, target, relation, exact);
}
/// [`emit`] over a [`Seen`] keyed by any id text type (borrowed ids copy no
/// text).
fn emit_with<'a, R: Rec, K: SeenKey<'a>>(
    added: &mut Vec<Value>,
    seen: &mut Seen<K>,
    raw: &'a R,
    target: &'a str,
    relation: &str,
    exact: bool,
) {
    let caller = rs(raw, "caller_nid");
    if target.is_empty() || target == caller || !seen.insert(caller, target) {
        return;
    }
    added.push(json!({"source":caller,"target":target,"relation":relation,"context":"call","confidence":if exact{"EXTRACTED"}else{"INFERRED"},"confidence_score":if exact{1.0}else{0.85},"source_file":rs(raw,"source_file"),"source_location":raw.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0}));
}
/// Append the edges a resolver collected (JSON objects from its `json!`
/// literals) to the edge list in its own form, growing it by exactly that
/// many: a record keeps the literal's key order and number texts.
fn append<E: Rec>(edges: &mut Vec<E>, added: Vec<Value>) {
    edges.reserve_exact(added.len());
    edges.extend(added.into_iter().map(|edge| match edge {
        Value::Object(map) => E::from_object(map),
        _ => unreachable!("an edge literal is an object"),
    }));
}
/// `record[key]` (`Null` when absent), on a raw call or edge of either form.
fn at<'a, R: Rec>(record: &'a R, key: &str) -> &'a Value {
    record.rec_get(key).unwrap_or(&NULL)
}
static NULL: Value = Value::Null;
/// Every raw call record of the per-file results (in either form), in file
/// order.
fn raw_calls_of<P: PerFile>(per: &[P]) -> impl Iterator<Item = &P::R> {
    per.iter().flat_map(|r| r.raw_calls().into_iter().flatten())
}
fn pairs<'a, K: SeenKey<'a>, E: Rec>(edges: &'a [E], calls_only: bool) -> Seen<K> {
    let mut seen = Seen::default();
    for e in edges
        .iter()
        .filter(|e| !calls_only || rs(*e, "relation") == "calls")
    {
        seen.insert(rs(e, "source"), rs(e, "target"));
    }
    seen
}
fn inherited_field(fields: &Fields, bases: &Index, owner: &str, field: &str) -> Option<String> {
    inherited_field_at(fields, bases, owner, field).map(|(ty, _)| ty)
}
/// [`inherited_field`] with the class that declares the field, the context
/// its type name is read in (Graphify 0.9.110, #5185).
fn inherited_field_at(
    fields: &Fields,
    bases: &Index,
    owner: &str,
    field: &str,
) -> Option<(String, String)> {
    let mut q = VecDeque::from([owner.to_string()]);
    let mut seen = BTreeSet::new();
    while let Some(c) = q.pop_front() {
        if c.is_empty() || !seen.insert(c.clone()) {
            continue;
        }
        if let Some(t) = fields
            .get(&c)
            .and_then(|t| t.get(field))
            .filter(|t| !t.is_empty())
        {
            return Some((t.clone(), c));
        }
        q.extend(bases.get(&c).into_iter().flatten().cloned());
    }
    None
}
/// A table that names its type's path (Graphify 0.9.110, #5185) binds only
/// to a class of that path and namespace: same-named nested types under
/// different owners stay apart.
fn same_type_path(entry: &Value, candidates: &mut Vec<&Value>) {
    let path = &entry["type_path"];
    if !truthy(path) {
        return;
    }
    let namespace = entry.get("namespace").cloned().unwrap_or_else(|| json!(""));
    candidates.retain(|n| {
        let md = &n["metadata"];
        md.get("type_path") == Some(path)
            && md.get("namespace").cloned().unwrap_or_else(|| json!("")) == namespace
    });
}
/// `_bind_member_field_tables`: each per-file table (keyed by class label
/// and source file, so it survives every id remap) bound to the one class
/// node carrying that label, disambiguated by source file, then basename. An
/// entry that stays ambiguous binds nothing; a name two tables disagree on
/// is dropped.
pub fn bind_field_table_values<P: PerFile>(
    per: &[P],
    nodes: &[Value],
    lang: &str,
) -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut labels: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for n in nodes {
        if !s(n, "source_file").is_empty() && !s(n, "label").is_empty() {
            labels.entry(s(n, "label")).or_default().push(n);
        }
    }
    let mut out: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    for entry in per
        .iter()
        .flat_map(|r| r.at("member_field_tables").as_array().into_iter().flatten())
    {
        if s(entry, "lang") != lang || s(entry, "class_label").is_empty() {
            continue;
        }
        let Some(fields) = entry["fields"].as_object() else {
            continue;
        };
        let mut candidates = labels
            .get(s(entry, "class_label"))
            .cloned()
            .unwrap_or_default();
        same_type_path(entry, &mut candidates);
        if candidates.len() > 1 {
            let exact = candidates
                .iter()
                .filter(|n| s(n, "source_file") == s(entry, "source_file"))
                .copied()
                .collect::<Vec<_>>();
            if exact.len() == 1 {
                candidates = exact
            } else {
                let base = Path::new(s(entry, "source_file")).file_name();
                candidates.retain(|n| Path::new(s(n, "source_file")).file_name() == base);
            }
        }
        if candidates.len() != 1 {
            continue;
        }
        let table = out.entry(s(candidates[0], "id").into()).or_default();
        for (name, ty) in fields {
            if table.get(name).is_some_and(|p| p != ty) {
                table.remove(name);
            } else {
                table.insert(name.clone(), ty.clone());
            }
        }
    }
    out
}
/// [`bind_field_table_values`] for tables of type names.
pub fn bind_field_tables<P: PerFile>(per: &[P], nodes: &[Value], lang: &str) -> Fields {
    let mut labels: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for n in nodes {
        if !s(n, "source_file").is_empty() && !s(n, "label").is_empty() {
            labels.entry(s(n, "label")).or_default().push(n);
        }
    }
    let mut out = Fields::new();
    for entry in per
        .iter()
        .flat_map(|r| r.at("member_field_tables").as_array().into_iter().flatten())
    {
        if s(entry, "lang") != lang || s(entry, "class_label").is_empty() {
            continue;
        }
        let Some(fields) = entry["fields"].as_object() else {
            continue;
        };
        let mut candidates = labels
            .get(s(entry, "class_label"))
            .cloned()
            .unwrap_or_default();
        same_type_path(entry, &mut candidates);
        if candidates.len() > 1 {
            let exact = candidates
                .iter()
                .filter(|n| s(n, "source_file") == s(entry, "source_file"))
                .copied()
                .collect::<Vec<_>>();
            if exact.len() == 1 {
                candidates = exact
            } else {
                let base = Path::new(s(entry, "source_file")).file_name();
                candidates.retain(|n| Path::new(s(n, "source_file")).file_name() == base);
            }
        }
        if candidates.len() != 1 {
            continue;
        }
        let table = out.entry(s(candidates[0], "id").into()).or_default();
        for (name, ty) in fields {
            let Some(ty) = ty.as_str() else { continue };
            if table.get(name).is_some_and(|p| p != ty) {
                table.remove(name);
            } else {
                table.insert(name.clone(), ty.into());
            }
        }
    }
    out
}
pub fn resolve_members<P: PerFile, E: Rec>(
    lang: &str,
    per: &[P],
    nodes: &mut [Value],
    edges: &mut Vec<E>,
) {
    match lang {
        "python" => return python_members(per, nodes, edges),
        "csharp" => return csharp_members(per, nodes, edges),
        "java" => return java_members(per, nodes, edges),
        "php" => return php_members(per, nodes, edges),
        "cpp" => return cpp_members(per, nodes, edges),
        _ => {}
    }
    let Some((added, parked)) = typed_member_edges(lang, per, nodes, edges) else {
        return;
    };
    // Every table borrowed the nodes and edges and is gone: grow by exactly
    // the new edges, then park (nothing above reads a node's metadata list
    // of unresolved calls, so the parks apply now, in the same order).
    append(edges, added);
    apply_parks(nodes, parked, lang);
}
/// The call edges and parks of [`resolve_members`] for Swift, TypeScript,
/// C++ and Objective-C, in raw-call order; `None` when a Swift or TypeScript
/// corpus has no receiver type table at all.
///
/// Every id in its tables borrows from the nodes and edges it reads (only the
/// `key()` texts are built), and each file's receiver table is the per-file
/// JSON object itself: the ordered tables order `&str` exactly as they
/// ordered `String`, and the others are only looked up.
fn typed_member_edges<'p, P: PerFile, E: Rec>(
    lang: &str,
    per: &'p [P],
    nodes: &[Value],
    edges: &[E],
) -> Option<(Vec<Value>, Parked<'p, P::R>)> {
    let table_key = match lang {
        "swift" => "swift_type_table",
        "typescript" => "ts_type_table",
        "cpp" => "cpp_type_table",
        "objc" => "objc_type_table",
        _ => "",
    };
    // A file's receiver -> type table: its string entries (a later table of
    // the same path replaces an earlier one).
    let mut tables: FxHashMap<&str, &serde_json::Map<String, Value>> = FxHashMap::default();
    let mut factories: BTreeMap<&str, &Value> = BTreeMap::new();
    // TS static factory returns, corpus-wide by (class name, method name);
    // the first file's answer wins (Graphify 0.9.129, #5889).
    let mut static_returns: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    for r in per {
        let entry = r.at(table_key);
        if lang == "typescript" {
            for (k, ret) in entry["static_returns"].as_object().into_iter().flatten() {
                let (class, method) = k.split_once('\u{0}').unwrap_or((k.as_str(), ""));
                if let Some(ret) = ret.as_str() {
                    static_returns.entry((class, method)).or_insert(ret);
                }
            }
        }
        if let Some(t) = entry["table"].as_object() {
            let path = s(entry, "path");
            if !path.is_empty() {
                tables.insert(path, t);
                if entry["factory"].is_object() {
                    factories.insert(path, &entry["factory"]);
                }
            }
        }
    }
    // A class node carries its static returns too, so an update that did not
    // re-extract the declaring file still sees them through the unchanged
    // class's context node (Graphify 0.9.133, #6274).
    if lang == "typescript" {
        for n in nodes {
            let classes = n.get("_ts_static_returns").and_then(Value::as_object);
            for (class, methods) in classes.into_iter().flatten() {
                for (method, ret) in methods.as_object().into_iter().flatten() {
                    if let Some(ret) = ret.as_str().filter(|r| !r.is_empty()) {
                        static_returns
                            .entry((class.as_str(), method.as_str()))
                            .or_insert(ret);
                    }
                }
            }
        }
    }
    // TS class fields live on class nodes (`_ts_fields`, `_ts_static_fields`).
    // One id can carry several nodes (`class UsecaseVisitor` and `const
    // usecaseVisitor` fold together), so the fields of every node with that
    // id are gathered; the first type given for a name wins.
    let mut ts_fields: FxHashMap<(String, bool), BTreeMap<String, String>> = FxHashMap::default();
    if lang == "typescript" {
        for n in nodes.iter() {
            for (is_static, attr) in [(false, "_ts_fields"), (true, "_ts_static_fields")] {
                for (name, ty) in n.get(attr).and_then(Value::as_object).into_iter().flatten() {
                    let Some(ty) = ty.as_str() else { continue };
                    ts_fields
                        .entry((s(n, "id").to_string(), is_static))
                        .or_default()
                        .entry(name.clone())
                        .or_insert_with(|| ty.to_string());
                }
            }
        }
    }
    // Swift runs without any receiver table too: a type-qualified call
    // (`Outer.Builder.make()`) needs none (Graphify 0.9.110, #5185).
    // A typed property alias (`const r = port.reader; r.read()`) carries its
    // own type (Graphify 0.9.122, a6f205d2, #5529).
    let legacy_receivers = !tables.is_empty() || !ts_fields.is_empty();
    if lang == "typescript"
        && !legacy_receivers
        && !raw_calls_of(per).any(|raw| {
            truthy(at(raw, "_ts_property_receiver"))
                || !at(raw, "_ts_property_path").is_null()
                || truthy(at(raw, "_ts_super"))
                || truthy(at(raw, "_ts_this"))
                || truthy(at(raw, "_ts_new_receiver"))
                || (at(raw, "is_member_call") == true && names_its_type(raw))
        })
    {
        return None;
    }
    // The nodes as they were on entry, by id (the last of equal ids).
    let snapshot = nodes
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<FxHashMap<_, _>>();
    let contained = edges
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<FxHashSet<_>>();
    let mut defs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut swift_top: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for n in nodes {
        // Only the JS/TS interop family declares a type a TS receiver can
        // hold (SFC script blocks included).
        let declared = if lang == "typescript" {
            family(s(n, "source_file")) == Some("jsts")
        } else if lang == "swift" {
            // Only Swift declares a type a Swift receiver holds (0.9.110).
            s(n, "source_file").to_lowercase().ends_with(".swift")
        } else {
            !s(n, "source_file").is_empty()
        };
        if declared
            && contained.contains(s(n, "id"))
            && is_type_like_definition(n)
            && !(lang == "objc" && s(n, "label").starts_with('<') && s(n, "label").ends_with('>'))
        {
            defs.entry(key(s(n, "label"), lang))
                .or_default()
                .push(s(n, "id"));
            if lang == "swift" {
                let path = n["metadata"]
                    .get("type_path")
                    .and_then(Value::as_str)
                    .unwrap_or(s(n, "label"));
                if !path.contains('.') {
                    swift_top
                        .entry(key(s(n, "label"), lang))
                        .or_default()
                        .push(s(n, "id"));
                }
            }
        }
    }
    drop(contained);
    // Swift lexical scope (Graphify 0.9.110, #5185): each type's and method's
    // enclosing type, and the types nested in each type by folded label.
    let mut swift_parents: FxHashMap<&str, &str> = FxHashMap::default();
    let mut swift_nested: BTreeMap<(&str, String), BTreeSet<&str>> = BTreeMap::new();
    if lang == "swift" {
        let type_ids: FxHashSet<&str> = defs.values().flatten().copied().collect();
        for e in edges {
            let (parent, child) = (at(e, "source"), at(e, "target"));
            let (Some(parent), Some(child)) = (parent.as_str(), child.as_str()) else {
                continue;
            };
            if !type_ids.contains(parent) {
                continue;
            }
            match rs(e, "relation") {
                "contains" if type_ids.contains(child) => {
                    swift_parents.insert(child, parent);
                    let label = snapshot.get(child).map_or("", |n| s(n, "label"));
                    swift_nested
                        .entry((parent, key(label, lang)))
                        .or_default()
                        .insert(child);
                }
                "method" => {
                    swift_parents.insert(child, parent);
                }
                _ => {}
            }
        }
    }
    // `scoped_type_definitions`: a dotted name walks the nested types of its
    // head; a simple one is looked up in the caller's enclosing types,
    // innermost first, then among top-level types.
    fn scoped<'n>(
        name: &str,
        caller: &str,
        parents: &FxHashMap<&'n str, &'n str>,
        nested: &BTreeMap<(&'n str, String), BTreeSet<&'n str>>,
        snapshot: &FxHashMap<&str, &Value>,
        top: &BTreeMap<String, Vec<&'n str>>,
    ) -> Vec<&'n str> {
        if let Some((first, rest)) = name.split_once('.') {
            let mut found = scoped(first, caller, parents, nested, snapshot, top);
            for segment in rest.split('.') {
                if found.len() != 1 {
                    return vec![];
                }
                found = nested
                    .get(&(found[0], key(segment, "swift")))
                    .map(|set| set.iter().copied().collect())
                    .unwrap_or_default();
            }
            return found;
        }
        let mut scope = parents.get(caller).copied();
        let mut seen = BTreeSet::new();
        while let Some(current) = scope {
            if !seen.insert(current) {
                break;
            }
            if let Some(hit) = nested
                .get(&(current, key(name, "swift")))
                .filter(|h| !h.is_empty())
            {
                return hit.iter().copied().collect();
            }
            if key(snapshot.get(current).map_or("", |n| s(n, "label")), "swift")
                == key(name, "swift")
            {
                return vec![current];
            }
            scope = parents.get(current).copied();
        }
        top.get(&key(name, "swift")).cloned().unwrap_or_default()
    }
    let mut methods: BTreeMap<(&str, String), &str> = BTreeMap::new();
    let mut enclosing: BTreeMap<&str, &str> = BTreeMap::new();
    // TS: the class of each method (the last `method` edge names it).
    let mut class_of_method: FxHashMap<&str, &str> = FxHashMap::default();
    if lang == "typescript" {
        for e in edges.iter().filter(|e| rs(*e, "relation") == "method") {
            if at(e, "source").is_string() && at(e, "target").is_string() {
                class_of_method.insert(rs(e, "target"), rs(e, "source"));
            }
        }
    }
    let mut bases: Index = BTreeMap::new();
    let mut file_of: BTreeMap<&str, &str> = BTreeMap::new();
    let mut imports: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    // Named symbol imports only (`imports`), for property aliases.
    let mut symbol_imports: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    // Module imports only (`imports_from`), for `new ns.X()` (Graphify
    // 0.9.132, #6057).
    let mut module_imports: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    // TS (0.9.92, #4475): `updateHash` / `_updateHash` are two nodes of one
    // class, so the exact member name is tried first; the folded key stays the
    // fallback unless several members fold to it.
    let mut method_exact: BTreeMap<(&str, String), &str> = BTreeMap::new();
    let mut method_key_ambiguous: BTreeSet<(&str, String)> = BTreeSet::new();
    // Swift: `bar` / `_bar` / `Bar` are separate members of one type that share
    // the folded key; the exact spelling is tried first. `None`: several
    // members are so named.
    let mut swift_exact: FxHashMap<(&str, String), Option<&str>> = FxHashMap::default();
    for rel in if lang == "cpp" {
        vec!["defines", "method"]
    } else {
        vec!["method"]
    } {
        for e in edges.iter().filter(|e| rs(*e, "relation") == rel) {
            if let Some(n) = snapshot.get(rs(e, "target")) {
                enclosing.entry(rs(e, "target")).or_insert(rs(e, "source"));
                let folded = (rs(e, "source"), method_key(s(n, "label"), lang));
                if lang == "typescript" {
                    if methods
                        .get(&folded)
                        .is_some_and(|old| *old != rs(e, "target"))
                    {
                        method_key_ambiguous.insert(folded.clone());
                    }
                    let label = s(n, "label");
                    let exact = label.strip_suffix("()").unwrap_or(label);
                    let exact = exact.strip_prefix('.').unwrap_or(exact);
                    method_exact.insert((rs(e, "source"), exact.to_string()), rs(e, "target"));
                }
                if lang == "swift" {
                    let label = s(n, "label");
                    let exact = label.strip_suffix("()").unwrap_or(label);
                    swift_exact
                        .entry((rs(e, "source"), exact.trim_start_matches('.').to_string()))
                        .and_modify(|found| {
                            *found = found.filter(|old| *old == rs(e, "target"));
                        })
                        .or_insert(Some(rs(e, "target")));
                }
                methods.insert(folded, rs(e, "target"));
            }
        }
    }
    for e in edges {
        match rs(e, "relation") {
            "inherits" => {
                bases
                    .entry(rs(e, "source").into())
                    .or_default()
                    .push(rs(e, "target").into());
            }
            "contains" => {
                file_of.insert(rs(e, "target"), rs(e, "source"));
            }
            "imports" | "imports_from" => {
                imports
                    .entry(rs(e, "source"))
                    .or_default()
                    .insert(rs(e, "target"));
                if rs(e, "relation") == "imports_from"
                    && at(e, "source").is_string()
                    && at(e, "target").is_string()
                {
                    module_imports
                        .entry(rs(e, "source"))
                        .or_default()
                        .insert(rs(e, "target"));
                }
                if rs(e, "relation") == "imports"
                    && at(e, "source").is_string()
                    && at(e, "target").is_string()
                {
                    symbol_imports
                        .entry(rs(e, "source"))
                        .or_default()
                        .insert(rs(e, "target"));
                }
            }
            _ => {}
        }
    }
    for (&method, &owner) in &enclosing {
        if let Some(&file) = file_of.get(owner) {
            file_of.entry(method).or_insert(file);
        }
    }
    let mut fields = Fields::new();
    if lang == "objc" {
        let mut conflicts = BTreeSet::new();
        for r in per {
            if let Some(ts) = r.at("objc_field_types")["tables"].as_object() {
                for (cls, fs) in ts {
                    for (f, t) in fs.as_object().into_iter().flatten() {
                        let Some(t) = t.as_str() else { continue };
                        if conflicts.contains(&(cls.clone(), f.clone())) {
                            continue;
                        }
                        let map = fields.entry(cls.clone()).or_default();
                        if map.get(f).is_some_and(|old| old != t) {
                            map.remove(f);
                            conflicts.insert((cls.clone(), f.clone()));
                        } else {
                            map.insert(f.clone(), t.into());
                        }
                    }
                }
            }
        }
    }
    // Swift receivers typed by a factory's plain return type, where the
    // file's own table has no type for them (path, receiver) -> type.
    let mut factory_types: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    if lang == "swift" {
        let mut returns: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for e in edges {
            if rs(e, "relation") == "references"
                && rs(e, "context") == "return_type"
                && at(e, "metadata")["swift_plain_return"] == true
            {
                returns
                    .entry(rs(e, "source"))
                    .or_default()
                    .insert(rs(e, "target"));
            }
        }
        for (&path, &pending) in &factories {
            for (receiver, bind) in pending.as_object().into_iter().flatten() {
                let Some(pair) = bind.as_array().filter(|a| a.len() == 2) else {
                    continue;
                };
                let Some(ty) = pair[0].as_str() else { continue };
                let Some(method) = pair[1].as_str() else {
                    continue;
                };
                if is_language_builtin(ty) {
                    continue;
                }
                let Some(ds) = defs.get(&key(ty, lang)).filter(|d| d.len() == 1) else {
                    continue;
                };
                let exact = swift_exact.get(&(ds[0], method.to_string())).copied();
                let folded = || methods.get(&(ds[0], key(method, lang))).copied();
                let Some(ms) = exact.flatten().or_else(folded) else {
                    continue;
                };
                let Some(rs) = returns.get(ms).filter(|d| d.len() == 1) else {
                    continue;
                };
                let Some(n) = snapshot.get(*rs.iter().next().unwrap()) else {
                    continue;
                };
                let label = s(n, "label");
                if label.is_empty()
                    || is_language_builtin(label)
                    || defs.get(&key(label, lang)).is_none_or(|d| d.len() != 1)
                {
                    continue;
                }
                let typed = tables
                    .get(path)
                    .and_then(|t| t.get(receiver))
                    .is_some_and(Value::is_string);
                if !typed {
                    factory_types
                        .entry((path, receiver.as_str()))
                        .or_insert(label);
                }
            }
        }
    }
    // TS factory receivers (Graphify 0.9.129, #5889): `const x =
    // Ident.method()` recorded (factory type, method) per file; both the
    // factory type and the method's static return type must name exactly
    // one class before the binding types `x` where the file's own table
    // has no type for it (mirrors the Swift factory-receiver pass).
    if lang == "typescript" {
        for (&path, &pending) in &factories {
            for (receiver, bind) in pending.as_object().into_iter().flatten() {
                let Some(pair) = bind.as_array().filter(|a| a.len() == 2) else {
                    continue;
                };
                let (Some(ty), Some(method)) = (pair[0].as_str(), pair[1].as_str()) else {
                    continue;
                };
                if defs.get(&key(ty, lang)).is_none_or(|d| d.len() != 1) {
                    continue;
                }
                let Some(ret) = static_returns.get(&(ty, method)).copied() else {
                    continue;
                };
                if ret.is_empty() || defs.get(&key(ret, lang)).is_none_or(|d| d.len() != 1) {
                    continue;
                }
                let typed = tables
                    .get(path)
                    .is_some_and(|t| t.contains_key(receiver.as_str()));
                if !typed {
                    factory_types
                        .entry((path, receiver.as_str()))
                        .or_insert(ret);
                }
            }
        }
    }
    // TS `class B extends A`: a field A declares is B's too. Bases are
    // matched by their node, else by the one class of that label carrying
    // fields.
    let mut field_classes: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    if lang == "typescript" {
        for n in nodes {
            let has = |attr: &str| n.get(attr).is_some_and(truthy);
            if has("_ts_fields") || has("_ts_static_fields") {
                let entry = field_classes.entry(key(s(n, "label"), lang)).or_default();
                if !entry.contains(&s(n, "id")) {
                    entry.push(s(n, "id"));
                }
            }
        }
    }
    let field_type = |class: &str, field: &str, is_static: bool| -> Option<(String, String)> {
        #[allow(clippy::too_many_arguments)]
        fn walk(
            class: &str,
            field: &str,
            is_static: bool,
            depth: usize,
            ts_fields: &FxHashMap<(String, bool), BTreeMap<String, String>>,
            bases: &Index,
            field_classes: &BTreeMap<String, Vec<&str>>,
            snapshot: &FxHashMap<&str, &Value>,
        ) -> Option<(String, String)> {
            if let Some(found) = ts_fields
                .get(&(class.to_string(), is_static))
                .and_then(|f| f.get(field))
                .filter(|t| !t.is_empty())
            {
                return Some((found.clone(), class.to_string()));
            }
            if depth >= 8 {
                return None;
            }
            for base in bases.get(class).into_iter().flatten() {
                let base_nid = if ts_fields.contains_key(&(base.clone(), is_static)) {
                    Some(base.as_str())
                } else {
                    let label = snapshot.get(base.as_str()).map_or("", |n| s(n, "label"));
                    field_classes
                        .get(&key(label, "typescript"))
                        .filter(|same| same.len() == 1)
                        .map(|same| same[0])
                };
                if let Some(base_nid) = base_nid
                    && let Some(hit) = walk(
                        base_nid,
                        field,
                        is_static,
                        depth + 1,
                        ts_fields,
                        bases,
                        field_classes,
                        snapshot,
                    )
                {
                    return Some(hit);
                }
            }
            None
        }
        walk(
            class,
            field,
            is_static,
            0,
            &ts_fields,
            &bases,
            &field_classes,
            &snapshot,
        )
    };
    let table_type = |file: &str, receiver: &str| -> String {
        tables
            .get(file)
            .and_then(|t| t.get(receiver))
            .and_then(Value::as_str)
            .or_else(|| factory_types.get(&(file, receiver)).copied())
            .unwrap_or_default()
            .to_string()
    };
    // (caller, callee, type, raw call) to park, in loop order.
    let mut parked = Vec::new();
    let type_lookup = |name: &str| {
        if name.is_empty() {
            return None;
        }
        defs.get(&key(name, lang))
            .filter(|d| d.len() == 1)
            .map(|d| d[0])
    };
    // TS typed property paths (Graphify 0.9.123, 809666e5, #5585): the
    // outermost file of a node; the one type a `[name, imported]` reference
    // names in a file; the type a `[shape, path]` receiver ends at, with
    // the file its last annotation was declared in.
    let outer_file = |nid: &str| -> Option<&str> {
        let mut file = file_of.get(nid).copied();
        let mut walked = BTreeSet::new();
        while let Some(f) = file
            && let Some(up) = file_of.get(f)
            && walked.insert(f)
        {
            file = Some(*up);
        }
        file.filter(|f| !walked.contains(f))
    };
    let reference = |v: &Value| -> Option<(String, bool)> {
        match v.as_array().map(Vec::as_slice) {
            Some([Value::String(name), Value::Bool(imported)]) => Some((name.clone(), *imported)),
            _ => None,
        }
    };
    let exact_property_type = |r: &(String, bool), file: Option<&str>| -> Option<&str> {
        let file = file?;
        let found = defs
            .get(&key(&r.0, lang))
            .into_iter()
            .flatten()
            .copied()
            .filter(|nid| {
                snapshot
                    .get(*nid)
                    .is_some_and(|n| s(n, "label") == r.0.as_str())
                    && if r.1 {
                        symbol_imports.get(file).is_some_and(|i| i.contains(*nid))
                    } else {
                        file_of.get(*nid).copied() == Some(file)
                    }
            })
            .collect::<BTreeSet<_>>();
        (found.len() == 1).then(|| *found.iter().next().unwrap())
    };
    let property_path_receiver = |path: &Value, caller: &str| {
        let [shape, hops] = path.as_array()?.as_slice() else {
            return None;
        };
        let mut shape = shape.clone();
        let mut file = outer_file(caller);
        for hop in hops.as_array()? {
            let (Some(name), Some(asserted)) = (hop[0].as_str(), hop[1].as_bool()) else {
                return None;
            };
            if !shape.is_object() {
                let owner = exact_property_type(&reference(&shape)?, file)?;
                // Imports in a property annotation belong to its
                // declaration's file.
                file = outer_file(owner);
                shape = snapshot
                    .get(owner)
                    .map(|n| n["_ts_property_shape"].clone())
                    .unwrap_or(Value::Null);
            }
            let binding = shape.as_object().and_then(|o| o.get(name))?;
            let [Value::Bool(optional), inner] = binding.as_array()?.as_slice() else {
                return None;
            };
            if *optional && !asserted {
                return None;
            }
            shape = inner.clone();
        }
        let r = reference(&shape)?;
        exact_property_type(&r, file)?;
        Some((r, file))
    };
    let mut seen: Seen<&str> = pairs(edges, false);
    let mut added = vec![];
    for raw in raw_calls_of(per) {
        if at(raw, "is_member_call") != true {
            continue;
        }
        if matches!(lang, "cpp" | "objc") && rs(raw, "lang") != lang {
            continue;
        }
        if lang == "swift" && !rs(raw, "source_file").to_lowercase().ends_with(".swift") {
            continue;
        }
        let (receiver, callee, caller, file) = (
            rs(raw, "receiver"),
            rs(raw, "callee"),
            rs(raw, "caller_nid"),
            rs(raw, "source_file"),
        );
        let property_path = (lang == "typescript")
            .then(|| at(raw, "_ts_property_path"))
            .filter(|p| !p.is_null());
        // A destructured method carries only its type (Graphify 0.9.124,
        // #5612).
        let property_receiver = lang == "typescript" && truthy(at(raw, "_ts_property_receiver"));
        if (receiver.is_empty() && property_path.is_none() && !property_receiver)
            || callee.is_empty()
            || caller.is_empty()
        {
            continue;
        }
        // `super.m()`: the method on the caller's class's base chain, the
        // nearest level holding exactly one (Graphify 0.9.132, #6055).
        // `this.m()` in a class method: the class itself first, then its
        // bases, a static method only for a static caller (#6056).
        let ts_super = truthy(at(raw, "_ts_super"));
        if lang == "typescript" && (ts_super || truthy(at(raw, "_ts_this"))) {
            if family(file) != Some("jsts") {
                continue;
            }
            let Some(owner) = class_of_method.get(caller).copied() else {
                continue;
            };
            let lookup = |ty: &str| -> (Option<&str>, bool) {
                if let Some(found) = method_exact.get(&(ty, callee.to_string())) {
                    return (Some(*found), true);
                }
                if !method_key_ambiguous.contains(&(ty, key(callee, lang))) {
                    return (methods.get(&(ty, method_key(callee, lang))).copied(), false);
                }
                (None, false)
            };
            let is_static = truthy(at(raw, "ts_static_this"));
            let mut seen_types: BTreeSet<&str> = BTreeSet::new();
            let mut level: Vec<&str> = vec![owner];
            if ts_super {
                seen_types.insert(owner);
                level.clear();
                for b in bases.get(owner).into_iter().flatten() {
                    if !seen_types.contains(b.as_str()) && !level.contains(&b.as_str()) {
                        level.push(b.as_str());
                    }
                }
            }
            let mut found = None;
            while !level.is_empty() {
                seen_types.extend(level.iter().copied());
                let mut hits: BTreeSet<&str> = BTreeSet::new();
                for &base in &level {
                    let (Some(method), exact) = lookup(base) else {
                        continue;
                    };
                    if !ts_super
                        && snapshot
                            .get(method)
                            .is_some_and(|m| m.get("_ts_static_method").is_some_and(truthy))
                            != is_static
                    {
                        continue;
                    }
                    let private = snapshot.get(method).is_some_and(|m| {
                        s(m, "label").trim_start_matches('.').starts_with('#')
                            && !m.get("_ts_public_twin").is_some_and(truthy)
                    });
                    if !exact && private && !callee.starts_with('#') {
                        continue;
                    }
                    hits.insert(method);
                }
                if !hits.is_empty() {
                    if hits.len() == 1 {
                        found = hits.into_iter().next();
                    }
                    break;
                }
                let mut next = vec![];
                for b in &level {
                    for nb in bases.get(*b).into_iter().flatten() {
                        if !seen_types.contains(nb.as_str()) && !next.contains(&nb.as_str()) {
                            next.push(nb.as_str());
                        }
                    }
                }
                level = next;
            }
            if let Some(method) = found {
                emit_with(&mut added, &mut seen, raw, method, "calls", true);
            }
            continue;
        }
        // `[type name, imported]` of a typed property alias (#5529).
        let mut property = (lang == "typescript")
            .then(|| at(raw, "_ts_property_receiver").as_array())
            .flatten()
            .and_then(|p| Some((p.first()?.as_str()?.to_string(), p.get(1)? == true)));
        let mut property_file = None;
        if let Some(path) = property_path {
            let Some((hit, file)) = property_path_receiver(path, caller) else {
                continue;
            };
            property = Some(hit);
            property_file = file;
        }
        if property.is_none() && receiver.is_empty() {
            continue;
        }
        if lang == "typescript" && property.is_none() && !legacy_receivers && !names_its_type(raw) {
            continue;
        }
        let names_type = upper(receiver) && (lang != "typescript" || names_its_type(raw));
        let mut exact = names_type && property.is_none();
        let mut ty = String::new();
        let mut direct = None;
        // TS: the class whose field typed the receiver; the origin gate reads
        // that class's file (`class Child extends Base` need not import what
        // `Base` holds).
        let mut declaring: Option<String> = None;
        let this_field = lang == "typescript" && truthy(at(raw, "ts_this_field"));
        let this_owner = this_field
            .then(|| class_of_method.get(caller).copied())
            .flatten();
        if let Some((name, _)) = &property {
            ty = name.clone();
        } else if let Some(owner) = this_owner {
            // `this.x` in a method of a known class reads that class's fields,
            // then its bases': never the file's table.
            if let Some((found, class)) =
                field_type(owner, receiver, truthy(at(raw, "ts_static_this")))
            {
                ty = found;
                declaring = Some(class);
            }
        } else if lang == "cpp" && receiver == "this" {
            direct = enclosing.get(caller).copied();
            exact = true;
            if direct.is_none() {
                continue;
            }
        } else if lang == "objc" && rs(raw, "receiver_kind") == "self_field" {
            ty = inherited_field(
                &fields,
                &bases,
                enclosing.get(caller).copied().unwrap_or(""),
                receiver,
            )
            .unwrap_or_default();
            exact = false;
        } else if lang == "objc" && matches!(receiver, "self" | "super") {
            direct = enclosing.get(caller).copied();
            exact = true;
            if direct.is_none() {
                continue;
            }
        } else if lang == "objc" && !rs(raw, "objc_local_type").is_empty() {
            // A typed local shadows a class of its name (Graphify 0.9.131,
            // #6104).
            ty = rs(raw, "objc_local_type").into();
            exact = false;
        } else if lang == "cpp" && upper(receiver) {
            // `Foo::bar()` names a type, but a capitalized receiver is often a
            // variable (the parameter `T`, the field `Inner`): without one
            // type of that name, the file's table types it (Graphify
            // 0.9.101, #3215).
            let found = defs
                .get(&key(receiver, lang))
                .map(Vec::as_slice)
                .unwrap_or_default();
            if let [one] = found {
                direct = Some(*one);
            } else {
                let typed = table_type(file, receiver);
                if typed.is_empty() {
                    if found.is_empty() {
                        parked.push((
                            caller.to_string(),
                            callee.to_string(),
                            receiver.to_string(),
                            raw,
                        ));
                    }
                    continue;
                }
                let Some([one]) = defs.get(&key(&typed, lang)).map(Vec::as_slice) else {
                    continue;
                };
                direct = Some(*one);
                exact = false;
                ty = typed;
            }
        } else if lang == "typescript" && truthy(at(raw, "_ts_new_receiver")) {
            // `new X().m()`: the constructed type, unless a parameter, local
            // or external import shadows the constructor or its namespace
            // (Graphify 0.9.132, #6057).
            if truthy(at(raw, "_js_type_receiver_shadowed"))
                || truthy(at(raw, "_ts_new_namespace_shadowed"))
            {
                continue;
            }
            ty = receiver.into();
            exact = false;
        } else if names_type {
            if lang == "typescript" && truthy(at(raw, "_js_type_receiver_shadowed")) {
                // A parameter or local of that name, not the class (#5928).
                continue;
            }
            ty = receiver.into();
        } else if this_field && upper(receiver) {
            // Only a known class can type a capitalized field: a parameter or
            // local named `Host` says nothing about `this.Host` (Graphify
            // 0.9.133, #6124).
            continue;
        } else {
            ty = table_type(file, receiver);
            if ty.is_empty() && lang == "objc" {
                ty = inherited_field(
                    &fields,
                    &bases,
                    enclosing.get(caller).copied().unwrap_or(""),
                    receiver,
                )
                .unwrap_or_default();
            }
        }
        if matches!(lang, "swift" | "typescript") && is_language_builtin(&ty) {
            continue;
        }
        let swift_found = (lang == "swift" && direct.is_none() && !ty.is_empty()).then(|| {
            scoped(
                &ty,
                caller,
                &swift_parents,
                &swift_nested,
                &snapshot,
                &swift_top,
            )
        });
        if direct.is_none() {
            if ty.is_empty() {
                continue;
            }
            if lang == "typescript" {
                if defs.get(&key(&ty, lang)).is_none_or(Vec::is_empty) {
                    // Table-typed only (an uppercase receiver also matches
                    // namespace aliases and npm default imports): park it for
                    // a merged graph (#3152).
                    if property.is_none()
                        && !names_type
                        && !(truthy(at(raw, "_ts_new_receiver")) && upper(&ty))
                        && family(file) == Some("jsts")
                    {
                        parked.push((caller.to_string(), callee.to_string(), ty, raw));
                    }
                    continue;
                }
                // Origin gate (#2553), which also picks among same-named
                // definitions (#4233): the one the caller's file defines,
                // imports by name, or imports the module of. Exactly one
                // visible definition binds; none or several emit nothing.
                let cf = file_of.get(declaring.as_deref().unwrap_or(caller));
                if let Some(r) = &property {
                    // Nested functions are contained by their lexical owner;
                    // imports belong to the outermost file node. The type
                    // binds by exact label, through a named import or in
                    // the file that declares the annotation.
                    let Some(target) =
                        exact_property_type(r, property_file.or_else(|| outer_file(caller)))
                    else {
                        continue;
                    };
                    direct = Some(target);
                }
                let imported = cf.and_then(|f| imports.get(f));
                // `new ns.X()` sees only a type its file declares or a
                // module it imports whole (Graphify 0.9.132, #6057).
                let namespace = truthy(at(raw, "_ts_new_namespace"));
                let module_imported = cf.and_then(|f| module_imports.get(f));
                let visible = defs
                    .get(&key(&ty, lang))
                    .into_iter()
                    .flatten()
                    .filter(|nid| {
                        let tf = file_of.get(**nid);
                        if namespace {
                            return (cf.is_some() && cf == tf)
                                || tf.is_some_and(|f| {
                                    module_imported.is_some_and(|i| i.contains(f))
                                });
                        }
                        (cf.is_some() && cf == tf)
                            || imported.is_some_and(|i| {
                                i.contains(**nid) || tf.is_some_and(|f| i.contains(f))
                            })
                    })
                    .collect::<Vec<_>>();
                if property.is_none() {
                    if visible.len() != 1 {
                        continue;
                    }
                    direct = Some(*visible[0]);
                }
            } else if let Some(found) = &swift_found {
                direct = (found.len() == 1).then(|| found[0]);
            } else {
                direct = type_lookup(&ty);
            }
        }
        let Some(owner) = direct else {
            let absent = match &swift_found {
                Some(found) => found.is_empty(),
                None => defs.get(&key(&ty, lang)).is_none_or(Vec::is_empty),
            };
            // A builtin ObjC type (NSString, ...) is not what another repo
            // declares (#3152).
            if absent
                && (lang == "cpp"
                    || (lang == "swift" && file.to_lowercase().ends_with(".swift"))
                    || (lang == "objc" && !is_language_builtin(&ty)))
            {
                parked.push((caller.to_string(), callee.to_string(), ty, raw));
            } else if lang == "objc"
                && let Some(classes) = defs.get(&key(&ty, lang)).filter(|d| d.len() > 1)
            {
                // `_resolve_member_target` (0.9.94, #4673): same-named classes are
                // a class split across directories or categories that the
                // decl/def fold (dir-local, #1556) left apart. The selector binds
                // when exactly one of them DEFINES it (an implementation in a
                // `.m`/`.mm`, or a folded node naming one); two unrelated
                // classes that both define it stay ambiguous.
                let selector = method_key(callee, lang);
                let definitions = classes
                    .iter()
                    .filter_map(|class| methods.get(&(*class, selector.clone())).copied())
                    .filter(|method| {
                        snapshot.get(*method).is_some_and(|n| {
                            n.get("definition_file").is_some_and(truthy)
                                || matches!(
                                    crate::path_syntax::suffix(
                                        s(n, "source_file").rsplit('/').next().unwrap_or_default()
                                    )
                                    .to_lowercase()
                                    .as_str(),
                                    ".m" | ".mm"
                                )
                        })
                    })
                    .collect::<BTreeSet<_>>();
                if definitions.len() == 1 {
                    let target = *definitions.iter().next().unwrap();
                    emit_with(&mut added, &mut seen, raw, target, "calls", exact);
                }
            }
            continue;
        };
        // A destructured method binds only a required, directly declared
        // method of the type (Graphify 0.9.124, #5612).
        if lang == "typescript"
            && truthy(at(raw, "_ts_destructured_method"))
            && !snapshot.get(owner).is_some_and(|n| {
                n["_ts_required_direct_methods"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|v| v == callee))
            })
        {
            continue;
        }
        let mut target = methods.get(&(owner, method_key(callee, lang))).copied();
        if lang == "swift"
            && let Some(Some(found)) = swift_exact.get(&(owner, callee.to_string()))
        {
            target = Some(*found);
        }
        let mut exact_name = false;
        if lang == "typescript" {
            if let Some(found) = method_exact.get(&(owner, callee.to_string())) {
                target = Some(*found);
                exact_name = true;
            } else if property.is_some()
                || method_key_ambiguous.contains(&(owner, key(callee, lang)))
            {
                // A property alias binds the exact member only.
                target = None;
            }
        }
        // An alias's method signature needs a typed receiver: a receiver
        // naming the type is no instance (Graphify 0.9.121, f3382739).
        if lang == "typescript"
            && upper(receiver)
            && property.is_none()
            && target
                .and_then(|t| snapshot.get(t))
                .is_some_and(|m| m["metadata"]["kind"] == "type_alias_method")
        {
            continue;
        }
        if lang == "typescript"
            && !exact_name
            && let Some(method) = target.and_then(|t| snapshot.get(t))
            && s(method, "label").trim_start_matches('.').starts_with('#')
            && !callee.starts_with('#')
            && !method.get("_ts_public_twin").is_some_and(truthy)
        {
            // `foo` and `#foo` share a node labelled after the first one
            // declared: a public `c.foo()` reaches a `#foo` node only when the
            // class also declares a public `foo` (#4233, #4298).
            continue;
        }
        if lang == "cpp" && target.is_none() && upper(receiver) {
            let label = format!("{receiver}::{callee}()");
            let candidates = nodes
                .iter()
                .filter(|n| !s(n, "source_file").is_empty() && s(n, "label") == label)
                .collect::<Vec<_>>();
            if candidates.len() == 1 {
                target = Some(s(candidates[0], "id"));
            }
        }
        if let Some(target) = target {
            emit_with(&mut added, &mut seen, raw, target, "calls", exact);
        } else if matches!(lang, "swift" | "cpp" | "objc") {
            emit_with(&mut added, &mut seen, raw, owner, "references", exact);
        }
    }
    Some((added, parked))
}
/// `_attach_cpp_out_of_line_methods` (Graphify 0.9.101): a qualified C++
/// definition (`void Foo::bar() {}`) gets a `method` edge from the class it
/// names only when exactly one class of that literal identity, declaring
/// `bar` and contained by a file the definition's file is or includes, owns
/// it. A bare call in such a definition to a member of a candidate owner is
/// kept out of the global bare-name pass (a `this` member call).
pub fn cpp_out_of_line_methods<P: PerFile>(
    per: &mut [P],
    nodes: &[Value],
    edges: &mut Vec<Value>,
    context_nodes: &[Value],
    context_edges: &[Value],
) {
    const SUFFIXES: [&str; 9] = [
        ".cpp", ".cc", ".cxx", ".h", ".hpp", ".hh", ".hxx", ".cu", ".ino",
    ];
    let qualified_definition = |n: &Value| {
        let label = s(n, "label");
        label.ends_with("()")
            && label.contains("::")
            && SUFFIXES.contains(
                &crate::path_syntax::suffix(s(n, "source_file"))
                    .to_lowercase()
                    .as_str(),
            )
            && s(n, "_cpp_qualified").contains("::")
    };
    if !nodes.iter().any(qualified_definition) {
        return;
    }
    let mut by_id: FxHashMap<&str, &Value> = FxHashMap::default();
    for n in context_nodes.iter().chain(nodes) {
        by_id.insert(s(n, "id"), n);
    }
    let mut file_ids: FxHashMap<&str, &str> = FxHashMap::default();
    for n in context_nodes.iter().chain(nodes) {
        let sf = s(n, "source_file");
        if !sf.is_empty()
            && by_id.get(s(n, "id")).is_some_and(|m| std::ptr::eq(*m, n))
            && s(n, "label")
                == Path::new(sf)
                    .file_name()
                    .map_or("", |f| f.to_str().unwrap_or(""))
        {
            file_ids.insert(sf, s(n, "id"));
        }
    }
    let mut imports: FxHashMap<&str, FxHashSet<&str>> = FxHashMap::default();
    let mut class_files: FxHashMap<&str, &str> = FxHashMap::default();
    let mut members: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut owner_order: Vec<&str> = vec![];
    let mut owned: FxHashSet<&str> = FxHashSet::default();
    let all_edges = edges.iter().chain(context_edges).collect::<Vec<_>>();
    for e in &all_edges {
        let (source, target) = (s(e, "source"), s(e, "target"));
        if source.is_empty() || target.is_empty() {
            continue;
        }
        match s(e, "relation") {
            "imports" => {
                imports.entry(source).or_default().insert(target);
            }
            "contains"
                if by_id
                    .get(target)
                    .is_some_and(|n| truthy(&n["_callable_class"])) =>
            {
                class_files.insert(target, source);
            }
            "method" | "defines" => {
                let label = by_id.get(target).map_or("", |n| s(n, "label"));
                if label.len() >= 3 && label.starts_with('.') && label.ends_with("()") {
                    if !members.contains_key(source) {
                        owner_order.push(source);
                    }
                    members
                        .entry(source)
                        .or_default()
                        .insert(label[1..label.len() - 2].to_string());
                    owned.insert(target);
                }
            }
            _ => {}
        }
    }
    let mut by_name: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    for owner in &owner_order {
        let identity = by_id.get(owner).map_or("", |n| s(n, "_cpp_qualified"));
        if !identity.is_empty() {
            by_name.entry(identity).or_default().push(owner);
        }
    }
    let mut visible_members: FxHashMap<String, BTreeSet<String>> = FxHashMap::default();
    let mut added = vec![];
    for n in nodes {
        if owned.contains(s(n, "id")) || !qualified_definition(n) {
            continue;
        }
        let Some((scope, method)) = s(n, "_cpp_qualified").rsplit_once("::") else {
            continue;
        };
        let sf = s(n, "source_file");
        let Some(&own_file) = file_ids.get(sf) else {
            continue;
        };
        let visible = |file: &str| {
            file == own_file || imports.get(own_file).is_some_and(|i| i.contains(file))
        };
        let candidates = by_name
            .get(scope)
            .into_iter()
            .flatten()
            .copied()
            .filter(|owner| {
                members[owner].contains(method)
                    && class_files.get(owner).is_some_and(|f| visible(f))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            continue;
        }
        visible_members.insert(
            s(n, "id").to_string(),
            candidates
                .iter()
                .flat_map(|c| members[c].iter().cloned())
                .collect(),
        );
        if let [owner] = candidates.as_slice() {
            added.push(json!({"source":owner,"target":s(n, "id"),"relation":"method","confidence":"EXTRACTED","source_file":sf,"source_location":n.get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0}));
        }
    }
    drop(all_edges);
    edges.extend(added);
    if visible_members.is_empty() {
        return;
    }
    for r in per.iter_mut() {
        for call in r.raw_calls_mut().into_iter().flatten() {
            let caller = rs(call, "caller_nid");
            let visible = visible_members
                .get(caller)
                .is_some_and(|m| m.contains(rs(call, "callee")));
            if rs(call, "lang") == "cpp" && !truthy(at(call, "is_member_call")) && visible {
                call.rec_set("is_member_call", Value::Bool(true));
                call.rec_set("receiver", json!("this"));
            }
        }
    }
}
/// `_resolve_csharp_member_calls` (#1609, #1620): a member call bound to its
/// receiver's declared type with the namespace/using/alias scoping of the C#
/// type-reference pass, the method looked up through the `inherits` chain
/// (an out-of-corpus base poisons the lookup). Receivers: `this`/`base`
/// (constructor bodies count as the type, #4246), an explicitly named type
/// whose same-named field or property shadows it (#3797), a field chain
/// `x.F.M()` (#4246), a `var` typed from the called method's declared return
/// type (#4266), or the extractor's method-scoped type table.
/// `is_csharp_constructor_node` (Graphify 0.9.104, #5054): a C# constructor
/// (instance, static or primary). It carries its type's name but is reached
/// only through `new` or a `: base(...)` / `: this(...)` initializer, never
/// by that name, so the name-keyed call indexes leave it out.
pub fn is_csharp_constructor_node(node: &Value) -> bool {
    node["metadata"]["kind"] == "constructor"
        && crate::rcfile::effective_suffix(crate::python_compat::string(&node["source_file"]))
            == ".cs"
}
/// `is_csharp_explicit_interface_node` (Graphify 0.9.109, #5193): a C#
/// explicit interface implementation (`int IA.Get()`), reachable only
/// through the interface, so the name-keyed call indexes leave it out.
pub fn is_csharp_explicit_interface_node(node: &Value) -> bool {
    crate::build::truthy(&node["metadata"]["explicit_interface"])
        && crate::rcfile::effective_suffix(crate::python_compat::string(&node["source_file"]))
            == ".cs"
}
pub fn csharp_members<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &mut Vec<E>) {
    // Case and `_` are part of a C# name: `Put` and `_Put` are two methods,
    // so `this.Put()` must not bind to `_Put` (#4415). Only the label
    // decoration (`.Put()`) goes: `re.sub(r"\W+", "", label)`.
    let ckey = |label: &str| {
        label
            .chars()
            .filter(|c| crate::export::python_word(*c))
            .collect::<String>()
    };
    let nodes_ro: &[Value] = nodes;
    let edges_ro: &[E] = edges;
    let contained = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<FxHashSet<_>>();
    let mut type_defs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut node_by_id: FxHashMap<&str, &Value> = FxHashMap::default();
    for n in nodes_ro {
        node_by_id.insert(s(n, "id"), n);
        if !s(n, "source_file").is_empty()
            && contained.contains(s(n, "id"))
            && is_type_like_definition(n)
        {
            type_defs
                .entry(ckey(s(n, "label")))
                .or_default()
                .push(s(n, "id").into());
        }
    }
    let resolver = CsharpNameResolver::new_of(nodes_ro, edges_ro);
    let mut method_index: BTreeMap<(String, String), String> = BTreeMap::new();
    // Overloads share a key (0.9.95, #4584): the first declared one stands
    // for the name, and the call's argument count picks among them below.
    let mut method_peers: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut enclosing: BTreeMap<String, String> = BTreeMap::new();
    for e in edges_ro.iter() {
        if rs(e, "relation") == "defines" && rs(e, "context") == "field" {
            // A property or indexer whose accessors make calls is a caller
            // in its type, like a method; never a method_index target
            // (Graphify 0.9.104, #5056).
            if is_cs_file(at(e, "source_file"))
                && let (Some(owner), Some(member)) =
                    (at(e, "source").as_str(), at(e, "target").as_str())
            {
                enclosing
                    .entry(member.into())
                    .or_insert_with(|| owner.into());
            }
            continue;
        }
        if rs(e, "relation") != "method" {
            continue;
        }
        let Some(method) = node_by_id.get(rs(e, "target")) else {
            continue;
        };
        enclosing
            .entry(rs(e, "target").into())
            .or_insert_with(|| rs(e, "source").into());
        if is_csharp_constructor_node(method) || is_csharp_explicit_interface_node(method) {
            // Owns its calls (`enclosing`), but is never `x.Name()`; an
            // explicit implementation is reached only through its interface.
            continue;
        }
        if method["metadata"]["kind"] == "operator" {
            // `operator +` is never written as a call name.
            continue;
        }
        let method_key = (rs(e, "source").to_string(), ckey(s(method, "label")));
        method_index
            .entry(method_key.clone())
            .or_insert_with(|| rs(e, "target").into());
        method_peers
            .entry(method_key)
            .or_default()
            .push(rs(e, "target").into());
    }
    let mut bases_of: Index = BTreeMap::new();
    let mut unresolved: BTreeSet<String> = BTreeSet::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "inherits") {
        if !is_cs_file(at(e, "source_file"))
            || !at(e, "source").is_string()
            || !at(e, "target").is_string()
        {
            continue;
        }
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        if node_by_id
            .get(tgt)
            .is_none_or(|n| !n.get("source_file").is_some_and(truthy))
        {
            unresolved.insert(src.into());
        } else {
            let bucket = bases_of.entry(src.into()).or_default();
            if !bucket.iter().any(|b| b == tgt) {
                bucket.push(tgt.into());
            }
        }
    }
    let method_on_type_or_bases = |type_nid: &str, callee_key: &str| -> Option<String> {
        let mut hits = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut frontier = vec![type_nid.to_string()];
        while let Some(nid) = frontier.pop() {
            if !seen.insert(nid.clone()) {
                continue;
            }
            if let Some(method) = method_index
                .get(&(nid.clone(), callee_key.to_string()))
                .filter(|m| !m.is_empty())
            {
                hits.insert(method.clone());
                continue;
            }
            if unresolved.contains(&nid) {
                return None;
            }
            frontier.extend(bases_of.get(&nid).into_iter().flatten().cloned());
        }
        (hits.len() == 1).then(|| hits.into_iter().next().unwrap())
    };
    let resolve_type = |name: &str, caller: Option<&Value>, file: &str| -> Option<String> {
        if name.is_empty() {
            return None;
        }
        if let Some(caller) = caller {
            let (hit, decisive) = resolver.resolve_type_name(name, caller, file);
            if hit.is_some() {
                return hit;
            }
            if decisive {
                return None;
            }
        }
        type_defs
            .get(&ckey(name))
            .filter(|d| d.len() == 1)
            .map(|d| d[0].clone())
    };
    // A well-known BCL name is not a cross-repo candidate: `string`/`int`
    // receivers are typed for the extension pass (Graphify 0.9.105, #4828).
    let absent = |name: &str| {
        !name.is_empty()
            && type_defs.get(&ckey(name)).is_none_or(Vec::is_empty)
            && !CSHARP_WELL_KNOWN_TYPES.contains(&name.to_lowercase().as_str())
    };
    let class_fields = bind_field_tables(per, nodes_ro, "csharp");
    let type_nids = type_defs
        .values()
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    let own_type = |caller: &str| {
        enclosing
            .get(caller)
            .cloned()
            .or_else(|| type_nids.contains(caller).then(|| caller.to_string()))
    };
    let field_type_nid = |type_nid: &str, field: &str| -> Option<String> {
        let mut hits = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut frontier = vec![type_nid.to_string()];
        while let Some(nid) = frontier.pop() {
            if !seen.insert(nid.clone()) {
                continue;
            }
            let fields = class_fields.get(&nid);
            if let Some(ty) = fields.and_then(|f| f.get(field)) {
                if fields.is_some_and(|f| f.contains_key(&format!("{field}[]"))) {
                    return None;
                }
                hits.insert((nid.clone(), ty.clone()));
                continue;
            }
            if unresolved.contains(&nid) {
                return None;
            }
            frontier.extend(bases_of.get(&nid).into_iter().flatten().cloned());
        }
        if hits.len() != 1 {
            return None;
        }
        let (owner, ty) = hits.into_iter().next().unwrap();
        let owner = node_by_id.get(owner.as_str()).copied();
        resolve_type(&ty, owner, owner.map_or("", |o| s(o, "source_file")))
    };
    // A nested type's enclosing type: its static members are in scope too
    // (Graphify 0.9.121, #5473).
    let outer_type_of = resolver
        .nested_types_by_holder
        .iter()
        .flat_map(|(holder, nested)| nested.values().map(move |n| (n.clone(), holder.clone())))
        .collect::<BTreeMap<_, _>>();
    // Whether a field or property named `head` is in scope at the caller:
    // its own type, a base, an enclosing type or a `using static` type
    // declaring it makes `head.X` a member access on a value.
    let head_is_visible_value = |head: &str, caller: &str, caller_node: &Value, file: &str| {
        let mut frontier = own_type(caller).into_iter().collect::<Vec<_>>();
        frontier.extend(resolver.static_using_holders(caller_node, file));
        let mut seen = BTreeSet::new();
        while let Some(nid) = frontier.pop() {
            if !seen.insert(nid.clone()) {
                continue;
            }
            if class_fields.get(&nid).is_some_and(|f| f.contains_key(head)) {
                return true;
            }
            frontier.extend(bases_of.get(&nid).into_iter().flatten().cloned());
            if let Some(outer) = outer_type_of.get(&nid) {
                frontier.push(outer.clone());
            }
        }
        false
    };
    // The type of a dotted receiver: `(type id, named in source)`. The path
    // is a qualified type path, optionally followed by one static member
    // whose declared type is the receiver's; `member_only` rules out the
    // whole path naming a type (a `var` initializer is a value). If both
    // readings resolve, nothing is guessed.
    let receiver_path_type = |path: &[String],
                              caller: &str,
                              caller_node: Option<&Value>,
                              file: &str,
                              member_only: bool|
     -> (Option<String>, bool) {
        let Some(caller_node) = caller_node else {
            return (None, false);
        };
        if path.is_empty() || head_is_visible_value(&path[0], caller, caller_node, file) {
            return (None, false);
        }
        let whole = if member_only {
            None
        } else {
            resolver.resolve_receiver_type_path(path, caller_node, file)
        };
        let via_member = if path.len() >= 3 {
            resolver
                .resolve_receiver_type_path(&path[..path.len() - 1], caller_node, file)
                .and_then(|owner| field_type_nid(&owner, &path[path.len() - 1]))
        } else {
            None
        };
        match (whole, via_member) {
            (Some(_), Some(_)) => (None, false),
            (Some(whole), None) => (Some(whole), true),
            (None, via_member) => (via_member, false),
        }
    };
    let method_returns = bind_field_table_values(per, nodes_ro, "csharp_returns");
    // The type a `var` gets from `R.M<A>()`: M's declared return type, or the
    // call site's type argument when M returns its own type parameter.
    let call_return_type =
        |call: &Value, caller: &str, caller_node: Option<&Value>, file: &str| -> Option<String> {
            let [recv, method, targs] = call.as_array()?.as_slice() else {
                return None;
            };
            let recv = recv.as_str().unwrap_or("");
            let method = method.as_str()?;
            let targs = targs.as_array().map(Vec::as_slice).unwrap_or_default();
            let owner = if recv == "this" || recv.is_empty() {
                own_type(caller)
            } else {
                resolve_type(recv, caller_node, file)
            }?;
            let method_nid = method_on_type_or_bases(&owner, &ckey(method))?;
            let decl_type = enclosing.get(&method_nid)?;
            let mut decls = method_returns
                .get(decl_type)
                .and_then(|returns| returns.get(method))?
                .as_array()?
                .iter()
                .collect::<Vec<_>>();
            if !targs.is_empty() {
                decls.retain(|d| d[1].as_u64() == Some(targs.len() as u64));
            }
            let [decl] = decls.as_slice() else {
                return None;
            };
            let ret = &decl[0];
            if let Some(index) = ret.as_str().and_then(|r| r.strip_prefix('#')) {
                let index = index.parse::<usize>().ok()?;
                let ret = targs.get(index)?.as_str()?;
                return resolve_type(ret, caller_node, file);
            }
            let decl_node = node_by_id.get(decl_type.as_str()).copied();
            resolve_type(
                ret.as_str()?,
                decl_node,
                decl_node.map_or("", |n| s(n, "source_file")),
            )
        };
    let mut parked = Vec::new();
    let mut added = vec![];
    let mut seen: Seen = pairs(edges_ro, false);
    for rc in raw_calls_of(per) {
        if rs(rc, "lang") != "csharp" || !rc.rec_get("is_member_call").is_some_and(truthy) {
            continue;
        }
        let (receiver, callee, caller) =
            (rs(rc, "receiver"), rs(rc, "callee"), rs(rc, "caller_nid"));
        let chain = at(rc, "receiver_chain")
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let strings_of = |v: &Value| {
            v.as_array()
                .map(|a| a.iter().map(string).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let receiver_path = strings_of(at(rc, "receiver_path"));
        if (receiver.is_empty() && chain.is_empty() && receiver_path.is_empty())
            || callee.is_empty()
            || caller.is_empty()
        {
            continue;
        }
        let file = rs(rc, "source_file");
        let caller_node = node_by_id.get(caller).copied();
        let receiver_type = rs(rc, "receiver_type");
        let var_path = strings_of(at(rc, "receiver_var_path"));
        let (type_nid, qualified) = if receiver.is_empty() {
            // `x.F.M()` -> [type of x, "F"]; `xs[i].M()` -> [element type].
            let mut type_nid = None;
            if let Some(head) = chain.first() {
                type_nid = resolve_type(head.as_str().unwrap_or(""), caller_node, file);
                for field in &chain[1..] {
                    let Some(current) = type_nid else { break };
                    type_nid = field_type_nid(&current, field.as_str().unwrap_or(""));
                }
            }
            let mut qualified = false;
            if type_nid.is_none() && !receiver_path.is_empty() {
                // `Acme.Audio.Mixer.Reset()` / `...Mixer.Instance.Play()`: a
                // qualified type path, then at most one static member
                // (Graphify 0.9.121, #5473).
                (type_nid, qualified) =
                    receiver_path_type(&receiver_path, caller, caller_node, file, false);
            }
            let Some(type_nid) = type_nid else { continue };
            (type_nid, qualified)
        } else if receiver == "this" {
            let Some(type_nid) = own_type(caller) else {
                continue;
            };
            (type_nid, true)
        } else if receiver == "base" {
            let Some(own) = own_type(caller).filter(|t| !unresolved.contains(t)) else {
                continue;
            };
            let Some(base) = bases_of.get(&own).filter(|b| b.len() == 1) else {
                continue;
            };
            (base[0].clone(), true)
        } else if let Some(var_chain) = at(rc, "receiver_var_chain")
            .as_array()
            .filter(|c| !c.is_empty())
        {
            // `var a = T.P; a.M()` (Graphify 0.9.115, #5376): `a` has the
            // declared type of P.
            let mut type_nid = resolve_type(var_chain[0].as_str().unwrap_or(""), caller_node, file);
            for field in &var_chain[1..] {
                let Some(current) = type_nid else { break };
                type_nid = field_type_nid(&current, field.as_str().unwrap_or(""));
            }
            let Some(type_nid) = type_nid else { continue };
            (type_nid, false)
        } else if !var_path.is_empty() {
            // `var a = Acme.Audio.Mixer.Instance; a.M()`: `a` has the declared
            // type of the static member ending the path (Graphify 0.9.121).
            let Some(type_nid) = receiver_path_type(&var_path, caller, caller_node, file, true).0
            else {
                continue;
            };
            (type_nid, false)
        } else if upper(receiver) {
            // `Type.M()` names the type, but a same-named field, property or
            // local in scope shadows it: its declared type wins (#3797).
            let type_nid = resolve_type(receiver_type, caller_node, file)
                .or_else(|| resolve_type(receiver, caller_node, file));
            let Some(type_nid) = type_nid else {
                let name = if receiver_type.is_empty() {
                    receiver
                } else {
                    receiver_type
                };
                if absent(name) {
                    parked.push((caller.to_string(), callee.to_string(), name.to_string(), rc));
                }
                continue;
            };
            (type_nid, true)
        } else if rc.rec_get("receiver_call").is_some_and(truthy) && receiver_type.is_empty() {
            let Some(type_nid) =
                call_return_type(at(rc, "receiver_call"), caller, caller_node, file)
            else {
                continue;
            };
            (type_nid, false)
        } else if receiver_type.is_empty() {
            // `_Pair.Make()` / `pair.Create()`: nothing named so is in scope,
            // so the receiver names a type whatever its case; bound only to
            // exactly one declared type, never parked. A field inherited from
            // a base comes first (Graphify 0.9.108, #5174).
            if !rc.rec_get("receiver_undeclared").is_some_and(truthy) {
                continue;
            }
            if let Some(type_nid) = own_type(caller).and_then(|t| field_type_nid(&t, receiver)) {
                (type_nid, false)
            } else {
                let Some(type_nid) = resolve_type(receiver, caller_node, file) else {
                    continue;
                };
                (type_nid, true)
            }
        } else {
            let Some(type_nid) = resolve_type(receiver_type, caller_node, file) else {
                if absent(receiver_type) {
                    parked.push((
                        caller.to_string(),
                        callee.to_string(),
                        receiver_type.to_string(),
                        rc,
                    ));
                }
                continue;
            };
            (type_nid, false)
        };
        let Some(mut method) = method_on_type_or_bases(&type_nid, &ckey(callee)) else {
            continue;
        };
        if let Some(peers) = enclosing
            .get(&method)
            .and_then(|owner| method_peers.get(&(owner.clone(), ckey(callee))))
            .filter(|peers| peers.len() > 1)
        {
            let null = Value::Null;
            let picked = crate::extractors::engine_types::csharp_pick_overload(
                peers.iter().map(|id| {
                    (
                        id.as_str(),
                        node_by_id
                            .get(id.as_str())
                            .map_or(&null, |n| &n["metadata"]),
                    )
                }),
                rc.rec_get("arity").and_then(Value::as_i64),
            );
            if let Some(picked) = picked {
                method = picked.to_string();
            }
        }
        if method == caller || !seen.insert(caller, &method) {
            continue;
        }
        added.push(json!({"source":caller,"target":method,"relation":"calls","context":"call","confidence":if qualified{"EXTRACTED"}else{"INFERRED"},"confidence_score":if qualified{1.0}else{0.85},"source_file":file,"source_location":rc.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0}));
    }
    drop(node_by_id);
    drop(resolver);
    drop(seen);
    drop(contained);
    append(edges, added);
    apply_parks(nodes, parked, "csharp");
}
/// C# predefined type names a corpus never declares: a receiver of one is
/// still an extension target (`this string`) but never a cross-repo
/// candidate (Graphify 0.9.105, #4828).
const CSHARP_WELL_KNOWN_TYPES: [&str; 19] = [
    "bool", "byte", "char", "decimal", "double", "dynamic", "float", "int", "long", "nint",
    "nuint", "object", "sbyte", "short", "string", "uint", "ulong", "ushort", "void",
];
/// Member names a BCL type owns: never bound through an out-of-corpus
/// receiver, whose instance members cannot be enumerated (#4828).
const CSHARP_BCL_MEMBER_NAMES: [&str; 41] = [
    "Add",
    "Any",
    "Cast",
    "Clear",
    "Compare",
    "CompareTo",
    "Concat",
    "Contains",
    "CopyTo",
    "Count",
    "Dispose",
    "Equals",
    "First",
    "ForEach",
    "Format",
    "GetEnumerator",
    "GetHashCode",
    "GetType",
    "GetValue",
    "IndexOf",
    "Insert",
    "Join",
    "Keys",
    "Last",
    "Length",
    "Parse",
    "Remove",
    "Replace",
    "Select",
    "Split",
    "Substring",
    "ToArray",
    "ToDictionary",
    "ToLower",
    "ToList",
    "ToString",
    "ToUpper",
    "Trim",
    "TryParse",
    "Values",
    "Where",
];
/// A C# keyword type and its System type are one type (Graphify 0.9.108,
/// #5174).
const CSHARP_KEYWORD_TYPE_ALIASES: [(&str, &str); 17] = [
    ("bool", "Boolean"),
    ("byte", "Byte"),
    ("sbyte", "SByte"),
    ("char", "Char"),
    ("decimal", "Decimal"),
    ("double", "Double"),
    ("float", "Single"),
    ("int", "Int32"),
    ("uint", "UInt32"),
    ("nint", "IntPtr"),
    ("nuint", "UIntPtr"),
    ("long", "Int64"),
    ("ulong", "UInt64"),
    ("short", "Int16"),
    ("ushort", "UInt16"),
    ("object", "Object"),
    ("string", "String"),
];
fn csharp_is_keyword_type(name: &str) -> bool {
    CSHARP_KEYWORD_TYPE_ALIASES.iter().any(|(k, _)| *k == name)
}
/// `_csharp_keyword_type`: the keyword spelling of a built-in type name
/// (`System.Boolean`, `Boolean` -> `bool`), else the name unchanged.
fn csharp_keyword_type(name: &str) -> String {
    let name = name.strip_prefix("global::").unwrap_or(name);
    let bare = name.strip_prefix("System.").unwrap_or(name);
    if let Some((k, _)) = CSHARP_KEYWORD_TYPE_ALIASES.iter().find(|(_, v)| *v == bare) {
        return k.to_string();
    }
    if csharp_is_keyword_type(bare) {
        bare.to_string()
    } else {
        name.to_string()
    }
}
/// A keyword value type owns no `Value` member: `x.Value` on one is
/// `Nullable<T>.Value`, typed T.
fn csharp_is_keyword_value_type(name: &str) -> bool {
    csharp_is_keyword_type(name) && !matches!(name, "object" | "string")
}
/// An extension method declaration, by the facts its node carries.
struct CsharpExtension {
    method: String,
    extended: String,
    is_type_param: bool,
    arity: i64,
    low: i64,
    variadic: bool,
    namespace: String,
}
/// `_resolve_csharp_extension_calls` (Graphify 0.9.105, #4828): a C#
/// extension-method call (`recv.Ext()`) bound to its declaration, a
/// `this`-parameter method on a static class. Runs after the nominal member
/// pass, so an instance member has already won; anything unprovable binds
/// nothing:
///
/// * the receiver's declared type must be in the corpus with its base chain
///   fully resolved, and declare no instance member of that name;
/// * the declaring class's namespace must be visible at the call site, the
///   innermost level that has a candidate wins;
/// * the extended type is the receiver's type (a keyword type and its System
///   type are one, #5174) or a resolved base; an open generic (`this T`) or
///   `this object` applies only when no exact or base match exists;
/// * the declaration must accept the call's argument count;
/// * a receiver whose type the corpus never declares (`string`, a third-party
///   type) or an untyped chained receiver binds only a name no BCL type owns
///   and no regular corpus method spells, at INFERRED 0.75.
pub fn csharp_extension_calls<P: PerFile, E: Rec>(per: &[P], nodes: &[Value], edges: &mut Vec<E>) {
    let ckey = |label: &str| {
        label
            .chars()
            .filter(|c| crate::export::python_word(*c))
            .collect::<String>()
    };
    let edges_ro: &[E] = edges;
    let node_by_id: FxHashMap<&str, &Value> = nodes.iter().map(|n| (s(n, "id"), n)).collect();
    let contained = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<FxHashSet<_>>();
    let mut type_defs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for nid in contained.iter().copied().collect::<BTreeSet<_>>() {
        if let Some(n) = node_by_id.get(nid)
            && is_cs_file(&n["source_file"])
            && is_type_like_definition(n)
        {
            type_defs.entry(ckey(s(n, "label"))).or_default().push(nid);
        }
    }
    let resolver = CsharpNameResolver::new_of(nodes, edges_ro);
    let mut ext_by_name: BTreeMap<String, Vec<CsharpExtension>> = BTreeMap::new();
    let mut method_owner: FxHashMap<&str, &str> = FxHashMap::default();
    let mut method_index: BTreeMap<(&str, String), Vec<&str>> = BTreeMap::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "method") {
        let (owner, method) = (rs(e, "source"), rs(e, "target"));
        let Some(mnode) = node_by_id.get(method) else {
            continue;
        };
        if !is_cs_file(&mnode["source_file"]) {
            continue;
        }
        method_owner.entry(method).or_insert(owner);
        method_index
            .entry((owner, ckey(s(mnode, "label"))))
            .or_default()
            .push(method);
        let meta = &mnode["metadata"];
        let Some(arity) = meta["arity"].as_i64().filter(|_| meta["arity"].is_i64()) else {
            continue;
        };
        if !truthy(&meta["extension"]) {
            continue;
        }
        ext_by_name
            .entry(ckey(s(mnode, "label")))
            .or_default()
            .push(CsharpExtension {
                method: method.to_string(),
                extended: meta["extended_type"].as_str().unwrap_or("").to_string(),
                is_type_param: truthy(&meta["extended_is_type_param"]),
                arity,
                low: meta["min_arity"].as_i64().unwrap_or(arity),
                variadic: truthy(&meta["variadic"]),
                namespace: meta["namespace"].as_str().unwrap_or("").to_string(),
            });
    }
    if ext_by_name.is_empty() {
        return;
    }
    let ext_ids = ext_by_name
        .values()
        .flatten()
        .map(|d| d.method.as_str())
        .collect::<BTreeSet<_>>();
    let regular_names = method_index
        .iter()
        .filter(|(_, mids)| mids.iter().any(|m| !ext_ids.contains(m)))
        .map(|((_, key), _)| key.clone())
        .collect::<BTreeSet<_>>();
    // Supertypes; a target without a source file is a type the corpus never
    // declares, and a chain through it is unresolved.
    let mut supers: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in edges_ro.iter() {
        if !matches!(rs(e, "relation"), "inherits" | "implements")
            || !is_cs_file(at(e, "source_file"))
            || !at(e, "source").is_string()
            || !at(e, "target").is_string()
        {
            continue;
        }
        supers
            .entry(rs(e, "source"))
            .or_default()
            .insert(rs(e, "target"));
    }
    let closure = |nid: &str| -> (BTreeSet<String>, bool) {
        let mut out = BTreeSet::new();
        let mut unresolved = false;
        let mut stack = vec![nid.to_string()];
        while let Some(cur) = stack.pop() {
            if !out.insert(cur.clone()) {
                continue;
            }
            for sup in supers.get(cur.as_str()).into_iter().flatten() {
                if node_by_id
                    .get(sup)
                    .is_none_or(|n| !n.get("source_file").is_some_and(truthy))
                {
                    unresolved = true;
                    continue;
                }
                stack.push(sup.to_string());
            }
        }
        (out, unresolved)
    };
    // (definition, decisive): (None, true) is ambiguous or known to scoping
    // and unresolvable; (None, false) is declared nowhere in the corpus.
    let resolve_type = |name: &str, caller: &Value, file: &str| -> (Option<String>, bool) {
        if name.is_empty() {
            return (None, false);
        }
        let (resolved, decisive) = resolver.resolve_type_name(name, caller, file);
        if resolved.is_some() {
            return (resolved, true);
        }
        if decisive {
            let bare = name.strip_prefix("global::").unwrap_or(name);
            if bare.starts_with("System.")
                && csharp_is_keyword_type(&csharp_keyword_type(name))
                && (name.starts_with("global::") || !resolver.has_alias(file, "System"))
            {
                return (None, false);
            }
            return (None, true);
        }
        match type_defs.get(&ckey(name)).map(Vec::as_slice) {
            Some([one]) => (Some(one.to_string()), true),
            Some(hits) => (None, !hits.is_empty()),
            None => (None, false),
        }
    };
    let same_type = |extended: &str, recv: &str| -> bool {
        if ckey(extended) == ckey(recv) {
            return true;
        }
        if type_defs.contains_key(&ckey(extended)) || type_defs.contains_key(&ckey(recv)) {
            return false;
        }
        let kw = csharp_keyword_type(extended);
        csharp_is_keyword_type(&kw) && kw == csharp_keyword_type(recv)
    };
    let mut seen: Seen = pairs(edges_ro, false);
    let mut added = vec![];
    for rc in raw_calls_of(per) {
        if rs(rc, "lang") != "csharp" || !rc.rec_get("is_member_call").is_some_and(truthy) {
            continue;
        }
        let (caller, callee, receiver) =
            (rs(rc, "caller_nid"), rs(rc, "callee"), rs(rc, "receiver"));
        let Some(argc) = at(rc, "arity")
            .as_i64()
            .filter(|_| at(rc, "arity").is_i64())
        else {
            continue;
        };
        if caller.is_empty() || callee.is_empty() || receiver == "base" {
            continue;
        }
        let file = rs(rc, "source_file");
        let Some(caller_node) = node_by_id.get(caller).copied() else {
            continue;
        };
        let mut chain = at(rc, "receiver_chain")
            .as_array()
            .map(|c| c.iter().map(string).collect::<Vec<_>>())
            .unwrap_or_default();
        let mut recv_name = rs(rc, "receiver_type").to_string();
        if recv_name.is_empty()
            && chain.len() == 2
            && chain[1] == "Value"
            && csharp_is_keyword_value_type(&csharp_keyword_type(&chain[0]))
            && !type_defs.contains_key(&ckey(&chain[0]))
        {
            // `char? c; c.Value.IsWs()`: Nullable<T>.Value, typed T (#5174).
            chain.truncate(1);
        }
        if recv_name.is_empty() && !chain.is_empty() {
            if chain.len() > 1 {
                // `x.F.M()` needs F's declared type, not x's. `T.P.M()` (the
                // chain is also the type path, #5376) has no value root:
                // untyped, like `Ns.T.P.M()` (Graphify 0.9.127).
                let path = at(rc, "receiver_path")
                    .as_array()
                    .map(|c| c.iter().map(string).collect::<Vec<_>>());
                if path.as_ref() != Some(&chain) {
                    continue;
                }
            } else {
                recv_name = chain[0].clone();
            }
        }
        if recv_name.is_empty() && receiver == "this" {
            recv_name = method_owner
                .get(caller)
                .and_then(|o| node_by_id.get(o))
                .map(|n| s(n, "label").to_string())
                .unwrap_or_default();
        }
        let Some(candidates) = ext_by_name.get(&ckey(callee)) else {
            continue;
        };
        let mut family_closure = BTreeSet::new();
        let roc = if recv_name.is_empty() {
            // A capitalized untyped receiver is a type named in source
            // (`Convert.ToInt32(x)`), not a value an extension applies to.
            if !receiver.is_empty() && rs(rc, "receiver_type").is_empty() && upper(receiver) {
                continue;
            }
            true
        } else {
            let (recv_nid, decisive) = resolve_type(&recv_name, caller_node, file);
            match recv_nid {
                None if decisive => continue,
                None => true,
                Some(recv_nid) => {
                    let (members, unresolved) = closure(&recv_nid);
                    if unresolved
                        || members.iter().any(|owner| {
                            method_index
                                .get(&(owner.as_str(), ckey(callee)))
                                .is_some_and(|m| !m.is_empty())
                        })
                    {
                        // An out-of-corpus base may declare the name, or an
                        // instance member (or override) wins.
                        continue;
                    }
                    family_closure = members;
                    false
                }
            }
        };
        if roc
            && (CSHARP_BCL_MEMBER_NAMES.contains(&callee) || regular_names.contains(&ckey(callee)))
        {
            continue;
        }
        let Some(candidates) = resolver
            .visible_namespaces(caller_node, file)
            .into_iter()
            .map(|visible| {
                candidates
                    .iter()
                    .filter(|d| visible.contains(&d.namespace))
                    .collect::<Vec<_>>()
            })
            .find(|level| !level.is_empty())
        else {
            continue;
        };
        let applicable = if recv_name.is_empty() {
            candidates
        } else {
            let exact = candidates
                .iter()
                .copied()
                .filter(|d| !d.is_type_param && same_type(&d.extended, &recv_name))
                .collect::<Vec<_>>();
            let inherited = if roc {
                vec![]
            } else {
                let labels = family_closure
                    .iter()
                    .map(|c| ckey(node_by_id.get(c.as_str()).map_or("", |n| s(n, "label"))))
                    .collect::<BTreeSet<_>>();
                candidates
                    .iter()
                    .copied()
                    .filter(|d| !d.is_type_param && labels.contains(&ckey(&d.extended)))
                    .collect()
            };
            if !exact.is_empty() {
                exact
            } else if !inherited.is_empty() {
                inherited
            } else {
                candidates
                    .into_iter()
                    .filter(|d| {
                        d.is_type_param
                            || matches!(d.extended.to_lowercase().as_str(), "object" | "dynamic")
                    })
                    .collect()
            }
        };
        let fits = applicable
            .into_iter()
            .filter(|d| d.low <= argc && (argc < d.arity || d.variadic))
            .collect::<Vec<_>>();
        let [fit] = fits.as_slice() else {
            continue;
        };
        let method = fit.method.as_str();
        if method == caller || !seen.insert(caller, method) {
            continue;
        }
        // 0.85 when the extractor's table typed the receiver; 0.75 when the
        // binding rests on the BCL and regular-name guards (#4828).
        added.push(json!({"source":caller,"target":method,"relation":"calls","context":"call","confidence":"INFERRED","confidence_score":if roc{0.75}else{0.85},"source_file":file,"source_location":rc.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0}));
    }
    drop(seen);
    drop(resolver);
    drop(contained);
    append(edges, added);
}
/// A method of a type by name and argument count.
type MethodOn<'a> = dyn Fn(&str, &str, Option<i64>) -> Option<String> + 'a;
/// What `_chain_type` reads while typing a Java receiver chain.
struct JavaTables<'a> {
    enclosing: &'a BTreeMap<String, String>,
    jvm_bases: &'a dyn Fn(&str) -> Option<Vec<String>>,
    method_on: &'a MethodOn<'a>,
    returned: &'a dyn Fn(&str) -> Option<String>,
    type_named: &'a dyn Fn(&str, &str) -> Option<String>,
    /// A static field's declared type and the class declaring it.
    static_field: &'a FieldLookup<'a>,
    /// An instance field's declared type and the class declaring it, from
    /// the caller's class up its supertypes (Graphify 0.9.110, #5185).
    field_type: &'a FieldLookup<'a>,
    /// (enum, constant label) of every `case_of` edge: `Status.OK` is a
    /// `Status` (Graphify 0.9.131, #6146).
    enum_constants: &'a BTreeSet<(String, String)>,
}
impl JavaTables<'_> {
    /// `_chain_type`: `["type", T]`, `["this"]`, `["super"]` or
    /// `["call", m, inner]` (inner `None` is the caller's own class), each
    /// call typed from the declared return type of the method it binds to.
    fn chain_type(&self, chain: &Value, caller: &str, depth: usize) -> Option<String> {
        let items = chain.as_array().filter(|_| depth <= 16)?;
        match items.first()?.as_str()? {
            "type" => (self.type_named)(items.get(1)?.as_str()?, caller),
            // A field, typed in the class that declares it.
            "field_type" => {
                let owner = self.enclosing.get(caller).map(String::as_str).unwrap_or("");
                let (ty, class) = (self.field_type)(owner, items.get(1)?.as_str()?)?;
                (self.type_named)(&ty, &class)
            }
            "this" => self.enclosing.get(caller).cloned(),
            "super" => {
                (self.jvm_bases)(self.enclosing.get(caller).map(String::as_str).unwrap_or(""))
                    .filter(|b| b.len() == 1)
                    .map(|mut b| b.remove(0))
            }
            "call" => {
                let inner = items.get(2)?;
                let owner = if inner.is_null() {
                    self.enclosing.get(caller).cloned()
                } else {
                    self.chain_type(inner, caller, depth + 1)
                }?;
                let name = items.get(1).map(string).unwrap_or_default();
                // The call's argument count, when the chain recorded one
                // (0.9.112, #5251).
                let argc = items.get(3).and_then(Value::as_i64);
                let method = (self.method_on)(&owner, &java_key(&name), argc)?;
                let ret = (self.returned)(&method)?;
                (self.type_named)(&ret, &method)
            }
            // `Type.FIELD`: the static field's declared type on that class
            // or a superclass, then the chain goes on (`Type.FIELD.m()`,
            // Graphify 0.9.108, #5149). Not an instance field.
            "field" => {
                let owner = self.chain_type(items.get(2)?, caller, depth + 1)?;
                let name = items.get(1).map(string).unwrap_or_default();
                if let Some((declared, class)) = (self.static_field)(&owner, &name) {
                    return (self.type_named)(&declared, &class);
                }
                // An enum constant is a value of its enum (#6146).
                self.enum_constants
                    .contains(&(owner.clone(), name))
                    .then_some(owner)
            }
            _ => None,
        }
    }
}
/// `_resolve_java_member_calls`: a member call bound to its receiver's
/// declared type (`this`/`super`/named types exact, typed receivers
/// inferred), the method found on the type or its JVM superclass chain; a
/// bare `m()` or `field.m()` the caller's file could not bind to a member
/// inherited from a supertype in another file (class chain before interface
/// defaults, ties bind nothing, constructors are not inherited); and a
/// receiver that is itself a call, `new T()` or a cast, typed step by step
/// from the declared return types on method nodes (`_java_ret`, #4304-#4307).
pub fn java_members<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &mut Vec<E>) {
    let nodes_ro: &[Value] = nodes;
    let edges_ro: &[E] = edges;
    let contained = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<FxHashSet<_>>();
    let mut node_by_id: FxHashMap<&str, &Value> = FxHashMap::default();
    let mut type_defs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes_ro {
        node_by_id.insert(s(n, "id"), n);
    }
    for n in nodes_ro {
        if !s(n, "source_file").is_empty()
            && contained.contains(s(n, "id"))
            && is_type_like_definition(n)
        {
            type_defs
                .entry(java_key(s(n, "label")))
                .or_default()
                .push(s(n, "id").into());
        }
    }
    let mut method_index: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut enclosing: BTreeMap<String, String> = BTreeMap::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "method") {
        let Some(method) = node_by_id.get(rs(e, "target")) else {
            continue;
        };
        enclosing
            .entry(rs(e, "target").into())
            .or_insert_with(|| rs(e, "source").into());
        method_index
            .entry((rs(e, "source").into(), java_key(s(method, "label"))))
            .or_default()
            .insert(rs(e, "target").into());
    }
    // A field initializer or an initializer block is credited to its class,
    // so the class itself is the caller and encloses its own calls
    // (Graphify 0.9.131, #6132).
    for type_nid in type_defs.values().flatten() {
        enclosing
            .entry(type_nid.clone())
            .or_insert_with(|| type_nid.clone());
    }
    // `_one` (Graphify 0.9.112, #5251): the single method `hits` name. The
    // overloads of one class are a node each; the call's argument count
    // picks the one it fits, and when several fit or none does, the first
    // declared stands for the name, as when overloads were one node.
    // Methods of several classes stay ambiguous.
    let one = |hits: &BTreeSet<String>, argc: Option<i64>| -> Option<String> {
        if hits.len() == 1 {
            return hits.iter().next().cloned();
        }
        let owners = hits
            .iter()
            .map(|h| enclosing.get(h))
            .collect::<BTreeSet<_>>();
        let argc = argc?;
        if owners.len() != 1 {
            return None;
        }
        let null = Value::Null;
        let meta = |h: &str| node_by_id.get(h).map_or(&null, |n| &n["metadata"]);
        let fits = hits
            .iter()
            .filter(|h| {
                let meta = meta(h);
                meta["arity"].as_i64().is_some_and(|arity| {
                    meta["min_arity"].as_i64().unwrap_or(arity) <= argc
                        && (argc <= arity || truthy(&meta["variadic"]))
                })
            })
            .collect::<Vec<_>>();
        if let [only] = fits.as_slice() {
            return Some((*only).clone());
        }
        let line = |h: &str| {
            let loc = node_by_id.get(h).map_or("", |n| s(n, "source_location"));
            loc.get(1..)
                .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|d| d.parse::<i64>().ok())
                .unwrap_or(0)
        };
        // Never one whose arity cannot take the call when another can: a
        // 2-argument call does not mean `build(A)` (Graphify 0.9.130,
        // #5968).
        let pool: Vec<&String> = if fits.is_empty() {
            hits.iter().collect()
        } else {
            fits
        };
        pool.into_iter()
            .min_by_key(|h| (line(h), (*h).clone()))
            .cloned()
    };
    let mut seen: Seen = pairs(edges_ro, false);
    let mut inherits_bases: Index = BTreeMap::new();
    let mut supertypes: Index = BTreeMap::new();
    for e in edges_ro {
        let relation = rs(e, "relation");
        if relation == "inherits" {
            inherits_bases
                .entry(rs(e, "source").into())
                .or_default()
                .push(rs(e, "target").into());
        }
        if matches!(
            relation,
            "inherits" | "implements" | crate::watch::CONTEXT_IMPLEMENTS
        ) {
            supertypes
                .entry(rs(e, "source").into())
                .or_default()
                .push(rs(e, "target").into());
        }
    }
    let class_fields = bind_field_tables(per, nodes_ro, "java");
    let static_fields = bind_field_tables(per, nodes_ro, "java_static");
    let source_family = |nid: &str| {
        node_by_id
            .get(nid)
            .map(|n| s(n, "source_file"))
            .filter(|sf| !sf.is_empty())
            .map(family)
    };
    let inherited_method =
        |class_nid: &str, callee_key: &str, argc: Option<i64>| -> Option<String> {
            // Java's "class wins": the superclass chain first, whatever the
            // depth, then the interfaces level by level. The class itself was
            // searched in-file.
            let mut seen = BTreeSet::from([class_nid.to_string()]);
            let mut chain = vec![];
            let mut cls = class_nid.to_string();
            loop {
                let parents = inherits_bases
                    .get(&cls)
                    .into_iter()
                    .flatten()
                    .filter(|b| !seen.contains(*b))
                    .collect::<Vec<_>>();
                let [parent] = parents.as_slice() else {
                    break;
                };
                cls = (*parent).clone();
                seen.insert(cls.clone());
                chain.push(cls.clone());
            }
            for nid in &chain {
                if source_family(nid).is_some_and(|f| f != Some("jvm")) {
                    return None;
                }
                if let Some(declared) = method_index
                    .get(&(nid.clone(), callee_key.to_string()))
                    .filter(|d| !d.is_empty())
                {
                    return one(declared, argc);
                }
            }
            let next_level = |level: &[String], seen: &BTreeSet<String>| {
                let mut out: Vec<String> = vec![];
                for nid in level {
                    for base in supertypes.get(nid).into_iter().flatten() {
                        if !seen.contains(base) && !out.contains(base) {
                            out.push(base.clone());
                        }
                    }
                }
                out
            };
            let mut start = vec![class_nid.to_string()];
            start.extend(chain.iter().cloned());
            let mut level = next_level(&start, &seen);
            while !level.is_empty() {
                let mut hits = BTreeSet::new();
                for nid in &level {
                    seen.insert(nid.clone());
                    if source_family(nid).is_some_and(|f| f != Some("jvm")) {
                        return None;
                    }
                    hits.extend(
                        method_index
                            .get(&(nid.clone(), callee_key.to_string()))
                            .into_iter()
                            .flatten()
                            .cloned(),
                    );
                }
                if !hits.is_empty() {
                    return one(&hits, argc);
                }
                level = next_level(&level, &seen);
            }
            None
        };
    // `_jvm_bases`: a type's `inherits` targets, or None when any base is the
    // type itself or is declared outside the JVM family (or nowhere), so a
    // base whose methods this corpus cannot see never yields a guess.
    let jvm_bases = |type_nid: &str| -> Option<Vec<String>> {
        let list = inherits_bases.get(type_nid).cloned().unwrap_or_default();
        for base in &list {
            let family = node_by_id
                .get(base.as_str())
                .and_then(|n| family(s(n, "source_file")));
            if base == type_nid || family != Some("jvm") {
                return None;
            }
        }
        Some(list)
    };
    // `_method_on_type_or_bases`: a nearer declaration hides the bases, and
    // anything ambiguous or unresolvable along the way resolves nothing.
    let method_on_type_or_bases =
        |type_nid: &str, callee_key: &str, argc: Option<i64>| -> Option<String> {
            let mut hits = BTreeSet::new();
            let mut visited = BTreeSet::new();
            let mut frontier = vec![type_nid.to_string()];
            while let Some(n) = frontier.pop() {
                if !visited.insert(n.clone()) {
                    continue;
                }
                if let Some(ms) = method_index
                    .get(&(n.clone(), callee_key.to_string()))
                    .filter(|m| !m.is_empty())
                {
                    hits.extend(ms.iter().cloned());
                    continue;
                }
                frontier.extend(jvm_bases(&n)?);
            }
            one(&hits, argc)
        };
    // Each Java type by its qualified name, package then path
    // (`com.acme.Outer.Builder`, Graphify 0.9.110, #5185).
    let mut qualified_types: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes_ro {
        let identity = &n["_java_type"];
        if !identity.is_object() || !contained.contains(s(n, "id")) {
            continue;
        }
        let qualified = [&identity["package"], &identity["path"]]
            .into_iter()
            .filter(|part| truthy(part))
            .map(string)
            .collect::<Vec<_>>()
            .join(".");
        qualified_types
            .entry(qualified)
            .or_default()
            .push(s(n, "id").into());
    }
    let java_type = |nid: &str| -> Value {
        node_by_id
            .get(nid)
            .map(|n| n["_java_type"].clone())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    };
    // `member_types`: the types called `member` nested in `scope`, or in the
    // nearest supertypes declaring one.
    let member_types = |scope: &str, member: &str| -> BTreeSet<String> {
        let mut hits = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut frontier = vec![scope.to_string()];
        while let Some(nid) = frontier.pop() {
            if !seen.insert(nid.clone()) {
                continue;
            }
            let identity = java_type(&nid);
            if identity.as_object().is_none_or(|o| o.is_empty()) {
                continue;
            }
            let qualified = [&identity["package"], &identity["path"], &json!(member)]
                .into_iter()
                .filter(|part| truthy(part))
                .map(string)
                .collect::<Vec<_>>()
                .join(".");
            match qualified_types.get(&qualified).filter(|d| !d.is_empty()) {
                Some(declared) => hits.extend(declared.iter().cloned()),
                None => frontier.extend(supertypes.get(&nid).into_iter().flatten().cloned()),
            }
        }
        hits
    };
    let unique = |defs: &BTreeSet<String>| -> Option<String> {
        (defs.len() == 1).then(|| defs.iter().next().unwrap().clone())
    };
    let nested_type = |defs: &BTreeSet<String>, suffix: &str| -> Option<String> {
        let mut target = unique(defs);
        for member in suffix.split('.').filter(|_| !suffix.is_empty()) {
            target = unique(&member_types(&target?, member));
        }
        target
    };
    let lookup = |qualified: &str| -> BTreeSet<String> {
        qualified_types
            .get(qualified)
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    };
    // `_type_named`: a type name read where `near` (a method or type) sits:
    // the enclosing types' own and inherited nested types, innermost first,
    // then the explicit imports, the file's package and the fully qualified
    // name, then the wildcard imports; a corpus-unique simple name only when
    // the file imports nothing.
    let type_named = |name: &str, near: &str| -> Option<String> {
        let name = java_key(name);
        let owner = enclosing.get(near).map_or(near, String::as_str);
        let context = java_type(owner);
        let package = context["package"].as_str().unwrap_or("").to_string();
        let join = |a: &str, b: &str| match (a.is_empty(), b.is_empty()) {
            (true, _) => b.to_string(),
            (_, true) => a.to_string(),
            _ => format!("{a}.{b}"),
        };
        let (first, rest) = name.split_once('.').unwrap_or((name.as_str(), ""));
        let dot = name.contains('.');
        let mut path = context["path"].as_str().unwrap_or("").to_string();
        while !path.is_empty() {
            let scopes = lookup(&join(&package, &path));
            if path.rsplit('.').next() == Some(first) {
                return nested_type(&scopes, rest);
            }
            let members: BTreeSet<String> = scopes
                .iter()
                .flat_map(|scope| member_types(scope, first))
                .collect();
            if !members.is_empty() {
                return nested_type(&members, rest);
            }
            path = path
                .rsplit_once('.')
                .map_or(String::new(), |(head, _)| head.to_string());
        }
        let imports: Vec<String> = context["imports"]
            .as_array()
            .into_iter()
            .flatten()
            .map(string)
            .collect();
        let explicit: Vec<&String> = imports
            .iter()
            .filter(|i| !i.ends_with(".*") && i.rsplit('.').next() == Some(first))
            .collect();
        if !explicit.is_empty() {
            let hits = explicit.iter().flat_map(|i| lookup(i.as_str())).collect();
            return nested_type(&hits, rest);
        }
        let mut forms = vec![join(&package, &name)];
        if !forms.contains(&name) {
            forms.push(name.clone());
        }
        for qualified in forms {
            let parts: Vec<&str> = qualified.split('.').collect();
            for length in 1..=parts.len() {
                let hits = lookup(&parts[..length].join("."));
                if !hits.is_empty() {
                    return nested_type(&hits, &parts[length..].join("."));
                }
            }
        }
        let wildcard: BTreeSet<String> = imports
            .iter()
            .filter(|i| i.ends_with(".*"))
            .flat_map(|i| lookup(&format!("{}{first}", &i[..i.len() - 1])))
            .collect();
        if !wildcard.is_empty() {
            return nested_type(&wildcard, rest);
        }
        if dot || !imports.is_empty() {
            return None;
        }
        unique(
            &type_defs
                .get(&name)
                .into_iter()
                .flatten()
                .cloned()
                .collect(),
        )
    };
    let returned = |method: &str| {
        node_by_id
            .get(method)
            .and_then(|n| n.get("_java_ret"))
            .filter(|r| truthy(r))
            .map(string)
    };
    let static_field = |owner: &str, field: &str| {
        inherited_field_at(&static_fields, &inherits_bases, owner, field)
    };
    let field_type =
        |owner: &str, field: &str| inherited_field_at(&class_fields, &supertypes, owner, field);
    let mut enum_constants: BTreeSet<(String, String)> = BTreeSet::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "case_of") {
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        if let Some(label) = node_by_id
            .get(tgt)
            .map(|n| s(n, "label"))
            .filter(|l| !l.is_empty())
            && !src.is_empty()
        {
            enum_constants.insert((src.to_string(), label.to_string()));
        }
    }
    let tables = JavaTables {
        enclosing: &enclosing,
        jvm_bases: &jvm_bases,
        method_on: &method_on_type_or_bases,
        returned: &returned,
        type_named: &type_named,
        static_field: &static_field,
        field_type: &field_type,
        enum_constants: &enum_constants,
    };
    let mut parked = Vec::new();
    let mut added = vec![];
    let push = |added: &mut Vec<Value>, caller: &str, target: &str, raw: &P::R, exact: bool| {
        // `svc::run` hands the method over to be called later, as an
        // `indirect_call` does in the other languages (Graphify 0.9.129,
        // #5924).
        let indirect = raw.rec_get("indirect").is_some_and(truthy);
        let exact = exact && !indirect;
        let (relation, context) = if indirect {
            let context = raw
                .rec_get("context")
                .cloned()
                .unwrap_or_else(|| json!("argument"));
            ("indirect_call", context)
        } else {
            ("calls", json!("call"))
        };
        added.push(json!({"source":caller,"target":target,"relation":relation,"context":context,"confidence":if exact{"EXTRACTED"}else{"INFERRED"},"confidence_score":if exact{1.0}else{0.85},"source_file":rs(raw,"source_file"),"source_location":raw.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0}));
    };
    // One edge survives per pair, so each file's direct calls go before its
    // method references (a stable sort, as upstream's).
    let ordered = per.iter().flat_map(|r| {
        let mut calls: Vec<&P::R> = r.raw_calls().into_iter().flatten().collect();
        calls.sort_by_key(|c| c.rec_get("indirect").is_some_and(truthy));
        calls
    });
    // The call pairs the files themselves recorded (`constructor_pairs`,
    // Graphify 0.9.133, #6254): an in-file call edge carries no score, one a
    // resolver added does. A caller belongs to one file, so one table serves
    // every file.
    let mut constructed: Seen = Seen::default();
    let constructing: FxHashSet<&str> = raw_calls_of(per)
        .filter(|raw| raw.rec_get("java_constructor").is_some_and(truthy))
        .map(|raw| rs(raw, "caller_nid"))
        .collect();
    if !constructing.is_empty() {
        for e in edges_ro.iter().filter(|e| {
            rs(*e, "relation") == "calls"
                && !e.rec_get("confidence_score").is_some_and(truthy)
                && constructing.contains(rs(*e, "source"))
        }) {
            constructed.insert(rs(e, "source"), rs(e, "target"));
        }
    }
    for raw in ordered {
        if rs(raw, "lang") != "java" {
            continue;
        }
        let (receiver, callee, caller) = (
            rs(raw, "receiver"),
            rs(raw, "callee"),
            rs(raw, "caller_nid"),
        );
        if raw.rec_get("java_constructor").is_some_and(truthy) {
            // `new Outer.Inner()` (Graphify 0.9.133, #6254): a constructor
            // belongs to the named type and is never inherited; an implicit
            // one is the type itself.
            let Some(owner) = type_named(callee, caller) else {
                continue;
            };
            let name = callee.rsplit('.').next().unwrap_or("").to_string();
            let constructors: BTreeSet<String> = method_index
                .get(&(owner.clone(), name))
                .into_iter()
                .flatten()
                .filter(|id| {
                    node_by_id
                        .get(id.as_str())
                        .is_some_and(|n| n["metadata"]["kind"] == "constructor")
                })
                .cloned()
                .collect();
            let target = if constructors.is_empty() {
                Some(owner)
            } else {
                one(&constructors, raw.rec_get("arity").and_then(Value::as_i64))
            };
            // A return-type reference can share the implicit constructor's
            // endpoints, so only a call the file itself recorded stands for
            // this one.
            let Some(target) = target.filter(|t| t != caller) else {
                continue;
            };
            if constructed.insert(caller, &target) {
                seen.insert(caller, &target);
                push(&mut added, caller, &target, raw, true);
            }
            continue;
        }
        if !raw.rec_get("is_member_call").is_some_and(truthy) {
            // A bare `m()` the caller's file could not bind: a member the
            // class inherits from a supertype in another file. `new Base()`
            // names a constructor, which is not inherited.
            let Some(class_nid) = enclosing.get(caller).filter(|_| !callee.is_empty()) else {
                continue;
            };
            let argc = raw.rec_get("arity").and_then(Value::as_i64);
            let Some(method) = inherited_method(class_nid, &java_key(callee), argc) else {
                continue;
            };
            let owner_label = enclosing
                .get(&method)
                .and_then(|o| node_by_id.get(o.as_str()))
                .map_or("", |o| s(o, "label"));
            if method != caller
                && java_key(owner_label) != java_key(callee)
                && seen.insert(caller, &method)
            {
                push(&mut added, caller, &method, raw, true);
            }
            continue;
        }
        let chain = at(raw, "java_receiver_chain");
        let qualified_type = rs(raw, "java_qualified_type");
        if (truthy(chain) || !qualified_type.is_empty())
            && receiver.is_empty()
            && !callee.is_empty()
            && !caller.is_empty()
        {
            let mut type_nid = if truthy(chain) {
                tables.chain_type(chain, caller, 0)
            } else {
                None
            };
            if type_nid.is_none()
                && !qualified_type.is_empty()
                && field_type(
                    enclosing.get(caller).map(String::as_str).unwrap_or(""),
                    qualified_type.split('.').next().unwrap_or(""),
                )
                .is_none()
            {
                // `demo.Svc::stat`: no such field, so a package or an outer
                // type (Graphify 0.9.129, #5924).
                type_nid = type_named(qualified_type, caller);
                // `pkg.Status.OK.log()`: a value of the package-qualified
                // enum (Graphify 0.9.133, #6187).
                if type_nid.is_none()
                    && let Some((owner, constant)) = qualified_type.rsplit_once('.')
                {
                    type_nid = type_named(owner, caller).filter(|owner| {
                        enum_constants.contains(&(owner.clone(), constant.to_string()))
                    });
                }
            }
            if let Some(method) = type_nid.and_then(|t| {
                method_on_type_or_bases(
                    &t,
                    &java_key(callee),
                    raw.rec_get("arity").and_then(Value::as_i64),
                )
            }) && method != caller
                && seen.insert(caller, &method)
            {
                push(&mut added, caller, &method, raw, false);
            }
            continue;
        }
        if receiver.is_empty() || callee.is_empty() || caller.is_empty() {
            continue;
        }
        let mut exact = false;
        let type_nid = if receiver == "this" {
            exact = true;
            let Some(owner) = enclosing.get(caller) else {
                continue;
            };
            owner.clone()
        } else if receiver == "super" {
            // `super.m()` names the single direct superclass, exactly.
            let Some(base) = jvm_bases(enclosing.get(caller).map(String::as_str).unwrap_or(""))
                .filter(|b| b.len() == 1)
            else {
                continue;
            };
            exact = true;
            base[0].clone()
        } else {
            let owner = enclosing.get(caller).map(String::as_str).unwrap_or("");
            let mut ty = rs(raw, "receiver_type").to_string();
            // The type name is read in the context of the class declaring the
            // field it came from (Graphify 0.9.110, #5185).
            let mut context = caller.to_string();
            let field = rs(raw, "receiver_field");
            if !field.is_empty() {
                let Some((declared, class)) = field_type(owner, field) else {
                    continue;
                };
                (ty, context) = (declared, class);
            }
            if ty.is_empty()
                && raw.rec_get("receiver_unbound").is_some_and(truthy)
                && let Some((declared, class)) = field_type(owner, receiver)
            {
                // A field the caller's file could not bind, typed through the
                // class's supertypes in other files.
                (ty, context) = (declared, class);
            }
            if ty.is_empty() && upper(receiver) {
                ty = receiver.into();
                exact = true;
            }
            if ty.is_empty()
                && let Some(field) = receiver.strip_prefix("this.")
                && let Some((declared, class)) =
                    inherited_field_at(&class_fields, &inherits_bases, owner, field)
            {
                (ty, context) = (declared, class);
            }
            if ty.is_empty() {
                continue;
            }
            let found = type_named(&ty, &context);
            let simple = ty.rsplit('.').next().unwrap_or(&ty);
            if found.is_none() && type_defs.get(&java_key(simple)).is_none_or(Vec::is_empty) {
                // Declared nowhere in this corpus: park it for a merged graph
                // (#3152). An ambiguous name stays dropped. A method
                // reference is not parked: the merge links what it parks as
                // a direct call (Graphify 0.9.129, #5924).
                if !raw.rec_get("indirect").is_some_and(truthy) {
                    parked.push((caller.to_string(), callee.to_string(), ty, raw));
                }
                continue;
            }
            let Some(found) = found else {
                continue;
            };
            found
        };
        let Some(method) = method_on_type_or_bases(
            &type_nid,
            &java_key(callee),
            raw.rec_get("arity").and_then(Value::as_i64),
        ) else {
            continue;
        };
        if method == caller || !seen.insert(caller, &method) {
            continue;
        }
        push(&mut added, caller, &method, raw, exact);
    }
    drop(node_by_id);
    drop(seen);
    drop(contained);
    append(edges, added);
    apply_parks(nodes, parked, "java");
}
/// `_resolve_php_member_calls` (#3872): `Class::m()`, `self::`/`static::`
/// (the enclosing class) and `parent::` (its single base) bound to the
/// class's own method, case-insensitively and by the last namespace segment.
/// A `$var::m()` scope stays unresolved; a class declared nowhere in the
/// corpus is parked for a merged graph.
pub fn php_members<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &mut Vec<E>) {
    let php_key = |label: &str| {
        let label = py_strip(label);
        let label = label.strip_prefix('.').unwrap_or(label);
        label.strip_suffix("()").unwrap_or(label).to_lowercase()
    };
    let class_key = |name: &str| {
        py_strip(name)
            .trim_start_matches('\\')
            .rsplit('\\')
            .next()
            .unwrap_or("")
            .to_lowercase()
    };
    let nodes_ro: &[Value] = nodes;
    let edges_ro: &[E] = edges;
    let contained = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<FxHashSet<_>>();
    let mut node_by_id: FxHashMap<&str, &Value> = FxHashMap::default();
    for n in nodes_ro {
        node_by_id.insert(s(n, "id"), n);
    }
    let mut type_defs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes_ro {
        // Only PHP declarations: a same-named class in another language must
        // neither answer nor hide that nothing here declares it (0.9.89).
        if family(s(n, "source_file")) == Some("php")
            && contained.contains(s(n, "id"))
            && is_type_like_definition(n)
        {
            type_defs
                .entry(class_key(s(n, "label")))
                .or_default()
                .push(s(n, "id").into());
        }
    }
    let mut method_index: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut enclosing: BTreeMap<String, String> = BTreeMap::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "method") {
        let Some(method) = node_by_id.get(rs(e, "target")) else {
            continue;
        };
        enclosing
            .entry(rs(e, "target").into())
            .or_insert_with(|| rs(e, "source").into());
        method_index
            .entry((rs(e, "source").into(), php_key(s(method, "label"))))
            .or_default()
            .insert(rs(e, "target").into());
    }
    let mut inherits_bases: Index = BTreeMap::new();
    let mut used_traits: Index = BTreeMap::new();
    for e in edges_ro.iter() {
        let index = match rs(e, "relation") {
            "inherits" => &mut inherits_bases,
            "mixes_in" => &mut used_traits,
            _ => continue,
        };
        index
            .entry(rs(e, "source").into())
            .or_default()
            .push(rs(e, "target").into());
    }
    // Breadth-first over `next` from `start`: the first level with a hit.
    fn first_level(
        start: &str,
        next: &Index,
        hits: &dyn Fn(&str) -> BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut level = vec![start.to_string()];
        let mut seen = BTreeSet::from([start.to_string()]);
        while !level.is_empty() {
            let found = level
                .iter()
                .flat_map(|nid| hits(nid))
                .collect::<BTreeSet<_>>();
            if !found.is_empty() {
                return found;
            }
            let mut bases: Vec<String> = vec![];
            for nid in &level {
                for base in next.get(nid).into_iter().flatten() {
                    if seen.insert(base.clone()) && !bases.contains(base) {
                        bases.push(base.clone());
                    }
                }
            }
            level = bases;
        }
        BTreeSet::new()
    }
    // PHP precedence (Graphify 0.9.115, #5362): a class's own method, then
    // its traits' (through traits that use traits), then up the `inherits`
    // chain level by level; a tie on the nearest level binds nothing.
    let declared_from = |type_nid: &str, name: &str| -> Option<String> {
        let own = |nid: &str| {
            method_index
                .get(&(nid.to_string(), name.to_string()))
                .cloned()
                .unwrap_or_default()
        };
        let provided = |nid: &str| first_level(nid, &used_traits, &own);
        let found = first_level(type_nid, &inherits_bases, &provided);
        (found.len() == 1).then(|| found.into_iter().next().unwrap())
    };
    // `php_type_table`: each file's receiver annotations (0.9.89).
    let mut tables: FxHashMap<String, &serde_json::Map<String, Value>> = FxHashMap::default();
    for r in per {
        let entry = r.at("php_type_table");
        let path = s(entry, "path");
        if let Some(table) = entry["table"].as_object()
            && !path.is_empty()
        {
            tables.insert(path.to_string(), table);
        }
    }
    // A closure's node hangs off the file, not the class: its `self::`,
    // `static::`, `parent::` and `$this` are the class of the method it is
    // declared in, found through the labels and lines the extractor recorded
    // for both nodes (Graphify 0.9.132, #6084).
    let mut node_by_ref: FxHashMap<(&str, &str, String), Option<&str>> = FxHashMap::default();
    for n in nodes_ro {
        let key = (
            s(n, "source_file"),
            s(n, "label"),
            n.get("source_location").map(string).unwrap_or_default(),
        );
        node_by_ref
            .entry(key)
            .and_modify(|v| *v = None)
            .or_insert(Some(s(n, "id")));
    }
    // closure id -> (enclosing callable, no `$this`, in a trait, rebound, lines).
    type ClosureScope = (String, bool, bool, Value, Value);
    let mut closure_scopes: FxHashMap<String, Vec<ClosureScope>> = FxHashMap::default();
    for r in per {
        let scopes = r.at("php_closure_scopes");
        let Some(records) = scopes["closures"].as_array() else {
            continue;
        };
        let path = s(scopes, "path");
        let file_nodes = r.nodes().unwrap_or_default();
        // The node at the recorded position of this file's node list, if it
        // still has that label and line; otherwise the only node with them.
        let node_id = |node_ref: &Value| -> Option<String> {
            let label = string(&node_ref[0]);
            let location = string(&node_ref[1]);
            if let Some(i) = node_ref[2].as_u64().map(|i| i as usize)
                && let Some(n) = file_nodes.get(i)
                && n.rec_get("label").map(string).unwrap_or_default() == label
                && n.rec_get("source_location").map(string).unwrap_or_default() == location
            {
                let id = rs(n, "id");
                if node_by_id.get(id).is_some_and(|m| {
                    s(m, "label") == label
                        && m.get("source_location").map(string).unwrap_or_default() == location
                }) {
                    return Some(id.to_string());
                }
            }
            node_by_ref
                .get(&(path, label.as_str(), location))
                .copied()
                .flatten()
                .map(str::to_string)
        };
        for scope in records {
            if let (Some(own), Some(parent)) =
                (node_id(&scope["closure"]), node_id(&scope["parent"]))
            {
                closure_scopes.entry(own).or_default().push((
                    parent,
                    truthy(&scope["no_this"]),
                    truthy(&scope["in_trait"]),
                    scope["rebound"].clone(),
                    scope["lines"].clone(),
                ));
            }
        }
    }
    // Up through nested closures to the method. `self::`/`parent::` keep the
    // class unless a closure's scope is rebound; `static::` and `$this`
    // follow the bound object, so any rebinding loses them. A closure that
    // is, or sits in, something `static` has no `$this`; in a trait every
    // one of them names the class using it, so a closure there resolves
    // nothing. Route closures sharing a node are told apart by the line.
    let class_of = |caller: &str, receiver: &str, line: Option<i64>| -> Option<String> {
        let mut caller = caller.to_string();
        let mut seen = BTreeSet::new();
        while let Some(records) = closure_scopes.get(&caller) {
            if !seen.insert(caller.clone()) {
                break;
            }
            let records = records
                .iter()
                .filter(|r| {
                    let lines = r.4.as_array().filter(|l| l.len() == 2);
                    match (line, lines) {
                        (Some(line), Some(l)) => {
                            l[0].as_i64().unwrap_or(0) <= line && line <= l[1].as_i64().unwrap_or(0)
                        }
                        _ => true,
                    }
                })
                .collect::<Vec<_>>();
            let first = records.first()?;
            if records
                .iter()
                .any(|r| (&r.0, r.1, r.2, &r.3) != (&first.0, first.1, first.2, &first.3))
            {
                return None;
            }
            if first.2 {
                return None;
            }
            let rebound = first.3.as_str();
            if rebound == Some("scope")
                || (rebound.is_some_and(|r| !r.is_empty()) && matches!(receiver, "static" | "this"))
            {
                return None;
            }
            if receiver == "this" && first.1 {
                return None;
            }
            caller = first.0.clone();
        }
        enclosing.get(&caller).cloned()
    };
    // One edge per call site, not per pair (#5362).
    let mut sites: BTreeSet<(String, String, String)> = edges_ro
        .iter()
        .map(|e| {
            (
                rs(e, "source").to_string(),
                rs(e, "target").to_string(),
                e.rec_get("source_location").map(string).unwrap_or_default(),
            )
        })
        .collect();
    let mut parked = Vec::new();
    let mut added = vec![];
    for raw in raw_calls_of(per) {
        // A remapped extension (`language.inc=php`) is PHP too.
        if !raw.rec_get("is_member_call").is_some_and(truthy)
            || family(rs(raw, "source_file")) != Some("php")
        {
            continue;
        }
        let (receiver, callee, caller) = (
            rs(raw, "receiver"),
            rs(raw, "callee"),
            rs(raw, "caller_nid"),
        );
        if receiver.is_empty() || callee.is_empty() || caller.is_empty() {
            continue;
        }
        let lowered = receiver.to_lowercase();
        let mut inferred = false;
        // `self::`/`static::`/`parent::` are keywords only as a `::` scope:
        // `$parent->m()` is a variable like any other (Graphify 0.9.132,
        // #6125).
        let scoped = raw.rec_get("php_scoped").is_some_and(truthy);
        // `$this` itself, not a property called `this`; a call recorded
        // before the flag reads its receiver.
        let php_this = raw.rec_get("php_this").map_or(receiver == "this", truthy);
        // The call's line picks among route closures that share a node.
        let location = rs(raw, "source_location");
        let line = location
            .strip_prefix('L')
            .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|d| d.parse::<i64>().ok());
        let type_nid = if scoped && matches!(lowered.as_str(), "self" | "static") {
            let Some(owner) = class_of(caller, &lowered, line) else {
                continue;
            };
            owner
        } else if scoped && lowered == "parent" {
            let Some(base) = class_of(caller, "parent", line)
                .and_then(|owner| inherits_bases.get(&owner).cloned())
                .filter(|b| b.len() == 1)
            else {
                continue;
            };
            base[0].clone()
        } else if lowered == "this" && !scoped && php_this {
            // `$this->m()`: the enclosing class, exact like `self::`; a
            // closure's is its method's (Graphify 0.9.132, #6084).
            let Some(owner) = class_of(caller, "this", line) else {
                continue;
            };
            owner
        } else if !raw.rec_get("php_scoped").is_some_and(truthy) && !receiver.starts_with('$') {
            // An instance receiver (`$g->m()`, `$this->prop->m()`): typed
            // from declarations in the call's own scope (Graphify 0.9.132,
            // #6125), never the call site, so INFERRED. An untyped, union or
            // longer-chain receiver has no type and stays unresolved. A call
            // cached before then reads its file's flat table.
            let typed = match raw.rec_get("php_receiver_type") {
                Some(ty) => ty.as_str().filter(|t| !t.is_empty()),
                None => tables
                    .get(rs(raw, "source_file"))
                    .and_then(|t| t.get(receiver))
                    .and_then(Value::as_str),
            };
            let Some(typed) = typed else {
                continue;
            };
            inferred = true;
            let defs = type_defs
                .get(&class_key(typed))
                .cloned()
                .unwrap_or_default();
            if defs.is_empty() {
                parked.push((
                    caller.to_string(),
                    callee.to_string(),
                    typed.to_string(),
                    raw,
                ));
                continue;
            }
            if defs.len() != 1 {
                continue;
            }
            defs[0].clone()
        } else if !receiver.starts_with('$') {
            let defs = type_defs
                .get(&class_key(receiver))
                .cloned()
                .unwrap_or_default();
            if defs.is_empty() {
                parked.push((
                    caller.to_string(),
                    callee.to_string(),
                    receiver.to_string(),
                    raw,
                ));
                continue;
            }
            if defs.len() != 1 {
                continue;
            }
            defs[0].clone()
        } else {
            // A dynamic scope (`$var::m()`) has no declared type to bind.
            continue;
        };
        let Some(method) = declared_from(&type_nid, &php_key(callee)) else {
            continue;
        };
        let method = &method;
        let site = (
            caller.to_string(),
            method.clone(),
            raw.rec_get("source_location")
                .map(string)
                .unwrap_or_default(),
        );
        if method == caller || !sites.insert(site) {
            continue;
        }
        // A table-typed receiver is the INFERRED rung (0.85); a source-named
        // class scope stays EXTRACTED.
        added.push(json!({"source":caller,"target":method,"relation":"calls","context":"call","confidence":if inferred {"INFERRED"} else {"EXTRACTED"},"confidence_score":if inferred {0.85} else {1.0},"source_file":rs(raw,"source_file"),"source_location":raw.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0}));
    }
    drop(node_by_id);
    drop(sites);
    drop(contained);
    append(edges, added);
    apply_parks(nodes, parked, "php");
}
/// `_resolve_elixir_qualified_calls` (#4206): a remote call whose module
/// the extractor expanded (`elixir_module`) binds to that module's own def
/// when exactly one top-level module of the corpus carries the name. A
/// module outside the corpus (`Repo`, `Enum`) gets no edge.
pub fn elixir_qualified_calls<P: PerFile, E: Rec>(per: &[P], nodes: &[Value], edges: &mut Vec<E>) {
    let raw = raw_calls_of(per)
        .filter(|rc| {
            rc.rec_get("elixir_module").is_some_and(truthy)
                && rc.rec_get("callee").is_some_and(truthy)
                && rc.rec_get("caller_nid").is_some_and(truthy)
        })
        .collect::<Vec<_>>();
    if raw.is_empty() {
        return;
    }
    let text = |v: Option<&Value>| v.filter(|v| truthy(v)).map(string).unwrap_or_default();
    let mut labels: FxHashMap<&str, String> = FxHashMap::default();
    let mut modules: FxHashMap<String, Vec<&str>> = FxHashMap::default();
    for n in nodes {
        let label = text(n.get("label"));
        if n.get("_elixir_module").is_some_and(truthy) && n.get("source_file").is_some_and(truthy) {
            modules.entry(label.clone()).or_default().push(s(n, "id"));
        }
        labels.insert(s(n, "id"), label);
    }
    let edges_ro: &[E] = edges;
    let mut defs: FxHashMap<(&str, &str), &str> = FxHashMap::default();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "method") {
        let name = labels
            .get(rs(e, "target"))
            .map(String::as_str)
            .unwrap_or("");
        if let Some(name) = name.strip_suffix("()") {
            defs.entry((rs(e, "source"), name))
                .or_insert(rs(e, "target"));
        }
    }
    let mut seen: Seen<&str> = pairs(edges_ro, true);
    let mut added = vec![];
    for rc in raw {
        let Some(module) = at(rc, "elixir_module").as_str() else {
            continue;
        };
        let Some(candidates) = modules.get(module).filter(|c| c.len() == 1) else {
            continue;
        };
        let caller = rs(rc, "caller_nid");
        let Some(target) = defs.get(&(candidates[0], rs(rc, "callee"))).copied() else {
            continue;
        };
        if target == caller || !seen.insert(caller, target) {
            continue;
        }
        added.push(json!({"source":caller,"target":target,"relation":"calls","context":"call","confidence":"EXTRACTED","confidence_score":1.0,"source_file":rs(rc,"source_file"),"source_location":rc.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0}));
    }
    drop((seen, defs));
    drop((modules, labels));
    append(edges, added);
}
/// `_is_python_file` of `_resolve_python_member_calls` (Graphify 0.9.96):
/// the effective suffix (a `.graphiclerc` remap honoured) is `.py`/`.pyi`,
/// or one no other extractor owns. An extensionless file, an unknown suffix
/// or a record that names no file passes, as before the gate.
fn is_python_file(source_file: &str) -> bool {
    let suffix = crate::rcfile::effective_suffix(source_file);
    let lower = suffix.to_lowercase();
    if lower == ".py" || lower == ".pyi" {
        return true;
    }
    let dispatch = &crate::extract_merge::CONSTANTS["_DISPATCH"];
    dispatch.get(&suffix).is_none() && dispatch.get(&lower).is_none()
}
/// Python's `_key()` of the member resolvers.
fn pkey(label: &str) -> String {
    label_key(label, true)
}
/// `_resolve_python_member_calls` (#1446, #1883): `ClassName.method()`
/// against the one class of that name, `module.func()` against the one
/// module the caller's file imports under that name (or alias), an external
/// module bound by a plain import (EXTRACTED); `self.m()`/`cls.m()`/
/// `super().m()` on a single-inheritance chain across files (#4222); a
/// `self.X.m()` field bound to one class (#2860) and a typed local or
/// parameter (#4198), both behind the origin gate (INFERRED); a property
/// read (`obj.items`) only as a `references` edge to a property getter of
/// exactly that name (#4337).
pub fn python_members<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &mut Vec<E>) {
    let nodes: &[Value] = nodes;
    let added = {
        let edges: &[E] = edges;
        // Lookups only (the last of equal ids, as a dict collects them).
        let by_id = nodes
            .iter()
            .map(|n| (s(n, "id"), n))
            .collect::<FxHashMap<_, _>>();
        let inherits = inherits_pairs(nodes, edges, &by_id);
        python_member_edges(per, edges, &by_id, &inherits)
    };
    let (added, repeat_sites) = added;
    let base = edges.len();
    // Every table borrowed `edges` and is gone: grow by exactly the new
    // edges, not by doubling the whole edge list for a handful of calls.
    append(edges, added);
    // A repeated call of a resolved pair adds its site to the edge's
    // `also_seen` (Graphify 0.9.130, #5969).
    crate::build::fold_repeat_sites(edges, base, repeat_sites);
}
/// The evidence of one more call site of `raw` (`_fold_repeat_call_site`).
fn repeat_site<R: Rec>(raw: &R, inferred: bool) -> serde_json::Map<String, Value> {
    let mut ev = serde_json::Map::new();
    ev.insert(
        "confidence".into(),
        json!(if inferred { "INFERRED" } else { "EXTRACTED" }),
    );
    ev.insert(
        "confidence_score".into(),
        json!(if inferred { 0.85 } else { 1.0 }),
    );
    ev.insert(
        "source_file".into(),
        raw.rec_get("source_file")
            .cloned()
            .unwrap_or_else(|| json!("")),
    );
    ev.insert(
        "source_location".into(),
        raw.rec_get("source_location")
            .cloned()
            .unwrap_or(Value::Null),
    );
    ev
}
/// The (class, base) ids of the `inherits` edges, in edge order, for the
/// base walk of [`python_members`]. A changed-files rebuild still has a base
/// class from an unchanged file as a name stub, which a full build rewired
/// already: that rewire runs on copies of the `inherits` edges so both
/// builds walk the same chain, and only the copies' endpoints are kept.
/// Without a stub base nothing is copied and the ids borrow from `edges`.
fn inherits_pairs<'a, E: Rec>(
    nodes: &[Value],
    edges: &'a [E],
    by_id: &FxHashMap<&str, &Value>,
) -> Vec<(Cow<'a, str>, Cow<'a, str>)> {
    fn ends<R: Rec>(e: &R) -> Option<(&str, &str)> {
        Some((
            e.rec_get("source")?.as_str()?,
            e.rec_get("target")?.as_str()?,
        ))
    }
    let inherits = edges.iter().filter(|e| rs(*e, "relation") == "inherits");
    let stub_base = inherits.clone().any(|e| {
        by_id
            .get(rs(e, "target"))
            .is_none_or(|n| !n.get("source_file").is_some_and(truthy))
    });
    if !stub_base {
        return inherits
            .filter_map(ends)
            .map(|(src, tgt)| (Cow::Borrowed(src), Cow::Borrowed(tgt)))
            .collect();
    }
    let mut copies = inherits.map(Rec::to_value).collect::<Vec<Value>>();
    rewire_unique_stub_edges(nodes, &mut copies);
    copies
        .iter()
        .filter_map(ends)
        .map(|(src, tgt)| (Cow::Owned(src.into()), Cow::Owned(tgt.into())))
        .collect()
}
/// Interned `_key()` texts of the Python member tables: each distinct key is
/// one shared allocation however many classes, methods and children carry it.
#[derive(Default)]
struct PyKeys(FxHashSet<Rc<str>>);
impl PyKeys {
    fn key(&mut self, label: &str) -> Rc<str> {
        let key = pkey(label);
        if let Some(shared) = self.0.get(key.as_str()) {
            return shared.clone();
        }
        let shared: Rc<str> = key.into();
        self.0.insert(shared.clone());
        shared
    }
    /// The interned `_key()` of `label`; `None` when no table holds it.
    fn find(&self, label: &str) -> Option<Rc<str>> {
        self.0.get(pkey(label).as_str()).cloned()
    }
}
/// The edges of [`python_members`]. Every id in its tables borrows from the
/// records, nodes and edges it reads (the `_key()` texts are interned), so
/// the tables copy no id text; the ordered tables order `&str` exactly as
/// they ordered `String`, and the hashed ones are only looked up.
fn python_member_edges<'a, P: PerFile, E: Rec>(
    per: &'a [P],
    edges: &'a [E],
    by_id: &FxHashMap<&'a str, &'a Value>,
    inherits: &'a [(Cow<'_, str>, Cow<'_, str>)],
) -> (Vec<Value>, crate::build::RepeatSites) {
    let mut keys = PyKeys::default();
    let mut classes: BTreeMap<Rc<str>, BTreeSet<&'a str>> = BTreeMap::new();
    // Every method under its folded key: `run` and `_run` of one class share
    // it (Graphify 0.9.96).
    let mut methods: BTreeMap<(&'a str, Rc<str>), Vec<&'a str>> = BTreeMap::new();
    // A method hangs off its class (`method` edge): the last edge wins.
    let mut method_class: FxHashMap<&'a str, &'a str> = FxHashMap::default();
    let mut children: BTreeMap<&'a str, BTreeMap<Rc<str>, Vec<&'a str>>> = BTreeMap::new();
    let mut files: BTreeMap<&'a str, &'a str> = BTreeMap::new();
    let mut imports: BTreeMap<&'a str, BTreeSet<&'a str>> = BTreeMap::new();
    let mut aliases: BTreeMap<(&'a str, &'a str), String> = BTreeMap::new();
    // The targets of each file's plain, unaliased, undotted `import pkg`.
    let mut plain_imports: BTreeMap<&'a str, BTreeSet<&'a str>> = BTreeMap::new();
    // Targets of an unaliased dotted `import pkg.sub`, by the path it spells:
    // the file then calls `pkg.sub.f()` (Graphify 0.9.132, #6168).
    let mut dotted_imports: BTreeMap<&'a str, BTreeMap<&'a str, BTreeSet<&'a str>>> =
        BTreeMap::new();
    // The names a package __init__.py binds by re-export (`from .core
    // import Engine`, `... import helper as assist`) to the defining
    // symbols (Graphify 0.9.130, #6030).
    let mut reexports: BTreeMap<&'a str, BTreeMap<String, BTreeSet<&'a str>>> = BTreeMap::new();
    // Every module an alias names in a file: two make it rebound.
    let mut alias_targets: BTreeMap<(&'a str, String), BTreeSet<&'a str>> = BTreeMap::new();
    // The same children by exact name, for a folded key several of them share
    // (`dataclass_schema()` beside `class DataclassSchema`, 0.9.93, #4577).
    let mut children_exact: BTreeMap<(&'a str, &'a str), Vec<&'a str>> = BTreeMap::new();
    for e in edges {
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        match rs(e, "relation") {
            "method" => {
                if !src.is_empty() && !tgt.is_empty() {
                    method_class.insert(tgt, src);
                }
                // Only Python classes are candidates: a Swift `Inner` must not
                // trip the single-definition guard for a Python `Inner`.
                if let Some(n) = by_id
                    .get(src)
                    .filter(|n| is_python_file(s(n, "source_file")))
                {
                    classes
                        .entry(keys.key(s(n, "label")))
                        .or_default()
                        .insert(src);
                }
                if let Some(n) = by_id.get(tgt) {
                    let slot = methods.entry((src, keys.key(s(n, "label")))).or_default();
                    if !slot.contains(&tgt) {
                        slot.push(tgt);
                    }
                }
            }
            "contains" => {
                if let Some(n) = by_id.get(tgt) {
                    children
                        .entry(src)
                        .or_default()
                        .entry(keys.key(s(n, "label")))
                        .or_default()
                        .push(tgt);
                    let exact = s(n, "label")
                        .trim_matches(['(', ')'])
                        .trim_start_matches('.');
                    children_exact.entry((src, exact)).or_default().push(tgt);
                    files.insert(tgt, src);
                }
            }
            "imports" | "imports_from" => {
                if rs(e, "relation") == "imports"
                    && let Some(names) = e
                        .rec_get("_python_reexport_names")
                        .and_then(Value::as_array)
                    && !src.is_empty()
                    && !tgt.is_empty()
                {
                    for name in names {
                        reexports
                            .entry(src)
                            .or_default()
                            .entry(string(name))
                            .or_default()
                            .insert(tgt);
                    }
                }
                imports.entry(src).or_default().insert(tgt);
                let dotted = rs(e, "_python_plain_import_dotted");
                if !dotted.is_empty() {
                    dotted_imports
                        .entry(src)
                        .or_default()
                        .entry(dotted)
                        .or_default()
                        .insert(tgt);
                }
                if !rs(e, "local_alias").is_empty() {
                    aliases.insert((src, tgt), pkey(rs(e, "local_alias")));
                    alias_targets
                        .entry((src, pkey(rs(e, "local_alias"))))
                        .or_default()
                        .insert(tgt);
                } else if e.rec_get("_python_plain_import_undotted") == Some(&Value::Bool(true)) {
                    // Only a plain, unaliased, undotted `import pkg` binds a
                    // package's own name (Graphify 0.9.129, #5894).
                    plain_imports.entry(src).or_default().insert(tgt);
                    // The name it binds, beside the aliases: `import pkg`
                    // then `import other as pkg` binds `pkg` twice.
                    if let Some(n) = by_id.get(tgt) {
                        let file = Path::new(s(n, "source_file"));
                        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
                        let bound = if stem == "__init__" {
                            file.parent()
                                .and_then(Path::file_name)
                                .map(|d| d.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        } else {
                            stem.into_owned()
                        };
                        if !bound.is_empty() {
                            alias_targets
                                .entry((src, pkey(&bound)))
                                .or_default()
                                .insert(tgt);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    // Plain `import x` bindings of modules no parsed file defines (Graphify
    // 6868fff and 33edd89). Each binding keeps every target so a receiver two
    // imports answer to stays ambiguous.
    let mut external: BTreeMap<&'a str, BTreeMap<&'a str, Vec<&'a str>>> = BTreeMap::new();
    for e in edges {
        if e.rec_get("relation").and_then(Value::as_str) != Some("imports")
            || e.rec_get("_python_plain_import") != Some(&Value::Bool(true))
        {
            continue;
        }
        let (Some(src), Some(target)) = (
            e.rec_get("source").and_then(Value::as_str),
            e.rec_get("target").and_then(Value::as_str),
        ) else {
            continue;
        };
        if by_id.contains_key(target) || children.contains_key(target) || files.contains_key(target)
        {
            continue;
        }
        let alias = e.rec_get("local_alias").unwrap_or(&Value::Null);
        let binding = if crate::build::truthy(alias) {
            alias.as_str()
        } else {
            Some(target)
        };
        if let Some(binding) = binding {
            external
                .entry(src)
                .or_default()
                .entry(binding)
                .or_default()
                .push(target);
        }
    }
    // The method `callee` of `class` (by `_key()`), if any. The key folds
    // case and drops `_`, so `run()` and `_run()` of one class share it;
    // among several, the one named exactly `callee` is the target, and none
    // or two of them is no edge (Graphify 0.9.96, as #4577's module arm).
    let method_of = |class: &'a str, callee: &str| -> Option<&'a str> {
        let key = keys.find(callee)?;
        let hits = methods.get(&(class, key))?;
        if hits.len() == 1 {
            return Some(hits[0]);
        }
        let mut exact = hits.iter().copied().filter(|m| {
            by_id.get(m).is_some_and(|n| {
                let label = s(n, "label").trim().trim_start_matches('.');
                label.strip_suffix("()").unwrap_or(label) == callee
            })
        });
        match (exact.next(), exact.next()) {
            (Some(one), None) => Some(one),
            _ => None,
        }
    };
    // Climb `contains` / `method` parents to the top, which is the file: a
    // nested function's `contains` parent is its enclosing function (#4227).
    let file_node = |nid: &'a str| -> Option<&'a str> {
        let mut seen = FxHashSet::default();
        let mut parent: Option<&'a str> = None;
        let mut nid = nid;
        while !nid.is_empty() && seen.insert(nid) {
            let Some(&up) = files
                .get(nid)
                .filter(|up| !up.is_empty())
                .or_else(|| method_class.get(nid).filter(|up| !up.is_empty()))
            else {
                return parent;
            };
            parent = Some(up);
            nid = up;
        }
        None
    };
    let mut bases_of: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    for (src, tgt) in inherits {
        let (src, tgt) = (&**src, &**tgt);
        let bases = bases_of.entry(src).or_default();
        if !bases.contains(&tgt) {
            bases.push(tgt);
        }
    }
    // `self.m()` / `cls.m()` / `super().m()` whose `m` lives on a base class
    // in another file: a single-inheritance chain only, the caller's own base
    // defined in or imported by its file; the first class owning `m` wins.
    let inherited_method = |caller: &'a str, callee: &str, skip_own: bool| -> Option<&'a str> {
        let mut cls = method_class.get(caller).copied();
        let mut seen = FxHashSet::default();
        let mut first_hop = true;
        let mut skip_own = skip_own;
        while let Some(current) = cls.filter(|c| {
            !c.is_empty()
                && !seen.contains(c)
                && seen.len() < crate::extractors::engine::MAX_ANCESTORS
        }) {
            seen.insert(current);
            if !skip_own && let Some(hit) = method_of(current, callee).filter(|h| !h.is_empty()) {
                return Some(hit);
            }
            skip_own = false;
            if by_id
                .get(current)
                .is_some_and(|n| n["metadata"].get("python_opaque_bases").is_some_and(truthy))
            {
                return None;
            }
            let bases = bases_of.get(current).map(Vec::as_slice).unwrap_or_default();
            let [base] = bases else {
                return None;
            };
            let base = *base;
            if base == current {
                return None;
            }
            let (cls_file, base_file) = (file_node(current), file_node(base));
            let (Some(cls_file), Some(base_file)) = (cls_file, base_file) else {
                return None;
            };
            if !by_id
                .get(base)
                .is_some_and(|n| n.get("source_file").is_some_and(truthy))
            {
                return None;
            }
            if first_hop {
                let imported = imports.get(cls_file);
                if !(base_file == cls_file
                    || imported.is_some_and(|i| i.contains(base) || i.contains(base_file)))
                {
                    return None;
                }
            }
            first_hop = false;
            cls = Some(base);
        }
        None
    };
    // pytest fixture nodes by name, with their repo-relative file: stamped on
    // re-extracted files, already relative on an unchanged file's node.
    let mut fixture_files: FxHashMap<String, String> = FxHashMap::default();
    for r in per {
        if let Some(located) = r.key("_python_fixture_files").and_then(Value::as_object) {
            for (id, file) in located {
                fixture_files.insert(id.clone(), string(file));
            }
        }
    }
    let mut fixtures_by_name: FxHashMap<String, Vec<(String, &'a Value)>> = FxHashMap::default();
    let mut fixture_nodes = by_id
        .values()
        .copied()
        .filter(|n| {
            n.get("_py_fixture").is_some_and(truthy) && n.get("source_file").is_some_and(truthy)
        })
        .collect::<Vec<_>>();
    // `all_nodes` order: the by-id table has one node per id.
    fixture_nodes.sort_by_key(|n| s(n, "id"));
    for n in fixture_nodes {
        let file = fixture_files
            .get(s(n, "id"))
            .cloned()
            .unwrap_or_else(|| s(n, "source_file").replace('\\', "/"));
        let name = py_strip(s(n, "label")).trim_start_matches('.');
        let name = name.strip_suffix("()").unwrap_or(name).to_string();
        fixtures_by_name.entry(name).or_default().push((file, n));
    }
    // `_nearest_fixture`: pytest's order, nearest first; two definitions in
    // one place are ambiguous.
    let nearest_fixture = |test_file: &str, name: &str| -> Option<&'a Value> {
        let candidates = fixtures_by_name.get(name)?;
        if test_file.is_empty() {
            return None;
        }
        let at = |file: &str| {
            candidates
                .iter()
                .filter(|(w, _)| w == file)
                .map(|(_, n)| *n)
                .collect::<Vec<_>>()
        };
        let mut here = at(test_file);
        let mut directory = test_file.to_string();
        while here.is_empty() {
            let parent = match directory.rfind('/') {
                Some(0) => "/".to_string(),
                Some(i) => directory[..i].to_string(),
                None => String::new(),
            };
            if parent == directory {
                return None;
            }
            directory = parent;
            let conftest = if directory.is_empty() {
                "conftest.py".to_string()
            } else if directory.ends_with('/') {
                format!("{directory}conftest.py")
            } else {
                format!("{directory}/conftest.py")
            };
            here = at(&conftest);
            if directory.is_empty() {
                break;
            }
        }
        (here.len() == 1).then(|| here[0])
    };
    let mut seen: Seen<&'a str> = pairs(edges, false);
    // Only an edge saying the caller reaches the target pre-empts a
    // dispatch-table value; an `imports` edge to it does not (Graphify
    // 0.9.99, #1566).
    let mut call_like: FxHashSet<(&'a str, &'a str)> = edges
        .iter()
        .filter(|e| matches!(rs(*e, "relation"), "calls" | "indirect_call"))
        .map(|e| (rs(e, "source"), rs(e, "target")))
        .collect();
    let mut added = vec![];
    // The first call-like edge of each (caller, target, indirect), for the
    // sites of repeated calls (Graphify 0.9.130, #5969).
    let mut call_edges: FxHashMap<(&'a str, &'a str, bool), std::result::Result<usize, usize>> =
        FxHashMap::default();
    for (i, e) in edges.iter().enumerate() {
        let relation = rs(e, "relation");
        if matches!(relation, "calls" | "indirect_call") {
            call_edges
                .entry((
                    rs(e, "source"),
                    rs(e, "target"),
                    relation == "indirect_call",
                ))
                .or_insert(Ok(i));
        }
    }
    let mut repeat_sites = crate::build::RepeatSites::new();
    // The targets each exact Python call site resolved to, recorded before
    // the pair dedupe, for the factory receivers (Graphify 0.9.96).
    let resolved_sites: RefCell<FxHashMap<(&'a str, CallSite), BTreeSet<&'a str>>> =
        RefCell::default();
    // `_emit_call`: an attribute read only runs a property getter, and only
    // the one it spells (`_key()` folds `_items` into `items`), as a
    // `references` edge; INFERRED for the typed-receiver arms.
    let mut emit_call =
        |raw: &'a P::R, target: Option<&'a str>, inferred_call: bool, added: &mut Vec<Value>| {
            let caller = rs(raw, "caller_nid");
            let Some(target) = target.filter(|t| !t.is_empty() && *t != caller) else {
                return;
            };
            // Python callers bind Python definitions only; stubs and
            // external modules carry no file (Graphify 0.9.96).
            let target_file = by_id.get(target).map_or("", |n| s(n, "source_file"));
            if !target_file.is_empty() && !is_python_file(target_file) {
                return;
            }
            if raw.rec_get("indirect").is_some_and(truthy) {
                // `module.func` in a dispatch table is referenced, not invoked:
                // an INFERRED `indirect_call`, only to a real callable, never a
                // class used as a value (Graphify 0.9.99, #1566, #2137).
                let node = by_id.get(target).copied().unwrap_or(&Value::Null);
                if call_like.contains(&(caller, target)) {
                    if let Some(&at) = call_edges.get(&(caller, target, true)) {
                        repeat_sites.push((at, repeat_site(raw, true)));
                    }
                    return;
                }
                if !node.get("_callable").is_some_and(truthy)
                    || node.get("_callable_class").is_some_and(truthy)
                {
                    return;
                }
                call_like.insert((caller, target));
                seen.insert(caller, target);
                call_edges.insert((caller, target, true), Err(added.len()));
                let context = rs(raw, "context");
                let context = if context.is_empty() {
                    "collection"
                } else {
                    context
                };
                let location = raw.rec_get("source_location").cloned();
                added.push(json!({
                    "source": caller,
                    "target": target,
                    "relation": "indirect_call",
                    "context": context,
                    "confidence": "INFERRED",
                    "confidence_score": 0.85,
                    "source_file": rs(raw, "source_file"),
                    "source_location": location.unwrap_or(Value::Null),
                    "weight": 1.0,
                }));
                return;
            }
            let attr_read = raw.rec_get("_python_attr_read").is_some_and(truthy);
            if attr_read {
                let node = by_id.get(target).copied().unwrap_or(&Value::Null);
                let label = py_strip(s(node, "label")).trim_start_matches('.');
                let label = label.strip_suffix("()").unwrap_or(label);
                if !node.get("_py_property").is_some_and(truthy) || label != rs(raw, "callee") {
                    return;
                }
            } else if let Some(site) = call_site(raw.rec_get("_python_call_site")) {
                // The precise producer, before the pair dedupe: a same-line
                // argument call never stands in for the assigned factory.
                resolved_sites
                    .borrow_mut()
                    .entry((caller, site))
                    .or_default()
                    .insert(target);
            }
            if seen.contains(caller, target) {
                if !attr_read && let Some(&at) = call_edges.get(&(caller, target, false)) {
                    repeat_sites.push((at, repeat_site(raw, inferred_call)));
                }
                return;
            }
            seen.insert(caller, target);
            if !attr_read {
                call_like.insert((caller, target));
                call_edges.insert((caller, target, false), Err(added.len()));
            }
            added.push(json!({
                "source": caller,
                "target": target,
                "relation": if attr_read { "references" } else { "calls" },
                "context": if attr_read { "property_read" } else { "call" },
                "confidence": if inferred_call { "INFERRED" } else { "EXTRACTED" },
                "confidence_score": if inferred_call { 0.85 } else { 1.0 },
                "source_file": rs(raw, "source_file"),
                "source_location": raw.rec_get("source_location").cloned().unwrap_or(Value::Null),
                "weight": 1.0,
            }));
        };
    // `_typed_receiver_class` (Graphify 0.9.129, #5927): the one class named
    // `receiver_type` that the caller's file defines, imports by name, or
    // reaches through a module it imports (#2553); with `exact_label`, only
    // a class spelled exactly so.
    let typed_receiver_class = |caller: &'a str, receiver_type: &str, exact_label: bool| {
        let typed = classes
            .get(pkey(receiver_type).as_str())
            .map(|c| {
                c.iter()
                    .copied()
                    .filter(|id| {
                        !exact_label
                            || by_id
                                .get(id)
                                .is_some_and(|n| s(n, "label") == receiver_type)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let [class] = typed[..] else {
            return None;
        };
        let caller_file = file_node(caller)?;
        let imported = imports.get(caller_file);
        let class_file = file_node(class);
        (class_file == Some(caller_file)
            || imported
                .is_some_and(|i| i.contains(class) || class_file.is_some_and(|f| i.contains(f))))
        .then_some(class)
    };
    // `_module_holds` (Graphify 0.9.129, #5927): whether `from module import
    // Cls` in a function can mean `class`: the module is the class's own
    // file or a package around it. A relative import never leaves the
    // corpus, so only the dotted part is compared.
    let module_holds = |module: &str, class: &str| {
        let wanted: Vec<&str> = module.split('.').filter(|p| !p.is_empty()).collect();
        let sf = by_id.get(class).map_or("", |n| s(n, "source_file"));
        let stem = sf.rsplit_once('.').map_or("", |(head, _)| head);
        let path: Vec<&str> = stem.split(['\\', '/']).collect();
        wanted.len() <= path.len()
            && (0..=path.len() - wanted.len()).any(|i| path[i..i + wanted.len()] == wanted[..])
    };
    let mut factory_receivers = vec![];
    // Dispatch-table values go last, so a direct call to the same target
    // claims the pair as `calls` (Graphify 0.9.99); each half keeps its order.
    let is_indirect = |raw: &&'a P::R| raw.rec_get("indirect").is_some_and(truthy);
    let ordered = raw_calls_of(per)
        .filter(|r| !is_indirect(r))
        .chain(raw_calls_of(per).filter(is_indirect));
    for raw in ordered {
        // The receiver is bound by an ambiguous absolute import (#3729).
        if raw.rec_get("_ambiguous_python_import").is_some_and(truthy)
            || raw.rec_get("is_member_call") != Some(&Value::Bool(true))
            // Python callers only; other languages bind their member calls
            // in their own passes (Graphify 0.9.96).
            || !is_python_file(rs(raw, "source_file"))
        {
            continue;
        }
        let (receiver, callee, caller) = (
            rs(raw, "receiver"),
            rs(raw, "callee"),
            rs(raw, "caller_nid"),
        );
        // A dispatch-table `module.func` takes the module arm only.
        let indirect = raw.rec_get("indirect").is_some_and(truthy);
        if indirect
            && (receiver.is_empty() || callee.is_empty() || caller.is_empty() || upper(receiver))
        {
            continue;
        }
        if !indirect
            && matches!(receiver, "self" | "cls" | "super")
            && !callee.is_empty()
            && !caller.is_empty()
            && !raw.rec_get("_python_super_args").is_some_and(truthy)
            && let Some(target) = inherited_method(caller, callee, receiver == "super")
        {
            // Same rule as the in-file base walk, across files.
            emit_call(raw, Some(target), false, &mut added);
            continue;
        }
        let attr_type = rs(raw, "_python_self_attr_type");
        if !attr_type.is_empty() && !callee.is_empty() && !caller.is_empty() && !indirect {
            // `self.X.m()` with X bound to one class (#2860): a unique class
            // the caller's own file defines or imports, owning `m`.
            let class = classes
                .get(pkey(attr_type).as_str())
                .filter(|c| c.len() == 1);
            let caller_file = method_class.get(caller).and_then(|owner| files.get(owner));
            if let (Some(class), Some(caller_file)) = (class, caller_file) {
                let class = *class.iter().next().unwrap();
                if files.get(class) == Some(caller_file)
                    || imports.get(caller_file).is_some_and(|i| i.contains(class))
                {
                    emit_call(raw, method_of(class, callee), true, &mut added);
                }
            }
            continue;
        }
        let ctor_type = rs(raw, "_python_ctor_receiver");
        if !ctor_type.is_empty()
            && receiver.is_empty()
            && !callee.is_empty()
            && !caller.is_empty()
            && !indirect
        {
            // `Cls().m()` / `mod.Cls().m()`: the receiver is a fresh instance
            // of the class its constructor names, typed and gated as the local
            // bound by `obj = Cls()` is in the typed-receiver arm below
            // (Graphify 0.9.129, #5927).
            let ctor_module = rs(raw, "_python_ctor_module");
            if let Some(class) = typed_receiver_class(caller, ctor_type, false)
                && (ctor_module.is_empty() || module_holds(ctor_module, class))
            {
                emit_call(raw, method_of(class, callee), true, &mut added);
            }
            continue;
        }
        let dotted = rs(raw, "_python_dotted_receiver");
        if !dotted.is_empty()
            && receiver.is_empty()
            && !callee.is_empty()
            && !caller.is_empty()
            && !indirect
        {
            // Dotted module arm: `pkg.sub.f()` after an unaliased `import
            // pkg.sub` in the caller's file, the root name bound by nothing
            // but module-level imports; anything else fails closed (Graphify
            // 0.9.132, #6168).
            let caller_file = file_node(caller);
            let mods = caller_file
                .and_then(|f| dotted_imports.get(f))
                .and_then(|m| m.get(dotted))
                .into_iter()
                .flatten()
                .copied()
                .filter(|t| {
                    (children.contains_key(t) || reexports.contains_key(t))
                        && !files.contains_key(t)
                })
                .collect::<Vec<_>>();
            // `import x.y as pkg` also binds `pkg`, to some other module.
            // Only the caller's file's aliases are read, and only for a
            // module it imports: `self.x.y()` is spelled like one too.
            let root_aliased = || {
                let root = pkey(dotted.split('.').next().unwrap_or(""));
                caller_file.is_some_and(|f| {
                    aliases
                        .range((f, "")..)
                        .take_while(|((src, _), _)| *src == f)
                        .any(|(_, alias)| *alias == root)
                })
            };
            if raw.rec_get("_python_receiver_shadowed") == Some(&Value::Bool(false))
                && mods.len() == 1
                && !root_aliased()
            {
                // The one definition `callee` names in the module (`_module_member`).
                let found = children
                    .get(mods[0])
                    .and_then(|m| m.get(pkey(callee).as_str()))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let found = if found.len() > 1 {
                    children_exact
                        .get(&(mods[0], callee))
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                } else {
                    found
                };
                let reexported: Option<Vec<&'a str>> = reexports
                    .get(mods[0])
                    .and_then(|names| names.get(callee))
                    .filter(|t| !t.is_empty())
                    .map(|targets| {
                        targets
                            .iter()
                            .copied()
                            .filter(|t| by_id.contains_key(t))
                            .collect()
                    });
                let found = reexported.as_deref().unwrap_or(found);
                emit_call(raw, (found.len() == 1).then(|| found[0]), false, &mut added);
            }
            continue;
        }
        if receiver.is_empty() || callee.is_empty() || caller.is_empty() {
            continue;
        }
        if raw.rec_get("_python_receiver_factory").is_some() {
            factory_receivers.push(raw);
            continue;
        }
        // An external module has no parsed member definition: the extractor's
        // present-false lexical fact and one exact plain import are both
        // needed, so older cached facts and ambiguous bindings fail closed.
        if raw.rec_get("_python_receiver_shadowed") == Some(&Value::Bool(false)) {
            let targets = files
                .get(caller)
                .and_then(|file| external.get(file))
                .and_then(|bindings| bindings.get(receiver));
            match targets.map(Vec::as_slice) {
                Some(&[target]) => {
                    emit_call(raw, Some(target), false, &mut added);
                    continue;
                }
                Some([_, _, ..]) => continue,
                _ => {}
            }
        }
        if raw.rec_get("_python_fixture_param").is_some_and(truthy) {
            // Fixture arm (0.9.92, #4332): `runner.invoke()` in a test whose
            // parameter `runner` is a pytest fixture: the nearest one in pytest's
            // order (the module, then the `conftest.py` of its directory and of
            // each directory above). Its returned class goes through the
            // typed-receiver gate, judged from the fixture's own file.
            if let Some(fixture) = nearest_fixture(rs(raw, "_python_test_file"), receiver)
                && let kind = s(fixture, "_py_fixture")
                && !kind.is_empty()
                && kind != crate::extractors::engine_scope::PYTEST_FIXTURE_UNTYPED
                && let Some(class) = classes.get(pkey(kind).as_str()).filter(|c| c.len() == 1)
                && let Some(fixture_file) = file_node(s(fixture, "id"))
            {
                let class = *class.iter().next().unwrap();
                let imported = imports.get(fixture_file);
                let class_file = file_node(class);
                if class_file == Some(fixture_file)
                    || imported.is_some_and(|i| {
                        i.contains(class) || class_file.is_some_and(|f| i.contains(f))
                    })
                {
                    emit_call(raw, method_of(class, callee), true, &mut added);
                }
            }
            continue;
        }
        let receiver_type = rs(raw, "receiver_type");
        // A module-level instance (`client = Client()`) may be capitalized and
        // binds only a class spelled exactly so (Graphify 0.9.102).
        let module_instance = raw.rec_get("_python_module_instance").is_some_and(truthy);
        if !receiver_type.is_empty() && (!upper(receiver) || module_instance) {
            // A local or parameter typed by an annotation or a constructor
            // binding (#4198), behind the origin gate (#2553): the only class
            // of that name, defined in the caller's file, imported by name,
            // or inside a module the file imports. A typed local is never an
            // imported module, so the module arm is skipped.
            if let Some(class) = typed_receiver_class(caller, receiver_type, module_instance) {
                emit_call(raw, method_of(class, callee), true, &mut added);
            }
            continue;
        }
        if raw.rec_get("_python_receiver_local").is_some_and(truthy) {
            // A parameter or local of the caller (`def load(config):
            // config.get()`) names a value of unknown type, not the imported
            // module or class it shares a name with (Graphify 0.9.133,
            // #6169).
            continue;
        }
        let target = if upper(receiver) {
            classes
                .get(pkey(receiver).as_str())
                .filter(|c| c.len() == 1)
                .and_then(|c| c.first().and_then(|&class| method_of(class, callee)))
        } else {
            // The caller's file through its enclosing scopes: `mod.func()`
            // from a method or a nested function reads its file's imports
            // too (0.9.91, #2447).
            // A module-level dispatch table: the caller is the file.
            let file = file_node(caller).or_else(|| {
                (indirect && imports.contains_key(caller) && !files.contains_key(caller))
                    .then_some(caller)
            });
            let Some(file) = file else {
                continue;
            };
            let rkey = pkey(receiver);
            let mods = imports
                .get(file)
                .into_iter()
                .flatten()
                .filter(|t| {
                    // A `contains` target is a nested def, not a module (#3887).
                    (children.contains_key(*t) || reexports.contains_key(*t))
                        && !files.contains_key(*t)
                        && {
                            let n = by_id.get(*t);
                            let stem = n
                                .map(|n| {
                                    Path::new(s(n, "source_file"))
                                        .file_stem()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned()
                                })
                                .unwrap_or_default();
                            // A package is never bound under the name `__init__`;
                            // `import pkg` binds it under its directory's name
                            // (Graphify 0.9.129, #5894).
                            let package = stem == "__init__";
                            let label = if stem.is_empty() {
                                n.map(|n| s(n, "label")).unwrap_or("").to_string()
                            } else {
                                stem
                            };
                            let package_key = || {
                                n.and_then(|n| Path::new(s(n, "source_file")).parent())
                                    .and_then(Path::file_name)
                                    .map(|d| pkey(&d.to_string_lossy()))
                                    .unwrap_or_default()
                            };
                            (!package && pkey(&label) == rkey)
                                || aliases.get(&(file, **t)) == Some(&rkey)
                                || (package
                                    && plain_imports.get(file).is_some_and(|p| p.contains(*t))
                                    && package_key() == rkey)
                        }
                })
                .collect::<Vec<_>>();
            if mods.len() != 1 {
                continue;
            }
            let found = children
                .get(mods[0])
                .and_then(|m| m.get(pkey(callee).as_str()))
                .map(Vec::as_slice)
                .unwrap_or_default();
            // The key folds case and drops `_`; Python names are exact, so
            // among several the one named exactly `callee` is the target.
            let found = if found.len() > 1 {
                children_exact
                    .get(&(mods[0], callee))
                    .map(Vec::as_slice)
                    .unwrap_or_default()
            } else {
                found
            };
            // A name __init__.py leaves bound to an import beats its own
            // definitions: one of that name was rebound by the import, any
            // other matched only by the folded key (#6030).
            let reexported: Vec<&'a str> = reexports
                .get(mods[0])
                .and_then(|names| names.get(callee))
                .map(|targets| {
                    targets
                        .iter()
                        .copied()
                        .filter(|t| by_id.contains_key(t))
                        .collect()
                })
                .unwrap_or_default();
            let via_reexport = reexports
                .get(mods[0])
                .and_then(|names| names.get(callee))
                .is_some_and(|t| !t.is_empty());
            // Graphicle: a receiver a local or parameter shadows, or an alias
            // two imports bind, is not the package (upstream binds both
            // through the re-export). `_python_receiver_shadowed` is not
            // that: it is also true in a file with a star import, a `global`
            // statement or a syntax error, and for a function-local import.
            if via_reexport
                && (raw.rec_get("_python_receiver_rebound") == Some(&Value::Bool(true))
                    || alias_targets
                        .get(&(file, rkey.clone()))
                        .is_some_and(|t| t.len() > 1))
            {
                continue;
            }
            let found = if via_reexport { &reexported[..] } else { found };
            (found.len() == 1).then(|| found[0])
        };
        emit_call(raw, target, false, &mut added);
    }
    // A local bound to a uniquely resolved method call takes that method's
    // scalar return annotation (Graphify 0.9.96): the method carries
    // `_py_return_type` (the AST named one class) and its `return_type`
    // references name exactly one Python class. Union, container and unknown
    // returns name no single class; rebinding was rejected by the extractor.
    let mut return_classes: FxHashMap<&'a str, BTreeSet<&'a str>> = FxHashMap::default();
    for e in edges {
        if rs(e, "relation") == "references"
            && rs(e, "context") == "return_type"
            && by_id
                .get(rs(e, "source"))
                .is_some_and(|n| n.get("_py_return_type").is_some_and(truthy))
        {
            return_classes
                .entry(rs(e, "source"))
                .or_default()
                .insert(rs(e, "target"));
        }
    }
    let class_ids = classes
        .values()
        .flatten()
        .copied()
        .collect::<FxHashSet<_>>();
    let factory_targets = {
        let sites = resolved_sites.borrow();
        factory_receivers
            .into_iter()
            .filter_map(|raw| {
                let site = call_site(raw.rec_get("_python_receiver_factory"))?;
                let producers = sites.get(&(rs(raw, "caller_nid"), site))?;
                let [producer] = producers.iter().collect::<Vec<_>>()[..] else {
                    return None;
                };
                let classes = return_classes.get(producer)?;
                let [&class] = classes.iter().collect::<Vec<_>>()[..] else {
                    return None;
                };
                class_ids
                    .contains(class)
                    .then(|| (raw, method_of(class, rs(raw, "callee"))))
            })
            .collect::<Vec<_>>()
    };
    for (raw, target) in factory_targets {
        emit_call(raw, target, true, &mut added);
    }
    (added, repeat_sites)
}
/// The `[start, end]` byte span of a Python call (`_python_call_site`,
/// `_python_receiver_factory`, Graphify 0.9.96).
type CallSite = (u64, u64);
fn call_site(value: Option<&Value>) -> Option<CallSite> {
    match value?.as_array()?.as_slice() {
        [start, end] => Some((start.as_u64()?, end.as_u64()?)),
        _ => None,
    }
}
/// The package a Kotlin file declares, as written, from its text: the first
/// statement after a script's first line, comments and file annotations.
fn kotlin_text_package(text: &str) -> &str {
    let mut rest = text.trim_start_matches('\u{feff}');
    if rest.starts_with("#!") {
        rest = rest.split_once('\n').map_or("", |(_, rest)| rest);
    }
    loop {
        rest = rest.trim_start();
        if rest.starts_with("//") {
            rest = rest.split_once('\n').map_or("", |(_, rest)| rest);
        } else if rest.starts_with("/*") {
            rest = after_block_comment(rest);
        } else if rest.starts_with('@') {
            rest = after_annotation(rest);
        } else {
            break;
        }
    }
    let Some(name) = rest
        .strip_prefix("package")
        .filter(|name| name.starts_with(char::is_whitespace))
    else {
        return "";
    };
    let line = name.trim_start().split(['\n', '\r', ';']).next();
    let line = line.unwrap_or("");
    let end = [line.find("//"), line.find("/*")]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(line.len());
    line[..end].trim()
}
/// What follows the block comment `text` starts with; Kotlin comments nest.
fn after_block_comment(text: &str) -> &str {
    let (bytes, mut at, mut depth) = (text.as_bytes(), 0, 0usize);
    while at + 1 < bytes.len() {
        match &bytes[at..at + 2] {
            b"/*" => {
                depth += 1;
                at += 2;
            }
            b"*/" => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return &text[at..];
                }
            }
            _ => at += 1,
        }
    }
    ""
}
/// What follows the annotation `text` starts with: `@file:JvmName("A")` or
/// `@file:[A B("x")]`, whose brackets and strings can hold anything.
fn after_annotation(text: &str) -> &str {
    let (bytes, mut at, mut depth) = (text.as_bytes(), 0, 0usize);
    while at < bytes.len() {
        match bytes[at] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b'"' if text[at..].starts_with("\"\"\"") => {
                let Some(end) = text[at + 3..].find("\"\"\"") else {
                    return "";
                };
                at += end + 5;
            }
            b'"' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'/' if text[at..].starts_with("/*") => {
                at = text.len() - after_block_comment(&text[at..]).len();
                continue;
            }
            byte if depth == 0 && byte.is_ascii_whitespace() => return &text[at..],
            _ => {}
        }
        at += 1;
    }
    ""
}
/// `_resolve_jvm_references` (Graphify 0.9.100, #4874): Java and Kotlin share
/// one package and type namespace. Index the sourced type nodes of both by
/// fully qualified name, and repoint an `imports`, `inherits`, `extends`,
/// `implements` or `references` edge of a JVM file when its written FQN (or
/// its simple name through the file's imports or package) names exactly one.
/// A bare import with no target node keeps its file-level edge and gains the
/// class edge. Runs before the Kotlin import pass and call evidence.
///
/// `context` holds an incremental run's unchanged nodes (read only): their
/// types are indexed too, or a supertype in an unchanged file would never
/// resolve and a bare Kotlin supertype would keep the extractor's
/// provisional `implements` (Graphify 0.9.133, #6201).
pub fn jvm_references<P: PerFile>(
    per: &[P],
    paths: &[std::path::PathBuf],
    nodes: &[Value],
    edges: &mut Vec<Value>,
    context: &[Value],
    root: &Path,
) {
    static PACKAGE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?m)^\s*package\s+([\w.]+)\s*;").unwrap());
    static IMPORT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^\s*import\s+(?:static\s+)?([\w.]+)\s*;").unwrap()
    });
    fn set(imports: &mut Vec<(String, String)>, simple: &str, fqn: &str) {
        match imports.iter_mut().find(|(s, _)| s == simple) {
            Some(entry) => entry.1 = fqn.to_string(),
            None => imports.push((simple.to_string(), fqn.to_string())),
        }
    }
    let mut packages: FxHashMap<String, String> = FxHashMap::default();
    let mut imports: FxHashMap<String, Vec<(String, String)>> = FxHashMap::default();
    let mut kotlin_files: FxHashSet<String> = FxHashSet::default();
    for (path, r) in paths.iter().zip(per) {
        let suffix = crate::rcfile::effective_suffix(path).to_lowercase();
        let kotlin = suffix == ".kt" || suffix == ".kts";
        if !kotlin && suffix != ".java" {
            continue;
        }
        let source_file = r
            .nodes()
            .into_iter()
            .flatten()
            .map(|n| rs(n, "source_file"))
            .find(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let mut file_imports = vec![];
        let package = if kotlin {
            kotlin_files.insert(source_file.clone());
            r.key("kotlin_package")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            let text = crate::extractors::base::read_source_text(path, false).unwrap_or_default();
            for m in IMPORT.captures_iter(&text) {
                let body = m[1].trim();
                if body.ends_with(".*") || !body.contains('.') {
                    continue;
                }
                let simple = body.rsplit('.').next().unwrap_or("");
                if simple.chars().next().is_some_and(char::is_uppercase) {
                    set(&mut file_imports, simple, body);
                }
            }
            PACKAGE
                .captures(&text)
                .map(|m| m[1].to_string())
                .unwrap_or_default()
        };
        packages.insert(source_file.clone(), package);
        imports.insert(source_file, file_imports);
    }
    if packages.is_empty() {
        strip_kotlin_supertypes(edges);
        return;
    }
    // A Kotlin file's imports are its `imports` edges with a written FQN.
    for e in edges.iter() {
        let sf = s(e, "source_file");
        if s(e, "relation") != "imports" || !kotlin_files.contains(sf) {
            continue;
        }
        let fqn = s(&e["metadata"], "target_fqn");
        // `import p.Other as Parent` binds `Parent` (Graphify 0.9.131,
        // #6110).
        let alias = s(&e["metadata"], "alias");
        if !fqn.is_empty()
            && let Some(file_imports) = imports.get_mut(sf)
        {
            let simple = if alias.is_empty() {
                fqn.rsplit('.').next().unwrap_or("")
            } else {
                alias
            };
            set(file_imports, simple, fqn);
        }
    }
    let mut by_fqn: FxHashMap<String, Vec<&str>> = FxHashMap::default();
    for n in nodes {
        let Some(package) = packages.get(s(n, "source_file")) else {
            continue;
        };
        let label = s(n, "label").trim();
        if label.is_empty() || !crate::extractors::resolution::is_type_like_definition(n) {
            continue;
        }
        let fqn = if package.is_empty() {
            label.to_string()
        } else {
            format!("{package}.{label}")
        };
        by_fqn.entry(fqn).or_default().push(s(n, "id"));
    }
    let mut context_types: Vec<&Value> = vec![];
    let mut context_packages: FxHashMap<&str, String> = FxHashMap::default();
    for n in context {
        let sf = s(n, "source_file");
        if s(n, "id").is_empty()
            || !matches!(
                crate::rcfile::effective_suffix(sf).to_lowercase().as_str(),
                ".java" | ".kt" | ".kts"
            )
            || !is_type_like_definition(n)
        {
            continue;
        }
        let package = context_packages.entry(sf).or_insert_with(|| {
            // Joined to the root unless it is absolute; a path on another
            // machine is refused by the reader.
            // Read as a full build reads it: upstream's one pattern for both
            // languages takes a line of a comment for the package.
            let text = crate::extractors::base::read_source_text(&root.join(sf), false)
                .unwrap_or_default();
            if crate::rcfile::effective_suffix(sf).to_lowercase() == ".java" {
                PACKAGE
                    .captures(&text)
                    .map(|m| m[1].to_string())
                    .unwrap_or_default()
            } else {
                kotlin_text_package(&text).to_string()
            }
        });
        let label = s(n, "label").trim();
        let fqn = if package.is_empty() {
            label.to_string()
        } else {
            format!("{package}.{label}")
        };
        by_fqn.entry(fqn).or_default().push(s(n, "id"));
        context_types.push(n);
    }
    if by_fqn.is_empty() {
        strip_kotlin_supertypes(edges);
        return;
    }
    // A fresh node wins over an unchanged one of its id.
    let by_id = context_types
        .into_iter()
        .chain(nodes)
        .filter(|n| !s(n, "id").is_empty())
        .map(|n| (s(n, "id"), n))
        .collect::<FxHashMap<_, _>>();
    let mut added = vec![];
    for e in edges.iter_mut() {
        if !matches!(
            s(e, "relation"),
            "imports" | "inherits" | "extends" | "implements" | "references"
        ) {
            continue;
        }
        let sf = s(e, "source_file").to_string();
        if !matches!(
            crate::rcfile::effective_suffix(&sf).to_lowercase().as_str(),
            ".java" | ".kt" | ".kts"
        ) {
            continue;
        }
        let target = s(e, "target").to_string();
        if target.is_empty() {
            continue;
        }
        let target_node = by_id.get(target.as_str()).copied();
        let mut fqn = s(&e["metadata"], "target_fqn").to_string();
        // A bare Kotlin supertype keeps its written name until this index
        // can tell a class from an interface (Graphify 0.9.131, #6110).
        let supertype = e
            .as_object_mut()
            .and_then(|m| m.shift_remove("_kotlin_supertype"))
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|v| !v.is_empty());
        if let Some(written) = &supertype {
            if written.contains('.') {
                fqn = written.clone();
            } else {
                let package = packages.get(&sf).map_or("", String::as_str);
                let local = if package.is_empty() {
                    written.clone()
                } else {
                    format!("{package}.{written}")
                };
                fqn = imports
                    .get(&sf)
                    .and_then(|file| file.iter().find(|(name, _)| name == written))
                    .map_or(local, |(_, fqn)| fqn.clone());
            }
        }
        if fqn.is_empty() {
            let label = target_node.map_or("", |n| s(n, "label"));
            let sourced = target_node.is_some_and(|n| truthy(&n["source_file"]));
            let file_imports = imports.get(&sf).map(Vec::as_slice).unwrap_or_default();
            let mut simple = String::new();
            if target_node.is_some() && !sourced && label.contains('.') {
                fqn = label.to_string();
            } else if !label.is_empty() && !sourced {
                simple = label.to_string();
            } else if let Some((name, _)) = file_imports
                .iter()
                .find(|(name, _)| crate::ids::make_id([name.as_str()]) == target)
            {
                simple = name.clone();
            }
            if fqn.is_empty() && !simple.is_empty() {
                fqn = match file_imports.iter().find(|(name, _)| *name == simple) {
                    Some((_, written)) => written.clone(),
                    None => match packages.get(&sf).filter(|p| !p.is_empty()) {
                        Some(package) => format!("{package}.{simple}"),
                        None => simple,
                    },
                };
            }
        }
        let Some([candidate]) = by_fqn.get(&fqn).map(Vec::as_slice) else {
            continue;
        };
        if supertype.is_some()
            && by_id
                .get(candidate)
                .is_some_and(|n| n["_kotlin_class"] == true)
        {
            e["relation"] = json!("inherits");
        }
        if *candidate == target {
            continue;
        }
        if s(e, "relation") == "imports" && target_node.is_none() {
            let mut resolved = e.clone();
            resolved["target"] = json!(candidate);
            added.push(resolved);
        } else {
            e["target"] = json!(candidate);
        }
    }
    edges.extend(added);
}
/// Drop the `_kotlin_supertype` stamps when no JVM index reads them.
fn strip_kotlin_supertypes(edges: &mut [Value]) {
    for e in edges {
        if let Some(m) = e.as_object_mut() {
            m.shift_remove("_kotlin_supertype");
        }
    }
}
pub fn kotlin_imports<P: PerFile>(per: &[P], nodes: &[&Value], edges: &mut [Value]) {
    let mut symbols: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for r in per {
        let pkg = r
            .key("kotlin_package")
            .and_then(Value::as_str)
            .unwrap_or("");
        if pkg.is_empty() {
            continue;
        }
        for n in r.nodes().into_iter().flatten() {
            let label = rs(n, "label");
            if !rs(n, "source_file").is_empty()
                && rs(n, "type") != "namespace"
                && !label.is_empty()
                && !label.starts_with('.')
            {
                symbols
                    .entry((pkg.into(), label.trim_matches(['(', ')']).into()))
                    .or_default()
                    .insert(rs(n, "id").into());
            }
        }
    }
    // A Kotlin declaration carries its package and nested type path
    // (Graphify 0.9.110, #5185), so `import p.Outer.Inner` names it.
    for &n in nodes {
        let label = s(n, "label");
        let package = s(&n["metadata"], "namespace");
        if [".kt", ".kts"]
            .iter()
            .any(|suf| s(n, "source_file").ends_with(suf))
            && !package.is_empty()
            && !label.is_empty()
            && !label.starts_with('.')
            && s(n, "type") != "namespace"
        {
            let key = n["metadata"]
                .get("type_path")
                .and_then(Value::as_str)
                .map_or_else(
                    || label.trim_matches(['(', ')']).to_string(),
                    str::to_string,
                );
            symbols
                .entry((package.into(), key))
                .or_default()
                .insert(s(n, "id").into());
        }
    }
    for e in edges {
        if s(e, "relation") == "imports"
            && [".kt", ".kts"]
                .iter()
                .any(|suf| s(e, "source_file").ends_with(suf))
            && let Some((pkg, name)) = s(&e["metadata"], "target_fqn").rsplit_once('.')
            && !pkg.is_empty()
            && !name.is_empty()
            && let Some(c) = symbols
                .get(&(pkg.into(), name.into()))
                .filter(|c| c.len() == 1)
            && let Some(id) = c.iter().next()
        {
            e["target"] = json!(id);
        }
    }
}
pub fn elixir_imports<E: Rec>(nodes: &[Value], edges: &mut [E]) {
    let ids = nodes.iter().map(|n| s(n, "id")).collect::<BTreeSet<_>>();
    let mut labels: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for n in nodes.iter().filter(|n| n["_elixir_module"] == true) {
        if !s(n, "label").is_empty() {
            labels.entry(make_id([s(n, "label")])).or_default().push(n);
        }
    }
    for e in edges {
        if rs(e, "relation") != "imports"
            || rs(e, "context") != "import"
            || ![".ex", ".exs"]
                .iter()
                .any(|sf| rs(e, "source_file").ends_with(sf))
            || ids.contains(rs(e, "target"))
        {
            continue;
        }
        if let Some(c) = labels.get(rs(e, "target")).filter(|c| c.len() == 1)
            && s(c[0], "source_file") != rs(e, "source_file")
        {
            e.rec_set("target", c[0]["id"].clone());
        }
    }
}
pub fn qualified_calls<P: PerFile, E: Rec>(
    lang: &str,
    per: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) {
    let by_id = nodes
        .iter()
        .map(|n| (s(n, "id").to_string(), n))
        .collect::<BTreeMap<_, _>>();
    let mut index: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut types: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut methods: Index = BTreeMap::new();
    let mut contains: Index = BTreeMap::new();
    let edges_ro: &[E] = edges;
    for e in edges_ro {
        if rs(e, "relation") == "method" {
            methods
                .entry(rs(e, "source").into())
                .or_default()
                .push(rs(e, "target").into());
        } else if rs(e, "relation") == "contains" {
            contains
                .entry(rs(e, "source").into())
                .or_default()
                .push(rs(e, "target").into());
        }
    }
    if lang == "csharp" {
        for n in nodes.iter() {
            let ns = s(&n["metadata"], "namespace");
            let label = s(n, "label").trim_matches(['(', ')']);
            if n["_callable_class"] == true
                && !s(n, "source_file").is_empty()
                && !ns.is_empty()
                && !label.is_empty()
            {
                index
                    .entry((ns.into(), label.into()))
                    .or_default()
                    .push(s(n, "id").into());
            }
        }
    } else {
        for r in per {
            let pkg = r.at("kotlin_package").as_str().unwrap_or("");
            if pkg.is_empty() {
                continue;
            }
            let Some(file) = r.nodes().into_iter().flatten().find(|n| {
                !rs(*n, "source_file").is_empty()
                    && Path::new(rs(*n, "source_file"))
                        .file_name()
                        .and_then(|s| s.to_str())
                        == Some(rs(*n, "label"))
            }) else {
                continue;
            };
            for tgt in contains.get(rs(file, "id")).into_iter().flatten() {
                if let Some(n) = by_id.get(tgt) {
                    let name = s(n, "label").trim_matches(['(', ')']);
                    if s(n, "source_file").is_empty() || name.is_empty() || name.starts_with('.') {
                        continue;
                    }
                    if n["_callable"] == true {
                        index
                            .entry((pkg.into(), name.into()))
                            .or_default()
                            .push(tgt.clone());
                    }
                    if n["_callable_class"] == true {
                        types
                            .entry((pkg.into(), name.into()))
                            .or_default()
                            .push(tgt.clone());
                    }
                }
            }
        }
    }
    let mut seen = pairs(edges_ro, lang == "csharp");
    let mut added = vec![];
    for raw in raw_calls_of(per) {
        let prefix = rs(raw, "qualified_prefix");
        let callee = rs(raw, "callee");
        if rs(raw, "lang") != lang
            || prefix.is_empty()
            || callee.is_empty()
            || rs(raw, "caller_nid").is_empty()
        {
            continue;
        }
        let mut candidates = index
            .get(&(prefix.into(), callee.into()))
            .cloned()
            .unwrap_or_default();
        if lang == "kotlin"
            && !index.keys().any(|k| k.0 == prefix)
            && let Some((pkg, name)) = prefix.rsplit_once('.')
            && let Some(ts) = types
                .get(&(pkg.into(), name.into()))
                .filter(|t| t.len() == 1)
        {
            candidates = methods
                .get(&ts[0])
                .into_iter()
                .flatten()
                .filter(|id| {
                    by_id.get(*id).is_some_and(|n| {
                        s(n, "label").trim_matches(['(', ')']) == format!(".{callee}")
                    })
                })
                .cloned()
                .collect();
        }
        if candidates.len() == 1 {
            emit(&mut added, &mut seen, raw, &candidates[0], "calls", true);
        }
    }
    drop((seen, by_id, index, types, methods, contains));
    append(edges, added);
}
/// Kotlin calls on an enum constant (`Status.OK.log()`,
/// `pkg.Status.OK.log()`): the constant must be one of the enum's `case_of`
/// members, the enum one by its name (or by package and name), and the method
/// one of that enum's (Graphify 0.9.132, #6188).
pub fn kotlin_enum_constant_calls<P: PerFile, E: Rec>(
    per: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) {
    let raw = raw_calls_of(per)
        .filter(|rc| {
            rs(*rc, "lang") == "kotlin"
                && rs(*rc, "qualified_prefix").contains('.')
                && !rs(*rc, "callee").is_empty()
                && !rs(*rc, "caller_nid").is_empty()
        })
        .collect::<Vec<_>>();
    if raw.is_empty() {
        return;
    }
    let by_id = nodes
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<FxHashMap<_, _>>();
    let label = |id: &str| by_id.get(id).map(|n| s(n, "label")).unwrap_or("");
    let mut constants: FxHashSet<(String, String)> = FxHashSet::default();
    let mut enums_by_name: FxHashMap<String, Vec<String>> = FxHashMap::default();
    let mut seen_enums: FxHashSet<String> = FxHashSet::default();
    let mut methods: Index = BTreeMap::new();
    let mut contains: Index = BTreeMap::new();
    let edges_ro: &[E] = edges;
    for e in edges_ro {
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        if src.is_empty() || tgt.is_empty() {
            continue;
        }
        match rs(e, "relation") {
            "case_of" => {
                let tgt_label = label(tgt);
                if tgt_label.is_empty() {
                    continue;
                }
                constants.insert((src.into(), tgt_label.into()));
                if seen_enums.insert(src.into()) {
                    let enum_label = label(src);
                    if !enum_label.is_empty() {
                        enums_by_name
                            .entry(enum_label.into())
                            .or_default()
                            .push(src.into());
                    }
                }
            }
            "method" => methods.entry(src.into()).or_default().push(tgt.into()),
            "contains" => contains.entry(src.into()).or_default().push(tgt.into()),
            _ => {}
        }
    }
    if constants.is_empty() {
        return;
    }
    // package -> enum name -> enum ids declared at a file's top level.
    let mut pkg_enums: FxHashMap<String, FxHashMap<String, Vec<String>>> = FxHashMap::default();
    for r in per {
        let pkg = r.at("kotlin_package").as_str().unwrap_or("");
        if pkg.is_empty() {
            continue;
        }
        let by_name = pkg_enums.entry(pkg.into()).or_default();
        let Some(file) = r.nodes().into_iter().flatten().find(|n| {
            !rs(*n, "source_file").is_empty()
                && Path::new(rs(*n, "source_file"))
                    .file_name()
                    .and_then(|s| s.to_str())
                    == Some(rs(*n, "label"))
        }) else {
            continue;
        };
        for tgt in contains.get(rs(file, "id")).into_iter().flatten() {
            if seen_enums.contains(tgt) {
                let enum_label = label(tgt.as_str());
                if !enum_label.is_empty() {
                    by_name
                        .entry(enum_label.into())
                        .or_default()
                        .push(tgt.clone());
                }
            }
        }
    }
    let mut seen = pairs(edges_ro, false);
    let mut added = vec![];
    for rc in raw {
        let prefix = rs(rc, "qualified_prefix");
        let Some((owner, constant)) = prefix.rsplit_once('.') else {
            continue;
        };
        let candidates = match owner.rsplit_once('.') {
            Some((pkg, type_name)) => pkg_enums.get(pkg).and_then(|m| m.get(type_name)),
            None => enums_by_name.get(owner),
        };
        let matching = candidates
            .into_iter()
            .flatten()
            .filter(|id| constants.contains(&((*id).clone(), constant.to_string())))
            .collect::<Vec<_>>();
        if matching.len() != 1 {
            continue;
        }
        let wanted = format!(".{}", rs(rc, "callee"));
        let found = methods
            .get(matching[0])
            .into_iter()
            .flatten()
            .filter(|m| label(m.as_str()).trim_matches(['(', ')']) == wanted)
            .collect::<Vec<_>>();
        if found.len() != 1 {
            continue;
        }
        emit(&mut added, &mut seen, rc, found[0].as_str(), "calls", true);
    }
    drop(seen);
    append(edges, added);
}
pub fn kotlin_members<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &mut Vec<E>) {
    // The callers whose bare call a callback parameter may hide (Graphify
    // 0.9.133, #6237).
    let callback_callers: FxHashSet<&str> = raw_calls_of(per)
        .filter(|raw| rs(*raw, "lang") == "kotlin" && truthy(at(*raw, "kotlin_callback_inputs")))
        .map(|raw| rs(raw, "caller_nid"))
        .collect();
    let nodes_ro: &[Value] = nodes;
    let by_id = nodes_ro
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<BTreeMap<_, _>>();
    let mut types: Index = BTreeMap::new();
    let mut methods: Index = BTreeMap::new();
    for n in nodes_ro {
        // Any JVM class: a Kotlin call binds a Java method too (Graphify
        // 0.9.100, #4874).
        if n["_callable_class"] == true && family(s(n, "source_file")) == Some("jvm") {
            types
                .entry(s(n, "label").into())
                .or_default()
                .push(s(n, "id").into());
        }
    }
    let edges_ro: &[E] = edges;
    // A method's first owner and each type's supertypes, for `super.m()`
    // (Graphify 0.9.133, #6238); a callback caller's last owner and the
    // calls it already has, by edge index and line.
    let mut owner_of: FxHashMap<&str, &str> = FxHashMap::default();
    let mut bases: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    let mut callback_owners: FxHashMap<&str, &str> = FxHashMap::default();
    let mut local_calls: FxHashMap<(&str, &str), (usize, i64)> = FxHashMap::default();
    let line_of = |location: &str| {
        location
            .get(1..)
            .and_then(|d| d.parse::<i64>().ok())
            .unwrap_or(0)
    };
    for (i, e) in edges_ro.iter().enumerate() {
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        match rs(e, "relation") {
            "method" => {
                methods.entry(src.into()).or_default().push(tgt.into());
                if !src.is_empty() && !tgt.is_empty() {
                    owner_of.entry(tgt).or_insert(src);
                }
                if callback_callers.contains(tgt) {
                    callback_owners.insert(tgt, src);
                }
            }
            "inherits" | "implements" | crate::watch::CONTEXT_IMPLEMENTS
                if !src.is_empty() && !tgt.is_empty() =>
            {
                bases.entry(src).or_default().push(tgt);
            }
            "calls" if callback_callers.contains(src) => {
                local_calls.insert((src, tgt), (i, line_of(rs(e, "source_location"))));
            }
            _ => {}
        }
    }
    // A Kotlin file's explicit imports (aliases included) name exactly the
    // types its receivers mean (Graphify 0.9.110, #5185).
    let type_ids: FxHashSet<&str> = types.values().flatten().map(String::as_str).collect();
    let mut imported: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    // The names a callback's inputs are written with, by file, and what the
    // file imports under each.
    let mut callback_imports: BTreeMap<(&str, String), BTreeSet<String>> = BTreeMap::new();
    for raw in raw_calls_of(per).filter(|raw| rs(*raw, "lang") == "kotlin") {
        for name in at(raw, "kotlin_callback_inputs")
            .as_array()
            .into_iter()
            .flatten()
        {
            let name = name.as_str().unwrap_or("").replace('`', "");
            callback_imports
                .entry((rs(raw, "source_file"), name))
                .or_default();
        }
    }
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "imports") {
        let file = rs(e, "source_file");
        if !(file.ends_with(".kt") || file.ends_with(".kts")) {
            continue;
        }
        let meta = at(e, "metadata");
        let Some(fqn) = meta["target_fqn"]
            .as_str()
            .filter(|f| !f.is_empty() && !f.ends_with(".*"))
        else {
            continue;
        };
        let local = match meta["alias"].as_str().filter(|a| !a.is_empty()) {
            Some(alias) => alias,
            None => fqn.rsplit('.').next().unwrap_or(fqn),
        };
        if !callback_imports.is_empty()
            && let Some(names) =
                callback_imports.get_mut(&(file, local.trim_matches('`').to_string()))
        {
            names.insert(fqn.replace('`', ""));
        }
        imported
            .entry(file.to_string())
            .or_default()
            .entry(local.to_string())
            .or_default()
            .insert(rs(e, "target").to_string());
    }
    // Exactly one declaration of `package.label`, a class (a type alias or
    // two declarations prove nothing).
    let unique_class = |package: &str, label: &str| -> bool {
        let mut matches = vec![];
        for spelling in [label.to_string(), format!("`{label}`")] {
            for id in types.get(&spelling).into_iter().flatten() {
                let Some(n) = by_id.get(id.as_str()) else {
                    continue;
                };
                let meta = &n["metadata"];
                if meta["type_path"] == spelling.as_str()
                    && meta["namespace"].as_str().unwrap_or("").replace('`', "") == package
                {
                    matches.push(*n);
                }
            }
        }
        matches!(matches[..], [n] if truthy(&n["_kotlin_class"]))
    };
    // The type names each callback caller depends on, kept on its node: when
    // one appears, disappears or becomes an alias, an update looks again.
    let mut watched: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut parked = Vec::new();
    let mut seen = pairs(edges_ro, false);
    let mut added = vec![];
    for raw in raw_calls_of(per) {
        let (caller, callee) = (rs(raw, "caller_nid"), rs(raw, "callee"));
        if rs(raw, "lang") == "kotlin"
            && !callee.is_empty()
            && !caller.is_empty()
            && raw.rec_get("kotlin_super").is_some_and(truthy)
        {
            let Some(&owner) = owner_of.get(caller) else {
                continue;
            };
            // The base chain level by level: the nearest level declaring the
            // method decides, and two hits there prove nothing.
            let wanted = format!(".{callee}");
            let mut seen_bases = BTreeSet::from([owner]);
            let mut frontier: Vec<&str> = bases
                .get(owner)
                .into_iter()
                .flatten()
                .copied()
                .filter(|base| *base != owner)
                .collect();
            seen_bases.extend(frontier.iter().copied());
            let mut hits: Vec<&String> = vec![];
            while !frontier.is_empty() && hits.is_empty() {
                let mut next = vec![];
                for base in &frontier {
                    hits.extend(methods.get(*base).into_iter().flatten().filter(|id| {
                        by_id
                            .get(id.as_str())
                            .is_some_and(|n| s(n, "label").trim_matches(['(', ')']) == wanted)
                    }));
                    for &outer in bases.get(base).into_iter().flatten() {
                        if seen_bases.insert(outer) {
                            next.push(outer);
                        }
                    }
                }
                frontier = next;
            }
            if let [target] = hits[..] {
                emit(&mut added, &mut seen, raw, target, "calls", true);
            }
            continue;
        }
        let inputs = at(raw, "kotlin_callback_inputs");
        if rs(raw, "lang") == "kotlin" && !callee.is_empty() && !caller.is_empty() && truthy(inputs)
        {
            // A bare call a callback parameter may hide (#6237): only a
            // uniquely resolved class the argument cannot be lets it fall
            // back to a method of the caller's own class.
            let Some(&owner) = callback_owners.get(caller) else {
                continue;
            };
            let package = by_id
                .get(caller)
                .and_then(|n| n["metadata"]["namespace"].as_str())
                .unwrap_or("")
                .replace('`', "");
            let names = watched.entry(caller).or_default();
            let mut classes: Vec<(String, String)> = vec![];
            for written in inputs.as_array().into_iter().flatten() {
                let written = written.as_str().unwrap_or("").replace('`', "");
                let known = callback_imports.get(&(rs(raw, "source_file"), written.clone()));
                if known.is_some_and(|k| k.len() > 1) {
                    continue;
                }
                let import = known.and_then(|k| k.iter().next());
                let name = import.unwrap_or(&written);
                let (namespace, label) = match name.rsplit_once('.') {
                    Some((namespace, label)) => (namespace.to_string(), label),
                    None if import.is_some() => (String::new(), name.as_str()),
                    None => (package.clone(), name.as_str()),
                };
                // Every possible dependency, before any is judged: the first
                // class that rules the callback out may become an alias.
                if !names.iter().any(|n| n == label) {
                    names.push(label.to_string());
                }
                classes.push((namespace, label.to_string()));
            }
            if !classes.iter().any(|(ns, label)| unique_class(ns, label)) {
                continue;
            }
            let wanted = format!(".{callee}");
            let own = methods
                .get(owner)
                .into_iter()
                .flatten()
                .filter(|id| {
                    by_id
                        .get(id.as_str())
                        .is_some_and(|n| s(n, "label").trim_matches(['(', ')']) == wanted)
                })
                .collect::<BTreeSet<_>>();
            let Some(target) = own.first().filter(|_| own.len() == 1) else {
                continue;
            };
            // The first call of a pair stands for it: a later explicit
            // `this.f()` may have claimed it while the bare `f()` waited.
            if let Some((_, line)) = local_calls.get_mut(&(caller, target.as_str())) {
                *line = (*line).min(line_of(rs(raw, "source_location")));
                continue;
            }
            emit(&mut added, &mut seen, raw, target, "calls", true);
            continue;
        }
        // A receiver variable's declared type too (Graphify 0.9.114).
        let receiver = match rs(raw, "kotlin_object_receiver") {
            "" => rs(raw, "kotlin_receiver_type"),
            object => object,
        };
        if rs(raw, "lang") != "kotlin"
            || receiver.is_empty()
            || rs(raw, "callee").is_empty()
            || rs(raw, "caller_nid").is_empty()
        {
            continue;
        }
        let explicit: Option<Vec<String>> = imported
            .get(rs(raw, "source_file"))
            .and_then(|names| names.get(receiver))
            .map(|targets| {
                targets
                    .iter()
                    .filter(|t| type_ids.contains(t.as_str()))
                    .cloned()
                    .collect()
            });
        let found = match &explicit {
            Some(listed) => Some(listed).filter(|t| !t.is_empty()),
            None => types.get(receiver).filter(|t| !t.is_empty()),
        };
        let Some(ts) = found.filter(|t| t.len() == 1) else {
            // Declared nowhere here: usually in a repo this build does not
            // contain, so park it for the merge (#3152, #3388); a builtin
            // receiver never crosses a repo boundary.
            if found.is_none() && !is_language_builtin(receiver) {
                parked.push((
                    rs(raw, "caller_nid").to_string(),
                    rs(raw, "callee").to_string(),
                    receiver.to_string(),
                    raw,
                ));
            }
            continue;
        };
        let wanted = format!(".{}", rs(raw, "callee"));
        // Overloads share one node and the type holds one `method` edge per
        // declaration: distinct ids count (Graphify 0.9.102, #4935).
        let mut cs = methods
            .get(&ts[0])
            .into_iter()
            .flatten()
            .filter(|id| {
                by_id
                    .get(id.as_str())
                    .is_some_and(|n| s(n, "label").trim_matches(['(', ')']) == wanted)
            })
            .collect::<Vec<_>>();
        let mut distinct = FxHashSet::default();
        cs.retain(|id| distinct.insert(*id));
        // Overloads of a Java method are a node each (Graphify 0.9.112,
        // #5251), and a Kotlin call carries no argument count to choose: the
        // first declared stands for the name, INFERRED.
        let overloaded = cs.len() > 1
            && cs.iter().all(|id| {
                by_id
                    .get(id.as_str())
                    .is_some_and(|n| n["metadata"]["arity"].is_i64())
            });
        if overloaded {
            let line = |id: &str| {
                let loc = by_id.get(id).map_or("", |n| s(n, "source_location"));
                loc.get(1..)
                    .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|d| d.parse::<i64>().ok())
                    .unwrap_or(0)
            };
            cs.sort_by_key(|id| (line(id), (*id).clone()));
        }
        if cs.len() == 1 || overloaded {
            emit(&mut added, &mut seen, raw, cs[0], "calls", !overloaded);
        }
    }
    let moved: Vec<(usize, i64)> = local_calls
        .into_values()
        .filter(|(i, line)| line_of(rs(&edges_ro[*i], "source_location")) != *line)
        .collect();
    let mut watched: FxHashMap<String, Vec<String>> = watched
        .into_iter()
        .map(|(caller, names)| (caller.to_string(), names))
        .collect();
    drop((seen, by_id, types, methods));
    for (i, line) in moved {
        edges[i].rec_set_str("source_location", &format!("L{line}"));
    }
    append(edges, added);
    // The last node of an id answers for it, as in the lookups above.
    for n in nodes.iter_mut().rev() {
        if watched.is_empty() {
            break;
        }
        if let Some(names) = watched.remove(s(n, "id")) {
            n["_kotlin_callback_inputs"] = json!(names);
        }
    }
    apply_parks(nodes, parked, "kotlin");
}
/// `_resolve_go_member_calls`: `g.Greet()` bound through the receiver's
/// declared type (the method's own receiver, the function's scope, then the
/// file's flat table), to the single Go declaration of that type and its
/// method of exactly that name (Go exports by case). Always INFERRED. A type
/// declared nowhere in the corpus is parked for a merged graph (#3152).
pub fn go_members<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &mut Vec<E>) {
    let raw = raw_calls_of(per)
        .filter(|rc| {
            rs(*rc, "language") == "go"
                && truthy(at(*rc, "is_member_call"))
                && !rs(*rc, "member_receiver").is_empty()
                && !rs(*rc, "callee").is_empty()
                && !rs(*rc, "caller_nid").is_empty()
        })
        .collect::<Vec<_>>();
    if raw.is_empty() {
        return;
    }
    // Package-level variables and imports per file: a local binding carries
    // its own type, and only an unbound name falls back to a package
    // variable (Graphify 0.9.102, #4962, #3368).
    let mut package_vars: FxHashMap<&str, &serde_json::Map<String, Value>> = FxHashMap::default();
    let mut file_imports: FxHashMap<&str, &Value> = FxHashMap::default();
    let mut file_package: FxHashMap<&str, &str> = FxHashMap::default();
    // (package path, function) -> the type a factory returns, `None` when
    // two declarations disagree (Graphify 0.9.132, #6058).
    let mut func_returns: FxHashMap<(&str, &str), Option<(&str, &str)>> = FxHashMap::default();
    for r in per {
        let entry = r.at("go_type_table");
        let path = s(entry, "path");
        if path.is_empty() {
            continue;
        }
        if let Some(vars) = entry["package_vars"].as_object() {
            package_vars.insert(path, vars);
        }
        let package = s(entry, "package_path");
        if !package.is_empty() {
            file_package.insert(path, package);
            for (name, ret) in entry["func_returns"].as_object().into_iter().flatten() {
                let ret = ret.as_str().unwrap_or("");
                let value = ret.rsplit_once('.').unwrap_or((package, ret));
                match func_returns.entry((package, name.as_str())) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(Some(value));
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        if *slot.get() != Some(value) {
                            slot.insert(None);
                        }
                    }
                }
            }
        }
        file_imports.insert(path, r.at("go_imports"));
    }
    // The import paths a type node is declared at (Graphify 0.9.102, #3368).
    let mut package_paths: FxHashMap<String, BTreeSet<String>> = FxHashMap::default();
    for n in nodes.iter() {
        if truthy(&n["_callable_class"])
            && family(s(n, "source_file")) == Some("go")
            && !s(n, "_go_package_path").is_empty()
        {
            package_paths
                .entry(s(n, "id").to_string())
                .or_default()
                .insert(s(n, "_go_package_path").to_string());
        }
    }
    let mut defs: FxHashMap<String, Vec<String>> = FxHashMap::default();
    let mut methods: FxHashMap<(String, String), Vec<String>> = FxHashMap::default();
    // A struct's fields by struct id, from the file node that declares it
    // (Graphify 0.9.99, #3368); an id two files declare has no one answer.
    let mut fields_by_type: FxHashMap<String, Vec<serde_json::Map<String, Value>>> =
        FxHashMap::default();
    {
        let mut by_id: FxHashMap<&str, &Value> = FxHashMap::default();
        for n in nodes.iter() {
            by_id.insert(s(n, "id"), n);
            if let Some(go_fields) = n["_go_fields"].as_object() {
                for (id, fields) in go_fields {
                    if let Some(fields) = fields.as_object() {
                        fields_by_type
                            .entry(id.clone())
                            .or_default()
                            .push(fields.clone());
                    }
                }
            }
            // Only Go declarations: a same-named class of another language
            // must neither answer a Go receiver nor hide that nothing here
            // declares it.
            if truthy(&n["_callable_class"]) && family(s(n, "source_file")) == Some("go") {
                defs.entry(java_key(s(n, "label")))
                    .or_default()
                    .push(s(n, "id").to_string());
            }
        }
        for e in edges.iter().filter(|e| rs(*e, "relation") == "method") {
            if let Some(target) = by_id.get(rs(e, "target")) {
                methods
                    .entry((rs(e, "source").to_string(), java_key(s(target, "label"))))
                    .or_default()
                    .push(rs(e, "target").to_string());
            }
        }
    }
    // Every field of a struct, typed or not, embedded types included: a
    // field hides a method of that name an embedded type would promote
    // (Graphify 0.9.130, #6031).
    let mut field_names: FxHashMap<String, BTreeSet<String>> = FxHashMap::default();
    let mut go_types: FxHashSet<String> = FxHashSet::default();
    for n in nodes.iter() {
        if let Some(names) = n["_go_field_names"].as_array() {
            field_names
                .entry(s(n, "id").to_string())
                .or_default()
                .extend(names.iter().filter_map(Value::as_str).map(str::to_string));
        }
        if truthy(&n["_callable_class"]) && family(s(n, "source_file")) == Some("go") {
            go_types.insert(s(n, "id").to_string());
        }
    }
    // `type Server struct{ Base }` / `struct{ *Base }` / `interface{ Reader }`:
    // each embed already points at the embedded type's node.
    let mut embeds: FxHashMap<String, Vec<String>> = FxHashMap::default();
    for e in edges.iter().filter(|e| rs(*e, "relation") == "embeds") {
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        if !src.is_empty() && !tgt.is_empty() {
            embeds
                .entry(src.to_string())
                .or_default()
                .push(tgt.to_string());
        }
    }
    // `promoted_methods`: Go's selector rule. `x.f` is the `f` at the
    // shallowest embedding depth and is illegal unless exactly one `f` sits
    // there; each level counts the paths reaching a type, so a type
    // embedded twice at one depth stays ambiguous, and a field of that name
    // at the level hides the method. An embedded type the corpus does not
    // declare has unknown members: beside the match it is harmless, above
    // it its own `f` would win, so a match below one is dropped.
    let promoted = |type_nid: &str, name: &str| -> Vec<String> {
        let mut seen_types: FxHashSet<String> = FxHashSet::from_iter([type_nid.to_string()]);
        let mut level: Vec<(String, usize)> = vec![(type_nid.to_string(), 1)];
        let mut opaque_above = false;
        while !level.is_empty() {
            let mut next: Vec<(String, usize)> = vec![];
            for (nid, paths) in &level {
                for embedded in embeds.get(nid).into_iter().flatten() {
                    if seen_types.contains(embedded) {
                        continue;
                    }
                    match next.iter_mut().find(|(n, _)| n == embedded) {
                        Some((_, count)) => *count = (*count + paths).min(2),
                        None => next.push((embedded.clone(), (*paths).min(2))),
                    }
                }
            }
            seen_types.extend(next.iter().map(|(n, _)| n.clone()));
            level = next;
            let mut found = vec![];
            for (nid, paths) in &level {
                for m in methods
                    .get(&(nid.clone(), name.to_string()))
                    .into_iter()
                    .flatten()
                {
                    for _ in 0..*paths {
                        found.push(m.clone());
                    }
                }
            }
            let hidden = level
                .iter()
                .any(|(nid, _)| field_names.get(nid).is_some_and(|f| f.contains(name)));
            if !found.is_empty() || hidden {
                return if found.len() == 1 && !hidden && !opaque_above {
                    found
                } else {
                    vec![]
                };
            }
            opaque_above = opaque_above || !level.iter().all(|(nid, _)| go_types.contains(nid));
        }
        vec![]
    };
    let mut parked = Vec::new();
    let mut seen = pairs(&edges[..], false);
    let mut added = vec![];
    // One edge survives per pair: direct calls before method values
    // (Graphify 0.9.102).
    let mut raw = raw;
    raw.sort_by_key(|rc| truthy(at(*rc, "indirect")));
    for rc in raw {
        let (receiver, callee, caller) = (
            rs(rc, "member_receiver"),
            rs(rc, "callee"),
            rs(rc, "caller_nid"),
        );
        // The scoped `receiver_type` covers the method's receiver, parameters
        // and locals; a field receiver is typed from its owning struct.
        let mut ty = rs(rc, "receiver_type");
        let mut from_sibling = false;
        let owner = rs(rc, "field_owner");
        if !owner.is_empty() {
            ty = "";
            // The owner narrowed to the caller's own package when that is
            // known (Graphify 0.9.118).
            let all = defs.get(&java_key(owner)).cloned().unwrap_or_default();
            let owners = match file_package.get(rs(rc, "source_file")) {
                Some(own) => {
                    let scoped = all
                        .iter()
                        .filter(|id| {
                            package_paths
                                .get(id.as_str())
                                .is_some_and(|paths| paths.contains(*own))
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    if scoped.is_empty() { all } else { scoped }
                }
                None => all,
            };
            if let [def] = owners.as_slice()
                && let Some([declared]) = fields_by_type.get(def).map(Vec::as_slice)
            {
                ty = declared.get(receiver).and_then(Value::as_str).unwrap_or("");
                from_sibling = true;
            }
        } else if ty.is_empty() && !truthy(at(rc, "receiver_bound")) {
            ty = package_vars
                .get(rs(rc, "source_file"))
                .and_then(|t| t.get(receiver))
                .and_then(Value::as_str)
                .unwrap_or("");
        }
        // An untyped receiver bound by a factory call (`x := pkg.NewFoo()`,
        // `pkg.NewFoo().M()`): the type the factory returns, declared at the
        // package it names (Graphify 0.9.132, #6058).
        let mut factory: Option<Vec<String>> = None;
        if ty.is_empty()
            && let Some(spec) = at(rc, "_go_receiver_factory")
                .as_array()
                .filter(|a| !a.is_empty())
        {
            let (alias, name) = match spec.as_slice() {
                [alias, name] => (
                    alias.as_str().filter(|a| !a.is_empty()),
                    name.as_str().unwrap_or(""),
                ),
                _ => (None, ""),
            };
            let target = match alias {
                Some(alias) => file_imports
                    .get(rs(rc, "source_file"))
                    .and_then(|i| i.get(alias))
                    .and_then(Value::as_str),
                None => file_package.get(rs(rc, "source_file")).copied(),
            };
            if let Some(target) = target.filter(|t| !t.is_empty())
                && !name.is_empty()
                && let Some(Some((ret_pkg, ret_bare))) = func_returns.get(&(target, name))
            {
                if ret_bare.is_empty() || is_language_builtin(ret_bare) {
                    continue;
                }
                factory = Some(
                    defs.get(&java_key(ret_bare))
                        .into_iter()
                        .flatten()
                        .filter(|id| {
                            package_paths
                                .get(id.as_str())
                                .is_some_and(|paths| paths.contains(*ret_pkg))
                        })
                        .cloned()
                        .collect(),
                );
            }
        }
        if factory.is_none() && (ty.is_empty() || is_language_builtin(ty)) {
            continue;
        }
        // `pkg.T` binds only to the `T` declared at the path the file imports
        // `pkg` from; no match is stdlib or outside the corpus, never parked
        // (Graphify 0.9.102, #3368). A sibling's field carries the path.
        let qualified: Option<Vec<String>> = (factory.is_none() && ty.contains('.')).then(|| {
            let (import_path, bare) = if from_sibling {
                let (path, bare) = ty.rsplit_once('.').unwrap_or(("", ty));
                (Some(path.to_string()), bare)
            } else {
                let (alias, bare) = ty.split_once('.').unwrap_or((ty, ""));
                let path = file_imports
                    .get(rs(rc, "source_file"))
                    .and_then(|i| i.get(alias))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (path, bare)
            };
            defs.get(&java_key(bare))
                .into_iter()
                .flatten()
                .filter(|id| {
                    import_path.as_ref().is_some_and(|p| {
                        package_paths
                            .get(id.as_str())
                            .is_some_and(|paths| paths.contains(p))
                    })
                })
                .cloned()
                .collect()
        });
        if qualified.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        // A method value (`routing.Wrap(s.Handle)`) hands the method over to
        // be called later: an `indirect_call`, never parked, since `f(x.y)`
        // may as well pass a field (Graphify 0.9.99, #1566).
        let indirect = truthy(at(rc, "indirect"));
        // A bare name is a same-package reference: narrowed to the caller's
        // own package when that is known, so two packages that both declare
        // the type do not collide into one ambiguity (Graphify 0.9.112,
        // #5242).
        let scoped: Option<Vec<String>> = if factory.is_none()
            && qualified.is_none()
            && let Some(own) = file_package.get(rs(rc, "source_file"))
        {
            let hits = defs
                .get(&java_key(ty))
                .into_iter()
                .flatten()
                .filter(|id| {
                    package_paths
                        .get(id.as_str())
                        .is_some_and(|paths| paths.contains(*own))
                })
                .cloned()
                .collect::<Vec<_>>();
            (!hits.is_empty()).then_some(hits)
        } else {
            None
        };
        let found = match (&factory, &qualified, &scoped) {
            (Some(found), _, _) => Some(found).filter(|d| !d.is_empty()),
            (None, Some(found), _) | (None, None, Some(found)) => Some(found),
            (None, None, None) => defs.get(&java_key(ty)).filter(|d| !d.is_empty()),
        };
        let Some(found) = found else {
            if !indirect {
                parked.push((caller.to_string(), callee.to_string(), ty.to_string(), rc));
            }
            continue;
        };
        if found.len() != 1 {
            continue;
        }
        let key = java_key(callee);
        let mut targets = methods
            .get(&(found[0].clone(), key.clone()))
            .cloned()
            .unwrap_or_default();
        if targets.is_empty() && !field_names.get(&found[0]).is_some_and(|f| f.contains(&key)) {
            // Not declared on the type itself: a method promoted from an
            // embedded type (`type Server struct{ Base }` + `s.Log()` ->
            // `Base.Log`, Graphify 0.9.130, #6031).
            targets = promoted(&found[0], &key);
        }
        if targets.len() == 1 {
            let before = added.len();
            let relation = if indirect { "indirect_call" } else { "calls" };
            emit(&mut added, &mut seen, rc, &targets[0], relation, false);
            if indirect && added.len() > before {
                let context = rs(rc, "context");
                added[before]["context"] = json!(if context.is_empty() {
                    "argument"
                } else {
                    context
                });
            }
        }
    }
    drop(seen);
    append(edges, added);
    apply_parks(nodes, parked, "go");
}
/// `_rust_mod_path_matches` (Graphify 0.9.132, #6195): Rust module path
/// segments matched right to left against a `.rs` file's path: the last is
/// the defining module (`<seg>.rs` or `<seg>/mod.rs`, `crate` a `lib.rs` or
/// `main.rs`), each other one the next parent directory, up to `crate`,
/// `super` or `self`.
fn rust_mod_path_matches(segments: &[&str], file: &str) -> bool {
    let Some((&last, rest)) = segments.split_last() else {
        return false;
    };
    let path = Path::new(file);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if last == "crate" {
        return matches!(stem, "lib" | "main");
    }
    if matches!(last, "super" | "self") {
        return false;
    }
    let parent = path.parent().unwrap_or(Path::new(""));
    let mut cursor = if stem == last {
        parent
    } else if stem == "mod" && parent.file_name().and_then(|s| s.to_str()) == Some(last) {
        parent.parent().unwrap_or(Path::new(""))
    } else {
        return false;
    };
    for seg in rest.iter().rev() {
        if matches!(*seg, "crate" | "super" | "self") {
            break;
        }
        if cursor.file_name().and_then(|s| s.to_str()).unwrap_or("") != *seg {
            return false;
        }
        cursor = cursor.parent().unwrap_or(Path::new(""));
    }
    true
}
/// `_resolve_rust_associated_fn_calls` (Graphify 0.9.132, #6195): a Rust
/// associated function called across files, `crate::util::Boxed::make()` or
/// a `use`-imported `Boxed::make()`, binds the one `make` of the one type
/// of that name in the caller's crate: a module path must name the type's
/// file, a bare type must be declared in the caller's file or imported by
/// it. Ambiguous or external types bind nothing. A method called on a struct
/// literal (`Type {}.method()`) names its type the same way (Graphify
/// 0.9.133, #6243), and one called on a factory call (`Type::new().method()`,
/// `make().method()`) has the type the factory returns (#6245).
pub fn rust_associated_fn_calls<P: PerFile, E: Rec>(
    per: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) {
    let raw = raw_calls_of(per)
        .filter(|rc| {
            !rs(*rc, "callee").is_empty()
                && !rs(*rc, "caller_nid").is_empty()
                && rs(*rc, "source_file").ends_with(".rs")
        })
        .collect::<Vec<_>>();
    let qualifier_of = |rc: &P::R| {
        let scoped = match rs(rc, "scope_qualifier") {
            "" => None,
            written => truthy(at(rc, "is_scoped_call")).then_some(written),
        };
        scoped
            .unwrap_or_else(|| rs(rc, "rust_receiver_qualifier"))
            .to_string()
    };
    let direct = raw
        .iter()
        .map(|rc| (*rc, qualifier_of(rc)))
        .filter(|(_, qualifier)| !qualifier.is_empty())
        .collect::<Vec<_>>();
    let chained = raw
        .into_iter()
        .filter(|rc| !rs(*rc, "rust_chain_factory_callee").is_empty())
        .collect::<Vec<_>>();
    if direct.is_empty() && chained.is_empty() {
        return;
    }
    let edges_ro: &[E] = edges;
    let contains_targets = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<FxHashSet<_>>();
    type CrateKey = (Option<String>, String);
    // Each file's crate is looked up on disk once, not once per node or call.
    let roots: RefCell<FxHashMap<String, Option<String>>> = RefCell::default();
    let crate_of = |file: &str| -> Option<String> {
        if let Some(root) = roots.borrow().get(file) {
            return root.clone();
        }
        let root = crate::symbol_resolution::rust_crate_root(file);
        roots.borrow_mut().insert(file.to_string(), root.clone());
        root
    };
    let mut crate_nodes: FxHashMap<CrateKey, Vec<&str>> = FxHashMap::default();
    let mut crate_decls: FxHashMap<CrateKey, Vec<&str>> = FxHashMap::default();
    let mut nid_to_file: FxHashMap<&str, &str> = FxHashMap::default();
    let mut file_nid_by_path: FxHashMap<&str, &str> = FxHashMap::default();
    let mut by_id: FxHashMap<&str, &Value> = FxHashMap::default();
    for n in nodes {
        by_id.insert(s(n, "id"), n);
        let file = s(n, "source_file");
        let id = s(n, "id");
        if !file.ends_with(".rs") || id.is_empty() {
            continue;
        }
        nid_to_file.insert(id, file);
        let key = (crate_of(file), s(n, "label").to_string());
        crate_nodes.entry(key.clone()).or_default().push(id);
        if contains_targets.contains(id) {
            crate_decls.entry(key).or_default().push(id);
        }
        if Path::new(file).file_name().and_then(|f| f.to_str()) == Some(s(n, "label")) {
            file_nid_by_path.insert(file, id);
        }
    }
    let file_path_by_nid = file_nid_by_path
        .iter()
        .map(|(path, id)| (*id, *path))
        .collect::<FxHashMap<_, _>>();
    let mut methods: FxHashMap<(&str, String), BTreeSet<&str>> = FxHashMap::default();
    let mut imported: FxHashMap<&str, FxHashSet<&str>> = FxHashMap::default();
    for e in edges_ro {
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        match rs(e, "relation") {
            "method" => {
                if let Some(target) = by_id.get(tgt) {
                    let name = s(target, "label")
                        .trim_matches(['(', ')'])
                        .trim_start_matches('.')
                        .to_string();
                    methods.entry((src, name)).or_default().insert(tgt);
                }
            }
            "imports_from" if !tgt.is_empty() => {
                if let Some(path) = file_path_by_nid.get(src) {
                    imported.entry(*path).or_default().insert(tgt);
                }
            }
            _ => {}
        }
    }
    let mut seen = pairs(edges_ro, true);
    let mut added = vec![];
    let empty: Vec<&str> = vec![];
    // The nodes of the one type `qualifier` names in `caller_file`.
    let owners_of = |qualifier: &str, caller_file: &str| -> Vec<&str> {
        let segments = qualifier
            .split("::")
            .map(|seg| seg.split('<').next().unwrap_or("").trim())
            .filter(|seg| !seg.is_empty())
            .collect::<Vec<_>>();
        let Some((&type_name, mod_segments)) = segments.split_last() else {
            return vec![];
        };
        if !type_name.chars().next().is_some_and(char::is_uppercase) || type_name == "Self" {
            return vec![];
        }
        let key = (crate_of(caller_file), type_name.to_string());
        let decls = crate_decls.get(&key).unwrap_or(&empty);
        let all_type_nodes = crate_nodes.get(&key).unwrap_or(&empty);
        let file_of = |id: &str| nid_to_file.get(id).copied().unwrap_or("");
        if !mod_segments.is_empty() {
            let matching = decls
                .iter()
                .copied()
                .filter(|id| rust_mod_path_matches(mod_segments, file_of(id)))
                .collect::<Vec<_>>();
            let [decl] = matching[..] else {
                return vec![];
            };
            if decls.len() <= 1 {
                return all_type_nodes.clone();
            }
            return all_type_nodes
                .iter()
                .copied()
                .filter(|id| file_of(id) == file_of(decl))
                .collect();
        }
        let [decl] = decls[..] else {
            return vec![];
        };
        let imports = imported.get(caller_file);
        let is_imported =
            |id: Option<&str>| id.is_some_and(|id| imports.is_some_and(|i| i.contains(id)));
        if file_of(decl) != caller_file
            && !is_imported(Some(decl))
            && !is_imported(file_nid_by_path.get(file_of(decl)).copied())
        {
            return vec![];
        }
        all_type_nodes.clone()
    };
    let methods_of = |owners: &[&str], name: &str| -> BTreeSet<&str> {
        owners
            .iter()
            .filter_map(|owner| methods.get(&(*owner, name.to_string())))
            .flatten()
            .copied()
            .collect()
    };
    fn one(found: BTreeSet<&str>) -> Option<&str> {
        found.first().copied().filter(|_| found.len() == 1)
    }
    for (rc, qualifier) in direct {
        let owners = owners_of(&qualifier, rs(rc, "source_file"));
        if let Some(target) = one(methods_of(&owners, rs(rc, "callee"))) {
            emit(&mut added, &mut seen, rc, target, "calls", true);
        }
    }
    let callers = chained
        .iter()
        .map(|rc| rs(*rc, "caller_nid"))
        .collect::<FxHashSet<_>>();
    // What each such caller calls by which name, the calls bound above
    // included: a function may hold thousands of chains.
    let label_of = |id: &str| {
        by_id
            .get(id)
            .map(|n| s(n, "label").trim_matches(['(', ')']).to_string())
    };
    let mut called: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let known = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "calls")
        .map(|e| (rs(e, "source"), rs(e, "target")))
        .chain(added.iter().map(|e| (s(e, "source"), s(e, "target"))));
    for (src, tgt) in known {
        if callers.contains(src)
            && let Some(label) = label_of(tgt)
        {
            called
                .entry((src.into(), label))
                .or_default()
                .insert(tgt.into());
        }
    }
    for rc in chained {
        let caller_file = rs(rc, "source_file");
        let factory = rs(rc, "rust_chain_factory_callee");
        let found = match rs(rc, "rust_chain_factory_qualifier") {
            "" => called
                .get(&(rs(rc, "caller_nid").into(), factory.into()))
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect(),
            qualifier => methods_of(&owners_of(qualifier, caller_file), factory),
        };
        let Some(factory) = one(found) else {
            continue;
        };
        let Some(ret) = by_id
            .get(factory)
            .and_then(|n| n["_rust_ret"].as_str())
            .filter(|ret| !ret.is_empty())
        else {
            continue;
        };
        let key = (crate_of(caller_file), ret.to_string());
        let decls = crate_decls.get(&key).unwrap_or(&empty);
        let mut owners = crate_nodes.get(&key).unwrap_or(&empty).clone();
        if decls.len() != 1 {
            // Several types of that name: the one beside the factory.
            let file = nid_to_file.get(factory).copied().unwrap_or("");
            let beside = |id: &&str| nid_to_file.get(*id).copied().unwrap_or("") == file;
            if decls.iter().filter(|id| beside(id)).count() != 1 {
                continue;
            }
            owners.retain(beside);
        }
        if let Some(target) = one(methods_of(&owners, rs(rc, "callee"))) {
            emit(&mut added, &mut seen, rc, target, "calls", false);
        }
    }
    drop(seen);
    append(edges, added);
}
/// A method called on a trait object, `agent.ready()` with
/// `agent: &dyn Agent` (#133), is the trait's: the one written for the trait
/// object itself (`impl dyn Agent`), else the trait's own, else the one a
/// supertrait declares. The trait is the one in the module its path names,
/// else the one of that name the calling function, its type or its file
/// refers to, else the one in a file the calling file imports. None, or
/// several, bind nothing.
pub fn rust_trait_object_calls<P: PerFile, E: Rec>(per: &[P], nodes: &[Value], edges: &mut Vec<E>) {
    let raw = raw_calls_of(per)
        .filter(|rc| !rs(*rc, "rust_dyn_trait").is_empty() && !rs(*rc, "callee").is_empty())
        .collect::<Vec<_>>();
    if raw.is_empty() {
        return;
    }
    let by_id = nodes
        .iter()
        .filter(|n| s(n, "source_file").ends_with(".rs") && !s(n, "id").is_empty())
        .map(|n| (s(n, "id"), n))
        .collect::<FxHashMap<_, _>>();
    let label = |id: &str| by_id.get(id).map_or("", |n| s(n, "label"));
    let file = |id: &str| by_id.get(id).map_or("", |n| s(n, "source_file"));
    let edges_ro: &[E] = edges;
    // What a function, a type or a file refers to; who has which method; and
    // which traits a trait extends.
    let mut refers: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    let mut owner: FxHashMap<&str, &str> = FxHashMap::default();
    let mut methods: FxHashMap<(&str, &str), BTreeSet<&str>> = FxHashMap::default();
    let mut above: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    let mut contains: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    // The node of `impl dyn Agent`, by its file and the trait's name.
    let mut objects: FxHashMap<(&str, String), BTreeSet<&str>> = FxHashMap::default();
    for e in edges_ro {
        let (src, tgt) = (rs(e, "source"), rs(e, "target"));
        if !by_id.contains_key(tgt) {
            continue;
        }
        match rs(e, "relation") {
            "references" | "imports_from" => refers.entry(src).or_default().push(tgt),
            "contains" => {
                refers.entry(src).or_default().push(tgt);
                contains.entry(src).or_default().push(tgt);
            }
            "inherits" => above.entry(src).or_default().push(tgt),
            "method" => {
                let name = label(tgt)
                    .trim_start_matches('.')
                    .trim_end_matches(['(', ')']);
                methods.entry((src, name)).or_default().insert(tgt);
                owner.insert(tgt, src);
                if let Some(of) = label(src).strip_prefix("dyn ") {
                    let of = crate::extractors::rust::type_last_segment(
                        of.split('+').next().unwrap_or(""),
                    );
                    objects.entry((file(src), of)).or_default().insert(src);
                }
            }
            _ => {}
        }
    }
    let file_nodes = by_id
        .iter()
        .filter(|(_, n)| {
            let path = Path::new(s(n, "source_file"));
            path.file_name().and_then(|f| f.to_str()) == Some(s(n, "label"))
        })
        .map(|(id, n)| (s(n, "source_file"), *id))
        .collect::<FxHashMap<_, _>>();
    let wanted = raw
        .iter()
        .filter_map(|rc| rs(*rc, "rust_dyn_trait").rsplit("::").next())
        .collect::<FxHashSet<_>>();
    let mut declared: FxHashMap<&str, Vec<String>> = FxHashMap::default();
    for (id, n) in by_id.iter().filter(|(_, n)| wanted.contains(s(n, "label"))) {
        let named = declared.entry(s(n, "label")).or_default();
        named.push(id.to_string());
    }
    fn one(found: BTreeSet<&str>) -> Option<&str> {
        found.first().copied().filter(|_| found.len() == 1)
    }
    let named = |from: Option<&str>, name: &str| -> BTreeSet<&str> {
        let targets = from.and_then(|from| refers.get(from));
        targets
            .into_iter()
            .flatten()
            .copied()
            .filter(|id| label(id) == name)
            .collect()
    };
    let paths = crate::symbol_resolution::RustPaths::default();
    let trait_of = |caller: &str, path: &str| -> Option<&str> {
        let (module, name) = path.rsplit_once("::").unwrap_or(("", path));
        if !module.is_empty() {
            let traits = declared.get(name).map(Vec::as_slice).unwrap_or_default();
            let found = paths.declared_in(
                module,
                file(caller),
                traits,
                &crate::symbol_resolution::RustCandidates {
                    source_of: &|id| file(id).to_string(),
                    label_of: &|id| label(id).to_string(),
                    modules_of: &|_| None,
                },
            );
            if let [found] = found.as_slice() {
                return by_id.get_key_value(found.as_str()).map(|(id, _)| *id);
            }
        }
        let at = file_nodes.get(file(caller)).copied();
        for from in [Some(caller), owner.get(caller).copied(), at] {
            let found = named(from, name);
            if !found.is_empty() {
                return one(found);
            }
        }
        let imported = at.and_then(|at| refers.get(at)).into_iter().flatten();
        one(imported
            .filter(|id| file_nodes.get(file(id)) == Some(*id))
            .flat_map(|id| contains.get(id).into_iter().flatten())
            .copied()
            .filter(|id| label(id) == name)
            .collect())
    };
    let method_of = |of: &str, name: &str| -> Option<&str> {
        let own = objects.get(&(file(of), label(of).to_string()));
        let own = own
            .into_iter()
            .flatten()
            .filter_map(|id| methods.get(&(*id, name)))
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>();
        if !own.is_empty() {
            return one(own);
        }
        let mut seen = BTreeSet::new();
        let mut level = vec![of];
        while !level.is_empty() {
            let found = level
                .iter()
                .filter_map(|id| methods.get(&(*id, name)))
                .flatten()
                .copied()
                .collect::<BTreeSet<_>>();
            if !found.is_empty() {
                return one(found);
            }
            seen.extend(level.iter().copied());
            level = level
                .iter()
                .filter_map(|id| above.get(id))
                .flatten()
                .copied()
                .filter(|id| !seen.contains(id))
                .collect();
        }
        None
    };
    let mut seen = pairs(edges_ro, true);
    let mut added = vec![];
    for rc in raw {
        let target = trait_of(rs(rc, "caller_nid"), rs(rc, "rust_dyn_trait"))
            .and_then(|of| method_of(of, rs(rc, "callee")));
        if let Some(target) = target {
            emit(&mut added, &mut seen, rc, target, "calls", true);
        }
    }
    drop(seen);
    append(edges, added);
}
/// Keep on each calling node the calls written as a path that no pass linked
/// (#133): a type's function without an edge, and those the extractor only
/// recorded to be counted. A module's function is kept where the calls are
/// bound (`bind_raw_calls`).
pub fn rust_unlinked_calls<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &[E]) {
    let calls = raw_calls_of(per)
        .filter_map(|rc| {
            let typ = rc.rec_get("rust_scope_type").and_then(Value::as_str);
            let call = |callee, root| crate::rust_unlinked::PathCall {
                caller: rs(rc, "caller_nid"),
                callee,
                qualifier: rs(rc, "scope_qualifier"),
                root,
                typ,
                file: rs(rc, "source_file"),
                line: rs(rc, "source_location"),
            };
            match rs(rc, "rust_unlinked") {
                "" if truthy(at(rc, "is_scoped_call"))
                    && crate::extractors::rust::path_type(rs(rc, "scope_qualifier")).is_some() =>
                {
                    Some((call(rs(rc, "callee"), ""), true))
                }
                "" => None,
                callee => Some((call(callee, rs(rc, "rust_scope_root")), false)),
            }
        })
        .collect::<Vec<_>>();
    if calls.is_empty() {
        return;
    }
    // The methods each such caller is linked to, by name and owner.
    let callers = calls
        .iter()
        .map(|(call, _)| call.caller)
        .collect::<FxHashSet<_>>();
    let called = edges
        .iter()
        .filter(|e| rs(*e, "relation") == "calls" && callers.contains(rs(*e, "source")))
        .map(|e| (rs(e, "target"), rs(e, "source")))
        .collect::<FxHashSet<_>>();
    let targets = called.iter().map(|(t, _)| *t).collect::<FxHashSet<_>>();
    let labels = nodes
        .iter()
        .map(|n| (s(n, "id"), s(n, "label")))
        .collect::<FxHashMap<_, _>>();
    let label = |id: &str| labels.get(id).copied().unwrap_or("");
    let mut owners: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    for e in edges.iter().filter(|e| rs(*e, "relation") == "method") {
        if targets.contains(rs(e, "target")) {
            owners
                .entry(rs(e, "target"))
                .or_default()
                .push(label(rs(e, "source")));
        }
    }
    let mut linked: FxHashSet<(&str, String, String)> = FxHashSet::default();
    for (target, caller) in &called {
        let name = label(target)
            .trim_start_matches('.')
            .trim_end_matches(['(', ')']);
        for owner in owners.get(target).into_iter().flatten() {
            let owner = crate::extractors::rust::type_last_segment(owner);
            linked.insert((caller, name.to_string(), owner));
        }
    }
    let paths = crate::symbol_resolution::RustPaths::default();
    let kept = calls
        .iter()
        .filter_map(|(call, may_be_linked)| {
            let (caller, entry) = call.entry(&paths)?;
            let typ = entry["type"].as_str().unwrap_or("").to_string();
            let known = (call.caller, call.callee.to_string(), typ);
            (!may_be_linked || !linked.contains(&known)).then_some((caller, entry))
        })
        .collect();
    crate::rust_unlinked::keep(nodes, kept);
}
pub fn rust_self_calls<P: PerFile, E: Rec>(per: &[P], nodes: &[Value], edges: &mut Vec<E>) {
    let mut labels: Index = BTreeMap::new();
    let mut impls: Index = BTreeMap::new();
    let mut declared: BTreeMap<String, usize> = BTreeMap::new();
    let mut generic: BTreeMap<String, i64> = BTreeMap::new();
    let mut methods: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let edges_ro: &[E] = edges;
    let contained = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<BTreeSet<_>>();
    let by_id = nodes
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<BTreeMap<_, _>>();
    for n in nodes
        .iter()
        .filter(|n| s(n, "source_file").ends_with(".rs"))
    {
        let (label, id) = (s(n, "label"), s(n, "id"));
        labels.entry(label.into()).or_default().push(id.into());
        if !s(n, "_rust_impl_key").is_empty() {
            impls
                .entry(s(n, "_rust_impl_key").into())
                .or_default()
                .push(id.into());
        }
        *declared.entry(label.into()).or_default() += usize::from(contained.contains(id));
        *generic.entry(label.into()).or_default() +=
            n["_rust_declaration_count"].as_i64().unwrap_or(0).max(0);
    }
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "method") {
        if let Some(n) = by_id.get(rs(e, "target")) {
            methods
                .entry((
                    rs(e, "source").into(),
                    s(n, "label")
                        .trim_matches(['(', ')'])
                        .trim_start_matches('.')
                        .into(),
                ))
                .or_default()
                .insert(rs(e, "target").into());
        }
    }
    let mut seen = pairs(edges_ro, true);
    let mut added = vec![];
    for raw in raw_calls_of(per) {
        let ty = rs(raw, "rust_self_type");
        if ty.is_empty() || rs(raw, "callee").is_empty() || rs(raw, "caller_nid").is_empty() {
            continue;
        }
        let ik = rs(raw, "rust_self_impl_key");
        let owners = if !ik.is_empty() {
            if generic.get(ty).copied().unwrap_or(0) != 1 {
                continue;
            }
            impls.get(ik)
        } else {
            if declared.get(ty).copied().unwrap_or(0) >= 2 {
                continue;
            }
            labels.get(ty)
        };
        let candidates = owners
            .into_iter()
            .flatten()
            .flat_map(|o| {
                methods
                    .get(&(o.clone(), rs(raw, "callee").into()))
                    .into_iter()
                    .flatten()
                    .cloned()
            })
            .collect::<BTreeSet<_>>();
        if candidates.len() == 1 {
            emit(
                &mut added,
                &mut seen,
                raw,
                candidates.iter().next().unwrap(),
                "calls",
                true,
            );
        }
    }
    drop((seen, labels, impls, declared, generic, methods));
    drop((contained, by_id));
    append(edges, added);
}

#[cfg(test)]
thread_local! {
    /// Tests: the member passes that ran on compact records, in order.
    pub(crate) static NATIVE_RUNS: std::cell::RefCell<Vec<&'static str>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(test)]
mod native_tests;

/// `_resolve_csharp_constructor_calls` (Graphify 0.9.104, #5054): link a C#
/// construction to the constructor overload it runs. `new X(a, b)` already
/// has a `calls` edge to the type X; this adds one to the X constructor whose
/// parameter count fits, and links a constructor's `: this(...)` to its own
/// type's overload and `: base(...)` to its base type's. Additive: the edge
/// to the type stays. Fail closed: the type is the one the caller's own
/// `calls` edges bound for that name (none, or two types of that name, give
/// no edge); `: base(...)` needs exactly one resolvable base and no
/// unresolved one; exactly one non-static constructor must accept the
/// argument count.
pub fn csharp_constructor_calls<P: PerFile, E: Rec>(
    per: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) {
    let records = per
        .iter()
        .flat_map(|r| r.raw_calls().into_iter().flatten())
        .filter(|rc| {
            rs(*rc, "lang") == "csharp"
                && (rc.rec_get("csharp_ctor_site").is_some_and(truthy)
                    || rc.rec_get("csharp_ctor_init").is_some_and(truthy))
        })
        .collect::<Vec<_>>();
    if records.is_empty() {
        return;
    }
    let node_by_id = nodes
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<FxHashMap<_, _>>();
    let edges_ro: &[E] = edges;
    let mut ctors_of: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    let mut owner_of: BTreeMap<String, String> = BTreeMap::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "method") {
        let Some(tnode) = node_by_id.get(rs(e, "target")) else {
            continue;
        };
        let Some(type_nid) = at(e, "source").as_str() else {
            continue;
        };
        if !is_csharp_constructor_node(tnode) {
            continue;
        }
        owner_of
            .entry(s(tnode, "id").into())
            .or_insert_with(|| type_nid.into());
        let bucket = ctors_of.entry(type_nid.into()).or_default();
        if bucket.iter().all(|c| c["id"] != tnode["id"]) {
            bucket.push(tnode);
        }
    }
    let pick = |type_nid: Option<&str>, argc: Option<i64>| -> Option<String> {
        let ctors = ctors_of
            .get(type_nid.unwrap_or(""))
            .into_iter()
            .flatten()
            .filter(|c| c["metadata"]["signature"] != "static")
            .collect::<Vec<_>>();
        if ctors.is_empty() {
            return None;
        }
        crate::extractors::engine_types::csharp_pick_overload(
            ctors.iter().map(|c| (s(c, "id"), &c["metadata"])),
            argc,
        )
        .map(str::to_string)
    };
    let bare = |label: &str| {
        label
            .chars()
            .filter(|c| crate::export::python_word(*c))
            .collect::<String>()
    };
    // caller -> bare type name -> {type id: confidence of the `new` edge}
    let callers = records
        .iter()
        .filter(|rc| rc.rec_get("csharp_ctor_site").is_some_and(truthy))
        .map(|rc| rs(*rc, "caller_nid").to_string())
        .collect::<BTreeSet<_>>();
    let mut built: BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>> = BTreeMap::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "calls") {
        if !callers.contains(rs(e, "source")) {
            continue;
        }
        let Some(tnode) = node_by_id.get(rs(e, "target")) else {
            continue;
        };
        if owner_of.contains_key(s(tnode, "id")) || !tnode.get("source_file").is_some_and(truthy) {
            continue;
        }
        let confidence = at(e, "confidence")
            .as_str()
            .filter(|c| !c.is_empty())
            .unwrap_or("INFERRED")
            .to_string();
        built
            .entry(rs(e, "source").into())
            .or_default()
            .entry(bare(s(tnode, "label")))
            .or_default()
            .insert(s(tnode, "id").into(), confidence);
    }
    let mut bases_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unresolved: BTreeSet<String> = BTreeSet::new();
    for e in edges_ro.iter().filter(|e| rs(*e, "relation") == "inherits") {
        let Some(derived) = at(e, "source").as_str() else {
            continue;
        };
        if !is_cs_file(at(e, "source_file")) {
            continue;
        }
        match node_by_id
            .get(rs(e, "target"))
            .filter(|n| n.get("source_file").is_some_and(truthy))
        {
            None => {
                unresolved.insert(derived.into());
            }
            Some(t) => {
                bases_of
                    .entry(derived.into())
                    .or_default()
                    .insert(s(t, "id").into());
            }
        }
    }
    let mut existing = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "calls")
        .map(|e| (at(e, "source").to_string(), at(e, "target").to_string()))
        .collect::<BTreeSet<_>>();
    let mut added: Vec<E> = vec![];
    for rc in records {
        let caller = rs(rc, "caller_nid");
        if caller.is_empty() {
            continue;
        }
        let mut confidence = "EXTRACTED".to_string();
        let type_nid: Option<String> = if rc.rec_get("csharp_ctor_site").is_some_and(truthy) {
            let site = string(at(rc, "csharp_ctor_site"));
            let Some(types) = built
                .get(caller)
                .and_then(|m| m.get(&site))
                .filter(|t| t.len() == 1)
            else {
                continue;
            };
            let (t, c) = types.iter().next().unwrap();
            confidence = c.clone();
            Some(t.clone())
        } else if at(rc, "csharp_ctor_init") == "this" {
            owner_of.get(caller).cloned()
        } else {
            let Some(owner) = owner_of.get(caller) else {
                continue;
            };
            let bases = bases_of.get(owner);
            if unresolved.contains(owner) || bases.is_none_or(|b| b.len() != 1) {
                continue;
            }
            bases.and_then(|b| b.iter().next().cloned())
        };
        let Some(target) = pick(type_nid.as_deref(), at(rc, "arity").as_i64()) else {
            continue;
        };
        if target == caller
            || !existing.insert((json!(caller).to_string(), json!(target).to_string()))
        {
            continue;
        }
        let score = if confidence == "EXTRACTED" { 1.0 } else { 0.85 };
        added.push(crate::resolver_registry::edge_record(json!({
            "source": caller,
            "target": target,
            "relation": "calls",
            "context": "call",
            "confidence": confidence,
            "confidence_score": score,
            "source_file": rc.rec_get("source_file").cloned().unwrap_or(json!("")),
            "source_location": at(rc, "source_location"),
            "weight": 1.0,
        })));
    }
    crate::resolver_registry::append_edges(edges, added);
}
/// `_resolve_cpp_member_calls` (#1547; Graphify 0.9.105 to 0.9.120): a C++
/// member call (`f.bar()`, `f->bar()`, `a.b->bar()`, `Foo::bar()`,
/// `this->bar()`) binds to the definition of its receiver's type, only when
/// that type resolves to exactly one definition (the god-node guard).
///
/// A receiver chain is typed from the lexical binding of its root, or the
/// caller's class fields, then field by field through each class and its
/// non-virtual bases, by literal case-sensitive identities through the
/// persisted scope, alias and include facts ([`CppTypeLookup`]). A scoped
/// call names its type in source. A receiver that cannot be typed is
/// skipped (no guess); a typed one declared nowhere in the corpus is parked
/// for a merged graph (#3152).
///
/// [`CppTypeLookup`]: crate::cpp_resolution::CppTypeLookup
pub fn cpp_members<P: PerFile, E: Rec>(per: &[P], nodes: &mut [Value], edges: &mut Vec<E>) {
    use crate::cpp_resolution::{CppTypeLookup, Owner};
    let nodes_ro: &[Value] = nodes;
    let edges_ro: &[E] = edges;
    let mut tables: FxHashMap<&str, &serde_json::Map<String, Value>> = FxHashMap::default();
    for r in per {
        let entry = r.at("cpp_type_table");
        if let Some(table) = entry["table"].as_object()
            && !s(entry, "path").is_empty()
        {
            tables.insert(s(entry, "path"), table);
        }
    }
    let cpp_key = |label: &str| key(label, "cpp");
    let contained = edges_ro
        .iter()
        .filter(|e| rs(*e, "relation") == "contains")
        .map(|e| rs(e, "target"))
        .collect::<FxHashSet<_>>();
    let mut node_by_id: FxHashMap<&str, &Value> = FxHashMap::default();
    let mut type_defs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    // Free functions and members by qualified name (`util::greet`), for a
    // namespace-qualified call from another file (Graphify 0.9.131, #6098).
    let mut qualified_callables: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    for n in nodes_ro {
        node_by_id.insert(s(n, "id"), n);
        if !s(n, "source_file").is_empty()
            && contained.contains(s(n, "id"))
            && is_type_like_definition(n)
        {
            type_defs
                .entry(cpp_key(s(n, "label")))
                .or_default()
                .push(s(n, "id"));
        }
        if let Some(qualified) = n.get("_cpp_qualified").and_then(Value::as_str)
            && qualified.contains("::")
            && n.get("_callable").is_some_and(truthy)
            && contained.contains(s(n, "id"))
        {
            qualified_callables
                .entry(qualified)
                .or_default()
                .push(s(n, "id"));
        }
    }
    // `_resolve_cpp_namespace_callee`: `::util::greet()` names the root;
    // `util::greet()` is looked up from the call's scope outwards, and the
    // first level with any candidate binds only a unique one.
    let namespace_callee = |receiver: &str, callee: &str, scope: &str| -> Option<String> {
        let unique = |found: Option<&Vec<&str>>| -> Option<Option<String>> {
            let found = found.filter(|f| !f.is_empty())?;
            Some((found.len() == 1).then(|| found[0].to_string()))
        };
        if let Some(rooted) = receiver.strip_prefix("::") {
            let rooted = rooted.trim_start_matches(':');
            return unique(qualified_callables.get(format!("{rooted}::{callee}").as_str()))
                .flatten();
        }
        let parts: Vec<&str> = scope.split("::").filter(|p| !p.is_empty()).collect();
        for depth in (0..=parts.len()).rev() {
            let mut prefix = parts[..depth].to_vec();
            prefix.push(receiver);
            let key = format!("{}::{callee}", prefix.join("::"));
            if let Some(hit) = unique(qualified_callables.get(key.as_str())) {
                return hit;
            }
        }
        None
    };
    // A class owns its members through `method` edges (out-of-line
    // definitions) and `defines` edges (in-class declarations); `method`
    // wins a key both give.
    let mut method_index: FxHashMap<(&str, String), &str> = FxHashMap::default();
    let mut enclosing: FxHashMap<&str, &str> = FxHashMap::default();
    let mut exact_methods: FxHashMap<(&str, String), BTreeSet<&str>> = FxHashMap::default();
    for rel in ["defines", "method"] {
        let mut grouped: FxHashMap<(&str, String), BTreeSet<&str>> = FxHashMap::default();
        for e in edges_ro.iter().filter(|e| rs(*e, "relation") == rel) {
            let (source, target) = (rs(e, "source"), rs(e, "target"));
            let Some(t) = node_by_id.get(target) else {
                continue;
            };
            enclosing.entry(target).or_insert(source);
            method_index.insert((source, cpp_key(s(t, "label"))), target);
            let label = s(t, "label");
            if let Some(bare) = label.strip_suffix("()") {
                let bare = bare.trim_start_matches('.');
                let name = bare.rsplit("::").next().unwrap_or(bare);
                grouped
                    .entry((source, name.to_string()))
                    .or_default()
                    .insert(target);
            }
        }
        exact_methods.extend(grouped);
    }
    // `Class::method()` nodes no class owns (a macro-heavy class body the
    // grammar could not read, #2348).
    let mut qualified_methods: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    for n in nodes_ro {
        let label = s(n, "label");
        if !s(n, "source_file").is_empty() && label.ends_with("()") && label.contains("::") {
            qualified_methods.entry(label).or_default().push(s(n, "id"));
        }
    }
    let lookup = CppTypeLookup::new(nodes_ro.iter(), edges_ro.iter());
    let single = |set: Option<&BTreeSet<&str>>| -> Option<String> {
        set.filter(|m| m.len() == 1)
            .and_then(|m| m.iter().next())
            .map(|m| m.to_string())
    };
    fn node_or<'a>(lookup: &'a CppTypeLookup, empty: &'a Value, id: &str) -> &'a Value {
        lookup.node(id).unwrap_or(empty)
    }
    let empty = Value::Null;
    let node_of = |id: &str| node_or(&lookup, &empty, id);
    let text_of = |v: &Value| v.as_str().unwrap_or("").to_string();
    let byte = |raw: &P::R, k: &str| raw.rec_get(k).and_then(Value::as_u64).map(|b| b as usize);
    let chain_of = |raw: &P::R| -> Vec<(String, String)> {
        raw.rec_get("cpp_receiver_chain")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|pair| {
                Some((
                    pair.get(0)?.as_str()?.to_string(),
                    pair.get(1)?.as_str()?.to_string(),
                ))
            })
            .collect()
    };
    let resolve_chain = |raw: &P::R, caller: &str| -> Option<String> {
        let chain = chain_of(raw);
        let (root, _) = chain.first()?;
        let owner = enclosing.get(caller).copied().unwrap_or("");
        let mut owner_node = node_of(owner);
        let mut scope = Some(text_of(&owner_node["_cpp_qualified"]))
            .filter(|q| !q.is_empty())
            .unwrap_or_else(|| {
                raw.rec_get("cpp_receiver_scope")
                    .map(text_of)
                    .unwrap_or_default()
            });
        let declared = raw.rec_get("cpp_receiver_type");
        let mut name = if root == "this" {
            format!("{}*", text_of(&owner_node["_cpp_qualified"]))
        } else if let Some(declared) = declared {
            text_of(declared)
        } else {
            let Owner::Found(field_owner) = (if owner.is_empty() {
                Owner::Absent
            } else {
                lookup.member_owner(owner, root, "field")
            }) else {
                return None;
            };
            owner_node = node_of(&field_owner);
            scope = text_of(&owner_node["_cpp_qualified"]);
            text_of(&owner_node["_cpp_fields"][root.as_str()])
        };
        let call_file = rs(raw, "source_file").to_string();
        let use_position = byte(raw, "cpp_call_byte").unwrap_or(0);
        let mut position = byte(raw, "cpp_receiver_byte").unwrap_or(use_position);
        let mut source = call_file.clone();
        if root != "this" && declared.is_none() {
            if let Some(file) = owner_node["source_file"].as_str() {
                source = file.to_string();
            }
            if let Some(at) = owner_node["_cpp_field_positions"][root.as_str()].as_u64() {
                position = at as usize;
            }
        }
        let mut type_nid = String::new();
        for (index, (member, operator)) in chain.iter().enumerate() {
            if index > 0 {
                let Owner::Found(field_owner) = lookup.member_owner(&type_nid, member, "field")
                else {
                    return None;
                };
                let owner_node = node_of(&field_owner);
                name = text_of(&owner_node["_cpp_fields"][member.as_str()]);
                scope = text_of(&owner_node["_cpp_qualified"]);
                if let Some(file) = owner_node["source_file"].as_str() {
                    source = file.to_string();
                }
                position = owner_node["_cpp_field_positions"][member.as_str()]
                    .as_u64()
                    .unwrap_or(0) as usize;
            }
            type_nid = lookup.resolve(
                &name,
                &scope,
                &source,
                position,
                operator,
                Some((&call_file, use_position)),
            )?;
        }
        Some(type_nid)
    };
    // The bare type name of a single-element chain on a typed local, so a
    // call onto a class declared in no local file can be parked (#3152).
    let chain_park_name = |raw: &P::R| -> Option<String> {
        static SMART: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"^std::(?:unique_ptr|shared_ptr)\s*<\s*((?:::)?[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)\s*>$",
            )
            .unwrap()
        });
        static QUALIFIERS: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"\b(const|volatile)\b").unwrap());
        static BARE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^[A-Za-z_]\w*$").unwrap());
        let chain = chain_of(raw);
        if chain.len() != 1 {
            return None;
        }
        let declared = raw.rec_get("cpp_receiver_type")?;
        let stripped = QUALIFIERS.replace_all(declared.as_str().unwrap_or(""), "");
        let mut name = stripped.trim().to_string();
        if chain[0].1 == "->" {
            if let Some(smart) = SMART.captures(&name) {
                name = smart[1].to_string();
            } else if let Some(pointee) = name.strip_suffix('*') {
                name = pointee.trim().to_string();
            } else {
                return None;
            }
        }
        let name = name.strip_prefix("::").unwrap_or(&name).to_string();
        BARE.is_match(&name).then_some(name)
    };
    let mut seen: Seen = pairs(edges_ro, false);
    let mut parked = Vec::new();
    let mut added = vec![];
    for raw in raw_calls_of(per) {
        if !raw.rec_get("is_member_call").is_some_and(truthy) {
            continue;
        }
        let (receiver, callee, caller) = (
            rs(raw, "receiver"),
            rs(raw, "callee"),
            rs(raw, "caller_nid"),
        );
        if receiver.is_empty() || callee.is_empty() || caller.is_empty() {
            continue;
        }
        // A `.h` routes to the C++ or Objective-C extractor by content: the
        // extractor's `lang` tag, not the suffix, decides.
        if rs(raw, "lang") != "cpp" {
            continue;
        }
        let file = rs(raw, "source_file");
        let has_chain = raw.rec_get("cpp_receiver_chain").is_some();
        let scoped = raw.rec_get("cpp_scoped_call").is_some_and(truthy);
        let mut fallback_label: Option<String> = None;
        let mut ns_target: Option<String> = None;
        let type_nid: String;
        let exact: bool;
        if has_chain {
            let Some(found) = resolve_chain(raw, caller) else {
                let park_name = chain_park_name(raw);
                if let Some(name) = park_name {
                    let owner = node_of(enclosing.get(caller).copied().unwrap_or(""));
                    let scope = Some(text_of(&owner["_cpp_qualified"]))
                        .filter(|q| !q.is_empty())
                        .unwrap_or_else(|| {
                            raw.rec_get("cpp_receiver_scope")
                                .map(text_of)
                                .unwrap_or_default()
                        });
                    let at = byte(raw, "cpp_receiver_byte")
                        .or_else(|| byte(raw, "cpp_call_byte"))
                        .unwrap_or(0);
                    if !lookup.is_alias(&name, &scope, file, at)
                        && type_defs.get(&cpp_key(&name)).is_none_or(Vec::is_empty)
                    {
                        parked.push((caller.to_string(), callee.to_string(), name, raw));
                    }
                }
                continue;
            };
            type_nid = found;
            exact = receiver == "this" && chain_of(raw).len() == 1;
        } else if scoped {
            let scope = raw
                .rec_get("cpp_call_scope")
                .map(text_of)
                .unwrap_or_default();
            let at = byte(raw, "cpp_call_byte").unwrap_or(0);
            match lookup.resolve(receiver, &scope, file, at, ".", None) {
                Some(found) => {
                    type_nid = found;
                    fallback_label = Some(format!("{receiver}::{callee}()"));
                }
                None => {
                    // No type: `util::greet()` may name a namespace's free
                    // function (Graphify 0.9.131, #6098).
                    let alias = lookup.is_alias(receiver, &scope, file, at);
                    if !alias {
                        ns_target = namespace_callee(receiver, callee, &scope);
                    }
                    if ns_target.is_none() {
                        if upper(receiver)
                            && !alias
                            && type_defs.get(&cpp_key(receiver)).is_none_or(Vec::is_empty)
                        {
                            parked.push((
                                caller.to_string(),
                                callee.to_string(),
                                receiver.to_string(),
                                raw,
                            ));
                        }
                        continue;
                    }
                    type_nid = String::new();
                }
            }
            exact = true;
        } else if receiver == "this" {
            let Some(owner) = enclosing.get(caller) else {
                continue;
            };
            type_nid = owner.to_string();
            exact = true;
        } else if upper(receiver) {
            fallback_label = Some(format!("{receiver}::{callee}()"));
            let found = type_defs
                .get(&cpp_key(receiver))
                .map(Vec::as_slice)
                .unwrap_or_default();
            if let [one] = found {
                type_nid = one.to_string();
                exact = true;
            } else {
                // A capitalized receiver is often a variable (#3215).
                let typed = tables
                    .get(file)
                    .and_then(|t| t.get(receiver))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if typed.is_empty() {
                    if found.is_empty() {
                        parked.push((
                            caller.to_string(),
                            callee.to_string(),
                            receiver.to_string(),
                            raw,
                        ));
                    }
                    continue;
                }
                let Some([one]) = type_defs.get(&cpp_key(typed)).map(Vec::as_slice) else {
                    continue;
                };
                type_nid = one.to_string();
                exact = false;
            }
        } else {
            let typed = tables
                .get(file)
                .and_then(|t| t.get(receiver))
                .and_then(Value::as_str)
                .unwrap_or("");
            if typed.is_empty() {
                continue;
            }
            let found = type_defs
                .get(&cpp_key(typed))
                .map(Vec::as_slice)
                .unwrap_or_default();
            match found {
                [] => {
                    parked.push((
                        caller.to_string(),
                        callee.to_string(),
                        typed.to_string(),
                        raw,
                    ));
                    continue;
                }
                [one] => type_nid = one.to_string(),
                _ => continue,
            }
            exact = false;
        }
        let exact_hit = if ns_target.is_some() {
            ns_target.clone()
        } else {
            single(exact_methods.get(&(type_nid.as_str(), callee.to_string())))
        };
        let mut method = if ns_target.is_some() || has_chain || scoped {
            exact_hit
        } else {
            // The folded key joins `bar` / `_bar` / `Bar`: the exact spelling
            // wins when the type has exactly one member so named.
            exact_hit.or_else(|| {
                method_index
                    .get(&(type_nid.as_str(), cpp_key(callee)))
                    .map(|m| m.to_string())
            })
        };
        if method.is_none()
            && ns_target.is_none()
            && let Owner::Found(owner) = lookup.member_owner(&type_nid, callee, "method")
            && owner != type_nid
        {
            method = single(exact_methods.get(&(owner.as_str(), callee.to_string())));
        }
        if method.is_none()
            && let Some(label) = &fallback_label
            && let Some([one]) = qualified_methods.get(label.as_str()).map(Vec::as_slice)
        {
            method = Some(one.to_string());
        }
        let relation = if method.is_some() {
            "calls"
        } else {
            "references"
        };
        let target = method.unwrap_or(type_nid);
        if target == caller || !seen.insert(caller, &target) {
            continue;
        }
        let mut edge = json!({"source":caller,"target":target,"relation":relation,"context":"call","confidence":if exact {"EXTRACTED"} else {"INFERRED"},"confidence_score":if exact {1.0} else {0.85},"source_file":file,"source_location":raw.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0});
        if let Some(meta) = raw.rec_get("metadata").filter(|m| m.is_object()) {
            edge["metadata"] = meta.clone();
        }
        added.push(edge);
    }
    drop(seen);
    drop(node_by_id);
    append(edges, added);
    apply_parks(nodes, parked, "cpp");
}

#[cfg(test)]
mod kotlin_text_package_tests {
    use super::kotlin_text_package;

    #[test]
    fn the_first_statement_names_the_package() {
        for (text, package) in [
            ("package a.b\nclass C", "a.b"),
            ("\u{feff}package a.b; class C", "a.b"),
            ("#!/usr/bin/env kotlin\n// é\npackage a", "a"),
            (
                "/* é /* nested */ package x */\n package  a.`in` // why\n",
                "a.`in`",
            ),
            (
                "@file:JvmName(\"A) \\\" package x\")\n@file:[Suppress(\"é\") B]\npackage a",
                "a",
            ),
            ("@file:A(\"\"\"é\n\"\npackage x\"\"\")\npackage a", "a"),
            ("class C\npackage a", ""),
            ("packages.first()", ""),
            ("/* open", ""),
            ("@file:A(\"open", ""),
            ("@file:A(\"\\", ""),
            ("package", ""),
            ("", ""),
        ] {
            assert_eq!(kotlin_text_package(text), package, "{text:?}");
        }
    }
}
