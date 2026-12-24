//! Text for a terminal, without the control sequences that a file, a file
//! name, a heading or a pull request's title put into it.
//!
//! A terminal acts on more than letters: an escape sequence can set the
//! clipboard, move the cursor over a line already shown or make a link's
//! text differ from its target. [`plain`] keeps newlines and tabs and drops
//! every other control character, whole escape sequences and the direction
//! marks that write a line backwards; [`styled`] also keeps the colour codes
//! a view is written with ([`COLOURS`]).
//!
//! The engine's answers and messages pass here in [`crate::cli::Output`],
//! `terse::Answer`, `prs::cmd_prs` and this crate's `eprintln!`. JSON keeps
//! its bytes.

/// The parameters of the colour codes a view is written with (`ESC [ <code>
/// m`), the reset (`0`) included.
pub const COLOURS: [&str; 7] = ["0", "1", "2", "31", "32", "33", "36"];

/// Whether `c` turns the direction of the text around it: the embeddings,
/// overrides and isolates (U+202A to U+202E, U+2066 to U+2069). Text in a
/// right-to-left script needs none of them to read correctly.
fn turns_direction(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Whether a terminal only shows `c`.
pub fn harmless(c: char) -> bool {
    matches!(c, '\n' | '\t') || !(c.is_control() || turns_direction(c))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    #[default]
    Text,
    /// After ESC.
    Escape,
    /// After ESC and characters from space to `/` (`ESC ( B`).
    Intermediate,
    /// In a control sequence (CSI: `ESC [`, U+009B).
    Control,
    /// In a control string (OSC, DCS, SOS, PM, APC), which ends at BEL or
    /// at the string terminator (`ESC \`, U+009C).
    Command,
    /// After an ESC in a control string.
    CommandEscape,
}

/// Removes what a terminal acts on from text given in pieces. A sequence
/// cut between two pieces is held back until its end is known; one that is
/// never finished (at the end of the line for a control string, or at
/// [`Cleaner::finish`]) loses its start only, so a file name that opens a
/// sequence cannot hide the text the program prints after it.
#[derive(Clone, Debug, Default)]
pub struct Cleaner {
    colours: bool,
    state: State,
    /// The characters of the unfinished sequence after its start.
    held: String,
    /// A colour is on that no reset has ended.
    coloured: bool,
}

impl Cleaner {
    /// `colours`: keep the codes of [`COLOURS`].
    pub fn new(colours: bool) -> Self {
        Self {
            colours,
            ..Self::default()
        }
    }

    /// `piece` as it may be printed now.
    pub fn push(&mut self, piece: &str) -> String {
        let mut out = String::with_capacity(piece.len());
        for c in piece.chars() {
            self.step(c, &mut out);
        }
        out
    }

    /// What was held back, at the end of the text, and a reset when a
    /// colour is still on.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        self.release(&mut out);
        self.state = State::Text;
        if std::mem::take(&mut self.coloured) {
            out.push_str("\u{1b}[0m");
        }
        out
    }

    /// Print the characters of a sequence that turned out to be none.
    fn release(&mut self, out: &mut String) {
        out.extend(self.held.drain(..).filter(|&c| harmless(c)));
    }

    fn step(&mut self, c: char, out: &mut String) {
        // A character that ends a sequence without belonging to it is
        // looked at again in the state it leads to.
        loop {
            match self.state {
                State::Text => {
                    match c {
                        '\u{1b}' => self.state = State::Escape,
                        '\u{9b}' => self.state = State::Control,
                        '\u{90}' | '\u{98}' | '\u{9d}'..='\u{9f}' => self.state = State::Command,
                        c if harmless(c) => out.push(c),
                        _ => {}
                    }
                    return;
                }
                State::Escape => {
                    self.state = match c {
                        '\u{1b}' => State::Escape,
                        '[' => State::Control,
                        ']' | 'P' | 'X' | '^' | '_' => State::Command,
                        ' '..='/' => State::Intermediate,
                        '0'..='~' => State::Text,
                        _ => {
                            self.state = State::Text;
                            continue;
                        }
                    };
                    return;
                }
                State::Intermediate => {
                    match c {
                        ' '..='/' => {}
                        '0'..='~' => self.state = State::Text,
                        _ => {
                            self.state = State::Text;
                            continue;
                        }
                    }
                    return;
                }
                State::Control => {
                    match c {
                        // Parameters come before the characters from space
                        // to `/`.
                        '0'..='?' if !self.held.ends_with(|c: char| matches!(c, ' '..='/')) => {
                            self.held.push(c);
                        }
                        ' '..='/' => self.held.push(c),
                        '@'..='~' => {
                            if self.colours && c == 'm' && COLOURS.contains(&self.held.as_str()) {
                                self.coloured = self.held != "0";
                                out.push_str("\u{1b}[");
                                out.push_str(&self.held);
                                out.push('m');
                            }
                            self.held.clear();
                            self.state = State::Text;
                        }
                        _ => {
                            self.release(out);
                            self.state = State::Text;
                            continue;
                        }
                    }
                    return;
                }
                State::Command => {
                    match c {
                        '\u{7}' | '\u{9c}' => {
                            self.held.clear();
                            self.state = State::Text;
                        }
                        '\u{1b}' => self.state = State::CommandEscape,
                        // The end of the line, and the two characters that
                        // cancel a sequence.
                        '\n' | '\u{18}' | '\u{1a}' => {
                            self.release(out);
                            self.state = State::Text;
                            continue;
                        }
                        c => self.held.push(c),
                    }
                    return;
                }
                State::CommandEscape => {
                    if c == '\\' {
                        self.held.clear();
                        self.state = State::Text;
                        return;
                    }
                    self.release(out);
                    self.state = State::Escape;
                }
            }
        }
    }
}

fn cleaned(text: &str, colours: bool) -> String {
    if text.chars().all(harmless) {
        return text.to_owned();
    }
    let mut cleaner = Cleaner::new(colours);
    let mut out = cleaner.push(text);
    out.push_str(&cleaner.finish());
    out
}

/// `text` without anything a terminal acts on.
pub fn plain(text: &str) -> String {
    cleaned(text, false)
}

/// `text` without anything a terminal acts on but [`COLOURS`].
pub fn styled(text: &str) -> String {
    cleaned(text, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text with sequences, and what is left of it.
    const CASES: &[(&str, &str)] = &[
        (
            "plain text\n\twith é, 漢字 and שלום\n",
            "plain text\n\twith é, 漢字 and שלום\n",
        ),
        // CSI.
        (
            "a\u{1b}[2Jb\u{1b}[1;1Hc\u{1b}[38;5;196md\u{1b}[?25le",
            "abcde",
        ),
        ("a\u{1b}[0 qb", "ab"),
        // OSC, ended by BEL, by ESC \ and by U+009C.
        ("a\u{1b}]52;c;eA==\u{7}b", "ab"),
        (
            "a\u{1b}]8;;https://x.example/\u{1b}\\b\u{1b}]8;;\u{1b}\\c",
            "abc",
        ),
        ("a\u{1b}]0;title\u{9c}b", "ab"),
        // DCS, APC, PM and SOS.
        (
            "a\u{1b}Pq#0\u{1b}\\b\u{1b}_x\u{1b}\\c\u{1b}^x\u{1b}\\d\u{1b}Xx\u{1b}\\e",
            "abcde",
        ),
        // The one-character introducers.
        (
            "a\u{9b}2Jb\u{9d}52;c;eA==\u{7}c\u{90}q\u{9c}d\u{9f}x\u{9c}e\u{9e}x\u{9c}f\u{98}x\u{9c}g",
            "abcdefg",
        ),
        // Two and three character sequences.
        ("a\u{1b}cb\u{1b}(0c\u{1b}7d", "abcd"),
        // Control characters.
        ("a\r\nb\u{8}c\u{0}d\u{7f}e\u{85}f\u{b}\u{c}g", "a\nbcdefg"),
        // Direction.
        (
            "a\u{202e}b\u{202a}\u{202b}\u{202c}\u{202d}c\u{2066}\u{2067}\u{2068}\u{2069}d",
            "abcd",
        ),
        // A sequence that is never finished hides nothing after it.
        (
            "name\u{1b}]52;c;eA== (12 files)\nnext",
            "name52;c;eA== (12 files)\nnext",
        ),
        ("name\u{1b}] (12 files)\u{1b}[2Jnext", "name (12 files)next"),
        ("name\u{1b}[\nnext", "name\nnext"),
        ("name\u{1b}[é", "nameé"),
        ("name\u{1b}\nnext\u{1b}", "name\nnext"),
        ("name\u{1b}[12\u{1b}[2Jnext", "name12next"),
        ("a\u{1b}]x\u{202e}\u{8}", "ax"),
        // Taking one sequence out makes no other.
        ("\u{1b}\u{1b}[31m[31mx", "[31mx"),
        ("\u{1b}\u{202e}[31mx", "[31mx"),
        ("\u{1b}[3\u{1b}[31m1mx", "31mx"),
    ];

    fn acting(text: &str) -> bool {
        text.chars().any(|c| !harmless(c))
    }

    #[test]
    fn nothing_a_terminal_acts_on_is_left() {
        for (text, left) in CASES {
            assert_eq!(plain(text), *left, "{text:?}");
            assert!(!acting(&plain(text)), "{text:?}");
        }
        for c in (0..=0x2100).filter_map(char::from_u32) {
            for text in [
                format!("{c}"),
                format!("\u{1b}{c}"),
                format!("\u{1b}[{c}m{c}"),
            ] {
                assert!(!acting(&plain(&text)), "{text:?}");
            }
        }
    }

    /// Cut anywhere, a text comes out as it does in one piece, and no piece
    /// ends in a sequence.
    #[test]
    fn a_sequence_cut_between_two_pieces_is_held_back() {
        for (text, left) in CASES {
            let cuts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
            for &cut in &cuts {
                let mut cleaner = Cleaner::new(false);
                let (first, second) = text.split_at(cut);
                let pieces = [cleaner.push(first), cleaner.push(second), cleaner.finish()];
                assert!(pieces.iter().all(|piece| !acting(piece)), "{pieces:?}");
                assert_eq!(pieces.concat(), *left, "{text:?} at {cut}");
            }
            let mut cleaner = Cleaner::new(false);
            let mut out: String = text
                .chars()
                .map(|c| cleaner.push(c.encode_utf8(&mut [0; 4])))
                .collect();
            out.push_str(&cleaner.finish());
            assert_eq!(out, *left, "{text:?}");
        }
        // Text is shown as it comes, up to the sequence.
        let mut cleaner = Cleaner::new(false);
        assert_eq!(cleaner.push("shown \u{1b}]52;c;eA"), "shown ");
        assert_eq!(cleaner.push("==\u{7}at once"), "at once");
        assert_eq!(cleaner.finish(), "");
    }

    #[test]
    fn only_the_colours_of_a_view_are_kept() {
        let view = "\u{1b}[1m\u{1b}[32mREADY\u{1b}[0m\u{1b}[0m \u{1b}[36mx\u{1b}[0m";
        assert_eq!(styled(view), view);
        assert_eq!(plain(view), "READY x");
        assert_eq!(
            styled("a\u{1b}[8mb\u{1b}[2Jc\u{1b}[31md"),
            "abc\u{1b}[31md\u{1b}[0m"
        );
    }
}
