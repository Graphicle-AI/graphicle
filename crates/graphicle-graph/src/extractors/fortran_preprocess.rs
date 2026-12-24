//! The C preprocessing of a Fortran source, without a C preprocessor.
//!
//! A file ending in `.F90` (or another capital-F suffix) is preprocessed
//! before it is compiled. An external `cpp` reads whatever file a directive
//! names, in more spellings than a filter can know (`#include_next`,
//! `#import`, a comment or a line break inside the word, `__has_include`),
//! so the directives are evaluated here, where nothing opens a file:
//! `#define`, `#undef`, `#if`, `#ifdef`, `#ifndef`, `#elif`, `#else` and
//! `#endif`, with object-like and function-like macros, and an `#error` that
//! is reached. Every other directive is left out.
//!
//! Each line of the source gives one line, so a definition keeps its line
//! number (`cpp -P` drops blank lines). Only the file's own macros are
//! defined: the result is the same on every machine. Fortran's `!` comments
//! and its `//` operator are left as they are. A macro call is read from
//! one line.
use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap},
    rc::Rc,
};

/// What one file may cost: tokens read, copied or compared. A chain of
/// macros that doubles its text at each step stops here.
const BUDGET: usize = 8_000_000;
/// How deep macro arguments and parentheses may nest.
const DEPTH: usize = 100;

type Text = Rc<[u8]>;
/// The macros a token came out of, which do not apply to it again.
type Hidden = Rc<BTreeSet<Text>>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Name,
    Number,
    Quoted,
    Space,
    /// `##` in a macro's body.
    Paste,
    /// Where an empty argument stood beside `##`.
    Nothing,
    Other,
}
#[derive(Clone, Debug)]
struct Token {
    kind: Kind,
    text: Text,
    hidden: Hidden,
}
impl Token {
    fn new(kind: Kind, text: &[u8]) -> Self {
        Self {
            kind,
            text: text.into(),
            hidden: Hidden::default(),
        }
    }
    fn is(&self, text: &[u8]) -> bool {
        self.kind == Kind::Other && *self.text == *text
    }
}
struct Macro {
    /// `None` for an object-like macro.
    parameters: Option<Vec<Text>>,
    /// The last parameter takes the rest of the arguments.
    rest: bool,
    body: Vec<Token>,
}

fn starts_name(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}
fn in_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)
}
/// The end of the quoted text that starts at `at`, on the same line.
fn quoted_end(line: &[u8], at: usize) -> Option<usize> {
    let quote = line[at];
    let close = line[at + 1..].iter().position(|b| *b == quote)?;
    Some(at + close + 2)
}

/// `line` in tokens.
fn tokens(line: &[u8]) -> Vec<Token> {
    let mut out = vec![];
    let mut at = 0;
    while at < line.len() {
        let b = line[at];
        let run = |from: usize, keep: &dyn Fn(u8) -> bool| {
            from + line[from..].iter().take_while(|b| keep(**b)).count()
        };
        let digit = |i: usize| line.get(i).is_some_and(u8::is_ascii_digit);
        let (kind, end) = if starts_name(b) {
            (Kind::Name, run(at, &in_name))
        } else if digit(at) || (b == b'.' && digit(at + 1)) {
            // A number takes the letters after it: `1.0_WP`, `2.5D0`.
            (Kind::Number, run(at + 1, &|b| in_name(b) || b == b'.'))
        } else if blank(b) {
            (Kind::Space, run(at, &blank))
        } else if let Some(end) = matches!(b, b'"' | b'\'')
            .then(|| quoted_end(line, at))
            .flatten()
        {
            (Kind::Quoted, end)
        } else if line[at..].starts_with(b"##") {
            (Kind::Paste, at + 2)
        } else {
            (Kind::Other, at + 1)
        };
        out.push(Token::new(kind, &line[at..end]));
        at = end;
    }
    out
}

/// Whether a line is a directive: `#` after blanks.
fn directive(line: &[u8]) -> Option<&[u8]> {
    let start = line.iter().position(|b| !blank(*b))?;
    (line[start] == b'#').then(|| &line[start + 1..])
}

/// `/* ... */` taken out of `source`, its line breaks kept. Quoted text and,
/// outside directives, Fortran comments are passed over.
fn without_comments(source: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(source.len());
    let mut at = 0;
    // The rest of the line is a Fortran comment, or the line a directive.
    let mut in_directive = directive(source.split(|b| *b == b'\n').next().unwrap_or(b"")).is_some();
    // Where the last `*/` is: without one ahead, `/*` opens nothing.
    let last = source.windows(2).rposition(|w| w == b"*/");
    let line_end = |from: usize| {
        source[from..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(source.len(), |i| from + i)
    };
    // The end of the line `at` is in, looked for once a line.
    let mut line = line_end(0);
    while at < source.len() {
        if line < at {
            line = line_end(at);
        }
        match source[at] {
            b'\n' => {
                out.push(b'\n');
                at += 1;
                line = line_end(at);
                in_directive = directive(&source[at..line]).is_some();
            }
            b'!' if !in_directive => {
                out.extend_from_slice(&source[at..line]);
                at = line;
            }
            b'"' | b'\'' => {
                let end = quoted_end(&source[..line], at).unwrap_or(at + 1);
                out.extend_from_slice(&source[at..end]);
                at = end;
            }
            b'/' if source.get(at + 1) == Some(&b'*')
                && last.is_some_and(|last| last >= at + 2) =>
            {
                let body = &source[at + 2..];
                let end = body
                    .windows(2)
                    .position(|w| w == b"*/")
                    .unwrap_or(body.len());
                out.push(b' ');
                out.extend(body[..end].iter().filter(|b| **b == b'\n'));
                at += 2 + end + 2;
            }
            b => {
                out.push(b);
                at += 1;
            }
        }
    }
    out
}

struct Preprocessor {
    macros: HashMap<Text, Macro>,
    budget: Cell<usize>,
}
impl Preprocessor {
    fn spend(&self, cost: usize) -> Option<()> {
        self.budget.set(self.budget.get().checked_sub(cost)?);
        Some(())
    }

    /// `#define` with the text after the word.
    fn define(&mut self, text: &[u8]) -> Option<()> {
        let mut all = tokens(text).into_iter().peekable();
        while all.next_if(|t| t.kind == Kind::Space).is_some() {}
        let name = all.next().filter(|t| t.kind == Kind::Name)?.text;
        let mut parameters = None;
        let mut rest = false;
        if all.next_if(|t| t.is(b"(")).is_some() {
            let mut names: Vec<Text> = vec![];
            let mut dots = 0;
            loop {
                let token = all.next()?;
                match token.kind {
                    Kind::Space => {}
                    Kind::Name => names.push(token.text),
                    _ if token.is(b",") => {}
                    _ if token.is(b".") => dots += 1,
                    _ if token.is(b")") => break,
                    _ => return None,
                }
            }
            if dots > 0 {
                rest = true;
                names.push(b"__VA_ARGS__"[..].into());
            }
            parameters = Some(names);
        }
        let mut body: Vec<Token> = all.collect();
        while body.last().is_some_and(|t| t.kind == Kind::Space) {
            body.pop();
        }
        let first = body.iter().position(|t| t.kind != Kind::Space).unwrap_or(0);
        body.drain(..first);
        let edge = |t: Option<&Token>| t.is_some_and(|t| t.kind == Kind::Paste);
        if edge(body.first()) || edge(body.last()) {
            return None;
        }
        self.macros.insert(
            name,
            Macro {
                parameters,
                rest,
                body,
            },
        );
        Some(())
    }

    /// `input` with its macros expanded, each token of an expansion hidden
    /// from the macros it came out of.
    fn expand(&self, mut input: Vec<Token>, depth: usize) -> Option<Vec<Token>> {
        if depth > DEPTH {
            return None;
        }
        // The next token is the last one.
        input.reverse();
        let mut out = vec![];
        while let Some(token) = input.pop() {
            self.spend(1)?;
            let found = (token.kind == Kind::Name && !token.hidden.contains(&token.text))
                .then(|| self.macros.get(&token.text))
                .flatten();
            let Some(found) = found else {
                out.push(token);
                continue;
            };
            let (arguments, close) = match &found.parameters {
                None => (vec![], None),
                Some(parameters) => {
                    match self.arguments(&mut input, parameters.len(), found.rest)? {
                        Some((arguments, close)) => (arguments, Some(close)),
                        None => {
                            out.push(token);
                            continue;
                        }
                    }
                }
            };
            let mut hidden: BTreeSet<Text> = match &close {
                Some(close) => token.hidden.intersection(&close.hidden).cloned().collect(),
                None => (*token.hidden).clone(),
            };
            hidden.insert(token.text.clone());
            self.spend(hidden.len())?;
            let body = self.substitute(found, &arguments, &Rc::new(hidden), depth)?;
            input.extend(body.into_iter().rev());
        }
        Some(out)
    }

    /// The arguments of a call of a function-like macro, taken from `input`
    /// (next token last), with the closing parenthesis; `None` inside when
    /// this is no call with that many arguments, and `input` is as before.
    #[allow(clippy::type_complexity)]
    fn arguments(
        &self,
        input: &mut Vec<Token>,
        count: usize,
        rest: bool,
    ) -> Option<Option<(Vec<Vec<Token>>, Token)>> {
        let mut at = input.len();
        let mut next = || {
            at = at.checked_sub(1)?;
            Some(at)
        };
        let opens = loop {
            match next().map(|i| &input[i]) {
                Some(t) if t.kind == Kind::Space => {}
                other => break other.is_some_and(|t| t.is(b"(")),
            }
        };
        if !opens {
            return Some(None);
        }
        let mut arguments = vec![vec![]];
        let mut nested = 0usize;
        let close = loop {
            self.spend(1)?;
            let Some(i) = next() else {
                return Some(None);
            };
            let token = &input[i];
            if token.is(b"(") {
                nested += 1;
            } else if token.is(b")") {
                if nested == 0 {
                    break i;
                }
                nested -= 1;
            } else if token.is(b",") && nested == 0 && !(rest && arguments.len() == count) {
                arguments.push(vec![]);
                continue;
            }
            arguments.last_mut()?.push(token.clone());
        };
        for argument in &mut arguments {
            let filled = |t: &Token| t.kind != Kind::Space;
            let end = argument.iter().rposition(filled).map_or(0, |i| i + 1);
            argument.truncate(end);
            let start = argument.iter().position(filled).unwrap_or(0);
            argument.drain(..start);
        }
        if count == 0 && arguments.len() == 1 && arguments[0].is_empty() {
            arguments.clear();
        }
        if rest && arguments.len() + 1 == count {
            arguments.push(vec![]);
        }
        if arguments.len() != count {
            return Some(None);
        }
        let close_token = input[close].clone();
        input.truncate(close);
        Some(Some((arguments, close_token)))
    }

    /// A macro's body with `arguments` in place of its parameters.
    fn substitute(
        &self,
        found: &Macro,
        arguments: &[Vec<Token>],
        hidden: &Hidden,
        depth: usize,
    ) -> Option<Vec<Token>> {
        // The call was read past each of the parameters, so to list them costs
        // no more than that did.
        let mut places: HashMap<&[u8], usize> = HashMap::new();
        for (at, parameter) in found.parameters.iter().flatten().enumerate() {
            places.entry(parameter).or_insert(at);
        }
        let argument = |token: &Token| {
            (token.kind == Kind::Name)
                .then(|| places.get(&*token.text))
                .flatten()
                .map(|at| &arguments[*at])
        };
        // The next token of the body that is no blank, from `i`.
        let after = |mut i: usize| {
            while found.body.get(i).is_some_and(|t| t.kind == Kind::Space) {
                i += 1;
            }
            i
        };
        let raw = |tokens: &[Token]| {
            if tokens.is_empty() {
                vec![Token::new(Kind::Nothing, b"")]
            } else {
                tokens.to_vec()
            }
        };
        let mut out: Vec<Token> = vec![];
        let mut i = 0;
        while i < found.body.len() {
            let token = &found.body[i];
            self.spend(1)?;
            if token.is(b"#")
                && found.parameters.is_some()
                && let Some(words) = found.body.get(after(i + 1)).and_then(&argument)
            {
                self.spend(words.len())?;
                let mut text = vec![b'"'];
                for word in words {
                    text.extend_from_slice(&word.text);
                }
                text.push(b'"');
                out.push(Token::new(Kind::Quoted, &text));
                i = after(i + 1) + 1;
                continue;
            }
            if token.kind == Kind::Paste {
                let right = found.body.get(after(i + 1))?;
                let mut right = argument(right).map_or_else(|| vec![right.clone()], |a| raw(a));
                while out.last().is_some_and(|t| t.kind == Kind::Space) {
                    out.pop();
                }
                let left = out.pop()?;
                let first = right.remove(0);
                let joined = [&left.text[..], &first.text[..]].concat();
                self.spend(joined.len() + right.len())?;
                let mut joined = tokens(&joined);
                if joined.is_empty() {
                    joined.push(Token::new(Kind::Nothing, b""));
                }
                out.extend(joined);
                out.extend(right);
                i = after(i + 1) + 1;
                continue;
            }
            match argument(token) {
                Some(words) => {
                    self.spend(words.len())?;
                    let pasted = found.body.get(after(i + 1)).map(|t| t.kind) == Some(Kind::Paste);
                    out.extend(if pasted {
                        raw(words)
                    } else {
                        self.expand(words.clone(), depth + 1)?
                    });
                }
                None => out.push(token.clone()),
            }
            i += 1;
        }
        out.retain(|t| t.kind != Kind::Nothing);
        for token in &mut out {
            if token.kind != Kind::Name {
                continue;
            }
            token.hidden = if token.hidden.is_empty() {
                hidden.clone()
            } else {
                self.spend(token.hidden.len() + hidden.len())?;
                Rc::new(token.hidden.union(hidden).cloned().collect())
            };
        }
        // A parenthesis closes a call as the macro that wrote it would.
        for token in out.iter_mut().filter(|t| t.is(b")")) {
            token.hidden = hidden.clone();
        }
        Some(out)
    }

    /// A line of the program: names outside quotes and comments expanded.
    fn line(&self, line: &[u8], out: &mut Vec<u8>) -> Option<()> {
        let all = tokens(line);
        self.spend(all.len())?;
        let known = |t: &Token| t.kind == Kind::Name && self.macros.contains_key(&t.text);
        if !all.iter().any(known) {
            out.extend_from_slice(line);
            return Some(());
        }
        let comment = all.iter().position(|t| t.is(b"!")).unwrap_or(all.len());
        let (code, comment) = all.split_at(comment);
        for token in self.expand(code.to_vec(), 0)?.iter().chain(comment) {
            self.spend(token.text.len())?;
            out.extend_from_slice(&token.text);
        }
        Some(())
    }

    /// The value of an `#if` condition; `None` when it is not a well-formed
    /// one, as `cpp` stops there.
    fn condition(&self, text: &[u8]) -> Option<bool> {
        let mut ready = vec![];
        let mut all = tokens(text)
            .into_iter()
            .filter(|t| t.kind != Kind::Space)
            .peekable();
        while let Some(token) = all.next() {
            self.spend(1)?;
            if token.kind != Kind::Name || *token.text != *b"defined" {
                ready.push(token);
                continue;
            }
            let open = all.next_if(|t| t.is(b"(")).is_some();
            let name = all.next().filter(|t| t.kind == Kind::Name)?;
            if open {
                all.next().filter(|t| t.is(b")"))?;
            }
            let known = self.macros.contains_key(&name.text);
            ready.push(Token::new(Kind::Number, if known { b"1" } else { b"0" }));
        }
        let ready = self.expand(ready, 0)?;
        let mut value = Condition {
            tokens: ready
                .into_iter()
                .filter(|t| t.kind != Kind::Space)
                .collect(),
            at: 0,
        };
        let result = value.choice(0)?;
        (value.at == value.tokens.len()).then_some(result != 0)
    }
}

/// The integer expression of a condition.
struct Condition {
    tokens: Vec<Token>,
    at: usize,
}
impl Condition {
    /// Takes `operator` when its characters come next, side by side in the
    /// source or not, and no longer operator starts there.
    fn take(&mut self, operator: &[u8]) -> bool {
        let next = |i: usize| {
            self.tokens
                .get(self.at + i)
                .filter(|t| t.kind == Kind::Other)
        };
        if !operator
            .iter()
            .enumerate()
            .all(|(i, b)| next(i).is_some_and(|t| *t.text == [*b]))
        {
            return false;
        }
        let longer: &[u8] = match operator {
            b"<" => b"<=",
            b">" => b">=",
            b"!" => b"=",
            b"&" => b"&",
            b"|" => b"|",
            _ => b"",
        };
        if next(operator.len()).is_some_and(|t| longer.contains(&t.text[0])) {
            return false;
        }
        self.at += operator.len();
        true
    }
    fn choice(&mut self, depth: usize) -> Option<i64> {
        if depth > DEPTH {
            return None;
        }
        let value = self.binary(0, depth)?;
        if !self.take(b"?") {
            return Some(value);
        }
        let yes = self.choice(depth + 1)?;
        if !self.take(b":") {
            return None;
        }
        let no = self.choice(depth + 1)?;
        Some(if value != 0 { yes } else { no })
    }
    fn binary(&mut self, level: usize, depth: usize) -> Option<i64> {
        const LEVELS: [&[&[u8]]; 10] = [
            &[b"||"],
            &[b"&&"],
            &[b"|"],
            &[b"^"],
            &[b"&"],
            &[b"==", b"!="],
            &[b"<=", b">=", b"<", b">"],
            &[b"<<", b">>"],
            &[b"+", b"-"],
            &[b"*", b"/", b"%"],
        ];
        let Some(operators) = LEVELS.get(level) else {
            return self.unary(depth);
        };
        let mut left = self.binary(level + 1, depth)?;
        while let Some(operator) = operators.iter().find(|o| self.take(o)) {
            let right = self.binary(level + 1, depth)?;
            left = match *operator {
                b"||" => i64::from(left != 0 || right != 0),
                b"&&" => i64::from(left != 0 && right != 0),
                b"|" => left | right,
                b"^" => left ^ right,
                b"&" => left & right,
                b"==" => i64::from(left == right),
                b"!=" => i64::from(left != right),
                b"<=" => i64::from(left <= right),
                b">=" => i64::from(left >= right),
                b"<" => i64::from(left < right),
                b">" => i64::from(left > right),
                b"<<" => left.wrapping_shl(right as u32),
                b">>" => left.wrapping_shr(right as u32),
                b"+" => left.wrapping_add(right),
                b"-" => left.wrapping_sub(right),
                b"*" => left.wrapping_mul(right),
                b"/" => left.checked_div(right)?,
                _ => left.checked_rem(right)?,
            };
        }
        Some(left)
    }
    fn unary(&mut self, depth: usize) -> Option<i64> {
        if depth > DEPTH {
            return None;
        }
        if self.take(b"!") {
            return Some(i64::from(self.unary(depth + 1)? == 0));
        }
        if self.take(b"-") {
            return Some(self.unary(depth + 1)?.wrapping_neg());
        }
        if self.take(b"+") {
            return self.unary(depth + 1);
        }
        if self.take(b"~") {
            return Some(!self.unary(depth + 1)?);
        }
        if self.take(b"(") {
            let value = self.choice(depth + 1)?;
            return self.take(b")").then_some(value);
        }
        let token = self.tokens.get(self.at)?;
        self.at += 1;
        match token.kind {
            // A name no macro has is 0.
            Kind::Name => Some(0),
            Kind::Number => number(&token.text),
            _ => None,
        }
    }
}
fn number(text: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(text).ok()?;
    let digits = text.trim_end_matches(['u', 'U', 'l', 'L']);
    let value = if let Some(hex) = digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else if digits.len() > 1 && digits.starts_with('0') {
        u64::from_str_radix(digits, 8)
    } else {
        digits.parse()
    };
    value.ok().map(|v| v as i64)
}

/// `source` preprocessed, with as many lines as before; `None` where `cpp`
/// would report an error (an `#error`, a conditional left open, a condition
/// that is no expression) or when the macros grow beyond [`BUDGET`].
pub fn preprocess(source: &[u8]) -> Option<Vec<u8>> {
    /// A conditional: whether the text around it counts, whether this branch
    /// does, whether one did already, and whether `#else` was seen.
    struct Group {
        outer: bool,
        active: bool,
        taken: bool,
        last: bool,
    }
    let source = without_comments(source);
    let mut state = Preprocessor {
        macros: HashMap::new(),
        budget: Cell::new(BUDGET),
    };
    let mut groups: Vec<Group> = vec![];
    let mut out = Vec::with_capacity(source.len());
    let mut lines = source.split(|b| *b == b'\n');
    let mut first = true;
    while let Some(line) = lines.next() {
        if !std::mem::take(&mut first) {
            out.push(b'\n');
        }
        let active = groups.last().is_none_or(|g| g.active);
        let Some(text) = directive(line) else {
            if active {
                state.line(line, &mut out)?;
            }
            continue;
        };
        // A directive goes on after a backslash at the end of its line.
        let mut text = text.to_vec();
        loop {
            let end = text.iter().rposition(|b| !blank(*b)).map_or(0, |i| i + 1);
            if end == 0 || text[end - 1] != b'\\' {
                break;
            }
            text.truncate(end - 1);
            let Some(next) = lines.next() else {
                break;
            };
            out.push(b'\n');
            text.extend_from_slice(next);
        }
        // `//` starts a comment in a directive.
        let all = tokens(&text);
        let mut at = 0;
        for pair in all.windows(2) {
            if pair[0].is(b"/") && pair[1].is(b"/") {
                text.truncate(at);
                break;
            }
            at += pair[0].text.len();
        }
        let start = text.iter().position(|b| !blank(*b)).unwrap_or(text.len());
        let end = start + text[start..].iter().take_while(|b| in_name(**b)).count();
        let (word, rest) = (&text[start..end], &text[end..]);
        let name = |state: &Preprocessor| {
            let name = tokens(rest).into_iter().find(|t| t.kind != Kind::Space);
            let name = name.filter(|t| t.kind == Kind::Name)?;
            Some((state.macros.contains_key(&name.text), name.text))
        };
        match word {
            b"if" | b"ifdef" | b"ifndef" => {
                let chosen = active
                    && match word {
                        b"if" => state.condition(rest)?,
                        b"ifdef" => name(&state)?.0,
                        _ => !name(&state)?.0,
                    };
                groups.push(Group {
                    outer: active,
                    active: chosen,
                    taken: chosen,
                    last: false,
                });
            }
            b"elif" | b"else" => {
                let group = groups.last_mut().filter(|g| !g.last)?;
                group.active =
                    group.outer && !group.taken && (word == b"else" || state.condition(rest)?);
                group.taken |= group.active;
                group.last = word == b"else";
            }
            b"endif" => {
                groups.pop()?;
            }
            b"define" if active => state.define(rest)?,
            b"undef" if active => {
                let (_, name) = name(&state)?;
                state.macros.remove(&name);
            }
            b"error" if active => return None,
            _ => {}
        }
    }
    groups.is_empty().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str) -> Option<String> {
        let out = preprocess(source.as_bytes()).map(|out| String::from_utf8(out).unwrap());
        if let Some(out) = &out {
            assert_eq!(
                out.matches('\n').count(),
                source.matches('\n').count(),
                "{out}"
            );
        }
        out
    }
    /// The lines that are left, without their blanks at the ends.
    fn left(source: &str) -> Vec<String> {
        let out = run(source).unwrap_or_else(|| panic!("{source}"));
        let lines = out.lines().map(|l| l.trim().to_string());
        lines.filter(|l| !l.is_empty()).collect()
    }

    #[test]
    fn conditionals_choose_one_branch() {
        for (source, kept) in [
            ("#ifdef A\na\n#else\nb\n#endif\n", "b"),
            ("#define A\n#ifdef A\na\n#else\nb\n#endif\n", "a"),
            ("#define A\n#undef A\n#ifndef A\na\n#else\nb\n#endif\n", "a"),
            (
                "#if 0\na\n#elif 2 > 1\nb\n#elif 1\nc\n#else\nd\n#endif",
                "b",
            ),
            ("#if 0\n#if 1\na\n#else\nb\n#endif\n#else\nc\n#endif", "c"),
            (
                "#define V 0x10\n#if V >= 16 && !defined(W) || nonsense\na\n#endif",
                "a",
            ),
            ("#if defined A || (1 ? 0 : 1) || 7 % 4 == 3\na\n#endif", "a"),
            (
                "#define F(x, y) ((x) << (y))\n#if F(1, 3) == 8 && -1 < 0 && ~0 == -1\na\n#endif",
                "a",
            ),
            ("# if 1 /* one */\na\n#endif // one\n", "a"),
            ("#if 1 && \\\n  0\na\n#else\nb\n#endif\n", "b"),
            (
                "#if 010 == 8 && 5 / 2 == 2 && (1 | 2 ^ 2 & 3) == 1\na\n#endif",
                "a",
            ),
        ] {
            assert_eq!(left(source), [kept], "{source}");
        }
        for source in [
            "#if 1\na\n",
            "#endif\n",
            "#else\n",
            "#if 1\n#else\n#else\n#endif\n",
            "#if\n#endif\n",
            "#if 1 +\n#endif\n",
            "#if 1 / 0\n#endif\n",
            "#if NAME(1)\n#endif\n",
            "#define 3\n",
            "#error x\n",
        ] {
            assert_eq!(run(source), None, "{source}");
        }
    }

    #[test]
    fn macros_are_expanded_outside_quotes_and_comments() {
        for (source, line) in [
            (
                "#define N 3\nx = N + NN + 1_N ! N\n",
                "x = 3 + NN + 1_N ! N",
            ),
            (
                "#define N 3\nprint *, 'N', \"N\", N\n",
                "print *, 'N', \"N\", 3",
            ),
            (
                "#define N 3\nprint *, 'it''s N' // N\n",
                "print *, 'it''s N' // 3",
            ),
            (
                "#define F(a, b) call a(b, a)\nF(x, (y, z)); F\n",
                "call x((y, z), x); F",
            ),
            ("#define F() g\nF() F(1)\n", "g F(1)"),
            (
                "#define NAME(a) a##_r8\ncall NAME(sum)(x)\n",
                "call sum_r8(x)",
            ),
            ("#define NAME(a, b) a ## b\nNAME(x,) NAME(,y)\n", "x y"),
            ("#define S(a) #a\nprint *, S(x + 1)\n", "print *, \"x + 1\""),
            ("#define A B\n#define B A\nA B\n", "A B"),
            ("#define G(x) [x]\n#define F G\nF(1)\n", "[1]"),
            ("#define F(x) x F\nF(1)(2)\n", "1 F(2)"),
            (
                "#define LOG(...) call log(__VA_ARGS__)\nLOG(a, b)\n",
                "call log(a, b)",
            ),
            ("#define N 3 // three\nx = N\n", "x = 3"),
            ("x = 1 /* one\n more */ + 2\n", "+ 2"),
        ] {
            assert!(
                left(source).contains(&line.to_string()),
                "{source}: {:?}",
                left(source)
            );
        }
        // A call that does not end on its line stays as it is.
        assert_eq!(left("#define F(a) a\nF(1, &\n  2)\n"), ["F(1, &", "2)"]);
    }

    #[test]
    fn no_other_directive_does_anything() {
        let source = "#include_next \"f\"\n#import \"f\"\n#inc\\\nlude \"f\"\n#/**/include \"f\"\n#embed \"f\"\n#pragma x\n#if 0\n#error x\n#endif\nend\n";
        assert_eq!(left(source), ["end"]);
        assert_eq!(left("%:include \"f\"\n"), ["%:include \"f\""]);
        for condition in [
            "__has_include(\"/\")",
            "__has_embed(\"/\")",
            "__has_include(<x>)",
        ] {
            assert_eq!(run(&format!("#if {condition}\na\n#endif\n")), None);
        }
        assert_eq!(left("#ifdef __has_include\na\n#endif\nb\n"), ["b"]);
    }

    #[test]
    fn hostile_macros_end() {
        let mut doubling = String::from("#define A0 x x\n");
        for i in 1..60 {
            doubling.push_str(&format!("#define A{i} A{0} A{0}\n", i - 1));
        }
        assert_eq!(run(&format!("{doubling}A59\n")), None);
        let nested = format!(
            "#define F(x) x\n{}1{}\n",
            "F(".repeat(5000),
            ")".repeat(5000)
        );
        assert_eq!(run(&nested), None);
        let open = format!("#if {}1{}\n#endif\n", "(".repeat(5000), ")".repeat(5000));
        assert_eq!(run(&open), None);
        let calls = format!("#define F(x) x\n{}\n", "F( ".repeat(20_000));
        let _ = run(&calls);
        let comments = "/* ".repeat(200_000);
        assert_eq!(run(&comments).as_deref(), Some(comments.as_str()));
    }
}
