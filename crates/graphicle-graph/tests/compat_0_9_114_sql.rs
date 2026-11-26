// Adapted from Graphify 0.9.110 and 0.9.114, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_sql_tsql_procedures.py, tests/test_sql_oracle_packages.py,
// tests/test_sql_plpgsql_body_reads.py, tests/test_multilang.py
//! SQL changes ported from Graphify 0.9.110 and 0.9.114: writes of a
//! structurally parsed T-SQL procedure and session tables (#5146), Oracle
//! package members (#5168), partly parsed PL/pgSQL bodies (#5349) and one
//! routine node for a misread T-SQL header (#5236).
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn extract(name: &str, text: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    graphicle::extractors::sql::extract_sql(&path, None).unwrap()
}

fn plain(label: &str) -> String {
    label
        .replace(['[', ']', '"'], "")
        .trim_end_matches("()")
        .to_lowercase()
}

/// `(source, relation, target)` of the non-`contains` edges, names compared
/// without delimiters, parens or case.
fn triples(r: &Value) -> BTreeSet<(String, String, String)> {
    let label = |id: &Value| {
        r["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == *id)
            .and_then(|n| n["label"].as_str())
            .map(plain)
            .unwrap_or_else(|| id.as_str().unwrap_or("").to_string())
    };
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] != "contains")
        .map(|e| {
            (
                label(&e["source"]),
                e["relation"].as_str().unwrap().to_string(),
                label(&e["target"]),
            )
        })
        .collect()
}

fn t(s: &str, r: &str, d: &str) -> (String, String, String) {
    (s.into(), r.into(), d.into())
}

#[test]
fn tsql_procedure_writes() {
    let calls = triples(&extract(
        "d.sql",
        "CREATE PROCEDURE dbo.D AS\nBEGIN\n    DELETE FROM dbo.Payments WHERE Amount = 0\nEND\nGO\n",
    ));
    assert!(
        calls.contains(&t("dbo.d", "writes_to", "dbo.payments")),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&t("dbo.d", "reads_from", "dbo.payments")),
        "{calls:?}"
    );

    let calls = triples(&extract(
        "d3.sql",
        "CREATE PROCEDURE dbo.D AS\nBEGIN\n DELETE FROM dbo.Payments WHERE Amount = 0\nEND\n",
    ));
    assert!(
        calls.contains(&t("dbo.d", "writes_to", "dbo.payments")),
        "{calls:?}"
    );

    let calls = triples(&extract(
        "w.sql",
        "CREATE PROCEDURE dbo.W AS\nBEGIN\n INSERT INTO dbo.Log (Id) VALUES (1)\n UPDATE dbo.Orders SET Paid = 1 WHERE Id = 2\n SELECT Id INTO dbo.Archive FROM dbo.Orders\nEND\nGO\n",
    ));
    for target in ["dbo.log", "dbo.orders", "dbo.archive"] {
        assert!(
            calls.contains(&t("dbo.w", "writes_to", target)),
            "{calls:?}"
        );
    }
    assert!(
        calls.contains(&t("dbo.w", "reads_from", "dbo.orders")),
        "{calls:?}"
    );

    let calls = triples(&extract(
        "a.sql",
        "CREATE PROCEDURE dbo.U AS\nBEGIN\n    UPDATE o SET Paid = 1 FROM [dbo].[Orders] o JOIN dbo.Payments p ON p.OrderId = o.Id\nEND\nGO\n",
    ));
    assert!(
        calls.contains(&t("dbo.u", "writes_to", "dbo.orders")),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|(_, _, d)| d == "o" || d == "p"),
        "{calls:?}"
    );
}

#[test]
fn tsql_temp_tables_and_table_variables_are_skipped() {
    let calls = triples(&extract(
        "t.sql",
        "CREATE PROCEDURE dbo.T AS\nBEGIN\n    DECLARE @ids TABLE (Id INT)\n    SELECT Id INTO #work FROM dbo.Orders\n    INSERT INTO @ids (Id) SELECT Id FROM #work\n    INSERT INTO ##shared (Id) SELECT Id FROM @ids\nEND\nGO\n",
    ));
    assert!(
        calls.contains(&t("dbo.t", "reads_from", "dbo.orders")),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|(_, _, d)| d.starts_with('#')
            || d.starts_with('@')
            || ["work", "shared", "ids"].contains(&d.as_str())),
        "{calls:?}"
    );
}

const BODY: &str = "CREATE OR REPLACE PACKAGE BODY pkg_demo IS\n  PROCEDURE p IS\n  BEGIN\n    INSERT INTO hr.emp_copy SELECT * FROM hr.emp;\n  END p;\n  FUNCTION f(x NUMBER) RETURN NUMBER IS\n  BEGIN\n    RETURN x + 1;\n  END f;\nEND pkg_demo;\n/\n";
const SPEC: &str = "CREATE OR REPLACE PACKAGE pkg_demo IS\n  PROCEDURE p;\n  FUNCTION f(x NUMBER) RETURN NUMBER;\nEND pkg_demo;\n/\n";

/// Line by label, and every `(source, relation, target)` by label, sorted.
type Triples = Vec<(String, String, String)>;

fn package(src: &str) -> (BTreeMap<String, String>, Triples) {
    let r = extract("pkg.sql", src);
    let nodes = r["nodes"].as_array().unwrap();
    let label = |id: &Value| {
        nodes
            .iter()
            .find(|n| n["id"] == *id)
            .map(|n| n["label"].as_str().unwrap().to_string())
            .unwrap()
    };
    let line = nodes
        .iter()
        .map(|n| {
            (
                n["label"].as_str().unwrap().to_string(),
                n["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let mut edges = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                label(&e["source"]),
                e["relation"].as_str().unwrap().to_string(),
                label(&e["target"]),
            )
        })
        .collect::<Vec<_>>();
    edges.sort();
    (line, edges)
}

#[test]
fn oracle_package_body_members_and_their_tables() {
    let (line, edges) = package(BODY);
    assert_eq!(line["pkg_demo"], "L1");
    assert_eq!(line["pkg_demo.p()"], "L2");
    assert_eq!(line["pkg_demo.f()"], "L6");
    assert_eq!(
        edges,
        vec![
            t("pkg.sql", "contains", "pkg_demo"),
            t("pkg_demo", "contains", "pkg_demo.f()"),
            t("pkg_demo", "contains", "pkg_demo.p()"),
            t("pkg_demo.p()", "reads_from", "hr.emp"),
            t("pkg_demo.p()", "writes_to", "hr.emp_copy"),
        ]
    );
}

#[test]
fn oracle_package_spec_and_body() {
    let (line, edges) = package(SPEC);
    assert_eq!(
        edges,
        vec![
            t("pkg.sql", "contains", "pkg_demo"),
            t("pkg_demo", "contains", "pkg_demo.f()"),
            t("pkg_demo", "contains", "pkg_demo.p()"),
        ]
    );
    assert_eq!(line["pkg_demo.p()"], "L2");
    let (line, edges) = package(&format!("{SPEC}{BODY}"));
    assert_eq!(line["pkg_demo.p()"], "L7");
    assert_eq!(line["pkg_demo.f()"], "L11");
    assert_eq!(
        edges
            .iter()
            .filter(|e| **e == t("pkg_demo", "contains", "pkg_demo.p()"))
            .count(),
        1
    );
    assert!(edges.contains(&t("pkg_demo.p()", "writes_to", "hr.emp_copy")));
}

const TABLES: &str = "CREATE TABLE users(id int);\nCREATE TABLE orders(id int, uid int);\nCREATE TABLE logs(id int);\n";

fn plpgsql(body: &str, returns: &str) -> BTreeMap<(String, String, String), usize> {
    let r = extract(
        "pg.sql",
        &format!(
            "{TABLES}CREATE FUNCTION f(uid int) RETURNS {returns} AS $$\n{body}\n$$ LANGUAGE plpgsql;\n"
        ),
    );
    let nodes = r["nodes"].as_array().unwrap();
    let routines = nodes
        .iter()
        .filter(|n| n["label"].as_str().unwrap().ends_with("()"))
        .map(|n| n["label"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(routines, ["f()"]);
    let label = |id: &Value| {
        nodes
            .iter()
            .find(|n| n["id"] == *id)
            .map(|n| n["label"].as_str().unwrap().to_string())
            .unwrap_or_else(|| id.as_str().unwrap().to_string())
    };
    let mut out = BTreeMap::new();
    for e in r["edges"].as_array().unwrap() {
        if matches!(e["relation"].as_str(), Some("reads_from" | "writes_to")) {
            *out.entry((
                label(&e["source"]),
                e["relation"].as_str().unwrap().to_string(),
                label(&e["target"]),
            ))
            .or_insert(0) += 1;
        }
    }
    out
}

#[test]
fn partly_parsed_plpgsql_body_keeps_reads_and_writes_once() {
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);
    let cases: [Case<'_>; 10] = [
        (
            "BEGIN\n  RETURN QUERY SELECT * FROM users WHERE id = uid;\nEND;",
            "SETOF users",
            &[("reads_from", "users")],
        ),
        (
            "BEGIN\n  RETURN QUERY SELECT u.* FROM users u JOIN orders o ON o.uid = u.id;\nEND;",
            "SETOF users",
            &[("reads_from", "users"), ("reads_from", "orders")],
        ),
        (
            "DECLARE n int;\nBEGIN\n  n := 1;\n  RETURN QUERY SELECT * FROM users;\nEND;",
            "SETOF users",
            &[("reads_from", "users")],
        ),
        (
            "BEGIN\n  INSERT INTO logs VALUES (uid);\n  RETURN QUERY SELECT * FROM users;\nEND;",
            "SETOF users",
            &[("reads_from", "users"), ("writes_to", "logs")],
        ),
        (
            "DECLARE r record;\nBEGIN\n  FOR r IN SELECT * FROM users LOOP\n    INSERT INTO logs VALUES (r.id);\n  END LOOP;\nEND;",
            "SETOF users",
            &[("reads_from", "users"), ("writes_to", "logs")],
        ),
        (
            "BEGIN\n  RETURN QUERY EXECUTE 'SELECT * FROM users';\nEND;",
            "SETOF users",
            &[],
        ),
        (
            "BEGIN\n  SELECT id FROM users;\nEND;",
            "int",
            &[("reads_from", "users")],
        ),
        (
            "BEGIN\n  PERFORM id FROM users;\nEND;",
            "void",
            &[("reads_from", "users")],
        ),
        (
            "BEGIN\n  IF uid > 0 THEN\n    INSERT INTO logs VALUES (uid);\n  END IF;\nEND;",
            "void",
            &[("writes_to", "logs")],
        ),
        ("BEGIN\n  RETURN 1;\nEND;", "int", &[]),
    ];
    for (body, returns, expected) in cases {
        let got = plpgsql(body, returns);
        let want = expected
            .iter()
            .map(|(r, d)| t("f()", r, d))
            .collect::<BTreeSet<_>>();
        assert_eq!(got.keys().cloned().collect::<BTreeSet<_>>(), want, "{body}");
        assert!(got.values().all(|n| *n == 1), "{body}: {got:?}");
    }
}

#[test]
fn recovery_keeps_a_real_routine_sharing_the_misread_line() {
    let r = extract(
        "s.sql",
        "CREATE FUNCTION b() RETURNS trigger AS $$ BEGIN RETURN NEW; END; $$ LANGUAGE plpgsql; CREATE PROCEDURE p @x INT AS SELECT 1;\nCREATE TABLE t (id INT);\nCREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION b();\n",
    );
    let nodes = r["nodes"].as_array().unwrap();
    let mut labels = nodes
        .iter()
        .map(|n| n["label"].as_str().unwrap())
        .filter(|l| l.ends_with("()"))
        .collect::<Vec<_>>();
    labels.sort();
    assert_eq!(labels, ["b()", "p()"]);
}

#[test]
fn partially_parsed_tsql_header_is_one_routine() {
    let body =
        "\nAS\nBEGIN\n    INSERT INTO dbo.Debtors (Id) SELECT Id FROM staging.Debtors;\nEND;\n";
    for (header, expected) in [
        ("CREATE PROCEDURE p @x INT", "p()"),
        ("CREATE PROCEDURE s.p @x INT", "s.p()"),
        ("CREATE PROCEDURE [s].[p] @x INT", "s.p()"),
    ] {
        let r = extract("h.sql", &format!("{header}{body}"));
        let routines = r["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["label"].as_str().unwrap())
            .filter(|l| l.ends_with("()"))
            .collect::<Vec<_>>();
        assert_eq!(routines, [expected], "{header}");
    }
}
