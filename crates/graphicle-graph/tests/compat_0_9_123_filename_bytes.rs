// Adapted from Graphify 0.9.123 (d8559ca0), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_export_path_length.py, tests/test_wiki.py
//! Export filename budgets are UTF-8 bytes, even below the digest floor.
use graphicle::export::obsidian_safe_stem;
use graphicle::wiki::safe_filename;

#[test]
fn obsidian_stem_fits_a_limit_too_small_for_the_digest() {
    let long = "a".repeat(300);
    for limit in [1, 6, 9] {
        let stem = obsidian_safe_stem(&long, limit);
        assert!(
            !stem.is_empty() && stem.len() <= limit as usize,
            "{limit} {stem}"
        );
    }
}

#[test]
fn wiki_safe_filename_caps_bytes_not_characters() {
    let slug = safe_filename(&"文".repeat(100), 60);
    assert!(!slug.is_empty() && slug.len() <= 60, "{slug}");
}
