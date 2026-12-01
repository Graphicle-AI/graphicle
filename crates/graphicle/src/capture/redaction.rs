//! Credential redaction for captured agent sessions, and the one-time pass
//! that re-applies it to turns stored by earlier builds.
//!
//! The rules are shape-based: they mask text that looks like a credential,
//! which reduces risk but guarantees nothing. In order:
//! 1. PEM private-key blocks (a cut-off block over its key lines only);
//! 2. values of keys whose names end in a credential word (`token`,
//!    `password`, `secret`, `api_key`, as [`crate::operations::redact`] has
//!    them, and `_ACCESS_KEY`, `_SECRET_ACCESS_KEY`, `_SERVICE_KEY`,
//!    `_ANON_KEY`, `_PRIVATE_KEY`, `_PASSWD`, `_CREDENTIAL`, `_DSN` …, also
//!    as `secretAccessKey` or `--secret-access-key`) in `KEY=value`,
//!    `key: value` and quoted forms, JSON-escaped ones too (once or more,
//!    with escaped quotes inside). The key stays and the value is masked;
//!    unlike that rule, a bare value ends at `&` or an escaped line break,
//!    keeps a `Bearer`/`Basic` scheme with its token, and never starts with
//!    what begins code (`$VAR`, `::`, `==`, `=>`, `&`, brackets);
//! 3. `Bearer` tokens and `Basic` credentials;
//! 4. presigned-URL parameters (`AWSAccessKeyId`, `Signature`,
//!    `X-Amz-Credential`, `X-Amz-Signature`, `X-Amz-Security-Token`, their
//!    Google equivalents and Azure's `sig`), also after a JSON-escaped `&`
//!    (`\u0026`);
//! 5. URL userinfo (`scheme://user:password@host`, and `scheme://TOKEN@host`
//!    unless the name is a short plain user name such as `git`);
//! 6. token formats: AWS key ids, GitHub tokens (also the installation token
//!    with a JWT, `ghs_<id>_<jwt>`, and `ghr_`), GitHub fine-grained tokens,
//!    OpenAI and Anthropic keys, Slack, Stripe, Google API keys, GitLab, JWTs
//!    (also with a tiny payload), Voyage `pa-`, Resend `re_` and Supabase
//!    `sb_secret_` keys;
//! 7. base64 runs of 80 or more characters, also when wrapped over lines;
//! 8. the code graph's shape rule ([`graphicle::security::redact_secrets`]) as
//!    a final net, whose marker is `[redacted]`, on lines up to 32 KiB.
//!
//! A boundary is any character that is not a letter or digit, or a
//! JSON-escaped line break or tab (`\n`), so a token glued to an identifier
//! by `_` or serialized on a new line still matches. Prefixes that also start ordinary
//! identifiers (`gh?_`, `pa-`, `re_`) need the mix of letters and digits that
//! generated keys have. Applying the rules to their own output changes
//! nothing, so stored turns can be cleaned again safely.
use crate::db::{Connection, params};
use crate::{
    Result,
    store::{rows, s},
};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// What a masked credential becomes.
pub(crate) const MARKER: &str = "[credential redacted]";
/// What the code graph's rule leaves.
const NET_MARKER: &str = graphicle::security::REDACTED_MARKER;
/// Version of these rules, recorded on every captured document
/// (`capture_policy.redaction_rules`). Stored turns without it are cleaned
/// again when the store is opened ([`redact_stored`]); a change to the rules
/// that should reach stored turns changes it.
pub const REDACTION_RULES: &str = "2026-12-01";
/// How the policy describes what it does with credentials.
pub const CREDENTIALS_POLICY: &str =
    "masked where they match known credential shapes (best effort, not a guarantee)";

/// A PEM private-key header; the block runs through its END line
/// ([`PEM_END`]) or, cut off, over the key lines that follow ([`pem_body`]).
static PEM_BEGIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----").unwrap());
static PEM_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----").unwrap());

/// A credential key name and its value: quoted (`"…"`, `'…'`, or `\"…\"`
/// inside JSON-escaped text) or bare. A bare value never starts with a
/// character that begins code rather than a value (`::`, `==`, `=>`, `&`,
/// `$VAR`, brackets) or a marker, and ends at `&` (the next URL parameter)
/// or a JSON escape (`\n`, `\"` …).
static KEYED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|[^A-Za-z0-9_])[A-Za-z0-9_.-]*?",
        r"(?:secret[_-]?access[_-]?key|access[_-]?key|secret[_-]?key|service[_-]?key",
        r"|anon[_-]?key|private[_-]?key|api[_-]?key",
        r"|passwd|password|credentials?|dsn|secret|token)",
        r#"(?:\\*["'])?[ \t]*[:=][ \t]*"#,
        // Escaped twice or more (`\\\"…\\\"`, JSON inside a JSON string);
        // where a quoted value ends is decided by [`quoted_end`].
        r#"(?:\\{2,}"(?P<d>(?:[^"\\\r\n]|\\+[^"\\\r\n]|\\+")+?)\\+""#,
        // JSON-escaped (`\"…\"`): an escaped quote inside is `\\\"`.
        r#"|\\"(?P<e>(?:[^"\\\r\n]|\\[^"\\\r\n]|\\\\(?:[^"\\\r\n]|\\[^\r\n]))+)\\""#,
        // Quoted: `\"` inside does not end the value.
        r#"|"(?P<q>(?:[^"\\\r\n]|\\[^\r\n])+)""#,
        r#"|\\'(?P<t>(?:[^'\\\r\n]|\\[^'\r\n])+)\\'"#,
        r#"|'(?P<s>(?:[^'\\\r\n]|\\[^\r\n])+)'"#,
        // Bare, with the scheme of an `Authorization` value.
        r#"|(?P<v>(?:(?:bearer|basic)[ \t]+)?[^\s'"\\:=>,;{}()\[\]<&$*|](?:[^\s'"\\&]|\\[^nrt"'\\u])*))"#,
    ))
    .unwrap()
});

/// A `Bearer` token: eight or more token characters with a digit, or 24 or
/// more (so `bearer of bad news` and `Bearer realm` stay).
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|\\[nrt]|[^A-Za-z0-9_])bearer[ \t]+(?P<v>[A-Za-z0-9._~+/=-]{8,})").unwrap()
});

fn bearer_token(token: &str) -> bool {
    has_digit(token) || token.len() >= 24
}

/// HTTP `Basic` credentials: base64 of `user:password`.
static BASIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|\\[nrt]|[^A-Za-z0-9_])basic[ \t]+(?P<v>[A-Za-z0-9+/]{8,}={0,2})").unwrap()
});

/// Base64 of `user:password` (RFC 7617): it decodes to text with a `:` and
/// no control characters, so `Basic configuration` and `Basic Settings` stay.
fn basic_credentials(value: &str) -> bool {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|pair| pair.contains(':') && !pair.chars().any(char::is_control))
}

static PRESIGNED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r##"(?i:(?:^|[?&;\s"']|\\u0026)(?:AWSAccessKeyId|Signature|X-Amz-Credential|X-Amz-Signature"##,
        r##"|X-Amz-Security-Token|X-Goog-Credential|X-Goog-Signature)=(?P<v>[^&\s'"#<>\\]+))"##,
        r##"|(?:[?&;]|\\u0026)sig=(?P<q>[^&\s'"#<>\\]+)"##,
        // The same parameters inside a percent-encoded URL (a presigned URL
        // passed as a query value): the value runs to the next `%26` (`&`).
        r##"|(?i:%(?:26|3F)(?:AWSAccessKeyId|Signature|X-Amz-Credential|X-Amz-Signature"##,
        r##"|X-Amz-Security-Token|X-Goog-Credential|X-Goog-Signature|sig)%3D"##,
        r##"(?P<s>(?:[A-Za-z0-9._~+-]|%(?:[013-9A-F][0-9A-F]|2[0-57-9A-F]))+))"##,
    ))
    .unwrap()
});

/// Userinfo up to the last `@` before the host (a password may hold `@`).
static USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://(?P<v>[^\s/?#'"<>\\]+)@"#).unwrap());

static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|\\[nrt]|[^A-Za-z0-9])(?P<v>(?:AKIA|ASIA)[0-9A-Z]{16,}",
        r"|github_pat_[A-Za-z0-9_]{22,}",
        r"|sk-ant-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9_-]{20,}",
        r"|xox[abeoprs]-[A-Za-z0-9-]{10,}",
        r"|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{2,}\.[A-Za-z0-9_-]{8,}",
        r"|(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
        r"|AIza[0-9A-Za-z_-]{35,}",
        r"|glpat-[A-Za-z0-9_-]{20,}",
        r"|sb_secret_[A-Za-z0-9_-]{16,})",
    ))
    .unwrap()
});

/// An AWS key id is exactly 20 characters: a longer run of capitals and
/// digits (`ASIAPACIFICREGIONCONFIGURATION`) is an identifier. The run ends
/// at any other character, so a key glued to a name by `_` still matches.
fn token_shape(token: &str) -> bool {
    !(token.starts_with("AKIA") || token.starts_with("ASIA")) || token.len() == 20
}

/// GitHub tokens: classic (`ghp_` …), refresh (`ghr_`) and the installation
/// token followed by a JWT (`ghs_<id>_<jwt>`).
static GITHUB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\\[nrt]|[^A-Za-z0-9])(?P<v>gh[pousr]_[A-Za-z0-9_-]{20,}(?:\.[A-Za-z0-9_-]{2,}){0,2})")
        .unwrap()
});

/// Voyage (`pa-`) and Resend (`re_`) keys.
static VENDOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\\[nrt]|[^A-Za-z0-9])(?P<v>pa-[A-Za-z0-9_-]{30,}|re_[A-Za-z0-9_]{20,})")
        .unwrap()
});

/// A base64 run: one line of 80 or more characters, or lines of at least 40
/// (as `base64` wraps them, also JSON-escaped `\n`) and the last line
/// ([`mask_base64`] decides what of it is base64). A JSON escape before it
/// (`\n`) is not part of it.
static BASE64: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|\\[nrt]|[^A-Za-z0-9+/])",
        r"(?P<v>(?:[A-Za-z0-9+/]{40,}(?:\r?\n|\\r\\n|\\n))+[A-Za-z0-9+/]+={0,2}",
        r"|[A-Za-z0-9+/]{80,}={0,2})",
    ))
    .unwrap()
});

fn has_digit(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_digit())
}
fn has_upper(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_uppercase())
}
fn has_lower(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_lowercase())
}

/// Replace the value group (`v`, `q`, `s`, `d`, `e` or `t`) of every match of `rule` that
/// `accept` takes, keeping the rest of the match; a value that is already a
/// marker is left alone.
fn mask(text: &str, rule: &Regex, accept: fn(&str) -> bool, count: &mut usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in rule.captures_iter(text) {
        let Some(value) = VALUE_GROUPS.iter().find_map(|name| found.name(name)) else {
            continue;
        };
        let rest = &text[value.start()..];
        if rest.starts_with(MARKER) || rest.starts_with(NET_MARKER) || !accept(value.as_str()) {
            continue;
        }
        out.push_str(&text[last..value.start()]);
        out.push_str(MARKER);
        last = value.end();
        *count += 1;
    }
    out.push_str(&text[last..]);
    out
}

const VALUE_GROUPS: [&str; 6] = ["v", "q", "s", "d", "e", "t"];

/// End of a quoted value that starts at `from`, just after its opening
/// `quote`, which `escapes` backslashes escape (0, 1, 3 … for each level of
/// JSON escaping). A quote after a run of backslashes is inside the value
/// when, read at the value's level, it is escaped: the run is
/// `n * (escapes + 1) + escapes` backslashes with `n` odd. The value ends
/// at any other quote, before the backslashes that escape it, or at a line
/// break.
fn quoted_end(text: &str, from: usize, quote: u8, escapes: usize) -> usize {
    let bytes = text.as_bytes();
    let unit = escapes + 1;
    let mut at = from;
    while at < bytes.len() {
        match bytes[at] {
            b'\r' | b'\n' => return at,
            b'\\' => {
                let run = bytes[at..].iter().take_while(|b| **b == b'\\').count();
                if bytes.get(at + run) != Some(&quote) {
                    at += run;
                    continue;
                }
                let (levels, rest) = (run / unit, run % unit);
                if rest != escapes || levels.is_multiple_of(2) {
                    return at + levels * unit;
                }
                at += run + 1;
            }
            byte if byte == quote => return at,
            _ => at += 1,
        }
    }
    at
}

/// Mask the values of [`KEYED`]: a quoted value through its own closing
/// quote ([`quoted_end`], so an escaped quote inside, at any level of
/// escaping, does not end it), a bare value as matched. A bare scheme word
/// alone (`Bearer $TOKEN`, where the token is a template) stays.
fn mask_keyed(text: &str, count: &mut usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut pos = 0;
    while pos <= text.len() {
        let Some(found) = KEYED.captures_at(text, pos) else {
            break;
        };
        let whole = found.get(0).expect("the whole match");
        let mut after = whole.end().max(whole.start() + 1);
        while after < text.len() && !text.is_char_boundary(after) {
            after += 1;
        }
        pos = after;
        let Some(value) = VALUE_GROUPS.iter().find_map(|name| found.name(name)) else {
            continue;
        };
        let rest = &text[value.start()..];
        if value.start() < last || rest.starts_with(MARKER) || rest.starts_with(NET_MARKER) {
            continue;
        }
        let end = if found.name("v").is_some() {
            if ["bearer", "basic"]
                .iter()
                .any(|scheme| value.as_str().eq_ignore_ascii_case(scheme))
            {
                continue;
            }
            value.end()
        } else {
            let bytes = text.as_bytes();
            let quote = bytes[value.start() - 1];
            let escapes = bytes[..value.start() - 1]
                .iter()
                .rev()
                .take_while(|b| **b == b'\\')
                .count();
            let closing = quoted_end(text, value.start(), quote, escapes);
            if closing == value.start() {
                // An empty value: nothing to mask, and the match may have run
                // into the next key, which is searched for again from here.
                pos = value.start().max(whole.start() + 1);
                while pos < text.len() && !text.is_char_boundary(pos) {
                    pos += 1;
                }
                continue;
            }
            closing.max(value.end())
        };
        out.push_str(&text[last..value.start()]);
        out.push_str(MARKER);
        last = end;
        pos = pos.max(end);
        *count += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// Length of the line break (`\n`, `\r\n`, or JSON-escaped `\\n`, `\\r\\n`)
/// that `text` starts with; 0 when it starts with none.
fn line_break(text: &str) -> usize {
    ["\r\n", "\n", "\\r\\n", "\\n"]
        .iter()
        .find(|b| text.starts_with(**b))
        .map_or(0, |b| b.len())
}

/// Whether a line of key text ends at `rest`: the end of the text, a line
/// break, or what closes a quoted or escaped value (not a space or a
/// sentence's punctuation, so a word of prose after a cut-off key is not
/// taken for key text).
fn key_line_ends(rest: &str) -> bool {
    rest.is_empty()
        || line_break(rest) > 0
        || rest.starts_with(['"', '\'', '`', ')', ']', '}', '<', '\\'])
}

/// Header lines a key block may hold before its key text: PEM encryption
/// headers and OpenPGP armor headers (RFC 4880).
const PEM_HEADERS: [&str; 7] = [
    "Proc-Type:",
    "DEK-Info:",
    "Version:",
    "Comment:",
    "Hash:",
    "Charset:",
    "MessageID:",
];

/// End of a cut-off PEM block that starts at `from` (just after its header):
/// the encryption or armor headers and base64 lines that follow, indented
/// or not, blank lines between.
fn pem_body(text: &str, from: usize) -> usize {
    let (mut end, mut at) = (from, from);
    loop {
        let skip = line_break(&text[at..]);
        if skip == 0 {
            return end;
        }
        let indent = text[at + skip..]
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        let start = at + skip + indent;
        let rest = &text[start..];
        let length = if PEM_HEADERS.iter().any(|header| rest.starts_with(header)) {
            rest.find(['\r', '\n', '\\']).unwrap_or(rest.len())
        } else {
            rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')))
                .unwrap_or(rest.len())
        };
        let after = &rest[length..];
        if length == 0 {
            // A blank line: the block may go on after it.
            if line_break(after) == 0 {
                return end;
            }
        } else if key_line_ends(after) {
            end = start + length;
        } else {
            return end;
        }
        at = start + length;
    }
}

/// Mask PEM private-key blocks: through the END line, or, cut off, the key
/// lines after the header ([`pem_body`]); a header with no key text after
/// it (code that names it) loses the header only. Text between a header
/// and an END line that holds code (`{ } ( ) ;`) is not a key block: code
/// that names both lines keeps what lies between them.
fn mask_pem(text: &str, count: &mut usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    while let Some(begin) = PEM_BEGIN.find_at(text, last) {
        let end = match PEM_END.find_at(text, begin.end()) {
            Some(end) if !text[begin.end()..end.start()].contains(['{', '}', '(', ')', ';']) => {
                end.end()
            }
            _ => pem_body(text, begin.end()),
        };
        out.push_str(&text[last..begin.start()]);
        out.push_str(MARKER);
        *count += 1;
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

/// The lines of a base64 run as byte ranges of `run`, line breaks left out.
fn run_lines(run: &str) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < run.len() {
        let skip = line_break(&run[at..]);
        if skip > 0 {
            lines.push((start, at));
            at += skip;
            start = at;
        } else {
            at += 1;
        }
    }
    lines.push((start, run.len()));
    lines
}

/// A word of prose (`Done`, `ok`), not the last line of wrapped base64.
fn prose_word(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_alphabetic())
        && (text.len() <= 3 || text.bytes().skip(1).all(|b| b.is_ascii_lowercase()))
}

/// Mask base64 runs ([`BASE64`], [`base64_run`]). Lines shorter than 80
/// are joined as `base64` wraps them: lines as long as each other (40 to
/// 79), then a last line no longer than they are. A line counts only when
/// it is whole (it ends at a line break, the end of the text or what closes
/// a value), so the first word of a following line (`INFO:`, `2026-…`) is
/// never taken, and a last line that is a word of prose (`Done`, `ok`) is
/// not part of the run. A line of 80 or more is a run of its own.
fn mask_base64(text: &str, count: &mut usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in BASE64.captures_iter(text) {
        let Some(value) = found.name("v") else {
            continue;
        };
        let run = value.as_str();
        let lines = run_lines(run);
        let width = |k: usize| lines[k].1 - lines[k].0;
        let whole = |k: usize| k + 1 < lines.len() || key_line_ends(&text[value.end()..]);
        let mut masked: Vec<(usize, usize)> = Vec::new();
        let mut first = 0;
        while first < lines.len() {
            let wrap = width(first);
            let mut next = first + 1;
            let mut tail = false;
            if (40..80).contains(&wrap) {
                while next < lines.len() && width(next) == wrap && whole(next) {
                    next += 1;
                }
                // A shorter last line joins a group of several full lines,
                // or a single line that is itself no path (a path before a
                // narrower block must not take the block's first line).
                let slashes = run[lines[first].0..lines[first].1]
                    .bytes()
                    .filter(|b| *b == b'/')
                    .count();
                if next < lines.len()
                    && (next > first + 1 || slashes * 16 <= wrap)
                    && (1..=wrap).contains(&width(next))
                    && whole(next)
                    && !prose_word(&run[lines[next].0..lines[next].1])
                {
                    next += 1;
                    tail = true;
                }
            }
            let (start, end) = (lines[first].0, lines[next - 1].1);
            if base64_run(&run[start..end]) {
                masked.push((start, end));
                first = next;
            } else if tail {
                // The last line may begin a run of its own.
                first = next - 1;
            } else {
                first = next;
            }
        }
        for (start, end) in masked {
            out.push_str(&text[last..value.start() + start]);
            out.push_str(MARKER);
            last = value.start() + end;
            *count += 1;
        }
    }
    out.push_str(&text[last..]);
    out
}

fn any(_: &str) -> bool {
    true
}

/// A user name alone (`ssh://git@host`) stays when it is short and has no
/// digit; anything with a password, or that looks generated, is masked.
fn credential_userinfo(userinfo: &str) -> bool {
    userinfo.contains(':') || userinfo.len() > 15 || has_digit(userinfo)
}

fn github_token(token: &str) -> bool {
    has_digit(token) || (has_upper(token) && has_lower(token))
}

fn generated_key(token: &str) -> bool {
    has_digit(token) && has_upper(token) && has_lower(token)
}

/// Base64 rather than a path, a hex digest or a word list: at least 80
/// alphabet characters with upper and lower case letters and digits, few
/// slashes, and not hexadecimal only.
fn base64_run(run: &str) -> bool {
    let body = || {
        run.bytes()
            .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    };
    let length = body().count();
    let slashes = run.bytes().filter(|b| *b == b'/').count();
    length >= 80
        && has_digit(run)
        && has_upper(run)
        && has_lower(run)
        && slashes * 16 <= length
        && !body().all(|b| b.is_ascii_hexdigit())
}

/// Longest line the code graph's rule is applied to. Its engine backtracks,
/// and a line it cannot finish comes back redacted whole; longer lines (a
/// large tool output on one line) keep the rules above only.
const NET_LINE_MAX: usize = 32 * 1024;

/// [`graphicle::security::redact_secrets`] on each line up to
/// [`NET_LINE_MAX`] bytes. A JSON-escaped line break (`\\n`) ends a line
/// too, so a line of serialized tool input is searched line by line as its
/// text is (and a cut-off key header there hides one line, not the rest).
fn net(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut push = |line: &str| {
        if line.len() <= NET_LINE_MAX {
            out.push_str(&graphicle::security::redact_secrets(line));
        } else {
            out.push_str(line);
        }
    };
    let bytes = text.as_bytes();
    let (mut start, mut at) = (0, 0);
    while at < bytes.len() {
        let end = match bytes[at] {
            b'\n' => at + 1,
            b'\\' if bytes.get(at + 1) == Some(&b'n') => at + 2,
            _ => {
                at += 1;
                continue;
            }
        };
        push(&text[start..end]);
        start = end;
        at = end;
    }
    push(&text[start..]);
    out
}

/// Mask credential-shaped text; returns the text and how many credentials
/// were masked.
pub(crate) fn redact(text: &str) -> (String, usize) {
    let mut count = 0;
    let out = mask_pem(text, &mut count);
    // A keyed match can end where the next key begins (an empty value
    // escaped twice): masking again until nothing changes catches that key.
    let mut out = mask_keyed(&out, &mut count);
    for _ in 0..4 {
        let again = mask_keyed(&out, &mut count);
        if again == out {
            break;
        }
        out = again;
    }
    let out = mask(&out, &BEARER, bearer_token, &mut count);
    let out = mask(&out, &BASIC, basic_credentials, &mut count);
    let out = mask(&out, &PRESIGNED, any, &mut count);
    let out = mask(&out, &USERINFO, credential_userinfo, &mut count);
    let out = mask(&out, &GITHUB, github_token, &mut count);
    let out = mask(&out, &TOKENS, token_shape, &mut count);
    let out = mask(&out, &VENDOR, generated_key, &mut count);
    let out = mask_base64(&out, &mut count);
    let last = net(&out);
    count += last
        .matches(NET_MARKER)
        .count()
        .saturating_sub(out.matches(NET_MARKER).count());
    (last, count)
}

/// [`redact`] on every string of a JSON value; returns how many credentials
/// were masked.
fn redact_value(value: &mut Value) -> usize {
    match value {
        Value::String(text) => {
            let (out, count) = redact(text);
            *text = out;
            count
        }
        Value::Array(items) => items.iter_mut().map(redact_value).sum(),
        Value::Object(map) => map.values_mut().map(redact_value).sum(),
        _ => 0,
    }
}

/// A stored document's content and metadata under the current rules: the
/// content, the title and the provider metadata (`cwd`, `git_branch`,
/// `files_touched` …) redacted again, and the capture policy brought up to
/// date. Metadata that is not a JSON object is replaced by one, so the turn
/// is not taken for pending again on every open. Whether the content, the
/// title or the provider metadata changed is returned with them.
fn rework(content: &str, metadata: &str) -> Option<(String, String, bool)> {
    let mut metadata: Value = serde_json::from_str(metadata)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Default::default()));
    let object = metadata.as_object_mut()?;
    let (content_out, mut count) = redact(content);
    let mut changed = content_out != content;
    if let Some(title) = object.get_mut("title") {
        let before = title.clone();
        count += redact_value(title);
        changed |= *title != before;
    }
    let provider = object
        .entry("provider_metadata")
        .or_insert_with(|| Value::Object(Default::default()));
    if !provider.is_object() {
        *provider = Value::Object(Default::default());
    }
    let provider = provider.as_object_mut()?;
    let policy = provider.remove("capture_policy");
    for value in provider.values_mut() {
        let before = value.clone();
        count += redact_value(value);
        changed |= *value != before;
    }
    let mut policy = match policy {
        Some(Value::Object(policy)) => policy,
        _ => Default::default(),
    };
    policy.insert("credentials".into(), CREDENTIALS_POLICY.into());
    policy.insert("redaction_rules".into(), REDACTION_RULES.into());
    let before = policy
        .get("credentials_redacted")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    policy.insert(
        "credentials_redacted".into(),
        (before + count as u64).into(),
    );
    provider.insert("capture_policy".into(), Value::Object(policy));
    Some((content_out, metadata.to_string(), changed))
}

/// Capture connectors (`kind='jsonl'`, named [`super::CONNECTOR_NAME`]) and
/// their repositories.
fn capture_connectors(db: &Connection) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT id,repository_id FROM am_connectors WHERE kind='jsonl' AND name=? ORDER BY id",
        [super::CONNECTOR_NAME],
    )
}

/// Captured turns of a connector table not yet under these rules: document
/// ids of a client's turns (`claude-code:`, `codex:`, `muse:`) whose metadata
/// records no [`REDACTION_RULES`].
fn pending_filter() -> &'static str {
    "(id LIKE 'claude-code:%' OR id LIKE 'codex:%' OR id LIKE 'muse:%') AND metadata NOT LIKE ?"
}

fn rules_pattern() -> String {
    format!("%\"redaction_rules\":\"{REDACTION_RULES}\"%")
}

/// Whether a captured turn stored by an earlier build waits for
/// [`redact_stored`]. Cheap enough for every open: one query per capture
/// connector.
pub fn redaction_pending(db: &Connection) -> Result<bool> {
    if !crate::store::table_exists(db, "am_connector_docs")? {
        return Ok(false);
    }
    let pattern = rules_pattern();
    for connector in capture_connectors(db)? {
        for table in ["am_connector_docs", "am_connector_stage"] {
            let found = rows(
                db,
                &format!(
                    "SELECT 1 AS yes FROM {table} WHERE connector_id=? AND {} LIMIT 1",
                    pending_filter()
                ),
                params![s(&connector, "id"), pattern],
            )?;
            if !found.is_empty() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Re-apply the current rules to captured turns stored by earlier builds:
/// their current text, every stored version and any staged copy, with their
/// metadata. Only documents of capture connectors are read; other connectors'
/// documents are never touched. A turn whose text or title changes is
/// invalidated like an updated connector document, so caches and notes
/// derived from the old text are dropped. Runs once per rules version: each
/// cleaned document records [`REDACTION_RULES`]. Returns how many turns were
/// cleaned.
pub fn redact_stored(db: &Connection) -> Result<usize> {
    if !redaction_pending(db)? {
        return Ok(0);
    }
    let transaction = db.unchecked_transaction()?;
    let db = &*transaction;
    // Take the write lock before reading (a write statement first), so a
    // concurrent open waits for this one instead of failing on upgrade.
    db.execute(
        "UPDATE am_connectors SET state=state WHERE kind='jsonl' AND name=?",
        [super::CONNECTOR_NAME],
    )?;
    let pattern = rules_pattern();
    let mut cleaned = 0;
    for connector in capture_connectors(db)? {
        let identifier = s(&connector, "id");
        let repository = s(&connector, "repository_id");
        let workspace = crate::invalidation::workspace_of(db, repository)?;
        let mut repository_changed = false;
        let documents = rows(
            db,
            &format!(
                "SELECT id FROM am_connector_docs WHERE connector_id=? AND {} ORDER BY id",
                pending_filter()
            ),
            params![identifier, pattern],
        )?;
        for document in documents {
            let id = s(&document, "id");
            let Some(row) = rows(
                db,
                "SELECT content,metadata FROM am_connector_docs WHERE connector_id=? AND id=?",
                params![identifier, id],
            )?
            .into_iter()
            .next() else {
                continue;
            };
            let Some((content, metadata, changed)) =
                rework(s(&row, "content"), s(&row, "metadata"))
            else {
                continue;
            };
            let sha = graphicle_memory::text::sha256(content.as_bytes());
            db.execute(
                "UPDATE am_connector_docs SET content=?,sha256=?,metadata=? WHERE connector_id=? AND id=?",
                params![content, sha, metadata, identifier, id],
            )?;
            redact_versions(db, identifier, id)?;
            if changed {
                let source = crate::invalidation::connector_document_id(identifier, id);
                crate::invalidation::document_changed(
                    db,
                    &workspace,
                    &source,
                    "connector_document_updated",
                )?;
                crate::observer::forget_document(db, &workspace, &source)?;
                repository_changed = true;
            }
            cleaned += 1;
        }
        // Copies staged by an import that never finished.
        for row in rows(
            db,
            &format!(
                "SELECT scan_id,id,content,metadata FROM am_connector_stage WHERE connector_id=? AND {}",
                pending_filter()
            ),
            params![identifier, pattern],
        )? {
            if let Some((content, metadata, _)) = rework(s(&row, "content"), s(&row, "metadata")) {
                let sha = graphicle_memory::text::sha256(content.as_bytes());
                db.execute(
                    "UPDATE am_connector_stage SET content=?,sha256=?,metadata=? WHERE connector_id=? AND scan_id=? AND id=?",
                    params![content, sha, metadata, identifier, s(&row, "scan_id"), s(&row, "id")],
                )?;
            }
        }
        if repository_changed {
            db.execute(
                "DELETE FROM am_model_cache WHERE repository_id=?",
                [repository],
            )?;
            crate::store::invalidate(db, repository)?;
        }
    }
    transaction.commit()?;
    Ok(cleaned)
}

/// Every stored version of one captured turn under the current rules. A
/// version's key includes its text's digest: when two versions become the
/// same text, one row is kept.
fn redact_versions(db: &Connection, connector: &str, document: &str) -> Result<()> {
    for row in rows(
        db,
        "SELECT sha256,content,metadata FROM am_connector_versions WHERE connector_id=? AND id=? ORDER BY created_at,sha256",
        params![connector, document],
    )? {
        let old = s(&row, "sha256");
        let Some((content, metadata, _)) = rework(s(&row, "content"), s(&row, "metadata")) else {
            continue;
        };
        let sha = graphicle_memory::text::sha256(content.as_bytes());
        let taken = sha != old
            && !rows(
                db,
                "SELECT 1 AS yes FROM am_connector_versions WHERE connector_id=? AND id=? AND sha256=?",
                params![connector, document, sha],
            )?
            .is_empty();
        if taken {
            db.execute(
                "DELETE FROM am_connector_versions WHERE connector_id=? AND id=? AND sha256=?",
                params![connector, document, old],
            )?;
        } else {
            db.execute(
                "UPDATE am_connector_versions SET sha256=?,content=?,metadata=? WHERE connector_id=? AND id=? AND sha256=?",
                params![sha, content, metadata, connector, document, old],
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masked(text: &str) -> String {
        redact(text).0
    }

    #[test]
    fn ordinary_text_code_and_identifiers_stay() {
        for text in [
            "The deploy targets eu-west-1 but the bucket lives in us-east-1.",
            "ssh://git@github.com/org/repo.git and git@github.com:org/repo.git",
            "https://x-access-token@github.com/org/repo",
            "commit 4f3a9c1e2b7d8a6f5e4c3b2a1908f7e6d5c4b3a2",
            "sha512 cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
            "src/components/navigation/sidebar/items/entries/lists/views/panels/layouts/frames/main.rs",
            "let re_compile_pattern_for_words = 1; let ghs_installation_token_name = 2;",
            "the pa-system-was-very-loud-at-the-concert-last-night hall",
            "let x = a::dsn::Kind; if dsn == other {} match dsn => {}",
            "DB_PASSWD=$DB_PASSWD and AWS_SECRET_ACCESS_KEY=${{ secrets.AWS }}",
            "X-Amz-Date=20261130T000000Z&X-Amz-Expires=3600",
        ] {
            let (out, count) = redact(text);
            assert_eq!((out.as_str(), count), (text, 0), "{text}");
        }
    }

    #[test]
    fn rules_applied_to_their_own_output_change_nothing() {
        let token = format!("ghs_{}_{}", "1a2B".repeat(5), jwt());
        let base64 =
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3ODk"
                .repeat(2);
        for text in [
            format!("remote https://oauth2:{token}@github.com/o/r.git"),
            "DB_PASSWD=Fake9Pass and DB_PASSWORD: \"Fake9Pass\" and \"token\":\"Fake9Tok\"".into(),
            "{\"content\":\"APP_PASSWORD: \\\"Fake9Pass\\\"\\nAPP_DSN=pg://Fake9\"}".into(),
            format!(
                "https://b.s3.amazonaws.com/k?AWSAccessKeyId=AS{}{}1234&Signature=Zm9v%2Bbar&Expires=1",
                "IA",
                "FAKE".repeat(3)
            ),
            format!(
                "SENTRY_DSN=https://{}@o1.ingest.example.com/2",
                "ab12".repeat(8)
            ),
            format!("blob {base64} end"),
            "password=hunter2 Bearer abcdefghijklmnopqrstuvwxyz0123".into(),
        ] {
            let (once, count) = redact(&text);
            assert!(count > 0, "{text}");
            assert_eq!(redact(&once), (once.clone(), 0), "{text} -> {once}");
        }
    }

    fn jwt() -> String {
        format!(
            "eyJ{}.{}.{}",
            "hbGciOiJSUzI1NiJ9", "eyJpc3MiOiIxMjMifQ", "c2lnbmF0dXJlLXZhbHVlLTEyMzQ"
        )
    }

    #[test]
    fn values_keep_their_keys_and_quotes() {
        assert_eq!(
            masked("export AWS_SECRET_ACCESS_KEY=Fake9SecretValue"),
            "export AWS_SECRET_ACCESS_KEY=[credential redacted]"
        );
        assert_eq!(
            masked("DB_PASSWORD: \"Fake9 pass\""),
            "DB_PASSWORD: \"[credential redacted]\""
        );
        assert_eq!(
            masked("{\"private_key\":\"Fake9Key\",\"n\":1}"),
            "{\"private_key\":\"[credential redacted]\",\"n\":1}"
        );
        assert_eq!(
            masked("git clone https://deploy:Fake9Pass@example.com/r.git"),
            "git clone https://[credential redacted]@example.com/r.git"
        );
        assert_eq!(
            masked("https://svc:p@ss@host/x"),
            "https://[credential redacted]@host/x"
        );
        let (out, count) = redact(
            "https://h/k?X-Amz-Credential=ASIA0FAKE%2F20261130&X-Amz-Signature=abc123def&a=b",
        );
        assert_eq!(
            out,
            "https://h/k?X-Amz-Credential=[credential redacted]&X-Amz-Signature=[credential redacted]&a=b"
        );
        assert_eq!(
            masked(
                "https://h/r?next=https%3A%2F%2Fb%2Fk%3FX-Amz-Credential%3DASIA0FAKE%252F1%26X-Amz-Signature%3Dabc123def%26a%3Db"
            ),
            "https://h/r?next=https%3A%2F%2Fb%2Fk%3FX-Amz-Credential%3D[credential redacted]%26X-Amz-Signature%3D[credential redacted]%26a%3Db"
        );
        assert_eq!(count, 2);
    }

    /// Masks every value, leaves each of `kept`, and changes nothing when
    /// applied again.
    fn check(text: &str, secrets: &[&str], kept: &[&str]) -> String {
        let (out, count) = redact(text);
        for secret in secrets {
            assert!(!out.contains(secret), "{secret} in {out}");
        }
        for keep in kept {
            assert!(out.contains(keep), "{keep} lost: {out}");
        }
        assert!(count >= secrets.len().min(1), "{text} -> {out}");
        assert_eq!(redact(&out), (out.clone(), 0), "{text} -> {out}");
        out
    }

    #[test]
    fn tokens_after_a_json_escaped_line_break_are_masked() {
        let anthropic = format!("sk-ant-api03-{}", "Qm7Xr2Lk9Vp4".repeat(2));
        let github = format!("ghp_{}", "a1B2".repeat(9));
        let aws = format!("AK{}", "IAIOSFODNN7EXAMPL1");
        let voyage = format!("pa-{}", "Xk9Lm2Qr7Vt4Wz8Np3Hs6".repeat(2));
        let bearer = "abcdefghijklmnopqrstuvwxyz0123";
        let text = format!(
            r#"{{"stdout":"key:\n{anthropic}\ntoken:\t{github}\r\n{aws}\nvoyage:\n{voyage}\nHost: x\nBearer {bearer}"}}"#
        );
        check(
            &text,
            &[
                anthropic.as_str(),
                github.as_str(),
                aws.as_str(),
                voyage.as_str(),
                bearer,
            ],
            &[r#"{"stdout":"key:\n"#, r"\ntoken:\t", r"\nvoyage:\n"],
        );
        // A base64 run after the escape keeps the escape whole.
        let base64 =
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3ODk=";
        assert_eq!(
            check(
                &format!(r#"{{"stdout":"cert:\n{base64}"}}"#),
                &[base64],
                &[]
            ),
            r#"{"stdout":"cert:\n[credential redacted]"}"#
        );
    }

    #[test]
    fn escaped_quotes_do_not_end_a_keyed_value() {
        let secret = "secretPass99";
        for text in [
            format!(r#"{{"password": "my\"{secret}"}}"#),
            format!(r#"{{"password": "\"{secret}\""}}"#),
            format!(r#"password='my\'{secret}'"#),
            // JSON-escaped once, with an escaped quote inside.
            format!(r#"{{\"password\": \"my\\\"{secret}\"}}"#),
            // JSON-escaped twice (JSON in a command, in a tool input).
            format!(r#"{{"command":"curl -d '{{\\\"password\\\":\\\"{secret}\\\"}}'"}}"#),
        ] {
            check(&text, &[secret, "my"], &["password"]);
        }
        assert_eq!(
            masked(r#"{"password": "my\"secretPass99", "n": 1}"#),
            r#"{"password": "[credential redacted]", "n": 1}"#
        );
        assert_eq!(
            masked(r#"{\"password\": \"a\\\\\", \"n\": 1}"#),
            r#"{\"password\": \"[credential redacted]\", \"n\": 1}"#,
            "an escaped backslash ends the value"
        );
    }

    #[test]
    fn camel_and_kebab_key_names_are_keyed() {
        let value = "wJalrXUtnFEMI7K7MDENGbPxRfiCYEXAMPLEKEY";
        for text in [
            format!(r#"{{"secretAccessKey": "{value}"}}"#),
            format!("aws configure set --secret-access-key={value}"),
            format!("X-Secret-Key: {value}"),
            format!("privateKey: '{value}'"),
            format!("accessKey={value}"),
        ] {
            check(&text, &[value], &[]);
        }
    }

    #[test]
    fn authorization_schemes_go_with_their_credentials() {
        let token = "abcdefghijklmnopqrstuvwxyz0123";
        assert_eq!(
            check(&format!("access_token: Bearer {token}"), &[token], &[]),
            "access_token: [credential redacted]"
        );
        let basic = "dXNlcjpTdXBlclNlY3JldFBhc3N3b3JkOTk=";
        assert_eq!(
            check(&format!("> Authorization: Basic {basic}"), &[basic], &[]),
            "> Authorization: Basic [credential redacted]"
        );
        for text in [
            "Basic configuration lives in config.toml",
            "it uses basic HTTP/1.1 framing",
        ] {
            assert_eq!(redact(text), (text.to_string(), 0), "{text}");
        }
    }

    #[test]
    fn a_cut_off_key_block_hides_its_key_lines_only() {
        // Code that names the header keeps everything after it.
        let code = "if line.starts_with(\"-----BEGIN PRIVATE KEY-----\") {\n    return parse_pem(line);\n}\nThe parser is done.";
        let out = masked(code);
        assert!(!out.contains("BEGIN PRIVATE KEY"), "{out}");
        assert!(
            out.ends_with("\") {\n    return parse_pem(line);\n}\nThe parser is done."),
            "{out}"
        );
        let line = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";
        let tail = "MZYbRa0Pk7Iq8lHw2XaQ1Y5";
        for (text, rest) in [
            (
                format!(
                    "-----BEGIN RSA PRIVATE KEY-----\n{line}\n{line}\n{tail}\n\nThe output was cut off."
                ),
                "\n\nThe output was cut off.",
            ),
            (
                format!(r#"{{"stdout":"-----BEGIN PRIVATE KEY-----\n{line}\n{tail}","exit":0}}"#),
                r#"","exit":0}"#,
            ),
        ] {
            let out = check(&text, &[line, tail], &[rest]);
            assert!(out.ends_with(rest), "{out}");
        }
    }

    #[test]
    fn presigned_parameters_after_an_escaped_ampersand_are_masked() {
        let credential = format!("AS{}", "IAQ7X2M9K4V8R3T6P1%2F20261130");
        let signature = "9f8e7d6c5b4a39281706f5e4d3c2b1a0";
        let text = format!(
            r#"{{"url":"https://b.s3.amazonaws.com/k?X-Amz-Algorithm=AWS4-HMAC-SHA256\u0026X-Amz-Credential={credential}\u0026X-Amz-Signature={signature}\u0026sig={signature}"}}"#
        );
        check(
            &text,
            &[credential.as_str(), signature],
            &[r"\u0026X-Amz-Signature="],
        );
    }

    #[test]
    fn fixed_length_tokens_end_at_a_boundary() {
        let text = "const ASIAPACIFICREGIONCONFIGURATION: usize = 1;";
        assert_eq!(redact(text), (text.to_string(), 0));
    }

    #[test]
    fn wrapped_base64_ends_before_the_next_line_of_prose() {
        let line = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0";
        let next = "NTY3ODlBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWmFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6";
        assert_eq!(
            check(
                &format!("{line}\n{next}\nDone deploying service."),
                &[line, next],
                &[]
            ),
            "[credential redacted]\nDone deploying service."
        );
        let single = format!("{line}{next}");
        assert_eq!(
            check(
                &format!(r#"{{"stdout":"{single}\nok"}}"#),
                &[single.as_str()],
                &[]
            ),
            r#"{"stdout":"[credential redacted]\nok"}"#
        );
        // Lines of different lengths are not one run; each long one is.
        let other = format!("{next}Zm9vYmFy");
        let out = check(
            &format!("{single}\n{other}\n{line}"),
            &[single.as_str(), other.as_str()],
            &[line],
        );
        assert_eq!(
            out,
            format!("[credential redacted]\n[credential redacted]\n{line}")
        );
    }

    #[test]
    fn stored_metadata_that_is_not_an_object_is_replaced() {
        for metadata in ["", "null", "[]", "not json"] {
            let (content, metadata, changed) =
                rework("export DB_PASSWD=Fake9Pass", metadata).unwrap();
            assert_eq!(content, "export DB_PASSWD=[credential redacted]");
            assert!(changed);
            assert!(
                metadata.contains(&format!("\"redaction_rules\":\"{REDACTION_RULES}\"")),
                "{metadata}"
            );
        }
        // A change in the provider metadata alone is a change.
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let stored = serde_json::json!({"title":"T","provider_metadata":{"git_branch":format!("fix/{token}")}});
        let (_, metadata, changed) = rework("plain text", &stored.to_string()).unwrap();
        assert!(changed && !metadata.contains(&token), "{metadata}");
        let (_, again, changed) = rework("plain text", &metadata).unwrap();
        assert!(
            !changed && again.contains("\"credentials_redacted\":1"),
            "{again}"
        );
    }

    #[test]
    fn escaped_quotes_inside_values_escaped_twice_or_single_quoted() {
        let secret = "secretPass99";
        for text in [
            // `{"password":"my\"secretPass99"}` escaped twice.
            format!(r#"{{"command":"curl -d '{{\\\"password\\\":\\\"my\\\\\\\"{secret}\\\"}}'"}}"#),
            format!(r#"{{"command":"curl -d '{{\\\"password\\\":\\\"\\\\\\\"{secret}\\\"}}'"}}"#),
            format!(r#"password=\'my\\\'{secret}\'"#),
        ] {
            check(&text, &[secret], &["password"]);
        }
        // The value ends at its own closing quote: the next key stays.
        assert_eq!(
            masked(r#"\\\"password\\\":\\\"a\\\\\\\"b\\\",\\\"user\\\":\\\"me\\\""#),
            r#"\\\"password\\\":\\\"[credential redacted]\\\",\\\"user\\\":\\\"me\\\""#
        );
        // A scheme word before a template is no credential.
        for text in [
            "access_token: Bearer $ACCESS_TOKEN",
            "api_token: Bearer ${SECRET_TOKEN}",
        ] {
            assert_eq!(redact(text), (text.to_string(), 0), "{text}");
        }
    }

    #[test]
    fn basic_credentials_decode_to_a_user_and_password() {
        for text in [
            "## Basic Settings",
            "## Basic Examples",
            "## Basic Overview",
            "Basic Installation steps",
            "Basic Requirements",
        ] {
            assert_eq!(redact(text), (text.to_string(), 0), "{text}");
        }
        let basic = "dXNlcjpTdXBlclNlY3JldFBhc3N3b3JkOTk=";
        assert_eq!(
            check(&format!("Authorization: Basic {basic}"), &[basic], &[]),
            "Authorization: Basic [credential redacted]"
        );
    }

    #[test]
    fn token_formats_end_at_any_character_but_a_letter_or_digit() {
        let google = format!("AI{}", "zaSy0aGmWKa4JsXZ-HjV7n9Pq2Lm8Kr4Tv6X-");
        assert_eq!(google.len(), 39);
        let aws = format!("AK{}", "IAIOSFODNN7EXAMPL1");
        for (text, secret, kept) in [
            (
                format!("curl \"https://maps.example.com/api?address=NYC&key={google}\""),
                google.as_str(),
                "\"",
            ),
            (format!("id={aws}_backup"), aws.as_str(), "_backup"),
        ] {
            let out = check(&text, &[secret], &[kept]);
            assert!(out.contains(MARKER), "{out}");
        }
    }

    #[test]
    fn wrapped_base64_is_grouped_by_line_width() {
        let line = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0";
        let next = "NTY3ODlBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWmFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6";
        // A shorter, unpadded last line followed by prose.
        let short = &next[..52];
        assert_eq!(
            check(
                &format!("{line}\n{short}\nDone deploying service."),
                &[line, short],
                &[]
            ),
            "[credential redacted]\nDone deploying service."
        );
        // A line of another width before the run (a path) stays alone.
        let path = "/Users/alice/projects/backend/config/production";
        let end = "MTIzNDU2Nzg5MGFiY2RlZmdo==";
        assert_eq!(
            check(
                &format!("{path}\n{line}\n{next}\n{end}"),
                &[line, next, end],
                &[path]
            ),
            format!("{path}\n[credential redacted]")
        );
        // A longer line after the run is not its last line.
        let whole = format!("{line}{next}");
        let (first, second) = (&whole[..64], &whole[64..128]);
        let longer = &whole[76..144];
        assert_eq!(
            check(
                &format!("{first}\n{second}\n{longer}"),
                &[first, second],
                &[longer]
            ),
            format!("[credential redacted]\n{longer}")
        );
        // The first word of the next line is not taken.
        for after in [
            "INFO: service deployed.",
            "2026-11-30 12:00:00 deployed",
            "HTTP/1.1 200 OK",
        ] {
            assert_eq!(
                check(&format!("{line}\n{next}\n{after}"), &[line, next], &[after]),
                format!("[credential redacted]\n{after}")
            );
        }
    }

    #[test]
    fn key_blocks_with_armor_headers_indentation_or_code_around_them() {
        let line = "lQdGBGZ1k2sBEAC7VJTUt9Us8cKjMZYbRa0Pk7Iq8lHw2XaQ1Y5a1B2c3D4e5F6g";
        let tail = "MZYbRa0Pk7Iq8lHw2XaQ1Y5";
        // A cut-off OpenPGP block with armor headers.
        assert_eq!(
            check(
                &format!(
                    "-----BEGIN PGP PRIVATE KEY BLOCK-----\nVersion: GnuPG v2\nComment: work\n\n{line}"
                ),
                &[line],
                &[]
            ),
            MARKER
        );
        // An indented block (YAML) that is cut off.
        assert_eq!(
            check(
                &format!(
                    "private_key: |\n  -----BEGIN PRIVATE KEY-----\n  {line}\n  {tail}\nnext: value"
                ),
                &[line, tail],
                &["next: value"]
            ),
            "private_key: |\n  [credential redacted]\nnext: value"
        );
        // Code that names both lines keeps what lies between them.
        let code = "if line.starts_with(\"-----BEGIN PRIVATE KEY-----\") {\n    return parse_pem_body(lines);\n} else if line.starts_with(\"-----END PRIVATE KEY-----\") {\n    return finish_pem();\n}";
        let out = masked(code);
        assert!(!out.contains("BEGIN PRIVATE KEY"), "{out}");
        assert!(
            out.contains("return parse_pem_body(lines);") && out.contains("finish_pem"),
            "{out}"
        );
        assert_eq!(redact(&out), (out.clone(), 0));
        // A key written as joined string literals is still one block.
        assert_eq!(
            check(
                &format!(
                    "const KEY = \"-----BEGIN PRIVATE KEY-----\\n\" +\n  \"{line}\\n\" +\n  \"{tail}\\n\" +\n  \"-----END PRIVATE KEY-----\";"
                ),
                &[line, tail],
                &[]
            ),
            "const KEY = \"[credential redacted]\";"
        );
    }

    /// Final review: an empty value escaped twice does not hide the key after
    /// it, and a path line before a narrower wrapped block neither takes the
    /// block's first line nor leaves its end unmasked.
    #[test]
    fn an_empty_escaped_value_and_a_path_before_a_block_leak_nothing() {
        let secret = ["REALSECRET", "VALUE123456"].concat();
        let text = format!(
            r#"\\\"password\\\":\\\"\\\",\\\"api_key\\\":\\\"{secret}\\\""#
        );
        let out = masked(&text);
        assert!(!out.contains(&secret), "{out}");
        assert!(out.starts_with(r#"\\\"password\\\":\\\"\\\""#), "{out}");

        let path = "/Users/alice/myprojects/backendservice/configuration/production/database/app";
        let lines = [
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2",
            "NTY3ODlBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWmFiY2RlZmdoaWprbG1ub3Bx",
            "MTIzNDU2==",
        ];
        let text = format!("{path}\n{}", lines.join("\n"));
        let out = masked(&text);
        assert!(out.starts_with(path), "{out}");
        for line in lines {
            assert!(!out.contains(line), "{out}");
        }
    }
}
