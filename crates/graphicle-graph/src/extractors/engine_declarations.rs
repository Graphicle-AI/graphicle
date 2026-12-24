// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py
//! Class, field and signature traversal for the shared engine.
use super::{
    base::make_id,
    engine::{Engine, ts_decorator_name},
    engine_scope::*,
    engine_types::*,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tree_sitter::Node;
fn upper(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}
impl<'a, 't> Engine<'a, 't> {
    pub(crate) fn class(&mut self, n: Node<'t>, parent: Option<&str>) {
        let t = n.kind_name();
        let mut name = match self.name(n) {
            Some(name) => name,
            // A Scala 3 anonymous given (`given Show[Int] with`) is named
            // after the type it implements (0.9.85, #4130).
            None if self.is("scala") && t == "given_definition" => {
                scala_given_synthetic_name(n, self.source)
            }
            None => return,
        };
        let line = n.start_position().row + 1;
        let mut segments = vec![];
        let absolute = self.is("ruby") && name.starts_with("::");
        if self.is("ruby") {
            segments = name.split("::").map(str::to_string).collect::<Vec<_>>();
            let mut all = self.ruby_namespace.clone();
            all.extend(segments.clone());
            name = all.join("::");
        }
        // C#: the arity is part of a generic type's id (`` Effect`1 ``), so a
        // generic and a non-generic type of one name stay apart (0.9.83,
        // #4249); the label is unchanged.
        let mut name_for_id = name.clone();
        if self.is("c_sharp") {
            name_for_id = csharp_type_name_for_id(n, &name);
        }
        let mut id = make_id([
            self.stem.as_str(),
            self.namespace.join(".").as_str(),
            name_for_id.as_str(),
        ]);
        // A nested type is qualified by its enclosing type in every language
        // but Ruby, whose label already carries the scope (Python 0.9.81,
        // #4228; all languages Graphify 0.9.110, #5185).
        if !self.is("ruby")
            && let Some(parent) = parent
        {
            id = make_id([parent, name_for_id.as_str()]);
        }
        if self.is("c_sharp") {
            // `Pair` / `_Pair` in one file share an id otherwise (#4415).
            id = python_underscore_salted_nid(&id, &name, &self.csharp_type_groups);
        }
        // A module-level class colliding with a function or class is salted
        // apart (`Session` / `session()`, `Foo` / `FOO`, 0.9.92, #2810).
        if self.is("python") && parent.is_none() {
            id = python_underscore_salted_nid(&id, &name, &self.underscore);
        }
        let mut meta = json!({});
        if self.is("c_sharp") {
            if parent.is_some() {
                meta["is_nested_type"] = json!(true);
            }
            if [
                "class_declaration",
                "struct_declaration",
                "interface_declaration",
                "record_declaration",
            ]
            .contains(&t)
                && children(n)
                    .iter()
                    .any(|c| c.kind_name() == "modifier" && self.text(*c) == "partial")
            {
                meta["is_partial"] = json!(true);
            }
        }
        if self.is("python")
            && let Some(bases) = n.child_by_field_name("superclasses")
            && children(bases).iter().any(|c| {
                c.is_named()
                    && !matches!(c.kind_name(), "keyword_argument" | "comment")
                    && python_base_name_node(*c).is_none()
            })
        {
            // Only a bare or parameterized name base (`Base`, `Base[T]`,
            // Graphify 0.9.113) becomes an `inherits` edge; a base the edges
            // cannot show (`mod.Base`, a call) still sits in the MRO (0.9.81).
            meta["python_opaque_bases"] = json!(true);
        }
        if self.is("ruby") {
            if absolute {
                meta["ruby_lookup_unsafe"] = json!(true);
            }
            if self.seen.contains(&id) {
                meta["ruby_reopened"] = json!(true);
            }
            if find_body(n, self.config)
                .is_some_and(|b| super::engine_ruby::lookup_barrier(b, self.source))
            {
                meta["ruby_lookup_unsafe"] = json!(true);
            }
        }
        // A class whose id is the file's gets its own (Graphify 0.9.98, #4854).
        let id = self.decl_id(&id, &name, "type");
        self.add_node(&id, &name, line, None, meta.clone());
        // Every type records its path within its namespace or package,
        // enclosing types first; a Java type also its package and imports,
        // the context its type names resolve in (Graphify 0.9.110, #5185).
        let type_path = match parent.and_then(|p| self.type_paths.get(p)) {
            Some(outer) if !outer.is_empty() && !self.is("ruby") => {
                format!("{outer}.{name_for_id}")
            }
            _ => name_for_id.clone(),
        };
        self.type_paths.insert(id.clone(), type_path.clone());
        let java = self.is("java").then(|| {
            json!({"path": type_path, "package": self.java_package, "imports": self.java_imports})
        });
        if let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == id.as_str()) {
            let mut merged = node["metadata"].as_object().cloned().unwrap_or_default();
            merged.insert("type_path".into(), json!(type_path));
            node["metadata"] = Value::Object(crate::security::sanitize_metadata(Some(
                &Value::Object(merged),
            )));
            if let Some(java) = java {
                node["_java_type"] = java;
            }
        }
        // The explicitly declared properties of a top-level, non-generic
        // object alias or interface, read by typed property-path receivers
        // (Graphify 0.9.123, 809666e5, #5585).
        if self.is("typescript")
            && matches!(t, "type_alias_declaration" | "interface_declaration")
            && n.child_by_field_name("type_parameters").is_none()
            && let Some(name_node) = n.child_by_field_name("name")
        {
            // The first module-scope declaration of the name, emitted under
            // it: a lone one records its shape and required direct methods;
            // merged interfaces record their members as their method nodes
            // are emitted (Graphify 0.9.124, 0da66db2, #5612).
            let class_types = &self.config.class_types;
            let (scope, declarations) = super::engine_scope::ts_receiver_type_declarations(
                name_node,
                &name,
                self.source,
                &|kind| class_types.contains(kind),
            );
            let labelled = self
                .nodes
                .iter()
                .find(|v| v["id"] == id.as_str())
                .is_some_and(|v| v["label"] == name.as_str());
            if scope.is_some_and(|s| s.kind_name() == "program")
                && declarations.first() == Some(&n)
                && labelled
            {
                if declarations.len() == 1 {
                    let value = n.child_by_field_name(if t == "type_alias_declaration" {
                        "value"
                    } else {
                        "body"
                    });
                    if let Some(value) = value.filter(|v| v.kind_name() != "type_identifier") {
                        if let Some(shape) = self.ts_property_shape(Some(value))
                            && let Some(node) =
                                self.nodes.iter_mut().find(|v| v["id"] == id.as_str())
                        {
                            node["_ts_property_shape"] = shape;
                        }
                        let body = if t == "interface_declaration" {
                            Some(value)
                        } else {
                            self.ts_object_literal_body(value)
                        };
                        let required = body
                            .map(|b| {
                                super::engine_scope::ts_required_direct_methods(&[b], self.source)
                            })
                            .unwrap_or_default();
                        if !required.is_empty()
                            && let Some(node) =
                                self.nodes.iter_mut().find(|v| v["id"] == id.as_str())
                        {
                            node["_ts_required_direct_methods"] =
                                json!(required.iter().map(|(m, _)| m).collect::<Vec<_>>());
                        }
                    }
                } else {
                    let bodies =
                        super::engine_scope::ts_merged_interface_bodies(scope, &declarations);
                    for (member_name, member) in
                        super::engine_scope::ts_required_direct_methods(&bodies, self.source)
                    {
                        self.ts_merged_methods
                            .insert(member.id(), (id.clone(), member_name));
                    }
                }
            }
        }
        if self.is("cpp") {
            let qualified = cpp_qualified_name(n, &name, self.source);
            // Whether this is a plain forward declaration or definition the
            // forward fold may join (Graphify 0.9.106, dd8a3148).
            if let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == id.as_str()) {
                let seen = node.get("_cpp_class_kind").is_some();
                let kind = super::engine_cpp::cpp_class_kind(n, &qualified, seen, self.source);
                node["_cpp_class_kind"] = json!(kind);
            }
            self.note_cpp_qualified(&id, qualified);
            // A class body's field types and lookup facts, read back by the
            // member resolver (Graphify 0.9.105, 0.9.106).
            if n.child_by_field_name("body").is_some() {
                let mut positions = std::collections::BTreeMap::new();
                let fields = super::engine_cpp::cpp_class_fields(n, self.source, &mut positions);
                let lookup = super::engine_cpp::cpp_class_lookup_facts(n, self.source);
                if let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == id.as_str()) {
                    node["_cpp_field_positions"] = json!(positions);
                    node["_cpp_fields"] = json!(fields);
                    node["_cpp_lookup"] = lookup;
                }
            }
        }
        if self.is("ruby")
            && meta.as_object().is_some_and(|m| !m.is_empty())
            && let Some(node) = self.nodes.iter_mut().find(|v| v["id"] == id)
        {
            if !node["metadata"].is_object() {
                node["metadata"] = json!({});
            }
            node["metadata"]
                .as_object_mut()
                .unwrap()
                .extend(meta.as_object().unwrap().clone());
        }
        self.callable.insert(id.clone());
        self.classes.insert(id.clone());
        let owner = parent
            .filter(|p| *p != id)
            .unwrap_or(&self.file)
            .to_string();
        self.edge(&owner, &id, "contains", line, None, Value::Null);
        if self.is("c_sharp")
            && t != "interface_declaration"
            && let Some(primary) = children(n)
                .into_iter()
                .find(|c| c.kind_name() == "parameter_list")
        {
            // `class Foo(int x)` / `record R(int A)`: the primary constructor
            // is one of Foo's constructors, so `new Foo(1)` weighs it against
            // the explicit ones (Graphify 0.9.104, #5054).
            self.csharp_add_constructor(&id, &name, n, Some(primary), line, false);
        }
        if self.js() {
            self.ts_decorators(n, &id);
        }
        if self.is("python")
            && let Some(args) = n.child_by_field_name("superclasses")
        {
            for base in children(args).into_iter().filter_map(python_base_name_node) {
                let name = self.text(base);
                let target = self.ensure(&name, true);
                self.edge(&id, &target, "inherits", line, None, Value::Null);
            }
        }
        if self.is("swift") {
            if children(n).iter().any(|c| c.kind_name() == "extension") {
                self.swift_extensions.push(json!({"nid":id,"label":name}));
            }
            let mut first = true;
            for c in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "inheritance_specifier")
            {
                if let Some(base) = first_child(c, &["user_type", "type_identifier"]) {
                    let name = if base.kind_name() == "user_type" {
                        swift_user_type_name(Some(base), self.source)
                    } else {
                        Some(self.text(base))
                    };
                    if let Some(name) = name {
                        let target = self.ensure(&name, false);
                        let rel = if t == "protocol_declaration" {
                            "inherits"
                        } else {
                            swift_classify_base(
                                &name,
                                swift_declaration_keyword(n),
                                first,
                                &self.protocols,
                                &self.swift_classes,
                            )
                        };
                        first = false;
                        self.edge(&id, &target, rel, line, None, Value::Null);
                        if let Some(args) = first_child(base, &["type_arguments"]) {
                            for a in named(args) {
                                self.type_refs(&id, Some(a), line, "generic_arg", true, false);
                            }
                        }
                    }
                }
            }
        }
        if self.is("php") {
            for c in children(n) {
                let rel = match c.kind_name() {
                    "base_clause" => "inherits",
                    "class_interface_clause" => "implements",
                    _ => continue,
                };
                for sub in children(c)
                    .into_iter()
                    .filter(|s| matches!(s.kind_name(), "name" | "qualified_name"))
                {
                    if let Some(name) = php_name_text(Some(sub), self.source) {
                        let target = self.ensure(&name, false);
                        self.edge(
                            &id,
                            &target,
                            rel,
                            c.start_position().row + 1,
                            None,
                            Value::Null,
                        );
                    }
                }
            }
            if let Some(b) = find_body(n, self.config) {
                for c in children(b)
                    .into_iter()
                    .filter(|c| c.kind_name() == "use_declaration")
                {
                    for sub in children(c)
                        .into_iter()
                        .filter(|s| matches!(s.kind_name(), "name" | "qualified_name"))
                    {
                        if let Some(name) = php_name_text(Some(sub), self.source) {
                            let target = self.ensure(&name, false);
                            self.edge(
                                &id,
                                &target,
                                "mixes_in",
                                c.start_position().row + 1,
                                None,
                                Value::Null,
                            );
                        }
                    }
                }
            }
        }
        if self.is("kotlin") {
            // A `class` (not an interface or object) may name a bare
            // superclass: `class Secondary : Base` with a secondary
            // constructor calling `super()` (Graphify 0.9.131, #6110).
            let kotlin_class = children(n).iter().any(|c| c.kind_name() == "class");
            if n.parent().is_some_and(|p| p.parent().is_none())
                && matches!(t, "class_declaration" | "object_declaration")
            {
                let fun = children(n).iter().any(|c| c.kind_name() == "fun");
                self.kotlin_local_types.insert(name.clone(), fun);
                if t == "object_declaration" {
                    self.kotlin_file_objects.insert(name.clone());
                }
            }
            if kotlin_class
                && let Some(node) = self.nodes.iter_mut().rev().find(|v| v["id"] == id.as_str())
            {
                node["_kotlin_class"] = json!(true);
            }
            // A top-level `typealias Name = Type` lets a return type name
            // its target. A qualified `other.Router` never binds a local
            // `Router` by its last segment (Graphify 0.9.131, #6106).
            if n.kind_name() == "type_alias" && n.parent().is_some_and(|p| p.parent().is_none()) {
                let mut target = named(n)
                    .into_iter()
                    .find(|c| matches!(c.kind_name(), "user_type" | "nullable_type"));
                if let Some(t) = target.filter(|t| t.kind_name() == "nullable_type") {
                    target = named(t).into_iter().find(|c| c.kind_name() == "user_type");
                }
                if let Some(target) = target
                    && !children(target).iter().any(|c| c.kind_name() == ".")
                {
                    if let Some(alias_type) =
                        super::engine_calls::kotlin_type_name(Some(target), self.source)
                        && !alias_type.is_empty()
                        && !kotlin_type_parameters_in_scope(n, self.source).contains(&alias_type)
                    {
                        self.kotlin_aliases.insert(name.clone(), alias_type);
                    }
                    // The alias references its target type (generic
                    // arguments included), never itself (Graphify 0.9.132,
                    // #6221).
                    let mut refs = vec![];
                    super::engine_types::kotlin_collect_type_refs(
                        Some(target),
                        self.source,
                        false,
                        &mut refs,
                    );
                    for (ref_name, role) in refs {
                        let target_id = self.ensure(&ref_name, true);
                        if target_id != id {
                            self.edge(
                                &id,
                                &target_id,
                                "references",
                                line,
                                (role == "generic_arg").then_some("generic_arg"),
                                Value::Null,
                            );
                        }
                    }
                }
            }
            let type_path = self.type_paths.get(&id).cloned();
            for (base, rel, ty) in self.kotlin_bases(n) {
                if let Some(path) = &type_path {
                    self.kotlin_type_bases
                        .entry(path.clone())
                        .or_default()
                        .insert(base.clone());
                }
                let target = self.ensure(&base, true);
                self.edge(&id, &target, rel, line, None, Value::Null);
                // The written name stays until the JVM index can tell
                // whether this bare supertype is a class or an interface.
                if kotlin_class
                    && ty
                        .parent()
                        .is_some_and(|p| p.kind_name() == "delegation_specifier")
                {
                    let written = children(ty)
                        .into_iter()
                        .filter(|c| {
                            matches!(
                                c.kind_name(),
                                "identifier" | "simple_identifier" | "type_identifier"
                            )
                        })
                        .map(|c| super::base::read_text(c, self.source))
                        .collect::<Vec<_>>()
                        .join(".");
                    if !written.is_empty()
                        && let Some(edge) = self.edges.last_mut()
                    {
                        edge["_kotlin_supertype"] = json!(written);
                    }
                }
                if let Some(args) = first_child(ty, &["type_arguments"]) {
                    for a in named(args) {
                        self.type_refs(&id, Some(a), line, "generic_arg", true, false);
                    }
                }
            }
            self.kotlin_annotations(n, &id, line, true);
            // #3848: `class Foo(val repo: Repo)` declares a property, so its type
            // is a field reference; plain constructor parameters are not.
            for ctor in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "primary_constructor")
            {
                for list in children(ctor)
                    .into_iter()
                    .filter(|c| c.kind_name() == "class_parameters")
                {
                    for p in children(list)
                        .into_iter()
                        .filter(|c| c.kind_name() == "class_parameter")
                    {
                        let parts = children(p);
                        if !parts.iter().any(|c| matches!(c.kind_name(), "val" | "var")) {
                            continue;
                        }
                        let Some(ty) = parts.iter().copied().find(|c| {
                            matches!(
                                c.kind_name(),
                                "user_type" | "nullable_type" | "type_reference"
                            )
                        }) else {
                            continue;
                        };
                        let p_line = p.start_position().row + 1;
                        self.refs(&id, Some(ty), p_line, "field", false);
                        self.kotlin_annotations(p, &id, p_line, true);
                    }
                }
            }
        }
        if self.is("ruby") {
            if let Some(sup) = n.child_by_field_name("superclass")
                && let Some(base) = first_child(sup, &["constant", "scope_resolution"])
            {
                let raw = self.text(base).trim().to_string();
                let name = raw.rsplit("::").next().unwrap_or("");
                if !name.is_empty() {
                    let target = self.ensure(name, true);
                    let scopes: Vec<_> = self.ruby_lexical.iter().rev().collect();
                    self.edge(
                        &id,
                        &target,
                        "inherits",
                        line,
                        None,
                        json!({"ruby_superclass_ref":raw,"ruby_lexical_scopes":scopes}),
                    );
                }
            }
            if let Some(b) = find_body(n, self.config) {
                // An `include`/`prepend` in a `class << self` block mixes in
                // like `extend` in the body; `class << other` is another
                // object's singleton (Graphify 0.9.113).
                let mut stmts = children(b);
                for sc in children(b) {
                    if sc.kind_name() == "singleton_class"
                        && sc
                            .child_by_field_name("value")
                            .is_some_and(|v| v.kind_name() == "self")
                        && let Some(body) = sc.child_by_field_name("body")
                    {
                        stmts.extend(children(body));
                    }
                }
                for stmt in stmts {
                    if stmt.kind_name() != "call" || stmt.child_by_field_name("receiver").is_some()
                    {
                        continue;
                    }
                    let Some(m) = stmt.child_by_field_name("method") else {
                        continue;
                    };
                    if !["include", "extend", "prepend"].contains(&self.text(m).as_str()) {
                        continue;
                    }
                    if let Some(args) = stmt.child_by_field_name("arguments") {
                        for a in children(args)
                            .into_iter()
                            .filter(|a| matches!(a.kind_name(), "constant" | "scope_resolution"))
                        {
                            let module = self.text(a).trim().to_string();
                            if !module.is_empty() {
                                self.mixins.push(json!({"caller_nid":id,"callee":module,"is_mixin":true,"source_file":self.path,"source_location":format!("L{}",stmt.start_position().row+1)}));
                            }
                        }
                    }
                }
            }
        }
        if self.is("c_sharp") {
            let params = csharp_type_parameters_in_scope(n, self.source);
            if let Some(list) = first_child(n, &["base_list"]) {
                for b in children(list).into_iter().filter(|b| {
                    matches!(
                        b.kind_name(),
                        "identifier" | "generic_name" | "qualified_name"
                    )
                }) {
                    if let Some((name, q, qual)) = read_csharp_type_name(Some(b), self.source) {
                        if params.contains(&name) || name.is_empty() {
                            continue;
                        }
                        // A generic base reaches this file's type of the same
                        // arity (`Tween<T> : Effect<T>`, #4249); otherwise the
                        // bare name, as before.
                        let arity = if b.kind_name() == "generic_name" {
                            children(b)
                                .into_iter()
                                .rfind(|c| c.kind_name() == "type_argument_list")
                                .map_or(0, |list| named(list).len())
                        } else {
                            0
                        };
                        let generic = python_underscore_salted_nid(
                            &make_id([
                                self.stem.as_str(),
                                self.namespace.join(".").as_str(),
                                format!("{name}`{arity}").as_str(),
                            ]),
                            &name,
                            &self.csharp_type_groups,
                        );
                        let target = if arity > 0 && self.seen.contains(&generic) {
                            generic
                        } else {
                            self.ensure(&name, false)
                        };
                        let rel = if t == "interface_declaration" {
                            "inherits"
                        } else {
                            csharp_classify_base(&name, &self.interfaces)
                        };
                        let mut m = json!({"ref_token":name});
                        if q {
                            m["qualified"] = json!(true);
                        }
                        if !qual.is_empty() {
                            m["ref_qualifier"] = json!(qual);
                        }
                        self.edge(&id, &target, rel, line, None, m);
                        if b.kind_name() == "generic_name"
                            && let Some(args) = first_child(b, &["type_argument_list"])
                        {
                            for a in named(args) {
                                self.type_refs(&id, Some(a), line, "generic_arg", true, false);
                            }
                        }
                    }
                }
            }
            if [
                "class_declaration",
                "record_declaration",
                "struct_declaration",
            ]
            .contains(&t)
                && let Some(ps) = first_child(n, &["parameter_list"])
            {
                for p in children(ps)
                    .into_iter()
                    .filter(|p| p.kind_name() == "parameter")
                {
                    let ty = p.child_by_field_name("type");
                    if let Some(name) = p.child_by_field_name("name")
                        && let Some(recv) = csharp_receiver_type_name(ty, self.source)
                            .filter(|s| !params.contains(s))
                    {
                        let name = self.text(name);
                        self.field_table(&id).insert(name, recv);
                    }
                    self.refs(&id, ty, p.start_position().row + 1, "field", false);
                }
            }
        }
        if self.is("java") || self.is("groovy") {
            let mut parents = vec![];
            if let Some(sup) = n.child_by_field_name("superclass")
                && let Some(b) = named(sup).first()
            {
                parents.push((*b, "inherits"));
            }
            if let Some(ifs) = n.child_by_field_name("interfaces")
                && let Some(list) = first_child(ifs, &["type_list"])
            {
                parents.extend(named(list).into_iter().map(|b| (b, "implements")));
            }
            if t == "interface_declaration" {
                for c in children(n)
                    .into_iter()
                    .filter(|c| c.kind_name() == "extends_interfaces")
                {
                    if let Some(list) = first_child(c, &["type_list"]) {
                        parents.extend(named(list).into_iter().map(|b| (b, "inherits")));
                    }
                }
            }
            for (b, rel) in parents {
                let mut refs = vec![];
                java_collect_type_refs(Some(b), self.source, false, &mut refs, None, false);
                let mut emitted = false;
                for (name, role) in refs {
                    if role == "type" && !emitted {
                        let target = self.ensure(&name, false);
                        self.edge(&id, &target, rel, line, None, Value::Null);
                        emitted = true;
                    } else if role == "generic_arg" {
                        let target = self.ensure(&name, true);
                        if target != id {
                            self.edge(
                                &id,
                                &target,
                                "references",
                                line,
                                Some("generic_arg"),
                                Value::Null,
                            );
                        }
                    }
                }
            }
            self.java_annotations(n, &id, line);
            if t == "record_declaration"
                && let Some(ps) = n.child_by_field_name("parameters")
            {
                for p in named(ps) {
                    let ty = if p.kind_name() == "formal_parameter" {
                        p.child_by_field_name("type")
                    } else if p.kind_name() == "spread_parameter" {
                        named(p)
                            .into_iter()
                            .find(|c| !matches!(c.kind_name(), "modifiers" | "variable_declarator"))
                    } else {
                        None
                    };
                    self.refs(&id, ty, p.start_position().row + 1, "field", false);
                }
            }
        }
        if self.is("cpp")
            && let Some(base) = first_child(n, &["base_class_clause"])
        {
            for b in children(base) {
                let (name, args) = match b.kind_name() {
                    "type_identifier" => (Some(self.text(b)), None),
                    "qualified_identifier" => (
                        Some(self.text(b.child_by_field_name("name").unwrap_or(b))),
                        None,
                    ),
                    "template_type" => (
                        Some(self.text(b.child_by_field_name("name").unwrap_or(b))),
                        b.child_by_field_name("arguments"),
                    ),
                    _ => (None, None),
                };
                if let Some(name) = name.filter(|s| !s.is_empty()) {
                    let target = self.ensure(&name, true);
                    self.edge(&id, &target, "inherits", line, None, Value::Null);
                    if let Some(args) = args {
                        for a in named(args) {
                            self.refs(&id, Some(a), line, "generic_arg", true);
                        }
                    }
                }
            }
        }
        if self.is("scala") {
            if let Some(base) = n
                .child_by_field_name("extend")
                .or_else(|| first_child(n, &["extends_clause"]))
            {
                let mut index = 0;
                for b in children(base) {
                    if !["type_identifier", "stable_type_identifier", "generic_type"]
                        .contains(&b.kind_name())
                    {
                        continue;
                    }
                    if let Some(name) = scala_base_name(b, self.source) {
                        let target = self.ensure(&name, true);
                        if target != id {
                            self.edge(
                                &id,
                                &target,
                                if index == 0 { "inherits" } else { "mixes_in" },
                                b.start_position().row + 1,
                                None,
                                Value::Null,
                            );
                        }
                        index += 1;
                    }
                }
            }
            for ps in children(n)
                .into_iter()
                .filter(|p| p.kind_name() == "class_parameters")
            {
                for p in children(ps)
                    .into_iter()
                    .filter(|p| p.kind_name() == "class_parameter")
                {
                    self.refs(
                        &id,
                        p.child_by_field_name("type"),
                        p.start_position().row + 1,
                        "field",
                        false,
                    );
                }
            }
            // Class-level context bounds (`class Foo[A: Ordering]`, traits and
            // enums too) are the method-level typeclass dependency, attributed
            // to the type (0.9.77, #4080).
            for tp in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "type_parameters")
            {
                let mut refs = vec![];
                scala_collect_context_bounds(tp, self.source, &mut refs);
                for (name, role) in refs {
                    let target = self.ensure(&name, true);
                    if target != id {
                        let context = if role == "generic_arg" {
                            "generic_arg"
                        } else {
                            "type_bound"
                        };
                        self.edge(&id, &target, "references", line, Some(context), Value::Null);
                    }
                }
            }
            // `derives Show, cats.Eq` names typeclasses the type depends on,
            // like a context bound; a qualified name links by its last
            // segment (0.9.86, #2048).
            if let Some(derive) = n.child_by_field_name("derive") {
                for d in derive
                    .children_by_field_name("type", &mut derive.walk())
                    .collect::<Vec<_>>()
                {
                    let tail = if d.kind_name() == "type_identifier" {
                        Some(d)
                    } else {
                        children(d)
                            .into_iter()
                            .rev()
                            .find(|x| x.kind_name() == "type_identifier")
                    };
                    let Some(tail) = tail else { continue };
                    let d_line = d.start_position().row + 1;
                    let target = self.ensure(&self.text(tail), true);
                    if target != id {
                        self.edge(
                            &id,
                            &target,
                            "references",
                            d_line,
                            Some("derives"),
                            Value::Null,
                        );
                    }
                }
            }
        }
        // A structural alias's direct method signatures are members, reached
        // only through a typed receiver (Graphify 0.9.121, f3382739, 23a70ac0).
        if self.is("typescript") && t == "type_alias_declaration" {
            let Some(body) = ts_alias_object_type(n, self.source) else {
                return;
            };
            if body
                .parent()
                .is_some_and(|p| p.kind_name() == "type_arguments")
            {
                let declaration_file = [".d.ts", ".d.mts", ".d.cts"]
                    .iter()
                    .any(|s| self.path.ends_with(s));
                if self.ts_readonly_bindings.is_none() {
                    let mut root = n;
                    while let Some(p) = root.parent() {
                        root = p;
                    }
                    self.ts_readonly_bindings = Some(ts_readonly_binding_scopes(
                        root,
                        self.source,
                        &self.config.class_types,
                        declaration_file,
                    ));
                }
                if ts_has_readonly_binding(
                    n,
                    self.source,
                    declaration_file,
                    self.ts_readonly_bindings.as_ref().unwrap(),
                ) {
                    return;
                }
            }
            // Only direct callable members belong to the alias: method
            // signatures and function-typed properties (Graphify 0.9.122,
            // #5525); nested object properties are left alone.
            for member in named(body) {
                if member.kind_name() != "method_signature"
                    && !super::engine::ts_function_property(member)
                    && !self.ts_indexed_callable_property(member)
                {
                    continue;
                }
                let name = member
                    .child_by_field_name("name")
                    .map(|m| self.text(m))
                    .unwrap_or_default();
                if crate::ids::normalize_id(&name).is_empty() {
                    continue;
                }
                let member_id = self.js_member_nid_indexed(&id, member, &name, true);
                let member_line = member.start_position().row + 1;
                self.add_node(
                    &member_id,
                    &format!(".{name}()"),
                    member_line,
                    None,
                    json!({"kind": "type_alias_method"}),
                );
                self.edge(&id, &member_id, "method", member_line, None, Value::Null);
            }
            return;
        }
        if let Some(body) = find_body(n, self.config) {
            let depth = self.singleton_depth;
            if self.is("ruby") {
                self.ruby_namespace.extend(segments.clone());
                self.ruby_lexical.push(name);
                self.singleton_depth = 0;
            }
            for c in children(body) {
                self.walk(c, Some(&id));
            }
            if self.is("ruby") {
                self.singleton_depth = depth;
                self.ruby_lexical.pop();
                self.ruby_namespace
                    .truncate(self.ruby_namespace.len() - segments.len());
            }
        }
    }
    /// The member field table of `class`, opened in upstream's dict order.
    pub(crate) fn field_table(&mut self, class: &str) -> &mut super::engine::Table {
        if !self.fields.contains_key(class) {
            self.field_order.push(class.to_string());
        }
        self.fields.entry(class.to_string()).or_default()
    }
    /// Java/Groovy anonymous classes (`new Runnable() { ... }`, 0.9.80,
    /// #4140): an owner node per class body in this function body, walked
    /// like a class so its members and their calls get nodes. The base type
    /// is only the label: whether it is an interface or a class is unknown.
    pub(crate) fn java_anonymous_classes(&mut self, body: Node<'t>, owner: &str) {
        let mut stack = children(body);
        let mut found = vec![];
        while let Some(n) = stack.pop() {
            if matches!(n.kind_name(), "method_declaration" | "lambda_expression") {
                continue;
            }
            if n.kind_name() == "object_creation_expression"
                && children(n).iter().any(|c| c.kind_name() == "class_body")
            {
                found.push(n);
                continue;
            }
            stack.extend(children(n));
        }
        found.sort_by_key(Node::start_byte);
        for anon in found {
            let line = anon.start_position().row + 1;
            let base = anon
                .child_by_field_name("type")
                .map(|t| {
                    self.text(t)
                        .trim_matches(crate::dedup_strings::whitespace)
                        .to_string()
                })
                .unwrap_or_default();
            let label = if base.is_empty() {
                format!("object@L{line}")
            } else {
                base
            };
            let id = make_id([
                owner,
                format!("object:{label}").as_str(),
                format!("L{line}").as_str(),
            ]);
            self.add_node(&id, &label, line, None, Value::Null);
            self.edge(owner, &id, "contains", line, None, Value::Null);
            self.callable.insert(id.clone());
            self.classes.insert(id.clone());
            self.java_anonymous.insert(id.clone());
            if let Some(b) = first_child(anon, &["class_body"]) {
                for c in children(b) {
                    self.walk(c, Some(&id));
                }
            }
        }
    }
    /// Kotlin annotations reference their type (#3842), once per target.
    /// Class, constructor-property and property annotations also reference
    /// the class literals in their arguments (0.9.74 #3835); upstream leaves
    /// function annotations without them.
    pub(crate) fn kotlin_annotations(
        &mut self,
        n: Node<'t>,
        owner: &str,
        line: usize,
        class_literals: bool,
    ) {
        let mut seen = BTreeSet::new();
        let mut names = kotlin_annotation_names(n, self.source);
        if class_literals {
            names.extend(kotlin_annotation_class_literal_refs(n, self.source));
        }
        for name in names {
            let target = self.ensure(&name, true);
            if target != owner && seen.insert(target.clone()) {
                self.edge(
                    owner,
                    &target,
                    "references",
                    line,
                    Some("attribute"),
                    Value::Null,
                );
            }
        }
    }
    pub(crate) fn java_annotations(&mut self, n: Node<'t>, id: &str, line: usize) {
        let mut names = java_annotation_names(n, self.source)
            .into_iter()
            .map(|(name, raw)| {
                if self.is("java") && raw.contains('.') {
                    raw
                } else {
                    name
                }
            })
            .collect::<Vec<_>>();
        names.extend(java_annotation_class_literal_refs(n, self.source));
        let mut seen = BTreeSet::new();
        for name in names {
            let target = self.ensure(&name, true);
            if target != id && seen.insert(target.clone()) {
                self.edge(
                    id,
                    &target,
                    "references",
                    line,
                    Some("attribute"),
                    Value::Null,
                );
            }
        }
    }
    pub(crate) fn function_types(&mut self, n: Node<'t>, id: &str, parent: Option<&str>) {
        let line = n.start_position().row + 1;
        if self.is("python") {
            let params =
                python_collect_written_param_refs(n.child_by_field_name("parameters"), self.source);
            let returns = python_collect_written_type_refs(
                n.child_by_field_name("return_type"),
                self.source,
                false,
            );
            for (refs, context) in [(params, "parameter_type"), (returns, "return_type")] {
                for (name, role) in refs {
                    let target = self.python_annotation_target(&name, n);
                    if target != id {
                        let context = if role == "generic_arg" {
                            "generic_arg"
                        } else {
                            context
                        };
                        self.edge(id, &target, "references", line, Some(context), Value::Null);
                    }
                }
            }
            return;
        }
        let mut ps = n.child_by_field_name("parameters").or_else(|| {
            first_child(
                n,
                &[
                    "formal_parameters",
                    "function_value_parameters",
                    "parameters",
                ],
            )
        });
        if self.is("scala") {
            // `type_parameters` shares the `parameters` field name on a
            // Scala function_definition; upstream finds the clause by type.
            ps = first_child(n, &["parameters"]);
        }
        let mut ret = n.child_by_field_name("return_type");
        if self.is("c_sharp") {
            ret = n.child_by_field_name("returns");
        } else if self.is("java") {
            ret = n.child_by_field_name("type");
        } else if self.is("php") {
            ret = php_method_return_type_node(n);
        } else if self.is("kotlin") {
            ret = kotlin_function_return_type_node(n);
        } else if self.is("c") || self.is("cpp") {
            ret = n.child_by_field_name("type");
            let mut d = n.child_by_field_name("declarator");
            while let Some(inner) =
                d.filter(|d| matches!(d.kind_name(), "pointer_declarator" | "reference_declarator"))
            {
                d = inner.child_by_field_name("declarator");
            }
            ps = d
                .filter(|d| d.kind_name() == "function_declarator")
                .and_then(|d| d.child_by_field_name("parameters"));
        }
        // C and C++ reference the return type before the parameter types;
        // every other language lists the parameters first. When a type is
        // both (`jv f(jv a)`), the order decides which `context` the graph's
        // single edge keeps (the later one, as in upstream's graph build).
        let return_first = self.is("c") || self.is("cpp");
        if return_first {
            self.refs(id, ret, line, "return_type", false);
        }
        let params = if self.is("swift") {
            children(n)
                .into_iter()
                .filter(|p| p.kind_name() == "parameter")
                .collect()
        } else {
            ps.map(children).unwrap_or_default()
        };
        // A variadic parameter references its type like any other (Graphify
        // 0.9.109, #4638): C# `params Opt[] os` keeps its `type` on the
        // parameter list itself, Java `Opt... os` (spread_parameter) has no
        // `type` field, PHP `Opt ...$os` is a variadic_parameter.
        if self.is("c_sharp")
            && let Some(ty) = ps.and_then(|ps| ps.child_by_field_name("type"))
        {
            self.refs(id, Some(ty), line, "parameter_type", false);
        }
        for p in params {
            let accepted = if self.is("java") {
                matches!(p.kind_name(), "formal_parameter" | "spread_parameter")
            } else {
                [
                    "parameter",
                    "simple_parameter",
                    "property_promotion_parameter",
                    "variadic_parameter",
                    "parameter_declaration",
                    "required_parameter",
                    "optional_parameter",
                ]
                .contains(&p.kind_name())
            };
            if !accepted {
                continue;
            }
            let spread = (p.kind_name() == "spread_parameter").then(|| {
                children(p).into_iter().find(|c| {
                    c.is_named() && !matches!(c.kind_name(), "modifiers" | "variable_declarator")
                })
            });
            let ty = spread
                .flatten()
                .or_else(|| p.child_by_field_name("type"))
                .or_else(|| {
                    if self.is("php") {
                        first_child(
                            p,
                            &[
                                "named_type",
                                "primitive_type",
                                "nullable_type",
                                "union_type",
                                "intersection_type",
                                "optional_type",
                            ],
                        )
                    } else if self.is("kotlin") {
                        first_child(p, &["user_type", "nullable_type", "type_reference"])
                    } else {
                        None
                    }
                });
            self.refs(id, ty, line, "parameter_type", false);
            if self.is("php")
                && p.kind_name() == "property_promotion_parameter"
                && let Some(owner) = parent
            {
                self.refs(owner, ty, line, "field", false);
            }
            if self.is("php") {
                // A parameter default's `Scope::MEMBER` (Graphify 0.9.100).
                let source = parent.unwrap_or(id).to_string();
                self.php_const_refs(p, &source);
            }
            if self.is("swift") {
                let mut refs = vec![];
                swift_collect_type_refs(ty, self.source, false, &mut refs);
                // The dotted declared type first (`Outer.Builder`, Graphify
                // 0.9.110, #5185), else the first type it references.
                let declared = swift_receiver_type_name(ty, self.source)
                    .or_else(|| refs.into_iter().find(|(_, r)| r == "type").map(|(k, _)| k));
                if let (Some(name), Some(kind)) = (p.child_by_field_name("name"), declared) {
                    self.type_table.insert(self.text(name), kind);
                }
            }
            if self.js()
                && self.name(n).as_deref() == Some("constructor")
                && children(p)
                    .iter()
                    .any(|c| ["accessibility_modifier", "readonly"].contains(&c.kind_name()))
                && let (Some(name), Some(ty)) = (
                    p.child_by_field_name("pattern"),
                    ty.and_then(|t| first_child(t, &["type_identifier"])),
                )
            {
                self.type_table.insert(self.text(name), self.text(ty));
            }
        }
        let start = self.edges.len();
        if !return_first {
            self.refs(id, ret, line, "return_type", false);
        }
        if self.is("scala") {
            // Context bounds (`def sort[A: Ordering]`) name the typeclass the
            // function depends on (Graphify 562dfd6); upper bounds do not.
            for tp in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "type_parameters")
            {
                let mut refs = vec![];
                scala_collect_context_bounds(tp, self.source, &mut refs);
                for (name, role) in refs {
                    let target = self.ensure(&name, true);
                    if target != id {
                        let context = if role == "generic_arg" {
                            "generic_arg"
                        } else {
                            "type_bound"
                        };
                        self.edge(id, &target, "references", line, Some(context), Value::Null);
                    }
                }
            }
        }
        if self.is("swift") && ret.is_some_and(|r| r.kind_name() == "user_type") {
            let count = self.edges[start..]
                .iter()
                .filter(|e| e["context"] == "return_type")
                .count();
            if count == 1 {
                for e in &mut self.edges[start..] {
                    if e["context"] == "return_type" {
                        e["metadata"] = json!({"swift_plain_return":true});
                    }
                }
            }
        }
        if self.is("java") {
            self.java_annotations(n, id, line);
        }
        if self.is("kotlin") {
            self.kotlin_annotations(n, id, line, false);
        }
        if self.is("c_sharp") {
            for (name, q, qual) in csharp_attribute_names(n, self.source) {
                let target = self.ensure(&name, true);
                if target != id {
                    let mut m = json!({"ref_token":name});
                    if q {
                        m["qualified"] = json!(true);
                    }
                    if !qual.is_empty() {
                        m["ref_qualifier"] = json!(qual);
                    }
                    self.edge(id, &target, "references", line, Some("attribute"), m);
                }
            }
        }
    }
    /// `_php_const_ref_target` (Graphify 0.9.100, #4648): the real local node
    /// a `Scope::MEMBER` scope names; `self::`/`static::`/`parent::` and an
    /// unknown scope name none, and a qualified scope is its class segment.
    fn php_const_ref_target(&self, access: Node<'_>) -> Option<String> {
        let first = named(access).into_iter().next()?;
        if !matches!(first.kind_name(), "name" | "qualified_name") {
            return None;
        }
        let mut name = self.text(first);
        if first.kind_name() == "qualified_name" {
            name = name.rsplit('\\').next().unwrap_or("").to_string();
        }
        if let Some(declared) = self.decl.lookup(&name) {
            return Some(declared);
        }
        let nid = make_id([
            self.stem.as_str(),
            self.namespace.join(".").as_str(),
            name.as_str(),
        ]);
        (self.seen.contains(&nid) && nid != self.file).then_some(nid)
    }
    /// The `references_constant` edges of the `Scope::MEMBER` accesses under
    /// `node`, which sit outside any function body: a class-level
    /// initializer or a parameter default (Graphify 0.9.100, #4648).
    pub(crate) fn php_const_refs(&mut self, node: Node<'t>, source: &str) {
        let mut seen_here = BTreeSet::new();
        let mut stack = children(node);
        while let Some(sub) = stack.pop() {
            if sub.kind_name() == "class_constant_access_expression"
                && let Some(target) = self.php_const_ref_target(sub)
                && target != source
                && seen_here.insert(target.clone())
            {
                let line = sub.start_position().row + 1;
                self.edge(
                    source,
                    &target,
                    "references_constant",
                    line,
                    None,
                    Value::Null,
                );
            }
            stack.extend(children(sub));
        }
    }
    pub(crate) fn field(&mut self, n: Node<'t>, parent: Option<&str>) -> bool {
        let t = n.kind_name();
        let line = n.start_position().row + 1;
        if self.is("php")
            && let Some(owner) = parent
            && matches!(t, "const_declaration" | "property_declaration")
        {
            self.php_const_refs(n, owner);
        }
        // Java code that runs when a class or instance is set up has no node
        // of its own: `static { ... }` and `{ ... }` blocks, enum constant
        // arguments and interface constant values credit their calls to the
        // class, as a Kotlin `init` block's are. Each gets a receiver table
        // of its own; the walk goes on (Graphify 0.9.131, #6132).
        if self.is("java")
            && let Some(class) = parent.filter(|p| !p.is_empty())
            && !java_in_anonymous_class(n)
        {
            let mut inits = vec![];
            if t == "static_initializer"
                || (t == "block"
                    && n.parent().is_some_and(|p| {
                        matches!(p.kind_name(), "class_body" | "enum_body_declarations")
                    }))
            {
                inits.push(n);
            } else if t == "enum_constant" {
                inits.extend(
                    children(n)
                        .into_iter()
                        .filter(|c| c.kind_name() == "argument_list"),
                );
            } else if t == "constant_declaration" {
                let mut cursor = n.walk();
                inits.extend(
                    n.children_by_field_name("declarator", &mut cursor)
                        .filter_map(|d| d.child_by_field_name("value")),
                );
            }
            for init in inits {
                self.initializers.push((class.to_string(), init));
                self.method_scopes
                    .insert(init.id(), (init, class.to_string()));
            }
        }
        // `init { ... }`: its calls belong to the enclosing class, or the file
        // (Graphify 0.9.102, #4935).
        if self.is("kotlin") && t == "anonymous_initializer" {
            let owner = parent.unwrap_or(&self.file).to_string();
            self.initializers.push((owner, n));
            return true;
        }
        if self.is("kotlin") && t == "property_declaration" {
            if let Some(p) = parent {
                self.refs(p, kotlin_property_type_node(n), line, "field", false);
                // Upstream reads an unbound `line` here when the property has
                // no explicit type; the property's own line is the intent.
                self.kotlin_annotations(n, p, line, true);
            }
            let owner = parent.unwrap_or(&self.file).to_string();
            let mut after = false;
            for c in children(n) {
                if !c.is_named() {
                    after |= c.kind_name() == "=";
                    continue;
                }
                if after {
                    self.initializers.push((owner.clone(), c));
                } else if c.kind_name() == "property_delegate" {
                    for sub in named(c) {
                        self.initializers.push((owner.clone(), sub));
                    }
                }
            }
            return true;
        }
        // Scala 3 bindings and type aliases (`type`, `opaque type`, match
        // types) can sit at file scope; the file node owns their references
        // then (Graphify 447d41d, cb973c0). Falls through so initializer
        // calls are still walked.
        if self.is("scala") && matches!(t, "val_definition" | "var_definition" | "type_definition")
        {
            let owner = parent.unwrap_or(&self.file).to_string();
            self.refs(&owner, n.child_by_field_name("type"), line, "field", false);
        }
        let Some(parent) = parent else { return false };
        if self.is("c_sharp") && t == "constructor_declaration" {
            // A constructor is a node of its own, like a method, so the calls
            // in its body and initializer are its calls, not the type's
            // (Graphify 0.9.104, #5054; #4246 credited them to the type). Not
            // handled here otherwise, so the walk carries on as before.
            let name = n
                .child_by_field_name("name")
                .map(|c| self.text(c))
                .unwrap_or_default();
            if !name.is_empty() {
                let line = n.start_position().row + 1;
                let is_static = children(n)
                    .iter()
                    .any(|c| c.kind_name() == "modifier" && self.text(*c) == "static");
                let ctor = self.csharp_add_constructor(parent, &name, n, None, line, is_static);
                for part in children(n) {
                    if part.kind_name() != "constructor_initializer" {
                        continue;
                    }
                    self.method_scopes.insert(part.id(), (n, parent.into()));
                    self.bodies.push((ctor.clone(), part));
                    if let Some(keyword) = children(part)
                        .into_iter()
                        .map(|c| c.kind_name())
                        .find(|k| matches!(*k, "base" | "this"))
                    {
                        self.csharp_ctor_records.push(json!({
                            "caller_nid": ctor,
                            "lang": "csharp",
                            "csharp_ctor_init": keyword,
                            "arity": csharp_creation_argc(part),
                            "source_file": self.path,
                            "source_location": format!("L{}", part.start_position().row + 1),
                        }));
                    }
                }
                if let Some(body) = n.child_by_field_name("body") {
                    self.method_scopes.insert(body.id(), (n, parent.into()));
                    self.bodies.push((ctor, body));
                }
            }
            return false;
        }
        if self.is("c_sharp") && t == "indexer_declaration" {
            // `this[int i]` is a property with parameters: a `this[]` node
            // beside the properties, so its accessors' calls have a caller.
            // Overloads are salted by signature like methods; a member
            // spelled `This` keeps its id (Graphify 0.9.104, #5056).
            use sha1::Digest;
            let (mut signature, mut meta) = csharp_method_signature(n, self.source);
            if let Some(explicit) = children(n)
                .into_iter()
                .find(|c| c.kind_name() == "explicit_interface_specifier")
            {
                // `IList<T>.this[int]` and `IList.this[int]` are two indexers.
                let written = self.text(explicit).split_whitespace().collect::<String>();
                signature = format!("{written}{signature}");
            }
            let mut base = make_id([parent, "this"]);
            if self.csharp_member_ids.contains(&base) {
                let salt = format!("{:x}", sha1::Sha1::digest(b"this[]"));
                base = make_id([base.as_str(), &salt[..6]]);
            }
            let group = self
                .csharp_indexer_overloads
                .entry(base.clone())
                .or_default();
            let known = group.contains(&signature);
            let mut id = base.clone();
            if !group.is_empty() && !known {
                let salt = format!("{:x}", sha1::Sha1::digest(signature.as_bytes()));
                id = make_id([base.as_str(), &salt[..6]]);
            }
            meta["signature"] = json!(signature);
            meta["kind"] = json!("indexer");
            let fresh = !self.seen.contains(&id);
            self.add_node(&id, "this[]", line, None, meta);
            if !known && fresh {
                self.csharp_indexer_overloads
                    .entry(base)
                    .or_default()
                    .insert(signature);
            }
            self.edge(parent, &id, "defines", line, Some("field"), Value::Null);
            self.csharp_queue_member_bodies(&id, n, parent);
            return true;
        }
        if self.is("c_sharp")
            && matches!(
                t,
                "operator_declaration" | "conversion_operator_declaration"
            )
        {
            // A user-defined operator or conversion is a static method with a
            // body: a member node whose calls are its own. Its name is spelled
            // as C# writes it (`operator +`, `operator int`) and is never a
            // call name, so the id always carries the signature: several
            // conversions share one parameter list (Graphify 0.9.104, #5056).
            use sha1::Digest;
            let (op_name, op_key) = if t == "operator_declaration" {
                let op = n
                    .child_by_field_name("operator")
                    .map(|o| self.text(o))
                    .unwrap_or_default();
                let name = format!("operator {op}");
                (name.clone(), name)
            } else {
                let to = n
                    .child_by_field_name("type")
                    .map(|o| self.text(o).split_whitespace().collect::<String>())
                    .unwrap_or_default();
                let name = format!("operator {to}");
                let direction = children(n)
                    .into_iter()
                    .map(|c| c.kind_name())
                    .find(|k| matches!(*k, "implicit" | "explicit"))
                    .unwrap_or("");
                (name.clone(), format!("{direction} {name}"))
            };
            let (signature, mut meta) = csharp_method_signature(n, self.source);
            let signature = format!("{op_key}:{signature}");
            let salt = format!("{:x}", sha1::Sha1::digest(signature.as_bytes()));
            let id = make_id([parent, "operator", &salt[..6]]);
            meta["signature"] = json!(signature);
            meta["kind"] = json!("operator");
            self.add_node(&id, &format!(".{op_name}()"), line, None, meta);
            self.edge(parent, &id, "method", line, None, Value::Null);
            if let Some(body) = n.child_by_field_name("body") {
                self.method_scopes.insert(body.id(), (n, parent.into()));
                self.bodies.push((id, body));
            }
            return true;
        }
        if self.is("c_sharp")
            && matches!(
                t,
                "field_declaration" | "property_declaration" | "event_field_declaration"
            )
        {
            // `private readonly Client _c = Factory.Build();`: the value runs
            // when the type or an instance is set up, so its calls belong to
            // the type (Graphify 0.9.133, #6262).
            for value in csharp_initializer_values(n) {
                self.initializers.push((parent.to_string(), value));
                self.method_scopes
                    .insert(value.id(), (value, parent.to_string()));
            }
        }
        if self.is("c_sharp") && matches!(t, "field_declaration" | "property_declaration") {
            if t == "property_declaration"
                && let Some(name) = n.child_by_field_name("name")
            {
                let name = self.text(name);
                if !name.is_empty() {
                    let id = python_underscore_salted_nid(
                        &make_id([parent, name.as_str()]),
                        &name,
                        &self.csharp_member_groups,
                    );
                    if !self.seen.contains(&id) {
                        self.add_node(&id, &name, line, None, Value::Null);
                        self.edge(parent, &id, "defines", line, Some("field"), Value::Null);
                        // Only the declaration that owns the node: an id
                        // another member already took must not be credited
                        // with this property's calls (Graphify 0.9.104,
                        // #5056).
                        self.csharp_queue_member_bodies(&id, n, parent);
                    }
                }
            }
            let decl = first_child(n, &["variable_declaration"]);
            let ty = n
                .child_by_field_name("type")
                .or_else(|| decl.and_then(|d| d.child_by_field_name("type")));
            if let Some(ty) = ty {
                let params = csharp_type_parameters_in_scope(ty, self.source);
                if let Some(recv) =
                    csharp_receiver_type_name(Some(ty), self.source).filter(|s| !params.contains(s))
                {
                    let names = if t == "property_declaration" {
                        n.child_by_field_name("name")
                            .map(|n| vec![self.text(n)])
                            .unwrap_or_default()
                    } else {
                        // Any declared type name, as for properties: `_Pair`
                        // and `pair` are valid classes, and a primitive simply
                        // finds no definition (Graphify 0.9.108, #5174).
                        self.field_table(parent);
                        decl.map(children)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|d| d.kind_name() == "variable_declarator")
                            .filter_map(|d| {
                                d.child_by_field_name("name")
                                    .or_else(|| first_child(d, &["identifier"]))
                            })
                            .map(|n| self.text(n))
                            .collect()
                    };
                    // `name[]` types an element, for `_items[i].M()` (#4246);
                    // `name{}` (`name.Values{}`, `name.Keys{}`) what a
                    // `foreach` over it yields (0.9.90).
                    let elem = csharp_element_type_name(Some(ty), self.source);
                    let loops = csharp_loop_element_types(Some(ty), self.source);
                    for name in names {
                        let table = self.field_table(parent);
                        if let Some(elem) = &elem {
                            table.insert(format!("{name}[]"), elem.clone());
                        }
                        for (suffix, elem) in &loops {
                            table.insert(format!("{name}{suffix}{{}}"), elem.clone());
                        }
                        table.insert(name, recv.clone());
                    }
                }
                self.refs(parent, Some(ty), line, "field", false);
            }
            return true;
        }
        if self.is("java") && t == "field_declaration" {
            // Every declared field, typed or not: a receiver outside these and
            // the method's own bindings is an inherited field (0.9.88).
            self.java_field_names
                .entry(parent.into())
                .or_default()
                .extend(java_declarator_names(n, self.source));
            let ty = n.child_by_field_name("type");
            let recv = java_receiver_type_name(ty, self.source);
            if let Some(recv) = &recv {
                let names = java_declarator_names(n, self.source);
                let table = self.field_table(parent);
                for name in &names {
                    table.insert(name.clone(), recv.clone());
                }
                // `Type.FIELD.m()` reads a static field; an instance field of
                // the same name is not visible through the class (#5149).
                let is_static = children(n).into_iter().any(|c| {
                    c.kind_name() == "modifiers"
                        && children(c).iter().any(|m| m.kind_name() == "static")
                });
                if is_static {
                    let index = match self
                        .java_static_fields
                        .iter()
                        .position(|(c, _)| c == parent)
                    {
                        Some(i) => i,
                        None => {
                            self.java_static_fields
                                .push((parent.to_string(), super::engine::Table::new()));
                            self.java_static_fields.len() - 1
                        }
                    };
                    for name in names {
                        self.java_static_fields[index].1.insert(name, recv.clone());
                    }
                }
            }
            // Lombok `@Getter` (Graphify 0.9.114, #5148): the getter is real at
            // compile time, so it gets the node a hand-written one would, and
            // its return type types a chain. A primitive or library type
            // (`boolean active`) types nothing but has its getter too.
            if ty.is_some() {
                for getter in java_lombok_getters(n, self.source) {
                    let id = make_id([parent, getter.as_str()]);
                    if self.nodes.iter().any(|x| x["id"] == id.as_str()) {
                        continue;
                    }
                    self.add_node(
                        &id,
                        &format!(".{getter}()"),
                        line,
                        None,
                        json!({"arity": 0, "signature": "", "lombok": "Getter"}),
                    );
                    self.edge(parent, &id, "method", line, None, Value::Null);
                    if let Some(recv) = &recv {
                        self.java_returns.insert(id, recv.clone());
                    }
                }
            }
            self.refs(parent, ty, line, "field", false);
            // `private final Log log = LogFactory.getLog(A.class);`: the value
            // runs when the class or instance is set up, so its calls belong
            // to the class (Graphify 0.9.131, #6132).
            if !java_in_anonymous_class(n) {
                let mut cursor = n.walk();
                let values: Vec<_> = n
                    .children_by_field_name("declarator", &mut cursor)
                    .filter_map(|d| d.child_by_field_name("value"))
                    .collect();
                for value in values {
                    self.initializers.push((parent.to_string(), value));
                    self.method_scopes
                        .insert(value.id(), (value, parent.to_string()));
                }
            }
            return true;
        }
        if self.is("java") && t == "annotation_type_element_declaration" {
            let mut refs = vec![];
            java_collect_type_refs(
                n.child_by_field_name("type"),
                self.source,
                false,
                &mut refs,
                None,
                true,
            );
            for (name, role) in refs {
                let target = self.ensure(&name, true);
                if target != parent {
                    self.edge(
                        parent,
                        &target,
                        "references",
                        line,
                        Some(if role == "generic_arg" {
                            "generic_arg"
                        } else {
                            "return_type"
                        }),
                        Value::Null,
                    );
                }
            }
            return true;
        }
        if self.is("php") && t == "property_declaration" {
            if self.php_listeners(n) {
                return true;
            }
            let ty = first_child(
                n,
                &[
                    "named_type",
                    "primitive_type",
                    "nullable_type",
                    "union_type",
                    "intersection_type",
                    "optional_type",
                ],
            );
            self.refs(parent, ty, line, "field", false);
            return true;
        }
        if self.is("swift") && t == "property_declaration" {
            let ty = swift_property_type_node(n);
            self.refs(parent, ty, line, "field", false);
            let mut refs = vec![];
            swift_collect_type_refs(ty, self.source, false, &mut refs);
            let mut prop_type = swift_receiver_type_name(ty, self.source).or_else(|| {
                refs.into_iter()
                    .find(|(_, r)| r == "type")
                    .map(|(name, _)| name)
            });
            let mut factory = None;
            for c in children(n) {
                if self.config.call_types.contains(c.kind_name()) {
                    self.initializers.push((parent.into(), c));
                    if prop_type.is_none() {
                        prop_type = swift_constructor_type(c, self.source);
                        if prop_type.is_none() {
                            factory = swift_factory_call(c, self.source);
                        }
                    }
                } else if c.kind_name() == "navigation_expression"
                    && prop_type.is_none()
                    && let Some(h) = c.child(0).filter(|c| c.kind_name() == "simple_identifier")
                {
                    let name = self.text(h);
                    if upper(&name) {
                        prop_type = Some(name);
                    }
                }
            }
            if prop_type.is_none() {
                prop_type = swift_attribute_type_name(n, self.source);
            }
            if let Some(name) = swift_property_name(n, self.source) {
                if let Some(ty) = prop_type {
                    self.type_table.insert(name.clone(), ty);
                } else if let Some(f) = factory {
                    self.swift_factory.entry(name.clone()).or_insert(f);
                }
                let bodies = children(n)
                    .into_iter()
                    .filter(|c| {
                        matches!(c.kind_name(), "computed_property" | "willset_didset_block")
                    })
                    .collect::<Vec<_>>();
                if !bodies.is_empty() {
                    let id = make_id([parent, name.as_str()]);
                    self.add_node(&id, &format!(".{name}"), line, None, Value::Null);
                    self.edge(parent, &id, "method", line, None, Value::Null);
                    for body in bodies {
                        self.bodies.push((id.clone(), body));
                    }
                }
            }
            return true;
        }
        if self.is("scala") && t == "self_type" {
            if let Some(ty) = named(n).get(1) {
                let mut refs = vec![];
                scala_collect_type_refs(Some(*ty), self.source, false, &mut refs);
                for (name, _) in refs {
                    let target = self.ensure(&name, true);
                    if target != parent {
                        self.edge(parent, &target, "requires", line, None, Value::Null);
                    }
                }
            }
            return true;
        }
        // A member template (`template<class T> T Get();`) is a declaration
        // the template wraps (Graphify 0.9.106, c848ea2a).
        let template_member = t == "declaration"
            && n.parent()
                .is_some_and(|p| p.kind_name() == "template_declaration");
        if self.is("cpp") && (t == "field_declaration" || template_member) {
            let decls = n
                .children_by_field_name("declarator", &mut n.walk())
                .collect::<Vec<_>>();
            let method = decls.iter().any(|d| {
                d.kind_name() == "function_declarator"
                    || (matches!(d.kind_name(), "pointer_declarator" | "reference_declarator")
                        && first_child(*d, &["function_declarator"]).is_some())
            });
            let ty = n.child_by_field_name("type");
            let nested = ty.is_some_and(|t| {
                self.config.class_types.contains(t.kind_name())
                    && t.child_by_field_name("body").is_some()
            });
            if nested {
                self.walk(ty.unwrap(), Some(parent));
            }
            if !method && !nested {
                self.refs(parent, ty, line, "field", false);
            }
            for d in decls {
                if let Some(name) = get_cpp_func_name(d, self.source) {
                    let mut id = make_id([parent, name.as_str()]);
                    let line = d.start_position().row + 1;
                    // A member-function declaration (prototype, virtual, or pure
                    // virtual) shares the method shape of its definition.
                    let decl_is_method = super::engine_types::cpp_is_method_declarator(d);
                    if decl_is_method {
                        // Twins in one class body get apart ids (8511aff1).
                        id = self.cpp_member_nid(parent, n, &name);
                        self.add_node(&id, &format!(".{name}()"), line, None, Value::Null);
                        self.edge(parent, &id, "method", line, None, Value::Null);
                        // The declaration's identity and literal signature,
                        // for the member fold (Graphify 0.9.106, c7141279).
                        self.cpp_qualified
                            .insert(id.clone(), cpp_qualified_name(n, &name, self.source));
                        let record = super::engine_cpp::cpp_member_record(n, d, &name, self.source);
                        self.push_cpp_member_record(&id, record);
                        self.callable.insert(id);
                    } else {
                        self.add_node(&id, &name, line, None, Value::Null);
                        self.edge(parent, &id, "defines", line, Some("field"), Value::Null);
                    }
                }
            }
            return true;
        }
        false
    }
    pub(crate) fn kotlin_bases(&self, n: Node<'t>) -> Vec<(String, &'static str, Node<'t>)> {
        let mut out = vec![];
        if let Some(specs) = first_child(n, &["delegation_specifiers"]) {
            for spec in children(specs)
                .into_iter()
                .filter(|c| c.kind_name() == "delegation_specifier")
            {
                let mut rel = "implements";
                let mut ty = None;
                for sub in children(spec) {
                    match sub.kind_name() {
                        "constructor_invocation" => {
                            rel = "inherits";
                            ty = first_child(sub, &["user_type"]);
                            break;
                        }
                        "user_type" => {
                            ty = Some(sub);
                            break;
                        }
                        "explicit_delegation" => {
                            ty = first_child(sub, &["user_type"]);
                            break;
                        }
                        _ => {}
                    }
                }
                if let Some(ty) = ty
                    && let Some(name) = kotlin_user_type_name(Some(ty), self.source)
                {
                    out.push((name, rel, ty));
                }
            }
        }
        out
    }
    pub(crate) fn kotlin_literals(&mut self, n: Node<'t>, owner: &str) {
        let mut stack = children(n);
        let mut literals = vec![];
        while let Some(n) = stack.pop() {
            if n.kind_name() == "function_declaration" {
                continue;
            }
            if n.kind_name() == "object_literal" {
                literals.push(n);
                continue;
            }
            stack.extend(children(n));
        }
        literals.sort_by_key(Node::start_byte);
        for n in literals {
            let line = n.start_position().row + 1;
            let bases = self.kotlin_bases(n);
            let name = bases
                .first()
                .map(|(s, _, _)| s.clone())
                .unwrap_or_else(|| format!("object@L{line}"));
            let id = make_id([
                owner,
                format!("object:{name}").as_str(),
                format!("L{line}").as_str(),
            ]);
            self.add_node(&id, &name, line, None, Value::Null);
            self.edge(owner, &id, "contains", line, None, Value::Null);
            self.kotlin_anonymous_owners.insert(id.clone());
            self.callable.insert(id.clone());
            self.classes.insert(id.clone());
            for (base, rel, _) in bases {
                let target = self.ensure(&base, true);
                if target != id {
                    self.edge(&id, &target, rel, line, None, Value::Null);
                }
            }
            if let Some(b) = first_child(n, &["class_body"]) {
                for c in children(b) {
                    self.walk(c, Some(&id));
                }
            }
        }
    }
    pub(crate) fn ts_decorators(&mut self, n: Node<'t>, id: &str) {
        let mut work = vec![];
        for d in children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "decorator")
        {
            work.push((d, id.to_string()));
        }
        if let Some(p) = n.parent().filter(|p| p.kind_name() == "export_statement") {
            for d in children(p) {
                if d.kind_name() == "decorator" {
                    work.push((d, id.into()));
                } else if ["class_declaration", "abstract_class_declaration"]
                    .contains(&d.kind_name())
                {
                    break;
                }
            }
        }
        if let Some(body) = first_child(n, &["class_body"]) {
            for member in children(body) {
                if member.kind_name() == "decorator" {
                    let mut next = member.next_named_sibling();
                    while let Some(n) = next.filter(|n| n.kind_name() == "decorator") {
                        next = n.next_named_sibling();
                    }
                    let owner = next
                        .filter(|n| n.kind_name() == "method_definition")
                        .and_then(|n| self.name(n))
                        .map(|name| make_id([id, name.as_str()]))
                        .unwrap_or_else(|| id.into());
                    work.push((member, owner));
                } else {
                    let owner = if member.kind_name() == "method_definition" {
                        self.name(member)
                            .map(|name| make_id([id, name.as_str()]))
                            .unwrap_or_else(|| id.into())
                    } else {
                        id.into()
                    };
                    fn scan<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>, top: bool) {
                        for c in children(n) {
                            if c.kind_name() == "decorator" {
                                out.push(c);
                            } else if ["class_declaration", "abstract_class_declaration"]
                                .contains(&c.kind_name())
                                || (c.kind_name() == "method_definition" && !top)
                            {
                                continue;
                            } else {
                                scan(c, out, false);
                            }
                        }
                    }
                    let mut ds = vec![];
                    scan(member, &mut ds, true);
                    for d in ds {
                        work.push((d, owner.clone()));
                    }
                }
            }
        }
        for (d, owner) in work {
            if let Some(name) = ts_decorator_name(d, self.source) {
                let target = self.ensure(&name, true);
                if target != owner {
                    self.edge(
                        &owner,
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
    pub(crate) fn php_listeners(&mut self, n: Node<'t>) -> bool {
        let mut handled = false;
        for elem in children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "property_element")
        {
            let prop = first_child(elem, &["variable_name"])
                .and_then(|n| first_child(n, &["name"]))
                .map(|n| self.text(n));
            let Some(prop) = prop.filter(|p| self.config.event_listener_properties.contains(p))
            else {
                continue;
            };
            let _ = prop;
            let Some(arr) = first_child(elem, &["array_creation_expression"]) else {
                continue;
            };
            handled = true;
            for entry in children(arr)
                .into_iter()
                .filter(|c| c.kind_name() == "array_element_initializer")
            {
                let event = first_child(entry, &["class_constant_access_expression"])
                    .and_then(|n| first_child(n, &["name", "qualified_name"]));
                let listeners = first_child(entry, &["array_creation_expression"]);
                if let (Some(event), Some(listeners)) = (event, listeners) {
                    for l in children(listeners)
                        .into_iter()
                        .filter(|c| c.kind_name() == "array_element_initializer")
                    {
                        if let Some(expr) = first_child(l, &["class_constant_access_expression"])
                            && let Some(name) = first_child(expr, &["name", "qualified_name"])
                        {
                            self.listeners.push((
                                self.text(event),
                                self.text(name),
                                expr.start_position().row + 1,
                            ));
                        }
                    }
                }
            }
        }
        handled
    }
}

fn scala_base_name(n: Node<'_>, s: &[u8]) -> Option<String> {
    match n.kind_name() {
        "type_identifier" => Some(super::base::read_text(n, s)),
        "stable_type_identifier" => children(n)
            .into_iter()
            .rev()
            .find(|n| matches!(n.kind_name(), "type_identifier" | "identifier"))
            .map(|n| super::base::read_text(n, s)),
        "generic_type" => n
            .child_by_field_name("type")
            .or_else(|| first_child(n, &["type_identifier", "stable_type_identifier"]))
            .and_then(|n| scala_base_name(n, s)),
        _ => None,
    }
}
/// `_python_base_name_node` (Graphify 0.9.113): the `identifier` a Python
/// class base names; a parameterized base (`Base[T]`) is a `subscript` whose
/// `value` is the base. `mod.Base`, `mod.Base[T]` and calls name none.
fn python_base_name_node(arg: Node<'_>) -> Option<Node<'_>> {
    let arg = if arg.kind_name() == "subscript" {
        arg.child_by_field_name("value")?
    } else {
        arg
    };
    (arg.kind_name() == "identifier").then_some(arg)
}
