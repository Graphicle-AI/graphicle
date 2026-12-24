//! A preprocessed Fortran file (`.F90`) names no other file into the graph,
//! in whatever spelling its directives ask for one, and its definitions keep
//! their line numbers.
use serde_json::Value;
use std::{fs, path::Path};

fn extract(path: &Path) -> Value {
    graphicle::extractors::fortran::extract_fortran(path)
}
fn labels(graph: &Value) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (text(&n["label"]), text(&n["source_location"])))
        .collect()
}

#[test]
fn no_directive_reads_another_file() {
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("other");
    fs::write(&other, "name_from_the_other_file\n").unwrap();
    let other = other.display();
    let source = dir.path().join("project");
    fs::create_dir(&source).unwrap();
    for (i, directive) in [
        format!("#include \"{other}\""),
        format!("#include_next \"{other}\""),
        format!("#import \"{other}\""),
        format!("#inc\\\nlude \"{other}\""),
        format!("#/**/include \"{other}\""),
        format!("/* */ #include_next \"{other}\""),
        format!("%:include \"{other}\""),
        format!("#define WORD include_next\n#WORD \"{other}\""),
        format!("#embed \"{other}\""),
    ]
    .iter()
    .enumerate()
    {
        let path = source.join(format!("f{i}.F90"));
        fs::write(&path, format!("module &\n{directive}\nend module\n")).unwrap();
        let graph = extract(&path);
        assert!(
            !graph.to_string().contains("name_from_the_other_file"),
            "{directive}: {graph}"
        );
    }
    // Nor does a condition tell whether one exists.
    let path = source.join("has.F90");
    let has = |file: &str| {
        fs::write(
            &path,
            format!("#if __has_include(\"{file}\")\nmodule here\n#else\nmodule away\n#endif\nend module\n"),
        )
        .unwrap();
        labels(&extract(&path))
    };
    assert_eq!(has(&other.to_string()), has("/no/such/file"));
}

#[test]
fn macros_and_conditions_are_evaluated_and_lines_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shapes.F90");
    fs::write(
        &path,
        "#define NAME shapes\n#define WITH(a) a##_work\n\n\n\n\n\n\n\n\n\n#ifdef MPI\nmodule parallel\n#else\nmodule NAME\n#endif\ncontains\n\nsubroutine WITH(do)(x)\nreal :: x\nend subroutine\nend module\n",
    )
    .unwrap();
    let labels = labels(&extract(&path));
    for (label, line) in [("shapes", "L15"), ("do_work()", "L19")] {
        assert!(
            labels.contains(&(label.to_string(), line.to_string())),
            "{labels:?}"
        );
    }
    assert!(!labels.iter().any(|(l, _)| l == "parallel"), "{labels:?}");
}

/// The time a file takes grows with its length, not with the square of a
/// line's: quotes side by side, one quote that nothing closes, and a macro
/// with as many parameters as its body has words.
#[test]
fn a_long_line_takes_no_longer_than_many_short_ones() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.F90");
    let names = |n: usize| (0..n).map(|i| format!("p{i}")).collect::<Vec<_>>();
    let parameters = names(20_000).join(",");
    let started = std::time::Instant::now();
    for line in [
        format!("x = {}", "'".repeat(2_000_000)),
        format!("x = {}", "\"\" ' ".repeat(500_000)),
        format!("x = {}", "/* ' */ '' ".repeat(200_000)),
        format!(
            "#define F({parameters}) {}\nx = F({})",
            "none ".repeat(100_000),
            ",".repeat(19_999)
        ),
    ] {
        fs::write(&path, format!("module m\n{line}\nend module\n")).unwrap();
        let text = graphicle::extractors::fortran::cpp_preprocess(&path).unwrap();
        assert!(text.starts_with(b"module m\n") && text.ends_with(b"\nend module\n"));
    }
    let seconds = started.elapsed().as_secs();
    assert!(seconds < 60, "{seconds} s");
}
