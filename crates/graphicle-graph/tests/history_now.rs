// Adapted from Graphify 0.9.133, Apache-2.0; see NOTICE.md.
//! `GRAPHICLE_NOW` sets the time a history records (Graphify 0.9.136,
//! `GRAPHIFY_NOW`). One test in a binary of its own: it changes the
//! environment.
use graphicle::bitemporal::now_iso;

#[test]
fn now_can_be_set() {
    let set = |value: &str| unsafe { std::env::set_var("GRAPHICLE_NOW", value) };
    set("2030-03-03T03:03:03+00:00");
    assert_eq!(now_iso(), "2030-03-03T03:03:03+00:00");
    // In UTC, and taken as UTC without an offset.
    set("2030-03-03T03:03:03+02:00");
    assert_eq!(now_iso(), "2030-03-03T01:03:03+00:00");
    set("2030-03-03");
    assert_eq!(now_iso(), "2030-03-03T00:00:00+00:00");
    for no_time in ["", "yesterday", "0001-01-01T00:00:00+02:00"] {
        set(no_time);
        let now = now_iso();
        assert!(now > "2026".to_owned() && now.ends_with("+00:00"), "{now}");
        assert!(!now.starts_with("2030"), "{now}");
    }
}
