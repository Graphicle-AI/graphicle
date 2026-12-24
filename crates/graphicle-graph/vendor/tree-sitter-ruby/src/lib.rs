//! tree-sitter-ruby 0.23.1's generated grammar, retained verbatim from the
//! published crate except for a fix to the external scanner's saved state
//! (`heredoc-word-length.patch`; provenance in SOURCE.json).
unsafe extern "C" {
    fn tree_sitter_ruby() -> *const ();
}

/// The tree-sitter language function for this grammar.
pub const LANGUAGE: tree_sitter_language::LanguageFn =
    unsafe { tree_sitter_language::LanguageFn::from_raw(tree_sitter_ruby) };
