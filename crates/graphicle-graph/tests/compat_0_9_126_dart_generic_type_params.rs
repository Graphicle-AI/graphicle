//! Mirrors upstream `tests/test_dart_generic_type_params.py` (Graphify
//! 0.9.126, 190fe770): declared generic type parameters of classes,
//! typedefs, methods and top-level functions mint no `references` stubs,
//! while concrete type lookups keep their edges.
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

fn extract(src: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("generics.dart");
    std::fs::write(&path, src).unwrap();
    graphicle::extractors::dart::extract_dart(&path).unwrap()
}

fn ref_targets(result: &Value) -> BTreeSet<String> {
    let nodes: HashMap<&str, &Value> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect();
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .filter_map(|e| nodes.get(e["target"].as_str().unwrap()))
        .map(|n| n["label"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn generic_function_and_method_declarations_emit_no_phantom_type_params() {
    let result = extract(
        "class Box<T> {\n\
         \x20 T item;\n\
         \x20 Box(this.item);\n\
         \x20 T map<U>(U u) {\n\
         \x20   final svc = locator<ApiService>();\n\
         \x20   return item;\n\
         \x20 }\n\
         }\n\
         R first<R>(List<R> xs) => xs.first;\n\
         Future<T> bounded<T extends BaseEntity>(T val) async => val;\n",
    );
    let refs = ref_targets(&result);
    for name in ["T", "U", "R"] {
        assert!(!refs.contains(name), "{name} in {refs:?}");
    }
    assert!(refs.contains("ApiService"), "{refs:?}");
}

#[test]
fn class_extends_and_body_lookups_skip_class_type_params() {
    let result = extract(
        "class Container<X> {}\n\
         class Wrapper<T, U> extends Container<T> {\n\
         \x20 void load(BuildContext context) {\n\
         \x20   final a = context.read<U>();\n\
         \x20   final b = context.read<RealBloc>();\n\
         \x20 }\n\
         }\n",
    );
    let refs = ref_targets(&result);
    for name in ["T", "U"] {
        assert!(!refs.contains(name), "{name} in {refs:?}");
    }
    assert!(refs.contains("RealBloc"), "{refs:?}");
}

#[test]
fn typedef_and_expression_lookups_preserved() {
    let result = extract(
        "typedef Identity<T> = T;\n\
         typedef ServiceAlias<T> = ApiService;\n\
         void boot(BuildContext context) {\n\
         \x20 final repo = GetIt.I<UserRepo>();\n\
         \x20 context.read<AuthBloc>();\n\
         }\n",
    );
    let refs = ref_targets(&result);
    assert!(!refs.contains("T"), "{refs:?}");
    for name in ["ApiService", "UserRepo", "AuthBloc"] {
        assert!(refs.contains(name), "{name} missing from {refs:?}");
    }
}
