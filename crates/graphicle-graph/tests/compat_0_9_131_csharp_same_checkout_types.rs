// Adapted from Graphify 0.9.131 (2434f097, #6152), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_csharp_same_checkout_types.py
//! C#: twin checkouts under one scan root (a repo and its worktree hold
//! identical files, so every type has two nodes) resolve each reference
//! to the copy in the referrer's own checkout. A folder outside both
//! copies binds to the canonical one: source paths compare by segment,
//! so `app/...` sorts before `app-feature/...`.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const FILES: [(&str, &str); 3] = [
    (
        "Core/IThing.cs",
        "namespace Acme.Core; public interface IThing { void Run(); }\n",
    ),
    (
        "Infra/Thing.cs",
        "using Acme.Core;\nnamespace Acme.Infra;\npublic class Thing : IThing { public void Run() {} }\n",
    ),
    (
        "Infra/Consumer.cs",
        "using Acme.Core;\nnamespace Acme.Infra;\npublic class Consumer { private readonly IThing _thing;\n  public Consumer(IThing thing) { _thing = thing; } }\n",
    ),
];

const STARTUP: &str = "using Acme.Core;\nnamespace Acme.Web;\npublic class Startup { private readonly IThing _thing;\n  public Startup(IThing thing) { _thing = thing; } }\n";

struct Run {
    result: Value,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

fn run(roots: &[&str], extra: &[(&str, &str)]) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    let mut write = |rel: String, body: &str| {
        let path = root.join(&rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        paths.push(path);
    };
    for (rel, body) in extra {
        write(rel.to_string(), body);
    }
    for checkout in roots {
        for (rel, body) in FILES {
            write(format!("{checkout}/{rel}"), body);
        }
    }
    let cache = tempfile::tempdir().unwrap();
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(cache.path().to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    Run {
        result,
        root,
        _dir: dir,
    }
}

impl Run {
    /// The node's source file relative to the scan root, `/`-separated.
    fn file_of(&self, node: &Value) -> String {
        let raw = node["source_file"]
            .as_str()
            .unwrap_or("")
            .replace('\\', "/");
        let root = self.root.to_string_lossy().replace('\\', "/");
        match Path::new(&raw).is_absolute() {
            true => raw
                .strip_prefix(&format!("{root}/"))
                .unwrap_or(&raw)
                .to_string(),
            false => raw,
        }
    }

    fn by_id(&self) -> BTreeMap<String, &Value> {
        self.result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["id"].as_str().map(|id| (id.to_string(), n)))
            .collect()
    }

    fn ithing(&self, checkout: &str) -> String {
        let ids: Vec<String> = self.result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| {
                n["label"] == "IThing" && self.file_of(n).starts_with(&format!("{checkout}/"))
            })
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids.len(), 1, "{ids:?}");
        ids[0].clone()
    }

    fn targets(&self, relation: &str, checkout: &str) -> BTreeSet<String> {
        let by_id = self.by_id();
        self.result
            .get("edges")
            .or_else(|| self.result.get("links"))
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == relation)
            .filter(|e| {
                e["source"]
                    .as_str()
                    .and_then(|id| by_id.get(id))
                    .is_some_and(|n| self.file_of(n).starts_with(&format!("{checkout}/")))
            })
            .filter(|e| {
                e["target"]
                    .as_str()
                    .and_then(|id| by_id.get(id))
                    .is_some_and(|n| n["label"] == "IThing")
            })
            .map(|e| e["target"].as_str().unwrap().to_string())
            .collect()
    }
}

#[test]
fn twin_checkouts_bind_to_their_own_copy() {
    let run = run(&["app", "app-feature"], &[]);
    for checkout in ["app", "app-feature"] {
        let own = BTreeSet::from([run.ithing(checkout)]);
        assert_eq!(run.targets("implements", checkout), own, "{checkout}");
        assert_eq!(run.targets("references", checkout), own, "{checkout}");
    }
}

#[test]
fn single_checkout_still_resolves() {
    let run = run(&["app"], &[]);
    let own = BTreeSet::from([run.ithing("app")]);
    assert_eq!(run.targets("implements", "app"), own);
    assert_eq!(run.targets("references", "app"), own);
}

#[test]
fn unrelated_folder_binds_to_the_canonical_copy() {
    let run = run(&["app", "app-feature"], &[("web/Startup.cs", STARTUP)]);
    assert_eq!(
        run.targets("references", "web"),
        BTreeSet::from([run.ithing("app")])
    );
}
