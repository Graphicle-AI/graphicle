//! The forms of a written-out credential whose name stands apart from its
//! value: an index (`os.environ["DB_PASSWORD"] = "x"`), a call
//! (`setenv("API_KEY", "x")`), a `name` and a `value` in JSON or YAML,
//! statements (`ENV NAME x`, `setx NAME x`, `aws configure set NAME x`),
//! SQL accounts (`PASSWORD 'x'`, `IDENTIFIED BY 'x'`), and a few names of keys
//! that code gives to its own keys as well (`APP_KEY`, `AUTH_KEY`).
//!
//! Tables of labels, messages, columns and types look the same
//! (`errors["password"] = "invalid"`, `t("TOKEN", "Token")`). Where the place
//! says that a setting is given ([`given`]), any value that is none of words,
//! a placeholder or a reference is masked; elsewhere it must look like a
//! credential as well ([`shaped`]): `config["password"] = "letmein"` stays.
use super::forms::{Found, KEPT, RUNS, TEXT_TOKENS, Values, plain, prose, value_at, written_out};
use super::{NUMBERED, WORDS, has_digit, has_lower, has_upper};
use regex::Regex;
use std::sync::LazyLock;

type Ranges = Vec<(usize, usize)>;

/// What a name holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A password, which people choose.
    Password,
    /// A key or a token, which a program makes.
    Key,
}

static HOLDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:(?P<password>password|passwd|passphrase|[_.-](?:pass|pwd)|redis_auth)",
        r"|secret|token|(?:api|access|secret|private|service|encryption|signing|master|jwt|hmac",
        r"|auth|deploy|app)[_-]?key|secret[_-]?key[_-]?base|:_auth)$",
    ))
    .unwrap()
});

/// Parts of a name that make it a message, a switch or an action
/// (`INVALID_TOKEN`, `RESET_PASSWORD`), not what holds a credential.
const ABOUT: &[&str] = &[
    "allow",
    "bad",
    "change",
    "check",
    "disable",
    "disabled",
    "empty",
    "enable",
    "enabled",
    "err",
    "error",
    "expired",
    "forgot",
    "has",
    "incorrect",
    "invalid",
    "is",
    "missing",
    "no",
    "public",
    "require",
    "required",
    "reset",
    "show",
    "unknown",
    "use",
    "validate",
    "verify",
    "wrong",
];

fn kind(name: &str) -> Option<Kind> {
    let found = HOLDS.captures(name)?;
    let lower = name.to_ascii_lowercase();
    let parts: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.iter().any(|part| ABOUT.contains(part)) {
        return None;
    }
    if let [.., before, last] = parts[..]
        && (last == "token" && TEXT_TOKENS.contains(&before)
            || last == "pass" && RUNS.contains(&before))
    {
        return None;
    }
    Some(match found.name("password") {
        Some(_) => Kind::Password,
        None => Kind::Key,
    })
}

/// A name as an environment has it: `DB_PASSWORD`.
fn environment_name(name: &str) -> bool {
    name.contains('_')
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Values that say that they are none (`test-key`, `changeme`, `dummy`).
static STAND_IN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:test|testing|fake|dummy|mock|stub|example|sample|demo|placeholder|change[_-]?me",
        r"|replace[_-]?me|todo|tbd|redacted|hidden|empty|invalid|missing|unset|unused|enabled|disabled)",
        r"(?:[_ -]?(?:api|access|auth|secret|key|token|password|pass|value))*[_ -]?[0-9]{0,4}$",
        r"|^(?i:test|fake|dummy|mock|stub|example|sample|demo)(?:[_-][A-Za-z]+)+$",
    ))
    .unwrap()
});

/// A sentence: more than half of its words are letters only.
fn sentence(value: &str) -> bool {
    let words: Vec<&str> = value.split_whitespace().collect();
    let letters = words.iter().filter(|word| {
        let word = word.trim_matches(|c: char| c.is_ascii_punctuation());
        !word.is_empty() && word.chars().all(char::is_alphabetic)
    });
    words.len() > 1 && letters.count() * 2 > words.len()
}

/// Whether the value is one that a setting is given.
fn given(text: &str, found: Found) -> bool {
    let value = &text[found.start..found.end];
    written_out(text, found)
        && !plain(value)
        && !prose(value)
        && !sentence(value)
        && !WORDS.is_match(value)
        && !STAND_IN.is_match(value)
        && !KEPT.is_match(value)
}

/// Whether the value looks like what a name of `kind` holds, wherever it is.
fn shaped(text: &str, found: Found, kind: Kind) -> bool {
    let value = &text[found.start..found.end];
    let value = value.strip_prefix("base64:").unwrap_or(value);
    if value.starts_with('#') || value.contains(char::is_whitespace) || !given(text, found) {
        return false;
    }
    let value = NUMBERED.replace_all(value, "");
    let letters = value.bytes().filter(u8::is_ascii_alphabetic).count();
    let digits = value.bytes().filter(u8::is_ascii_digit).count();
    if kind == Kind::Password {
        return value.len() >= 6 && letters > 0 && digits > 0;
    }
    let mut runs = value.split(|c: char| c.is_ascii_punctuation() && !"+!@$%^*~".contains(c));
    let made = runs.any(|run| {
        run.len() >= 8 && has_digit(run) && (has_upper(run) && has_lower(run) || run.len() >= 16)
    });
    made || (value.len() >= 20 && digits >= 6 && letters >= 4)
}

/// The name written before `at`, letters, digits, `_`, `$`, `.` and `:`.
fn word_before(text: &str, at: usize) -> &str {
    let bytes = text.as_bytes();
    let start = bytes[..at]
        .iter()
        .rev()
        .take(64)
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.' | b':'))
        .count();
    &text[at - start..at]
}

/// Whether the text goes on with one of `next` after a value and its closing
/// quote, white space and line breaks left out.
fn followed_by(text: &str, found: Found, next: &[u8]) -> bool {
    let bytes = text.as_bytes();
    let mut at = found.end;
    if found.quoted {
        at += bytes[at..]
            .iter()
            .take(64)
            .take_while(|b| **b == b'\\')
            .count()
            + 1;
    }
    let limit = bytes.len().min(at + 256);
    while at < limit {
        match bytes[at] {
            byte if byte.is_ascii_whitespace() => at += 1,
            b'\\' if matches!(bytes.get(at + 1), Some(b'n' | b'r' | b't')) => at += 2,
            byte => return next.contains(&byte),
        }
    }
    false
}

/// `AUTH_KEY=x`, `APP_KEY=base64:…`, `REDIS_AUTH=x` and the header
/// `X-Auth-Key: x`. In code these are names of keys, too
/// (`const APP_KEY = "my-app"`): only `NAME=value`, as a shell or an
/// environment file has it, takes any value.
static KEYS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|\\[nrt]|[^A-Za-z0-9_.-])",
        r"(?:(?P<name>(?:[A-Z0-9]+_)*(?:(?:AUTH|DEPLOY|APP)_KEY|REDIS_AUTH))|(?i:x-auth-key))",
        r#"(?P<quote>\\*["'])?(?P<is>[ \t]*(?::=|=>|[:=])[ \t]*)"#,
    ))
    .unwrap()
});

pub(super) fn named_keys(text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    let mut values = Values::new(text);
    for found in KEYS.captures_iter(text) {
        let end = found.get(0).expect("the whole match").end();
        let Some(value) = values.at(end) else {
            continue;
        };
        // A call, or the name of a variable in an object of code.
        let quoted = found.name("quote").is_some();
        if !value.quoted && (quoted || text[value.end..].starts_with('(')) {
            continue;
        }
        let masked = match found.name("name").map(|name| kind(name.as_str())) {
            // The header.
            None => given(text, value),
            Some(None) => false,
            Some(Some(_)) if &found["is"] == "=" && !quoted && !value.quoted => given(text, value),
            Some(Some(kind)) => shaped(text, value, kind),
        };
        if masked {
            ranges.push((value.start, value.end));
        }
    }
    ranges
}

/// `["NAME"] = `.
static MEMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"\[[ \t]*\\*["'](?P<name>[A-Za-z][A-Za-z0-9_.:-]{0,80})\\*["'][ \t]*\]"#,
        r"[ \t]*(?:\|\||\?\?)?=[ \t]*",
    ))
    .unwrap()
});

/// `os.environ["DB_PASSWORD"] = "x"`, `$_ENV['API_KEY'] = 'x'`,
/// `config["password"] = "x"`.
pub(super) fn members(text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    for found in MEMBER.captures_iter(text) {
        let whole = found.get(0).expect("the whole match");
        let name = &found["name"];
        let Some(kind) = kind(name) else {
            continue;
        };
        let Some(value) = value_at(text, whole.end()).filter(|value| value.quoted) else {
            continue;
        };
        let holder = word_before(text, whole.start()).to_ascii_lowercase();
        let environment = environment_name(name)
            && [
                "environ",
                "env",
                "_server",
                "environment",
                "environmentvariables",
            ]
            .iter()
            .any(|end| holder.ends_with(end));
        if environment && given(text, value) || shaped(text, value, kind) {
            ranges.push((value.start, value.end));
        }
    }
    ranges
}

/// `("NAME", `, the name in capitals or a header's.
static CALLED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\((?:[ \t\r\n]|\\[nrt])*",
        r#"\\*["'](?P<name>[A-Z][A-Z0-9_]{0,80}|[Xx]-[A-Za-z-]{1,60})\\*["'][ \t]*,"#,
        r"(?:[ \t\r\n]|\\[nrt])*(?:(?:value|val|default)[ \t]*=[ \t]*)?",
    ))
    .unwrap()
});

/// `define('DB_PASSWORD', 'x')`, `setenv("API_KEY", "x")`,
/// `getenv("DB_PASSWORD", "x")`.
pub(super) fn calls(text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    for found in CALLED.captures_iter(text) {
        let whole = found.get(0).expect("the whole match");
        let name = &found["name"];
        let Some(kind) = kind(name) else {
            continue;
        };
        let Some(value) = value_at(text, whole.end()).filter(|value| value.quoted) else {
            continue;
        };
        if !followed_by(text, value, b"),") {
            continue;
        }
        let function = word_before(text, whole.start());
        let function = function.rsplit(['.', ':']).next().unwrap_or_default();
        let sets = [
            "define",
            "setenv",
            "set_env",
            "set_var",
            "setdefault",
            "setenvironmentvariable",
        ]
        .contains(&function.to_ascii_lowercase().as_str());
        // `Token("TOKEN", …)`: a name of one word says too little.
        let named = environment_name(name) || name.contains('-');
        if sets && given(text, value) || named && shaped(text, value, kind) {
            ranges.push((value.start, value.end));
        }
    }
    ranges
}

/// `"name": "DB_PASSWORD", "value": `, in JSON (escaped, too), JavaScript or
/// HCL, with up to two short fields between them.
static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?:^|[^A-Za-z0-9_$.-])(?:[Nn]ame|[Kk]ey|NAME|KEY)\\*["']?[ \t]*[:=][ \t]*"#,
        r#"\\*["'](?P<name>[A-Za-z][A-Za-z0-9_.:-]{0,80})\\*["'](?:[ \t\r\n,]|\\[nrt])*"#,
        r#"(?:\\*["']?[A-Za-z]{1,20}\\*["']?[ \t]*[:=][ \t]*(?:true|false|null|\\*["'][A-Za-z_ -]{0,40}\\*["'])"#,
        r#"(?:[ \t\r\n]|\\[nrt])*,(?:[ \t\r\n]|\\[nrt])*){0,2}"#,
        r#"\\*["']?(?:[Vv]alue|VALUE)\\*["']?[ \t]*[:=][ \t]*"#,
    ))
    .unwrap()
});
/// `name: DB_PASSWORD` and `value: ` on the next line, as YAML has them.
static LINES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|\n|\\n|\x22)[ \t]*(?:-[ \t]+)?(?:name|key):[ \t]*",
        r#"["']?(?P<name>[A-Za-z][A-Za-z0-9_.-]{0,80})["']?[ \t]*(?:\r?\n|\\r\\n|\\n)[ \t]*value:[ \t]*"#,
    ))
    .unwrap()
});

/// The rest of the line at `from`, without a comment.
fn line_value(text: &str, from: usize) -> Option<Found> {
    if text[from..].starts_with(['"', '\'', '\\']) {
        return value_at(text, from);
    }
    let limit = text.floor_char_boundary(text.len().min(from + 1024));
    let line = &text[from..limit];
    let ends = ["\n", "\r", "\\n", "\\r", "\"", " #"];
    let end = ends.iter().filter_map(|end| line.find(end)).min();
    let line = &line[..end.unwrap_or(line.len())];
    let line = line.trim_end_matches(['\\', ' ', '\t']);
    Found::quoted(from, from + line.len())
}

/// `{"name": "DB_PASSWORD", "value": "x"}`, `- name: DB_PASSWORD` and
/// `value: x`.
pub(super) fn pairs(text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    let mut add = |name: &str, value: Option<Found>| {
        if let Some(kind) = kind(name)
            && let Some(value) = value
            && (environment_name(name) && given(text, value) || shaped(text, value, kind))
        {
            ranges.push((value.start, value.end));
        }
    };
    for found in PAIR.captures_iter(text) {
        let end = found.get(0).expect("the whole match").end();
        add(
            &found["name"],
            value_at(text, end).filter(|value| value.quoted),
        );
    }
    for found in LINES.captures_iter(text) {
        let end = found.get(0).expect("the whole match").end();
        add(&found["name"], line_value(text, end));
    }
    ranges
}

/// A Dockerfile's `ENV NAME `.
static ENV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\n|\\n)[ \t]*ENV[ \t]+(?P<name>[A-Z][A-Z0-9_]{0,80})[ \t]+").unwrap()
});
/// Windows' `setx NAME `, and `config set NAME ` or `configure set NAME ` of
/// a command line (`aws`, `npm`, `kubectl`).
static SET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|\\[nrt]|[^A-Za-z0-9_.-])(?:(?i:setx)(?:\.exe)?[ \t]+(?:/[A-Za-z]+[ \t]+)*",
        r"|(?:config(?:ure)?|npm|pnpm)[ \t]+set[ \t]+",
        r"(?:--profile[ \t]+[^\s-][^\s]*[ \t]+|--?[A-Za-z][^\s]*[ \t]+)*)",
        r#"\\*["']?(?P<name>[A-Za-z0-9_@./][A-Za-z0-9_@./:-]{0,200})\\*["']?[ \t]+"#,
    ))
    .unwrap()
});

/// `ENV NAME x`, `setx NAME x`, `aws configure set aws_secret_access_key x`,
/// `npm config set //host/:_authToken x`.
pub(super) fn statements(text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    for found in ENV.captures_iter(text) {
        let end = found.get(0).expect("the whole match").end();
        // More words than one are a sentence about the name.
        if kind(&found["name"]).is_some()
            && let Some(value) = line_value(text, end)
            && (!text[value.start..value.end].contains(char::is_whitespace)
                || text[end..].starts_with(['"', '\'']))
            && given(text, value)
        {
            ranges.push((value.start, value.end));
        }
    }
    for found in SET.captures_iter(text) {
        let end = found.get(0).expect("the whole match").end();
        let name = &found["name"];
        // `config set password policy` may be a sentence.
        if let Some(kind) = kind(name)
            && let Some(value) = value_at(text, end)
            && (name.contains(['_', '.', ':', '/', '-']) && given(text, value)
                || shaped(text, value, kind))
        {
            ranges.push((value.start, value.end));
        }
    }
    ranges
}

/// `PASSWORD ` and `IDENTIFIED BY ` before a value.
static ACCOUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|\\[nrt]|[^A-Za-z0-9_.-])(?:password",
        r"|(?P<by>identified[ \t]+(?:with[ \t]+[^\s]+[ \t]+)?by)(?:[ \t]+password)?)",
        r"(?:[ \t\r\n]|\\[nrt])+",
    ))
    .unwrap()
});
/// The statements in which they name an account's password.
static GRANTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|[^A-Za-z0-9_])(?:(?:create|alter)[ \t]+(?:or[ \t]+replace[ \t]+)?",
        r"(?:user|role|login|group)|grant[ \t][^;]*[ \t]to)[ \t]",
    ))
    .unwrap()
});

/// `ALTER USER a WITH PASSWORD 'x'`, `CREATE USER a IDENTIFIED BY 'x'`.
pub(super) fn accounts(text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    for found in ACCOUNT.captures_iter(text) {
        let whole = found.get(0).expect("the whole match");
        let Some(mut value) = value_at(text, whole.end()) else {
            continue;
        };
        // Without quotes only as Oracle has it, and as it is written there.
        let by = found.name("by").map(|by| by.as_str());
        if !value.quoted
            && (!by.is_some_and(|by| by.starts_with("IDENTIFIED"))
                || text[value.end..].starts_with('('))
        {
            continue;
        }
        let from = text.floor_char_boundary(whole.start().saturating_sub(300));
        let before = &text[from..whole.start()];
        let before = before.rsplit(';').next().unwrap_or_default();
        if !GRANTS.is_match(&format!("{before} ")) {
            continue;
        }
        // `''` is a quote inside the value.
        while value.quoted && text[value.end..].starts_with("''") {
            match value_at(text, value.end + 1) {
                Some(rest) if rest.quoted => value.end = rest.end,
                _ => break,
            }
        }
        if given(text, value) {
            ranges.push((value.start, value.end));
        }
    }
    ranges
}
