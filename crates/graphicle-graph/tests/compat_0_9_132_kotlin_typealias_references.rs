// Adapted from Graphify 0.9.132 (4a51d985, #6221), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_typealias_declarations.py
//! A Kotlin typealias references its target type (nullable and generic
//! targets included); a qualified target, a type parameter in scope and
//! the alias itself are not referenced.
mod compat132;
use compat132::*;
use serde_json::Value;

fn refs<'a>(result: &'a Value, from: &str, to: &str) -> Vec<&'a Value> {
    let (from, to) = (id_of(result, from), id_of(result, to));
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "references" && e["source"] == from && e["target"] == to)
        .collect()
}

#[test]
fn typealias_emits_reference_edge_to_target_type() {
    let c = Corpus::new();
    let r = c.run(&[(
        "m.kt",
        "class Repository\ntypealias Repo = Repository\nclass Service(val repo: Repository)\n",
    )]);
    assert!(
        node(&r, "Repository")["source_file"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        node(&r, "Repo")["source_file"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let alias = refs(&r, "Repo", "Repository");
    assert!(!alias.is_empty(), "{:?}", edges(&r));
    assert_eq!(alias[0]["confidence"], "EXTRACTED");
    assert_eq!(alias[0]["source_location"], "L2");
    assert!(!refs(&r, "Service", "Repository").is_empty());
}

#[test]
fn typealias_nullable_and_generic_targets_emit_reference_edges() {
    let c = Corpus::new();
    let r = c.run(&[(
        "m.kt",
        "class Repository\ntypealias OptRepo = Repository?\ntypealias RepoList = List<Repository>\n",
    )]);
    let opt = refs(&r, "OptRepo", "Repository");
    assert!(!opt.is_empty(), "{:?}", edges(&r));
    assert_eq!(opt[0]["confidence"], "EXTRACTED");
    assert_eq!(opt[0]["source_location"], "L2");
    let list = refs(&r, "RepoList", "Repository");
    assert!(!list.is_empty(), "{:?}", edges(&r));
    assert_eq!(list[0]["confidence"], "EXTRACTED");
    assert_eq!(list[0]["source_location"], "L3");
    assert_eq!(list[0]["context"], "generic_arg");
}

#[test]
fn typealias_skips_qualified_type_params_and_self_reference() {
    let c = Corpus::new();
    let r = c.run(&[(
        "m.kt",
        "class Repository\nclass Box<T>\ntypealias RemoteRepo = other.Repository\ntypealias BoxAlias<T> = Box<T>\ntypealias Self = Self\n",
    )]);
    let remote = id_of(&r, "RemoteRepo");
    assert!(
        !edges(&r)
            .iter()
            .any(|e| e["relation"] == "references" && e["source"] == remote.as_str()),
        "a qualified typealias target must not bind to a local type"
    );
    let box_alias = id_of(&r, "BoxAlias");
    let box_refs = edges(&r)
        .iter()
        .filter(|e| e["relation"] == "references" && e["source"] == box_alias.as_str())
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(box_refs, [id_of(&r, "Box")]);
    assert!(
        labelled(&r, "T").is_empty(),
        "a type parameter must not mint a stub"
    );
    let self_alias = id_of(&r, "Self");
    assert!(!edges(&r).iter().any(|e| e["relation"] == "references"
        && e["source"] == self_alias.as_str()
        && e["target"] == self_alias.as_str()));
}
