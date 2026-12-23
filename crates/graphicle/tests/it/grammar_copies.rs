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
