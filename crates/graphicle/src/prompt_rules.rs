//! Rules a model task can add to its instructions, off unless asked for
//! (`prompt_rules: "v2"`): whether they help depends on the model that reads
//! them, and that has not been measured. `tests/fixtures/prompt_rules.json`
//! holds a pair of inputs for each, one the rule is for and one it must leave
//! alone.
//!
//! The refresh rule is an instruction at the end of the task rather than in
//! the system prompt, and leaves dated history as it is: Hindsight
//! (vectorize-io/hindsight 0433604c1, "delta refresh fixes a changed value
//! everywhere on the page", MIT) reports that the same rule in its system
//! prompt did not help and made one model rewrite statements nothing had
//! refuted. The wording here is our own.
use crate::{Error, Result};
use serde_json::Value;

/// The one set of rules there is.
pub const V2: &str = "v2";

/// Interpretation of claims (`extract`, `interpretation.prepare`).
const CLAIMS: &str = "Progress on a task, a meeting or one finished step does not contradict or replace a role, a responsibility or a standing preference: record it as an event of its own (ADD). SUPERSEDE a role only when the text says that it passed to someone else or ended. A plan, an offer or an intention holds from when it was stated: when its source has a recorded_at, valid_at is that time with time_basis source_relative, and the planned date stays in the statement.";
/// Observer notes.
const NOTES: &str = "Write each note in the language the session is written in, and keep names, terms and quotes as they are written there. A session in several languages gets each note in the language of the lines it is about.";
/// The last thing a refresh reads.
const REFRESH: &str = "Before you answer, read the document again from its first block to its last. For each block that still states as current a value your operations change, or says that no such change happened, add an operation that corrects only that part. Leave what is written as history, with its date, and every statement the sources do not contradict as they are.";

/// Whether `args` asks for the rules.
pub fn on(args: &Value) -> Result<bool> {
    match args.get("prompt_rules") {
        None | Some(Value::Null) => Ok(false),
        Some(value) if value == V2 => Ok(true),
        Some(_) => Err(Error::bad("prompt_rules must be \"v2\"")),
    }
}

fn with(args: &Value, instructions: &str, rules: &str) -> Result<String> {
    Ok(if on(args)? {
        format!("{instructions}\n{rules}")
    } else {
        instructions.to_string()
    })
}

pub fn claims(args: &Value, instructions: &str) -> Result<String> {
    with(args, instructions, CLAIMS)
}

pub fn notes(args: &Value, instructions: &str) -> Result<String> {
    with(args, instructions, NOTES)
}

/// `context`, what a refresh reads, with the rule as its last field.
pub fn refresh(args: &Value, context: &mut Value) -> Result<()> {
    if on(args)? {
        context["last_step"] = Value::from(REFRESH);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_rules_are_off_unless_asked_for() {
        let mut context = json!({"document":{}});
        for off in [json!({}), json!({"prompt_rules":null})] {
            assert_eq!(claims(&off, "Base.").unwrap(), "Base.");
            assert_eq!(notes(&off, "Base.").unwrap(), "Base.");
            refresh(&off, &mut context).unwrap();
            assert_eq!(context, json!({"document":{}}));
        }
        let v2 = json!({"prompt_rules":"v2"});
        assert_eq!(claims(&v2, "Base.").unwrap(), format!("Base.\n{CLAIMS}"));
        assert_eq!(notes(&v2, "Base.").unwrap(), format!("Base.\n{NOTES}"));
        refresh(&v2, &mut context).unwrap();
        assert_eq!(context["last_step"], REFRESH);
        assert!(on(&json!({"prompt_rules":"v3"})).is_err());
        assert!(on(&json!({"prompt_rules":true})).is_err());
    }

    /// The pairs are ready to be run: every rule has one it is for and one it
    /// must leave alone, and what each expects can be checked in its own text.
    #[test]
    fn every_rule_has_a_pair_of_inputs() {
        let pairs: Value =
            serde_json::from_str(include_str!("../tests/fixtures/prompt_rules.json")).unwrap();
        let mut seen = std::collections::BTreeMap::new();
        for case in pairs["cases"].as_array().unwrap() {
            let text = case["source"]["text"].as_str().unwrap();
            for quote in case["expect"]["quotes"].as_array().into_iter().flatten() {
                assert!(text.contains(quote.as_str().unwrap()), "{case}");
            }
            assert!(
                case["expect"]["checks"]
                    .as_array()
                    .is_some_and(|checks| !checks.is_empty()),
                "{case}"
            );
            let roles: &mut Vec<String> = seen
                .entry(case["rule"].as_str().unwrap().to_string())
                .or_default();
            roles.push(case["role"].as_str().unwrap().to_string());
        }
        assert_eq!(
            seen.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "language_of_the_source",
                "old_value_everywhere",
                "plan_from_when_stated",
                "progress_is_not_a_role"
            ]
        );
        for (rule, roles) in seen {
            for role in ["applies", "leave_alone"] {
                assert!(roles.iter().any(|r| r == role), "{rule}: {role}");
            }
        }
    }
}
