//! Exact tree-sitter-blood 0.1.1 grammar; no Python interpreter or extension.
unsafe extern "C" {
    fn tree_sitter_blood() -> *const ();
}
pub const LANGUAGE: tree_sitter_language::LanguageFn =
    unsafe { tree_sitter_language::LanguageFn::from_raw(tree_sitter_blood) };
