// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cobol_extractor.py
//! COBOL procedure copybooks, PERFORMs between a program and its copybooks,
//! and the paragraphs inside a `PERFORM A THRU Z` range (Graphify 0.9.121:
//! c627ed77, 147a71cf, 8dce83f2, aaa8c2eb, 65222fd3, 00ce3591, ea7b1142).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn run(paths: &[PathBuf], root: &Path) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn write(path: &Path, text: &str) -> PathBuf {
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn kinds(result: &Value) -> BTreeMap<String, String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["label"].as_str().unwrap().to_string(),
                n["metadata"]["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn expect(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn labels_by_id(result: &Value) -> BTreeMap<String, String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap().to_string(),
                n["label"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn edge_labels(result: &Value, relation: &str) -> BTreeSet<(String, String)> {
    let labels = labels_by_id(result);
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == relation)
        .filter_map(|e| {
            Some((
                labels.get(e["source"].as_str()?)?.clone(),
                labels.get(e["target"].as_str()?)?.clone(),
            ))
        })
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn program(name: &str, body: &[&str]) -> String {
    [
        "IDENTIFICATION DIVISION.",
        &format!("PROGRAM-ID. {name}."),
        "PROCEDURE DIVISION.",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain(body.iter().map(|s| s.to_string()))
    .map(|line| format!("       {line}\n"))
    .collect()
}

fn copybook(body: &[&str]) -> String {
    body.iter().map(|line| format!("       {line}\n")).collect()
}

/// `(caller, target)` of every cross-file PERFORM edge, each end as
/// `file:LABEL`.
fn copybook_performs(result: &Value) -> BTreeSet<(String, String)> {
    let names = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["source_file"].as_str().is_some_and(|s| !s.is_empty()))
        .map(|n| {
            let file = Path::new(n["source_file"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string();
            (
                n["id"].as_str().unwrap().to_string(),
                format!("{file}:{}", n["label"].as_str().unwrap()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && e["context"] == "copybook_perform")
        .map(|e| {
            (
                names[e["source"].as_str().unwrap()].clone(),
                names[e["target"].as_str().unwrap()].clone(),
            )
        })
        .collect()
}

#[test]
fn procedure_copybook_without_division_header_has_paragraphs() {
    let (_d, root) = tmp();
    let cpy = write(
        &root.join("ERRORS.cpy"),
        "      * error handling, copied into the procedure division\n       ERR-CHECK.\n           IF WS-STATUS NOT = '00'\n               PERFORM ERR-REPORT\n           END-IF.\n       ERR-REPORT.\n           EXEC CICS\n               PERFORM NOT-A-PARA\n           END-EXEC.\n           DISPLAY 'status ' WS-STATUS.\n",
    );
    let result = run(&[cpy], &root);
    assert_eq!(
        kinds(&result),
        expect(&[
            ("ERRORS.cpy", "file"),
            ("ERR-CHECK", "paragraph"),
            ("ERR-REPORT", "paragraph")
        ])
    );
    assert_eq!(
        edge_labels(&result, "calls"),
        pairs(&[("ERR-CHECK", "ERR-REPORT")])
    );
    assert_eq!(
        edge_labels(&result, "contains"),
        pairs(&[("ERRORS.cpy", "ERR-CHECK"), ("ERRORS.cpy", "ERR-REPORT")])
    );
}

const DATA_HEAD: &str = "       01  WS-RECORD.\n           05  WS-FILL             PIC X(10) VALUE\n               SPACES.\n";

#[test]
fn data_copybook_is_still_read_as_data() {
    let (_d, root) = tmp();
    let cpy = write(
        &root.join("RECORD.cpy"),
        &format!("{DATA_HEAD}           05  WS-STATUS           PIC XX.\n"),
    );
    assert_eq!(
        kinds(&run(&[cpy], &root)),
        expect(&[
            ("RECORD.cpy", "file"),
            ("WS-RECORD", "data_item"),
            ("WS-FILL", "data_item"),
            ("WS-STATUS", "data_item")
        ])
    );
}

#[test]
fn perform_resolves_between_a_program_and_its_copybook() {
    let (_d, root) = tmp();
    let prog = write(
        &root.join("billing.cbl"),
        &program(
            "BILLING",
            &[
                "MAIN-PARA.",
                "    PERFORM ERR-CHECK.",
                "    STOP RUN.",
                "CLEANUP.",
                "    DISPLAY 'cleanup'.",
                "COPY ERRORS.",
            ],
        ),
    );
    let cpy = write(
        &root.join("ERRORS.cpy"),
        &copybook(&["ERR-CHECK.", "    PERFORM CLEANUP."]),
    );
    let result = run(&[prog.clone(), cpy.clone()], &root);
    assert_eq!(
        copybook_performs(&result),
        pairs(&[
            ("billing.cbl:MAIN-PARA", "ERRORS.cpy:ERR-CHECK"),
            ("ERRORS.cpy:ERR-CHECK", "billing.cbl:CLEANUP"),
        ])
    );
    // The second run reads both files from the AST cache; the unresolved
    // PERFORMs must come back with them.
    let cached = run(&[prog, cpy], &root);
    assert_eq!(copybook_performs(&cached), copybook_performs(&result));
}

#[test]
fn perform_is_not_matched_by_name_across_programs() {
    let (_d, root) = tmp();
    let copier = write(
        &root.join("copier.cbl"),
        &program(
            "COPIER",
            &["MAIN-PARA.", "    PERFORM ERR-CHECK.", "COPY ERRORS."],
        ),
    );
    let stranger = write(
        &root.join("stranger.cbl"),
        &program(
            "STRANGER",
            &[
                "MAIN-PARA.",
                "    PERFORM ERR-CHECK.",
                "    PERFORM ONLY-HERE.",
            ],
        ),
    );
    let other = write(
        &root.join("other.cbl"),
        &program(
            "OTHER",
            &["ONLY-HERE.", "    DISPLAY 'in another program'."],
        ),
    );
    let cpy = write(
        &root.join("ERRORS.cpy"),
        &copybook(&["ERR-CHECK.", "    DISPLAY 'error'."]),
    );
    let result = run(&[copier, stranger, other, cpy], &root);
    assert_eq!(
        copybook_performs(&result),
        pairs(&[("copier.cbl:MAIN-PARA", "ERRORS.cpy:ERR-CHECK")])
    );
    assert!(!result["edges"].as_array().unwrap().iter().any(|e| {
        e["relation"] == "calls"
            && e["source_file"]
                .as_str()
                .is_some_and(|s| s.ends_with("stranger.cbl"))
    }));
}

#[test]
fn shared_copybook_performs_into_each_program_that_copies_it() {
    let (_d, root) = tmp();
    let mut paths = vec![];
    for name in ["ALPHA", "BETA"] {
        paths.push(write(
            &root.join(format!("{}.cbl", name.to_lowercase())),
            &program(
                name,
                &[
                    "MAIN-PARA.",
                    "    PERFORM SHARED-STEP.",
                    "CLEANUP.",
                    "    EXIT.",
                    "COPY SHARED.",
                ],
            ),
        ));
    }
    paths.push(write(
        &root.join("SHARED.cpy"),
        &copybook(&["SHARED-STEP.", "    PERFORM CLEANUP."]),
    ));
    assert_eq!(
        copybook_performs(&run(&paths, &root)),
        pairs(&[
            ("alpha.cbl:MAIN-PARA", "SHARED.cpy:SHARED-STEP"),
            ("beta.cbl:MAIN-PARA", "SHARED.cpy:SHARED-STEP"),
            ("SHARED.cpy:SHARED-STEP", "alpha.cbl:CLEANUP"),
            ("SHARED.cpy:SHARED-STEP", "beta.cbl:CLEANUP"),
        ])
    );
}

#[test]
fn perform_reaches_a_copybook_copied_by_a_copybook() {
    let (_d, root) = tmp();
    let paths = vec![
        write(
            &root.join("nested.cbl"),
            &program(
                "NESTED",
                &["MAIN-PARA.", "    PERFORM INNER-STEP.", "COPY OUTER."],
            ),
        ),
        write(
            &root.join("OUTER.cpy"),
            &copybook(&["OUTER-STEP.", "    PERFORM INNER-STEP.", "COPY INNER."]),
        ),
        write(
            &root.join("INNER.cpy"),
            &copybook(&["INNER-STEP.", "    DISPLAY 'inner'."]),
        ),
    ];
    assert_eq!(
        copybook_performs(&run(&paths, &root)),
        pairs(&[
            ("nested.cbl:MAIN-PARA", "INNER.cpy:INNER-STEP"),
            ("OUTER.cpy:OUTER-STEP", "INNER.cpy:INNER-STEP"),
        ])
    );
}

#[test]
fn perform_of_a_name_two_copybooks_define_is_left_unlinked() {
    let (_d, root) = tmp();
    let mut paths = vec![write(
        &root.join("twice.cbl"),
        &program(
            "TWICE",
            &[
                "MAIN-PARA.",
                "    PERFORM SAME-NAME.",
                "    PERFORM ONLY-FIRST.",
                "COPY FIRST.",
                "COPY SECOND.",
            ],
        ),
    )];
    for name in ["FIRST", "SECOND"] {
        paths.push(write(
            &root.join(format!("{name}.cpy")),
            &copybook(&[
                "SAME-NAME.",
                &format!("    DISPLAY '{name}'."),
                &format!("ONLY-{name}."),
                &format!("    DISPLAY 'only {name}'."),
            ]),
        ));
    }
    // The name only one copybook defines is linked, so the resolver ran.
    assert_eq!(
        copybook_performs(&run(&paths, &root)),
        pairs(&[("twice.cbl:MAIN-PARA", "FIRST.cpy:ONLY-FIRST")])
    );
}

#[test]
fn perform_resolves_for_upper_case_file_extensions() {
    let (_d, root) = tmp();
    let prog = write(
        &root.join("BILLING.CBL"),
        &program(
            "BILLING",
            &[
                "MAIN-PARA.",
                "    PERFORM ERR-CHECK.",
                "    STOP RUN.",
                "COPY 'ERRORS.CPY'.",
            ],
        ),
    );
    let cpy = write(
        &root.join("ERRORS.CPY"),
        &copybook(&["ERR-CHECK.", "    DISPLAY 'check'."]),
    );
    assert_eq!(
        copybook_performs(&run(&[prog, cpy], &root)),
        pairs(&[("BILLING.CBL:MAIN-PARA", "ERRORS.CPY:ERR-CHECK")])
    );
}

fn targets_of(calls: &BTreeSet<(String, String)>, caller: &str) -> BTreeSet<String> {
    calls
        .iter()
        .filter(|(c, _)| c == caller)
        .map(|(_, t)| t.clone())
        .collect()
}

fn names(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn perform_thru_links_the_paragraphs_inside_the_range() {
    let (_d, root) = tmp();
    let source = write(
        &root.join("middle.cbl"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. MIDDLE.\n       PROCEDURE DIVISION.\n       MAIN-PARA.\n           PERFORM A-PARA THRU Z-PARA.\n           STOP RUN.\n       BEFORE-PARA.\n           PERFORM Z-PARA THRU A-PARA.\n           PERFORM A-PARA THRU MISSING-PARA.\n       A-PARA.\n           DISPLAY 'A'.\n       M-PARA.\n           DISPLAY 'M'.\n       N-PARA.\n           DISPLAY 'N'.\n       Z-PARA.\n           DISPLAY 'Z'.\n       AFTER-PARA.\n           DISPLAY 'after'.\n",
    );
    let result = run(&[source], &root);
    let calls = edge_labels(&result, "calls");
    assert_eq!(
        targets_of(&calls, "MAIN-PARA"),
        names(&["A-PARA", "M-PARA", "N-PARA", "Z-PARA"])
    );
    // Z written before A is not a range, and a range whose end is not a
    // paragraph of the program is unknown.
    assert_eq!(
        targets_of(&calls, "BEFORE-PARA"),
        names(&["A-PARA", "Z-PARA"])
    );
    let labels = labels_by_id(&result);
    let in_range = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && e["context"] == "perform_range")
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                labels[e["target"].as_str().unwrap()].clone(),
            )
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        in_range,
        pairs(&[("MAIN-PARA", "M-PARA"), ("MAIN-PARA", "N-PARA")])
    );
}

#[test]
fn perform_thru_a_section_runs_to_the_end_of_that_section() {
    let (_d, root) = tmp();
    let source = write(
        &root.join("sections.cbl"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. SECTIONS.\n       PROCEDURE DIVISION.\n       MAIN-SEC SECTION.\n       MAIN-PARA.\n           PERFORM FIRST-SEC THRU LAST-SEC.\n           STOP RUN.\n       FIRST-SEC SECTION.\n       F-PARA.\n           DISPLAY 'F'.\n       LAST-SEC SECTION.\n       L1-PARA.\n           DISPLAY 'L1'.\n       L2-PARA.\n           DISPLAY 'L2'.\n       OTHER-SEC SECTION.\n       O-PARA.\n           DISPLAY 'O'.\n",
    );
    let calls = edge_labels(&run(&[source], &root), "calls");
    assert_eq!(
        targets_of(&calls, "MAIN-PARA"),
        names(&["FIRST-SEC", "F-PARA", "LAST-SEC", "L1-PARA", "L2-PARA"])
    );
}

#[test]
fn procedure_copybook_is_known_by_any_statement() {
    for statement in [
        "SORT WORK-FILE ON ASCENDING KEY WS-KEY USING IN-FILE GIVING OUT-FILE.",
        "SEARCH WS-ROW AT END MOVE 1 TO WS-FLAG.",
        "NEXT SENTENCE.",
        "INSPECT WS-TEXT TALLYING WS-COUNT FOR ALL 'X'.",
        "STOP RUN.",
        "EXEC SQL COMMIT END-EXEC.",
        "EXEC SQL\n               COMMIT\n           END-EXEC.",
    ] {
        let (_d, root) = tmp();
        let cpy = write(
            &root.join("ROUTINE.cpy"),
            &format!("       ONLY-PARA.\n           {statement}\n"),
        );
        assert_eq!(
            kinds(&run(&[cpy], &root)),
            expect(&[("ROUTINE.cpy", "file"), ("ONLY-PARA", "paragraph")]),
            "{statement}"
        );
    }
}

#[test]
fn data_copybook_with_a_statement_lookalike_stays_data() {
    for line in [
        // A name that begins with a verb is not a statement.
        "               OPEN-FILES.",
        // A declaration, which the DATA DIVISION has as well.
        "           EXEC SQL INCLUDE SQLCA END-EXEC.",
        "           EXEC SQL\n               INCLUDE SQLCA\n           END-EXEC.",
        // A quoted value is text, whatever it says.
        "               'EXEC SQL COMMIT END-EXEC'.",
        "               'MOVE A TO B'.",
    ] {
        let (_d, root) = tmp();
        let cpy = write(
            &root.join("RECORD.cpy"),
            &format!(
                "{DATA_HEAD}           05  WS-NAME             PIC X(10) VALUE\n{line}\n       01  WS-STATUS               PIC XX.\n"
            ),
        );
        assert_eq!(
            kinds(&run(&[cpy], &root)),
            expect(&[
                ("RECORD.cpy", "file"),
                ("WS-RECORD", "data_item"),
                ("WS-FILL", "data_item"),
                ("WS-NAME", "data_item"),
                ("WS-STATUS", "data_item")
            ]),
            "{line}"
        );
    }
}
