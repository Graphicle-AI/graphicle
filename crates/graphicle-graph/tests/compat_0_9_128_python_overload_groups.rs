// Adapted from Graphify 0.9.128 (124796a4), Apache-2.0; see NOTICE.md.
//! Only the stub that claimed a node moves it to the implementation. Two
//! overload groups that share an id (methods under `if TYPE_CHECKING:` in
//! two classes of one file) keep the first group's implementation, and a
//! stub after a real definition moves nothing.
mod compat132;
use compat132::*;

fn line_of(text: &str) -> String {
    let c = Corpus::new();
    let r = c.run(&[("m.py", text)]);
    let lines = nodes(&r)
        .iter()
        .filter(|n| n["id"] == "m_get")
        .map(|n| n["source_location"].as_str().unwrap_or("").to_string())
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 1, "{:?}", all_labels(&r));
    lines[0].clone()
}

#[test]
fn a_second_overload_group_of_one_id_leaves_the_node_at_the_first() {
    let class = |name: &str| {
        format!(
            "class {name}:\n    if TYPE_CHECKING:\n        @overload\n        def __get__(self, a: None): ...\n        @overload\n        def __get__(self, a: int): ...\n        def __get__(self, a): ...\n\n"
        )
    };
    let text = format!(
        "from typing import TYPE_CHECKING, overload\n\n{}{}",
        class("A"),
        class("B")
    );
    assert_eq!(line_of(&text), "L9");
}

#[test]
fn a_stub_after_a_real_definition_moves_nothing() {
    let text = "from typing import overload\n\ndef get(a):\n    return a\n\n@overload\ndef get(a: int): ...\ndef get(a):\n    return a\n";
    assert_eq!(line_of(text), "L3");
}
