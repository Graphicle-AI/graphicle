//! What a stream of a PDF unpacks to, worked out with a limit.
//!
//! The PDF reader (`lopdf`) unpacks a stream to its end, and a stream may
//! name several filters in a row, each of which can make a thousand bytes of
//! one. [`unpacked`] gives the same content, or says that a step of it is
//! larger than the caller allows. Beside it stands what the readers of the
//! content make of it: how many values, how large an object, how deep the
//! brackets.
use pdf_extract::{Dictionary, Object, Stream};
use std::io::Read;

/// A step of the unpacking makes more bytes than the caller allows.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TooLarge;

/// The content of `stream` as the text reader takes it: unpacked, or as it
/// stands when it has no filter or one that `lopdf` does not know. No step on
/// the way is larger than `limit` bytes.
pub(crate) fn unpacked(stream: &Stream, limit: usize) -> Result<Vec<u8>, TooLarge> {
    let as_it_stands = || {
        if stream.content.len() > limit {
            return Err(TooLarge);
        }
        Ok(stream.content.clone())
    };
    let Ok(filters) = stream.filters() else {
        return as_it_stands();
    };
    let parameters = stream.dict.get(b"DecodeParms").ok();
    let parameters = parameters.and_then(|p| p.as_dict().ok());
    let mut content: Option<Vec<u8>> = None;
    for filter in filters {
        let input = content.as_deref().unwrap_or(&stream.content);
        let next = match filter {
            b"FlateDecode" => {
                let plain = inflate(input, limit)?;
                if parameters.is_none_or(|p| !p.has(b"Predictor")) {
                    Some(plain)
                } else {
                    one_step(filter, input, parameters)
                }
            }
            b"LZWDecode" => {
                let early = parameters
                    .and_then(|p| p.get(b"EarlyChange").ok())
                    .and_then(|p| p.as_i64().ok())
                    .is_none_or(|early| early != 0);
                if lzw_length(input, early, limit) > limit {
                    return Err(TooLarge);
                }
                one_step(filter, input, parameters)
            }
            // Four bytes for one at the most.
            b"ASCII85Decode" if input.len() > limit / 4 => return Err(TooLarge),
            b"ASCII85Decode" => one_step(filter, input, parameters),
            _ => None,
        };
        let Some(next) = next else {
            return as_it_stands();
        };
        content = Some(next);
    }
    Ok(content.unwrap_or_default())
}

/// `input` through one filter, as `lopdf` does it.
fn one_step(filter: &[u8], input: &[u8], parameters: Option<&Dictionary>) -> Option<Vec<u8>> {
    let mut dictionary = Dictionary::new();
    dictionary.set("Filter", Object::Name(filter.to_vec()));
    if let Some(parameters) = parameters {
        dictionary.set("DecodeParms", parameters.clone());
    }
    let stream = Stream::new(dictionary, input.to_vec());
    stream.decompressed_content().ok()
}

/// `input` inflated, up to the first mistake in it; without its two leading
/// bytes and its checksum when it is no zlib stream, as `lopdf` reads it.
fn inflate(input: &[u8], limit: usize) -> Result<Vec<u8>, TooLarge> {
    fn read(mut from: impl Read, limit: usize) -> Result<Vec<u8>, TooLarge> {
        let mut out = Vec::new();
        let mut part = [0; 16 << 10];
        while let Ok(length @ 1..) = from.read(&mut part) {
            if length > limit - out.len() {
                return Err(TooLarge);
            }
            out.extend_from_slice(&part[..length]);
        }
        Ok(out)
    }
    let out = read(flate2::read::ZlibDecoder::new(input), limit)?;
    if out.is_empty() && input.len() > 2 {
        return read(flate2::read::DeflateDecoder::new(&input[2..]), limit);
    }
    Ok(out)
}

/// How many bytes the LZW text `input` unpacks to, counted no further than
/// just past `limit`: each code stands for a phrase, and a phrase is one byte
/// longer than the one it was made of.
fn lzw_length(input: &[u8], early: bool, limit: usize) -> usize {
    const CLEAR: usize = 256;
    const END: usize = 257;
    const CODES: usize = 4096;
    let mut lengths = vec![1usize; CODES];
    let (mut next, mut width, mut last) = (END + 1, 9, None);
    let (mut bits, mut held) = (0usize, 0);
    let mut total = 0;
    for byte in input {
        bits = ((bits << 8) | usize::from(*byte)) & 0xff_ffff;
        held += 8;
        // The shortest code is longer than a byte, so a byte ends one at most.
        if held < width {
            continue;
        }
        held -= width;
        let code = (bits >> held) & ((1 << width) - 1);
        match code {
            CLEAR => {
                (next, width, last) = (END + 1, 9, None);
                continue;
            }
            END => break,
            _ => {}
        }
        total += match last {
            _ if code < next => lengths[code],
            Some(last) if code == next => lengths[last] + 1,
            _ => break,
        };
        if total > limit {
            break;
        }
        if let Some(last) = last
            && next < CODES
        {
            lengths[next] = lengths[last] + 1;
            next += 1;
            if next + usize::from(early) >= (1 << width) && width < 12 {
                width += 1;
            }
        }
        last = Some(code);
    }
    total
}

/// At least how many values and operators the reader makes of `text`, the
/// source of objects or of a page: one for each place where one can begin,
/// words in strings included. In `objects`, `5 0 R` is one value.
pub(crate) fn values_in(text: &[u8], objects: bool) -> usize {
    #[derive(PartialEq)]
    enum Run {
        None,
        Number,
        Fraction,
        Word,
    }
    let mut count = 0;
    // The whole numbers right before this place, for a reference.
    let mut numbers = 0;
    let mut run = Run::None;
    let mut at = 0;
    while let Some(byte) = text.get(at) {
        let mut begins = false;
        match byte {
            b'0'..=b'9' => {
                if !matches!(run, Run::Number | Run::Fraction) {
                    (begins, run) = (true, Run::Number);
                    numbers += 1;
                }
            }
            b'+' | b'-' => (begins, run, numbers) = (true, Run::Number, 0),
            b'.' => {
                begins = run != Run::Number;
                (run, numbers) = (Run::Fraction, 0);
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'*' | b'\'' | b'"' => {
                let rest = &text[at..];
                begins = run != Run::Word;
                let words: [&[u8]; 3] = [b"true", b"false", b"null"];
                if words.iter().any(|word| rest.starts_with(word)) {
                    count += 1;
                }
                if objects && begins && numbers >= 2 && *byte == b'R' && word_length(rest) == 1 {
                    count -= 2;
                }
                (run, numbers) = (Run::Word, 0);
            }
            b'/' => {
                (begins, run, numbers) = (true, Run::None, 0);
                at += word_length(&text[at + 1..]);
            }
            b'(' | b'<' | b'[' => (begins, run, numbers) = (true, Run::None, 0),
            b' ' | b'\t' | b'\n' | b'\r' | 0 | 0x0c => run = Run::None,
            _ => (run, numbers) = (Run::None, 0),
        }
        count += usize::from(begins);
        at += 1;
    }
    count
}

/// Where the object at the start of `text` ends, as the reader reads it; the
/// end of `text` for one that does not end.
pub(crate) fn object_end(text: &[u8]) -> usize {
    let mut depth = 0usize;
    let mut at = 0;
    loop {
        let rest = crate::detect_pdf::after_space(&text[at..]);
        at = text.len() - rest.len();
        at += match rest {
            [] => return at,
            [b'<', b'<', ..] => {
                depth += 1;
                2
            }
            [b'[', ..] => {
                depth += 1;
                1
            }
            [b'>', b'>', ..] | [b']', ..] if depth == 0 => return at,
            [b'>', b'>', ..] => {
                depth -= 1;
                2
            }
            [b']', ..] => {
                depth -= 1;
                1
            }
            [b'<', ..] => rest
                .iter()
                .position(|b| *b == b'>')
                .map_or(rest.len(), |end| end + 1),
            [b'(', ..] => string_length(rest),
            [b'/', name @ ..] => 1 + word_length(name),
            _ => match word_length(rest) {
                0 => return at + 1,
                length => length,
            },
        };
        if depth == 0 {
            return at;
        }
    }
}

/// How many bytes at the start of `text` belong to a name, a number or a
/// keyword.
fn word_length(text: &[u8]) -> usize {
    text.iter()
        .take_while(|b| !b" \t\n\r\0\x0c()<>[]{}/%".contains(b))
        .count()
}

/// [`word_length`] as the font parsers read a name: a zero byte belongs to it.
fn name_length(text: &[u8]) -> usize {
    text.iter()
        .take_while(|b| !b" \t\n\r\x0c()<>[]{}/%".contains(b))
        .count()
}

/// The length of the string in parentheses at the start of `text`.
fn string_length(text: &[u8]) -> usize {
    let (mut depth, mut at) = (0usize, 0);
    while let Some(byte) = text.get(at) {
        at += 1;
        match byte {
            b'\\' => at += 1,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    text.len()
}

/// At least how many bytes the longest string of `map`, the character map of
/// a font, holds from the first mapping on.
pub(crate) fn longest_string(map: &[u8]) -> usize {
    let first = map.windows(7).position(|w| w == b"beginbf");
    let text = &map[first.unwrap_or(map.len())..];
    let (mut longest, mut at) = (0, 0);
    while let Some(byte) = text.get(at) {
        let rest = &text[at..];
        at += match byte {
            b'<' if rest.get(1) == Some(&b'<') => 2,
            b'<' => {
                let end = rest.iter().position(|b| *b == b'>');
                let end = end.unwrap_or(rest.len());
                // Two hexadecimal digits are one byte.
                longest = longest.max(end / 2);
                end + 1
            }
            b'(' => {
                let end = string_length(rest);
                longest = longest.max(end);
                end
            }
            _ => 1,
        };
    }
    longest
}

/// Whether the brackets of `text`, a program of a font, nest no deeper than
/// `limit`: the parsers of fonts call themselves for a value in another. Read
/// as they read it, up to a byte that begins no value, where they stop: a
/// string, a name or a comment holds no brackets.
pub(crate) fn brackets_within(text: &[u8], limit: usize) -> bool {
    let (mut depth, mut string, mut at) = (0usize, 0usize, 0);
    while let Some(byte) = text.get(at) {
        at += 1;
        match byte {
            // In a string, whose parentheses nest too.
            b'\\' if string > 0 => {
                at += usize::from(matches!(text.get(at), Some(b'(' | b')' | b'\\')));
            }
            b'(' => string += 1,
            b')' => string = string.saturating_sub(1),
            _ if string > 0 => {}
            b'/' => at += name_length(&text[at..]),
            b'[' | b'{' | b'<' => depth += 1,
            b']' | b'}' | b'>' => depth = depth.saturating_sub(1),
            b'%' if depth == 0 => {
                let comment = text[at..].iter().take_while(|b| !b"\r\n".contains(b));
                at += comment.count();
            }
            byte if !byte.is_ascii_graphic() && !b" \t\n\r\0\x0c".contains(byte) => return true,
            _ => {}
        }
        if depth + string > limit {
            return false;
        }
    }
    true
}

/// `content` as a zlib stream, as small as it gets.
#[cfg(test)]
pub(crate) fn deflated(content: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(content).unwrap();
    encoder.finish().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(filters: &[&str], content: Vec<u8>) -> Stream {
        let filters: Vec<Object> = filters.iter().map(|f| (*f).into()).collect();
        let mut dictionary = Dictionary::new();
        match filters.as_slice() {
            [] => {}
            [one] => dictionary.set("Filter", one.clone()),
            _ => dictionary.set("Filter", filters),
        }
        Stream::new(dictionary, content)
    }

    /// Numbers that look random, the same on every run.
    fn random(seed: u64) -> impl FnMut() -> usize {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as usize
        }
    }

    #[test]
    fn a_stream_unpacks_as_the_reader_unpacks_it() {
        let text = b"BT /F1 12 Tf (Hello World) Tj ET\n".repeat(50);
        let once = deflated(&text);
        let mut wrong = once.clone();
        let last = wrong.len() - 1;
        wrong[last] ^= 255;
        let mut no_header = once.clone();
        no_header[0] = 0;
        // With a wrong checksum it depends on the size of the steps how much
        // is taken of what stands before it: here all, there a part.
        let wrong = stream(&["FlateDecode"], wrong);
        let part = wrong.decompressed_content().unwrap();
        assert!(!part.is_empty() && text.starts_with(&part));
        assert_eq!(unpacked(&wrong, 1 << 20).unwrap(), text);
        for (filters, content) in [
            (&[][..], text.clone()),
            (&["FlateDecode"], once.clone()),
            (&["FlateDecode"], no_header),
            (&["FlateDecode"], b"not packed".to_vec()),
            (&["FlateDecode"], vec![]),
            (&["FlateDecode", "FlateDecode"], deflated(&once)),
            (&["ASCII85Decode"], b"87cURD]i,\"Ebo80~>".to_vec()),
            (&["FlateDecode", "DCTDecode"], once.clone()),
            (&["DCTDecode"], text.clone()),
            (
                &["LZWDecode"],
                b"\x80\x0b\x60\x50\x22\x0c\x0c\x85\x01".to_vec(),
            ),
        ] {
            let stream = stream(filters, content);
            let wanted = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            assert_eq!(unpacked(&stream, 1 << 20).unwrap(), wanted, "{filters:?}");
            if wanted.len() > 9 {
                assert_eq!(unpacked(&stream, 9), Err(TooLarge), "{filters:?}");
            }
        }
    }

    #[test]
    fn a_step_past_the_limit_is_not_made() {
        let zeros = deflated(&vec![0; 100_000_000]);
        let twice = deflated(&zeros);
        assert!(twice.len() < 2_000, "{}", twice.len());
        for limit in [1, 1 << 10, 50_000_000, 99_999_999] {
            let stream = stream(&["FlateDecode", "FlateDecode"], twice.clone());
            assert_eq!(unpacked(&stream, limit), Err(TooLarge), "{limit}");
        }
        let one = stream(&["FlateDecode"], zeros);
        assert_eq!(unpacked(&one, 100_000_000).unwrap().len(), 100_000_000);
        let letters = stream(&["ASCII85Decode"], vec![b'z'; 3_000]);
        assert_eq!(unpacked(&letters, 11_999), Err(TooLarge));
        assert_eq!(unpacked(&letters, 12_000).unwrap().len(), 12_000);
    }

    /// The length counted is the length `lopdf` unpacks to for codes that
    /// follow the rules, long enough to fill the table, and no less for any
    /// others: what was read right before a mistake is counted.
    #[test]
    fn an_lzw_text_is_counted_as_it_is_unpacked() {
        let mut random = random(7);
        for round in 0..4_000 {
            let early = round % 2 == 0;
            let (content, right) = if round % 4 < 2 {
                let any = (0..random() % 600).map(|_| random() as u8);
                (any.collect(), false)
            } else {
                codes(&mut random, early)
            };
            let mut stream = stream(&["LZWDecode"], content);
            if !early {
                let mut parameters = Dictionary::new();
                parameters.set("EarlyChange", 0);
                stream.dict.set("DecodeParms", parameters);
            }
            let wanted = stream.decompressed_content().unwrap().len();
            let counted = lzw_length(&stream.content, early, usize::MAX);
            assert!(counted >= wanted, "round {round}: {counted} of {wanted}");
            assert!(
                !right || counted == wanted,
                "round {round}: {counted} of {wanted}"
            );
        }
    }

    /// Codes in the width the reader expects them in, with a clear code now
    /// and then, and an end; whether none of them is too large.
    fn codes(random: &mut impl FnMut() -> usize, early: bool) -> (Vec<u8>, bool) {
        let (mut bits, mut held, mut out) = (0usize, 0, vec![]);
        let (mut next, mut width, mut first) = (258usize, 9, true);
        let (mistakes, mut right) = (random().is_multiple_of(2), true);
        let count = random() % 9_000;
        for place in 0..=count {
            let code = match random() % 3_000 {
                _ if place == count => 257,
                0 => 256,
                1 if mistakes && next < 4_000 => {
                    right = false;
                    next + 1
                }
                2..=1_000 if !first && next < 4_096 => next,
                n if n.is_multiple_of(2) && next > 258 => 258 + random() % (next - 258),
                _ => random() % 256,
            };
            bits = (bits << width) | (code & ((1 << width) - 1));
            held += width;
            while held >= 8 {
                held -= 8;
                out.push((bits >> held) as u8);
                bits &= (1 << held) - 1;
            }
            if code == 256 {
                (next, width, first) = (258, 9, true);
            } else if !std::mem::take(&mut first) && next < 4_096 {
                next += 1;
                if next + usize::from(early) >= (1 << width) && width < 12 {
                    width += 1;
                }
            }
        }
        out.push((bits << (8 - held)) as u8);
        (out, right)
    }

    /// No text makes more values than are counted.
    #[test]
    fn values_are_counted_from_above() {
        fn made(object: &Object) -> usize {
            let fields = |d: &Dictionary| d.iter().map(|(_, value)| 1 + made(value)).sum::<usize>();
            1 + match object {
                Object::Array(items) => items.iter().map(made).sum(),
                Object::Dictionary(dictionary) => fields(dictionary),
                Object::Stream(stream) => fields(&stream.dict),
                _ => 0,
            }
        }
        let of = |text: &[u8]| {
            let Ok(content) = pdf_extract::content::Content::decode(text) else {
                return 0;
            };
            let values = |o: &pdf_extract::content::Operation| {
                1 + o.operands.iter().map(made).sum::<usize>()
            };
            content.operations.iter().map(values).sum::<usize>()
        };
        for (text, exact) in [
            ("1 0 0 1 72.5 -.5 cm", true),
            ("q /F1 12 Tf 1 .5 0 rg Q", true),
            ("1w2w3w", true),
            ("BT (Hello) Tj [(a) -120 (b)] TJ ET", false),
            ("1+1-1.5.5.5m", false),
            ("truetruefalsenullBT", false),
            ("[[][]<><<>>()]w", false),
            ("<</A/B/C[1 2]>>BDC", false),
        ] {
            let (counted, made) = (values_in(text.as_bytes(), false), of(text.as_bytes()));
            assert!(made > 0 && counted >= made, "{text}: {counted} of {made}");
            assert!(!exact || counted == made, "{text}: {counted} of {made}");
        }
        let pieces = [
            "1",
            "+2",
            "-.5",
            ".5",
            "3.",
            " ",
            "\n",
            "w",
            "BT",
            "true",
            "false",
            "null",
            "/N",
            "(a b)",
            "(",
            ")",
            "<",
            ">",
            "<<",
            ">>",
            "[",
            "]",
            "%",
            "*",
            "'",
            "R",
            "0 0 R",
            "\\",
            "BI/W 1/H 1/BPC 8/CS/G ID(EI ",
            "{",
            "#",
        ];
        let mut random = random(3);
        for _ in 0..20_000 {
            let text: String = (0..random() % 30)
                .map(|_| pieces[random() % pieces.len()])
                .collect();
            let (counted, made) = (values_in(text.as_bytes(), false), of(text.as_bytes()));
            assert!(counted >= made, "{text}: {counted} of {made}");
        }
        assert_eq!(values_in(b"[5 0 R 6 0 R /Rx 7 0 Rx]", true), 7);
    }

    #[test]
    fn an_object_ends_where_the_reader_ends_it() {
        for object in [
            "<< /A (a\\)(b) >>) /B [ 1 2 <3e3e> ] % >>\n /C << >> >>",
            "[ (]) /x 1.5 5 0 R ]",
            "(a(b)c\\\\)",
            "<3e 3e>",
        ] {
            for rest in ["", " endobj", "stream", ">> ]"] {
                let text = format!("{object}{rest}");
                assert_eq!(object_end(text.as_bytes()), object.len(), "{text}");
            }
        }
        assert_eq!(object_end(b" % c\n /Name/x"), 11);
        assert_eq!(object_end(b"[ 1 2"), 5);
        assert_eq!(object_end(b"] 1"), 0);
    }

    #[test]
    fn the_longest_string_of_a_map_is_found() {
        let mapped = |rest: &str| {
            let map = format!("/Registry (Adobe) def << (abcdefghijk) >> 1 beginbfchar {rest}");
            longest_string(map.as_bytes())
        };
        assert_eq!(mapped("<01> <0041> endbfchar"), 2);
        assert!(mapped("<01> <00410042 0043> (ab)") >= 6);
        assert!(mapped("<01> (abcdefgh) <") >= 8);
        assert_eq!(mapped("<<<<"), 0);
        assert_eq!(longest_string(b"(no map) <00000000>"), 0);
    }

    #[test]
    fn brackets_are_counted_as_the_font_parsers_nest_them() {
        for (text, depth) in [
            ("1 beginbfrange <00> <01> [<0041> <0042>] endbfrange", 2),
            ("(a(b)\\((c))) def", 2),
            ("% ((((((\n/a [1]", 1),
            ("{ [ (a) ] }", 3),
            ("[(]) [(]) [", 3),
            ("<< /A << /B [ ] >> >>", 5),
            ("/\u{e9}[ [ 1 ] ]", 2),
            ("[ 1 ] \u{e9} [[[[[[[", 1),
        ] {
            assert!(brackets_within(text.as_bytes(), depth), "{text}");
            assert!(!brackets_within(text.as_bytes(), depth - 1), "{text}");
        }
    }
}
