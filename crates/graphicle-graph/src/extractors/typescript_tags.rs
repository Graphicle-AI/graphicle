// Adapted from Graphify 0.9.103 (16218bfc), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/typescript_tags.py
// NOTICE.md.
// Upstream: graphify/extractors/typescript_tags.py
//! Typed tagged templates (`` tag<T>`...` ``) with tree-sitter-typescript
//! 0.23: the grammar parses them as comparisons or fails at the backtick.
//! Only type arguments the grammar itself confirms are blanked, byte for
//! byte, so lines and offsets stay.
use regex::bytes::Regex;
use std::collections::BTreeMap;
use std::sync::LazyLock;
use tree_sitter::{Node, Parser, Tree};

/// `_TS_TYPED_TAG_END_RE`: `>` then optional whitespace then a backtick;
/// each item is `(match start, backtick position)`.
static TS_TYPED_TAG_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u)>\s*(`)").unwrap());
const TAG_TYPES: [&str; 2] = ["identifier", "member_expression"];

pub type Ending = (usize, usize);

/// The `>...`` ` endings of `source`.
pub fn typed_tag_endings(source: &[u8]) -> Vec<Ending> {
    TS_TYPED_TAG_END
        .captures_iter(source)
        .filter_map(|c| Some((c.get(0)?.start(), c.get(1)?.start())))
        .collect()
}

fn named_children(n: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = n.walk();
    n.named_children(&mut cursor)
        .filter(|c| !c.is_extra())
        .collect()
}

fn mask_type_spans(source: &[u8], spans: &[(usize, usize)]) -> Vec<u8> {
    let mut masked = source.to_vec();
    for &(start, end) in spans {
        for b in &mut masked[start..end] {
            if !matches!(*b, b'\r' | b'\n') {
                *b = b' ';
            }
        }
    }
    masked
}

fn template_at(root: Node<'_>, start: usize) -> Option<Node<'_>> {
    let token = root.descendant_for_byte_range(start, start + 1)?;
    let template = (token.kind() == "`").then(|| token.parent()).flatten()?;
    (template.kind() == "template_string"
        && template.start_byte() == start
        && !template.has_error())
    .then_some(template)
}

/// `_repair_template_openings`: a grammar error can consume the opening
/// backtick alone; the parsed instantiation right before that token names
/// the candidate type span.
fn repair_template_openings(
    source: &[u8],
    parser: &mut Parser,
    root: Node<'_>,
    endings: &[Ending],
) -> Option<(Vec<u8>, Tree)> {
    let mut candidates = vec![];
    for &(ending, start) in endings {
        let Some(token) = root.descendant_for_byte_range(start, start + 1) else {
            continue;
        };
        if token.kind() != "`" || !token.parent().is_some_and(|p| p.is_error()) {
            continue;
        }
        let Some(instantiation) = token
            .prev_named_sibling()
            .filter(|i| i.kind() == "instantiation_expression" && !i.has_error())
        else {
            continue;
        };
        let types = instantiation.child_by_field_name("type_arguments");
        let tag = named_children(instantiation).into_iter().next();
        if let (Some(types), Some(tag)) = (types, tag)
            && types.end_byte() == ending + 1
            && TAG_TYPES.contains(&tag.kind())
            && tag.end_byte() == types.start_byte()
        {
            candidates.push((start, types.start_byte(), types.end_byte()));
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let spans = candidates.iter().map(|c| (c.1, c.2)).collect::<Vec<_>>();
    let masked = mask_type_spans(source, &spans);
    let recovered = crate::extractors::base::parse_within_depth(parser, &masked)?;
    for &(opening, type_start, _) in &candidates {
        let template = template_at(recovered.root_node(), opening);
        let call = template.and_then(|t| t.parent());
        let ok = call.is_some_and(|call| {
            call.kind() == "call_expression"
                && call.child_by_field_name("arguments") == template
                && call
                    .child_by_field_name("function")
                    .is_some_and(|tag| tag.end_byte() == type_start)
        });
        if !ok {
            return None;
        }
    }
    Some((masked, recovered))
}

/// `_comparison_type_spans`: typed tags the grammar silently read as
/// comparisons, confirmed by probing `` tag<T>(`...`) ``, which the regular
/// generic-call grammar checks.
fn comparison_type_spans(
    source: &[u8],
    parser: &mut Parser,
    root: Node<'_>,
    endings: &[Ending],
) -> Vec<(usize, usize)> {
    let mut templates = vec![];
    for &(ending, start) in endings {
        let Some(template) = template_at(root, start) else {
            continue;
        };
        if template.parent().is_some_and(|p| {
            p.kind() == "call_expression" && p.child_by_field_name("type_arguments").is_some()
        }) {
            continue;
        }
        templates.push((ending + 1, start, template.end_byte()));
    }
    if templates.is_empty() {
        return vec![];
    }
    let mut insertions = templates
        .iter()
        .flat_map(|&(_, start, end)| [(start, b'('), (end, b')')])
        .collect::<Vec<_>>();
    insertions.sort();
    let mut probe = Vec::with_capacity(source.len() + insertions.len());
    let mut positions: BTreeMap<usize, usize> = BTreeMap::new();
    let mut previous = 0;
    for (index, &(offset, token)) in insertions.iter().enumerate() {
        probe.extend_from_slice(&source[previous..offset]);
        probe.push(token);
        positions.insert(offset, offset + index);
        previous = offset;
    }
    probe.extend_from_slice(&source[previous..]);
    let Some(recovered) = crate::extractors::base::parse_within_depth(parser, &probe) else {
        return vec![];
    };
    let recovered = recovered.root_node();
    let inserted = positions.values().copied().collect::<Vec<_>>();
    let before = |x: usize| inserted.partition_point(|v| *v < x);
    let mut spans = vec![];
    for &(angle_end, start, end) in &templates {
        let opening = positions[&start];
        let Some(token) = recovered.descendant_for_byte_range(opening, opening + 1) else {
            continue;
        };
        let Some(args) = (token.kind() == "(").then(|| token.parent()).flatten() else {
            continue;
        };
        if args.kind() != "arguments"
            || args.start_byte() != opening
            || args.end_byte() != positions[&end] + 1
        {
            continue;
        }
        let Some(call) = args.parent().filter(|c| c.kind() == "call_expression") else {
            continue;
        };
        let (Some(types), Some(tag)) = (
            call.child_by_field_name("type_arguments"),
            call.child_by_field_name("function"),
        ) else {
            continue;
        };
        if types.has_error()
            || !TAG_TYPES.contains(&tag.kind())
            || tag.end_byte() != types.start_byte()
        {
            continue;
        }
        let type_end = types.end_byte() - before(types.end_byte());
        if type_end == angle_end {
            spans.push((types.start_byte() - before(types.start_byte()), type_end));
        }
    }
    spans
}

/// `mask_ts_tag_type_arguments`: blank the confirmed type arguments of
/// typed tagged templates, keeping every offset; `None` when nothing
/// changes.
pub fn mask_ts_tag_type_arguments(
    source: &[u8],
    parser: &mut Parser,
    root: Node<'_>,
    endings: &[Ending],
) -> Option<Vec<u8>> {
    let repaired = if root.has_error() {
        repair_template_openings(source, parser, root, endings)
    } else {
        None
    };
    let (source, spans, was_repaired) = match &repaired {
        Some((masked, tree)) => (
            masked.as_slice(),
            comparison_type_spans(masked, parser, tree.root_node(), endings),
            true,
        ),
        None => (
            source,
            comparison_type_spans(source, parser, root, endings),
            false,
        ),
    };
    if !spans.is_empty() {
        return Some(mask_type_spans(source, &spans));
    }
    was_repaired.then(|| source.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(source: &str) -> Option<String> {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        let endings = typed_tag_endings(source.as_bytes());
        mask_ts_tag_type_arguments(source.as_bytes(), &mut parser, tree.root_node(), &endings)
            .map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn plain_comparisons_are_kept() {
        assert_eq!(mask("const a = b > `c`;\n"), None);
    }
}
