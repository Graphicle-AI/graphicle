//! Where a text starts a program, and the credentials that program takes on
//! its command line (`mysql -px`, `docker login -p x`).
//!
//! The same short option is a password for one program and a port, a folder
//! or a user id for the next. A program's name counts only where a command
//! starts: at the start of a line, of a quoted command or of a list of
//! arguments, after what separates two commands, after what starts another
//! program (`sudo`, `env A=b`, `docker exec <container>`), and after the
//! words with which a sentence names a command (`I ran mysql …`). As an
//! argument of another command (`docker run --name mysql -p 3306:3306 …`) it
//! says nothing.
//!
//! The words of the command are read with their quotes: what a quoted
//! argument holds is no option, and the command ends where the quotes around
//! it do. Every look, back or ahead, is bounded, so the time grows with the
//! length of the text only.
use super::forms::{Found, LONGEST, stands_for, value_at, written_out};
use super::{MARKER, credential_userinfo, quoted_end};
use regex::Regex;
use std::sync::LazyLock;

/// How far back the start of a command line is looked for, in bytes and in
/// words.
const REACH: usize = 1024;
const WORDS: usize = 48;

/// How many backslashes stand before `end`.
fn escapes(bytes: &[u8], end: usize) -> usize {
    let before = bytes[..end].iter().rev().take(64);
    before.take_while(|b| **b == b'\\').count()
}

/// What stands directly before a place.
enum Edge {
    /// White space or a continued line, and where it starts.
    Space(usize),
    /// The start of the text or of a line, a JSON-escaped one too.
    Line,
    Mark,
}

fn edge(bytes: &[u8], at: usize) -> Edge {
    let Some(last) = at.checked_sub(1) else {
        return Edge::Line;
    };
    match bytes[last] {
        b' ' | b'\t' => Edge::Space(last),
        b'\n' | b'\r' => {
            let line = if bytes[last] == b'\n' && last > 0 && bytes[last - 1] == b'\r' {
                last - 1
            } else {
                last
            };
            if escapes(bytes, line) % 2 == 1 {
                Edge::Space(line - 1)
            } else {
                Edge::Line
            }
        }
        letter @ (b'n' | b'r' | b't') => match (letter, escapes(bytes, last)) {
            (_, 0) => Edge::Mark,
            (b't', run) => Edge::Space(last - run),
            // `\` and a line break, in a JSON string.
            (_, run) if run >= 3 && run % 2 == 1 => Edge::Space(last - run),
            _ => Edge::Line,
        },
        _ => Edge::Mark,
    }
}

/// What a command line holds before a place.
enum Before<'a> {
    /// Nothing: a command starts there.
    Start,
    /// A word, and where it starts.
    Word(&'a str, usize),
    /// What no command follows, or more than is looked at.
    Other,
}

/// Whether the quote at `at` opens a text: nothing of a word is before it.
fn opens(bytes: &[u8], at: usize) -> bool {
    let start = at - escapes(bytes, at);
    !matches!(edge(bytes, start), Edge::Mark)
        || matches!(
            bytes[start - 1],
            b'=' | b'(' | b'[' | b'{' | b',' | b':' | b'>' | b'`' | b';' | b'&' | b'|'
        )
}

fn before(text: &str, at: usize, floor: usize) -> Before<'_> {
    let bytes = text.as_bytes();
    let mut end = at;
    loop {
        match edge(bytes, end) {
            Edge::Space(start) if start > floor || floor == 0 => end = start,
            Edge::Space(_) => return Before::Other,
            Edge::Line => return Before::Start,
            Edge::Mark => break,
        }
    }
    let last = bytes[end - 1];
    if matches!(last, b';' | b'|' | b'&' | b'(' | b'{' | b'!') {
        return Before::Start;
    }
    if end == at {
        return match last {
            b'"' | b'\'' if !opens(bytes, end - 1) => Before::Other,
            b'"' | b'\'' | b'`' | b'>' | b'[' => Before::Start,
            _ => Before::Other,
        };
    }
    let mut start = end;
    if matches!(last, b'"' | b'\'') {
        let level = escapes(bytes, end - 1);
        let mut from = end - 1 - level;
        start = loop {
            let Some(quote) = bytes[floor.min(from)..from]
                .iter()
                .rposition(|b| *b == last)
            else {
                return Before::Other;
            };
            from = floor.min(from) + quote;
            if escapes(bytes, from) == level {
                break from - level;
            }
        };
    } else if last == b'`' {
        return Before::Other;
    } else if text[..end].ends_with(MARKER) {
        start = end - MARKER.len();
    }
    while start > floor {
        match bytes[start - 1] {
            b' ' | b'\t' | b'\n' | b'\r' | b';' | b'|' | b'&' | b'(' | b'"' | b'\'' | b'`' => {
                break;
            }
            // `$(pwd)` is one word; `1)` numbers a line.
            b')' => match opening(bytes, start - 1) {
                Some(open) => start = open,
                None if start > 1 && bytes[start - 2].is_ascii_digit() => start -= 1,
                None => return Before::Other,
            },
            b'n' | b'r' | b't' if start < end && escapes(bytes, start - 1) == 1 => break,
            _ => start -= 1,
        }
    }
    if start <= floor && floor > 0 {
        return Before::Other;
    }
    Before::Word(&text[start..end], start)
}

/// The bracket that `close` closes, at most 256 bytes before it.
fn opening(bytes: &[u8], close: usize) -> Option<usize> {
    let mut depth = 0;
    for at in (close.saturating_sub(256)..=close).rev() {
        match bytes[at] {
            b')' => depth += 1,
            b'(' if depth == 1 => return Some(at),
            b'(' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Whether a command starts after `word`: a shell's prompt, or the end of a
/// sentence or of a label (`Run:`).
fn ends_before_a_command(word: &str) -> bool {
    if matches!(
        word,
        "$" | "#"
            | "%"
            | "❯"
            | "»"
            | "λ"
            | "✗"
            | "→"
            | "—"
            | "–"
            | "•"
            | "+"
            | "=>"
            | "->"
            | "//"
    ) {
        return true;
    }
    let mut back = word.chars().rev();
    let (Some(last), Some(other)) = (back.next(), back.next()) else {
        return false;
    };
    // `&` as some programs write it in JSON.
    word.ends_with("\\u0026")
        || !word.starts_with('-')
            && match last {
                ':' | ',' | '!' | '?' | '$' | '#' | '%' => true,
                '.' => other.is_alphanumeric() || matches!(other, ')' | '`' | '"' | '\''),
                '>' => !word.starts_with(|c: char| c.is_ascii_digit() || c == '&'),
                _ => false,
            }
}

/// The words of the command line before `at`, first to last, and where the
/// line starts; none when its start is not found.
fn words_before(text: &str, at: usize) -> Option<(Vec<&str>, usize)> {
    let floor = text.floor_char_boundary(at.saturating_sub(REACH));
    let mut words: Vec<&str> = Vec::new();
    let mut at = at;
    loop {
        match before(text, at, floor) {
            Before::Start => break,
            Before::Other => return None,
            Before::Word(word, _) if ends_before_a_command(word) => break,
            Before::Word("➜", _) => {
                // `➜  folder git:(branch)`, a prompt.
                words.pop();
                if words.last().is_some_and(|word| word.starts_with("git:(")) {
                    words.pop();
                }
                break;
            }
            Before::Word(_, _) if words.len() == WORDS => return None,
            Before::Word(word, start) => {
                words.push(word);
                at = start;
            }
        }
    }
    words.reverse();
    // The mark of a list or of quoted lines.
    let marks = words.iter().take_while(|word| {
        matches!(**word, "-" | "*" | ">")
            || word
                .strip_suffix(')')
                .is_some_and(|number| number.bytes().all(|b| b.is_ascii_digit()))
    });
    let marks = marks.count();
    words.drain(..marks);
    Some((words, at))
}

/// `NAME=value` before a command.
fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// A program's name without its folder, its quotes and `.exe`.
fn program_name(word: &str) -> &str {
    let word = word.trim_matches(['"', '\'', '\\']);
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// The options that a program reads before the command it starts.
enum Options {
    /// Those named here take the next word as their value (short ones as
    /// letters), the others none.
    Take(&'static str, &'static [&'static str]),
    /// Those named here take none, the others the next word.
    Flags(&'static str, &'static [&'static str]),
}

impl Options {
    /// Whether the option `word` has its value in the next word.
    fn next_is_value(&self, word: &str) -> bool {
        if word.contains('=') {
            return false;
        }
        if let Some(name) = word.strip_prefix("--") {
            return match self {
                Options::Take(_, long) => long.contains(&name),
                Options::Flags(_, long) => !long.contains(&name),
            };
        }
        // `-it` is two flags, `-uroot` an option with its value.
        let letters = &word[1..];
        let first = letters.find(|c: char| match self {
            Options::Take(short, _) => short.contains(c),
            Options::Flags(short, _) => !short.contains(c),
        });
        first.is_some_and(|at| {
            at + letters[at..].chars().next().map_or(1, char::len_utf8) == letters.len()
        })
    }

    /// The first word from `at` on that is no option; none when the last
    /// option lacks its value.
    fn past(&self, words: &[&str], mut at: usize) -> Option<usize> {
        while let Some(word) = words.get(at) {
            if *word == "--" {
                return Some(at + 1);
            }
            if word.len() < 2 || !word.starts_with('-') {
                break;
            }
            at += 1;
            if self.next_is_value(word) {
                if at == words.len() {
                    return None;
                }
                at += 1;
            }
        }
        Some(at)
    }
}

/// What follows the words before a place.
enum Lead<'a> {
    /// A program: the words start it.
    Program,
    /// An argument of the program named here.
    Argument(&'a str),
}

/// Reads the words before a place: what only starts another program is
/// passed over.
fn lead<'a>(words: &[&'a str]) -> Lead<'a> {
    let mut at = 0;
    loop {
        while words.get(at).is_some_and(|word| assignment(word)) {
            at += 1;
        }
        let Some(word) = words.get(at) else {
            return Lead::Program;
        };
        let name = program_name(word);
        at += 1;
        let one_more = |at: Option<usize>| at.filter(|at| *at < words.len()).map(|at| at + 1);
        let next = match name {
            // A script's, a Dockerfile's and a health check's words.
            "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "RUN" | "CMD"
            | "ENTRYPOINT" | "HEALTHCHECK" | "nohup" | "command" | "builtin" | "setsid"
            | "eval" | "caffeinate" | "winpty" | "call" => Options::Take("", &[]).past(words, at),
            "sudo" | "doas" => Options::Take(
                "ugpCrtUDRTh",
                &["user", "group", "prompt", "host", "chdir", "role", "type"],
            )
            .past(words, at),
            "env" => Options::Take("uCS", &["unset", "chdir"]).past(words, at),
            "time" => Options::Take("fo", &["format", "output"]).past(words, at),
            "exec" => Options::Take("a", &[]).past(words, at),
            "nice" | "ionice" => {
                Options::Take("cn", &["adjustment", "class", "classdata"]).past(words, at)
            }
            "stdbuf" => Options::Take("ioe", &["input", "output", "error"]).past(words, at),
            "watch" => Options::Take("n", &["interval"]).past(words, at),
            "xargs" => {
                Options::Take("InPLsdaE", &["max-args", "max-procs", "arg-file"]).past(words, at)
            }
            "npx" | "bunx" | "uvx" => {
                Options::Take("p", &["package", "from", "with"]).past(words, at)
            }
            "poetry" | "uv" | "pipenv" | "pdm" | "bundle"
                if matches!(words.get(at), Some(&("run" | "exec"))) =>
            {
                Options::Take("", &["with", "group", "extra"]).past(words, at + 1)
            }
            "strace" | "ltrace" => Options::Take("eopsuEPS", &[]).past(words, at),
            "sshpass" => Options::Take("pfdP", &[]).past(words, at),
            "cmd" => Some(
                at + words[at..]
                    .iter()
                    .take_while(|w| w.starts_with('/'))
                    .count(),
            ),
            // These take one word of their own before the command.
            "timeout" => one_more(Options::Take("sk", &["signal", "kill-after"]).past(words, at)),
            "gosu" | "su-exec" | "chroot" => one_more(Options::Take("", &[]).past(words, at)),
            // Its options may follow the host, too.
            "ssh" => {
                let options = Options::Take("bcDEeFIiJLlmOopQRSWwB", &[]);
                one_more(options.past(words, at)).and_then(|at| options.past(words, at))
            }
            "docker" | "podman" | "nerdctl" | "docker-compose" | "podman-compose" | "kubectl"
            | "oc" | "microk8s" | "k3s" | "minikube" => {
                match words[at..]
                    .iter()
                    .position(|word| matches!(*word, "exec" | "run" | "debug"))
                {
                    None => return Lead::Argument(name),
                    Some(run) => in_container(words, at + run + 1),
                }
            }
            _ => match words[at..].iter().rposition(|word| *word == "--") {
                // `npm exec -- http`, `aws-vault exec work -- mysql`.
                Some(end)
                    if words[..at + end]
                        .iter()
                        .any(|word| matches!(*word, "exec" | "run" | "x" | "ssh")) =>
                {
                    Some(at + end + 1)
                }
                _ if matches!(words.last(), Some(&("-exec" | "-execdir"))) => {
                    return Lead::Program;
                }
                _ => return Lead::Argument(name),
            },
        };
        match next {
            Some(next) => at = next,
            None => return Lead::Argument(name),
        }
    }
}

/// Where the command in a container starts, `at` being the word after `exec`
/// or `run`: after the options and the container's (service's, image's) name.
fn in_container(words: &[&str], at: usize) -> Option<usize> {
    if let Some(end) = words[at..].iter().position(|word| *word == "--") {
        return Some(at + end + 1);
    }
    let options = Options::Flags(
        "ditTPq",
        &[
            "detach",
            "interactive",
            "tty",
            "stdin",
            "no-TTY",
            "no-tty",
            "rm",
            "init",
            "privileged",
            "read-only",
            "publish-all",
            "no-healthcheck",
            "oom-kill-disable",
            "quiet",
            "quiet-pull",
            "no-deps",
            "service-ports",
            "use-aliases",
            "build",
            "remove-orphans",
            "replace",
        ],
    );
    options
        .past(words, at)
        .filter(|at| *at < words.len())
        .map(|at| at + 1)
}

/// Whether the words before a program's name are those of a sentence that
/// names a command: `please run`, `I tried`, `works with`.
fn spoken(words: &[&str]) -> bool {
    if words
        .iter()
        .any(|word| word.starts_with('-') || word.contains(['=', '/']))
    {
        return false;
    }
    let mut back = words.iter().rev().map(|word| word.to_ascii_lowercase());
    let last = back.next().unwrap_or_default();
    match last.as_str() {
        "run" | "runs" => back.next().is_none_or(|word| {
            [
                "to", "please", "i", "we", "you", "and", "then", "now", "just", "can", "must",
                "should", "could", "let's", "lets", "also", "or", "first", "always", "never",
                "don't", "not", "when", "if", "it", "will", "would", "that", "which", "script",
            ]
            .contains(&word.as_str())
        }),
        _ => [
            "use",
            "used",
            "uses",
            "using",
            "via",
            "with",
            "ran",
            "running",
            "try",
            "tried",
            "trying",
            "execute",
            "executed",
            "executing",
            "type",
            "typed",
            "like",
            "called",
            "the",
            "this",
            "same",
            "command",
            "and",
            "then",
            "or",
            "when",
            "first",
            "did",
            "does",
            "from",
            "by",
        ]
        .contains(&last.as_str()),
    }
}

/// The program whose command line holds `at`, where a word starts.
pub(super) fn program_at(text: &str, at: usize) -> Option<&str> {
    match lead(&words_before(text, at)?.0) {
        Lead::Program => None,
        Lead::Argument(name) => Some(name),
    }
}

/// A word of a command line: where it starts, quotes included, and what it
/// holds without the quotes around it.
struct Word {
    start: usize,
    content: usize,
    end: usize,
    quoted: bool,
}

/// How the words of a command stand in the text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    /// `mysql -u root`; the quote around the whole command, if it is known,
    /// and the backslashes that escape it.
    Shell(Option<(u8, usize)>),
    /// `[mysql, -u, root]`, as YAML has it.
    Flow,
    /// `["mysql", "-u", "root"]`.
    List,
}

/// The end of the text that the quote before `from` opens, over several
/// lines, before `limit`.
fn closing(text: &str, from: usize, quote: u8, level: usize, limit: usize) -> Option<usize> {
    let part = &text[..limit];
    let mut at = from;
    loop {
        at = quoted_end(part, at, quote, level);
        match part.as_bytes().get(at) {
            None => return None,
            Some(b'\n' | b'\r') => at += 1,
            Some(_) => return Some(at),
        }
    }
}

/// The words of the command after `from`, and where it ends.
fn words_after(text: &str, from: usize, style: Style) -> (Vec<Word>, usize) {
    let limit = text.floor_char_boundary(text.len().min(from + LONGEST));
    match style {
        Style::List => list_words(text, from, limit),
        _ => shell_words(text, from, limit, style),
    }
}

fn shell_words(text: &str, from: usize, limit: usize, style: Style) -> (Vec<Word>, usize) {
    let bytes = text.as_bytes();
    let flow = style == Style::Flow;
    let mut words: Vec<Word> = Vec::new();
    // Whether the last word goes on, and the open brackets.
    let (mut inside, mut depth) = (false, 0usize);
    let mut at = from;
    while at < limit {
        let run = bytes[at..limit].iter().take_while(|b| **b == b'\\').count();
        let Some(byte) = bytes[..limit].get(at + run).copied() else {
            break;
        };
        // White space, a line that goes on, or the end of the command.
        let gap = match (byte, run) {
            (b' ' | b'\t', 0) => Some(1),
            (b',', 0) if flow => Some(1),
            (b't', 1) => Some(2),
            (b'\n', _) if run % 2 == 1 => Some(run + 1),
            (b'\r', _) if run % 2 == 1 => {
                Some(run + 1 + usize::from(bytes.get(at + run + 1) == Some(&b'\n')))
            }
            (b'n' | b'r', _) if run >= 3 && run % 2 == 1 => Some(run + 1),
            _ => None,
        };
        if let Some(gap) = gap {
            if inside && let Some(word) = words.last_mut().filter(|word| !word.quoted) {
                word.end = at;
            }
            inside = false;
            at += gap;
            continue;
        }
        let ends = match byte {
            b'\n' | b'\r' => true,
            b'n' | b'r' => run == 1,
            b'u' => run == 1 && text[at + 1..].starts_with("u0026"),
            b';' | b'|' => run == 0 && depth == 0,
            b'&' => {
                run == 0
                    && (bytes.get(at + 1) == Some(&b'&')
                        || !inside && matches!(bytes.get(at + 1), None | Some(b' ' | b'\n')))
            }
            b')' => run == 0 && depth == 0,
            b'`' => true,
            b'#' => run == 0 && !inside,
            b']' => flow,
            _ => false,
        };
        if ends {
            break;
        }
        let first = !inside;
        if matches!(byte, b'"' | b'\'') {
            let after = at + run + 1;
            let whole = Style::Shell(Some((byte, run))) == style;
            // A quote that follows a word and that nothing follows closes one
            // that was opened before the command.
            let closes = at > from
                && !matches!(bytes[at - 1], b' ' | b'\t' | b'=' | b'(')
                && matches!(
                    bytes.get(after),
                    None | Some(
                        b' ' | b'\t'
                            | b'\n'
                            | b'\r'
                            | b','
                            | b'}'
                            | b']'
                            | b')'
                            | b':'
                            | b';'
                            | b'\\'
                    )
                );
            if whole || closes {
                break;
            }
            let Some(close) = closing(text, after, byte, run, limit) else {
                break;
            };
            if first {
                words.push(Word {
                    start: at,
                    content: after,
                    end: close,
                    quoted: true,
                });
            }
            inside = true;
            at = close + run + 1;
            continue;
        }
        if first {
            words.push(Word {
                start: at,
                content: at,
                end: limit,
                quoted: false,
            });
            inside = true;
        }
        match byte {
            b'(' if run == 0 => depth += 1,
            b')' if run == 0 => depth -= 1,
            _ => {}
        }
        at += run + 1;
    }
    let end = at.min(limit);
    if inside && let Some(word) = words.last_mut().filter(|word| !word.quoted) {
        word.end = text.floor_char_boundary(end);
    }
    (words, end)
}

/// The strings of a list of arguments, or those given to the calls that
/// follow the program's name (`Command::new("mysql").arg("-px")`).
fn list_words(text: &str, from: usize, limit: usize) -> (Vec<Word>, usize) {
    let bytes = text.as_bytes();
    let mut words = Vec::new();
    let mut at = from;
    while at < limit {
        match bytes[at] {
            b']' | b'}' | b';' => break,
            b')' => {
                if bytes.get(trimmed_start(bytes, at + 1)) != Some(&b'.') {
                    break;
                }
                at += 1;
            }
            b'\\' | b'"' | b'\'' => {
                let run = bytes[at..limit].iter().take_while(|b| **b == b'\\').count();
                let Some(quote @ (b'"' | b'\'')) = bytes[..limit].get(at + run).copied() else {
                    at += run + 1;
                    continue;
                };
                let content = at + run + 1;
                let Some(end) = closing(text, content, quote, run, limit) else {
                    break;
                };
                words.push(Word {
                    start: at,
                    content,
                    end,
                    quoted: true,
                });
                at = end + run + 1;
            }
            _ => at += 1,
        }
    }
    (words, at.min(limit))
}

/// Past the white space, line breaks included, before `at`.
fn trimmed(bytes: &[u8], mut at: usize, floor: usize) -> usize {
    while at > floor {
        match bytes[at - 1] {
            b' ' | b'\t' | b'\n' | b'\r' => at -= 1,
            b'n' | b'r' | b't' if escapes(bytes, at - 1) == 1 => at -= 2,
            _ => break,
        }
    }
    at
}

/// The items of a list of arguments before the one that starts at `at`; none
/// when it is no such list.
fn items_before(text: &str, at: usize) -> Option<Vec<&str>> {
    let bytes = text.as_bytes();
    let floor = text.floor_char_boundary(at.saturating_sub(REACH));
    let mut items = Vec::new();
    let mut at = at;
    while items.len() < WORDS {
        let end = trimmed(bytes, at, floor);
        if end <= floor {
            return None;
        }
        match bytes[end - 1] {
            b'[' | b'(' => {
                items.reverse();
                return Some(items);
            }
            // `"command": "mysql", "args": [...]`.
            b':' if items.is_empty() => {
                let key = text[floor..end - 1].trim_end_matches(['"', '\'', '\\', ' ']);
                let key = key
                    .rsplit(|c: char| !c.is_ascii_alphanumeric())
                    .next()
                    .unwrap_or_default();
                return ["command", "cmd", "program", "executable", "entrypoint"]
                    .contains(&key)
                    .then_some(items);
            }
            b',' => {}
            _ => return None,
        }
        let end = trimmed(bytes, end - 1, floor);
        if end <= floor {
            return None;
        }
        let quote = bytes[end - 1];
        if matches!(quote, b'"' | b'\'') {
            let level = escapes(bytes, end - 1);
            let mut from = end - 1 - level;
            let open = loop {
                let found = bytes[floor.min(from)..from]
                    .iter()
                    .rposition(|b| *b == quote)?;
                from = floor.min(from) + found;
                if escapes(bytes, from) == level {
                    break from;
                }
            };
            items.push(&text[open + 1..end - 1 - level]);
            at = open - level;
        } else {
            // A name, not a string.
            let item = &text[floor..end];
            let start = floor + item.rfind([',', '[', '(', '"', '\'']).map(|at| at + 1)?;
            items.push(text[start..end].trim());
            at = start;
        }
    }
    None
}

/// The programs whose options take a credential.
static NAMES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:curl|https?|xh|mysql(?:dump|admin|import|show|check|sh|pump)?|mariadb(?:-[a-z]{1,16})?",
        r"|7z[ar]?|sshpass|docker|podman|nerdctl|buildah|skopeo|helm|oras|crane|az|oc|cf",
        r"|mongo(?:sh|dump|restore|export|import|stat|top)?|redis-cli|sqlcmd|bcp",
        r"|mosquitto_(?:pub|sub)|zip|unzip|ldap[a-z]{1,16})(?:\.exe)?",
        r#"[ \t"',\\]"#,
    ))
    .unwrap()
});

/// Where a program's option counts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Whole,
    /// Before the command that the program starts.
    Own,
    /// After its subcommand `login`.
    Login,
}

/// How a program takes a credential on its command line.
struct Takes {
    part: Part,
    /// The letters of the option, and the flags that may stand before one.
    short: &'static str,
    flags: &'static str,
    long: &'static [&'static str],
    /// The value may follow the letter at once, and as a word of its own.
    attached: bool,
    apart: bool,
    /// The value is `user:password`.
    pair: bool,
}

const fn takes(short: &'static str, attached: bool, apart: bool) -> Takes {
    Takes {
        part: Part::Whole,
        short,
        flags: "",
        long: &[],
        attached,
        apart,
        pair: false,
    }
}

const COUNT: usize = 9;
/// The kinds of program, by the first letters of their names.
static KINDS: [(&[&str], Takes); COUNT] = [
    (
        &["curl"],
        Takes {
            flags: "0123456789aBfgGiIjJklLMnNOpqRsSvVZ#",
            long: &["--user", "--proxy-user"],
            pair: true,
            ..takes("uU", true, true)
        },
    ),
    (
        &["http", "xh"],
        Takes {
            long: &["--auth"],
            pair: true,
            ..takes("a", false, true)
        },
    ),
    // `-p` with nothing after it asks for the password.
    (&["mysql", "mariadb", "7z"], takes("p", true, false)),
    (
        &["sshpass"],
        Takes {
            part: Part::Own,
            ..takes("p", true, true)
        },
    ),
    (&["mongo"], takes("p", false, true)),
    (&["redis-cli"], takes("a", false, true)),
    (&["sqlcmd", "bcp", "mosquitto"], takes("P", true, true)),
    (&["zip", "unzip"], takes("P", false, true)),
    (&["ldap"], takes("w", true, true)),
];
/// `docker`, `podman`, `helm`, `az` and the others that sign in to a registry
/// or a cloud.
static LOGIN: Takes = Takes {
    part: Part::Login,
    ..takes("p", true, true)
};

/// Ports, not a password: `3306:3306`, `127.0.0.1:80:8080/tcp`, or the usual
/// port of the program itself.
static PORTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:(?:(?:[0-9]{1,3}(?:\.[0-9]{1,3}){3}|\[[0-9A-Fa-f:]+\]|localhost):)?",
        r"[0-9]{0,5}(?:-[0-9]{1,5})?:[0-9]{1,5}(?:-[0-9]{1,5})?(?:/(?:tcp|udp|sctp))?",
        r"|3306|3307|33060|2701[789])$",
    ))
    .unwrap()
});

impl Takes {
    /// The value this option of the command has, and whether it is the next
    /// word.
    fn value(&self, text: &str, words: &[Word], at: usize) -> Option<(Found, bool)> {
        let word = &words[at];
        let held = &text[word.content..word.end];
        let rest = match self.long.iter().find_map(|name| held.strip_prefix(name)) {
            Some(rest) => {
                if !(rest.is_empty() || rest.starts_with('=')) {
                    return None;
                }
                rest
            }
            None => {
                let letters = held.strip_prefix('-')?;
                let letter = letters.find(|c: char| !self.flags.contains(c))?;
                let rest = letters[letter..].strip_prefix(|c: char| self.short.contains(c))?;
                // `-port 3307`, `-protocol=tcp`: a long option's name.
                let name = rest.split('=').next().unwrap_or(rest);
                if ["ort", "rotocol", "assword"].contains(&name) {
                    return None;
                }
                rest
            }
        };
        if rest.is_empty() {
            let next = words.get(at + 1).filter(|_| self.apart)?;
            let found = if next.quoted {
                Found::quoted(next.content, next.end)?
            } else {
                value_at(text, next.start)?.until(next.end)?
            };
            return Some((found, true));
        }
        let start = word.end - rest.len();
        let start = match rest.strip_prefix('=') {
            Some(_) if self.apart => start + 1,
            None if self.attached => start,
            _ => return None,
        };
        let found = if word.quoted {
            Found::quoted(start, word.end)?
        } else {
            value_at(text, start)?.until(word.end)?
        };
        Some((found, false))
    }

    /// The credential in the option's value.
    fn credential(&self, text: &str, mut found: Found) -> Option<(usize, usize)> {
        let held = &text[found.start..found.end];
        let digits = |part: &str| part.len() <= 5 && part.bytes().all(|b| b.is_ascii_digit());
        if self.pair {
            let colon = held.find(':')?;
            let (user, password) = (&held[..colon], &held[colon + 1..]);
            // An address, or a user's and a group's number.
            if password.starts_with("//")
                || !user.is_empty() && !password.is_empty() && digits(user) && digits(password)
            {
                return None;
            }
            if password.is_empty() {
                // `-u me:'…'`.
                if !found.quoted
                    && text[found.end..].starts_with(['"', '\'', '\\'])
                    && let Some(value) = value_at(text, found.end).filter(|value| value.quoted)
                {
                    return written_out(text, value).then_some((value.start, value.end));
                }
                // A token given as the user name.
                return (user.len() > 15 && credential_userinfo(user) && !stands_for(user))
                    .then_some((found.start, found.start + colon));
            }
            found.start += colon + 1;
        } else if PORTS.is_match(held.trim_end_matches(['.', ',', ':', '!', '?'])) {
            return None;
        }
        written_out(text, found).then_some((found.start, found.end))
    }
}

/// The options after the subcommand `login`, as the number of the first word
/// after it: `docker login`, `helm registry login`, `az acr login`.
fn after_login(text: &str, words: &[Word]) -> Option<usize> {
    let held = |at: usize| words.get(at).map(|word| &text[word.content..word.end]);
    let mut at = 0;
    loop {
        match held(at)? {
            "login" => return Some(at + 1),
            "registry" | "auth" | "acr" => at += 1,
            option if option.starts_with('-') => {
                let next_is_login = held(at + 1) == Some("login");
                at += if option.contains('=') || next_is_login {
                    1
                } else {
                    2
                };
            }
            _ => return None,
        }
    }
}

/// The command that starts with the program's name at `start..end`: where its
/// arguments begin and how they stand. None where the name starts no command.
fn command(text: &str, start: usize, end: usize) -> Option<(usize, Style)> {
    let bytes = text.as_bytes();
    let floor = text.floor_char_boundary(start.saturating_sub(REACH));
    // The program's folder.
    let mut from = start;
    if from > floor && matches!(bytes[from - 1], b'/' | b'\\') {
        while from > floor {
            let byte = bytes[from - 1];
            let stops = byte.is_ascii_whitespace()
                || b"\"'`;|&()<>=,[]{}".contains(&byte)
                || matches!(byte, b'n' | b'r' | b't') && escapes(bytes, from - 1) == 1;
            if stops {
                break;
            }
            from -= 1;
        }
        if text.get(from..start)?.contains("://") {
            return None;
        }
    }
    // `@mysql …`, a line of a Makefile.
    if from > 0 && bytes[from - 1] == b'@' && !matches!(edge(bytes, from - 1), Edge::Mark) {
        from -= 1;
    }
    let run = bytes[end..].iter().take_while(|b| **b == b'\\').count();
    if let Some(quote @ (b'"' | b'\'')) = bytes.get(end + run).copied() {
        // The name's own quotes; its folder may hold spaces.
        let mut open = from;
        while open == 0 || bytes[open - 1] != quote || escapes(bytes, open - 1) != run {
            open = open.checked_sub(1)?;
            if open <= floor || start - open > 260 || matches!(bytes[open - 1], b'\n' | b'\r') {
                return None;
            }
        }
        let open = open - 1 - run;
        let after = end + run + 1;
        let next = trimmed_start(bytes, after);
        return match bytes.get(next) {
            Some(b',' | b')') => {
                let mut items = items_before(text, open)?;
                // `spawn("docker", ["exec", "db", "mysql", "-px"])`.
                if matches!(items.first(), Some(&("exec" | "run" | "compose"))) {
                    items.insert(0, "docker");
                }
                match lead(&items) {
                    Lead::Program => Some((next, Style::List)),
                    Lead::Argument(_) => None,
                }
            }
            _ if matches!(bytes.get(after), Some(b' ' | b'\t')) => {
                shell_command(text, open).map(|whole| (after, Style::Shell(whole)))
            }
            _ => None,
        };
    }
    if bytes.get(end) == Some(&b',') {
        let (words, _) = words_before(text, from)?;
        let first = from > 0 && bytes[from - 1] == b'[';
        let item =
            || matches!(before(text, from, floor), Before::Word(word, _) if word.ends_with(','));
        return (words.is_empty() && (first || item())).then_some((end + 1, Style::Flow));
    }
    shell_command(text, from).map(|whole| (end, Style::Shell(whole)))
}

/// Past white space, line breaks and escaped line breaks from `at` on, at
/// most 256 bytes.
fn trimmed_start(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < from + 256 {
        match bytes.get(at) {
            Some(b' ' | b'\t' | b'\n' | b'\r') => at += 1,
            Some(b'\\') if matches!(bytes.get(at + 1), Some(b'n' | b'r' | b't')) => at += 2,
            _ => break,
        }
    }
    at
}

/// Whether a command starts at `at`, and the quote around it when it is the
/// first thing in one.
fn shell_command(text: &str, at: usize) -> Option<Option<(u8, usize)>> {
    let (words, line) = words_before(text, at)?;
    match lead(&words) {
        Lead::Program => {}
        Lead::Argument(_) if spoken(&words) => {}
        Lead::Argument(_) => return None,
    }
    let bytes = text.as_bytes();
    Some(line.checked_sub(1).and_then(|quote| {
        matches!(bytes[quote], b'"' | b'\'').then(|| (bytes[quote], escapes(bytes, quote)))
    }))
}

/// `curl -u user:pass`, `mysql -px`, `sshpass -p x`, `docker login -p x`.
pub(super) fn command_options(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    // How far the commands of each kind of program have been read.
    let mut read = [0; COUNT + 1];
    let mut from = 0;
    while let Some(found) = NAMES.find_at(text, from) {
        // What follows the name is one character.
        let end = found.end() - 1;
        from = end;
        let name = text[found.start()..end].trim_end_matches(".exe");
        let kind = KINDS
            .iter()
            .position(|(names, _)| names.iter().any(|first| name.starts_with(first)));
        let takes = kind.map_or(&LOGIN, |kind| &KINDS[kind].1);
        let kind = kind.unwrap_or(COUNT);
        if found.start() < read[kind] {
            continue;
        }
        let Some((start, style)) = command(text, found.start(), end) else {
            continue;
        };
        let (words, stop) = words_after(text, start, style);
        read[kind] = stop;
        let mut at = match takes.part {
            Part::Login => match after_login(text, &words) {
                Some(at) => at,
                None => continue,
            },
            _ => 0,
        };
        while let Some(word) = words.get(at) {
            let held = &text[word.content..word.end];
            if takes.part == Part::Own && !held.starts_with('-') {
                read[kind] = word.start;
                break;
            }
            at += 1;
            if let Some((value, next)) = takes.value(text, &words, at - 1) {
                at += usize::from(next);
                ranges.extend(takes.credential(text, value));
            } else if takes.part == Part::Own && ["-f", "-d", "-P"].contains(&held) {
                at += 1;
            }
        }
    }
    ranges
}
