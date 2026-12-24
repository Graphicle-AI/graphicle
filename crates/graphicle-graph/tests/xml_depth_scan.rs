//! The XML depth limit counted before parsing, for documents with a
//! document type declaration (Maven POMs are parsed with one allowed): the
//! internal subset's comments and literals may hold any `<` or `>`, and an
//! entity it declares expands to elements where it is referenced. A test
//! binary of its own: a parser overflow aborts the whole process.
use graphicle::extractors::base::{MAX_TREE_DEPTH, TOO_DEEP_ERROR};
use serde_json::Value;

/// `text` as `pom.xml`, extracted on a thread named `name` with the parse
/// stack (an overflow message names it).
fn extract_pom(name: &str, text: String) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("pom.xml");
    std::fs::write(&path, text).unwrap();
    graphicle::par::spawn_parse_thread(name, move || {
        graphicle::extract::extract_file(&path, Some(&root))
    })
    .unwrap()
    .join()
    .unwrap()
}

/// `<tag>` `n` times, `inner`, then `</tag>` `n` times.
fn elements(tag: &str, n: usize, inner: &str) -> String {
    format!(
        "{}{inner}{}",
        format!("<{tag}>").repeat(n),
        format!("</{tag}>").repeat(n)
    )
}

/// A shallow POM whose internal subset holds a comment and an entity text
/// with `>` and more than the limit of `<a>` is read, not refused (the
/// entity is never referenced).
#[test]
fn markup_inside_the_internal_subset_is_not_counted() {
    let tags = "<a>".repeat(MAX_TREE_DEPTH + 50);
    let text = format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE project [\n  <!-- a > b {tags} -->\n  \
         <!ENTITY note \"x > y {tags}\">\n]>\n\
         <project><artifactId>shallow</artifactId></project>\n"
    );
    let result = extract_pom("pom-internal-subset", text);
    assert_ne!(result["error"], TOO_DEEP_ERROR, "{result}");
    assert!(!result["nodes"].as_array().unwrap().is_empty(), "{result}");
}

/// Elements that only an entity's expansion nests past the limit (two
/// entities of 790 levels each, one inside the other) are refused.
#[test]
fn elements_an_entity_expands_to_count_where_it_is_referenced() {
    let inner = elements("a", MAX_TREE_DEPTH - 10, "x");
    let outer = elements("b", MAX_TREE_DEPTH - 10, "&inner;");
    let text = format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE project [\n  <!ENTITY inner \"{inner}\">\n  \
         <!ENTITY outer \"{outer}\">\n]>\n\
         <project><artifactId>deep</artifactId><x>&outer;</x></project>\n"
    );
    let result = extract_pom("pom-entity-chain", text);
    assert_eq!(result["error"], TOO_DEEP_ERROR, "{result}");
    assert_eq!(result["content_failure"], true, "{result}");
}

/// An entity that expands to 250,000 nested elements, declared after an
/// entity whose text opens a comment (`<!--`) and before one that closes
/// it, is refused before the parser, which recurses once per element,
/// reads it.
#[test]
fn an_entity_expanding_far_past_the_limit_is_refused_before_parsing() {
    let deep = elements("a", 250_000, "x");
    let text = format!(
        "<!DOCTYPE project [<!ENTITY open \"a><!--\"><!ENTITY d \"{deep}\">\
         <!ENTITY close \"-->\">]><project><artifactId>deep</artifactId>&d;</project>\n"
    );
    let result = extract_pom("pom-entity-250000", text);
    assert_eq!(result["error"], TOO_DEEP_ERROR, "{result}");
}

/// An ordinary POM with a document type and entities still reads; a
/// character reference in an entity's text is a character, not markup.
#[test]
fn a_pom_with_a_document_type_and_shallow_entities_reads() {
    let escaped = "&#60;a&#62;".repeat(MAX_TREE_DEPTH + 50);
    let text = format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE project [\n  \
         <!ENTITY group \"org.example\">\n  <!ENTITY wrap \"<v>1</v>\">\n  \
         <!ENTITY text \"{escaped}\">\n]>\n\
         <project><groupId>&group;</groupId><artifactId>app</artifactId>\
         <x>&wrap;</x><y>&text;</y></project>\n"
    );
    let result = extract_pom("pom-shallow-entities", text);
    assert!(result["error"].is_null(), "{result}");
    assert!(!result["nodes"].as_array().unwrap().is_empty(), "{result}");
}

/// Entities that make gigabytes of a small POM are refused before they are
/// written out: a long one named often, and one of many in one another.
#[test]
fn entities_that_expand_to_gigabytes_are_refused_before_parsing() {
    let long = format!("<!ENTITY a \"{}\">", "x".repeat(500_000));
    let ladder: String = (1..=2)
        .map(|i| format!("<!ENTITY l{i} \"{}\">", format!("&l{};", i - 1).repeat(15)))
        .collect();
    let ladder = format!("<!ENTITY l0 \"{}\">{ladder}", "x".repeat(200_000));
    for (entities, body) in [(long, "&a;".repeat(100_000)), (ladder, "&l2;".repeat(400))] {
        let text = format!(
            "<!DOCTYPE project [{entities}]><project><artifactId>a</artifactId><x>{body}</x></project>\n"
        );
        let result = extract_pom("pom-expansion", text);
        let error = result["error"].as_str().unwrap_or("");
        assert!(error.contains("expand to more than 8 MiB"), "{result}");
        assert_eq!(result["content_failure"], true, "{result}");
    }
}

/// The parser compares each attribute of an element with those before it, and
/// all namespaces in scope with one another where an element declares one.
#[test]
fn many_attributes_and_namespaces_are_refused_before_parsing() {
    let many = |name: &str, count: usize| -> String {
        (0..count).map(|n| format!(" {name}{n}='v'")).collect()
    };
    let namespaces = many("xmlns:n", 900);
    let project = |attributes: &str, body: &str| {
        format!("<project{attributes}><artifactId>a</artifactId>{body}</project>")
    };
    let element = "<x xmlns:m='v'/>";
    let entity = format!(
        "<!DOCTYPE project [<!ENTITY e \"{}\">]>",
        element.repeat(100)
    );
    for (reason, text) in [
        (
            "more than 1,024 attributes",
            project(&many("a", 100_000), ""),
        ),
        (
            "too many namespaces and",
            project(&namespaces, &element.repeat(30_000)),
        ),
        (
            "for its entities",
            entity + &project(&namespaces, &"&e;".repeat(300)),
        ),
    ] {
        let result = extract_pom("pom-attributes", text);
        let error = result["error"].as_str().unwrap_or("");
        assert!(error.contains(reason), "{result}");
    }
    let result = extract_pom("pom-attributes", project(&namespaces, element));
    assert!(result["error"].is_null(), "{result}");
}
