// Adapted from Graphify 0.9.132 (02282f16, #6121), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_go_method_value_indirect_calls.py
//! A Go method value stored in a slice, array, map or struct literal is an
//! INFERRED `indirect_call` with `collection` context at the selector's
//! line; a map key, a package function or an ambiguous selector is not. A
//! type-switch alias binds its case's single named type only in that case;
//! a select receive declaration shadows the outer name.
mod compat132;
use compat132::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const ROUTING: &str = "package routing\n\ntype Handler func(string) string\n\nfunc Wrap(h Handler) Handler { return h }\n";
const SERVER: &str = "package api\n\ntype Server struct{}\n\nfunc (s *Server) Health(name string) string { return name }\n";

type Edges = BTreeMap<(String, String, String), Value>;

fn edges_of(result: &Value) -> Edges {
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls" || e["relation"] == "indirect_call")
        .map(|e| {
            (
                (
                    label_of(result, e["source"].as_str().unwrap()),
                    e["relation"].as_str().unwrap().to_string(),
                    label_of(result, e["target"].as_str().unwrap()),
                ),
                e.clone(),
            )
        })
        .collect()
}

fn routes(register: &str) -> Edges {
    let c = Corpus::new();
    let routes = format!("package api\n\nimport \"example.com/m/routing\"\n\n{register}");
    edges_of(&c.run(&[
        ("go.mod", "module example.com/m\n\ngo 1.22\n"),
        ("routing/routing.go", ROUTING),
        ("api/server.go", SERVER),
        ("api/routes.go", &routes),
    ]))
}

fn key(a: &str, r: &str, b: &str) -> (String, String, String) {
    (a.to_string(), r.to_string(), b.to_string())
}

fn indirect(edges: &Edges) -> Vec<&(String, String, String)> {
    edges.keys().filter(|k| k.1 == "indirect_call").collect()
}

#[test]
fn go_method_values_in_composite_literals() {
    for literal in [
        "[]routing.Handler{s.Health}",
        "[2]routing.Handler{1: s.Health}",
        "map[string]routing.Handler{\"health\": s.Health}",
        "struct{ H routing.Handler }{H: s.Health}",
        "struct{ H routing.Handler }{s.Health}",
        "[]struct{ H routing.Handler }{{H: (/* callback */ s.Health)}}",
        "map[string][]routing.Handler{\"nested\": {s.Health}}",
    ] {
        let edges = routes(&format!(
            "func Routes(s *Server) any {{\n\treturn {literal}\n}}\n"
        ));
        let edge = edges
            .get(&key("Routes()", "indirect_call", ".Health()"))
            .unwrap_or_else(|| panic!("{literal}: {edges:?}"));
        assert_eq!(edge["context"], "collection", "{literal}");
        assert_eq!(edge["confidence"], "INFERRED", "{literal}");
        assert_eq!(edge["source_location"], "L6", "{literal}");
        assert!(
            !edges.contains_key(&key("Routes()", "calls", ".Health()")),
            "{literal}"
        );
    }
}

#[test]
fn go_handler_table_affects_routes_across_a_caller_rebuild() {
    let c = Corpus::new();
    let server = c.write(
        "server.go",
        &format!("{SERVER}\ntype Router struct{{ S *Server }}\n"),
    );
    let body = "package api\nfunc (r *Router) Routes() map[string]func(string) string {\n    return map[string]func(string) string{\n        \"health\": r.S.Health,\n    }\n}\n";
    let routes = c.write("routes.go", body);
    let full = c.extract(&[server.clone(), routes.clone()]);
    let ids: BTreeMap<String, String> = nodes(&full)
        .iter()
        .map(|n| {
            (
                n["label"].as_str().unwrap().to_string(),
                n["id"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let mut data = full.clone();
    let mut diagnostics = graphicle::build::Diagnostics::default();
    let graph = graphicle::build_from_json(&mut data, true, None, &mut diagnostics).unwrap();
    let relations: Vec<String> = graphicle::affected::DEFAULT_AFFECTED_RELATIONS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let hits = graphicle::affected::affected_nodes(&graph, &ids[".Health()"], &relations, 1)
        .unwrap()
        .into_iter()
        .map(|h| {
            (
                h.node_id,
                h.via_relation,
                h.via_file.unwrap_or_default(),
                h.via_location.unwrap_or_default(),
            )
        })
        .collect::<BTreeSet<_>>();
    let routes_rel = |sf: &str| c.rel(sf);
    assert!(
        hits.iter()
            .any(|(id, rel, file, loc)| *id == ids[".Routes()"]
                && rel == "indirect_call"
                && routes_rel(file) == "routes.go"
                && loc == "L4"),
        "{hits:?}"
    );
    // The receiver's field and method now come from the unchanged server.go.
    std::fs::write(&routes, format!("\n{body}")).unwrap();
    let in_server = |v: &Value| c.rel(v["source_file"].as_str().unwrap_or("")) == "server.go";
    let mut options = c.options();
    options.resolution_context_nodes = nodes(&full)
        .iter()
        .filter(|n| in_server(n))
        .cloned()
        .collect();
    options.resolution_context_edges = edges(&full)
        .iter()
        .filter(|e| in_server(e))
        .cloned()
        .collect();
    let changed = graphicle::api::extract(&[routes], &options).unwrap();
    let got = edges(&changed)
        .iter()
        .filter(|e| e["relation"] == "indirect_call")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        got,
        [(
            ids[".Routes()"].clone(),
            ids[".Health()"].clone(),
            "L5".to_string()
        )]
    );
}

#[test]
fn go_package_initializer_owns_its_handler_table() {
    let edges = routes("var s = &Server{}\nvar routes = []routing.Handler{s.Health}\n");
    assert!(
        edges.contains_key(&key("routes.go", "indirect_call", ".Health()")),
        "{edges:?}"
    );
}

#[test]
fn go_literal_selectors_require_a_unique_method_in_scope() {
    let edges = routes(
        "\ntype Other struct{}\nfunc (Other) Health(name string) string { return name }\ntype Ambiguous struct { Server; Other }\ntype Hidden struct { Server; Health routing.Handler }\nvar s = &Server{}\nfunc Table(a *Ambiguous, h *Hidden, u *Unknown) []any {\n    var s struct{ Health routing.Handler }\n    return []any{a.Health, h.Health, u.Health, s.Health, routing.Wrap}\n}\n",
    );
    assert!(indirect(&edges).is_empty(), "{edges:?}");
}

#[test]
fn go_literal_keys_and_expressions_are_not_handler_values() {
    let edges = routes(
        "\nfunc Keys(s *Server) any { return map[any]routing.Handler{s.Health: nil} }\nfunc Call(s *Server) any { return []string{s.Health(\"ok\")} }\nfunc Both(s *Server) {\n    _ = []routing.Handler{s.Health}\n    s.Health(\"ok\")\n}\n",
    );
    assert!(indirect(&edges).is_empty(), "{edges:?}");
    assert!(
        edges.contains_key(&key("Call()", "calls", ".Health()")),
        "{edges:?}"
    );
    assert_eq!(
        edges[&key("Both()", "calls", ".Health()")]["source_location"],
        "L10"
    );
}

fn handler_sites(body: &str) -> BTreeSet<(String, String, String)> {
    let c = Corpus::new();
    let result = c.run(&[
        (
            "types.go",
            "package api\ntype Server struct{}\ntype Other struct{}\nfunc (*Server) Ready() {}\nfunc (*Other) Ready() {}\n",
        ),
        ("routes.go", body),
    ]);
    // Both types have the same method label, so check the declaring type.
    let owners: BTreeMap<String, String> = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap().to_string(),
                label_of(&result, e["source"].as_str().unwrap()),
            )
        })
        .collect();
    edges(&result)
        .iter()
        .filter(|e| e["relation"] == "indirect_call")
        .map(|e| {
            (
                label_of(&result, e["source"].as_str().unwrap()),
                owners[e["target"].as_str().unwrap()].clone(),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn site(a: &str, b: &str, c: &str) -> (String, String, String) {
    (a.to_string(), b.to_string(), c.to_string())
}

#[test]
fn go_type_switch_alias_binds_only_in_its_case() {
    let sites = handler_sites(
        "package api\nfunc Routes(s *Server, v any) []func() {\n    switch s := v.(type) {\n    case *Other: return []func(){s.Ready}\n    }\n    return []func(){s.Ready}\n}\nfunc Uncertain(s *Server, v interface{ Ready() }) []func() {\n    switch s := v.(type) {\n    case *Other, *Server: return []func(){s.Ready}\n    default: return []func(){s.Ready}\n    }\n}\n",
    );
    assert_eq!(
        sites,
        BTreeSet::from([
            site("Routes()", "Other", "L4"),
            site("Routes()", "Server", "L6")
        ])
    );
}

#[test]
fn go_select_receive_shadows_only_for_a_declaration() {
    let sites = handler_sites(
        "package api\nfunc Receive(s *Server, ch <-chan *Other) []func() {\n    select {\n    case s, ok := <-ch:\n        if ok { return []func(){s.Ready} }\n    default:\n    }\n    return []func(){s.Ready}\n}\nfunc Assign(s *Server, ch <-chan *Server) []func() {\n    select {\n    case s = <-ch: return []func(){s.Ready}\n    }\n}\n",
    );
    assert_eq!(
        sites,
        BTreeSet::from([
            site("Receive()", "Server", "L8"),
            site("Assign()", "Server", "L12")
        ])
    );
}
