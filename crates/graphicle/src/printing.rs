//! What the program prints, without the control sequences that a file, a
//! file name, a client's configuration, a server or a model put into it.
//!
//! A terminal acts on more than letters: an escape sequence can set the
//! clipboard, move the cursor over a line already shown or make a link's
//! text differ from its target. So text passes the graph engine's cleaner
//! ([`graphicle::terminal_text`]) on its way to a terminal. It keeps
//! newlines, tabs and, where [`crate::terminal::Style`] colours a view, the
//! colour codes; it drops every other control character, whole escape
//! sequences and the direction marks that write a line backwards.
//!
//! Every print of this crate passes here: `print!`, `println!`, `eprint!`
//! and `eprintln!` below take the place of the standard ones,
//! [`crate::terminal::say`] prints the readable views, and the streamed
//! answer of `ask --pack` keeps a [`Cleaner`] between its pieces.
//!
//! What a program reads keeps its bytes: standard output that is no
//! terminal, and JSON ([`json`]), which on a terminal spells the same
//! characters as `\u` escapes.
use crate::Result;
use graphicle::terminal_text::harmless;
pub use graphicle::terminal_text::{Cleaner, plain, styled};
use std::borrow::Cow;
use std::io::{IsTerminal, Write};

/// `print!` through [`on_stdout`].
macro_rules! print {
    ($($arg:tt)*) => {
        ::std::print!("{}", $crate::printing::on_stdout(::std::format_args!($($arg)*)))
    };
}

/// `println!` through [`on_stdout`].
macro_rules! println {
    ($($arg:tt)*) => {
        ::std::println!("{}", $crate::printing::on_stdout(::std::format_args!($($arg)*)))
    };
}

/// `eprint!` through [`on_stderr`].
#[allow(unused_macros)]
macro_rules! eprint {
    ($($arg:tt)*) => {
        ::std::eprint!("{}", $crate::printing::on_stderr(::std::format_args!($($arg)*)))
    };
}

/// `eprintln!` through [`on_stderr`].
macro_rules! eprintln {
    ($($arg:tt)*) => {
        ::std::eprintln!("{}", $crate::printing::on_stderr(::std::format_args!($($arg)*)))
    };
}

/// Whether standard output is read by a person: a terminal, or whatever
/// `GRAPHICLE_OUTPUT=text` says is shown as on one.
fn for_people() -> bool {
    std::io::stdout().is_terminal()
        || std::env::var(crate::terminal::OUTPUT_ENV).is_ok_and(|value| value == "text")
}

/// A readable view for standard output: cleaned for a person, with the
/// colours of [`crate::terminal::Style`] where it writes any, and as it is
/// in a pipe or a file.
pub fn shown(text: &str) -> Cow<'_, str> {
    if for_people() {
        Cow::Owned(if crate::terminal::Style::detect().is_coloured() {
            styled(text)
        } else {
            plain(text)
        })
    } else {
        Cow::Borrowed(text)
    }
}

/// What `print!` and `println!` print.
pub fn on_stdout(text: std::fmt::Arguments<'_>) -> String {
    let text = text.to_string();
    if for_people() { plain(&text) } else { text }
}

/// What `eprint!` and `eprintln!` print: messages for a person, cleaned in a
/// log file too, which is read in a terminal later.
pub fn on_stderr(text: std::fmt::Arguments<'_>) -> String {
    plain(&text.to_string())
}

/// JSON `text` with the characters a terminal acts on, which JSON leaves as
/// they are (DEL, U+0080 to U+009F and the direction marks), as `\u`
/// escapes: the same value. JSON holds them inside strings only.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if harmless(c) {
            out.push(c);
        } else {
            out.push_str(&format!("\\u{:04x}", u32::from(c)));
        }
    }
    out
}

/// Print the JSON `text` and a newline on standard output: every byte as it
/// is, but on a terminal [`escaped`].
pub fn json(text: &str) -> Result<()> {
    let text = if std::io::stdout().is_terminal() {
        Cow::Owned(escaped(text))
    } else {
        Cow::Borrowed(text)
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}")?;
    out.flush()?;
    Ok(())
}

/// Print what a program reads (a pack) on standard output: every byte as it
/// is, but on a terminal [`plain`].
pub fn machine(text: &str) -> Result<()> {
    let text = if std::io::stdout().is_terminal() {
        Cow::Owned(plain(text))
    } else {
        Cow::Borrowed(text)
    };
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acting(text: &str) -> bool {
        text.chars().any(|c| !harmless(c))
    }

    #[test]
    fn json_on_a_terminal_is_the_same_value() {
        let value = serde_json::json!({"a\u{9b}2J\u{7f}":["\u{1b}[31m\u{202e}\u{2066}é\n\t"]});
        for text in [
            value.to_string(),
            serde_json::to_string_pretty(&value).unwrap(),
        ] {
            let shown = escaped(&text);
            assert!(!acting(&shown), "{shown:?}");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&shown).unwrap(),
                value
            );
        }
        assert_eq!(escaped("{\n  \"a\": 1\n}"), "{\n  \"a\": 1\n}");
    }

    #[test]
    fn messages_on_standard_error_are_cleaned() {
        let name = "x\u{1b}[2Jy";
        assert_eq!(
            on_stderr(format_args!("graphicle: {name}\n")),
            "graphicle: xy\n"
        );
    }
}
