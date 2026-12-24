// Adapted from Graphify 0.9.133 (0f052219, #6252; 87ae5988, #6253),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_objc_dot_receivers.py,
// tests/test_objc_getter_relations.py
//! Objective-C dot syntax links a getter only when the receiver is known to
//! be the class itself, and a dot read and a message to one getter are two
//! relations.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extractors::objc::extract_objc;
use serde_json::Value;

fn labelled(result: &Value, id: &Value) -> String {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == *id)
        .and_then(|n| n["label"].as_str())
        .unwrap_or("")
        .to_string()
}

struct View<'a> {
    kind: &'a str,
    getter: &'a str,
    peer: &'a str,
}

const VIEW: View<'static> = View {
    kind: "-",
    getter: "- (int)value",
    peer: "View *",
};

/// `(getter, line)` of every `accesses` edge of a method with this body.
fn accesses(body: &str, view: &View<'_>) -> Vec<(String, String)> {
    let View { kind, getter, peer } = view;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("View.m");
    std::fs::write(
        &path,
        format!(
            "@implementation View\n{getter} {{ return 1; }}\n- (Other *)child {{ return nil; }}\n{kind} (void)read:(Other *)other peer:({peer})peer {{\n{body}\n}}\n@end\n"
        ),
    )
    .unwrap();
    let result = extract_objc(&path).unwrap();
    assert!(result.get("error").is_none(), "{result}");
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "accesses")
        .map(|e| {
            (
                labelled(&result, &e["target"]),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn found(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn unrelated_receiver_cannot_borrow_a_getter() {
    for body in [
        "(void)other.value;",
        "Other *local = other; (void)local.value;",
        "id unknown = other; (void)unknown.value;",
        "(void)self->value;",
        "(void)[other child].value;",
        "{ Other *peer = other; (void)peer.value; }",
        "void (^read)(Other *) = ^(Other *peer) { (void)peer.value; };",
        "for (id peer in items) { (void)peer.value; }",
        "for (Other *peer in items) { (void)peer.value; }",
    ] {
        // Only the control on the next line reaches the getter.
        assert_eq!(
            accesses(&format!("{body}\n(void)self.value;"), &VIEW),
            found(&[("-value", "L6")]),
            "{body}"
        );
    }
}

#[test]
fn qualified_same_class_parameter_keeps_the_getter() {
    for peer in [
        "View * _Nullable",
        "View * _Nonnull",
        "View * _Null_unspecified",
        "nullable View *",
        "nonnull View *",
        "null_unspecified View *",
        "const View *",
        "View * __weak",
        "View /* owner */ * const",
    ] {
        assert_eq!(
            accesses("(void)peer.value;", &View { peer, ..VIEW }),
            found(&[("-value", "L5")]),
            "{peer}"
        );
    }
    for peer in [
        "Other * _Nullable",
        "View **",
        "View * _Nullable *",
        "View * (^)(void)",
        "View * (*)(void)",
    ] {
        assert_eq!(
            accesses(
                "(void)peer.value;\n(void)self.value;",
                &View { peer, ..VIEW }
            ),
            found(&[("-value", "L6")]),
            "{peer}"
        );
    }
}

#[test]
fn known_instance_chain_and_shadow() {
    for receiver in ["self", "(self)", "peer", "local"] {
        assert_eq!(
            accesses(
                &format!("View *local = peer; (void){receiver}.value;"),
                &VIEW
            ),
            found(&[("-value", "L5")]),
            "{receiver}"
        );
    }
    assert_eq!(
        accesses("(void)self.child.value;\n(void)self.value;", &VIEW),
        found(&[("-child", "L5"), ("-value", "L6")])
    );
    assert_eq!(
        accesses(
            "{ id peer = other; (void)peer.value; }\n(void)peer.value;",
            &VIEW
        ),
        found(&[("-value", "L6")])
    );
}

#[test]
fn dot_requires_the_matching_method_kind_and_zero_arguments() {
    let body = "(void)self.value;";
    assert_eq!(accesses(body, &View { kind: "+", ..VIEW }), found(&[]));
    assert_eq!(
        accesses(
            body,
            &View {
                getter: "- (int)value:(int)x",
                ..VIEW
            }
        ),
        found(&[])
    );
    assert_eq!(
        accesses(
            "(void)View.value;",
            &View {
                getter: "+ (int)value",
                ..VIEW
            }
        ),
        found(&[("+value", "L5")])
    );
}

#[test]
fn getter_keeps_its_first_location_per_relation() {
    let (read, send) = ("(void)self.value;", "[self value];");
    for (body, expected) in [
        (
            format!("{read}\n{send}"),
            vec![("accesses", "L4"), ("calls", "L5")],
        ),
        (
            format!("{send}\n{read}"),
            vec![("accesses", "L5"), ("calls", "L4")],
        ),
        (
            format!("{read} {send}"),
            vec![("accesses", "L4"), ("calls", "L4")],
        ),
        (format!("{read}\n{read}"), vec![("accesses", "L4")]),
        (format!("{send}\n{send}"), vec![("calls", "L4")]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("View.m");
        std::fs::write(
            &path,
            format!(
                "@implementation View\n- (int)value {{ return 1; }}\n- (void)read {{\n{body}\n}}\n@end\n"
            ),
        )
        .unwrap();
        let options = ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("out")),
            parallel: false,
            ..Default::default()
        };
        for result in [
            extract_objc(&path).unwrap(),
            extract(std::slice::from_ref(&path), &options).unwrap(),
        ] {
            let mut observed: Vec<(String, String)> = result["edges"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| {
                    labelled(&result, &e["source"]) == "-read"
                        && labelled(&result, &e["target"]) == "-value"
                })
                .map(|e| {
                    (
                        e["relation"].as_str().unwrap().to_string(),
                        e["source_location"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            observed.sort();
            assert_eq!(observed, found(&expected), "{body}");
        }
    }
}
