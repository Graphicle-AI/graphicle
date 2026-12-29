use regex::Regex;
use std::sync::OnceLock;
use tiktoken_rs::CoreBPE;

fn tokenizer() -> &'static CoreBPE {
    static TOKENIZER: OnceLock<CoreBPE> = OnceLock::new();
    TOKENIZER.get_or_init(|| tiktoken_rs::cl100k_base().expect("bundled reference tokenizer"))
}

/// The longest text given to the tokenizer at once, in bytes. Its regular
/// expression keeps a state per character of a run of white space, and gives
/// up, which the tokenizer answers with a panic, at a million of them.
const AT_ONCE: usize = 500_000;

/// The cl100k tokens of `text`.
pub fn count(text: &str) -> usize {
    if text.len() <= AT_ONCE {
        return tokenizer().encode_ordinary(text).len();
    }
    PrefixCounts::new(text, AT_ONCE / 2).count(text.len())
}

/// The tokens of a stretch between two split positions ([`PrefixCounts`]):
/// exact up to [`AT_ONCE`] bytes. A longer one is a single run without any
/// place to split it, and is counted in cuts of that length.
fn count_stretch(mut text: &str) -> usize {
    let mut tokens = 0;
    while text.len() > AT_ONCE {
        let mut cut = AT_ONCE;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let (head, rest) = text.split_at(cut);
        tokens += tokenizer().encode_ordinary(head).len();
        text = rest;
    }
    tokens + tokenizer().encode_ordinary(text).len()
}

/// Token counts of prefixes of one text, each exactly `count(&text[..end])`.
///
/// `count` is additive over the pieces of cl100k's pre-tokenizer, and the
/// pattern has no look-behind, so a prefix can be split at any position `p`
/// that is a piece boundary of every longer prefix, provided the pieces before
/// `p` never look at text from `p` on. Three kinds of position qualify:
/// - an ASCII space after a non-whitespace character: the piece holding that
///   character (letters, digits, punctuation or a contraction) cannot take a
///   following space, and every earlier piece stopped at or before it;
/// - just after a line break followed by spaces or tabs and then a printable
///   ASCII character, once the prefix reaches that character: the piece
///   holding the break ends right after it (a punctuation run takes line
///   breaks only at its end; a whitespace run holding a break ends at its last
///   break unless it runs to the end of the input);
/// - an ASCII character that is not a letter after an ASCII letter, or not a
///   digit after an ASCII digit: a letter run, a contraction and a digit
///   group end before it, and no earlier piece looks past them, so long runs
///   without spaces or breaks (base64 in an SVG, a lock file's hashes) are
///   split too.
///
/// A prefix's count is then the counts of whole segments between kept
/// positions plus the count of its partial last segment. Segments are counted
/// once and reused, so each probe of `prefix` tokenizes a few dozen bytes
/// instead of the whole prefix. `tests/native_contracts.rs` checks the
/// equality against direct counts on adversarial and random texts.
struct PrefixCounts<'a> {
    text: &'a str,
    /// Kept split positions, increasing, `0` first.
    starts: Vec<usize>,
    /// `anchors[i]`: the split at `starts[i]` is exact for an end at it or past
    /// this position (the printable character after a line break's
    /// indentation; the position itself for a space split).
    anchors: Vec<usize>,
    /// `totals[i]` is `count(&text[..starts[i]])`, filled in order on demand.
    totals: Vec<usize>,
}

/// Fewest bytes between kept split positions: a probe tokenizes about this
/// much plus one word, and the whole text is tokenized once in segments of
/// about this size.
const SEGMENT: usize = 64;

/// The positions at which `text` may be split so that the parts' token counts
/// add up to the count of the whole, at least `segment` bytes apart, `0`
/// first, and the anchor of each (`PrefixCounts::anchors`).
pub(crate) fn split_points(text: &str, segment: usize) -> (Vec<usize>, Vec<usize>) {
    let bytes = text.as_bytes();
    let (mut starts, mut anchors) = (vec![0], vec![0]);
    let mut previous: Option<char> = None;
    for (i, c) in text.char_indices() {
        let far = i >= starts[starts.len() - 1] + segment;
        if far && c == ' ' && previous.is_some_and(|p| !p.is_whitespace()) {
            starts.push(i);
            anchors.push(i);
        } else if far && c == '\n' {
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            // Only ASCII bytes are compared, so every offset is a char boundary.
            if j < bytes.len() && (0x21..=0x7e).contains(&bytes[j]) {
                starts.push(i + 1);
                anchors.push(j);
            }
        } else if far
            && c.is_ascii()
            && previous.is_some_and(|p| {
                (p.is_ascii_alphabetic() && !c.is_ascii_alphabetic())
                    || (p.is_ascii_digit() && !c.is_ascii_digit())
            })
        {
            starts.push(i);
            anchors.push(i);
        }
        previous = Some(c);
    }
    (starts, anchors)
}

impl<'a> PrefixCounts<'a> {
    fn new(text: &'a str, segment: usize) -> Self {
        let (starts, anchors) = split_points(text, segment);
        Self {
            text,
            starts,
            anchors,
            totals: vec![0],
        }
    }

    fn total(&mut self, index: usize) -> usize {
        while self.totals.len() <= index {
            let i = self.totals.len();
            let line = &self.text[self.starts[i - 1]..self.starts[i]];
            self.totals.push(self.totals[i - 1] + count_stretch(line));
        }
        self.totals[index]
    }

    fn count(&mut self, end: usize) -> usize {
        let mut index = self.starts.partition_point(|&start| start <= end) - 1;
        // An end inside the indentation after a break: the break and those
        // spaces are one piece, so split at the line before instead.
        if self.starts[index] < end && self.anchors[index] >= end {
            index -= 1;
        }
        let start = self.starts[index];
        let tail = if start < end {
            count_stretch(&self.text[start..end])
        } else {
            0
        };
        self.total(index) + tail
    }
}

/// Always return an exact UTF-8 prefix within both limits. No replacement characters.
pub fn prefix(text: &str, tokens: usize, characters: usize) -> String {
    if tokens == 0 || characters == 0 {
        return String::new();
    }
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain([text.len()])
        .take(characters.saturating_add(1))
        .collect();
    let last = *boundaries.last().unwrap_or(&0);
    // Same probes and comparisons as counting each prefix from scratch; only
    // the cost of each count changes, so the result is identical.
    let mut counts = PrefixCounts::new(&text[..last], SEGMENT);
    if counts.count(last) <= tokens {
        return text[..last].to_owned();
    }
    let (mut low, mut high) = (0usize, boundaries.len() - 1);
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if counts.count(boundaries[mid]) <= tokens {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    // Token boundaries can merge after appending text. Correctness requires a
    // final count; maximizing every last token is not a semantic guarantee.
    while low > 0 && counts.count(boundaries[low]) > tokens {
        low -= 1;
    }
    text[..boundaries[low]].to_owned()
}

/// `count(&text[..end])` for each end, computed as `prefix` does (see
/// `PrefixCounts`) with split positions at least `segment` bytes apart;
/// exposed so the equivalence can be tested with every candidate split.
pub fn prefix_counts(text: &str, ends: &[usize], segment: usize) -> Vec<usize> {
    let mut counts = PrefixCounts::new(text, segment);
    ends.iter().map(|&end| counts.count(end)).collect()
}

/// Whether `c` is a letter of a script written without spaces between words:
/// Chinese characters, Japanese kana, Thai, Lao, Khmer, Burmese and the other
/// scripts Unicode breaks only with a dictionary (Line_Break=SA). Their
/// decimal digits are not: a number is one word.
fn spaceless(c: char) -> bool {
    if c < '\u{e00}' {
        return false;
    }
    match c {
        // Thai, Lao, Myanmar, Khmer, Tai Le, New Tai Lue, Tai Tham.
        '\u{e00}'..='\u{eff}'
        | '\u{1000}'..='\u{109f}'
        | '\u{1780}'..='\u{17ff}'
        | '\u{1950}'..='\u{19df}'
        | '\u{1a20}'..='\u{1aaf}'
        // Myanmar Extended-B and -A, Tai Viet, Ahom.
        | '\u{a9e0}'..='\u{a9ff}'
        | '\u{aa60}'..='\u{aadf}'
        | '\u{11700}'..='\u{1174f}' => !c.is_numeric(),
        // Han with its iteration mark, zero and numerals, and kana.
        '\u{3005}'..='\u{3007}'
        | '\u{3021}'..='\u{3029}'
        | '\u{3031}'..='\u{3035}'
        | '\u{3038}'..='\u{303c}'
        | '\u{3041}'..='\u{30ff}'
        | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff66}'..='\u{ff9f}'
        | '\u{1aff0}'..='\u{1b16f}'
        | '\u{20000}'..='\u{3ffff}' => true,
        _ => false,
    }
}

/// A combining mark (\p{M}); no character below U+0300 is one.
fn mark(c: char) -> bool {
    static MARK: OnceLock<Regex> = OnceLock::new();
    c >= '\u{300}'
        // Kana, Han and Yi, the longest runs `cut` reads, hold none.
        && !matches!(c, '\u{3041}'..='\u{3096}' | '\u{30a0}'..='\u{a48c}')
        && MARK
            .get_or_init(|| Regex::new(r"^\p{M}$").unwrap())
            .is_match(c.encode_utf8(&mut [0; 4]))
}

/// Whether [`words`] may read `value` by the rules for combining marks and
/// for scripts without spaces. Any other text gives the words it always gave,
/// so what was counted of it before those rules still holds.
pub fn has_script_rules(value: &str) -> bool {
    !value.is_ascii() && (value.chars().any(spaceless) || marked().is_match(value))
}

/// A combining mark or a Hangul letter written in parts (conjoining jamo).
fn marked() -> &'static Regex {
    static MARKED: OnceLock<Regex> = OnceLock::new();
    MARKED.get_or_init(|| {
        Regex::new(r"[\p{M}\u{1100}-\u{11ff}\u{a960}-\u{a97c}\u{d7b0}-\u{d7fb}]").unwrap()
    })
}

/// `value` with each letter and its combining marks in composed form (NFC),
/// so that an accent written either way is the same word, and with the marks
/// that do not belong to a word's spelling left out. Only the clusters that
/// hold a mark change.
fn compose(value: &str) -> std::borrow::Cow<'_, str> {
    static CLUSTER: OnceLock<Regex> = OnceLock::new();
    if value.is_ascii() || !marked().is_match(value) {
        return value.into();
    }
    // A letter with its marks (and a joiner between them and the next
    // letter, as Indic conjuncts are written), or a run of jamo.
    let cluster = CLUSTER.get_or_init(|| {
        Regex::new(
            r"[\p{L}\p{N}]\p{M}+(?:[\u{200c}\u{200d}]\p{M}*)?|[\u{ac00}-\u{d7a3}]?[\u{1100}-\u{11ff}\u{a960}-\u{a97c}\u{d7b0}-\u{d7fb}]+",
        )
        .unwrap()
    });
    cluster.replace_all(value, |found: &regex::Captures<'_>| {
        let mut out = String::new();
        for c in graphicle::paths::nfc(&found[0]).chars() {
            match c {
                // Variation selectors choose a glyph, not a letter.
                '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}' | '\u{180b}'..='\u{180f}' => {}
                '\u{200c}' | '\u{200d}' => {}
                // Hebrew and Arabic vowel points: optional, so a word is
                // found with and without them.
                '\u{591}'..='\u{5c7}'
                | '\u{610}'..='\u{61a}'
                | '\u{64b}'..='\u{65f}'
                | '\u{670}'
                | '\u{6d6}'..='\u{6ed}'
                    if mark(c) => {}
                // Enclosing marks (a keycap's square) end a word.
                '\u{488}'
                | '\u{489}'
                | '\u{1abe}'
                | '\u{a670}'..='\u{a672}'
                | '\u{20d0}'..='\u{20ff}' => out.push(' '),
                c => out.push(c),
            }
        }
        out
    })
}

/// The words of `value` that search counts and matches, in lower case and in
/// order: runs of letters and digits with their combining marks, with
/// `camelCase` split. A stretch of a script written without spaces gives its
/// overlapping pairs of characters (each with its marks), as Lucene's
/// CJKAnalyzer cuts Chinese and Japanese; a single character is itself.
/// Pairs need no dictionary, and a question and a passage are always cut
/// alike.
pub fn words(value: &str) -> Vec<String> {
    static CAMEL: OnceLock<Regex> = OnceLock::new();
    static WORDS: OnceLock<Regex> = OnceLock::new();
    let composed = compose(value);
    let mut lower = CAMEL
        .get_or_init(|| Regex::new(r"([a-z0-9])([A-Z])").unwrap())
        .replace_all(&composed, "$1 $2")
        .to_lowercase();
    // The lower case of "\u{130}" is an `i` and a mark, which ends a word here
    // whether the text wrote the mark or not.
    if lower.contains('\u{307}') {
        lower = lower.replace("i\u{307}", "i ");
    }
    let mut found = Vec::new();
    for run in WORDS
        .get_or_init(|| Regex::new(r"[\p{L}\p{N}][\p{L}\p{N}\p{M}]*").unwrap())
        .find_iter(&lower)
    {
        let run = run.as_str();
        if run.is_ascii() || !run.chars().any(spaceless) {
            found.push(run.to_owned());
        } else {
            cut(run, &mut found);
        }
    }
    found
}

/// The words of a run that holds letters of a script without spaces: each
/// stretch of them as overlapping pairs, what stands between them whole.
fn cut(run: &str, found: &mut Vec<String>) {
    // Where each character (with its marks) starts, and whether its script
    // has no spaces.
    let mut starts: Vec<(usize, bool)> = Vec::new();
    for (at, c) in run.char_indices() {
        if starts.is_empty() || !mark(c) {
            starts.push((at, spaceless(c)));
        }
    }
    let end = |i: usize| starts.get(i).map_or(run.len(), |(at, _)| *at);
    let mut from = 0;
    while from < starts.len() {
        let kind = starts[from].1;
        let mut to = from + 1;
        while to < starts.len() && starts[to].1 == kind {
            to += 1;
        }
        if kind && to - from > 1 {
            found.extend((from..to - 1).map(|i| run[end(i)..end(i + 2)].to_owned()));
        } else {
            found.push(run[end(from)..end(to)].to_owned());
        }
        from = to;
    }
}

/// Whether a word of a question says enough to look for: `least` characters,
/// or any word of a script without spaces, whose words here are pairs.
pub fn telling(word: &str, least: usize) -> bool {
    word.chars().take(least).count() == least || word.chars().any(spaceless)
}

/// Where the first blank line of `text` stands: the end of the text before it
/// and the start of the text after it. Lines may end in `\n` or `\r\n`.
pub fn blank_line(text: &str) -> Option<(usize, usize)> {
    let unix = text.find("\n\n").map(|at| (at, at + 2));
    let before = unix.map_or(text.len(), |(at, _)| at + 1);
    let windows = text[..before].find("\n\r\n").map(|at| (at, at + 3));
    let (at, after) = match (unix, windows) {
        (Some(a), Some(b)) => a.min(b),
        (a, b) => a.or(b)?,
    };
    Some((before_break(text, at), after))
}

/// [`blank_line`] for the last blank line of `text`.
pub fn last_blank_line(text: &str) -> Option<(usize, usize)> {
    let unix = text.rfind("\n\n").map(|at| (at, at + 2));
    let windows = text.rfind("\n\r\n").map(|at| (at, at + 3));
    let (at, after) = unix.max(windows)?;
    Some((before_break(text, at), after))
}

/// The end of the line whose `\n` is at `at`, before its `\r` if it has one.
fn before_break(text: &str, at: usize) -> usize {
    at - usize::from(text[..at].ends_with('\r'))
}

pub fn sha256(value: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(value))
}

/// Stable hashes independent of a model's JSON field ordering. Array order is
/// meaningful (procedure steps, citations) and is retained.
pub fn canonical(value: &serde_json::Value) -> String {
    fn ordered(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(fields) => {
                let sorted: std::collections::BTreeMap<_, _> = fields.iter().collect();
                let object = sorted
                    .into_iter()
                    .map(|(key, value)| (key.clone(), ordered(value)))
                    .collect();
                serde_json::Value::Object(object)
            }
            serde_json::Value::Array(values) => {
                serde_json::Value::Array(values.iter().map(ordered).collect())
            }
            _ => value.clone(),
        }
    }
    serde_json::to_string(&ordered(value)).expect("JSON values are serializable")
}
