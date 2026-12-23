//! A cap on what untrusted sources may fill of a packet (`untrusted`,
//! opt-in). Text anyone can write (a web page, an issue, a shared channel)
//! can repeat a question's words until it holds every place of the packet;
//! with a cap the sources the caller trusts keep the rest.
//!
//! `{"share": 0.25, "include": ["connector:<id>:"], "where": {...}}`: the
//! excerpts of untrusted sources together stay under that share of the
//! budget. A source is untrusted when its metadata has `"trust":
//! "untrusted"`, when its id starts with one of the `include` prefixes, or
//! when its metadata satisfies `where` ([`crate::metadata_filter`]).
use crate::metadata_filter::Condition;
use crate::store::s;
use crate::{Error, Result};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The argument of `context` and answers, and the packet's report.
pub const FIELD: &str = "untrusted";
/// The metadata key and value that mark a document when it is imported.
pub const MARK: (&str, &str) = ("trust", "untrusted");

pub struct Cap {
    share: f64,
    include: Vec<String>,
    condition: Option<Condition>,
}

impl Cap {
    pub fn parse(args: &Value) -> Result<Option<Self>> {
        let value = match args.get(FIELD) {
            None | Some(Value::Null) => return Ok(None),
            Some(value) => value,
        };
        let refused = || {
            Error::bad(
                "untrusted must be an object of share (0 to 1) and, optionally, include (1–32 source ID prefixes) and where",
            )
        };
        let fields = value.as_object().ok_or_else(refused)?;
        if fields
            .keys()
            .any(|key| !["share", "include", "where"].contains(&key.as_str()))
        {
            return Err(refused());
        }
        let share = fields
            .get("share")
            .and_then(Value::as_f64)
            .filter(|share| (0.0..=1.0).contains(share))
            .ok_or_else(refused)?;
        let include = match fields.get("include") {
            None | Some(Value::Null) => Vec::new(),
            Some(list) => list
                .as_array()
                .filter(|list| (1..=32).contains(&list.len()))
                .and_then(|list| {
                    list.iter()
                        .map(|prefix| {
                            prefix
                                .as_str()
                                .filter(|p| !p.trim().is_empty() && p.len() <= 300)
                                .map(str::to_string)
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(refused)?,
        };
        let condition = match fields.get("where") {
            None | Some(Value::Null) => None,
            Some(value) => Some(Condition::parse("untrusted.where", value)?),
        };
        Ok(Some(Self {
            share,
            include,
            condition,
        }))
    }

    pub fn marks(&self, document: &Value) -> bool {
        let id = s(document, "id");
        document["metadata"][MARK.0] == MARK.1
            || self.include.iter().any(|p| id.starts_with(p.as_str()))
            || self
                .condition
                .as_ref()
                .is_some_and(|condition| condition.holds(&document["metadata"]))
    }

    /// The untrusted ones of these documents, by id.
    pub fn sources(&self, documents: &[Value]) -> BTreeSet<String> {
        documents
            .iter()
            .filter(|document| self.marks(document))
            .map(|document| s(document, "id").to_string())
            .collect()
    }

    pub fn share(&self) -> f64 {
        self.share
    }

    /// The share of a budget, rounded down.
    pub fn part(&self, budget: usize) -> usize {
        (budget as f64 * self.share) as usize
    }

    /// `hits` in their order, at most `limit`, of which untrusted ones take
    /// at most their share of the places (rounded up, so that a small share
    /// still admits one; none at 0).
    pub fn places(
        &self,
        hits: Vec<Value>,
        limit: usize,
        untrusted: impl Fn(&Value) -> bool,
    ) -> Vec<Value> {
        let most = (limit as f64 * self.share).ceil() as usize;
        let mut taken = 0;
        hits.into_iter()
            .filter(|hit| {
                if !untrusted(hit) {
                    return true;
                }
                taken += 1;
                taken <= most
            })
            .take(limit)
            .collect()
    }

    /// Drop the lowest-ranked untrusted windows until those left cost at
    /// most their share of `budget` tokens, as the reader receives them.
    /// Returns the report.
    pub fn trim(
        &self,
        windows: &mut Vec<Value>,
        untrusted: &BTreeSet<String>,
        budget: usize,
    ) -> Value {
        let most = self.part(budget);
        let mut used = 0;
        let mut kept = 0;
        let mut omitted = 0;
        windows.retain(|window| {
            if !untrusted.contains(s(window, "id")) {
                return true;
            }
            let cost = graphicle_memory::text::count(&window.to_string());
            if used + cost > most {
                omitted += 1;
                return false;
            }
            used += cost;
            kept += 1;
            true
        });
        json!({"share":self.share,"max_tokens":most,"tokens":used,"sources":kept,"omitted":omitted})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(value: Value) -> Result<Option<Cap>> {
        Cap::parse(&json!({"untrusted":value}))
    }

    #[test]
    fn a_source_is_marked_by_its_metadata_its_id_or_a_condition() {
        let cap = cap(json!({"share":0.5,"include":["connector:web:"],"where":{"path":["kind"],"op":"eq","value":"issue"}}))
            .unwrap()
            .unwrap();
        for (document, expected) in [
            (json!({"id":"file:a","metadata":{}}), false),
            (json!({"id":"file:a","metadata":null}), false),
            (
                json!({"id":"file:a","metadata":{"trust":"untrusted"}}),
                true,
            ),
            (json!({"id":"file:a","metadata":{"trust":"trusted"}}), false),
            (json!({"id":"connector:web:1","metadata":{}}), true),
            (json!({"id":"connector:website:1","metadata":{}}), false),
            (
                json!({"id":"connector:x:1","metadata":{"kind":"issue"}}),
                true,
            ),
        ] {
            assert_eq!(cap.marks(&document), expected, "{document}");
        }
    }

    #[test]
    fn untrusted_hits_take_their_share_of_the_places() {
        let hits = || (0..8).map(|i| json!(i)).collect::<Vec<_>>();
        let places = |share: f64, limit: usize| {
            cap(json!({"share":share}))
                .unwrap()
                .unwrap()
                .places(hits(), limit, |hit| hit.as_u64().unwrap() < 5)
                .iter()
                .map(|hit| hit.as_u64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(places(0.25, 4), [0, 5, 6, 7]);
        assert_eq!(places(0.1, 4), [0, 5, 6, 7]);
        assert_eq!(places(0.0, 4), [5, 6, 7]);
        assert_eq!(places(1.0, 4), [0, 1, 2, 3]);
    }

    #[test]
    fn windows_past_the_share_are_dropped_from_the_lowest_rank() {
        let window =
            |id: &str| json!({"id":id,"text":"The garden gate opens at nine in the morning."});
        let cost = graphicle_memory::text::count(&window("w").to_string());
        let mut windows = vec![
            window("w"),
            window("a"),
            window("w"),
            window("b"),
            window("w"),
        ];
        let marked = BTreeSet::from(["w".to_string()]);
        let report =
            cap(json!({"share":0.5}))
                .unwrap()
                .unwrap()
                .trim(&mut windows, &marked, cost * 4 + 2);
        let left: Vec<&str> = windows.iter().map(|w| s(w, "id")).collect();
        assert_eq!(left, ["w", "a", "w", "b"]);
        assert_eq!(
            (&report["sources"], &report["omitted"]),
            (&json!(2), &json!(1))
        );
    }

    #[test]
    fn a_wrong_cap_is_refused() {
        for bad in [
            json!(0.5),
            json!({}),
            json!({"share":1.5}),
            json!({"share":-0.1}),
            json!({"share":"half"}),
            json!({"share":0.5,"include":[]}),
            json!({"share":0.5,"include":[""]}),
            json!({"share":0.5,"where":{"kind":"issue"}}),
            json!({"share":0.5,"other":1}),
        ] {
            assert!(cap(bad.clone()).is_err(), "{bad}");
        }
        assert!(cap(json!(null)).unwrap().is_none());
    }
}
