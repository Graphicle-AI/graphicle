//! The forms of a written-out credential that hold no `name = value`: the
//! options of a command line (`curl -u user:pass`, `--password x`,
//! `mysql -px`, `docker login -p x`), environment names that end in `_PASS`
//! or `_PWD`, a connection string's `Pwd`, `.netrc` lines, XML elements and
//! YAML blocks.
//!
//! None of these names says as surely as `password =` that a credential
//! follows, so each value is looked at ([`written_out`]): a variable, a
//! placeholder, a word of a sentence or of a program's help is none. Only
//! the credential goes; the option, the name and the user stay.
use super::{
    DESCRIBED, MARKER, NET_MARKER, WORDS, credential_userinfo, has_digit, has_lower, has_upper,
    line_break, quoted_end,
};
use regex::Regex;
use std::sync::LazyLock;

/// Where a value stands in the text, and whether it is in quotes.
#[derive(Clone, Copy, Debug)]
struct Found {
    start: usize,
    end: usize,
    quoted: bool,
}

/// Where a form's credentials stand in a text, as byte ranges.
type Rule = fn(&str) -> Vec<(usize, usize)>;
const RULES: [Rule; 7] = [
    options,
    command_options,
    piped,
    passes,
    netrc,
    elements,
    blocks,
];

/// `text` with every credential in one of these forms masked.
pub(super) fn mask(text: &str, masked: &mut Vec<String>) -> String {
    let mut out: Option<String> = None;
    for rule in RULES {
        let from = out.as_deref().unwrap_or(text);
        let mut ranges = rule(from);
        if ranges.is_empty() {
            continue;
        }
        ranges.sort_unstable();
        let mut next = String::with_capacity(from.len());
        let mut last = 0;
        for (start, end) in ranges {
            if start < last || start >= end {
                continue;
            }
            next.push_str(&from[last..start]);
            next.push_str(MARKER);
            masked.push(from[start..end].to_string());
            last = end;
        }
        next.push_str(&from[last..]);
        out = Some(next);
    }
    out.unwrap_or_else(|| text.to_string())
}

/// The value at `from`: in quotes (escaped ones too, as JSON writes them)
/// through its closing quote, else a shell word, which ends at white space,
/// a quote, an escaped line break or what ends a command.
fn value_at(text: &str, from: usize) -> Option<Found> {
    let bytes = text.as_bytes();
    let escapes = bytes[from..].iter().take_while(|b| **b == b'\\').count();
    if let Some(quote @ (b'"' | b'\'')) = bytes.get(from + escapes) {
        let start = from + escapes + 1;
        let end = quoted_end(text, start, *quote, escapes);
        return (end > start).then_some(Found {
            start,
            end,
            quoted: true,
        });
    }
    let mut end = from;
    let mut chars = text[from..].char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let stop = c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | ';' | '|' | '&' | '<' | '>' | '(' | ')'
            )
            || (c == '\\'
                && chars.peek().is_none_or(|(_, next)| {
                    matches!(next, 'n' | 'r' | 't' | 'u' | '"' | '\'' | '\n' | '\r')
                }));
        if stop {
            break;
        }
        end = from + at + c.len_utf8();
        if c == '\\' {
            // An escaped character is part of the word.
            if let Some((at, next)) = chars.next() {
                end = from + at + next.len_utf8();
            }
        }
    }
    (end > from).then_some(Found {
        start: from,
        end,
        quoted: false,
    })
}

/// Words that follow an option in a sentence or in a program's help.
const PROSE: &[&str] = &[
    "a",
    "accepts",
    "after",
    "also",
    "an",
    "and",
    "are",
    "argument",
    "arguments",
    "as",
    "at",
    "back",
    "be",
    "because",
    "before",
    "but",
    "by",
    "can",
    "cannot",
    "default",
    "did",
    "do",
    "does",
    "expects",
    "field",
    "file",
    "flag",
    "flags",
    "for",
    "from",
    "given",
    "gives",
    "has",
    "have",
    "header",
    "here",
    "id",
    "if",
    "in",
    "instead",
    "into",
    "is",
    "it",
    "its",
    "just",
    "may",
    "means",
    "must",
    "name",
    "needs",
    "no",
    "not",
    "now",
    "of",
    "off",
    "on",
    "only",
    "option",
    "optional",
    "options",
    "or",
    "parameter",
    "parameters",
    "passed",
    "path",
    "per",
    "prompt",
    "prompts",
    "required",
    "requires",
    "set",
    "sets",
    "should",
    "so",
    "still",
    "supports",
    "takes",
    "that",
    "the",
    "then",
    "there",
    "this",
    "to",
    "too",
    "uses",
    "using",
    "value",
    "values",
    "variable",
    "via",
    "was",
    "we",
    "when",
    "where",
    "which",
    "while",
    "will",
    "with",
    "without",
    "works",
    "you",
    "your",
    "yourself",
    "yet",
];

/// A placeholder: capitals only (`TOKEN`, `API_KEY`), or `your-token-here`.
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:[A-Z][A-Z_]*|(?i:(?:your|my|the|some|an?)[_ -].*(?:pass|key|token|secret|credential|here).*)|(?i:pass|pwd|foo|bar|baz|value|example)|\.{2,}|…)$",
    )
    .unwrap()
});

/// A file rather than a value: a path, or a name with a usual extension.
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:\.{1,2}/|~/|/(?:usr|home|etc|var|tmp|opt|run|Users|app|mnt|srv|dev|root|private|proc)(?:/|$)|[A-Za-z]:[\\/])",
        r"|\.(?:pem|key|crt|cer|p12|pfx|jks|json|ya?ml|toml|ini|cfg|conf|txt|env|gpg|asc|sh|py|js|ts|rs|go)$",
    ))
    .unwrap()
});

/// Whether `value` stands for a credential instead of being one: a variable
/// or template, a placeholder, a type or description, a file, or a small
/// number.
fn stands_for(value: &str) -> bool {
    let variable = value
        .strip_prefix('$')
        .is_some_and(|name| !name.starts_with(|c: char| c.is_ascii_digit()));
    variable
        || value.starts_with(['{', '<', '%', '[', '=', '-', '@'])
        || value.contains("${")
        || value.contains("{{")
        || value.contains("$(")
        || DESCRIBED.is_match(value)
        || PLACEHOLDER.is_match(value)
        || FILE.is_match(value)
        || (value.len() <= 3 && value.bytes().all(|b| b.is_ascii_digit()))
}

/// Words rather than a value: with white space and no digit.
fn prose(value: &str) -> bool {
    value.contains(char::is_whitespace) && !has_digit(value)
}

/// Whether the value `found` in `text` is a credential written out.
fn written_out(text: &str, found: Found) -> bool {
    let rest = &text[found.start..];
    if rest.starts_with(MARKER) || rest.starts_with(NET_MARKER) {
        return false;
    }
    let value = &text[found.start..found.end];
    let word = value.trim_end_matches(['.', ',', ':', '!', '?']);
    let sentence = !found.quoted && PROSE.contains(&word.to_ascii_lowercase().as_str());
    !(word.is_empty() || sentence || stands_for(value) || stands_for(word))
}

/// What stands between an option and its value: white space, `=`, or the
/// quotes and comma of a list of arguments (`["-p", "x"]`).
const AFTER_OPTION: &str = r#"(?:[ \t]+|=|\\*["'][ \t]*,[ \t]*)"#;

static OPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?:^|\\[nrt]|[\s"'`(\[,])(?P<o>--?[A-Za-z][A-Za-z0-9_-]*)(?P<s>{AFTER_OPTION})"#
    ))
    .unwrap()
});

/// Words before `token` in an option of a program that reads or writes text
/// by tokens (`--max-token 4096`, `--eos-token </s>`).
const TEXT_TOKENS: &[&str] = &[
    "max", "min", "num", "pad", "eos", "bos", "unk", "mask", "stop", "start", "end", "special",
    "per", "image", "first", "last", "next",
];

/// Whether an option's name (with its dashes) says that a credential follows.
/// With one dash only the names programs use so (`-token`, `-storepass`).
fn names_credential(option: &str) -> bool {
    let long = option.starts_with("--");
    let name = option.trim_start_matches('-').to_ascii_lowercase();
    let parts: Vec<&str> = name.split(['-', '_']).collect();
    let last = parts.last().copied().unwrap_or_default();
    let before = parts.len().checked_sub(2).map(|at| parts[at]);
    match last {
        "password" | "passwd" | "passphrase" => true,
        "token" => !before.is_some_and(|word| TEXT_TOKENS.contains(&word)),
        "storepass" | "keypass" | "srcstorepass" | "deststorepass" | "apikey" => true,
        "pass" | "pwd" | "secret" => long,
        "key" => long && matches!(before, Some("api" | "access" | "secret" | "private")),
        _ => false,
    }
}

/// `--password x`, `--api-key=x`, `-storepass x`, and OpenSSL's
/// `-passin pass:x`.
fn options(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(found) = OPTION.captures_at(text, from) {
        let (option, separator) = (&found["o"], &found["s"]);
        let whole = found.get(0).expect("the whole match");
        // The next option may start in this one's separator.
        from = found.name("o").expect("the option's name").end();
        let openssl = matches!(option, "-pass" | "-passin" | "-passout");
        if !openssl && !names_credential(option) {
            continue;
        }
        let Some(mut value) = value_at(text, whole.end()) else {
            continue;
        };
        if openssl {
            match text[value.start..value.end].strip_prefix("pass:") {
                Some(_) => value.start += "pass:".len(),
                None => continue,
            }
        }
        let held = &text[value.start..value.end];
        // A list of arguments (`["--token", "x"]`), not a call that describes
        // the option (`add_argument("--token", help="The token")`).
        if separator.contains(',') && (!value.quoted || prose(held)) {
            continue;
        }
        // A program's help: the description in the next column.
        let described = separator.len() > 1
            && separator.trim().is_empty()
            && held.bytes().all(|b| b.is_ascii_alphabetic());
        // `docker build --secret id=…` names a secret; a private key is
        // usually a file.
        let elsewhere = (option == "--secret"
            && ["id=", "type=", "src=", "source="]
                .iter()
                .any(|part| held.starts_with(part)))
            || (option.ends_with("private-key") && !(has_digit(held) && held.len() >= 32));
        if !described && !elsewhere && written_out(text, value) {
            ranges.push((value.start, value.end));
        }
    }
    ranges
}

/// Where the command that `from` lies in ends: at `;`, `|`, `&&` or a line
/// break outside quotes and not after a continuation, at most 8 KiB on.
fn command_end(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let limit = text.len().min(from + 8192);
    // The open quote and the backslashes that escape it.
    let mut quote: Option<(u8, usize)> = None;
    let mut at = from;
    while at < limit {
        let escapes = bytes[at..limit].iter().take_while(|b| **b == b'\\').count();
        let next = bytes.get(at + escapes).copied();
        match next {
            Some(mark @ (b'"' | b'\'')) => {
                quote = match quote {
                    None => Some((mark, escapes)),
                    Some((open, level)) if open == mark && escapes <= level => None,
                    open => open,
                };
            }
            // An escaped line break, unless the line goes on after it.
            Some(b'n') if escapes == 1 && quote.is_none() => return at,
            Some(b'\n') if escapes == 0 && quote.is_none() => return at,
            Some(b';' | b'|') if escapes == 0 && quote.is_none() => return at,
            Some(b'&') if quote.is_none() && bytes.get(at + escapes + 1) == Some(&b'&') => {
                return at;
            }
            _ => {}
        }
        at += escapes + 1;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// How a program takes a credential on its command line.
struct Program {
    /// The word its command line must hold before the option.
    after: Option<&'static str>,
    /// The option, through what separates it from the value.
    option: Regex,
    /// The value is `user:password`.
    pair: bool,
}

/// The programs whose short options take a credential, and those options.
static PROGRAMS: LazyLock<Vec<(Regex, Program)>> = LazyLock::new(|| {
    let program = |names: &str, after: Option<&'static str>, option: &str, pair: bool| {
        (
            Regex::new(&format!(
                r#"(?:^|\\[nrt]|[^A-Za-z0-9_.-])(?:{names})(?:\.exe)?[ \t"',\\]"#
            ))
            .unwrap(),
            Program {
                after,
                option: Regex::new(&format!(r#"[\s"'](?:{option})"#)).unwrap(),
                pair,
            },
        )
    };
    let spaced = |option: &str| format!("{option}{AFTER_OPTION}");
    vec![
        program(
            "curl",
            None,
            &format!("-[A-Za-z]*[uU](?:{AFTER_OPTION})?|--(?:proxy-)?user{AFTER_OPTION}"),
            true,
        ),
        program("http|https|xh", None, &spaced("(?:-a|--auth)"), true),
        // `-p` with nothing after it asks for the password.
        program(
            "mysql(?:dump|admin|import|show|check|sh|pump)?|mariadb(?:-[a-z]+)?|7z[ar]?",
            None,
            "-p",
            false,
        ),
        program("sshpass", None, "-p[ \\t]*", false),
        program(
            "docker|podman|nerdctl|buildah|skopeo|helm|oras|crane|az|oc|cf",
            Some("login"),
            &spaced("-p"),
            false,
        ),
        program(
            "mongo(?:sh|dump|restore|export|import|stat|top)?",
            None,
            &spaced("-p"),
            false,
        ),
        program("redis-cli", None, &spaced("-a"), false),
        program("sqlcmd|bcp|mosquitto_(?:pub|sub)", None, "-P[ \\t]*", false),
        program("zip|unzip", None, &spaced("-P"), false),
        program("ldap[a-z]+", None, "-w[ \\t]*", false),
    ]
});

/// `curl -u user:pass`, `mysql -pX`, `sshpass -p X`, `docker login -p X`.
fn command_options(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for (names, program) in PROGRAMS.iter() {
        let mut from = 0;
        while let Some(name) = names.find_at(text, from) {
            // The character after the name may begin the first option.
            let begin = name.end() - 1;
            let end = command_end(text, begin);
            from = end.max(name.end());
            let command = &text[begin..end];
            let mut at = match program.after {
                None => 0,
                Some(word) => match command.find(word) {
                    Some(found) => found + word.len(),
                    None => continue,
                },
            };
            while let Some(option) = program.option.find_at(command, at) {
                at = option.end().max(option.start() + 1);
                let Some(mut value) = value_at(text, begin + option.end()) else {
                    continue;
                };
                if value.end > end + 1 {
                    continue;
                }
                if program.pair {
                    let held = &text[value.start..value.end];
                    let Some(colon) = held.find(':') else {
                        continue;
                    };
                    let (user, password) = (&held[..colon], &held[colon + 1..]);
                    if password.starts_with("//") {
                        continue;
                    }
                    if password.is_empty() {
                        // A token given as the user name.
                        if user.len() > 15 && credential_userinfo(user) && !stands_for(user) {
                            ranges.push((value.start, value.start + colon));
                        }
                        continue;
                    }
                    value.start += colon + 1;
                }
                if written_out(text, value) {
                    ranges.push((value.start, value.end));
                    at = at.max(value.end.saturating_sub(begin)).min(command.len());
                }
            }
            while !text.is_char_boundary(from) {
                from += 1;
            }
        }
    }
    ranges
}

static ECHO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:echo[ \t]+(?:-n[ \t]+)?|printf[ \t]+(?:\\*['\x22]?%s\\*['\x22]?[ \t]+)?)")
        .unwrap()
});
static INTO_STDIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\\*["']?[ \t]*\|[^\r\n|]*--password-stdin"#).unwrap());

/// `echo X | docker login --password-stdin`.
fn piped(text: &str) -> Vec<(usize, usize)> {
    if !text.contains("--password-stdin") {
        return Vec::new();
    }
    ECHO.find_iter(text)
        .filter_map(|echo| value_at(text, echo.end()))
        .filter(|value| INTO_STDIN.is_match(&text[value.end..]) && written_out(text, *value))
        .map(|value| (value.start, value.end))
        .collect()
}

/// A name that ends in `pass` or `pwd`, its operator, and what is before the
/// value.
static PASS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|\\[nrt]|[^A-Za-z0-9_.-])(?P<name>[A-Za-z0-9_.-]*(?:[Pp]ass|PASS|[Pp]wd|PWD))",
        r#"(?:\\*["'])?[ \t]*(?::=|=>|[:=])[ \t]*"#,
    ))
    .unwrap()
});

/// Names whose `pass` is a run over something, not a password.
const RUNS: &[&str] = &[
    "all",
    "analysis",
    "backward",
    "build",
    "check",
    "cleanup",
    "color",
    "compile",
    "compiler",
    "compute",
    "count",
    "data",
    "depth",
    "did",
    "each",
    "fast",
    "final",
    "first",
    "forward",
    "full",
    "initial",
    "is",
    "last",
    "lighting",
    "lint",
    "loop",
    "low",
    "main",
    "multi",
    "next",
    "num",
    "one",
    "opt",
    "optimization",
    "post",
    "pre",
    "render",
    "second",
    "shadow",
    "single",
    "slow",
    "third",
    "two",
    "verify",
];
/// Names in lower or mixed case whose `pass` is a password.
const HOLDERS: &[&str] = &[
    "account", "admin", "amqp", "api", "app", "auth", "backup", "broker", "cert", "client",
    "database", "db", "default", "docker", "email", "ftp", "git", "http", "imap", "jdbc", "kafka",
    "key", "keystore", "ldap", "login", "mail", "maria", "mariadb", "mongo", "mongodb", "mqtt",
    "my", "mysql", "new", "old", "owner", "pg", "postgres", "proxy", "rabbitmq", "redis",
    "registry", "root", "s3", "server", "service", "sftp", "smtp", "sql", "ssh", "ssl", "store",
    "sudo", "svc", "test", "user", "vpn", "wifi",
];

/// What an ADO, ODBC or JDBC connection string holds beside its `Pwd`.
static CONNECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:server|data source|address|host|uid|user(?: id| name|name)?|database|initial catalog|driver|dsn|trusted_connection)[ \t]*=[^;\r\n]*;",
    )
    .unwrap()
});

/// A value of a flag or a count (`FIRST_PASS=true`).
fn plain(value: &str) -> bool {
    let value = value.trim_end_matches([',', ';', ')', '}']);
    [
        "true", "false", "yes", "no", "on", "off", "none", "null", "ok",
    ]
    .iter()
    .any(|word| value.eq_ignore_ascii_case(word))
        || (value.len() < 6 && value.bytes().all(|b| b.is_ascii_digit()))
}

/// `DB_PASS=x`, `MYSQL_PWD=x`, `smtpPass: "x"`, `Server=…;Pwd=x;`.
fn passes(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for found in PASS.captures_iter(text) {
        let whole = found.get(0).expect("the whole match");
        let name = found.name("name").expect("the name");
        let Some(value) = value_at(text, whole.end()) else {
            continue;
        };
        let held = &text[value.start..value.end];
        if plain(held) || !written_out(text, value) {
            continue;
        }
        if pass_holds(
            name.as_str(),
            held,
            value.quoted,
            around(text, name.start()),
        ) {
            ranges.push((value.start, value.end));
        }
    }
    ranges
}

/// What stands within 300 bytes of `at` on its line.
fn around(text: &str, at: usize) -> &str {
    let mut start = at.saturating_sub(300);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut end = text.len().min(at + 300);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let start = text[start..at]
        .rfind(['\n', '\r'])
        .map_or(start, |line| start + line + 1);
    let end = text[at..end]
        .find(['\n', '\r'])
        .map_or(end, |line| at + line);
    &text[start..end]
}

/// Whether `name`, which ends in `pass` or `pwd`, is a password's, `value`
/// being what it is given and `line` what stands around it.
fn pass_holds(name: &str, value: &str, quoted: bool, line: &str) -> bool {
    if ["SSHPASS", "PGPASS"].contains(&name) {
        return true;
    }
    let folder = name.to_ascii_lowercase().ends_with("pwd");
    let word = if folder { 3 } else { 4 };
    let (rest, last) = name.split_at(name.len() - word);
    if rest.is_empty() {
        return if folder {
            // `PWD=/home/me` is the shell's working folder.
            !value.starts_with('/') && CONNECTION.is_match(line)
        } else {
            // `pass = true` and Python's `pass` say nothing of a password.
            quoted && value.len() >= 6 && has_digit(value) && !value.contains(char::is_whitespace)
        };
    }
    // `compass`, `bypass` and `getcwd`'s kind: the word is not its own.
    let own = rest.ends_with(['_', '-', '.'])
        || HOLDERS.contains(&rest.to_ascii_lowercase().as_str())
        || (last.starts_with('P') && rest.ends_with(|c: char| !c.is_ascii_uppercase()));
    if !own || value.starts_with('/') && folder {
        return false;
    }
    let trimmed = rest.trim_end_matches(['_', '-', '.']);
    let part = trimmed.rsplit(['_', '-', '.']).next().unwrap_or_default();
    // The last word of a camel-case name.
    let part = match part.rfind(|c: char| c.is_ascii_uppercase()) {
        Some(at) if has_lower(part) => &part[at..],
        _ => part,
    }
    .to_ascii_lowercase();
    if RUNS.contains(&part.as_str()) {
        return false;
    }
    if has_upper(name) && !has_lower(name) {
        return true;
    }
    HOLDERS.contains(&part.as_str())
        && (quoted
            || has_digit(value)
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',')))
}

/// `machine h login u password x`, on one line or several.
static NETRC: LazyLock<Regex> = LazyLock::new(|| {
    const GAP: &str = r"(?:[ \t]+|[ \t]*(?:\r?\n|\\r\\n|\\n)[ \t]*)";
    Regex::new(&format!(
        r"(?:^|\\n|[\s\x22'`])(?:machine[ \t]+[^\s\\]+|default){GAP}(?:(?:login|account)[ \t]+[^\s\\]+{GAP})+password[ \t]+"
    ))
    .unwrap()
});

fn netrc(text: &str) -> Vec<(usize, usize)> {
    NETRC
        .find_iter(text)
        .filter_map(|before| value_at(text, before.end()))
        .filter(|value| written_out(text, *value))
        .map(|value| (value.start, value.end))
        .collect()
}

/// `<password>x</password>`, attributes allowed.
static ELEMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)<(?P<name>[a-z0-9_.:-]*?(?:password|passwd|passphrase|pwd|secret|token",
        r"|api[_-]?key|access[_-]?key|secret[_-]?key|private[_-]?key))",
        r"(?:[ \t][^<>\r\n]*)?>[ \t]*(?P<v>[^<>\r\n]+?)[ \t]*</",
    ))
    .unwrap()
});
/// `<add key="ClearTextPassword" value="x"/>`.
static SETTING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)\b(?:key|name)[ \t]*=[ \t]*\\*["'][^"'\\<>\r\n]*?(?:password|passwd|pwd|secret"#,
        r#"|token|api[_-]?key)\\*["'][ \t]+value[ \t]*=[ \t]*"#,
    ))
    .unwrap()
});

fn elements(text: &str) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = SETTING
        .find_iter(text)
        .filter_map(|before| value_at(text, before.end()))
        .filter(|value| {
            value.quoted && !plain(&text[value.start..value.end]) && written_out(text, *value)
        })
        .map(|value| (value.start, value.end))
        .collect();
    for found in ELEMENT.captures_iter(text) {
        let value = found.name("v").expect("the element's text");
        let held = value.as_str();
        let name = found["name"].to_ascii_lowercase();
        // `<token>word</token>` is a list of words more often than not.
        let vague = name.ends_with("token") || name.ends_with("secret");
        let place = Found {
            start: value.start(),
            end: value.end(),
            quoted: true,
        };
        if !prose(held)
            && !WORDS.is_match(held)
            && !(vague && !(has_digit(held) && held.len() >= 6))
            && !plain(held)
            && written_out(text, place)
        {
            ranges.push((value.start(), value.end()));
        }
    }
    ranges
}

/// `password: |` and the lines of its block, which are indented further.
static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|\n|\\n|\x22)(?P<indent>[ \t]*(?:-[ \t]+)?)[A-Za-z0-9_.-]*?",
        r"(?:password|passwd|passphrase|secret|token|api[_-]?key|access[_-]?key|secret[_-]?key|private[_-]?key)",
        r"[ \t]*:[ \t]*[|>][+-]?[0-9]?[ \t]*(?P<end>\r\n|\n|\\r\\n|\\n)",
    ))
    .unwrap()
});

fn blocks(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for found in BLOCK.captures_iter(text) {
        let indent = found["indent"].len();
        let mut at = found.get(0).expect("the whole match").end();
        for _ in 0..200 {
            let rest = &text[at..];
            let deep = rest
                .bytes()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            let line = &rest[deep..];
            let mut length = 0;
            while length < line.len() && line_break(&line[length..]) == 0 {
                length += line[length..].chars().next().map_or(1, char::len_utf8);
            }
            if length > 0 {
                // The closing quote of a JSON string ends the block too.
                if deep <= indent || line.starts_with(['"', '}']) {
                    break;
                }
                let closing = line[..length]
                    .rfind('"')
                    .filter(|_| length == line.len() && line[..length].ends_with(['"', '}', ']']));
                let end = closing.unwrap_or(length);
                let place = Found {
                    start: at + deep,
                    end: at + deep + end,
                    quoted: true,
                };
                if end > 0 && !prose(&line[..end]) && written_out(text, place) {
                    ranges.push((place.start, place.end));
                }
            }
            let next = line_break(&line[length..]);
            if next == 0 {
                break;
            }
            at += deep + length + next;
        }
    }
    ranges
}
