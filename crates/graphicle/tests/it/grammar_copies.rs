//! The program links two libraries that define the same grammars: the engine's
//! own and those of the memory library's grammar pack. The code graph must be
//! read by the engine's.

#[test]
fn the_program_links_the_engines_own_grammars() {
    let foreign = graphicle::grammar_packs::foreign_grammars();
    assert!(
        foreign.is_empty(),
        "linked from another library (see the top of src/lib.rs):\n{}",
        foreign.join("\n")
    );
}

/// The scanners the program links keep their state for names of any length
/// and for any number of open blocks, whichever library asks.
#[test]
fn the_linked_scanners_read_long_words_and_deep_blocks() {
    let word = "A".repeat(300);
    let ruby = format!("def before\nend\nX = <<{word}\nhi #{{1}}\n{word}\ndef after\nend\n");
    let mut dm = "/proc/first()\n".to_string();
    let mut python = "def first():\n    pass\n".to_string();
    for depth in 1..600 {
        dm.push_str(&format!("{}if(x)\n", " ".repeat(depth)));
        python.push_str(&format!("{}if x:\n", " ".repeat(depth - 1)));
    }
    dm.push_str(&format!("{}y = \"z\"\n", " ".repeat(600)));
    python.push_str(&format!("{}y = \"z\"\n", " ".repeat(599)));
    let kotlin = format!("val x = {}1{}\n", "\"${".repeat(780), "}\"".repeat(780));
    let folder = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    for (name, text) in [
        ("m.rb", &ruby),
        ("m.dm", &dm),
        ("m.py", &python),
        ("m.kt", &kotlin),
    ] {
        graphicle_memory::structure::analyze(name, text).unwrap();
        let path = folder.path().join(name);
        std::fs::write(&path, text).unwrap();
        files.push(path);
    }
    let extraction = graphicle::extract::extract(
        &files,
        &graphicle::extract::ExtractOptions {
            root: Some(folder.path().to_path_buf()),
            use_cache: false,
            ..Default::default()
        },
    )
    .unwrap();
    let labels: Vec<_> = extraction["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["label"].as_str())
        .collect();
    for label in ["before()", "after()"] {
        assert!(labels.contains(&label), "{label}: {labels:?}");
    }
    // Trees deeper than 800 levels are skipped, and named.
    let failed = extraction["failed_sources"].to_string();
    for name in ["m.dm", "m.py", "m.kt"] {
        assert!(failed.contains(name), "{name}: {failed}");
    }
}
