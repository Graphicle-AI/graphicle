//! How deep the tables of a TOML text nest, asked before it is parsed.
//!
//! The parser (`toml`) limits the parts of one dotted key and the brackets in
//! one another, each for itself, but every part of a dotted key is a table
//! too: `x = {a.a.a = {a.a.a = 1}}` is seven tables deep with two pairs of
//! brackets. A few kilobytes make thousands of tables in one another that
//! way, and reading or dropping them takes a call for each, which a thread's
//! stack does not hold. [`within_limits`] adds both up.

/// The most tables and arrays in one another: as many as the parser takes of
/// either kind alone. A `[[header]]` may count for two where it is read (the
/// array and its table), so a value lies at most twice as deep.
const MAX_DEPTH: usize = 80;

/// The length of the string at the start of `text`, its quotes included; the
/// rest of `text` when it does not end.
fn string(text: &[u8]) -> usize {
    let quote = text[0];
    let long = text[1..].starts_with(&[quote; 2]);
    let mut at = if long { 3 } else { 1 };
    while let Some(byte) = text.get(at) {
        if *byte == b'\\' && quote == b'"' {
            at += 2;
        } else if *byte != quote {
            at += 1;
        } else if !long {
            return at + 1;
        } else {
            // Two quotes more may stand before the three that end it.
            let quotes = text[at..].iter().take(5).take_while(|b| **b == quote);
            let quotes = quotes.count();
            at += quotes;
            if quotes >= 3 {
                return at;
            }
        }
    }
    text.len()
}

/// Whether the tables and arrays of the TOML text `text` nest no deeper than
/// [`MAX_DEPTH`], so that it can be parsed on any thread. Read as the parser
/// reads it, up to the first mistake in it, where the parser stops.
pub fn within_limits(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    // The parts of the table header above, and of the key before each open
    // bracket of a value.
    let mut header = 0;
    let mut open: Vec<usize> = Vec::new();
    let mut depth = 0;
    // The parts of the key being read; behind its `=` a dot is a number's.
    let mut parts = 1;
    let mut in_key = true;
    let mut in_header = false;
    while let Some(byte) = bytes.get(at) {
        at += match byte {
            b'"' | b'\'' => string(&bytes[at..]),
            b'#' => bytes[at..]
                .iter()
                .position(|b| *b == b'\n')
                .unwrap_or(bytes.len() - at),
            _ => 1,
        };
        match byte {
            b'.' if in_key => parts += 1,
            b'=' => in_key = false,
            b'\n' if open.is_empty() => (parts, in_key, in_header) = (1, true, false),
            b',' => (parts, in_key) = (1, true),
            b'[' if open.is_empty() && in_key => (header, parts, in_header) = (0, 1, true),
            b']' if in_header => (header, parts, in_header) = (parts, 0, false),
            b'[' | b'{' => {
                open.push(parts);
                depth += parts;
                (parts, in_key) = (1, true);
            }
            b']' | b'}' => {
                depth -= open.pop().unwrap_or(0);
                (parts, in_key) = (1, false);
            }
            _ => {}
        }
        if header + depth + parts > MAX_DEPTH {
            return false;
        }
    }
    true
}

/// The document of `text`; an error for one nested deeper than the limit.
pub(crate) fn parse(text: &str) -> std::result::Result<toml::Value, String> {
    if !within_limits(text) {
        return Err(format!(
            "its tables and arrays nest more than {MAX_DEPTH} deep"
        ));
    }
    toml::from_str(text).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values nested `brackets` deep, each behind a key of `parts` parts.
    fn nested(open: &str, close: &str, brackets: usize, parts: usize) -> String {
        let key = vec!["a"; parts].join(".");
        let line = if open == "{" {
            format!("{{{key} = ")
        } else {
            open.to_string()
        };
        format!("x = {}1{}\n", line.repeat(brackets), close.repeat(brackets))
    }

    #[test]
    fn parts_of_keys_and_brackets_count_together() {
        for (brackets, parts, within) in [
            (1, 79, true),
            (79, 1, true),
            (13, 6, true),
            (2, 40, false),
            (7, 79, false),
            (79, 79, false),
        ] {
            let text = nested("{", "}", brackets, parts);
            assert_eq!(within_limits(&text), within, "{brackets} of {parts}");
            assert_eq!(parse(&text).is_ok(), within, "{brackets} of {parts}");
        }
        assert!(parse(&nested("[", "]", 79, 1)).is_ok());
        let header = vec!["a"; 40].join(".");
        for text in [
            format!("[{header}]\n{header}.b = 1\n"),
            format!("[[{header}]]\n{header}.b = 1\n"),
            format!("[{header}]\nb = {{{header} = 1}}\n"),
            format!("[{header}] # ]\n'b'.\"c\" = [[{{{header} = 1}}]]\n"),
        ] {
            assert!(!within_limits(&text), "{text}");
        }
    }

    /// Brackets, dots and quotes in strings and comments are text, and a
    /// string ends where the parser ends it.
    #[test]
    fn strings_and_comments_are_passed_over() {
        let deep = "{a.a.a.a.a.a = ".repeat(20);
        for quoted in [
            format!("x = '{deep}'"),
            format!("x = \"{deep}\""),
            format!("x = '''\n{deep}\n''''"),
            format!("x = \"\"\"\n{deep}\\\"\"\"\"\"\""),
            format!("# {deep}"),
            format!("x = 1.5 # {deep}"),
            format!("\"{deep}\" = [1.5, 2.5e3, 1979-05-27T07:32:00.999Z]"),
        ] {
            assert!(parse(&quoted).is_ok(), "{quoted}");
        }
        let closed = format!("{deep}1{}", "}".repeat(20));
        for string in [
            "'\"'",
            "\"'\\\"\"",
            "\"\\\\\"",
            "''",
            "\"\"",
            "''''''",
            "\"\"\"\"\"\"",
            "''''a'''''",
            "'''a''b''''",
            "\"\"\"\"a\\\"\"\"\"\"\"",
            "\"\"\"a\"\"\\\\\"\"\"",
        ] {
            let text = format!("s = {string}\nx = {closed}\n");
            assert!(!within_limits(&text), "{text}");
            let text = format!("s = {string}\nx = 1\n");
            assert!(parse(&text).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_manifest_is_read() {
        let text = include_str!("../Cargo.toml");
        assert!(parse(text).unwrap().get("package").is_some());
    }
}
