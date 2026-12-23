//! Which reviewed claims an interpretation of new text is offered as targets
//! to revise. A later session that contradicts a claim of an earlier one can
//! name it only when it was offered, so claims are chosen by what they say,
//! not by which source they cite: first those whose subject or object the
//! text names, then those that share its words. No model.
use crate::store::s;
use graphicle_memory::{retrieval, stem, text};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Claims one interpretation is offered.
pub const MAX_TARGETS: usize = 12;
/// Tokens of claims from other sources that `interpretation.prepare` adds.
pub const TARGET_TOKENS: usize = 2_000;
/// What naming the subject or object counts for against one shared word.
const NAME_WEIGHT: f64 = 4.0;
/// Shared words a claim needs when the text names neither side of it.
const MIN_SHARED: usize = 2;

/// Words that say nothing about what a claim is about, beside
/// [`retrieval::terms`]'s stop words: function words, and the roles every
/// conversation repeats.
const COMMON: &[&str] = &[
    "about",
    "after",
    "all",
    "also",
    "am",
    "any",
    "as",
    "assistant",
    "at",
    "be",
    "been",
    "before",
    "but",
    "by",
    "document",
    "from",
    "had",
    "has",
    "have",
    "he",
    "her",
    "his",
    "i",
    "if",
    "it",
    "its",
    "just",
    "like",
    "me",
    "my",
    "no",
    "not",
    "now",
    "on",
    "or",
    "our",
    "she",
    "so",
    "some",
    "than",
    "their",
    "them",
    "then",
    "there",
    "they",
    "tool",
    "unknown",
    "up",
    "us",
    "user",
    "was",
    "were",
    "when",
    "which",
    "who",
    "will",
    "would",
    "you",
    "your",
];

pub(crate) fn terms(value: &str) -> BTreeSet<String> {
    retrieval::terms(value)
        .into_iter()
        .filter(|word| !COMMON.contains(&word.as_str()))
        .map(|word| stem::stem(&word))
        // "users" is the role as well.
        .filter(|word| !COMMON.contains(&word.as_str()))
        .collect()
}

/// `source` as [`name`] is looked for in it: its words in order, with a mark
/// between sentences and lines, which no name runs across.
fn sentences(source: &str) -> String {
    use std::sync::OnceLock;
    static END: OnceLock<regex::Regex> = OnceLock::new();
    END.get_or_init(|| regex::Regex::new(r"[.!?;]\s|\n").expect("the end of a sentence"))
        .split(source)
        .map(|sentence| format!(" {} ", text::words(sentence).join(" ")))
        .collect::<Vec<_>>()
        .join("|")
}

/// A subject or object as the text would write it: its words in order.
/// `None` when it is only common words ("user", "the assistant").
fn name(value: &str) -> Option<String> {
    (!terms(value).is_empty()).then(|| format!(" {} ", text::words(value).join(" ")))
}

/// The claims (rows of `claims::current`) that `source` may revise, the
/// closest first. A word or name that many of the claims share counts for
/// less.
pub fn relevant<'a>(claims: &'a [Value], source: &str) -> Vec<&'a Value> {
    let written = sentences(source);
    let asked = terms(source);
    let described: Vec<(BTreeSet<String>, BTreeSet<String>)> = claims
        .iter()
        .map(|claim| {
            let data = &claim["data"];
            let names = [s(data, "subject"), s(data, "object")]
                .into_iter()
                .filter_map(name)
                .collect();
            let words = ["statement", "subject", "relation", "object"]
                .iter()
                .flat_map(|field| terms(s(data, field)))
                .collect();
            (names, words)
        })
        .collect();
    let mut frequency: BTreeMap<&str, usize> = BTreeMap::new();
    for (names, words) in &described {
        for value in names.iter().chain(words) {
            *frequency.entry(value).or_default() += 1;
        }
    }
    let rarity =
        |value: &String| (1.0 + claims.len() as f64 / frequency[value.as_str()] as f64).ln();
    let mut ranked: Vec<(f64, &Value)> = claims
        .iter()
        .zip(&described)
        .filter_map(|(claim, (names, words))| {
            let named: Vec<_> = names.iter().filter(|n| written.contains(*n)).collect();
            let shared: Vec<_> = words.intersection(&asked).collect();
            (!named.is_empty() || shared.len() >= MIN_SHARED).then(|| {
                let score = NAME_WEIGHT * named.into_iter().map(rarity).sum::<f64>()
                    + shared.into_iter().map(rarity).sum::<f64>();
                (score, claim)
            })
        })
        .collect();
    ranked.sort_by(|(x, a), (y, b)| y.total_cmp(x).then(s(a, "id").cmp(s(b, "id"))));
    ranked.into_iter().map(|(_, claim)| claim).collect()
}

/// The claims `interpretation.prepare` offers for `sources`: those that cite
/// one of them, as before, then the [`relevant`] ones of other sources, at
/// most [`TARGET_TOKENS`] tokens of them, [`MAX_TARGETS`] in all.
pub fn offered(claims: Vec<Value>, sources: &[Value]) -> Vec<Value> {
    let (mut chosen, others): (Vec<Value>, Vec<Value>) = claims.into_iter().partition(|claim| {
        claim["data"]["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|e| sources.iter().any(|d| d["id"] == e["id"]))
    });
    chosen.truncate(MAX_TARGETS);
    let read: Vec<&str> = sources.iter().map(|source| s(source, "text")).collect();
    let mut left = TARGET_TOKENS;
    for claim in relevant(&others, &read.join("\n")) {
        if chosen.len() == MAX_TARGETS {
            break;
        }
        let tokens = text::count(&claim.to_string());
        if tokens <= left {
            left -= tokens;
            chosen.push(claim.clone());
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn claim(id: &str, subject: &str, object: &str, statement: &str, source: &str) -> Value {
        json!({"id":id,"data":{"subject":subject,"relation":"has","object":object,
            "statement":statement,"evidence":[{"id":source,"quote":statement}]}})
    }

    #[test]
    fn a_named_subject_or_object_ranks_before_shared_words() {
        let mut claims = vec![
            claim(
                "z-named",
                "Mira",
                "quiet rooms",
                "Mira prefers quiet rooms.",
                "a",
            ),
            claim(
                "words",
                "User",
                "commute",
                "The user takes the early bus to work.",
                "a",
            ),
        ];
        // Claims that share only words like "the" and "is" with the text.
        claims.extend((0..20).map(|i| {
            claim(
                &format!("a-{i:02}"),
                "User",
                "it",
                "It is on the way and it is not there at all.",
                "a",
            )
        }));
        let text = "user: Mira told me she is now happy with the noise. The early bus is not on the way to work.";
        let found: Vec<&str> = relevant(&claims, text).iter().map(|c| s(c, "id")).collect();
        assert_eq!(found, ["z-named", "words"]);
        assert!(relevant(&claims, "user: Something else entirely.").is_empty());
        // Part of a longer word is not the name.
        assert!(relevant(&claims[..1], "user: Miranda called.").is_empty());
        // Nor are words of two sentences, or a role in the plural.
        let key = name("API key").unwrap();
        assert!(!sentences("Retire the legacy api. Key points follow.").contains(&key));
        assert!(!sentences("api\nkey").contains(&key));
        assert!(sentences("Rotate it: the API key leaked.").contains(&key));
        let role = [claim(
            "role",
            "the users",
            "dark mode",
            "Users like it dark.",
            "a",
        )];
        assert!(relevant(&role, "The users reported an error.").is_empty());
    }

    #[test]
    fn claims_of_the_source_come_first_and_the_others_keep_to_their_tokens() {
        let long = "word ".repeat(1_200);
        let mut claims = vec![claim("own", "Otto", "tea", "Otto drinks tea.", "s2")];
        claims.extend((0..30).map(|i| {
            claim(
                &format!("long-{i:02}"),
                "Mira",
                "x",
                &format!("Mira {long}"),
                "s1",
            )
        }));
        claims.push(claim("short", "Mira", "y", "Mira prefers y.", "s1"));
        let sources = [json!({"id":"s2","text":"Mira now prefers z."})];
        let offered = offered(claims, &sources);
        assert_eq!(offered[0]["id"], "own");
        assert!(offered.iter().any(|c| c["id"] == "short"), "{offered:?}");
        assert!(offered.len() <= MAX_TARGETS);
        let others: usize = offered[1..]
            .iter()
            .map(|c| text::count(&c.to_string()))
            .sum();
        assert!(others <= TARGET_TOKENS, "{others}");
    }
}
