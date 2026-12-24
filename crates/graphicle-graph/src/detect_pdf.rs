//! Limits on the numbers of a PDF, checked before the PDF reader uses them.
//!
//! `lopdf` makes buffers as large as a cross-reference stream's field widths
//! (`/W`) and a predictor's row (`/Columns`) say, and the font reader adds one
//! entry for each code of a character map's ranges. A small file can ask for
//! terabytes that way, and a refused allocation ends the process. Such a file
//! is reported as one that cannot be read, and so is one that unpacks to more
//! than is read of a document: while it is opened ([`crate::pdf_open`]), or
//! page by page ([`crate::pdf_forms`]).
use crate::pdf_unpack::unpacked;
use pdf_extract::{Dictionary, Document, Object, OutputError, PlainTextOutput};

/// The largest field width of a cross-reference stream (real ones are at
/// most 8), above which the array cannot be one.
const MAX_WIDTH: i64 = 1 << 20;
/// The longest predictor row, in samples.
const MAX_COLUMNS: i64 = 1 << 20;
/// Colour components and bits of a sample.
const MAX_SAMPLE: i64 = 64;
/// The codes the ranges of one character map may name: more than Unicode has.
pub(crate) const MAX_CODES: u64 = 1 << 21;
/// The codes of all fonts' maps together: 256 fonts that map every two-byte
/// code.
const MAX_TOTAL_CODES: u64 = 1 << 24;

/// The PDF in `bytes`, decrypted where no password is needed, once its sizes,
/// character maps and nesting are within limits.
fn checked(bytes: &[u8]) -> std::result::Result<Document, String> {
    if !numbers_within_limits(bytes) {
        return Err("a size it states is out of range".into());
    }
    crate::pdf_open::within_limits(bytes)?;
    let error = |e: pdf_extract::Error| OutputError::from(e).to_string();
    let mut document = Document::load_mem(bytes).map_err(error)?;
    if document.is_encrypted() {
        document.decrypt("").map_err(error)?;
    }
    if !character_maps_within_limits(&document) {
        return Err("a character map in it names too many codes".into());
    }
    if !crate::pdf_forms::nests_within_limits(&document) {
        return Err("its pages nest too deep or take too much to read".into());
    }
    Ok(document)
}

/// Whether the PDF in `bytes` can be handed to a reader without limits of its
/// own: it can be opened, and nothing in it asks for more than real files do.
pub fn within_limits(bytes: &[u8]) -> bool {
    checked(bytes).is_ok()
}

/// The text of each page, as `pdf_extract::extract_text_by_pages` gives it.
pub(crate) fn text_by_pages(bytes: &[u8]) -> std::result::Result<Vec<String>, String> {
    let document = checked(bytes)?;
    let mut pages = Vec::new();
    loop {
        let mut text = String::new();
        let page = u32::try_from(pages.len() + 1).map_err(|e| e.to_string())?;
        if pdf_extract::output_doc_page(&document, &mut PlainTextOutput::new(&mut text), page)
            .is_err()
        {
            return Ok(pages);
        }
        pages.push(text);
    }
}

fn is_space(byte: u8) -> bool {
    b" \t\n\r\0\x0c".contains(&byte)
}

/// `bytes` after white space and comments.
pub(crate) fn after_space(mut bytes: &[u8]) -> &[u8] {
    loop {
        bytes = &bytes[bytes.iter().take_while(|b| is_space(**b)).count()..];
        if bytes.first() != Some(&b'%') {
            return bytes;
        }
        bytes = &bytes[bytes.iter().take_while(|b| !b"\r\n".contains(b)).count()..];
    }
}

/// The name that follows a `/`, its `#hh` escapes read, and what comes after.
fn name(bytes: &[u8]) -> (Vec<u8>, &[u8]) {
    let mut name = Vec::new();
    let mut at = 0;
    // No name looked for is longer.
    while at < bytes.len() && name.len() < 32 {
        let byte = bytes[at];
        if is_space(byte) || b"()<>[]{}/%".contains(&byte) {
            break;
        }
        let escaped = (byte == b'#')
            .then(|| std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok())
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match escaped {
            Some(escaped) => {
                name.push(escaped);
                at += 3;
            }
            None => {
                name.push(byte);
                at += 1;
            }
        }
    }
    (name, &bytes[at..])
}

/// The integer `bytes` begins with (a larger one than `i64` holds counts as
/// the largest), and what comes after.
pub(crate) fn integer(bytes: &[u8]) -> Option<(i64, &[u8])> {
    let sign = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let digits = bytes[sign..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let text = std::str::from_utf8(&bytes[..sign + digits]).ok()?;
    Some((text.parse().unwrap_or(i64::MAX), &bytes[sign + digits..]))
}

/// Whether the sizes the file states outside its compressed streams are
/// within the limits. The dictionary of a stream always stands outside.
fn numbers_within_limits(bytes: &[u8]) -> bool {
    let mut rest = bytes;
    while let Some(at) = rest.iter().position(|b| *b == b'/') {
        let (name, after) = name(&rest[at + 1..]);
        rest = after;
        let value = after_space(after);
        let within = match name.as_slice() {
            b"W" => {
                let mut value = match value.strip_prefix(b"[") {
                    Some(items) => after_space(items),
                    None => continue,
                };
                let mut within = true;
                while let Some((width, after)) = integer(value) {
                    within &= width <= MAX_WIDTH;
                    value = after_space(after);
                }
                within
            }
            b"Columns" => integer(value).is_none_or(|(n, _)| n <= MAX_COLUMNS),
            b"Colors" | b"BitsPerComponent" => integer(value).is_none_or(|(n, _)| n <= MAX_SAMPLE),
            _ => true,
        };
        if !within {
            return false;
        }
    }
    true
}

/// Whether the fonts' maps to Unicode name no more codes than the limits.
fn character_maps_within_limits(document: &Document) -> bool {
    let mut total = 0u64;
    let mut known = std::collections::HashMap::new();
    let mut open: Vec<&Object> = document.objects.values().collect();
    while let Some(object) = open.pop() {
        let fields: &Dictionary = match object {
            Object::Dictionary(fields) => fields,
            Object::Stream(stream) => &stream.dict,
            Object::Array(items) => {
                open.extend(items);
                continue;
            }
            _ => continue,
        };
        for (key, value) in fields.iter() {
            if key.as_slice() != b"ToUnicode" {
                if matches!(value, Object::Dictionary(_) | Object::Array(_)) {
                    open.push(value);
                }
                continue;
            }
            let Object::Reference(id) = value else {
                continue;
            };
            let codes = *known
                .entry(*id)
                .or_insert_with(|| match document.get_object(*id) {
                    Ok(Object::Stream(stream)) => unpacked(stream, crate::pdf_forms::MAX_MAP)
                        .map_or(u64::MAX, |map| codes_of(&map)),
                    _ => 0,
                });
            total = total.saturating_add(codes);
            if codes > MAX_CODES || total > MAX_TOTAL_CODES {
                return false;
            }
        }
    }
    true
}

/// The codes the `beginbfrange` sections of the character map `map` name;
/// `u64::MAX` for a section spelled in a way no producer writes (a comment or
/// a string in parentheses where a code belongs), whose size is not known.
pub(crate) fn codes_of(map: &[u8]) -> u64 {
    const BEGIN: &[u8] = b"beginbfrange";
    let mut codes = 0u64;
    let mut rest = map;
    while let Some(at) = rest.windows(BEGIN.len()).position(|w| w == BEGIN) {
        rest = &rest[at + BEGIN.len()..];
        // The first and last code of a range, then where it is mapped to.
        let mut range = Vec::with_capacity(2);
        loop {
            rest = &rest[rest.iter().take_while(|b| is_space(**b)).count()..];
            match rest.first() {
                Some(b'<') => {
                    let Some(end) = rest.iter().position(|b| *b == b'>') else {
                        return codes;
                    };
                    if range.len() == 2 {
                        range.clear();
                    } else {
                        range.push(code(&rest[1..end]));
                    }
                    rest = &rest[end + 1..];
                }
                Some(b'[') => {
                    let Some(end) = rest.iter().position(|b| *b == b']') else {
                        return codes;
                    };
                    range.clear();
                    rest = &rest[end + 1..];
                }
                Some(b'(' | b'%' | b'/') => return u64::MAX,
                _ => break,
            }
            if let [first, last] = range[..]
                && last >= first
            {
                codes = codes.saturating_add(u64::from(last - first) + 1);
            }
        }
    }
    codes
}

/// The code of a hexadecimal string, as the font reader builds it.
fn code(digits: &[u8]) -> u32 {
    digits
        .iter()
        .filter_map(|b| char::from(*b).to_digit(16))
        .fold(0u32, |code, digit| (code << 4) | digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stated_sizes_are_limited() {
        for within in [
            "<< /Type /XRef /W [1 4 2] /Size 9 >>",
            "/W [0 [500 600] 120 8000 1000]",
            "/DecodeParms << /Predictor 12 /Columns 5000 /Colors 3 /BitsPerComponent 8 >>",
            "/W 5 0 R /Columns 9 0 R",
            "/Width 99999999999 /Length 99999999999",
        ] {
            assert!(numbers_within_limits(within.as_bytes()), "{within}");
        }
        for beyond in [
            "/W [1 999999999999 2]",
            "/W[99999999999999999999 1 1]",
            "/#57 % widths\n [ 1 +4000000000 % x\n 1]",
            "/Columns 99999999999",
            "/Colum#6es\n99999999999",
            "/Colors 65536",
        ] {
            assert!(!numbers_within_limits(beyond.as_bytes()), "{beyond}");
        }
    }

    #[test]
    fn codes_of_a_character_map_are_counted() {
        assert_eq!(codes_of(b"1 beginbfchar <01> <0041> endbfchar"), 0);
        assert_eq!(
            codes_of(
                b"2 beginbfrange <0000> <FFFF> <0000>\n<01><03>[<0041> <0042> <0043>] endbfrange"
            ),
            65536 + 3
        );
        assert_eq!(
            codes_of(b"1 beginbfrange < 00 00 00 00 > <FFFFFFFF> <0000> endbfrange"),
            1 << 32
        );
        assert_eq!(codes_of(b"1 beginbfrange (a) <FFFFFFFF> <0000>"), u64::MAX);
        assert_eq!(
            codes_of(b"1 beginbfrange <05> <01> <0000> endbfrange 1 beginbfrange <01> <01> <0041> endbfrange"),
            1
        );
    }
}
