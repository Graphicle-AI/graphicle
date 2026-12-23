//! `<Inner />` calls a component declared inside the function around it, as
//! `<Top />` calls one of the module.
mod compat132;
use compat132::{Corpus, edges, nodes};

#[test]
fn a_tag_calls_the_component_in_scope() {
    let corpus = Corpus::new();
    let path = corpus.write(
        "panel.tsx",
        "export const Outer = () => {\n  const Inner = () => {\n    return <b>x</b>;\n  };\n  return <Inner />;\n};\nconst Top = () => <i/>;\nexport const Use = () => <Top></Top>;\nexport const Other = () => <Inner />;\n",
    );
    let result = corpus.extract(&[path]);
    let label = |id: &serde_json::Value| {
        nodes(&result)
            .iter()
            .find(|n| n["id"] == *id)
            .and_then(|n| n["label"].as_str())
            .unwrap()
            .to_string()
    };
    let mut calls: Vec<_> = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (label(&e["source"]), label(&e["target"])))
        .collect();
    calls.sort();
    // `Inner` is not in scope in `Other`.
    let want = [("Outer()", "Inner()"), ("Use()", "Top()")];
    assert_eq!(calls, want.map(|(a, b)| (a.to_string(), b.to_string())));
}
