//! Conditions on a document's metadata (`where`): a bounded expression that
//! says which documents a question may read, checked before anything is
//! ranked.
//!
//! An expression is `{"AND": [...]}`, `{"OR": [...]}`, `{"NOT": expression}`
//! or a leaf `{"path": ["author", "team"], "op": "in", "value": [...]}`,
//! whose `path` is the keys from the document's metadata object down. `eq`,
//! `ne`, `in` and `nin` compare the whole value: a list of tags is asked with
//! `contains` (or its `NOT`). A key
//! the document lacks satisfies only `ne`, `nin` and `exists: false`. Types
//! are never converted: `true` is not 1 and `"2"` is not 2, and an ordering
//! between a number and a text does not hold.
use crate::{Error, Result};
use serde_json::{Number, Value};
use std::cmp::Ordering;

/// Most expressions (groups and leaves) one condition holds.
pub const MAX_NODES: usize = 64;
/// Deepest nesting of one condition; a leaf alone is one level.
pub const MAX_DEPTH: usize = 8;
/// Longest condition as JSON.
pub const MAX_BYTES: usize = 16 * 1024;
/// Most values of one `in` or `nin`.
pub const MAX_VALUES: usize = 100;
/// Most keys of one path, and the longest key.
pub const MAX_PATH: usize = 8;
const MAX_KEY_BYTES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Exists,
    Eq,
    Ne,
    In,
    Nin,
    Gt,
    Gte,
    Lt,
    Lte,
    Contains,
    Icontains,
}

impl Op {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "exists" => Self::Exists,
            "eq" => Self::Eq,
            "ne" => Self::Ne,
            "in" => Self::In,
            "nin" => Self::Nin,
            "gt" => Self::Gt,
            "gte" => Self::Gte,
            "lt" => Self::Lt,
            "lte" => Self::Lte,
            "contains" => Self::Contains,
            "icontains" => Self::Icontains,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
enum Node {
    All(Vec<Node>),
    Any(Vec<Node>),
    Not(Box<Node>),
    Leaf {
        path: Vec<String>,
        op: Op,
        value: Value,
    },
}

/// One validated `where` expression.
#[derive(Clone, Debug)]
pub struct Condition {
    node: Node,
    source: Value,
}

impl Condition {
    /// The condition of `value`, or why it is none; `name` is the argument's.
    pub fn parse(name: &str, value: &Value) -> Result<Self> {
        let refuse = |why: &str| Error::bad(format!("{name}: {why}"));
        if value.to_string().len() > MAX_BYTES {
            return Err(refuse("the expression exceeds 16 KiB"));
        }
        let mut nodes = 0;
        let node = parse(value, 1, &mut nodes).map_err(|why| refuse(&why))?;
        Ok(Self {
            node,
            source: value.clone(),
        })
    }

    /// Whether a document with this metadata satisfies the condition.
    pub fn holds(&self, metadata: &Value) -> bool {
        holds(&self.node, metadata)
    }

    /// The expression as the caller gave it.
    pub fn source(&self) -> &Value {
        &self.source
    }
}

fn parse(value: &Value, depth: usize, nodes: &mut usize) -> std::result::Result<Node, String> {
    *nodes += 1;
    if *nodes > MAX_NODES {
        return Err(format!("at most {MAX_NODES} expressions"));
    }
    if depth > MAX_DEPTH {
        return Err(format!("at most {MAX_DEPTH} levels"));
    }
    let shape = "an expression is {\"AND\": [...]}, {\"OR\": [...]}, {\"NOT\": {...}} or {\"path\": [...], \"op\": ..., \"value\": ...}";
    let fields = value.as_object().ok_or(shape)?;
    let group = |list: &Value, nodes: &mut usize| {
        list.as_array()
            .filter(|list| !list.is_empty())
            .ok_or("AND and OR take a list of at least one expression")?
            .iter()
            .map(|item| parse(item, depth + 1, nodes))
            .collect::<std::result::Result<Vec<_>, String>>()
    };
    if let (1, Some((key, inner))) = (fields.len(), fields.iter().next()) {
        match key.as_str() {
            "AND" => return Ok(Node::All(group(inner, nodes)?)),
            "OR" => return Ok(Node::Any(group(inner, nodes)?)),
            "NOT" => return Ok(Node::Not(Box::new(parse(inner, depth + 1, nodes)?))),
            _ => {}
        }
    }
    if fields
        .keys()
        .any(|key| !["path", "op", "value"].contains(&key.as_str()))
    {
        return Err(shape.into());
    }
    let path = fields
        .get("path")
        .and_then(Value::as_array)
        .filter(|path| (1..=MAX_PATH).contains(&path.len()))
        .and_then(|path| {
            path.iter()
                .map(|key| {
                    key.as_str()
                        .filter(|key| key.len() <= MAX_KEY_BYTES)
                        .map(str::to_string)
                })
                .collect::<Option<Vec<_>>>()
        })
        .ok_or("path is a list of 1 to 8 keys of at most 200 bytes")?;
    let op = fields
        .get("op")
        .and_then(Value::as_str)
        .and_then(Op::parse)
        .ok_or("op is exists, eq, ne, in, nin, gt, gte, lt, lte, contains or icontains")?;
    let value = fields.get("value");
    let value = match op {
        Op::Exists => match value {
            None => Value::Bool(true),
            Some(Value::Bool(on)) => Value::Bool(*on),
            Some(_) => return Err("exists takes true or false".into()),
        },
        Op::Eq | Op::Ne => value.cloned().ok_or("eq and ne take a value")?,
        Op::In | Op::Nin => value
            .filter(|value| {
                value.as_array().is_some_and(|list| {
                    (1..=MAX_VALUES).contains(&list.len())
                        && list.iter().all(|v| !v.is_array() && !v.is_object())
                })
            })
            .cloned()
            .ok_or("in and nin take a list of 1 to 100 texts, numbers, booleans or nulls")?,
        Op::Gt | Op::Gte | Op::Lt | Op::Lte => value
            .filter(|value| value.is_number() || value.is_string())
            .cloned()
            .ok_or("gt, gte, lt and lte take a number or a text")?,
        Op::Contains => value
            .filter(|value| !value.is_array() && !value.is_object())
            .cloned()
            .ok_or("contains takes a text, number, boolean or null")?,
        Op::Icontains => value
            .filter(|value| value.is_string())
            .cloned()
            .ok_or("icontains takes a text")?,
    };
    Ok(Node::Leaf { path, op, value })
}

/// Whole numbers, however they are written, compare as whole numbers, so
/// large ids stay apart. (A number with a fraction is small enough for the
/// comparison as floating-point numbers to be exact.)
fn numbers(a: &Number, b: &Number) -> Option<Ordering> {
    let whole = |n: &Number| {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.fract() == 0.0 && f.abs() < 1e30)
                    .map(|f| f as i128)
            })
    };
    match (whole(a), whole(b)) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

/// Equal values of one type; 1 and 1.0 are the same number, at any depth.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => numbers(a, b) == Some(Ordering::Equal),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        _ => a == b,
    }
}

fn order(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => numbers(a, b),
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

fn holds(node: &Node, metadata: &Value) -> bool {
    match node {
        Node::All(list) => list.iter().all(|node| holds(node, metadata)),
        Node::Any(list) => list.iter().any(|node| holds(node, metadata)),
        Node::Not(node) => !holds(node, metadata),
        Node::Leaf { path, op, value } => {
            let found = path
                .iter()
                .try_fold(metadata, |at, key| at.as_object()?.get(key));
            let Some(found) = found else {
                return matches!(op, Op::Ne | Op::Nin)
                    || (*op == Op::Exists && *value == Value::Bool(false));
            };
            let listed = || {
                value
                    .as_array()
                    .is_some_and(|list| list.iter().any(|v| same(found, v)))
            };
            match op {
                Op::Exists => *value == Value::Bool(true),
                Op::Eq => same(found, value),
                Op::Ne => !same(found, value),
                Op::In => listed(),
                Op::Nin => !listed(),
                Op::Gt => order(found, value) == Some(Ordering::Greater),
                Op::Gte => order(found, value).is_some_and(Ordering::is_ge),
                Op::Lt => order(found, value) == Some(Ordering::Less),
                Op::Lte => order(found, value).is_some_and(Ordering::is_le),
                Op::Contains => match (found, value) {
                    (Value::String(text), Value::String(part)) => text.contains(part.as_str()),
                    (Value::Array(list), value) => list.iter().any(|v| same(v, value)),
                    _ => false,
                },
                Op::Icontains => {
                    let part = value.as_str().unwrap_or_default().to_lowercase();
                    let within = |v: &Value| {
                        v.as_str()
                            .is_some_and(|text| text.to_lowercase().contains(&part))
                    };
                    match found {
                        Value::Array(list) => list
                            .iter()
                            .any(|v| v.as_str().is_some_and(|text| text.to_lowercase() == part)),
                        found => within(found),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn leaf(path: Value, op: &str, value: Value) -> Value {
        json!({"path":path,"op":op,"value":value})
    }
    fn keeps(expression: Value, metadata: &Value) -> bool {
        Condition::parse("where", &expression)
            .unwrap()
            .holds(metadata)
    }
    fn refused(expression: Value) -> String {
        Condition::parse("where", &expression).unwrap_err().message
    }

    #[test]
    fn leaves_compare_values_of_one_type() {
        let metadata = json!({"user_id":"ana","rank":2,"share":0.5,"done":true,"none":null,
            "id":9007199254740993_i64,"tags":["Red","blue",3],
            "metadata":{"topic":"Travel plans","a.b":"dotted"}});
        for (path, op, value, expected) in [
            (json!(["user_id"]), "eq", json!("ana"), true),
            (json!(["user_id"]), "eq", json!("Ana"), false),
            (json!(["rank"]), "eq", json!(2.0), true),
            (json!(["rank"]), "eq", json!("2"), false),
            (json!(["done"]), "eq", json!(1), false),
            (json!(["none"]), "eq", json!(null), true),
            // One apart, and equal as floating-point numbers.
            (json!(["id"]), "eq", json!(9007199254740992_i64), false),
            (json!(["id"]), "gt", json!(9007199254740992_i64), true),
            (json!(["id"]), "eq", json!(9007199254740992.0), false),
            (json!(["id"]), "gte", json!(9007199254740994.0), false),
            (json!(["id"]), "lt", json!(1e300), true),
            // The whole list is not one of the values.
            (json!(["tags"]), "in", json!(["blue"]), false),
            (json!(["user_id"]), "ne", json!("ana"), false),
            (json!(["user_id"]), "ne", json!("ben"), true),
            (json!(["user_id"]), "in", json!(["ben", "ana"]), true),
            (json!(["user_id"]), "nin", json!(["ben", "ana"]), false),
            (json!(["rank"]), "gt", json!(1.5), true),
            (json!(["rank"]), "gte", json!(2), true),
            (json!(["rank"]), "lt", json!(2), false),
            (json!(["share"]), "lte", json!(0.5), true),
            (json!(["user_id"]), "gt", json!("amy"), true),
            (json!(["rank"]), "gt", json!("1"), false),
            (json!(["rank"]), "lte", json!("1"), false),
            (json!(["tags"]), "contains", json!("blue"), true),
            (json!(["tags"]), "contains", json!("red"), false),
            (json!(["tags"]), "icontains", json!("red"), true),
            (json!(["tags"]), "contains", json!(3), true),
            (
                json!(["metadata", "topic"]),
                "contains",
                json!("plans"),
                true,
            ),
            (
                json!(["metadata", "topic"]),
                "contains",
                json!("PLANS"),
                false,
            ),
            (
                json!(["metadata", "topic"]),
                "icontains",
                json!("PLANS"),
                true,
            ),
            (json!(["metadata", "a.b"]), "eq", json!("dotted"), true),
            (json!(["rank"]), "contains", json!(2), false),
            (json!(["rank"]), "exists", json!(true), true),
            (json!(["none"]), "exists", json!(true), true),
            (json!(["rank"]), "exists", json!(false), false),
        ] {
            assert_eq!(
                keeps(leaf(path.clone(), op, value.clone()), &metadata),
                expected,
                "{path} {op} {value}"
            );
        }
    }

    #[test]
    fn a_missing_key_satisfies_only_the_negative_operators() {
        for metadata in [json!({}), json!(null), json!({"a":"text"})] {
            for (op, value, expected) in [
                ("eq", json!(null), false),
                ("ne", json!("x"), true),
                ("in", json!([null]), false),
                ("nin", json!(["x"]), true),
                ("gt", json!(0), false),
                ("gte", json!(0), false),
                ("lt", json!(0), false),
                ("lte", json!(0), false),
                ("contains", json!(""), false),
                ("icontains", json!(""), false),
                ("exists", json!(true), false),
                ("exists", json!(false), true),
            ] {
                let path = json!(["a", "b"]);
                assert_eq!(
                    keeps(leaf(path.clone(), op, value.clone()), &metadata),
                    expected,
                    "{op} {value} on {metadata}"
                );
                assert_eq!(
                    keeps(json!({"NOT":leaf(path, op, value)}), &metadata),
                    !expected
                );
            }
        }
    }

    #[test]
    fn groups_nest() {
        let ana = leaf(json!(["user"]), "eq", json!("ana"));
        let late = leaf(json!(["day"]), "gte", json!("2026-05-01"));
        let expression = json!({"AND":[ana,{"OR":[late,{"NOT":{"path":["day"],"op":"exists"}}]}]});
        assert!(keeps(expression.clone(), &json!({"user":"ana"})));
        assert!(keeps(
            expression.clone(),
            &json!({"user":"ana","day":"2026-05-02"})
        ));
        assert!(!keeps(
            expression.clone(),
            &json!({"user":"ana","day":"2026-04-30"})
        ));
        assert!(!keeps(expression, &json!({"user":"ben"})));
    }

    #[test]
    fn the_size_and_shape_are_bounded() {
        let ok = leaf(json!(["a"]), "eq", json!(1));
        for bad in [
            json!(null),
            json!([]),
            json!({}),
            json!({"AND":[]}),
            json!({"AND":{}}),
            json!({"and":[ok]}),
            json!({"AND":[ok],"OR":[ok]}),
            json!({"path":["a"],"op":"eq"}),
            json!({"path":"a","op":"eq","value":1}),
            json!({"path":[],"op":"eq","value":1}),
            json!({"path":[1],"op":"eq","value":1}),
            json!({"path":vec!["a"; MAX_PATH + 1],"op":"eq","value":1}),
            json!({"path":["k".repeat(201)],"op":"eq","value":1}),
            json!({"path":["a"],"op":"matches","value":"x"}),
            json!({"path":["a"],"op":"eq","value":1,"extra":1}),
            json!({"path":["a"],"op":"in","value":"x"}),
            json!({"path":["a"],"op":"in","value":[]}),
            json!({"path":["a"],"op":"in","value":[[1]]}),
            json!({"path":["a"],"op":"in","value":vec![1; MAX_VALUES + 1]}),
            json!({"path":["a"],"op":"gt","value":true}),
            json!({"path":["a"],"op":"icontains","value":1}),
            json!({"path":["a"],"op":"exists","value":"yes"}),
            json!({"path":["a"],"op":"eq","value":"x".repeat(MAX_BYTES)}),
        ] {
            assert!(refused(bad.clone()).starts_with("where: "), "{bad}");
        }
        let wide = |n: usize| json!({"OR":vec![ok.clone(); n]});
        assert!(Condition::parse("where", &wide(MAX_NODES - 1)).is_ok());
        assert!(refused(wide(MAX_NODES)).contains("64 expressions"));
        let deep = |n: usize| (1..n).fold(ok.clone(), |inner, _| json!({"NOT":inner}));
        assert!(Condition::parse("where", &deep(MAX_DEPTH)).is_ok());
        assert!(refused(deep(MAX_DEPTH + 1)).contains("8 levels"));
    }
}
