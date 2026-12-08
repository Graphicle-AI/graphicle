// Adapted from Graphify 0.9.125 (3532f01e, 2360070c, c341a42f; #5689,
// #5682), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_ts_local_alias_calls.py, tests/test_ts_generic_type_params.py,
// tests/test_python_pep695_type_params.py
//! TypeScript calls through a scoped `const alias = localFn` of a
//! module-level function resolve to it, and nothing else guesses; generic
//! type parameters (TypeScript, Python PEP 695) are not references to a
//! same-named type.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn run(root: &Path, files: &[(&str, &str)]) -> Value {
    let mut paths = vec![];
    for (rel, text) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        paths.push(path);
    }
    let options = ExtractOptions {
        root: Some(root.to_path_buf()),
        cache_root: Some(root.join("cache")),
        parallel: false,
        ..Default::default()
    };
    extract(&paths, &options).unwrap()
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn nodes(result: &Value) -> BTreeMap<String, Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (s(&n["id"]), n.clone()))
        .collect()
}

/// (caller label, callee label) of every `calls` edge.
fn calls(result: &Value) -> BTreeSet<(String, String)> {
    let nodes = nodes(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                s(&nodes[&s(&e["source"])]["label"]),
                s(&nodes[&s(&e["target"])]["label"]),
            )
        })
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.into(), b.into())
}

// -- TypeScript local function aliases (3532f01e) -----------------------------

#[test]
fn local_function_alias_resolves() {
    for suffix in [".ts", ".tsx"] {
        let (_d, root) = tmp();
        let name = format!("factory{suffix}");
        let r = run(
            &root,
            &[(
                &name,
                "function save() {}\nexport function factory() {\n  const persist = save;\n  return persist();\n}\n",
            )],
        );
        assert_eq!(
            calls(&r),
            BTreeSet::from([pair("factory()", "save()")]),
            "{suffix}"
        );
    }
}

#[test]
fn local_function_alias_inside_nested_callable() {
    let (_d, root) = tmp();
    let r = run(
        &root,
        &[(
            "factory.ts",
            "function save() {}\nexport function factory() {\n  const scope = () => { const persist = save; return persist(); };\n  return { scope };\n}\n",
        )],
    );
    assert_eq!(calls(&r), BTreeSet::from([pair("scope()", "save()")]));
}

#[test]
fn local_function_alias_hoisted_target() {
    let (_d, root) = tmp();
    let r = run(
        &root,
        &[(
            "factory.ts",
            "export function factory() {\n  const persist = save;\n  return persist();\n}\nfunction save() {}\n",
        )],
    );
    assert_eq!(calls(&r), BTreeSet::from([pair("factory()", "save()")]));
}

#[test]
fn local_alias_does_not_guess() {
    for body in [
        // alias rebound
        "const persist = save; persist = callback; return persist();",
        "const persist = save; ({persist} = input); return persist();",
        // use before the alias declaration
        "return persist(); const persist = save;",
        // let, not const
        "let persist = save; return persist();",
        // initializer is not a single identifier
        "const persist = save.bind(null); return persist();",
        "const persist = choose ? save : callback; return persist();",
        "const {persist} = {persist: save}; return persist();",
        // shadowing / redeclaration of the alias name
        "const persist = save; const persist = callback; return persist();",
        "const persist = save; return ((persist) => persist())(callback);",
        // target shadowed in the same block as the alias
        "{ const save = callback; const persist = save; return persist(); }",
        // target shadowed by an enclosing function parameter
        "function outer(save) { const persist = save; return persist(); }",
        // target shadowed in an enclosing function
        "function outer() { function save() {} const persist = save; return persist(); }",
        // target is not a function declaration
        "const save = callback; const persist = save; return persist();",
        "enum save { member } const persist = save; return persist();",
        "const save = { flush() {} }; const persist = save; return persist();",
        // overloads: two module-level declarations of the same name
        "const persist = save; return persist();\n}\nfunction save() {}\nfunction save(value: number) {}",
        // module-level reassignment of the target
        "const persist = save; return persist();\n}\nsave = callback;",
    ] {
        let (_d, root) = tmp();
        let source = format!(
            "function save() {{}}\nexport function factory(callback: () => void, choose: boolean, input: any) {{\n  const scope = () => {{ {body} }};\n  return {{ scope }};\n}}\n"
        );
        let r = run(&root, &[("factory.ts", &source)]);
        assert_eq!(calls(&r), BTreeSet::new(), "{body}");
    }
}

#[test]
fn local_alias_does_not_shadow_the_import_path() {
    let (_d, root) = tmp();
    let r = run(
        &root,
        &[
            (
                "factory.ts",
                "import { save } from './target';\nexport function factory() {\n  const persist = save;\n  return persist();\n}\n",
            ),
            ("target.ts", "export function save() {}\n"),
        ],
    );
    let nodes = nodes(&r);
    let found: BTreeSet<(String, String, String)> = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            let target = &nodes[&s(&e["target"])];
            (
                s(&nodes[&s(&e["source"])]["label"]),
                s(&target["label"]),
                Path::new(&s(&target["source_file"]))
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect();
    assert_eq!(
        found,
        BTreeSet::from([("factory()".into(), "save()".into(), "target.ts".into())])
    );
}

// -- TypeScript generic type parameters (2360070c) ------------------------------

#[test]
fn typescript_skips_generic_type_parameters_shadowing_imported_types() {
    let (_d, root) = tmp();
    let r = run(
        &root,
        &[
            (
                "models.ts",
                "export class Item {}\nexport class Result {}\nexport class Base {}\n",
            ),
            (
                "gen.ts",
                "import { Item, Result, Base } from './models';\n\nexport interface Repo<Item extends Base> {\n  fetch(x: Item): Result;\n}\n\nexport class Container<Item> {\n  item!: Item;\n  list!: Array<Item>;\n  results!: Array<Result>;\n  map<Result>(fn: (x: Item) => Result): Result {\n    throw new Error('unimplemented');\n  }\n}\n\nexport class Concrete {\n  item!: Item;\n  get(x: Item): Result {\n    throw new Error('unimplemented');\n  }\n}\n",
            ),
        ],
    );
    let refs: BTreeSet<(String, String, String)> = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| (s(&e["source"]), s(&e["target"]), s(&e["context"])))
        .collect();
    let t = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    // Generic type parameters on Container / Repo / map do not link to models.ts.
    for absent in [
        t("gen_container", "models_item", "field"),
        t("gen_container", "models_item", "generic_arg"),
        t("gen_container_map", "models_item", "parameter_type"),
        t("gen_container_map", "models_result", "parameter_type"),
        t("gen_container_map", "models_result", "return_type"),
        t("gen_repo_fetch", "models_item", "parameter_type"),
    ] {
        assert!(!refs.contains(&absent), "{absent:?} in {refs:?}");
    }
    // Non-shadowed external references are still extracted.
    for present in [
        t("gen_repo_fetch", "models_result", "return_type"),
        t("gen_container", "models_result", "generic_arg"),
        t("gen_concrete", "models_item", "field"),
        t("gen_concrete_get", "models_item", "parameter_type"),
        t("gen_concrete_get", "models_result", "return_type"),
    ] {
        assert!(refs.contains(&present), "{present:?} not in {refs:?}");
    }
}

// -- Python PEP 695 type parameters (c341a42f) ----------------------------------

/// (target label, context) of `source_label`'s `references` edges.
fn refs_from(result: &Value, source_label: &str) -> BTreeSet<(String, String)> {
    let nodes = nodes(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .filter(|e| {
            nodes
                .get(&s(&e["source"]))
                .is_some_and(|n| n["label"] == source_label)
        })
        .map(|e| (s(&nodes[&s(&e["target"])]["label"]), s(&e["context"])))
        .collect()
}

fn py(src: &str) -> Value {
    let (_d, root) = tmp();
    run(&root, &[("generics.py", src)])
}

fn targets(refs: &BTreeSet<(String, String)>) -> BTreeSet<String> {
    refs.iter().map(|(l, _)| l.clone()).collect()
}

#[test]
fn pep695_function_type_params_skip_phantom_stubs() {
    let r = py(
        "class Item:\n    pass\n\n\ndef first[T](items: list[T], extra: Item) -> T:\n    return items[0]\n",
    );
    let refs = refs_from(&r, "first()");
    assert!(!refs.contains(&pair("T", "generic_arg")), "{refs:?}");
    assert!(!refs.contains(&pair("T", "return_type")), "{refs:?}");
    assert!(refs.contains(&pair("Item", "parameter_type")), "{refs:?}");
    assert!(
        !r["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["label"] == "T")
    );
}

#[test]
fn pep695_class_and_method_type_params_in_scope() {
    let r = py(
        "class Base:\n    pass\n\n\nclass Item:\n    pass\n\n\nclass Box[K, V: Base]:\n    def map_val[U](self, k: K, v: V, fn: U, item: Item) -> tuple[V, U]:\n        return (v, fn)\n",
    );
    let found = targets(&refs_from(&r, ".map_val()"));
    for name in ["K", "V", "U"] {
        assert!(!found.contains(name), "{found:?}");
    }
    assert!(found.contains("Item"), "{found:?}");
}

#[test]
fn pep695_bounded_type_param_keeps_concrete_bound_and_paramspec() {
    let r = py(
        "from typing import Callable\n\n\nclass Base:\n    pass\n\n\nclass Model:\n    pass\n\n\ndef wrap[T: Base, **P](x: T, b: Base, fn: Callable[P, Model]) -> T:\n    return x\n",
    );
    let found = targets(&refs_from(&r, "wrap()"));
    assert!(!found.contains("T") && !found.contains("P"), "{found:?}");
    assert!(
        found.contains("Base") && found.contains("Model"),
        "{found:?}"
    );
}

#[test]
fn pep695_paramspec_and_typevartuple_skipped() {
    let r = py(
        "class Model:\n    pass\n\n\ndef invoke[*Ts, **P](args: tuple[*Ts], model: Model) -> list[Model]:\n    return [model]\n",
    );
    let found = targets(&refs_from(&r, "invoke()"));
    assert!(!found.contains("Ts"), "{found:?}");
    assert!(found.contains("Model"), "{found:?}");
}

#[test]
fn pep695_outer_type_param_does_not_leak_to_top_level_sibling() {
    let r = py(
        "class T:\n    pass\n\n\ndef generic_fn[T](x: T) -> T:\n    return x\n\n\ndef concrete_fn(x: T) -> T:\n    return x\n",
    );
    assert_eq!(refs_from(&r, "generic_fn()"), BTreeSet::new());
    let concrete = refs_from(&r, "concrete_fn()");
    assert!(
        concrete.contains(&pair("T", "parameter_type")),
        "{concrete:?}"
    );
    assert!(concrete.contains(&pair("T", "return_type")), "{concrete:?}");
}
