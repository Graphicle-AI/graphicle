// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_csharp_qualified_receiver_calls.py
//! C# calls through a namespace-qualified receiver (Graphify 0.9.121:
//! 45ef9832, bf60c091, #5473). The receiver is read as a type path: a head
//! that no local, parameter, field or property names is a type or alias in
//! scope, or else a namespace looked up from the caller's namespace
//! outwards. An unknown, ambiguous or shadowed head gives no edge.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type Calls = BTreeMap<(String, String), Value>;

fn run(files: &[(&str, &str)]) -> (Calls, Value) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<_>>();
    let r = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join(".cache")),
            ..Default::default()
        },
    )
    .unwrap();
    let calls = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                (
                    e["source"].as_str().unwrap().to_string(),
                    e["target"].as_str().unwrap().to_string(),
                ),
                e.clone(),
            )
        })
        .collect();
    (calls, r)
}

/// The one node with `label` declared in `namespace`.
fn node(r: &Value, label: &str, namespace: &str) -> String {
    let hits = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == label && n["metadata"]["namespace"] == namespace)
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(hits.len(), 1, "{label} {namespace} {hits:?}");
    hits[0].clone()
}

fn mixer(namespace: &str) -> String {
    format!(
        "namespace {namespace}\n{{\n    public class Mixer\n    {{\n        public static Mixer Instance {{ get; private set; }}\n        public bool Play() {{ return true; }}\n        public static void Reset() {{ }}\n        public class Bus {{ public static void Mute() {{ }} }}\n    }}\n}}\n"
    )
}

fn caller(body: &str, namespace: &str, head: &str, members: &str, base: &str) -> String {
    format!(
        "{head}namespace {namespace}\n{{\n    public class Caller{base}\n    {{\n        {members}\n        public void Run() {{ {body} }}\n    }}\n}}\n"
    )
}

fn simple(body: &str) -> String {
    caller(body, "Acme.Systems.Net", "", "", "")
}

const NET: &str = "Acme.Systems.Net";
const AUDIO_NS: &str = "Acme.Systems.Audio";
const LEGACY_NS: &str = "Acme.Legacy";

fn run_targets(calls: &Calls, r: &Value, namespace: &str) -> BTreeSet<String> {
    let run = node(r, ".Run()", namespace);
    calls
        .keys()
        .filter(|(s, _)| *s == run)
        .map(|(_, t)| t.clone())
        .collect()
}

fn key(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn qualified_static_member_receiver_resolves() {
    for body in [
        "var m = Audio.Mixer.Instance; m.Play();",
        "var m = Audio.Mixer.Instance; m?.Play();",
        "var m = Audio.Mixer.Instance; if (m != null && m.Play()) { }",
        "var m = Acme.Systems.Audio.Mixer.Instance; m.Play();",
        "var m = Acme.Systems.Audio.Mixer.Instance; m?.Play();",
        "var m = Acme.Systems.Audio.Mixer.Instance; if (m != null && m.Play()) { }",
        "Acme.Systems.Audio.Mixer.Instance.Play();",
        "Acme.Systems.Audio.Mixer.Instance?.Play();",
        "Audio.Mixer.Instance.Play();",
        "Audio.Mixer.Instance?.Play();",
    ] {
        let (calls, r) = run(&[
            ("Audio.cs", &mixer(AUDIO_NS)),
            ("Legacy.cs", &mixer(LEGACY_NS)),
            ("Caller.cs", &simple(body)),
        ]);
        let run = node(&r, ".Run()", NET);
        let play = node(&r, ".Play()", AUDIO_NS);
        let edge = calls
            .get(&key(&run, &play))
            .unwrap_or_else(|| panic!("{body}"));
        // Typed through the declared type of the static member, like #5376.
        assert_eq!(edge["confidence"], "INFERRED", "{body}");
        assert!(
            !calls.contains_key(&key(&run, &node(&r, ".Play()", LEGACY_NS))),
            "{body}"
        );
    }
}

#[test]
fn qualified_type_static_call_resolves() {
    for body in ["Acme.Systems.Audio.Mixer.Reset();", "Audio.Mixer.Reset();"] {
        let (calls, r) = run(&[
            ("Audio.cs", &mixer(AUDIO_NS)),
            ("Legacy.cs", &mixer(LEGACY_NS)),
            ("Caller.cs", &simple(body)),
        ]);
        let run = node(&r, ".Run()", NET);
        let reset = node(&r, ".Reset()", AUDIO_NS);
        let edge = calls
            .get(&key(&run, &reset))
            .unwrap_or_else(|| panic!("{body}"));
        // The type is named in source, like `Mixer.Reset()`.
        assert_eq!(edge["confidence"], "EXTRACTED", "{body}");
        assert!(!calls.contains_key(&key(&run, &node(&r, ".Reset()", LEGACY_NS))));
    }
}

#[test]
fn qualified_nested_type_static_call_resolves() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Legacy.cs", &mixer(LEGACY_NS)),
        ("Caller.cs", &simple("Acme.Systems.Audio.Mixer.Bus.Mute();")),
    ]);
    let audio_mute = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == ".Mute()")
        .map(|n| n["id"].as_str().unwrap().to_string())
        .filter(|id| id.contains("audio"))
        .collect::<BTreeSet<_>>();
    assert_eq!(audio_mute.len(), 1);
    assert_eq!(run_targets(&calls, &r, NET), audio_mute);
}

#[test]
fn alias_qualified_receiver_resolves() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Legacy.cs", &mixer(LEGACY_NS)),
        (
            "Caller.cs",
            &caller(
                "Snd.Mixer.Reset(); Snd.Mixer.Instance.Play();",
                NET,
                "using Snd = Acme.Systems.Audio;\n",
                "",
                "",
            ),
        ),
    ]);
    assert_eq!(
        run_targets(&calls, &r, NET),
        BTreeSet::from([
            node(&r, ".Reset()", AUDIO_NS),
            node(&r, ".Play()", AUDIO_NS)
        ])
    );
}

#[test]
fn same_short_name_binds_the_namespace_written() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Legacy.cs", &mixer(LEGACY_NS)),
        (
            "Caller.cs",
            &simple("Acme.Legacy.Mixer.Reset(); Legacy.Mixer.Instance.Play();"),
        ),
    ]);
    assert_eq!(
        run_targets(&calls, &r, NET),
        BTreeSet::from([
            node(&r, ".Reset()", LEGACY_NS),
            node(&r, ".Play()", LEGACY_NS)
        ])
    );
}

#[test]
fn same_short_name_in_one_file_binds_the_namespace_written() {
    let all = mixer(AUDIO_NS)
        + &mixer(LEGACY_NS)
        + &simple("Audio.Mixer.Reset(); Acme.Legacy.Mixer.Instance.Play();");
    let (calls, r) = run(&[("All.cs", &all)]);
    assert_eq!(
        run_targets(&calls, &r, NET),
        BTreeSet::from([
            node(&r, ".Reset()", AUDIO_NS),
            node(&r, ".Play()", LEGACY_NS)
        ])
    );
}

#[test]
fn file_scoped_namespace_caller_resolves() {
    let caller = "namespace Acme.Systems.Net;\npublic class Caller\n{\n    public void Run() { Audio.Mixer.Reset(); var m = Audio.Mixer.Instance; m?.Play(); }\n}\n";
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Legacy.cs", &mixer(LEGACY_NS)),
        ("Caller.cs", caller),
    ]);
    assert_eq!(
        run_targets(&calls, &r, NET),
        BTreeSet::from([
            node(&r, ".Reset()", AUDIO_NS),
            node(&r, ".Play()", AUDIO_NS)
        ])
    );
}

#[test]
fn innermost_enclosing_namespace_wins() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Global.cs", &mixer("Audio")),
        ("Caller.cs", &simple("Audio.Mixer.Reset();")),
    ]);
    assert_eq!(
        run_targets(&calls, &r, NET),
        BTreeSet::from([node(&r, ".Reset()", AUDIO_NS)])
    );
}

#[test]
fn inner_namespace_without_the_type_does_not_fall_back_outward() {
    let holder = "namespace Acme.Systems.Audio\n{\n    public class Other { }\n}\n";
    let (calls, r) = run(&[
        ("Holder.cs", holder),
        ("Global.cs", &mixer("Audio")),
        (
            "Caller.cs",
            &simple("Audio.Mixer.Reset(); Audio.Mixer.Instance.Play();"),
        ),
    ]);
    assert!(run_targets(&calls, &r, NET).is_empty());
}

#[test]
fn unknown_namespace_type_or_member_gives_no_edge() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Legacy.cs", &mixer(LEGACY_NS)),
        (
            "Caller.cs",
            &simple(
                "Acme.Missing.Mixer.Reset(); Missing.Mixer.Instance.Play(); Acme.Systems.Audio.Missing.Reset(); Acme.Systems.Audio.Mixer.Missing.Play(); var m = Acme.Systems.Audio.Mixer.Missing; m.Play();",
            ),
        ),
    ]);
    assert!(run_targets(&calls, &r, NET).is_empty());
}

#[test]
fn partial_name_is_not_matched_as_a_suffix() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        (
            "Caller.cs",
            &caller(
                "Audio.Mixer.Reset(); var m = Audio.Mixer.Instance; m.Play();",
                "Other.Place",
                "",
                "",
                "",
            ),
        ),
    ]);
    assert!(run_targets(&calls, &r, "Other.Place").is_empty());
}

#[test]
fn head_that_is_both_a_type_and_a_namespace_gives_no_edge() {
    let clash = "namespace Acme.Systems.Net\n{\n    public class Audio { public class Mixer { public static void Reset() { } } }\n}\n";
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Clash.cs", clash),
        (
            "Caller.cs",
            &simple("Audio.Mixer.Reset(); Audio.Mixer.Instance.Play();"),
        ),
    ]);
    assert!(run_targets(&calls, &r, NET).is_empty());
}

#[test]
fn path_that_is_both_a_nested_type_and_a_static_member_gives_no_edge() {
    let audio = "namespace Acme.Systems.Audio\n{\n    public class MixerBase { public class Instance { public static bool Play() { return true; } } }\n    public class Mixer : MixerBase\n    {\n        public static new Mixer Instance { get; private set; }\n        public bool Play() { return true; }\n    }\n}\n";
    let (calls, r) = run(&[
        ("Audio.cs", audio),
        (
            "Caller.cs",
            &simple("Acme.Systems.Audio.Mixer.Instance.Play();"),
        ),
    ]);
    assert!(run_targets(&calls, &r, NET).is_empty());
}

#[test]
fn nested_type_named_like_the_head_gives_no_edge() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        (
            "Caller.cs",
            &caller(
                "Audio.Mixer.Reset(); Audio.Mixer.Instance.Play();",
                NET,
                "",
                "public class Audio { public class Mixer { } }",
                "",
            ),
        ),
    ]);
    let targets = run_targets(&calls, &r, NET);
    assert!(!targets.contains(&node(&r, ".Reset()", AUDIO_NS)));
    assert!(!targets.contains(&node(&r, ".Play()", AUDIO_NS)));
}

#[test]
fn callers_own_nested_type_named_like_the_head_gives_no_edge() {
    let (calls, r) = run(&[
        ("Outer.cs", &mixer("Acme")),
        (
            "Caller.cs",
            &caller(
                "Mixer.Bus.Mute();",
                "Acme.Net",
                "",
                "class Mixer { public class Bus { public static void Mute() { } } }",
                "",
            ),
        ),
    ]);
    assert!(!run_targets(&calls, &r, "Acme.Net").contains(&node(&r, ".Mute()", "Acme")));
}

#[test]
fn inherited_nested_type_named_like_the_head_gives_no_edge() {
    let base = "namespace Acme.Net\n{\n    public class Host\n    {\n        protected class Mixer { public class Bus { public static void Mute() { } } }\n    }\n}\n";
    let (calls, r) = run(&[
        ("Outer.cs", &mixer("Acme")),
        ("Base.cs", base),
        (
            "Caller.cs",
            &caller("Mixer.Bus.Mute();", "Acme.Net", "", "", " : Host"),
        ),
    ]);
    assert!(!run_targets(&calls, &r, "Acme.Net").contains(&node(&r, ".Mute()", "Acme")));
}

#[test]
fn value_named_like_the_head_shadows_the_namespace() {
    let widget = "namespace Acme.Systems.Net\n{\n    public class Widget { }\n}\n";
    for (members, body) in [
        ("private Widget Audio;", "Audio.Mixer.Instance.Play();"),
        (
            "public Widget Audio { get; set; }",
            "Audio.Mixer.Instance.Play();",
        ),
        (
            "private Widget Audio;",
            "var m = Audio.Mixer.Instance; m.Play();",
        ),
        ("private Widget Audio;", "Audio.Mixer.Reset();"),
        (
            "private Widget Acme;",
            "Acme.Systems.Audio.Mixer.Instance.Play();",
        ),
        ("private Widget Acme;", "Acme.Systems.Audio.Mixer.Reset();"),
        ("", "var Audio = Make(); Audio.Mixer.Instance.Play();"),
        (
            "",
            "var Acme = Make(); var m = Acme.Systems.Audio.Mixer.Instance; m.Play();",
        ),
    ] {
        let members = format!("{members} object Make() {{ return null; }}");
        let (calls, r) = run(&[
            ("Audio.cs", &mixer(AUDIO_NS)),
            ("Widget.cs", widget),
            ("Caller.cs", &caller(body, NET, "", &members, "")),
        ]);
        let targets = run_targets(&calls, &r, NET);
        assert!(!targets.contains(&node(&r, ".Play()", AUDIO_NS)), "{body}");
        assert!(!targets.contains(&node(&r, ".Reset()", AUDIO_NS)), "{body}");
    }
}

#[test]
fn parameter_named_like_the_head_shadows_the_namespace() {
    let caller = "namespace Acme.Systems.Net\n{\n    public class Caller\n    {\n        public void Run(object Audio) { Audio.Mixer.Instance.Play(); Audio.Mixer.Reset(); }\n    }\n}\n";
    let (calls, r) = run(&[("Audio.cs", &mixer(AUDIO_NS)), ("Caller.cs", caller)]);
    assert!(run_targets(&calls, &r, NET).is_empty());
}

#[test]
fn inherited_field_named_like_the_head_shadows_the_namespace() {
    let base = "namespace Acme.Systems.Net\n{\n    public class Widget { }\n    public class CallerBase { protected Widget Audio; }\n}\n";
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Base.cs", base),
        (
            "Caller.cs",
            &caller(
                "Audio.Mixer.Instance.Play(); Audio.Mixer.Reset();",
                NET,
                "",
                "",
                " : CallerBase",
            ),
        ),
    ]);
    assert!(run_targets(&calls, &r, NET).is_empty());
}

#[test]
fn static_using_member_named_like_the_head_shadows_the_namespace() {
    let settings = "namespace Acme.Config\n{\n    public class Widget { }\n    public static class Settings { public static Widget Audio; }\n}\n";
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Settings.cs", settings),
        (
            "Caller.cs",
            &caller(
                "Audio.Mixer.Instance.Play(); Audio.Mixer.Reset();",
                NET,
                "using static Acme.Config.Settings;\n",
                "",
                "",
            ),
        ),
    ]);
    assert!(run_targets(&calls, &r, NET).is_empty());
}

#[test]
fn short_name_under_using_still_resolves() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Legacy.cs", &mixer(LEGACY_NS)),
        (
            "Caller.cs",
            &caller(
                "Mixer.Instance.Play(); Mixer.Reset();",
                NET,
                "using Acme.Systems.Audio;\n",
                "",
                "",
            ),
        ),
    ]);
    let run = node(&r, ".Run()", NET);
    let play = node(&r, ".Play()", AUDIO_NS);
    let reset = node(&r, ".Reset()", AUDIO_NS);
    assert_eq!(
        run_targets(&calls, &r, NET),
        BTreeSet::from([play.clone(), reset.clone()])
    );
    assert_eq!(calls[&key(&run, &play)]["confidence"], "INFERRED");
    assert_eq!(calls[&key(&run, &reset)]["confidence"], "EXTRACTED");
}

#[test]
fn short_name_nested_type_static_call_resolves() {
    let (calls, r) = run(&[
        ("Audio.cs", &mixer(AUDIO_NS)),
        ("Legacy.cs", &mixer(LEGACY_NS)),
        (
            "Caller.cs",
            &caller(
                "Mixer.Bus.Mute();",
                NET,
                "using Acme.Systems.Audio;\n",
                "",
                "",
            ),
        ),
    ]);
    let run = node(&r, ".Run()", NET);
    let mute = node(&r, ".Mute()", AUDIO_NS);
    assert_eq!(run_targets(&calls, &r, NET), BTreeSet::from([mute.clone()]));
    assert_eq!(calls[&key(&run, &mute)]["confidence"], "EXTRACTED");
}

#[test]
fn qualified_receiver_edges_are_deterministic() {
    let audio = mixer(AUDIO_NS);
    let legacy = mixer(LEGACY_NS);
    let call = simple(
        "Audio.Mixer.Instance.Play(); Acme.Legacy.Mixer.Reset(); var m = Acme.Systems.Audio.Mixer.Instance; m?.Play();",
    );
    let files = [
        ("Audio.cs", audio.as_str()),
        ("Legacy.cs", legacy.as_str()),
        ("Caller.cs", call.as_str()),
    ];
    let mut reversed = files;
    reversed.reverse();
    let shape = |calls: &Calls| {
        calls
            .iter()
            .map(|((s, t), e)| {
                (
                    s.clone(),
                    t.clone(),
                    e["confidence"].to_string(),
                    e["source_location"].to_string(),
                )
            })
            .collect::<Vec<_>>()
    };
    let (first, _) = run(&files);
    let (second, _) = run(&reversed);
    assert_eq!(shape(&first), shape(&second));
    assert!(!first.is_empty());
}
