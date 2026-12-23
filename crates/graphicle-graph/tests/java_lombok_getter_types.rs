// Adapted from Graphify 0.9.132, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_java_lombok_getter.py
//! Lombok writes a getter for a field of any type, not only for one whose
//! type is a class of the project.
mod compat132;
use compat132::{Corpus, nodes};

fn getters(source: &str) -> Vec<String> {
    let corpus = Corpus::new();
    let path = corpus.write("T.java", source);
    let result = corpus.extract(&[path]);
    let mut found: Vec<String> = nodes(&result)
        .iter()
        .filter(|n| n["metadata"]["lombok"] == "Getter")
        .map(|n| n["label"].as_str().unwrap().to_string())
        .collect();
    found.sort();
    found
}

#[test]
fn getter_name_follows_lombok() {
    for (declaration, want) in [
        ("boolean active;", vec![".isActive()"]),
        ("boolean isReady;", vec![".isReady()"]),
        ("Boolean flag;", vec![".getFlag()"]),
        ("String uRL;", vec![".getURL()"]),
        ("int a, b;", vec![".getA()", ".getB()"]),
    ] {
        let source =
            format!("import lombok.Getter;\nclass T {{ @Getter private {declaration} }}\n");
        assert_eq!(getters(&source), want, "{declaration}");
    }
}

#[test]
fn class_level_getter_skips_static_fields() {
    let source = "import lombok.Getter;\n@Getter\nclass W {\n  private static int sCount;\n  private int count;\n}\n";
    assert_eq!(getters(source), vec![".getCount()"]);
}
