//! Graphiti's interval contradiction rule, with explicit clocks and immutable input.
//! Semantic contradiction is supplied by the caller; dates alone never imply it.
//!
//! Portions adapted from Graphiti (<https://github.com/getzep/graphiti>), Copyright 2024, Zep Software, Inc., Apache-2.0; changes are described in NOTICE.md.
use crate::{Result, string};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Value, json};

pub fn instant(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|x| x.with_timezone(&Utc))
        .map_err(|_| "Use an RFC3339 timestamp with an explicit UTC offset".into())
}
fn optional(value: &Value, name: &str) -> Result<Option<DateTime<Utc>>> {
    match value.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(x)) => instant(x).map(Some),
        _ => Err(crate::Error::invalid(format!("Invalid timestamp: {name}"))),
    }
}
type Interval = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);
fn interval(value: &Value) -> Result<Interval> {
    let start = optional(value, "valid_at")?;
    let end = optional(value, "invalid_at")?;
    if start.zip(end).is_some_and(|(a, b)| b < a) {
        return Err("An invalidation cannot precede its event's valid time".into());
    }
    Ok((start, end))
}

pub fn contradictions(request: &Value) -> Result<Value> {
    let new = request
        .get("resolved_edge")
        .ok_or("Expected resolved edge")?;
    let old = request
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or("Expected candidate edges")?;
    if old.len() > 5000 {
        return Err("Too many temporal candidates".into());
    }
    let scope = string(request, "scope")?;
    let at = string(request, "recorded_at")?;
    instant(at)?;
    if string(new, "scope")? != scope {
        return Err("Resolved edge scope mismatch".into());
    }
    let (new_start, new_end) = interval(new)?;
    let mut changes = Vec::new();
    let mut unresolved = Vec::new();
    for edge in old {
        if string(edge, "scope")? != scope {
            return Err("Candidate edge scope mismatch".into());
        }
        let id = string(edge, "id")?;
        let (start, end) = interval(edge)?;
        if end.zip(new_start).is_some_and(|(a, b)| a <= b)
            || start.zip(new_end).is_some_and(|(a, b)| b <= a)
        {
            continue;
        }
        if start.zip(new_start).is_some_and(|(a, b)| a < b) {
            let mut updated = edge.clone();
            updated["invalid_at"] = new["valid_at"].clone();
            if updated.get("expired_at").is_none_or(Value::is_null) {
                updated["expired_at"] = json!(at);
            } else {
                optional(&updated, "expired_at")?;
            }
            changes.push(updated);
        } else {
            unresolved.push(json!({"id":id,"reason":"unknown_or_nonincreasing_event_time"}));
        }
    }
    Ok(json!({"invalidated_edges":changes,"unresolved":unresolved,
        "semantic_contradiction_checked":false,"automatic_commit":false}))
}

/// Knowledge-time selection is distinct from event-time filtering. Unknown
/// event dates remain unknown instead of borrowing the ingestion timestamp.
pub fn history(request: &Value) -> Result<Value> {
    let records = request
        .get("records")
        .and_then(Value::as_array)
        .ok_or("Expected history records")?;
    if records.len() > 20000 {
        return Err("History limit exceeded".into());
    }
    let as_of = instant(string(request, "known_at")?)?;
    let event_at = optional(request, "event_at")?;
    let mut versions = std::collections::BTreeMap::<String, (DateTime<Utc>, u64, Value)>::new();
    for record in records {
        let id = string(record, "id")?;
        let stamp = instant(string(record, "recorded_at")?)?;
        if stamp > as_of {
            continue;
        }
        let revision = crate::number(record, "revision")? as u64;
        if versions
            .get(id)
            .is_none_or(|(old, rev, _)| (stamp, revision) > (*old, *rev))
        {
            versions.insert(id.into(), (stamp, revision, record.clone()));
        }
    }
    let mut current = Vec::new();
    let mut unknown = Vec::new();
    for (_, (_, _, record)) in versions {
        if record
            .get("state")
            .and_then(Value::as_str)
            .is_some_and(|x| x != "reviewed")
        {
            continue;
        }
        if let Some(when) = event_at {
            let (start, end) = interval(&record)?;
            if start.is_none() {
                unknown.push(record);
                continue;
            }
            if start.is_some_and(|x| x > when) || end.is_some_and(|x| x <= when) {
                continue;
            }
        }
        current.push(record);
    }
    Ok(
        json!({"records":current,"unknown_event_time":unknown,"known_at":request["known_at"],
        "event_at":request.get("event_at"),"current_source_validity_not_implied":true}),
    )
}

/// A date written at the start of a value: `2023/05/20 (Sat) 02:21`,
/// `2023-05-20T10:00:00Z` or `2023-05-20`. Only reads a written date; never
/// invents a time or a zone.
pub fn leading_date(value: &str) -> Option<NaiveDate> {
    use std::sync::OnceLock;
    static DATE: OnceLock<regex::Regex> = OnceLock::new();
    let date = DATE.get_or_init(|| {
        regex::Regex::new(r"^\s*(\d{4})[-/](\d{1,2})[-/](\d{1,2})(?:\D|$)").unwrap()
    });
    let found = date.captures(value)?;
    NaiveDate::from_ymd_opt(
        found[1].parse().ok()?,
        found[2].parse().ok()?,
        found[3].parse().ok()?,
    )
}

/// The moment a value starting with a written date names, for ordering:
/// `2024-05-01`, `2024/05/01`, `2023/05/20 (Sat) 02:21`, `2024-05-01 10:00`,
/// `2024-05-01T10:00:00` with or without fractions, ` UTC`, `Z` or an offset.
/// An offset is applied (the result is UTC); a time without one stays as
/// written, and a date without a time is its midnight. `None` when anything
/// else follows, so a sentence that opens with a date gives nothing.
pub fn written_time(value: &str) -> Option<chrono::NaiveDateTime> {
    use std::sync::OnceLock;
    static FORM: OnceLock<regex::Regex> = OnceLock::new();
    let value = value.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(value) {
        return Some(at.naive_utc());
    }
    let form = FORM.get_or_init(|| {
        regex::Regex::new(
            r"^\d{4}[-/]\d{1,2}[-/]\d{1,2}(?: \([A-Za-z]{3,9}\))?(?:[T ](\d{1,2}:\d{2}(?::\d{2}(?:\.\d{1,9})?)?)(?: ?(?:UTC|Z)| ?([+-]\d{2}):?(\d{2}))?)?$",
        )
        .unwrap()
    });
    let found = form.captures(value)?;
    let date = leading_date(value)?;
    let time = match found.get(1) {
        None => chrono::NaiveTime::MIN,
        Some(time) => ["%H:%M", "%H:%M:%S%.f"]
            .iter()
            .find_map(|form| chrono::NaiveTime::parse_from_str(time.as_str(), form).ok())?,
    };
    let at = date.and_time(time);
    let (Some(hours), Some(minutes)) = (found.get(2), found.get(3)) else {
        return Some(at);
    };
    let sign = if hours.as_str().starts_with('-') {
        -1
    } else {
        1
    };
    let hours: i64 = hours.as_str()[1..].parse().ok()?;
    let minutes: i64 = minutes.as_str().parse().ok()?;
    at.checked_sub_signed(Duration::minutes(sign * (60 * hours + minutes)))
}

/// The date a source was written: its recorded clock, else the date line an
/// original header states (`Conversation date: …`, `Recorded: …`, `Date: …`).
pub fn source_date(recorded_at: Option<&str>, content: &str) -> Option<NaiveDate> {
    if let Some(date) = recorded_at.and_then(leading_date) {
        return Some(date);
    }
    let first = content.lines().next()?;
    ["Conversation date:", "Recorded:", "Date:"]
        .iter()
        .find_map(|label| first.strip_prefix(label))
        .and_then(leading_date)
}

/// Whether `before` ends in a word that turns the next date into a bound
/// ("before today", "as of today") rather than the day asked about.
fn until_now(before: &str) -> bool {
    let words: Vec<String> = before
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .rev()
        .take(2)
        .map(str::to_lowercase)
        .collect();
    match words.as_slice() {
        [last, ..] if ["before", "until", "till", "through"].contains(&last.as_str()) => true,
        [last, prior] => {
            matches!(
                (prior.as_str(), last.as_str()),
                ("up", "to") | ("prior", "to") | ("as", "of")
            )
        }
        _ => false,
    }
}

/// The period a question asks about, resolved against the date it was asked:
/// `(first day, last day, rule)`, both days included; `None` when the question
/// names no period. English rules adapted from Hindsight's period extraction
/// (vectorize-io/hindsight@eb021da3,
/// `hindsight_api/engine/temporal_periods.py:_extract_non_chinese_period`, MIT)
/// with explicit counts ("two weeks ago", "the past 3 months"), weekdays and
/// months without a year added in place of its dateparser fallback. A period
/// only selects what to read first; it never filters sources or dates facts.
pub fn window(question: &str, asked: NaiveDate) -> Option<(NaiveDate, NaiveDate, &'static str)> {
    named(question, asked)
        .into_iter()
        .next()
        .map(|found| (found.start, found.end, found.rule))
}

/// A period a question names: where it stands in the text (bytes), its first
/// and last day and the rule that read it.
#[derive(Clone, Debug)]
struct Named {
    at: usize,
    to: usize,
    start: NaiveDate,
    end: NaiveDate,
    rule: &'static str,
}

/// Every period [`window`]'s rules read in a question, in rule order.
fn named(question: &str, asked: NaiveDate) -> Vec<Named> {
    use chrono::{Datelike, Months};
    use std::sync::OnceLock;
    static RULES: OnceLock<Vec<(&'static str, regex::Regex)>> = OnceLock::new();
    const COUNT: &str =
        r"(\d{1,3}|a|an|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)";
    const MONTHS: &str =
        "january|february|march|april|may|june|july|august|september|october|november|december";
    const WEEKDAYS: &str = "monday|tuesday|wednesday|thursday|friday|saturday|sunday";
    let rules = RULES.get_or_init(|| {
        [
            (
                "count_ago",
                format!(r"\b{COUNT}\s+(day|week|month|year)s?\s+ago\b"),
            ),
            (
                "past_count",
                format!(r"\b(?:past|last|previous)\s+{COUNT}\s+(day|week|month|year)s?\b"),
            ),
            (
                "couple_ago",
                r"\b(?:a\s+)?couple\s+(?:of\s+)?(day|week|month)s?\s+ago\b".to_string(),
            ),
            (
                "few_ago",
                r"\b(?:a\s+)?few\s+(day|week|month)s?\s+ago\b".to_string(),
            ),
            ("yesterday", r"\byesterday\b".to_string()),
            ("today", r"\b(?:today|tonight|this\s+morning)\b".to_string()),
            ("last_weekend", r"\blast\s+weekend\b".to_string()),
            ("last_weekday", format!(r"\blast\s+({WEEKDAYS})\b")),
            (
                "past_unit",
                r"\b(?:the\s+)?past\s+(week|month|year)\b".to_string(),
            ),
            ("last_unit", r"\blast\s+(week|month|year)\b".to_string()),
            ("this_unit", r"\bthis\s+(week|month|year)\b".to_string()),
            ("month_year", format!(r"\b({MONTHS})\s+(\d{{4}})\b")),
            (
                "in_month",
                format!(r"\b(?:in|during|throughout)\s+(?:early\s+|late\s+|mid-?)?({MONTHS})\b"),
            ),
            (
                "in_year",
                r"\b(?:in|during|throughout)\s+(\d{4})\b".to_string(),
            ),
        ]
        .into_iter()
        .map(|(name, pattern)| (name, regex::Regex::new(&format!("(?i){pattern}")).unwrap()))
        .collect()
    });
    let days = |n: i64| asked.checked_sub_signed(Duration::days(n));
    let count = |word: &str| -> Option<i64> {
        let word = word.to_lowercase();
        let words = [
            "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
            "eleven", "twelve",
        ];
        match word.as_str() {
            "a" | "an" => Some(1),
            _ => word
                .parse()
                .ok()
                .or_else(|| words.iter().position(|w| *w == word).map(|i| i as i64 + 1)),
        }
    };
    let span = |unit: &str| match unit.to_lowercase().as_str() {
        "day" => 1,
        "week" => 7,
        "month" => 30,
        _ => 365,
    };
    let month_number = |name: &str| {
        MONTHS
            .split('|')
            .position(|m| m.eq_ignore_ascii_case(name))
            .map(|i| i as u32 + 1)
    };
    let month_range = |year: i32, month: u32| {
        let first = NaiveDate::from_ymd_opt(year, month, 1)?;
        Some((first, first.checked_add_months(Months::new(1))?.pred_opt()?))
    };
    let evaluate = |name: &str, found: &regex::Captures<'_>| -> Option<(NaiveDate, NaiveDate)> {
        match name {
            "count_ago" => {
                let (n, unit) = (count(&found[1])?, span(&found[2]));
                // A tolerance around the named day: people round these.
                let slack = match unit {
                    1 => 1,
                    7 => 3,
                    30 => 15,
                    _ => 60,
                };
                (n > 0 && n <= 400).then_some(())?;
                Some((days(n * unit + slack)?, days((n * unit - slack).max(0))?))
            }
            "past_count" => {
                let n = count(&found[1])?;
                (n > 0 && n <= 400).then_some(())?;
                Some((days(n * span(&found[2]))?, asked))
            }
            "couple_ago" => match span(&found[1]) {
                1 => Some((days(3)?, days(1)?)),
                7 => Some((days(21)?, days(7)?)),
                _ => Some((days(90)?, days(30)?)),
            },
            "few_ago" => match span(&found[1]) {
                1 => Some((days(5)?, days(2)?)),
                7 => Some((days(35)?, days(14)?)),
                _ => Some((days(150)?, days(60)?)),
            },
            "yesterday" => Some((days(1)?, days(1)?)),
            // "Before today" or "as of today" bounds a span; it names no day.
            "today" if until_now(&question[..found.get(0)?.start()]) => None,
            "today" => Some((asked, asked)),
            "last_weekend" => {
                // Hindsight: on a weekend day, the weekend in progress is not "last".
                let mut back = (asked.weekday().num_days_from_monday() as i64 + 2) % 7;
                if back <= 1 {
                    back += 7;
                }
                let saturday = days(back)?;
                Some((saturday, saturday.succ_opt()?))
            }
            "last_weekday" => {
                let target = WEEKDAYS
                    .split('|')
                    .position(|d| d.eq_ignore_ascii_case(&found[1]))?
                    as i64;
                let today = asked.weekday().num_days_from_monday() as i64;
                let back = match (today - target).rem_euclid(7) {
                    0 => 7,
                    n => n,
                };
                let day = days(back)?;
                Some((day, day))
            }
            "past_unit" => Some((days(span(&found[1]))?, asked)),
            "last_unit" => match found[1].to_lowercase().as_str() {
                "week" => {
                    let start = days(asked.weekday().num_days_from_monday() as i64 + 7)?;
                    Some((start, start.checked_add_signed(Duration::days(6))?))
                }
                "month" => {
                    let first = NaiveDate::from_ymd_opt(asked.year(), asked.month(), 1)?;
                    let end = first.pred_opt()?;
                    Some((NaiveDate::from_ymd_opt(end.year(), end.month(), 1)?, end))
                }
                _ => Some((
                    NaiveDate::from_ymd_opt(asked.year() - 1, 1, 1)?,
                    NaiveDate::from_ymd_opt(asked.year() - 1, 12, 31)?,
                )),
            },
            "this_unit" => match found[1].to_lowercase().as_str() {
                "week" => Some((days(asked.weekday().num_days_from_monday() as i64)?, asked)),
                "month" => Some((
                    NaiveDate::from_ymd_opt(asked.year(), asked.month(), 1)?,
                    asked,
                )),
                _ => Some((NaiveDate::from_ymd_opt(asked.year(), 1, 1)?, asked)),
            },
            "month_year" => {
                // "13 July 2023" is a day, not the month (as upstream).
                let before = question[..found.get(0)?.start()].trim_end();
                if before.ends_with(|c: char| c.is_ascii_digit()) {
                    return None;
                }
                month_range(found[2].parse().ok()?, month_number(&found[1])?)
            }
            "in_month" => {
                let month = month_number(&found[1])?;
                // The latest such month not after the question.
                let year = if month <= asked.month() {
                    asked.year()
                } else {
                    asked.year() - 1
                };
                month_range(year, month)
            }
            "in_year" => {
                let year: i32 = found[1].parse().ok()?;
                // Only years near the question are years (Hindsight #3250).
                if !(asked.year() - 120..=asked.year() + 20).contains(&year) {
                    return None;
                }
                month_range(year, 1)
                    .and_then(|(first, _)| Some((first, NaiveDate::from_ymd_opt(year, 12, 31)?)))
            }
            _ => None,
        }
    };
    let mut periods = Vec::new();
    for (name, rule) in rules {
        for found in rule.captures_iter(question) {
            if let Some((start, end)) = evaluate(name, &found)
                && start <= end
                && let Some(whole) = found.get(0)
            {
                // "In 2023": the year alone, so that a longer date written
                // there ("in 2023-03") is not taken for a shorter one.
                let at = match *name {
                    "in_month" | "in_year" => found.get(1).map_or(whole.start(), |m| m.start()),
                    _ => whole.start(),
                };
                periods.push(Named {
                    at,
                    to: whole.end(),
                    start,
                    end,
                    rule: name,
                });
            }
        }
    }
    periods
}

/// The first day of a period with no named start ("before March").
pub fn open_start() -> NaiveDate {
    NaiveDate::from_ymd_opt(1, 1, 1).expect("a valid date")
}

/// [`window`] with the ways to write a date it leaves out (`temporal.window`
/// with `"dates": true`): written days (`12 March`, `March 12th, 2026`,
/// `2026-03-12`), days of the week, quarters, "the day before yesterday",
/// and spans between two dates or open on one side (`since`, `after`,
/// `before`, `until`). A day, weekday or quarter without a year is the latest
/// one not after the question. Of several periods the first in the text
/// counts, a span before a single one. English only.
pub fn dated_window(
    question: &str,
    asked: NaiveDate,
) -> Option<(NaiveDate, NaiveDate, &'static str)> {
    use std::sync::OnceLock;
    static BEFORE: OnceLock<regex::Regex> = OnceLock::new();
    static SPAN: OnceLock<regex::Regex> = OnceLock::new();
    static ONWARDS: OnceLock<regex::Regex> = OnceLock::new();
    static SIDES: OnceLock<regex::Regex> = OnceLock::new();
    let sides = SIDES.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^,?\s*(?:(?:and|but)\s+)?(before|prior\s+to|until|till|up\s+to)\s+(?:the\s+)?$",
        )
        .unwrap()
    });
    let before = BEFORE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(\b(?:\d+|an?|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|few|several|many|couple\s+of)\s+(?:days?|weeks?|months?|years?)\s+)?\b(since|before|prior\s+to|after|until|till|up\s+to|by|as\s+of|through|from|between)\s+(?:the\s+|early\s+|late\s+|mid[- ]?)*$",
        )
        .unwrap()
    });
    let span = SPAN.get_or_init(|| {
        regex::Regex::new(r"(?i)^\s*(?:to|until|till|through|and|-|\u{2013})\s*(?:the\s+)?$")
            .unwrap()
    });
    let onwards = ONWARDS.get_or_init(|| {
        regex::Regex::new(r"(?i)^\s*(?:on(?:wards?)?\s*(?:[,.?!;]|$)|onwards?\b)").unwrap()
    });
    // The longest reading of each place: "the day before yesterday", not the
    // "yesterday" in it.
    let mut found = written(question, asked);
    found.extend(named(question, asked));
    found.sort_by_key(|one| (std::cmp::Reverse(one.to - one.at), one.at));
    let mut kept: Vec<Named> = Vec::new();
    for one in found {
        if kept.iter().all(|k| one.to <= k.at || k.to <= one.at) {
            kept.push(one);
        }
    }
    kept.sort_by_key(|one| one.at);
    let bound = |one: &Named| {
        before.captures(&question[..one.at]).map(|c| {
            let word = c[2].split_whitespace().collect::<Vec<_>>().join(" ");
            (word.to_lowercase(), c.get(1).is_some())
        })
    };
    // The start of a span that ends with `b`: a day, month or weekday without
    // a year is the latest one not after that end ("between February and
    // November 2024", "from Friday to Monday").
    let opening = |a: &Named, b: &Named| -> NaiveDate {
        use chrono::Datelike;
        let text = question[a.at..a.to].trim_end_matches('.').as_bytes();
        let dated = text.len() >= 4 && {
            let last = &text[text.len() - 4..];
            last.iter().all(u8::is_ascii_digit) || last.eq_ignore_ascii_case(b"year")
        };
        match a.rule {
            "bound_month" | "in_month" | "month_day" | "day_month" if !dated => (0..=8)
                .filter_map(|n| a.start.with_year(b.end.year() - n))
                .find(|start| *start <= b.end)
                .unwrap_or(a.start),
            "weekday" => {
                let days = (b.end - a.start).num_days().rem_euclid(7);
                b.end
                    .checked_sub_signed(Duration::days(days))
                    .unwrap_or(a.start)
            }
            _ => a.start,
        }
    };
    for pair in kept.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let Some((word, false)) = bound(a) else {
            continue;
        };
        let between = &question[a.to..b.at];
        // "from A to B", "between A and B", and "after A and before B".
        let period = match word.as_str() {
            "from" | "between" if span.is_match(between) => Some((opening(a, b), b.end)),
            "since" | "after" => sides.captures(between).and_then(|c| {
                let start = opening(a, b);
                let start = if word == "since" {
                    start
                } else {
                    start
                        .checked_add_signed(a.end - a.start)
                        .and_then(|last| last.succ_opt())?
                };
                let before = c[1].to_lowercase();
                let end = if before.starts_with("before") || before.starts_with("prior") {
                    b.start.pred_opt()?
                } else {
                    b.end
                };
                Some((start, end))
            }),
            _ => None,
        };
        if let Some((start, end)) = period.filter(|(start, end)| start <= end) {
            return Some((start, end, "between"));
        }
    }
    kept.iter().find_map(|one| {
        let period = match bound(one) {
            None => (one.start, one.end, one.rule),
            Some((word, counted)) => match word.as_str() {
                "since" => (one.start, asked, "since"),
                // "Two weeks before March 5" and "how many days after ..."
                // measure from the date; they do not ask about a side of it.
                "before" | "prior to" | "after" if counted => return None,
                "before" | "prior to" => (open_start(), one.start.pred_opt()?, "before"),
                "after" => (one.end.succ_opt()?, asked, "after"),
                "from" if onwards.is_match(&question[one.to..]) => (one.start, asked, "since"),
                "from" | "between" => (one.start, one.end, one.rule),
                _ => (open_start(), one.end, "until"),
            },
        };
        (period.0 <= period.1).then_some(period)
    })
}

/// The written dates, weekdays and quarters of a question, for
/// [`dated_window`].
fn written(question: &str, asked: NaiveDate) -> Vec<Named> {
    use chrono::Datelike;
    use std::sync::OnceLock;
    static RULES: OnceLock<Vec<(&'static str, regex::Regex)>> = OnceLock::new();
    const MONTH: &str = "jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sept?(?:ember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?";
    const DAY: &str = r"(\d{1,2})(?:st|nd|rd|th)?";
    const YEAR: &str = r"(\d{4}|(?:of\s+)?(?:last|this)\s+year)";
    const WEEKDAY: &str = "monday|tuesday|wednesday|thursday|friday|saturday|sunday";
    const TO: &str = r"\s*(?:-|\u{2013}|to|through|until)\s*";
    let rules = RULES.get_or_init(|| {
        [
            (
                "day_before_yesterday",
                r"\b(?:the\s+)?day\s+before\s+yesterday\b".to_string(),
            ),
            (
                "iso_day",
                r"\b(\d{4})[-/](\d{1,2})[-/](\d{1,2})(?:\b|T)".to_string(),
            ),
            ("iso_month", r"\b(\d{4})-(\d{2})\b".to_string()),
            (
                "numeric_day",
                r"\b(\d{1,2})[/.](\d{1,2})[/.](\d{4})\b".to_string(),
            ),
            // Month, day, and a second day or a year.
            (
                "month_days",
                format!(r"\b({MONTH})\.?\s+{DAY}{TO}{DAY}(?:,?\s+(\d{{4}}))?\b"),
            ),
            (
                "days_month",
                format!(r"\b{DAY}{TO}{DAY}\s+(?:of\s+)?({MONTH})\b\.?(?:,?\s+(\d{{4}})\b)?"),
            ),
            (
                "month_day",
                format!(r"\b({MONTH})\.?\s+(?:the\s+)?{DAY}\b(?:,?\s+{YEAR}\b)?"),
            ),
            (
                "day_month",
                format!(r"\b{DAY}\s+(?:of\s+)?({MONTH})\b\.?(?:,?\s+{YEAR}\b)?"),
            ),
            (
                "short_month_year",
                format!(r"\b({MONTH})\.?,?\s+(\d{{4}})\b"),
            ),
            (
                "month_of_year",
                format!(r"\b({MONTH})\s+(?:of\s+)?(last|this)\s+year\b"),
            ),
            (
                "bound_month",
                format!(
                    r"\b(?:since|before|prior\s+to|after|until|till|up\s+to|by|as\s+of|through|from|between|and|to|last|this)\s+(?:early\s+|late\s+|mid[- ]?)?({MONTH})\b"
                ),
            ),
            (
                "bound_year",
                r"\b(?:since|before|prior\s+to|after|until|till|up\s+to|by|as\s+of|through|from|between|and|to)\s+((?:19|20)\d{2})\b".to_string(),
            ),
            (
                "weekday_last_week",
                format!(r"\b({WEEKDAY})\s+(?:of\s+)?last\s+week\b|\blast\s+week\s+(?:on\s+)?({WEEKDAY})\b"),
            ),
            (
                "weekday",
                format!(r"\b(?:(every|each|other|next|coming|this|last|past|previous)\s+)?({WEEKDAY})\b"),
            ),
            (
                "the_weekend",
                r"\b(?:over|during|on|at)\s+the\s+weekend\b".to_string(),
            ),
            (
                "before_last",
                r"\b(?:the\s+)?(week|weekend)\s+before\s+last\b".to_string(),
            ),
            ("last_night", r"\blast\s+night\b".to_string()),
            (
                "quarter",
                r"\bq([1-4])\b(?:\s*(?:of\s+|,\s*|/\s*)?(\d{4}|last\s+year|this\s+year)\b)?".to_string(),
            ),
            ("year_quarter", r"\b(\d{4})[\s-]*q([1-4])\b".to_string()),
            (
                "quarter_of",
                r"\b(first|1st|second|2nd|third|3rd|fourth|4th|last|final)\s+quarter\s+of\s+(\d{4}|last\s+year|this\s+year|the\s+year)\b".to_string(),
            ),
            (
                "this_quarter",
                r"\b(last|previous|this|current)\s+quarter\b".to_string(),
            ),
        ]
        .into_iter()
        .map(|(name, pattern)| (name, regex::Regex::new(&format!("(?i){pattern}")).unwrap()))
        .collect()
    });
    let day = NaiveDate::from_ymd_opt;
    let back = |n: i64| asked.checked_sub_signed(Duration::days(n));
    let month_of = |name: &str| {
        const SHORT: &str = "janfebmaraprmayjunjulaugsepoctnovdec";
        let short: String = name.chars().take(3).collect::<String>().to_lowercase();
        SHORT.find(&short).map(|at| at as u32 / 3 + 1)
    };
    static OPENED: OnceLock<regex::Regex> = OnceLock::new();
    let opened = OPENED.get_or_init(|| {
        regex::Regex::new(&format!(r"(?i)(?:\b(?:{MONTH})\.?|\d(?:st|nd|rd|th)?)\s+$")).unwrap()
    });
    // "And may I ..." and "to march north" name no month, unless it is
    // written with a capital or nothing follows it.
    let verb = |month: regex::Match<'_>| {
        matches!(month.as_str(), "may" | "march")
            && question[month.end()..]
                .trim_start()
                .starts_with(char::is_alphabetic)
    };
    let near = |year: i32| (asked.year() - 120..=asked.year() + 20).contains(&year);
    // The year written, else the latest that puts the day not after `asked`
    // (29 February goes back to a leap year).
    let dated = |year: Option<&str>, month: u32, number: u32| -> Option<NaiveDate> {
        match year {
            Some(year) => {
                let words = year.to_lowercase();
                let year = if words.contains("last") {
                    asked.year() - 1
                } else if words.contains("this") {
                    asked.year()
                } else {
                    words.parse().ok().filter(|y| near(*y))?
                };
                day(year, month, number)
            }
            None => (0..=8)
                .filter_map(|n| day(asked.year() - n, month, number))
                .find(|date| *date <= asked),
        }
    };
    let whole_month = |year: i32, month: u32| -> Option<(NaiveDate, NaiveDate)> {
        let (next_year, next) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        Some((day(year, month, 1)?, day(next_year, next, 1)?.pred_opt()?))
    };
    let latest_month = |month: u32| asked.year() - i32::from(month > asked.month());
    let quarter = |year: i32, n: u32| -> Option<(NaiveDate, NaiveDate)> {
        Some((day(year, 3 * n - 2, 1)?, whole_month(year, 3 * n)?.1))
    };
    let year_of = |words: &str| -> Option<i32> {
        match words.split_whitespace().next()?.to_lowercase().as_str() {
            "last" => Some(asked.year() - 1),
            "this" | "the" => Some(asked.year()),
            year => year.parse().ok().filter(|y| near(*y)),
        }
    };
    let weekday_of = |name: &str| {
        WEEKDAY
            .split('|')
            .position(|d| d.eq_ignore_ascii_case(name))
            .map(|i| i as i64)
    };
    let today = asked.weekday().num_days_from_monday() as i64;
    let evaluate = |name: &str, c: &regex::Captures<'_>| -> Option<(NaiveDate, NaiveDate)> {
        let text = |i: usize| c.get(i).map(|m| m.as_str());
        let number = |i: usize| text(i)?.parse::<u32>().ok();
        let one = |date: NaiveDate| (date, date);
        match name {
            "day_before_yesterday" => back(2).map(one),
            "last_night" => back(1).map(one),
            "before_last" => {
                let monday = back(today + 14)?;
                let days = |n| monday.checked_add_signed(Duration::days(n));
                if text(1)?.eq_ignore_ascii_case("week") {
                    Some((monday, days(6)?))
                } else {
                    // On a weekend, the one in progress is not "last".
                    let saturday = back((today + 2) % 7 + if today >= 5 { 14 } else { 7 })?;
                    Some((saturday, saturday.succ_opt()?))
                }
            }
            "iso_day" => dated(text(1), number(2)?, number(3)?).map(one),
            "iso_month" => {
                let year = text(1)?.parse().ok().filter(|y| near(*y))?;
                // The start of a longer number with dashes is not a month.
                let rest = &question[c.get(0)?.end()..];
                (!rest.starts_with('-')).then(|| whole_month(year, number(2)?))?
            }
            "numeric_day" => {
                // Day and month are told apart only when one is past 12.
                let (a, b) = (number(1)?, number(2)?);
                match (a > 12, b > 12) {
                    (true, false) => dated(text(3), b, a).map(one),
                    (false, true) => dated(text(3), a, b).map(one),
                    _ if a == b => dated(text(3), a, b).map(one),
                    _ => None,
                }
            }
            "month_days" => {
                let month = month_of(text(1)?)?;
                let last = dated(text(4), month, number(3)?)?;
                Some((day(last.year(), month, number(2)?)?, last))
            }
            "days_month" => {
                let month = month_of(text(3)?)?;
                let last = dated(text(4), month, number(2)?)?;
                Some((day(last.year(), month, number(1)?)?, last))
            }
            "month_day" | "day_month" => {
                let (month, date) = if name == "month_day" { (1, 2) } else { (2, 1) };
                // "March 5:30" and "March 5 pm" are times.
                let rest = question[c.get(0)?.end()..].trim_start().to_lowercase();
                if name == "day_month" && verb(c.get(2)?) {
                    return None;
                }
                if text(3).is_none()
                    && c[0].ends_with(|end: char| end.is_ascii_digit())
                    && (rest.starts_with(':') || rest.starts_with("am ") || rest.starts_with("pm"))
                {
                    return None;
                }
                dated(text(3), month_of(text(month)?)?, number(date)?).map(one)
            }
            "short_month_year" => {
                let year = text(2)?.parse().ok().filter(|y| near(*y))?;
                whole_month(year, month_of(text(1)?)?)
            }
            "month_of_year" => whole_month(year_of(text(2)?)?, month_of(text(1)?)?),
            "bound_month" => {
                if verb(c.get(1)?) {
                    return None;
                }
                let month = month_of(text(1)?)?;
                let word = c[0].split_whitespace().next()?.to_lowercase();
                // "March to June" ends a span; "send it to April" names
                // someone.
                if matches!(word.as_str(), "to" | "and")
                    && !opened.is_match(&question[..c.get(0)?.start()])
                {
                    return None;
                }
                let year = if word == "this" {
                    asked.year()
                } else {
                    latest_month(month)
                };
                whole_month(year, month)
            }
            "bound_year" => {
                let year = text(1)?.parse().ok()?;
                // "After 2000 users signed up" counts users.
                static NEXT: OnceLock<regex::Regex> = OnceLock::new();
                let next = NEXT.get_or_init(|| {
                    regex::Regex::new(r"(?i)^\s*(?:$|[,.?!;:)-]|\u{2013}|(?:and|or|to|until|did|do|does|have|has|had|was|were|is|are|what|which|who|where|when|how|i|we|my|our|in|on|about)\b)").unwrap()
                });
                (year <= asked.year() && next.is_match(&question[c.get(0)?.end()..]))
                    .then(|| Some((day(year, 1, 1)?, day(year, 12, 31)?)))?
            }
            "weekday_last_week" => {
                let target = weekday_of(text(1).or(text(2))?)?;
                back(today + 7 - target).map(one)
            }
            "weekday" => {
                let target = weekday_of(text(2)?)?;
                let since = (today - target).rem_euclid(7);
                match text(1).map(str::to_lowercase).as_deref() {
                    Some("every" | "each" | "other" | "next" | "coming") => None,
                    // "This Friday" is the one of this week, past or not. On
                    // a Monday, "Monday" is the one before: today would be
                    // called today.
                    Some("this") => back(today - target).map(one),
                    _ => back(if since == 0 { 7 } else { since }).map(one),
                }
            }
            "the_weekend" => {
                let saturday = back((today + 2) % 7)?;
                Some((saturday, saturday.succ_opt()?))
            }
            "quarter" => {
                let n = number(1)?;
                let year = match text(2) {
                    Some(year) => year_of(year)?,
                    None => asked.year() - i32::from(3 * n - 2 > asked.month()),
                };
                quarter(year, n)
            }
            "year_quarter" => quarter(text(1)?.parse().ok().filter(|y| near(*y))?, number(2)?),
            "quarter_of" => {
                let n = match text(1)?.to_lowercase().as_str() {
                    "first" | "1st" => 1,
                    "second" | "2nd" => 2,
                    "third" | "3rd" => 3,
                    _ => 4,
                };
                quarter(year_of(text(2)?)?, n)
            }
            "this_quarter" => {
                let n = asked.month().div_ceil(3);
                match text(1)?.to_lowercase().as_str() {
                    "this" | "current" => quarter(asked.year(), n),
                    _ if n == 1 => quarter(asked.year() - 1, 4),
                    _ => quarter(asked.year(), n - 1),
                }
            }
            _ => None,
        }
    };
    let mut periods = Vec::new();
    for (name, rule) in rules {
        for found in rule.captures_iter(question) {
            let Some((start, end)) = evaluate(name, &found).filter(|(start, end)| start <= end)
            else {
                continue;
            };
            let whole = found.get(0).expect("a match");
            // A month or year after a word that bounds it stands where the
            // month or year does, so that the word is read as its bound.
            let at = match *name {
                "bound_month" | "bound_year" => found.get(1).map_or(whole.start(), |m| m.start()),
                _ => whole.start(),
            };
            periods.push(Named {
                at,
                to: whole.end(),
                start,
                end,
                rule: name,
            });
        }
    }
    periods
}

/// `temporal.window`: `{"question","asked"}` → the period asked about; with
/// `"dates": true`, [`dated_window`]'s.
pub fn window_operation(request: &Value) -> Result<Value> {
    let question = string(request, "question")?;
    if question.len() > 64 * 1024 {
        return Err("Question text is too long".into());
    }
    let asked = leading_date(string(request, "asked")?)
        .ok_or("Expected the date the question was asked")?;
    let read: fn(&str, NaiveDate) -> _ = match request.get("dates") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => window,
        Some(Value::Bool(true)) => dated_window,
        Some(_) => return Err("dates must be a boolean".into()),
    };
    Ok(match read(question, asked) {
        Some((start, end, rule)) => {
            json!({"start":start.to_string(),"end":end.to_string(),"rule":rule})
        }
        None => json!({"start":null,"end":null,"rule":null}),
    })
}
