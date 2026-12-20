// Adapted from Graphify 0.9.130 (b92cc20c, #6046), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_multilang.py
//! A top-level CREATE FUNCTION right after a DO block is located at its own
//! line, not at the DO block the grammar merged it with.
use graphicle::extractors::sql::extract_sql;
use std::collections::BTreeMap;

#[test]
fn sql_routine_after_a_do_block_keeps_its_own_line() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("fn.sql");
    std::fs::write(
        &p,
        "do $do$\nbegin\n  execute $sql$\n    create table api.t (\n      id int\n    )\n  $sql$;\n  execute 'grant select on table api.t to x';\n  execute $sql$\n    create or replace function api.f(who uuid) returns boolean\n    language plpgsql as $f$ begin return true; end $f$\n  $sql$;\nend\n$do$;\n\ncreate or replace function api.g() returns int language sql as $$ select 1 $$;\n",
    )
    .unwrap();
    let r = extract_sql(&p, None).unwrap();
    let by_label: BTreeMap<&str, &str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["label"].as_str().unwrap_or(""),
                n["source_location"].as_str().unwrap_or(""),
            )
        })
        .collect();
    // api.t is on line 4, in the DO block's first embedded statement.
    assert_eq!(by_label.get("api.t"), Some(&"L4"), "{by_label:?}");
    // api.f is on line 10, in its second embedded statement.
    assert_eq!(by_label.get("api.f()"), Some(&"L10"), "{by_label:?}");
    // api.g is the top-level statement on line 16.
    assert_eq!(by_label.get("api.g()"), Some(&"L16"), "{by_label:?}");
}
