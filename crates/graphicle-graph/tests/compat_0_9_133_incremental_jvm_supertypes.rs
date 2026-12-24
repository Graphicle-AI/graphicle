// Adapted from Graphify 0.9.133 (683762c1, #6201), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_incremental_context_markers.py
//! A JVM supertype in an unchanged file: an incremental run tells a class
//! from an interface as a full build does, and walks an unchanged type's
//! interfaces.
mod compat133;
use compat133::*;

#[test]
fn kotlin_supertype_in_an_unchanged_file_matches_a_full_build() {
    // A bare supertype (no `()`) with a secondary constructor: only the JVM
    // pass can tell class from interface, by the target's `_kotlin_class`.
    let child = "package demo\n\nclass Child : Base {\n    constructor() : super()\n    fun run(): String = greet()\n}\n";
    let touched = format!("{child}// touched\n");
    let (_, edges) = matches_full_build(
        &[
            (
                "Base.kt",
                "package demo\n\nopen class Base {\n    fun greet(): String = \"hi\"\n}\n",
            ),
            ("Child.kt", child),
        ],
        &[&[("Child.kt", Some(&touched))]],
    );
    assert!(edges.iter().any(|e| e.2 == "inherits"), "{edges:?}");
}

#[test]
fn java_types_of_unchanged_files_keep_their_package() {
    let child = "package app;\nimport demo.Base;\npublic class Child extends Base implements demo.Face {}\n";
    let touched = format!("{child}// touched\n");
    let (_, edges) = matches_full_build(
        &[
            ("demo/Base.java", "package demo;\npublic class Base {}\n"),
            ("other/Base.java", "package other;\npublic class Base {}\n"),
            (
                "demo/Face.java",
                "package demo;\npublic interface Face {}\n",
            ),
            ("app/Child.java", child),
        ],
        &[&[("app/Child.java", Some(&touched))]],
    );
    assert!(
        edges.contains(&edge(
            "app_child_child",
            "demo_base_base",
            "inherits",
            "EXTRACTED"
        )),
        "{edges:?}"
    );
}
