// Adapted from Graphify 0.9.133 (523614df, #6257), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_pascal.py
//! Pascal's text fallback: one-line, forward and class-of declarations end
//! where they end, nested types do not close the outer class, types of the
//! implementation section are read, and strings hold no declarations.
use graphicle::extractors::pascal::{extract, extract_regex, strip_comments};
use serde_json::Value;
use std::path::Path;

type Extract = fn(&Path) -> Value;

fn extract_tree(path: &Path) -> Value {
    extract(path).unwrap()
}

/// Both extractors by name.
const BOTH: [(&str, Extract); 2] = [
    ("tree-sitter", extract_tree),
    ("regex-fallback", extract_regex),
];

fn parse(extract: Extract, name: &str, source: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, source).unwrap();
    extract(&path)
}

fn list<'a>(result: &'a Value, key: &str) -> &'a Vec<Value> {
    result[key].as_array().unwrap()
}

fn label(result: &Value, id: &Value) -> String {
    list(result, "nodes")
        .iter()
        .find(|n| n["id"] == *id)
        .and_then(|n| n["label"].as_str())
        .unwrap_or("")
        .to_string()
}

fn count(result: &Value, name: &str) -> usize {
    list(result, "nodes")
        .iter()
        .filter(|n| n["label"] == name)
        .count()
}

/// `(source label, target label, line)` of every `relation` edge.
fn related(result: &Value, relation: &str) -> Vec<(String, String, String)> {
    list(result, "edges")
        .iter()
        .filter(|e| e["relation"] == relation)
        .map(|e| {
            (
                label(result, &e["source"]),
                label(result, &e["target"]),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn methods(result: &Value, class: &str) -> Vec<String> {
    let mut out: Vec<String> = related(result, "method")
        .into_iter()
        .filter(|(source, _, _)| source == class)
        .map(|(_, target, _)| target)
        .collect();
    out.sort();
    out.dedup();
    out
}

#[test]
fn oneline_and_forward_class_do_not_swallow_the_next_class() {
    let source = "unit OneLine;\ninterface\nuses SysUtils;\ntype\n  TForward = class;\n  EWidgetError = class(Exception);\n  TWidget = class\n  public\n    procedure Paint;\n    function Size: Integer;\n  end;\n  TForward = class\n  public\n    procedure Go;\n  end;\nimplementation\nprocedure TWidget.Paint;\nbegin\nend;\nfunction TWidget.Size: Integer;\nbegin\n  Result := 0;\nend;\nprocedure TForward.Go;\nbegin\nend;\nend.\n";
    for (which, extract) in BOTH {
        let r = parse(extract, "oneline.pas", source);
        for name in [
            "TWidget",
            "EWidgetError",
            "TForward",
            "Paint()",
            "Size()",
            "Go()",
        ] {
            assert_eq!(count(&r, name), 1, "{which} {name}");
        }
        assert!(methods(&r, "EWidgetError").is_empty(), "{which}");
        assert_eq!(methods(&r, "TWidget"), ["Paint()", "Size()"], "{which}");
        assert_eq!(methods(&r, "TForward"), ["Go()"], "{which}");
    }
}

#[test]
fn class_of_and_implementation_section_classes() {
    for (which, extract) in BOTH {
        let r = parse(
            extract,
            "classof.pas",
            "unit ClassOf;\ninterface\ntype\n  TBase = class\n  public\n    function Kind: Integer; virtual; abstract;\n  end;\n  TBaseClass = class of TBase;\n  TDerived = class(TBase)\n  public\n    function Kind: Integer; override;\n  end;\nimplementation\nfunction TDerived.Kind: Integer;\nbegin\n  Result := 1;\nend;\nend.\n",
        );
        assert_eq!(count(&r, "TDerived"), 1, "{which}");
        assert!(
            related(&r, "inherits")
                .iter()
                .any(|(s, t, _)| s == "TDerived" && t == "TBase"),
            "{which}"
        );
        assert_eq!(methods(&r, "TDerived"), ["Kind()"], "{which}");
        let r = parse(
            extract,
            "implclass.pas",
            "unit ImplClass;\ninterface\nprocedure Run;\nimplementation\ntype\n  THelper = class\n  public\n    procedure Work;\n  end;\nprocedure THelper.Work;\nbegin\nend;\nprocedure Run;\nvar\n  H: THelper;\nbegin\n  H := THelper.Create;\n  H.Work;\n  H.Free;\nend;\nend.\n",
        );
        assert_eq!(count(&r, "THelper"), 1, "{which}");
        assert_eq!(count(&r, "Work()"), 1, "{which}");
        assert_eq!(methods(&r, "THelper"), ["Work()"], "{which}");
        assert!(
            !related(&r, "contains")
                .iter()
                .any(|(_, t, _)| t == "Work()"),
            "{which}"
        );
    }
}

#[test]
fn methods_after_nested_types() {
    for section in ["interface", "implementation"] {
        let (before, after) = if section == "implementation" {
            ("implementation\n", "")
        } else {
            ("", "implementation\n")
        };
        let r = parse(
            extract_regex,
            "nested.pas",
            &format!(
                "unit Nested;\ninterface\n{before}type TOuter = class\n  type\n    TInner = record\n      Data: record X: Integer; end;\n    end;\n    TForward = class;\n    TRef = class of TForward;\n    THelper = class\n      procedure Hidden;\n    end;\n  const EndText = 'end;';\n  public\n    procedure Foo;\n  end;\n{after}end.\n"
            ),
        );
        let found: Vec<_> = list(&r, "edges")
            .iter()
            .filter(|e| ["Foo()", "Hidden()"].contains(&label(&r, &e["target"]).as_str()))
            .map(|e| {
                (
                    label(&r, &e["source"]),
                    label(&r, &e["target"]),
                    e["relation"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [("TOuter".to_string(), "Foo()".to_string(), "method")],
            "{section}"
        );
    }
}

#[test]
fn variant_record_does_not_end_the_outer_class() {
    let r = parse(
        extract_regex,
        "variant.pas",
        "unit Variant;\ninterface\ntype\n  TOuter = class\n  type\n    TInner = record X: Integer; end;\n    TCase = packed record\n      case B: Boolean of\n        True: (X: Integer);\n        False: (R: record Y: Byte; end);\n    end;\n  procedure Foo;\n  end;\nimplementation\nend.\n",
    );
    assert_eq!(
        related(&r, "method")
            .into_iter()
            .map(|(s, t, _)| (s, t))
            .collect::<Vec<_>>(),
        [("TOuter".to_string(), "Foo()".to_string())]
    );
}

#[test]
fn escaped_keywords_do_not_nest_or_end_a_class() {
    let r = parse(
        extract_regex,
        "escaped.pas",
        "unit Escaped;\ninterface\ntype\n  TOuter = class\n    &end: Integer;\n    &record: Integer;\n    procedure Foo;\n  end;\nimplementation\nend.\n",
    );
    assert_eq!(methods(&r, "TOuter"), ["Foo()"]);
}

#[test]
fn declarations_in_strings_are_ignored() {
    for literal in [
        "'TFake = class'",
        "'it''s TFake = class'",
        "'{ TFake = class'",
        "'procedure TFake;'",
        "'end; TFake(1)'",
        "'''\n  TFake = class\n  it's\n  '''",
    ] {
        let source = format!(
            "unit Strings;\ninterface\nuses Helper in 'Helper.pas', SysUtils;\nimplementation\nprocedure Run;\nbegin\n  WriteLn({literal});\n  Later;\nend;\nprocedure Later;\nbegin\nend;\nend.\n"
        );
        let r = parse(extract_regex, "strings.pas", &source);
        let mut labels: Vec<&str> = list(&r, "nodes")
            .iter()
            .map(|n| n["label"].as_str().unwrap())
            .collect();
        labels.sort_unstable();
        assert_eq!(
            labels,
            ["Later()", "Run()", "Strings", "strings.pas"],
            "{literal}"
        );
        assert!(
            r["raw_calls"].as_array().is_none_or(Vec::is_empty),
            "{literal}"
        );
        assert_eq!(
            related(&r, "calls")
                .into_iter()
                .map(|(s, t, _)| (s, t))
                .collect::<Vec<_>>(),
            [("Run()".to_string(), "Later()".to_string())],
            "{literal}"
        );
        assert_eq!(related(&r, "imports").len(), 2, "{literal}");
        let later = related(&r, "contains")
            .into_iter()
            .find(|(_, t, _)| t == "Later()")
            .unwrap();
        let line = source[..source.find("procedure Later").unwrap()]
            .matches('\n')
            .count()
            + 1;
        assert_eq!(later.2, format!("L{line}"), "{literal}");
    }
}

#[test]
fn a_stray_apostrophe_keeps_the_following_class() {
    for prefix in [
        "// don't break\n",
        "{ don't break }\n",
        "(* don't break *)\n",
        "{$MESSAGE 'don''t'}\n",
        "procedure Q; asm cmp al, \"'\" end;\n",
    ] {
        let r = parse(
            extract_regex,
            "apostrophe.pas",
            &format!(
                "unit Apostrophe;\ninterface\nimplementation\n{prefix}type\n  TReal = class\n    procedure Foo;\n  end;\nconst S = 'x';\nend.\n"
            ),
        );
        assert_eq!(
            related(&r, "method"),
            [("TReal".to_string(), "Foo()".to_string(), "L7".to_string())],
            "{prefix}"
        );
    }
}

#[test]
fn blanking_keeps_every_character_in_its_place() {
    let source = "x := 'é''{'; { ü } // ß\n'''\n  a'b\n  ''' y";
    let blank = strip_comments(source);
    assert_eq!(blank.chars().count(), source.chars().count());
    assert_eq!(blank.matches('\n').count(), source.matches('\n').count());
    assert!(blank.starts_with("x := '    ';"), "{blank}");
    assert!(blank.ends_with("' y"), "{blank}");
}
