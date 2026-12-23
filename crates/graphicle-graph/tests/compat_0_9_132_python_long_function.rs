// Adapted from Graphify 0.9.132 (d6a3ba76, #6166), Apache-2.0; see
// NOTICE.md.
//! A function body's own imports are read once, not once for every call and
//! callback in it: a generated function with thousands of statements took
//! minutes. The local import still hides the module's own definition.
mod compat132;
use compat132::*;

#[test]
fn a_long_function_resolves_its_calls_and_callbacks() {
    let mut text = String::from(
        "def cm():\n    pass\n\ndef cb():\n    pass\n\ndef hidden():\n    pass\n\ndef go():\n",
    );
    for i in 0..2000 {
        text.push_str(&format!(
            "    with cm() as x{i}:\n        run(cb, x{i})\n        run(hidden)\n"
        ));
    }
    text.push_str("    from other import hidden\n");
    let c = Corpus::new();
    let r = c.run(&[("m.py", &text)]);
    assert_eq!(
        target_ids_from(&r, "m_go", "calls"),
        ["m_cm".to_string()].into()
    );
    assert_eq!(
        target_ids_from(&r, "m_go", "indirect_call"),
        ["m_cb".to_string()].into()
    );
}
