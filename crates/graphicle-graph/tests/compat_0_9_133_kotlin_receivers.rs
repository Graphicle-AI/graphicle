// Adapted from Graphify 0.9.133 (5efe457a, #6238; 34071197, #6234;
// c97b0408, #6235), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_kotlin_super_method_calls.py,
// tests/test_kotlin_local_object_receiver.py,
// tests/test_kotlin_anonymous_member_scope.py
//! Kotlin receivers: `super.m()` walks the base chain, a call on this file's
//! object binds through that object, and a call on a call's result never
//! binds to an unrelated anonymous object.
mod compat133;
use compat133::*;
use std::collections::BTreeSet;

const GRAND: &str = "open class GrandBase {\n    open fun grandOnly() {}\n}\n";
const BASE: &str =
    "open class KBase : GrandBase() {\n    open fun init() {}\n    fun baseOnly() {}\n}\n";
const SUB: &str = "class KSub : KBase() {\n    override fun init() {\n        super.init()\n        super.baseOnly()\n        super.grandOnly()\n    }\n}\n";

#[test]
fn super_method_calls_resolve_across_files_without_a_self_loop() {
    let result = run(&[
        ("GrandBase.kt", GRAND),
        ("KBase.kt", BASE),
        ("KSub.kt", SUB),
    ]);
    let found: BTreeSet<_> = id_pairs(&result, "calls")
        .into_iter()
        .map(|(s, t)| {
            (
                source_of(&result, &s),
                label_of(&result, &s),
                source_of(&result, &t),
                label_of(&result, &t),
            )
        })
        .collect();
    let call = |file: &str, label: &str| {
        (
            "KSub.kt".to_string(),
            ".init()".to_string(),
            file.to_string(),
            label.to_string(),
        )
    };
    assert!(found.contains(&call("KBase.kt", ".init()")), "{found:?}");
    assert!(
        found.contains(&call("KBase.kt", ".baseOnly()")),
        "{found:?}"
    );
    assert!(
        found.contains(&call("GrandBase.kt", ".grandOnly()")),
        "{found:?}"
    );
    assert!(!found.contains(&call("KSub.kt", ".init()")), "{found:?}");
}

#[test]
fn super_method_calls_fail_closed_on_unknown_or_ambiguous_bases() {
    let result = run(&[
        ("A.kt", "interface A {\n    fun dup() {}\n}\n"),
        ("B.kt", "interface B {\n    fun dup() {}\n}\n"),
        (
            "C.kt",
            "class C : A, B {\n    override fun dup() {\n        super.dup()\n    }\n}\n",
        ),
        (
            "Orphan.kt",
            "class Orphan : MissingBase() {\n    fun run() {\n        super.nope()\n    }\n}\n",
        ),
    ]);
    assert!(id_pairs(&result, "calls").is_empty());
}

#[test]
fn super_method_calls_match_a_full_build_after_an_edit() {
    let edited = format!("{SUB}// edited\n");
    let (_, edges) = matches_full_build(
        &[
            ("GrandBase.kt", GRAND),
            ("KBase.kt", BASE),
            ("KSub.kt", SUB),
        ],
        &[&[("KSub.kt", Some(&edited))]],
    );
    assert_eq!(edges.iter().filter(|e| e.2 == "calls").count(), 3);
    // Through an interface of an unchanged file.
    let user =
        "class User : Middle {\n    override fun hello() {\n        super.hello()\n    }\n}\n";
    let edited = format!("{user}// edited\n");
    let (_, edges) = matches_full_build(
        &[
            ("Top.kt", "interface Top {\n    fun hello() {}\n}\n"),
            (
                "Middle.kt",
                "interface Middle : Top {\n    fun other() {}\n}\n",
            ),
            ("User.kt", user),
        ],
        &[&[("User.kt", Some(&edited))]],
    );
    assert!(
        edges.contains(&edge(
            "user_user_hello",
            "top_top_hello",
            "calls",
            "EXTRACTED"
        )),
        "{edges:?}"
    );
}

/// `(caller, owner of the icon)` of every call of an `icon`.
fn icon_calls(code: &str) -> BTreeSet<(String, Option<String>)> {
    let result = run(&[("Icons.kt", code)]);
    let owners = owners(&result);
    id_pairs(&result, "calls")
        .into_iter()
        .filter(|(_, t)| matches!(label_of(&result, t).as_str(), ".icon()" | "icon()"))
        .map(|(s, t)| (label_of(&result, &s), owners.get(&t).cloned()))
        .collect()
}

fn icons(found: &[(&str, Option<&str>)]) -> BTreeSet<(String, Option<String>)> {
    found
        .iter()
        .map(|(caller, owner)| (caller.to_string(), owner.map(str::to_string)))
        .collect()
}

#[test]
fn object_receiver_is_independent_of_declaration_order() {
    let (theme, alt, fallback) = ("class Theme", "class Alt", "object Fallback");
    for order in [
        [theme, alt, fallback],
        [theme, fallback, alt],
        [alt, theme, fallback],
        [alt, fallback, theme],
        [fallback, theme, alt],
        [fallback, alt, theme],
    ] {
        let types: String = order
            .iter()
            .map(|decl| format!("{decl} {{\n    fun icon() = 1\n}}\n"))
            .collect();
        let code = format!(
            "{types}class Panel {{\n    fun defaultIcon() = Fallback.icon()\n    fun parameter(Fallback: Theme) = Fallback.icon()\n    fun local() {{\n        val Fallback: Alt = Alt()\n        Fallback.icon()\n    }}\n}}\n"
        );
        assert_eq!(
            icon_calls(&code),
            icons(&[
                (".defaultIcon()", Some("Fallback")),
                (".parameter()", Some("Theme")),
                (".local()", Some("Alt")),
            ]),
            "{order:?}"
        );
    }
}

#[test]
fn local_object_does_not_claim_an_untyped_shadow() {
    let code = "object Fallback {\n    fun icon() = 1\n}\nfun render(items: List<External>) = items.map { Fallback -> Fallback.icon() }\n";
    assert_eq!(icon_calls(code), icons(&[]));
}

#[test]
fn local_object_keeps_inherited_and_extension_calls() {
    for (declarations, owner) in [
        (
            "interface Theme {\n    fun icon() = 1\n}\nobject Fallback : Theme {}",
            Some("Theme"),
        ),
        (
            "object Fallback : Base()\nopen class Base : Theme()\nopen class Theme {\n    fun icon() = 1\n}",
            Some("Theme"),
        ),
        ("object Fallback {}\nfun Fallback.icon() = 1", None),
    ] {
        let code = format!("{declarations}\nfun render() = Fallback.icon()\n");
        assert_eq!(
            icon_calls(&code),
            icons(&[("render()", owner)]),
            "{declarations}"
        );
    }
}

#[test]
fn local_object_never_reaches_an_unrelated_type() {
    for code in [
        "object Fallback {}\nclass Theme\nfun Theme.icon() = 1\nfun render() = Fallback.icon()\n",
        "object Fallback {}\nclass Theme {\n    fun icon() = 1\n}\nfun render() = Fallback.icon()\n",
    ] {
        assert_eq!(icon_calls(code), icons(&[]), "{code}");
    }
}

#[test]
fn call_on_a_new_instance_cannot_bind_to_an_anonymous_sibling() {
    for (arg, same_file) in [("", false), ("", true), ("host", false), ("host", true)] {
        let parameter = if arg.is_empty() { "" } else { "host: Int" };
        let types = format!(
            "class Dialog {{\n    fun show({parameter}) = true\n}}\ninterface Action {{\n    fun show()\n}}\n"
        );
        let screen = format!(
            "class Screen {{\n    fun callback(): Action {{\n        return object : Action {{\n            override fun show() {{ ready() }}\n            private fun ready() {{}}\n        }}\n    }}\n    fun open(host: Int) = Dialog().show({arg})\n}}\n"
        );
        let joined = format!("{types}{screen}");
        let files: Vec<(&str, &str)> = if same_file {
            vec![("Screen.kt", &joined)]
        } else {
            vec![("Dialog.kt", &types), ("Screen.kt", &screen)]
        };
        let result = run(&files);
        let case = format!("arg={arg:?} same_file={same_file}");
        assert!(calls(&result, ".show()", ".ready()"), "{case}");
        assert!(calls(&result, ".open()", "Dialog"), "{case}");
        let anonymous: BTreeSet<String> = id_pairs(&result, "contains")
            .into_iter()
            .filter(|(s, _)| label_of(&result, s) == ".callback()")
            .map(|(_, t)| t)
            .collect();
        let members: BTreeSet<String> = id_pairs(&result, "method")
            .into_iter()
            .filter(|(s, _)| anonymous.contains(s))
            .map(|(_, t)| t)
            .collect();
        assert_eq!(
            members
                .iter()
                .map(|id| label_of(&result, id))
                .collect::<Vec<_>>()
                .into_iter()
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([".show()".to_string(), ".ready()".to_string()]),
            "{case}"
        );
        assert!(
            !id_pairs(&result, "calls")
                .iter()
                .any(|(s, t)| members.contains(t) && label_of(&result, s) == ".open()"),
            "{case}"
        );
    }
}
