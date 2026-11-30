//! Credential redaction for captured agent sessions, and the one-time pass
//! that re-applies it to turns stored by earlier builds.
//!
//! The rules are shape-based: they mask text that looks like a credential,
//! which reduces risk but guarantees nothing. In order:
//! 1. PEM private-key blocks;
//! 2. values of keys whose names end in a credential word (`token`,
//!    `password`, `secret`, `api_key`, as [`crate::operations::redact`] has
//!    them, and `_ACCESS_KEY`, `_SECRET_ACCESS_KEY`, `_SERVICE_KEY`,
//!    `_ANON_KEY`, `_PRIVATE_KEY`, `_PASSWD`, `_CREDENTIAL`, `_DSN` …) in
//!    `KEY=value`, `key: value` and quoted forms, JSON-escaped ones too. The
//!    key stays and the value is masked; unlike that rule, a bare value ends
//!    at `&` or an escaped line break and never starts with what begins code
//!    (`$VAR`, `::`, `==`, `=>`, `&`, brackets);
//! 3. `Bearer` tokens;
//! 4. presigned-URL parameters (`AWSAccessKeyId`, `Signature`,
//!    `X-Amz-Credential`, `X-Amz-Signature`, `X-Amz-Security-Token`, their
//!    Google equivalents and Azure's `sig`);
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
//! A boundary is any character that is not a letter or digit, so a token glued
//! to an identifier by `_` still matches. Prefixes that also start ordinary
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

/// A PEM private-key block through its END line, or to the end of the text
/// when the block is cut off.
static PEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?P<v>-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?:[\s\S]*?",
        r"-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|[\s\S]*))"
    ))
    .unwrap()
});

/// A credential key name and its value: quoted (`"…"`, `'…'`, or `\"…\"`
/// inside JSON-escaped text) or bare. A bare value never starts with a
/// character that begins code rather than a value (`::`, `==`, `=>`, `&`,
/// `$VAR`, brackets) or a marker, and ends at `&` (the next URL parameter)
/// or a JSON escape (`\n`, `\"` …).
static KEYED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|[^A-Za-z0-9_])[A-Za-z0-9_.-]*?",
        r"(?:secret_access_key|access_key|secret_key|service_key|anon_key|private_key|api[_-]?key",
        r"|passwd|password|credentials?|dsn|secret|token)",
        r#"(?:\\?["'])?[ \t]*[:=][ \t]*"#,
        r#"(?:\\?"(?P<q>(?:[^"\\\r\n]|\\[^"\r\n])+)\\?""#,
        r#"|\\?'(?P<s>(?:[^'\\\r\n]|\\[^'\r\n])+)\\?'"#,
        r#"|(?P<v>[^\s'"\\:=>,;{}()\[\]<&$*|](?:[^\s'"\\&]|\\[^nrt"'\\u])*))"#,
    ))
    .unwrap()
});

/// A `Bearer` token: eight or more token characters with a digit, or 24 or
/// more (so `bearer of bad news` and `Bearer realm` stay).
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9_])bearer[ \t]+(?P<v>[A-Za-z0-9._~+/=-]{8,})").unwrap()
});

fn bearer_token(token: &str) -> bool {
    has_digit(token) || token.len() >= 24
}

static PRESIGNED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r##"(?i:(?:^|[?&;\s"'])(?:AWSAccessKeyId|Signature|X-Amz-Credential|X-Amz-Signature"##,
        r##"|X-Amz-Security-Token|X-Goog-Credential|X-Goog-Signature)=(?P<v>[^&\s'"#<>\\]+))"##,
        r##"|[?&;]sig=(?P<q>[^&\s'"#<>\\]+)"##,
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
        r"(?:^|[^A-Za-z0-9])(?P<v>(?:AKIA|ASIA)[0-9A-Z]{16}",
        r"|github_pat_[A-Za-z0-9_]{22,}",
        r"|sk-ant-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9_-]{20,}",
        r"|xox[abeoprs]-[A-Za-z0-9-]{10,}",
        r"|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{2,}\.[A-Za-z0-9_-]{8,}",
        r"|(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
        r"|AIza[0-9A-Za-z_-]{35}",
        r"|glpat-[A-Za-z0-9_-]{20,}",
        r"|sb_secret_[A-Za-z0-9_-]{16,})",
    ))
    .unwrap()
});

/// GitHub tokens: classic (`ghp_` …), refresh (`ghr_`) and the installation
/// token followed by a JWT (`ghs_<id>_<jwt>`).
static GITHUB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^A-Za-z0-9])(?P<v>gh[pousr]_[A-Za-z0-9_-]{20,}(?:\.[A-Za-z0-9_-]{2,}){0,2})")
        .unwrap()
});

/// Voyage (`pa-`) and Resend (`re_`) keys.
static VENDOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^A-Za-z0-9])(?P<v>pa-[A-Za-z0-9_-]{30,}|re_[A-Za-z0-9_]{20,})").unwrap()
});

/// A base64 run: one line of 80 or more characters, or lines of at least 40
/// (as `base64` wraps them, also JSON-escaped `\n`) and the last line.
static BASE64: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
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

/// Replace the value group (`v`, `q` or `s`) of every match of `rule` that
/// `accept` takes, keeping the rest of the match; a value that is already a
/// marker is left alone.
fn mask(text: &str, rule: &Regex, accept: fn(&str) -> bool, count: &mut usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in rule.captures_iter(text) {
        let Some(value) = ["v", "q", "s"].iter().find_map(|name| found.name(name)) else {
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
/// [`NET_LINE_MAX`] bytes.
fn net(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line.len() <= NET_LINE_MAX {
            out.push_str(&graphicle::security::redact_secrets(line));
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Mask credential-shaped text; returns the text and how many credentials
/// were masked.
pub(crate) fn redact(text: &str) -> (String, usize) {
    let mut count = 0;
    let out = mask(text, &PEM, any, &mut count);
    let out = mask(&out, &KEYED, any, &mut count);
    let out = mask(&out, &BEARER, bearer_token, &mut count);
    let out = mask(&out, &PRESIGNED, any, &mut count);
    let out = mask(&out, &USERINFO, credential_userinfo, &mut count);
    let out = mask(&out, &GITHUB, github_token, &mut count);
    let out = mask(&out, &TOKENS, any, &mut count);
    let out = mask(&out, &VENDOR, generated_key, &mut count);
    let out = mask(&out, &BASE64, base64_run, &mut count);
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
/// date. `None` when the metadata is not a JSON object.
fn rework(content: &str, metadata: &str) -> Option<(String, String, bool)> {
    let mut metadata: Value = serde_json::from_str(metadata).ok()?;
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
        count += redact_value(value);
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
}
