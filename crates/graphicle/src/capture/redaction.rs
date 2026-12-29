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
//!    what begins code (`$VAR`, `::`, `==`, `=>`, `&`, brackets). In code the
//!    quoted value also follows `:=`, `=>` or a type (`key: string = "…"`),
//!    and a bare value that is a type or a call (`password: string`,
//!    `token = next_token()`) stays ([`code_value`]);
//!    before them the forms without a `name = value` ([`forms`]): options of
//!    a command line (`curl -u user:…`, `--password …`, `mysql -p…`), a
//!    program's own ones only where a command starts ([`commands`]), names
//!    in `_PASS` and `_PWD`, a connection string's `Pwd`, `.netrc` lines, XML
//!    elements and YAML blocks, and the names that stand apart from their
//!    value ([`settings`]): `["NAME"] = "…"`, `setenv("NAME", "…")`, a `name`
//!    and a `value` in JSON or YAML, `ENV NAME …`, `PASSWORD '…'` in SQL;
//! 3. `Bearer` tokens and `Basic` credentials;
//! 4. presigned-URL parameters (`AWSAccessKeyId`, `Signature`,
//!    `X-Amz-Credential`, `X-Amz-Signature`, `X-Amz-Security-Token`, their
//!    Google equivalents and Azure's `sig`), also after a JSON-escaped `&`
//!    (`\u0026`);
//! 5. URL userinfo (`scheme://user:password@host`, and `scheme://TOKEN@host`
//!    unless the name is a short plain user name such as `git`);
//! 6. cookies: the values of a `Cookie` header, the first value of a
//!    `Set-Cookie` header, and those of a cookie passed to `curl`
//!    ([`mask_cookies`]);
//! 7. token formats: AWS key ids, GitHub tokens (also the installation token
//!    with a JWT, `ghs_<id>_<jwt>`, and `ghr_`), GitHub fine-grained tokens,
//!    OpenAI and Anthropic keys, Slack, Stripe, Google API keys, GitLab, JWTs
//!    (also with a tiny payload), Voyage `pa-`, Resend `re_` and Supabase
//!    `sb_secret_` keys, the vendors of [`PREFIXED`] (npm, Hugging Face,
//!    Docker, Groq, Databricks, Slack app tokens and others) and Slack and
//!    Discord webhook URLs;
//! 8. base64 runs of 80 or more characters, also when wrapped over lines;
//! 9. the code graph's shape rule ([`graphicle::security::redact_secrets`]) as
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

mod commands;
mod forms;
mod settings;

/// What a masked credential becomes.
pub(crate) const MARKER: &str = "[credential redacted]";
/// What the code graph's rule leaves.
const NET_MARKER: &str = graphicle::security::REDACTED_MARKER;
/// Version of these rules, recorded on every captured document
/// (`capture_policy.redaction_rules`). Stored turns without it are cleaned
/// again when the store is opened ([`redact_stored`]); a change to the rules
/// that should reach stored turns changes it.
pub const REDACTION_RULES: &str = "2026-12-24";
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
        r"|anon[_-]?key|private[_-]?key|api[_-]?key|secret[_-]?key[_-]?base",
        r"|(?:encryption|signing|master|account|jwt|hmac)[_-]?key",
        r"|passwd|password|passphrase|credentials?|dsn|secret|token)",
        // The operator: a type and `=`, Go's `:=`, `=>`, else `:` or `=`.
        r#"(?:(?P<typed>\??[ \t]*:[ \t]*(?:&[ \t]*(?:'[a-z_]+[ \t]+)?)?(?:"#,
        r#"(?:Option|Optional|Final|ClassVar|Readonly)[<\[]&?(?:'[a-z_]+[ \t]+)?(?:str|string|bytes)[>\]]"#,
        r#"|Final|str|string|bytes|text|any|unknown|SecretStr|CharSequence)"#,
        r#"(?:[ \t]*\|[ \t]*(?:string|null|undefined|None))*[ \t]*=[ \t]*)"#,
        r#"|(?:\\*["'])?[ \t]*(?P<code>:=|=>)[ \t]*|(?:\\*["'])?[ \t]*[:=][ \t]*)"#,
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

/// Vendor tokens whose prefix and length are published or fixed by the
/// vendor (the list was compared with claude-mem's
/// `src/utils/redaction.ts`). Each alternative names the characters and the
/// least length of what follows the prefix, so an identifier that only
/// starts the same way (`npm_config_cache`, `hf_hub_download`,
/// `gsk_render_node_unref`) is not one: its words are cut by `_`. What is
/// left to chance is decided by [`prefixed_token`].
static PREFIXED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|\\[nrt]|[^A-Za-z0-9])(?P<v>",
        // Package registries, model hubs and inference providers.
        r"npm_[A-Za-z0-9]{36,}|pypi-AgE[A-Za-z0-9_-]{50,}|hf_[A-Za-z0-9]{30,}",
        r"|gsk_[A-Za-z0-9]{48,}|xai-[A-Za-z0-9_]{70,}|pplx-[A-Za-z0-9]{48,}",
        r"|nvapi-[A-Za-z0-9_-]{32,}|r8_[A-Za-z0-9]{37,}",
        // Slack app-level tokens; Docker Hub personal and organization tokens.
        r"|xapp-[0-9]-[A-Z0-9]{8,}-[0-9]{8,}-[a-f0-9]{32,}",
        r"|dckr_(?:pat|oat)_[A-Za-z0-9_-]{27,}",
        // Databricks personal access tokens and OAuth secrets.
        r"|(?:dapi|dose)[a-f0-9]{32}(?:-[0-9]{1,2})?",
        // GitLab deploy, runner and other tokens (`glpat-` is in `TOKENS`).
        r"|gl(?:dt|rt|ptt|cbt|ft|imt|oas|soat|agent)-[A-Za-z0-9_-]{20,}(?:\.[A-Za-z0-9_-]+)*",
        // Hosting, storage and secrets.
        r"|do[opr]_v1_[a-f0-9]{64}|HRKU-AA[A-Za-z0-9_-]{50,}|pul-[a-f0-9]{40}",
        r"|hv[sbr]\.[A-Za-z0-9_-]{24,}|dp\.(?:pt|st|ct|sa|scim|audit)\.(?:[a-z0-9_-]+\.)?[A-Za-z0-9]{40,}",
        r"|sbp_[a-f0-9]{40}|tskey-[a-z]+-[A-Za-z0-9]{8,}-[A-Za-z0-9]{20,}|AGE-SECRET-KEY-1[0-9A-Z]{58}",
        // Work tools, mail, payments and monitoring.
        r"|lin_api_[A-Za-z0-9]{40,}|ntn_[A-Za-z0-9]{40,}|figd_[A-Za-z0-9_-]{36,}",
        r"|pat[A-Za-z0-9]{14}\.[a-f0-9]{64}|ATATT3[A-Za-z0-9_=-]{100,}|PMAK-[a-f0-9]{24}-[a-f0-9]{34}",
        r"|SG\.[A-Za-z0-9_-]{20,24}\.[A-Za-z0-9_-]{40,}|shp(?:at|ca|pa|ss|ua)_[a-fA-F0-9]{32}",
        r"|whsec_[A-Za-z0-9+/]{32,}={0,2}",
        r"|sntryu_[a-f0-9]{64}|sntrys_[A-Za-z0-9+/]{20,}={0,2}_[A-Za-z0-9+/]{40,}",
        r"|glsa_[A-Za-z0-9]{32}_[A-Fa-f0-9]{8}|glc_[A-Za-z0-9+/]{32,}={0,2}",
        // Google OAuth access tokens.
        r"|ya29\.[A-Za-z0-9_.-]{20,})",
    ))
    .unwrap()
});

/// Whether a [`PREFIXED`] match was generated rather than written. A written
/// name is lower-case words joined by `-`, `_` or `.`
/// (`nvapi-v2-compatible-endpoint`), or words with a capital each
/// (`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`): generated text has a digit, or,
/// in the formats that may hold none, capitals side by side in several places.
fn prefixed_token(token: &str) -> bool {
    // The digit of these prefixes says nothing about what follows.
    if token.starts_with("r8_") || token.starts_with("ya29.") {
        return token
            .split_once(['_', '.'])
            .is_some_and(|(_, body)| generated_key(body));
    }
    let word = |part: &str| {
        part.len() >= 4
            && part.bytes().all(|b| b.is_ascii_lowercase())
            && !part.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if !has_upper(token)
        && token.split(['-', '_', '.', '/']).skip(1).any(word)
        && !token.starts_with("lin_api_")
    {
        return false;
    }
    has_digit(token)
        || (has_lower(token)
            && token
                .as_bytes()
                .windows(2)
                .filter(|pair| pair.iter().all(u8::is_ascii_uppercase))
                .count()
                >= 3)
}

/// The secret part of a Slack or Discord webhook URL: whoever holds it may
/// post to the channel.
static WEBHOOK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i:hooks\.slack\.com)/(?:services|workflows|triggers)/[TE][A-Z0-9]+/[A-Z0-9]+/(?:[0-9]+/)?(?P<v>[A-Za-z0-9]{20,})",
        r"|(?i:discord(?:app)?\.com)/api/(?:v[0-9]+/)?webhooks/[0-9]{15,20}/(?P<q>[A-Za-z0-9_-]{50,})",
    ))
    .unwrap()
});

/// What a cookie list follows: a `Cookie` or `Set-Cookie` header, as text,
/// as a JSON or code field, or escaped inside either.
static COOKIE_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)(?:^|\\[nrt]|[^A-Za-z0-9_-])(?:(?P<set>set-cookie2?)|cookie)(?:\\*["'])?"#,
        r#"[ \t]*:[ \t]*(?P<list>\[\s*)?(?:\\*["'`])?"#,
    ))
    .unwrap()
});

/// The same for a cookie passed to `curl` (`-b`, `--cookie`), on the
/// command's own line.
static COOKIE_OPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bcurl(?:[^\r\n\\]|\\[^nr\r\n])*?[ \t](?:-b[ \t]*|--cookie[ \t=]+)(?:\\*["'`])?"#)
        .unwrap()
});

/// A cookie's name and `=` (RFC 6265: a token).
fn cookie_name(text: &str) -> Option<usize> {
    let end = text.find(|c: char| {
        !(c.is_ascii_alphanumeric()
            || matches!(
                c,
                '!' | '#' | '%' | '*' | '+' | '-' | '.' | '^' | '_' | '|' | '~'
            ))
    })?;
    (end > 0 && text[end..].starts_with('=')).then_some(end + 1)
}

/// A cookie value that says nothing secret: an attribute's (`Max-Age=3600`)
/// or a flag's (`present=false` in a log line).
fn plain_cookie(value: &str) -> bool {
    ["true", "false", "none", "null"].contains(&value)
        || (value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()))
}

/// The value at the start of `rest`: where it begins (after an opening quote)
/// and ends, and where the text goes on after it. It ends at `;`, white space,
/// a quote or a backslash; one in quotes ends at its closing quote.
fn cookie_value(rest: &str) -> (usize, usize, usize) {
    let ends = |c: char| matches!(c, ';' | '\\' | '"' | '\'' | '`') || c.is_whitespace();
    if let Some(quoted) = rest.strip_prefix('"')
        && let Some(end) = quoted.find(ends)
        && end > 0
        && quoted[end..].starts_with('"')
    {
        return (1, end + 1, end + 2);
    }
    let end = if rest.starts_with(MARKER) {
        MARKER.len()
    } else {
        rest.find(ends).unwrap_or(rest.len())
    };
    (0, end, end)
}

/// Mask cookie values after `rule` ([`COOKIE_HEADER`], [`COOKIE_OPTION`]):
/// every `name=value` of a `Cookie` list, the first of a `Set-Cookie` (its
/// attributes stay), and the same in each string of a JSON list of them.
/// Names stay. A value that begins as a template does (`$SID`, `${sid}`,
/// `{sid}`, `<sid>`, `%s`) stays, and so does anything after the header that
/// is no `name=value` (`cookie: string`, `Cookie: none`).
fn mask_cookies(text: &str, rule: &Regex, masked: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut last, mut from) = (0, 0);
    while let Some(found) = rule.captures_at(text, from) {
        let whole = found.get(0).expect("the whole match");
        if whole.as_str().starts_with("curl")
            && [" && ", " || ", " | ", "; "]
                .iter()
                .any(|next| whole.as_str().contains(next))
        {
            // The option is another command's, and so it is for every `curl`
            // before that command.
            let other = [" && ", " || ", " | ", "; "]
                .iter()
                .filter_map(|next| whole.as_str().rfind(next))
                .max();
            from = whole.start() + other.unwrap_or_default().max("curl".len());
            continue;
        }
        let single = found.name("set").is_some();
        let mut at = whole.end();
        loop {
            while let Some(name) = cookie_name(&text[at..]) {
                let value = at + name;
                let rest = &text[value..];
                let (start, end, next) = cookie_value(rest);
                let held = &rest[start..end];
                let template = held.starts_with(['{', '<', '[', '='])
                    || held.starts_with("%s")
                    || held
                        .strip_prefix('$')
                        .is_some_and(|name| !name.starts_with(|c: char| c.is_ascii_digit()));
                if !held.is_empty() && !template && !plain_cookie(held) {
                    out.push_str(&text[last..value + start]);
                    out.push_str(MARKER);
                    last = value + end;
                    masked.push(held.to_string());
                }
                at = value + next;
                if single || !text[at..].starts_with(';') {
                    break;
                }
                at += 1;
                at += text[at..]
                    .bytes()
                    .take_while(|b| matches!(b, b' ' | b'\t'))
                    .count();
            }
            // The next string of a JSON list.
            let next = found.name("list").and_then(|_| {
                let rest = &text[at..];
                let close = rest
                    .find(['"', '\n', ']'])
                    .filter(|i| rest[*i..].starts_with('"'))?;
                let comma = rest[close + 1..].trim_start().strip_prefix(',')?;
                let open = comma.trim_start().strip_prefix('"')?;
                Some(text.len() - open.len())
            });
            match next {
                Some(next) => at = next,
                None => break,
            }
        }
        from = at.max(whole.end());
    }
    out.push_str(&text[last..]);
    out
}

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
fn mask(text: &str, rule: &Regex, accept: fn(&str) -> bool, masked: &mut Vec<String>) -> String {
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
        masked.push(value.as_str().to_string());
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

/// Names of [`KEYED`] that code gives to objects, labels and settings as often
/// as to a key written out.
static VARIED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:(?P<key>(?:encryption|signing|master|account|jwt|hmac)[_-]?key|key[_-]?base)|passphrase)",
        r#"(?:\\*["'])?[ \t]*[:=][ \t]*(?:\\*["'])?$"#,
    ))
    .unwrap()
});

/// A shell's variable in quotes (`PGPASSWORD="$DB_PASSWORD"`, `"${TOKEN}"`,
/// `"${TOKEN:-}"`). In small letters `$ecret` may be a password.
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:\$[A-Z_][A-Z0-9_]{2,}|\$\{[A-Za-z_][A-Za-z0-9_]*",
        r"(?:\}|:?[=+-](?:\$\{?[A-Za-z0-9_]+\}?)?\}?))$",
    ))
    .unwrap()
});

/// Whether the value of a shell's `${NAME:-value}` holds none: it is empty,
/// another variable, or the message of `${NAME:?message}`.
fn shell_default(before: &str, value: &str) -> bool {
    before.starts_with('{')
        && before.ends_with(':')
        && (value.starts_with('?')
            || value
                .strip_prefix(['-', '=', '+'])
                .is_some_and(|value| value.is_empty() || value.starts_with(['}', '$'])))
}

/// Mask the values of [`KEYED`]: a quoted value through its own closing
/// quote ([`quoted_end`], so an escaped quote inside, at any level of
/// escaping, does not end it), a bare value as matched. A bare scheme word
/// alone (`Bearer $TOKEN`, where the token is a template) stays, and for a
/// model so does a value that is code or a word ([`credential_value`]).
fn mask_keyed(text: &str, reader: Reader, masked: &mut Vec<String>) -> String {
    // A match never leaves its line, and most lines name no credential: only
    // those that do are searched, so that a request of several megabytes is
    // cleaned quickly.
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if KEY_NAME.is_match(line) {
            out.push_str(&mask_keyed_line(line, reader, masked));
        } else {
            out.push_str(line);
        }
    }
    out
}

/// What every key name of [`KEYED`] holds.
static KEY_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)key|passw|passphrase|credential|dsn|secret|token").unwrap());

/// [`mask_keyed`] of one line, with its line break.
fn mask_keyed_line(text: &str, reader: Reader, masked: &mut Vec<String>) -> String {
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
            // After a type, `=>` or Go's `:=` a bare word is code; a
            // Makefile's `NAME := value` is not.
            if found.name("typed").is_some()
                || found.name("code").is_some_and(|code| {
                    let name = &text[whole.start()..code.start()];
                    code.as_str() == "=>" || has_lower(name) || !has_upper(name)
                })
            {
                continue;
            }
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
        if reader == Reader::Store
            && found.name("v").is_some()
            && code_value(
                &text[whole.start()..value.start()],
                &text[value.start()..end],
            )
        {
            continue;
        }
        // `MYSQL_ALLOW_EMPTY_PASSWORD=yes` is a switch.
        if ["true", "false", "yes", "no"]
            .iter()
            .any(|word| text[value.start()..end].eq_ignore_ascii_case(word))
        {
            continue;
        }
        // A value after a type, `:=` or `=>` is a string of code: often a name
        // or a word (`Kind::Secret => "secret"`).
        let in_code = found.name("typed").is_some() || found.name("code").is_some();
        let before = &text[whole.start()..value.start()];
        // A Makefile's `NAME := value` is read as `NAME=value`.
        let before = if in_code { before.trim_end() } else { before };
        let held = &text[value.start()..end];
        if shell_default(before, held) || VARIABLE.is_match(held) {
            continue;
        }
        // `signingKey: Jwk | undefined`, `masterKey = keys.master` are code,
        // `"account_key": "The key of the account"` is a label.
        let bare = found.name("v").is_some();
        let named = VARIED.captures(before).is_some_and(|name| {
            if bare {
                !before.ends_with('=')
            } else {
                name.name("key").is_some()
            }
        });
        if (reader == Reader::Model || in_code || named)
            && !credential_value(
                before,
                &text[value.start()..end],
                found.name("v").is_none(),
                &text[end..],
            )
        {
            continue;
        }
        out.push_str(&text[last..value.start()]);
        out.push_str(MARKER);
        masked.push(text[value.start()..end].to_string());
        last = end;
        pos = pos.max(end);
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
fn mask_pem(text: &str, masked: &mut Vec<String>) -> String {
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
        masked.push(text[begin.start()..end].to_string());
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
fn mask_base64(text: &str, masked: &mut Vec<String>) -> String {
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
        let mut ranges: Vec<(usize, usize)> = Vec::new();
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
            if base64_run(&run[start..end]) && !(start == 0 && integrity(&text[..value.start()])) {
                ranges.push((start, end));
                first = next;
            } else if tail {
                // The last line may begin a run of its own.
                first = next - 1;
            } else {
                first = next;
            }
        }
        for (start, end) in ranges {
            out.push_str(&text[last..value.start() + start]);
            out.push_str(MARKER);
            masked.push(run[start..end].to_string());
            last = value.start() + end;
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

/// Whether what precedes a base64 run says that it is a subresource
/// integrity digest (`sha512-…` in a lock file): public, not a credential.
fn integrity(before: &str) -> bool {
    ["sha256-", "sha384-", "sha512-"]
        .iter()
        .any(|algorithm| before.ends_with(algorithm))
}

/// Longest line the code graph's rule is applied to. Its engine backtracks,
/// and a line it cannot finish comes back redacted whole; longer lines (a
/// large tool output on one line) keep the rules above only.
const NET_LINE_MAX: usize = 32 * 1024;
const NET_OVERLAP: usize = 2048;
const NET_STEP_BACK: usize = 2048;

fn ends_with_auth_prefix(prefix: &str) -> bool {
    let trimmed = prefix.trim_end_matches([' ', '\t']);
    let word = trimmed
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .next()
        .unwrap_or("");
    matches!(
        word.to_ascii_lowercase().as_str(),
        "bearer" | "basic" | "token" | "apikey" | "api-key" | "api_key"
    )
}

fn push_long_line(line: &str, out: &mut String) {
    let mut pos = 0;
    let len = line.len();
    while pos < len {
        if len - pos <= NET_LINE_MAX {
            if NET_HINT.is_match(&line[pos..]) {
                out.push_str(&graphicle::security::redact_secrets(&line[pos..]));
            } else {
                out.push_str(&line[pos..]);
            }
            break;
        }
        let max_end = line.floor_char_boundary(pos + NET_LINE_MAX);
        let min_end = line.ceil_char_boundary(pos + NET_LINE_MAX / 2);
        let safe_ws = line[min_end..max_end]
            .rmatch_indices([' ', '\t'])
            .find_map(|(rel, ch)| {
                let abs = min_end + rel;
                if !ends_with_auth_prefix(&line[pos..abs]) {
                    Some(abs + ch.len())
                } else {
                    None
                }
            });
        if let Some(split) = safe_ws {
            if NET_HINT.is_match(&line[pos..split]) {
                out.push_str(&graphicle::security::redact_secrets(&line[pos..split]));
            } else {
                out.push_str(&line[pos..split]);
            }
            pos = split;
            continue;
        }

        let mut end = max_end;
        let mut handled = false;
        while end >= min_end {
            let window = &line[pos..end];
            let redacted = if NET_HINT.is_match(window) {
                graphicle::security::redact_secrets(window)
            } else {
                window.to_string()
            };
            let tail_start = window.floor_char_boundary(window.len().saturating_sub(NET_OVERLAP));
            let tail = &window[tail_start..];
            if !tail.is_empty() && redacted.ends_with(tail) {
                let prefix_len = redacted.len() - tail.len();
                out.push_str(&redacted[..prefix_len]);
                pos += tail_start;
                handled = true;
                break;
            }
            if end == min_end {
                break;
            }
            end = line
                .floor_char_boundary(end.saturating_sub(NET_STEP_BACK))
                .max(min_end);
        }
        if handled {
            continue;
        }

        let json_split = line[min_end..max_end]
            .rmatch_indices([',', '}', ']', '{', '[', '"', '\''])
            .next()
            .map(|(rel, ch)| min_end + rel + ch.len())
            .unwrap_or(max_end);
        if NET_HINT.is_match(&line[pos..json_split]) {
            out.push_str(&graphicle::security::redact_secrets(&line[pos..json_split]));
        } else {
            out.push_str(&line[pos..json_split]);
        }
        pos = json_split;
    }
}

/// What every shape of the code graph's rule holds. Its engine is slow (two
/// seconds a megabyte), so a line without any of these is not given to it; a
/// shape added to that rule needs its literal here
/// (`the_net_sees_every_shape_of_the_graphs_rule`).
static NET_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"AKIA|ASIA|gh[pousr]_|github_pat_|xox[abeoprs]-|[sr]k_(?:live|test)_|sk-|AIza|eyJ|Bearer |://|PRIVATE KEY",
    )
    .unwrap()
});

/// [`graphicle::security::redact_secrets`] on each line, scanning lines longer
/// than [`NET_LINE_MAX`] in bounded overlapping windows so long single-line
/// JSON payloads never bypass secret redaction. A JSON-escaped line break
/// (`\\n`) ends a line too, so a line of serialized tool input is searched
/// line by line as its text is (and a cut-off key header there hides one
/// line, not the rest).
fn net(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut push = |line: &str| {
        if !NET_HINT.is_match(line) {
            out.push_str(line);
        } else if line.len() <= NET_LINE_MAX {
            out.push_str(&graphicle::security::redact_secrets(line));
        } else {
            push_long_line(line, &mut out);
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

/// Who reads the masked text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reader {
    /// The store: a captured turn, where a value after a credential's name is
    /// masked unless it is plainly a type or a call ([`code_value`]).
    Store,
    /// A model that is asked about code: `let token = next(input);` must stay
    /// code ([`credential_value`]).
    Model,
}

/// The name of a type, or of no value.
static TYPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?i:string|str|number|int|integer|bool|boolean|any|object|none|null|nil|undefined",
        r"|unknown|never|void|bytes|bytearray|secretstr|true|false)$",
    ))
    .unwrap()
});

/// A word of code that begins an expression.
const EXPRESSION: [&str; 9] = [
    "await", "new", "yield", "typeof", "lambda", "match", "if", "try", "not",
];

/// The start of a call, an index or a generic type: a name of words joined
/// by `.`, `::`, `->` or `?.`, then `(`, `[` or `<`.
static CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?P<name>[A-Za-z_][A-Za-z0-9_]*(?:(?:\.|::|->|\?\.)[A-Za-z_][A-Za-z0-9_]*)*)!?(?:\(|\[|<)").unwrap()
});

/// Whether the bare value after a credential's name is plainly code: a type
/// (`password: string;`, `token: Option<Token>`), a literal without content
/// (`pass = true`, `token: null`) or a call (`token = next_token()`,
/// `secret = os.environ["X"]`). `before` is the match up to the value: after
/// `NAME=`, as a shell or an environment file writes it, nothing is code.
fn code_value(before: &str, value: &str) -> bool {
    let name = before.trim_end_matches(['=', ':', ' ', '\t', '"', '\'', '\\']);
    if before.ends_with('=') && has_upper(name) && !has_lower(name) {
        return false;
    }
    let bare = value.trim_end_matches([',', ';', ')', ']', '}', '?', '.']);
    if EXPRESSION.contains(&bare) || bare.split('|').all(|part| TYPE.is_match(part)) {
        return true;
    }
    let Some(call) = CALL.captures(value) else {
        return false;
    };
    // `Tr0ub(dor` is a password: a name that mixes capitals and digits is
    // none of code's usual ones. After the last bracket only what goes on.
    let name = &call["name"];
    let mixed = has_digit(name) && has_upper(name);
    let rest = value
        .rfind([')', ']', '>'])
        .map_or("", |at| &value[at + 1..]);
    !mixed && (rest.is_empty() || rest.starts_with(['.', ',', ';', '?', '!', '{', ':']))
}

/// Values that name or describe a credential instead of being one: types,
/// words of a form and placeholders (`password: string`, `type="password"`,
/// `client_secret`, `credentials: "same-origin"`, `xxxx`).
static DESCRIBED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:(?:[a-z]+[_. -])*(?:pass(?:word|wd|phrase)|token|secret|key|credential|string|str|text|bytes",
        r"|bytearray|number|int|integer|bool|boolean|any|object|none|null|nil|undefined|true|false",
        r"|required|optional|hidden|include|omit|same-origin|bearer|basic|env)s?|[x*.•-]+)$",
    ))
    .unwrap()
});

/// Words joined by `.`, `/`, `_` or `:` (`auth.token.invalid`,
/// `settings.SECRET_KEY`, `vault/path`): a name, not a value. Not by `-`, as passphrases are.
static WORDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^_*[A-Za-z]+(?:[._/:]+[A-Za-z]+)+$").unwrap());

/// Rules for a field in a form (`'password' => 'required|min:8'`), and how a
/// model keeps one (`'password' => 'hashed'`).
static CHECKED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:[a-z_]+(?::[^|\s]*)?\|)*(?:required|nullable|sometimes|confirmed|hashed|encrypted|(?:min|max|size):[0-9]+)(?:\|[a-z_]+(?::[^|\s]*)?)*$",
    )
    .unwrap()
});

/// Names of algorithms and types that hold digits (`base64UrlEncoded`,
/// `EMPTY_SHA256_DIGEST`, `Uint8Array`), which say nothing of a value.
static NUMBERED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:base|sha|md|utf|u?int|float|hex|aes|rsa|hs|es)_?[0-9]+").unwrap()
});

/// Whether the value after a credential's name is written out, for
/// [`Reader::Model`]. `before` is the match up to the value, `after` the text
/// behind it.
/// * Quoted: yes, unless it is a template, prose or a description.
/// * `NAME=value`, as an environment file or a shell has it: yes.
/// * `name: value` or `name=value` alone on its line, as YAML and INI files
///   have it: unless it is a type.
/// * Any other bare value is an expression of code unless it looks generated.
fn credential_value(before: &str, value: &str, quoted: bool, after: &str) -> bool {
    let dollar = value
        .strip_prefix('$')
        .is_some_and(|name| !name.starts_with(|c: char| c.is_ascii_digit()));
    let template = dollar
        || value.starts_with(['{', '<', '%'])
        || value.contains("${")
        || value.contains("{{");
    if template || value.len() < 4 {
        return false;
    }
    let spaced = value.contains(char::is_whitespace);
    if quoted {
        return !(DESCRIBED.is_match(value)
            || WORDS.is_match(value)
            || CHECKED.is_match(value)
            || (spaced && (!has_digit(value) || value.split_whitespace().count() >= 4)));
    }
    if spaced {
        // `Bearer <token>`: the scheme's own rule decides.
        return value
            .split_whitespace()
            .last()
            .is_some_and(|token| bearer_token(token) || basic_credentials(token));
    }
    let written = value;
    let value = value.trim_end_matches([',', ';', ')', ']', '}', '`', '.']);
    // A closing bracket belongs to a call around it.
    let inside = written[value.len()..].contains([')', ']', '}']);
    if value.len() < 4
        || value.contains(['(', '[', '{', '<', '>', '|', '`'])
        || value.contains("::")
        || value.contains("->")
        || DESCRIBED.is_match(value)
        || (value.len() < 8 && value.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let name = before.trim_end_matches(['=', ':', ' ', '\t', '"', '\'', '\\']);
    let name = name
        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
    if before.ends_with('=') && has_upper(name) && !has_lower(name) && !inside {
        return true;
    }
    let plain = NUMBERED.replace_all(value, "");
    let digits = plain.bytes().filter(u8::is_ascii_digit).count();
    let line_ends = !inside && (after.is_empty() || line_break(after) > 0);
    if line_ends && (before.trim_end().ends_with(':') || before.ends_with('=')) {
        // A type's name: letters only, with a capital (`SecretStr`).
        return !(WORDS.is_match(value)
            || (has_upper(value)
                && value.bytes().all(|b| b.is_ascii_alphanumeric())
                && digits == 0));
    }
    let member = value.contains('.') || (value.contains('_') && !has_upper(value));
    digits >= 2 && !member && ((has_upper(value) && has_lower(value)) || value.len() >= 16)
}

/// Mask credential-shaped text; returns the text and how many credentials
/// were masked.
pub(crate) fn redact(text: &str) -> (String, usize) {
    let mut masked = Vec::new();
    let out = redact_into(text, Reader::Store, &mut masked);
    (out, masked.len())
}

/// [`redact`] for `reader`, with what was masked, in the order the rules
/// found it.
pub(crate) fn redact_into(text: &str, reader: Reader, masked: &mut Vec<String>) -> String {
    let out = mask_pem(text, masked);
    // Before the keyed values: a cookie named `session_token` is one value of
    // its list, which goes on after it.
    let out = mask_cookies(&out, &COOKIE_HEADER, masked);
    let out = mask_cookies(&out, &COOKIE_OPTION, masked);
    let out = forms::mask(&out, masked);
    // A keyed match can end where the next key begins (an empty value
    // escaped twice): masking again until nothing changes catches that key.
    let mut out = mask_keyed(&out, reader, masked);
    for _ in 0..4 {
        let again = mask_keyed(&out, reader, masked);
        if again == out {
            break;
        }
        out = again;
    }
    let out = mask(&out, &BEARER, bearer_token, masked);
    let out = mask(&out, &BASIC, basic_credentials, masked);
    let out = mask(&out, &PRESIGNED, any, masked);
    let out = mask(&out, &USERINFO, credential_userinfo, masked);
    let out = mask(&out, &GITHUB, github_token, masked);
    let out = mask(&out, &TOKENS, token_shape, masked);
    let out = mask(&out, &VENDOR, generated_key, masked);
    let out = mask(&out, &PREFIXED, prefixed_token, masked);
    let out = mask(&out, &WEBHOOK, any, masked);
    let out = mask_base64(&out, masked);
    let last = net(&out);
    let found = last
        .matches(NET_MARKER)
        .count()
        .saturating_sub(out.matches(NET_MARKER).count());
    // The net says what it left, not what it took.
    masked.extend(std::iter::repeat_n(String::new(), found));
    if reader == Reader::Model && found > 0 && !text.contains(NET_MARKER) {
        // One marker, which `fix` refuses to write into a file.
        return last.replace(NET_MARKER, MARKER);
    }
    last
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
/// ids of a client's turns (`claude-code:`, `codex:`, `muse:`, `cursor:`,
/// `opencode:`) whose metadata records no [`REDACTION_RULES`].
fn pending_filter() -> &'static str {
    "(id LIKE 'claude-code:%' OR id LIKE 'codex:%' OR id LIKE 'muse:%' OR id LIKE 'cursor:%' OR id LIKE 'opencode:%') AND metadata NOT LIKE ?"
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
    // The vectors of the texts as they were, in a shared embedding cache.
    let mut cached = crate::cached_texts::Texts::when_cached();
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
            redact_versions(db, identifier, id, cached.as_mut())?;
            if changed {
                if let Some(cached) = &mut cached {
                    cached.version(s(&row, "content"), s(&row, "metadata"))?;
                }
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
    // Best effort: a cache that cannot be opened must not keep the store shut.
    if let Some(cached) = cached {
        let _ = cached.remove();
    }
    Ok(cleaned)
}

/// Every stored version of one captured turn under the current rules. A
/// version's key includes its text's digest: when two versions become the
/// same text, one row is kept.
fn redact_versions(
    db: &Connection,
    connector: &str,
    document: &str,
    mut cached: Option<&mut crate::cached_texts::Texts>,
) -> Result<()> {
    for row in rows(
        db,
        "SELECT sha256,content,metadata FROM am_connector_versions WHERE connector_id=? AND id=? ORDER BY created_at,sha256",
        params![connector, document],
    )? {
        let old = s(&row, "sha256");
        let Some((content, metadata, changed)) = rework(s(&row, "content"), s(&row, "metadata"))
        else {
            continue;
        };
        if changed && let Some(cached) = cached.as_deref_mut() {
            cached.version(s(&row, "content"), s(&row, "metadata"))?;
        }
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
        let text = format!(r#"\\\"password\\\":\\\"\\\",\\\"api_key\\\":\\\"{secret}\\\""#);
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

    /// A run of `length` characters drawn from `alphabet` in a fixed, mixed
    /// order: a stand-in for what a vendor generates.
    fn run(alphabet: &str, length: usize) -> String {
        let letters: Vec<char> = alphabet.chars().collect();
        (0..length)
            .map(|i| letters[(i * 17 + i / 3 + 5) % letters.len()])
            .collect()
    }
    const MIXED: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    const HEX: &str = "0123456789abcdef";

    /// Every vendor's token alone in text, as a tool prints it: no key name
    /// before it.
    #[test]
    fn vendor_tokens_are_masked_without_a_key_name() {
        let tokens = [
            format!("npm_{}", run(MIXED, 36)),
            format!("pypi-AgE{}", run(MIXED, 60)),
            format!("hf_{}", run(MIXED, 34)),
            // Older Hugging Face tokens hold letters only.
            format!("hf_{}", run(LETTERS, 34)),
            format!("gsk_{}", run(MIXED, 52)),
            format!("xai-{}", run(MIXED, 78)),
            format!("pplx-{}", run(MIXED, 48)),
            format!("nvapi-{}", run(MIXED, 64)),
            format!("r8_{}", run(MIXED, 37)),
            format!(
                "xapp-1-A0{}-{}-{}",
                "7K2M9Q4XZ",
                "6081234567890",
                run(HEX, 64)
            ),
            format!("dckr_pat_{}", run(MIXED, 27)),
            format!("dckr_oat_{}", run(MIXED, 32)),
            format!("dapi{}", run(HEX, 32)),
            format!("dapi{}-3", run(HEX, 32)),
            format!("dose{}", run(HEX, 32)),
            format!("gldt-{}", run(MIXED, 20)),
            format!("glrt-t3_{}", run(MIXED, 24)),
            format!("dop_v1_{}", run(HEX, 64)),
            format!("HRKU-AA{}", run(MIXED, 58)),
            format!("pul-{}", run(HEX, 40)),
            format!("hvs.{}", run(MIXED, 90)),
            format!("dp.pt.{}", run(MIXED, 43)),
            format!("dp.st.prd.{}", run(MIXED, 43)),
            format!("sbp_{}", run(HEX, 40)),
            format!("tskey-auth-{}-{}", run(MIXED, 12), run(MIXED, 32)),
            format!(
                "AGE-SECRET-KEY-1{}",
                run("0123456789ACDEFGHJKLMNPQRSTUVWXYZ", 58)
            ),
            format!("lin_api_{}", run(MIXED, 40)),
            format!("ntn_{}", run(MIXED, 46)),
            format!("figd_{}", run(MIXED, 40)),
            format!("pat{}.{}", run(MIXED, 14), run(HEX, 64)),
            format!("ATATT3{}", run(MIXED, 180)),
            format!("PMAK-{}-{}", run(HEX, 24), run(HEX, 34)),
            format!("SG.{}.{}", run(MIXED, 22), run(MIXED, 43)),
            format!("shpat_{}", run(HEX, 32)),
            format!("whsec_{}", run(MIXED, 32)),
            format!("sntryu_{}", run(HEX, 64)),
            format!("glsa_{}_{}", run(MIXED, 32), run(HEX, 8)),
            format!("glc_{}", run(MIXED, 60)),
            format!("ya29.{}", run(MIXED, 120)),
        ];
        for token in &tokens {
            for text in [
                format!("output: {token} end"),
                token.clone(),
                format!("(\"{token}\")."),
                format!(r#"{{"stdout":"done\n{token}\nnext"}}"#),
            ] {
                let out = check(&text, &[token.as_str()], &[]);
                assert_eq!(out.matches(MARKER).count(), 1, "{text} -> {out}");
            }
        }
        let slack = run(MIXED, 24);
        let discord = run(MIXED, 68);
        assert_eq!(
            check(
                &format!("curl https://hooks.slack.com/services/T0A1B2C3D/B0A1B2C3D/{slack} -d x"),
                &[slack.as_str()],
                &[]
            ),
            "curl https://hooks.slack.com/services/T0A1B2C3D/B0A1B2C3D/[credential redacted] -d x"
        );
        check(
            &format!("https://discord.com/api/webhooks/123456789012345678/{discord}"),
            &[discord.as_str()],
            &["webhooks/123456789012345678/"],
        );
    }

    /// Cookie values go, names and a `Set-Cookie`'s attributes stay.
    #[test]
    fn cookie_values_are_masked_in_headers_and_curl_calls() {
        let (one, two) = ("s3cr3tSess", "Zx81qw");
        for (text, expected) in [
            (
                format!("> Cookie: sessionid={one}; csrftoken={two}; theme=dark"),
                "> Cookie: sessionid=[credential redacted]; csrftoken=[credential redacted]; theme=[credential redacted]",
            ),
            (
                format!("< Set-Cookie: sid={one}; Path=/; HttpOnly; Max-Age=3600"),
                "< Set-Cookie: sid=[credential redacted]; Path=/; HttpOnly; Max-Age=3600",
            ),
            (
                format!("curl -s -H 'Cookie: session_token={one}; a={two}' https://h/x"),
                "curl -s -H 'Cookie: session_token=[credential redacted]; a=[credential redacted]' https://h/x",
            ),
            (
                format!(r#"{{"headers":{{"cookie":"sid={one}","accept":"*/*"}}}}"#),
                r#"{"headers":{"cookie":"sid=[credential redacted]","accept":"*/*"}}"#,
            ),
            (
                format!(r#"{{"set-cookie": ["sid={one}; Secure"]}}"#),
                r#"{"set-cookie": ["sid=[credential redacted]; Secure"]}"#,
            ),
            (
                format!(r#"{{"cmd":"curl -H \"Cookie: sid={one}\" https://h\nls"}}"#),
                r#"{"cmd":"curl -H \"Cookie: sid=[credential redacted]\" https://h\nls"}"#,
            ),
            (
                format!("curl https://h/x -b 'sid={one}; b={two}' -o out"),
                "curl https://h/x -b 'sid=[credential redacted]; b=[credential redacted]' -o out",
            ),
            (
                format!("curl --cookie sid={one} https://h/x"),
                "curl --cookie sid=[credential redacted] https://h/x",
            ),
            (
                format!("curl -H 'Cookie: a={one}' -b \"b={two}\" https://h/x"),
                "curl -H 'Cookie: a=[credential redacted]' -b \"b=[credential redacted]\" https://h/x",
            ),
            (
                format!("Cookie: sid=\"{one}\";\tb={two}"),
                "Cookie: sid=\"[credential redacted]\";\tb=[credential redacted]",
            ),
            (
                format!("\"Set-Cookie\": [\n  \"sid={one}; HttpOnly\",\n  \"b={two}; Secure\"\n]"),
                "\"Set-Cookie\": [\n  \"sid=[credential redacted]; HttpOnly\",\n  \"b=[credential redacted]; Secure\"\n]",
            ),
            (
                format!("Cookie: auth=$2b$12${one}"),
                "Cookie: auth=[credential redacted]",
            ),
            (
                format!("fetch(url, {{ headers: {{ Cookie: `sid={one}` }} }})"),
                "fetch(url, { headers: { Cookie: `sid=[credential redacted]` } })",
            ),
        ] {
            assert_eq!(check(&text, &[one, two], &[]), expected);
        }
    }

    /// What code, logs and prose hold that begins like a token or a cookie:
    /// identifiers, hashes, ids, paths and templates. Nothing of it changes.
    #[test]
    fn ordinary_code_hashes_and_ids_are_not_vendor_tokens() {
        let sha1 = run(HEX, 40);
        let sha256 = run(HEX, 64);
        let mut texts: Vec<String> = [
            "npm_config_cache=/tmp/npm npm_package_name npm_lifecycle_event",
            "process.env.npm_config_registry_with_a_very_long_name_indeed_here",
            "from huggingface_hub import hf_hub_download, hf_hub_url",
            "class hf_TokenizerFastConfigurationLoaderUtils: pass",
            "gsk_render_node_unref (node); gsk_gl_shader_args_builder_set_float (b, 1);",
            "GskRenderNodeTypeAndOtherVeryLongIdentifiersWithoutDigitsInsideThem",
            "xai-compatible-endpoint and nvapi-compatible-endpoint-configuration-for-tests",
            "pplx-embed-context-v1 and pplx-70b-online",
            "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(name)",
            "void r8_synthesizeLambdaClassForInterfaceCall() {}",
            "git checkout nvapi-v2-compatible-endpoint-configuration",
            "glagent-worker-node-01.cluster.local",
            "/opt/glc_v2/linux/amd64/bin/collector/server",
            "nvapi-cuda12-driver-compatibility-layer",
            "ya29.some-long-hostname.example.com",
            "INFO request done cookie: present=false status=200",
            "const cfg = { cookie: secure!==false };",
            "Note on cookie: max-age=3600",
            "curl -fsSL https://example.test/ok && make -b MODE=release",
            "import xapp; xapp-applet-window-list; org.x.xapp-status",
            "dapi_client = DapiClient(); dapibus dapi-server-port",
            "the dose dosed doses; dosebadge",
            "docker pull dckr/pat:latest; dckr_pat_example",
            "glrt-statistic-for-the-model and gldt-files",
            "SG.Tables.Rows sg.a.b System.SG.Window",
            "hvs.enabled=true hvs.component-registry-configuration-loader",
            "dp.pt.x dp.st.staging dp.ct",
            "re_compile sbp_reading pul-request lin_api_client ntn_model figd_theme",
            "pattern.replace(patches) pathological.example",
            "ya29.com ya29.example.org",
            "whsec_ is the prefix of a signing secret",
            "whsec_placeholder_value_goes_here_in_docs",
            "https://hooks.slack.com/services/ is where webhooks live",
            "https://discord.com/api/webhooks/{id}/{token}",
            "PMAK-xxxxxxxx AGE-SECRET-KEY-1 HRKU-AA",
            "550e8400-e29b-41d4-a716-446655440000",
            "arn:aws:iam::123456789012:role/deploy",
            "sha512-q83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeA==",
            // Cookies in code, types, templates and prose.
            "cookie: string; cookies: Record<string, string>",
            "Cookie: none was sent, so the login failed.",
            "const header = { Cookie: `sid=${sid}` };",
            "curl -H \"Cookie: sid=$SID\" https://h/x",
            "'Cookie': f'sid={sid}'",
            "Set-Cookie: <name>=<value>; Path=/",
            "setCookie(name, value); getCookie('theme=dark')",
            "document.cookie.split('; ').find(row => row.startsWith('sid='))",
            "git checkout -b feature/a=b",
            r#"{"command":"curl https://h/x\ngit checkout -b fix=1"}"#,
            "curl -b cookies.txt -c cookies.txt --cookie-jar a=b https://h/x",
            "The cookie jar: a=b holds in both.",
        ]
        .map(str::to_string)
        .to_vec();
        texts.extend([
            format!("commit {sha1}"),
            format!("sha256:{sha256}"),
            format!("image@sha256:{sha256} index-{sha1}.js"),
            format!("\"integrity\": \"{sha256}\""),
            format!("api{sha1} adapi{sha1} pul_{sha1}"),
            format!(
                "/nix/store/{}-npm-10.8.2",
                run("0123456789abcdfghijklmnpqrsvwxyz", 32)
            ),
        ]);
        for text in &texts {
            let (out, count) = redact(text);
            assert_eq!((out.as_str(), count), (text.as_str(), 0), "{text}");
        }
    }

    /// A stored turn that an earlier rules version already cleaned is still
    /// cleaned by this one.
    #[test]
    fn a_turn_marked_with_earlier_rules_is_reworked() {
        let token = format!("npm_{}", run(MIXED, 36));
        let stored = serde_json::json!({"title":"T","provider_metadata":{
            "capture_policy":{"redaction_rules":"2026-12-01","credentials_redacted":2}}});
        let (content, metadata, changed) =
            rework(&format!("tool Bash output: {token}"), &stored.to_string()).unwrap();
        assert!(changed && !content.contains(&token), "{content}");
        assert!(
            metadata.contains("\"credentials_redacted\":3")
                && metadata.contains(&format!("\"redaction_rules\":\"{REDACTION_RULES}\"")),
            "{metadata}"
        );
    }

    fn sent(text: &str) -> String {
        redact_into(text, Reader::Model, &mut Vec::new())
    }

    /// Code about credentials stays code for a model; credentials written out
    /// in code, configuration and shell lines go.
    #[test]
    fn a_model_reads_code_but_no_written_out_credential() {
        for code in [
            "let token = next_token(input)?;",
            "const token = localStorage.getItem('session');",
            "token = self.tokens[index]",
            "fn login(user: &str, password: &str, token: Option<Token>) -> Result<()> {",
            "password: string;",
            "  password: SecretStr",
            "    token: bytes",
            "class Settings:\n    api_key: str\n    secret: SecretStr\n",
            "<input name=\"pw\" type=\"password\" password=\"true\">",
            "fetch(url, { credentials: \"same-origin\" })",
            "error(token: \"auth.token.invalid\")",
            "if password == other.password { return Ok(token) }",
            "label = { password: \"Enter your password\", token: \"${TOKEN}\" }",
            "MAX_TOKEN=4096",
            "password: \"Must be at least 8 characters\"",
            "const token = base64UrlEncoded;",
            "let secret = EMPTY_SHA256_DIGEST;",
            "connect(PASSWORD=user_input)",
            "token: Uint8Array",
            "client(\n    token=self._token,\n    secret=settings.SECRET_KEY,\n    api_key=api_key,\n)",
            "secret = os.environ[\"CLIENT_SECRET\"]",
            "token = base64_decode2(value)",
            "\"integrity\": \"sha512-cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ffAAzz==\"",
        ] {
            assert_eq!(sent(code), code);
        }
        for (text, secret) in [
            ("DB_PASSWORD=letmein", "letmein"),
            ("export API_TOKEN=abcd1234", "abcd1234"),
            ("password: letmein\nuser: app", "letmein"),
            ("db:\n  password: Hunter2x\n", "Hunter2x"),
            ("password = \"hunter2\"", "hunter2"),
            (
                "password = \"correct-horse-battery-staple\"",
                "correct-horse",
            ),
            ("password = \"$9kL2mP8qR4vW7xZ\"", "9kL2mP8qR4vW7xZ"),
            ("[db]\npassword=MyS3cretPass\n", "MyS3cretPass"),
            ("{\"client_secret\":\"q8Zr42LmX\"}", "q8Zr42LmX"),
            ("connect(password='correcthorse')", "correcthorse"),
            ("api_key = Ab12Cd34Ef56", "Ab12Cd34Ef56"),
            (
                "Authorization: Bearer abcdefghijklmnop0123",
                "abcdefghijklmnop0123",
            ),
            ("redis://:s3cret@cache/0", "s3cret"),
        ] {
            let out = sent(text);
            assert!(
                !out.contains(secret) && out.contains(MARKER),
                "{text} -> {out}"
            );
            assert_eq!(sent(&out), out, "{text}");
        }
        // Every credential the store's rules know by its own shape is masked for
        // a model too, with one marker.
        for token in [
            format!("ghp_{}", "a1B2".repeat(9)),
            format!("npm_{}", run(MIXED, 36)),
            format!("sk-ant-api03-{}", run(MIXED, 40)),
            jwt(),
        ] {
            assert_eq!(
                sent(&format!("see {token} here")),
                format!("see {MARKER} here")
            );
        }
    }

    /// The forms people write a password in that hold no `password = value`:
    /// each value goes, and what names it stays.
    #[test]
    fn credentials_written_in_other_forms_are_masked() {
        let secret = "Fake9Pass";
        for (text, expected) in [
            // Options of a command line.
            (
                "curl -u admin:Fake9Pass https://x.example/api",
                "curl -u admin:@ https://x.example/api",
            ),
            (
                "curl -sSu 'admin:Fake9Pass' https://h",
                "curl -sSu 'admin:@' https://h",
            ),
            (
                "curl https://h --user admin:Fake9Pass",
                "curl https://h --user admin:@",
            ),
            (
                "curl -H 'A: b; c' -d '{\"a\": 1}' -u a:Fake9Pass https://h",
                "curl -H 'A: b; c' -d '{\"a\": 1}' -u a:@ https://h",
            ),
            (
                "curl \\\n  -u a:Fake9Pass \\\n  https://h",
                "curl \\\n  -u a:@ \\\n  https://h",
            ),
            (
                r#"{"command":"curl -u \"a:Fake9Pass\" https://h\nls"}"#,
                r#"{"command":"curl -u \"a:@\" https://h\nls"}"#,
            ),
            ("http -a me:Fake9Pass https://h", "http -a me:@ https://h"),
            ("mysql -uroot -pFake9Pass db", "mysql -uroot -p@ db"),
            (
                "mysqldump -u root -p'Fake9Pass' db > out.sql",
                "mysqldump -u root -p'@' db > out.sql",
            ),
            ("sshpass -p Fake9Pass ssh h", "sshpass -p @ ssh h"),
            ("sshpass -p'Fake9Pass' ssh h", "sshpass -p'@' ssh h"),
            (
                "docker login -u me -p Fake9Pass r.example",
                "docker login -u me -p @ r.example",
            ),
            (
                "echo Fake9Pass | docker login -u me --password-stdin",
                "echo @ | docker login -u me --password-stdin",
            ),
            (
                "redis-cli -h h -a Fake9Pass ping",
                "redis-cli -h h -a @ ping",
            ),
            ("tool login --password Fake9Pass", "tool login --password @"),
            (
                "tool login --password=Fake9Pass -v",
                "tool login --password=@ -v",
            ),
            (
                "tool login --token \"Fake9Pass\" --json",
                "tool login --token \"@\" --json",
            ),
            (
                "tool --verbose --db-password Fake9Pass --port 1",
                "tool --verbose --db-password @ --port 1",
            ),
            ("tool --api-key Fake9Pass; ls", "tool --api-key @; ls"),
            (
                r#"["tool","--password","Fake9Pass"]"#,
                r#"["tool","--password","@"]"#,
            ),
            (r#"["curl","-u","a:Fake9Pass"]"#, r#"["curl","-u","a:@"]"#),
            (
                "keytool -list -storepass Fake9Pass",
                "keytool -list -storepass @",
            ),
            (
                "openssl rsa -in k.pem -passin pass:Fake9Pass",
                "openssl rsa -in k.pem -passin pass:@",
            ),
            // Names of the environment and of settings.
            ("MYSQL_PWD=Fake9Pass mysql", "MYSQL_PWD=@ mysql"),
            ("PGPASSWORD=Fake9Pass psql", "PGPASSWORD=@ psql"),
            ("export DB_PASS=Fake9Pass", "export DB_PASS=@"),
            ("DB_PASS: \"Fake9Pass\"", "DB_PASS: \"@\""),
            ("DBPASS=Fake9Pass", "DBPASS=@"),
            ("SECRET_KEY_BASE=Fake9Pass", "SECRET_KEY_BASE=@"),
            ("ENCRYPTION_KEY=Fake9Pass", "ENCRYPTION_KEY=@"),
            ("JWT_SIGNING_KEY=Fake9Pass", "JWT_SIGNING_KEY=@"),
            ("GPG_PASSPHRASE=Fake9Pass", "GPG_PASSPHRASE=@"),
            ("smtpPass: 'Fake9Pass',", "smtpPass: '@',"),
            (
                "auth: { user: 'me', pass: 'Fake9Pass' }",
                "auth: { user: 'me', pass: '@' }",
            ),
            (
                "Server=db;User Id=sa;Pwd=Fake9Pass;Encrypt=true",
                "Server=db;User Id=sa;Pwd=@;Encrypt=true",
            ),
            // Assignments in code.
            ("password := \"Fake9Pass\"", "password := \"@\""),
            (
                "const apiKey: string = \"Fake9Pass\";",
                "const apiKey: string = \"@\";",
            ),
            (
                "static TOKEN: &'static str = \"Fake9Pass\";",
                "static TOKEN: &'static str = \"@\";",
            ),
            (
                "password: Optional[str] = 'Fake9Pass'",
                "password: Optional[str] = '@'",
            ),
            ("'password' => 'Fake9Pass',", "'password' => '@',"),
            (":password => \"Fake9Pass\"", ":password => \"@\""),
            ("PASSWORD := Fake9Pass", "PASSWORD := @"),
            // Files.
            (
                "machine h login u password Fake9Pass",
                "machine h login u password @",
            ),
            (
                "machine h\n  login u\n  password Fake9Pass\n",
                "machine h\n  login u\n  password @\n",
            ),
            (
                r#"{"content":"machine h\nlogin u\npassword Fake9Pass\n"}"#,
                r#"{"content":"machine h\nlogin u\npassword @\n"}"#,
            ),
            ("<password>Fake9Pass</password>", "<password>@</password>"),
            (
                "<db:password type=\"x\">Fake9Pass</db:password>",
                "<db:password type=\"x\">@</db:password>",
            ),
            (
                "<add key=\"ClearTextPassword\" value=\"Fake9Pass\" />",
                "<add key=\"ClearTextPassword\" value=\"@\" />",
            ),
            (
                "password: |\n  Fake9Pass\nuser: me",
                "password: |\n  @\nuser: me",
            ),
            (
                r#"{"content":"password: >-\n  Fake9Pass\nuser: me"}"#,
                r#"{"content":"password: >-\n  @\nuser: me"}"#,
            ),
        ] {
            assert_eq!(
                check(text, &[secret], &[]),
                expected.replace('@', MARKER),
                "{text}"
            );
            let model = sent(text);
            assert!(!model.contains(secret), "{text} -> {model}");
        }
    }

    /// Ordinary talk and code around the same words, written for this test:
    /// nothing of it is a credential, and nothing of it changes.
    #[test]
    fn ordinary_talk_and_code_about_credentials_stay() {
        let texts = [
            // Types, literals and calls after a credential's name.
            "interface Login { user: string; password: string; token?: string }",
            "type Session = { token: string | null, secret: unknown }",
            "def login(user: str, password: str, token: Optional[str]) -> bool:",
            "struct Login { password: String, token: Option<Token> }",
            "token = next_token()",
            "let token = lexer.next_token(input)?;",
            "secret = os.environ[\"CLIENT_SECRET\"]",
            "const token = await auth.getToken({ scope });",
            "password = getpass.getpass(prompt)",
            "pass = true",
            "password: null, token: undefined",
            "class Reader:\n    def close(self):\n        pass\n",
            "tokens => tokens.length, token => token.text",
            "match kind { Kind::Token => \"token\", Kind::Secret => \"secret\" }",
            "password := readPassword(ctx)",
            "token, err := parser.Next()",
            // Options that only look alike, placeholders and help texts.
            "run.py --token-budget 100 --max-tokens 4096 --max-token 4096",
            "generate --eos-token \"</s>\" --pad-token <pad> --stop-token END",
            "deploy --token $DEPLOY_TOKEN --password \"${DB_PASSWORD}\"",
            "deploy --password-stdin < pw.txt",
            "deploy --token <TOKEN> --api-key YOUR_API_KEY --secret your-secret-here",
            "Pass the --token option, or use --password with the prompt.",
            "The --password flag is read from the terminal; --token is optional.",
            "  --token TOKEN     The token of the account",
            "  --password        Password of the user to sign in",
            "parser.add_argument(\"--api-key\", default=None, help=\"The key\")",
            "program.option('--token <token>', 'API token')",
            "docker build --secret id=npmrc,src=.npmrc .",
            "cast send --private-key ~/.keys/dev.pem",
            "curl -u admin https://h/x && curl -u \"$USER:$PASS\" https://h",
            "curl -sSL -o out.tar https://h:8443/x -H 'Accept: a/b'",
            "curl -u user:password https://h/x",
            "mysql -u root -p shop < dump.sql",
            "mysql --protocol=tcp --port=3306 -h db",
            "mkdir -p build/out && docker run -p 8080:80 -u 1000:1000 app",
            "docker login -u me ghcr.io",
            "ssh -p 2222 host; psql -p 5432; cp -p a b",
            "docker run -d --name mongo -p 27017:27017 mongo:7",
            "docker run -d --name mysql -p3306:3306 mysql:8",
            "docker run --name login-api -p 8080:80 login-api:dev",
            // Names that end in the same letters.
            "PWD=/home/me/app OLDPWD=/home/me",
            "pwd = os.getcwd()",
            "RENDER_PASS=2 FIRST_PASS=true ALL_PASS=ok",
            "first_pass = \"fast\"; render_pass: \"shadow1\"",
            "bypass: \"cache1\", compass=north2, surpass = 'x12345'",
            "PASS: test_login (0.01s)\nFAIL: test_logout",
            "12 passed, 3 failed; pass rate = 80%",
            "let shadowPass = new Pass(device);",
            "git log --pretty=oneline | grep pass",
            // Files and sentences.
            "machine learning with a login page and a password field",
            "The default login page asks for a password reset.",
            "<token>word</token> <password>${db.password}</password>",
            "<input name=\"password\" type=\"password\" value=\"\">",
            "<label for=\"password\">Your password</label>",
            "description: |\n  How the token is made.\nname: x",
            "token: |\n  The words the model reads.\n",
            "We rotate the encryption key each month and keep the old one.",
            "The master key is in the vault; ask before you use it.",
            "Primary keys: id, user_id. Foreign key: account_id.",
            "keyboard: qwerty, monkey: banana, hockey => sport",
        ];
        let mut changed = Vec::new();
        for text in texts {
            for (reader, out) in [("store", masked(text)), ("model", sent(text))] {
                if out != text {
                    changed.push(format!("{reader}: {text}\n    -> {out}"));
                }
            }
        }
        assert!(
            changed.is_empty(),
            "{} of {} texts changed:\n{}",
            changed.len(),
            texts.len(),
            changed.join("\n")
        );
    }

    /// Every text of `texts` that either reader changes, with what it becomes.
    fn all_stay(texts: &[&str]) {
        let mut changed = Vec::new();
        for text in texts {
            for (reader, out) in [("store", masked(text)), ("model", sent(text))] {
                if out != *text {
                    changed.push(format!("{reader}: {text}\n    -> {out}"));
                }
            }
        }
        let count = changed.len();
        assert!(
            changed.is_empty(),
            "{count} changed:\n{}",
            changed.join("\n")
        );
    }

    /// Every `Fake9Pass` in `texts` is masked and nothing else is, for the
    /// store; a model does not get it either.
    fn all_go(texts: &[&str]) {
        let mut wrong = Vec::new();
        for text in texts {
            let out = masked(text);
            if out != text.replace("Fake9Pass", MARKER) {
                wrong.push(format!("{text}\n    -> {out}"));
            }
            if masked(&out) != out {
                wrong.push(format!("{out}\n    -> {}", masked(&out)));
            }
            if sent(text).contains("Fake9") {
                wrong.push(format!("model: {text}\n    -> {}", sent(text)));
            }
        }
        let count = wrong.len();
        assert!(wrong.is_empty(), "{count} wrong:\n{}", wrong.join("\n"));
    }

    /// The options `-p`, `-P`, `-u`, `-a` and `-w` of everyday commands:
    /// ports, folders, projects, user ids and paths.
    #[test]
    fn options_of_ordinary_commands_stay() {
        all_stay(&[
            // Ports, with a program's name as a container's, an image's or a
            // folder's.
            "docker run --rm --name redis-cli -a stdout -p 6379:6379 redis:7",
            "docker run --name mysql -e MYSQL_ALLOW_EMPTY_PASSWORD=yes -p 3306:3306 -d mysql:8",
            "docker run --name db -v ./mysql -p3307:3306 mysql -port 3307",
            "docker run -d \\\n  --name mysql \\\n  -p3306:3306 \\\n  -v /srv/mysql:/var/lib/mysql \\\n  mysql:8",
            r#"{"command":"docker run -d \\\n  --name mongo \\\n  -p 27017:27017 \\\n  mongo:7"}"#,
            r#"["docker","run","--name","mysql","-p3306:3306","mysql:8"]"#,
            r#"subprocess.run(["docker", "run", "-d", "--name", "mongo", "-p", "27017:27017", "mongo:7"])"#,
            "podman run -d --name mysql -p3306:3306 docker.io/library/mysql:8",
            "podman run --name mongo -p 127.0.0.1:27017:27017/tcp mongo",
            "nerdctl run -d --name curl -u 1000:1000 -p 8080:80 app",
            "docker run --network login -p 8080:80 web",
            "docker compose -p login up -d && docker compose -p mysql exec web ls -p shop",
            "docker compose -p shop ps; docker compose --profile login -p shop up",
            "docker exec -it web login -p 8080",
            "docker build -t login -p 1 . && docker push me/login",
            "kubectl port-forward svc/mysql 3306:3306 -p 3306",
            "kubectl port-forward deploy/mongo -p 27018:27017",
            "kubectl logs -p mysql -p previous1",
            "kubectl patch svc mongo -p '{\"spec\":{\"type\":\"NodePort\"}}'",
            "helm upgrade --install login ./chart -p 8080",
            "minikube service mongo -p cluster2",
            // Other options of the same letters.
            "ssh -p 2222 me@host.example && scp -P 2222 a.txt me@host.example:",
            "sshpass -e ssh -p 2222 me@host.example",
            "sshpass -f pw.txt scp -P 2222 a.txt me@host.example:/srv",
            "sshpass -p \"$SSHPASS\" rsync -e 'ssh -p 2222' -a src/ me@host.example:/srv",
            "psql -h localhost -p 5432 -U app shop",
            "pg_dump -p 5433 -U app -Fc shop > shop.dump",
            "redis-cli -h cache -p 6379 --scan",
            "mysql -h 127.0.0.1 -P 3307 -u root -p shop",
            "mysqldump -u root -p shop > shop.sql",
            "mysqldump -h db -P3306 -u root -p --single-transaction shop",
            "mysql -u root -e \"SELECT total -paid9 FROM bills\" shop",
            "mysqladmin ping -h localhost -port=3306",
            "mongosh --port 27017 -u admin -p --authenticationDatabase admin",
            "mongo -p 27017",
            "mkdir -p mysql -p mongo/data1 && cp -rp mysql -p2 backup1",
            "sudo apt-get install -y zip unzip -P trusted1 curl -u 1000:1000",
            "brew services start mysql -p3306",
            "cd services/redis-cli -a x1 && ls",
            "lsof -i -P -n | grep mongo -a 27017",
            "nc -zv -p 3306 mysql -p3306",
            "tar -czpf mysql.tgz mysql -P1",
            "zip -r out.zip dist -x '*.map' && unzip -o out.zip -d dist2",
            "docker login ghcr.io -u me; docker run -p 8080:80 web",
            "curl -sSfL https://h.example/x -o out-u:1 -A agent-u:v1",
            "curl -s localhost:9200/_cat -HAccept:text/plain1",
            "curl https://h.example/x; docker run -u 1000:1000 web",
            "useradd -u 1001 -p '' app; id -u app",
            "ps -u mysql -p 4711; kill 4711",
            "make -C mysql -p1 all; patch -p1 < mysql.patch",
            "npm run mysql -p 3306; cargo run -p login -- -p 8080",
            "git commit -m 'mongo: publish it with -p 27018:27017'",
            // What follows the command in the same line of JSON.
            r#"{"command":"mysql -u root shop","description":"Show -ports9 of the server"}"#,
            r#"{"command":"cd app && mysql -u root shop","description":"-p9999 is the port"}"#,
            r#"{"command":"docker login ghcr.io","description":"then use -p 8080 for the port"}"#,
            r#"["mysql", "-u", "root", "-p", "shop"]"#,
            r#"{"name":"mysql","args":["-p3306:3306","-pfolder9"]}"#,
            // Sentences.
            "The mongo container needs -p 27017:27017, the mysql one -p3306:3306.",
            "`mysql` runs in the container that `docker run -p3306:3306` starts.",
            "Use mysql, docker run -p3306:3306 publishes the port.",
            "Add --token support, then fix --password handling and --api-key parsing.",
            // Long options that take no value, or something else.
            "psql -U app --password shop && pg_dump --no-password shop > a.sql",
            "mysql -u root --password shop < dump.sql",
            "createdb --no-password shop2",
            "adduser --system --disabled-password appuser1",
            "adduser --disabled-password --gecos '' deploy",
            "wget --ask-password https://h.example/file",
            "gh auth status --show-token github1",
            "docker service create --name web --secret db-cred-v2 -p 443:443 web",
            "podman run --secret db-cred-v2,type=env,target=DB web",
            "singularity exec --pwd /data1 image.sif ls",
            "python invert.py --placeholder_token cat1 --initializer_token toy1",
            "  --secret stringArray   Secret to expose to the build",
            "  --service-account-token    Auto-mount the token of the account",
            "deploy --token-secret env:DEPLOY_TOKEN --client-secret k8s@<provider>:<name>",
            "docker run -e MYSQL_ALLOW_EMPTY_PASSWORD=yes -e MYSQL_RANDOM_ROOT_PASSWORD=true mysql",
            "It prefers --password over the environment, and rejects --token combined with it.",
            "The --password check for the owner, a --token that is old, --token doesn't override it.",
            r#"spawn("docker", ["run", "-d", "--name", "mysql", "-p3306:3306", "mysql:8"])"#,
        ]);
    }

    /// The same options where the program that takes a credential is started.
    #[test]
    fn a_programs_credentials_go_wherever_it_is_started() {
        all_go(&[
            "mysql -uroot -pFake9Pass shop",
            "$ mysql -pFake9Pass",
            "root@4f1c:/# mysql -uroot -pFake9Pass",
            "➜  shop git:(main) mysql -uroot -pFake9Pass",
            "➜  shop git:(main) ✗ mysql -uroot -pFake9Pass",
            "cd app && mysql -pFake9Pass",
            "cat a.sql | mysql -pFake9Pass",
            "echo $(mysql -pFake9Pass -e x)",
            "ls; (mysql -pFake9Pass)",
            "- `mysql -pFake9Pass`",
            "1. mysql -pFake9Pass",
            "sudo mysql -pFake9Pass",
            "sudo -u postgres -E mysql -pFake9Pass",
            "env LANG=C TZ=UTC mysql -pFake9Pass",
            "LANG=C mysql -pFake9Pass",
            "db:\n\t@mysql -uroot -pFake9Pass shop",
            "C:\\xampp\\mysql\\bin>mysql -uroot -pFake9Pass",
            "PS C:\\Users\\me> .\\mysql.exe -uroot -pFake9Pass",
            "[root@db ~]# mysql -uroot -pFake9Pass",
            "// mysql -uroot -pFake9Pass",
            "alias db='mysql -uroot -pFake9Pass'",
            "find . -name '*.json' -exec curl -u me:Fake9Pass -T {} https://h \\;",
            "ssh me@h.example -p 2222 mysql -uroot -pFake9Pass",
            "gcloud compute ssh db1 --zone a -- mysql -uroot -pFake9Pass",
            "time mysql -pFake9Pass",
            "timeout 10s mysql -pFake9Pass",
            "until mysqladmin ping -pFake9Pass; do sleep 1; done",
            "if ! mysql -pFake9Pass -e x; then",
            "/usr/local/mysql/bin/mysql -uroot -pFake9Pass",
            r#"& "C:\Program Files\MySQL\bin\mysql.exe" -uroot -pFake9Pass"#,
            "docker exec -it db mysql -uroot -pFake9Pass",
            "docker exec db mysqldump -uroot -p'Fake9Pass' shop > a.sql",
            "docker compose -f dev.yml exec -T db mysql -pFake9Pass",
            "docker run -it --rm --network shop mysql:8 mysql -h db -uroot -pFake9Pass",
            "docker run -d --name mongo -p 27017:27017 mongo:7 && docker exec mongo mongosh -u root -p Fake9Pass",
            "kubectl exec -it deploy/db -n shop -- mysql -uroot -pFake9Pass",
            "ssh -p 2222 me@h.example mysql -uroot -pFake9Pass",
            "ssh me@h.example 'mysql -uroot -pFake9Pass'",
            "bash -c \"cd app; redis-cli -p 6379 -a Fake9Pass ping\"",
            "sshpass -p Fake9Pass ssh -p 2222 me@h.example",
            "sshpass -p Fake9Pass mysql -uroot -pFake9Pass",
            "docker login -u me -p Fake9Pass r.example:5000 && docker run -p 5000:5000 r",
            "docker --context prod login r.example -u me -p Fake9Pass",
            "helm registry login r.example -u me -p Fake9Pass",
            "az login --service-principal -u app -p Fake9Pass --tenant t",
            "az acr login -n reg -u me -p Fake9Pass",
            "RUN zip -P Fake9Pass out.zip a && curl -u me:Fake9Pass https://h",
            "HEALTHCHECK --interval=5s CMD mysqladmin ping -pFake9Pass",
            r#"test: ["CMD", "mysqladmin", "ping", "-h", "localhost", "-pFake9Pass"]"#,
            "command: [mysql, -uroot, -pFake9Pass]",
            r#"["docker", "exec", container, "mysql", "-uroot", "-pFake9Pass"]"#,
            "spawn('docker', [\n  'exec',\n  'db',\n  'mysql',\n  '-uroot',\n  '-pFake9Pass',\n])",
            r#"{"command":"mongodump","args":["-u","root","-p","Fake9Pass"]}"#,
            "Command::new(\"mysql\").arg(\"-uroot\")\n    .arg(\"-pFake9Pass\").status()",
            r#"{"command":"cd app && mysql -uroot -pFake9Pass","description":"-p3306 is the port"}"#,
            r#"{"command":"ls\nmysql -e \"SELECT 1\" -pFake9Pass\nls"}"#,
            "DB_PASSWORD=Fake9Pass sudo mysql -pFake9Pass",
            // Sentences that name a command.
            "I ran mysql -uroot -pFake9Pass and it hangs.",
            "Please use curl -u admin:Fake9Pass https://h.example/x for it",
            "Then run: redis-cli -a Fake9Pass ping",
            "curl -u me:'Fake9Pass' https://h",
        ]);
        // A value that begins like the program's port.
        assert_eq!(masked("mysql -p3306x9"), format!("mysql -p{MARKER}"));
        // Text that an earlier version cleaned in part is still read.
        assert_eq!(
            masked(&format!(
                "docker exec -e DB_PASSWORD={MARKER} db mysql -uroot -pFake9Pass"
            )),
            format!("docker exec -e DB_PASSWORD={MARKER} db mysql -uroot -p{MARKER}")
        );
    }

    /// Types, members, labels, rules of forms, versions and variables after a
    /// credential's name.
    #[test]
    fn code_and_settings_after_a_credentials_name_stay() {
        all_stay(&[
            "environment:\n  MYSQL_ALLOW_EMPTY_PASSWORD: \"yes\"\n  MYSQL_RANDOM_ROOT_PASSWORD: 'true'",
            "DB_PASSWORD=\"${DB_PASSWORD:-\"${SMTP_PASSWORD:-}\"}\"",
            "PGPASSWORD=\"$DB_PASSWORD\" psql -p 5432; export API_TOKEN=\"${CI_TOKEN}\"",
            "\"${DB_PASSWORD:-}\" ${API_TOKEN:?set it} ${API_KEY:-$OTHER_KEY} ${A_TOKEN:-\"${B_TOKEN:-}\"}",
            "signingKey: Jwk | undefined,\n  masterKey = keys.master;\n  const signingKey = signingKeys?.[0];",
            "{ passphrase: clientCert.passphrase }",
            "$request->validate(['password' => 'required|min:8|confirmed', 'token' => 'max:64']);",
            "pgpass: 1.0.5\n\"pgpass\": \"^1.0.5\"",
            "'password' => 'hashed', 'passphrase' => 'encrypted'",
            "\"account_key\": \"Storage account key\", \"encryption_key\": \"The key of your meter\"",
            "export ENCRYPTION_KEY=\"${ENCRYPTION_KEY:-}\"",
            "passphrase: passphrase",
            "env = {\"MYSQL_PWD\": password}; user_pass: dict[str, Any] = {}",
            "'<input type=\"hidden\" name=\"_token\" value=\"'.csrf_token().'\">'",
            "<env name=\"API_SECRET\" value=\"sk_test_<your-key>\"/>",
        ]);
    }

    /// Names that stand apart from their values.
    #[test]
    fn credentials_apart_from_their_names_are_masked() {
        all_go(&[
            // An index.
            "os.environ[\"DB_PASSWORD\"] = \"Fake9Pass\"",
            "$_ENV['DB_PASSWORD'] = 'Fake9Pass';",
            "config['password'] = 'Fake9Pass'",
            "ENV['API_TOKEN'] ||= 'Fake9Pass'",
            r#"{"content":"os.environ[\"API_KEY\"] = \"Fake9Pass\"\n"}"#,
            // A call.
            "define('DB_PASSWORD', 'Fake9Pass');",
            "setenv(\"API_KEY\", \"Fake9Pass\", 1);",
            "std::env::set_var(\"API_KEY\", \"Fake9Pass\")",
            "os.getenv(\"DB_PASSWORD\", \"Fake9Pass\")",
            "req.setRequestHeader('X-Auth-Token', 'Fake9Pass')",
            // `name` and `value`.
            r#"{"name":"DB_PASSWORD","value":"Fake9Pass"}"#,
            r#"{"name": "API_KEY", "type": "PLAINTEXT", "value": "Fake9Pass"}"#,
            r#"{"content":"{\"name\": \"DB_PASSWORD\",\n \"value\": \"Fake9Pass\"}"}"#,
            r#"{"key":"password","value":"Fake9Pass","type":"text"}"#,
            "{ name = \"DB_PASSWORD\", value = \"Fake9Pass\" }",
            "env:\n  - name: DB_PASSWORD\n    value: Fake9Pass\n  - name: PORT\n    value: \"80\"\n",
            "- name: API_KEY\n  value: 'Fake9Pass' # dev",
            r#"{"content":"- name: DB_PASSWORD\n  value: Fake9Pass\n"}"#,
            // Statements.
            "FROM a\nENV DB_PASSWORD Fake9Pass\nRUN b",
            "setx API_KEY Fake9Pass /M",
            "setx /M API_KEY \"Fake9Pass\"",
            "aws configure set aws_secret_access_key Fake9Pass --profile dev",
            "npm config set //registry.example/:_authToken Fake9Pass",
            "npm config set --location=global //registry.example/:_authToken \"Fake9Pass\"",
            // SQL.
            "ALTER USER app WITH PASSWORD 'Fake9Pass';",
            "create role app login\n  password 'Fake9Pass'",
            "CREATE USER 'a'@'%' IDENTIFIED BY 'Fake9Pass';",
            "GRANT ALL ON shop.* TO 'a'@'%' IDENTIFIED BY 'Fake9Pass'",
            "CREATE USER a IDENTIFIED BY Fake9Pass;",
            "psql -c \"ALTER USER app WITH PASSWORD 'Fake9Pass'\"",
            // Names of keys that say less.
            "curl -H \"X-Auth-Key: Fake9Pass\" https://h",
            "headers = {'X-Auth-Key': 'Fake9Pass'}",
            "AUTH_KEY=Fake9Pass",
            "export DEPLOY_KEY=Fake9Pass",
            "AUTH_KEY = \"Fake9Pass\"",
            "REDIS_AUTH=Fake9Pass",
            "  REDIS_AUTH: Fake9Pass",
        ]);
        for (text, expected) in [
            (
                "ALTER USER a IDENTIFIED WITH mysql_native_password BY 'My9''Pass'",
                "ALTER USER a IDENTIFIED WITH mysql_native_password BY '@'",
            ),
            (
                "APP_KEY=base64:J63qRTDLub5NuZvPkb8YIorGS6qFYHKVo6u7179stY=",
                "APP_KEY=@",
            ),
            (
                "config[\"password\"] = \"hunter22\"",
                "config[\"password\"] = \"@\"",
            ),
            ("password: \"$ecretWord\"", "password: \"@\""),
            ("echo ${DB_PASSWORD:-hunter22}", "echo ${DB_PASSWORD:@"),
        ] {
            assert_eq!(masked(text), expected.replace('@', MARKER));
        }
    }

    /// Labels, messages, columns, constants and references in the same forms.
    #[test]
    fn names_of_credentials_in_ordinary_tables_and_calls_stay() {
        all_stay(&[
            "errors[\"password\"] = \"invalid\"; labels['token'] = 'Token'",
            "errors[\"password\"] = \"Must be at least 8 characters\"",
            "types[\"token\"] = \"access_token\"; form['password'] = 'new-password'",
            "os.environ[\"DB_PASSWORD\"] = password",
            "os.environ[\"API_KEY\"] = os.environ[\"OTHER_API_KEY\"]",
            "if config[\"password\"] == \"hunter22\" { }",
            "headers[\"X-Api-Key\"] = api_key",
            "ERRORS[\"INVALID_TOKEN\"] = \"E1001-token\"",
            "COLORS[\"API_TOKEN\"] = \"red\"",
            "monkeypatch.setenv(\"OPENAI_API_KEY\", \"test-key\")",
            "monkeypatch.setenv(\"API_KEY\", \"dummy\"); setenv(\"DB_PASSWORD\", \"\", 1)",
            "define('AUTH_KEY', 'put your unique phrase here');",
            "define('DB_PASSWORD', getenv('DB_PASSWORD'));",
            "define('DB_PASSWORD', 'password_here');",
            "os.getenv(\"API_KEY\", \"\"); env(\"API_KEY\", \"none\")",
            "t(\"API_KEY\", \"API key\"); Token(\"TOKEN\", \"value1\")",
            "Column(\"password\", \"varchar(255)\"); column('token', 'char64')",
            "raise KeyError(\"API_KEY\", \"not set\")",
            "dispatch(\"RESET_PASSWORD\", \"user42x\")",
            "hash(\"DB_PASSWORD\", \"sha256\")",
            r#"{"name":"INVALID_TOKEN","value":"E1001x"}"#,
            r#"{"name":"API_KEY","value":"${API_KEY}"}"#,
            r#"{"name":"DB_PASSWORD","valueFrom":"arn:aws:ssm:eu-west-1:1:parameter/db1"}"#,
            r#"{"name":"DB_PASSWORD","value":"arn:aws:ssm:eu-west-1:1:parameter/db1"}"#,
            r#"{"name":"DB_PASSWORD","value":""},{"name":"PORT","value":"8080"}"#,
            r#"{"name":"color-token","value":"gray200"},{"name":"token","value":"Token 1"}"#,
            r##"{"name":"primary.token","value":"#1A2b3C4d"}"##,
            r#"{"key":"password","value":"Password","type":"label"}"#,
            "- name: DB_PASSWORD\n  valueFrom:\n    secretKeyRef:\n      name: db1\n      key: password1",
            "- name: DB_PASSWORD\n  value: {{ .Values.db.password }}",
            "- name: DB_PASSWORD\n  value: $(DB_PASSWORD_FILE)",
            "- name: password\n  value: The password of the account",
            "ENV API_KEY must be set before the start",
            "ENV PATH /usr/local/bin:$PATH",
            "ENV DB_PASSWORD $DB_PASSWORD",
            "setx PATH \"%PATH%;C:\\tools1\"; setx API_KEY %KEY%",
            "aws configure set region eu-west-1 && aws configure set output json",
            "npm config set registry https://registry.example/ && npm config set password policy",
            "aws configure set aws_secret_access_key \"$SECRET\"",
            "The field password 'user2x' is shown; rows are identified by 'id2x9y'.",
            "Create a user, then type the password 'as you like'.",
            "users identified by email9, grouped by team",
            "SELECT password FROM users WHERE name = 'app1x'",
            "const APP_KEY = \"my-app\"; const AUTH_KEY = 'auth_token';",
            "const APP_KEY = Symbol(\"app\"); export const AUTH_KEY = \"com.example.auth2\";",
            "APP_KEY=Symbol(); AUTH_KEY=settings.AUTH_KEY",
            "DEPLOY_KEY=/home/me/.ssh/id_deploy1 APP_KEY= REDIS_AUTH=true",
            "headers: { \"X-Auth-Key\": apiKey2 }",
            "X-Auth-Key: $CF_KEY and X-Auth-Key: <key>",
            "The X-Auth-Key: the key of the account",
        ]);
    }

    /// Texts of one long line that hold as many names, options and quotes as
    /// they have room for: the time grows with their length, not faster.
    #[test]
    fn long_lines_of_names_and_options_take_no_longer_than_their_length() {
        // The last one: many commands, and an option that only the last has.
        for (part, end) in HOSTILE
            .iter()
            .map(|part| (*part, ""))
            .chain([("curl ; ", "-b a=x1y2")])
        {
            let time = |length: usize| {
                let text = part.repeat(length / part.len()) + end;
                let began = std::time::Instant::now();
                assert!(!redact(&text).0.is_empty());
                began.elapsed().as_secs_f64()
            };
            // Four times the length takes four times the time, sixteen times
            // when it grows by the square. A busy machine may delay one run,
            // not three.
            let linear = (0..3).any(|_| {
                let short = time(32 << 10);
                time(128 << 10) < short * 10.0 + 1.0
            });
            assert!(linear, "{part:?}");
        }
    }
    const HOSTILE: &[&str] = &[
        " ",
        "a",
        "\"",
        "'",
        "\\",
        "-p",
        " -p",
        "login ",
        "docker login ",
        "mysql ",
        "mysql -p",
        "x) mysql ",
        "curl ; ",
        "curl -u a:$b ",
        "sshpass -p ",
        "ldapsearch",
        ",--password=$a",
        ",--password=-",
        "--password \\\"",
        "X_PASS=$,",
        "[\"A_TOKEN\"]=\"$",
        "(\"A_TOKEN\",",
        "\"name\":\"A_TOKEN\", ",
        "create user a password '$",
        "APP_KEY=$",
    ];

    /// The turns that 0.1.28 stored are cleaned once, under all of 0.1.29's
    /// rules; a second look changes nothing.
    #[test]
    fn a_stored_turn_is_cleaned_of_the_other_forms_once() {
        let stored = serde_json::json!({"title":"mysql -pFake9Pass","provider_metadata":{
            "capture_policy":{"redaction_rules":"2026-12-01","credentials_redacted":0}}});
        let text = "$ curl -u me:Fake9Pass https://h\nDB_PASS=Fake9Pass";
        let (content, metadata, changed) = rework(text, &stored.to_string()).unwrap();
        assert!(changed);
        assert!(!content.contains("Fake9") && !metadata.contains("Fake9"));
        assert!(
            metadata.contains("\"credentials_redacted\":3"),
            "{metadata}"
        );
        let (again, _, changed) = rework(&content, &metadata).unwrap();
        assert!(!changed);
        assert_eq!(again, content);
    }

    /// Each alternative of the code graph's rule, alone in a line that no other
    /// rule here has touched, still reaches it.
    #[test]
    fn the_net_sees_every_shape_of_the_graphs_rule() {
        let long = run(MIXED, 44);
        for secret in [
            format!("AKIA{}", run("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567", 16)),
            format!("ASIA{}", run("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567", 16)),
            format!("ghp_{long}"),
            format!("gho_{long}"),
            format!("ghu_{long}"),
            format!("ghs_{long}"),
            format!("ghr_{long}"),
            format!("github_pat_{long}"),
            format!("xoxb-{long}"),
            format!("xoxe-{long}"),
            format!("sk_live_{long}"),
            format!("rk_test_{long}"),
            format!("sk-ant-{long}"),
            format!("sk-{long}"),
            format!("AIza{}", run(MIXED, 35)),
            jwt(),
            format!("Bearer {long}"),
            "https://user:Fake9Pass@host/x".to_string(),
            "-----BEGIN PRIVATE KEY-----".to_string(),
        ] {
            let line = format!("see {secret} here");
            let whole = graphicle::security::redact_secrets(&line);
            assert_ne!(whole, line, "no shape of the rule: {secret}");
            assert_eq!(net(&line), whole);
        }
    }

    #[test]
    fn redacts_secrets_in_single_line_json_longer_than_32_kib() {
        let stripe = ["sk_live_", "51AbCdEfGhIjKlMnOpQrStUvWx"].concat();
        let bearer_tok = ["AbCdEfGhIjKlMnOp", "QrStUvWxYz12"].concat();
        let dsn = "postgres://appuser:sup/erSecretPwd@db.example.com:5432/prod";
        let pad = "a".repeat(32 * 1024 - 16);
        let json_line = format!(
            r#"{{"pad":"{pad}","boundary_tok":"Bearer {bearer_tok}","stripe":"{stripe}","dsn":"{dsn}"}}"#
        );
        assert!(json_line.len() > NET_LINE_MAX);
        let out = masked(&json_line);
        assert!(!out.contains(&stripe), "{out}");
        assert!(!out.contains(&bearer_tok), "{out}");
        assert!(!out.contains("sup/erSecretPwd"), "{out}");
        assert!(out.contains(r#""pad":"#), "{out}");
    }
}
