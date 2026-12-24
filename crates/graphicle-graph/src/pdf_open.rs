//! What opening a PDF takes, worked out before the PDF reader opens it.
//!
//! The reader (`lopdf`) does much on the word of the file while it opens it:
//! it unpacks each cross-reference and object stream to its end, makes an
//! entry for every object number such a stream says it lists, keeps a copy of
//! the object behind every entry (a thousand entries can name one place), and
//! follows a stream's `/Length` from object to object by calling itself. A
//! small file can take all memory, or the whole stack, before anything can be
//! asked about the document. [`within_limits`] goes the same way through the
//! file with limits, one object at a time, and keeps nothing.
//!
//! Where the file is broken so that the reader gives up, this does too, and
//! the reader is left to say so.
use crate::detect_pdf::{after_space, integer};
use crate::pdf_unpack::{object_end, unpacked, values_in};
use pdf_extract::{
    Dictionary, Document, EncryptionState, Object, ObjectId, Reader, Stream,
    encryption::decrypt_object,
    xref::{XrefEntry, decode_xref_stream},
};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The most bytes one cross-reference or object stream unpacks to.
const MAX_STREAM: usize = 128 << 20;
/// The most bytes that are unpacked and kept while a file is opened, besides
/// four times the file itself.
const MAX_KEPT: usize = 512 << 20;
/// The most values in the objects of a file (a number, a name, an array and
/// each of its items). The reader takes some 150 bytes for one.
pub(crate) const MAX_VALUES: usize = 6 << 20;
/// The most entries of all cross-reference sections: the most objects a PDF
/// may have (ISO 32000-1, annex C).
const MAX_ENTRIES: usize = 8_388_607;
/// The most bytes that are unpacked or read over again to find the lengths of
/// streams.
const MAX_AGAIN: usize = 8 << 30;
/// The most objects between a stream and the number its `/Length` leads to.
const MAX_CHAIN: usize = 16;
/// The longest trailer dictionary, in bytes.
const MAX_TRAILER: usize = 1 << 20;

/// Why a file is not opened.
type Refusal = &'static str;
type Checked<T> = std::result::Result<T, Refusal>;
const TOO_LARGE: Refusal = "it unpacks to more than is read of one";
const TOO_MANY: Refusal = "it holds more objects than are read of one";
const TOO_DEEP: Refusal = "its streams take their lengths from one another";
const TWO_KEYS: Refusal = "it holds the settings of its encryption twice";

/// Whether `lopdf` can open the PDF in `bytes` within the limits; the reason
/// when it cannot. A file it does not open at all is within them.
pub(crate) fn within_limits(bytes: &[u8]) -> Checked<()> {
    let start = bytes.windows(5).position(|w| w == b"%PDF-").unwrap_or(0);
    let mut opening = Opening::new(&bytes[start..]);
    let Some(trailer) = opening.sections()? else {
        return Ok(());
    };
    opening.objects(trailer)
}

/// A number of an entry list: which object, and where it lies.
type Entries = BTreeMap<u32, XrefEntry>;

struct Opening<'a> {
    /// The file from `%PDF-` on.
    bytes: &'a [u8],
    /// Reads one object where it is told to. It knows of no other object, so
    /// it follows no `/Length` and unpacks nothing.
    reader: Reader<'a>,
    entries: Entries,
    /// For streams of an encrypted file.
    key: Option<EncryptionState>,
    /// What is left of each limit.
    kept: usize,
    values: usize,
    listed: usize,
    again: usize,
    /// The whole numbers an object stream holds, by its own number, and what
    /// it takes to read it.
    numbers: HashMap<u32, (HashMap<u32, i64>, usize)>,
}

fn take(left: &mut usize, amount: usize, refusal: Refusal) -> Checked<()> {
    *left = left.checked_sub(amount).ok_or(refusal)?;
    Ok(())
}

fn reader(buffer: &[u8]) -> Reader<'_> {
    Reader {
        buffer,
        document: Document::new(),
        encryption_state: None,
        raw_objects: BTreeMap::new(),
        password: None,
        strict: false,
    }
}

/// The number that `text` begins with, if it has no sign and `T` holds it.
fn unsigned<T: std::str::FromStr>(text: &[u8]) -> Option<(T, &[u8])> {
    let digits = text.iter().take_while(|b| b.is_ascii_digit()).count();
    let number = std::str::from_utf8(&text[..digits]).ok()?.parse().ok()?;
    Some((number, &text[digits..]))
}

/// The number of the object whose source `text` begins with (`5 0 obj`), and
/// what comes after.
fn numbered(text: &[u8]) -> Option<(ObjectId, &[u8])> {
    let (number, text) = unsigned(after_space(text))?;
    let (generation, text) = unsigned(after_space(text))?;
    let text = after_space(text).strip_prefix(b"obj")?;
    Some(((number, generation), after_space(text)))
}

fn end_of_line(text: &[u8]) -> Option<&[u8]> {
    [&b"\r\n"[..], b"\n", b"\r"]
        .iter()
        .find_map(|end| text.strip_prefix(*end))
}

impl<'a> Opening<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reader: reader(bytes),
            entries: Entries::new(),
            key: None,
            kept: MAX_KEPT.saturating_add(bytes.len().saturating_mul(4)),
            values: MAX_VALUES,
            listed: MAX_ENTRIES,
            again: MAX_AGAIN,
            numbers: HashMap::new(),
        }
    }

    /// The object at `offset` as the reader reads it there, the content of a
    /// stream as it stands in the file; empty when its length is given by
    /// another object.
    fn object_at(&mut self, id: ObjectId, offset: usize) -> Option<Object> {
        let entry = XrefEntry::Normal {
            offset: u32::try_from(offset).ok()?,
            generation: id.1,
        };
        let known = &mut self.reader.document.reference_table.entries;
        known.clear();
        known.insert(id.0, entry);
        self.reader.get_object(id, &mut HashSet::new()).ok()
    }

    /// The entries of all cross-reference sections, the newest first, and the
    /// newest trailer; `None` where the reader gives up.
    fn sections(&mut self) -> Checked<Option<Dictionary>> {
        let Some(start) = self.first_section() else {
            return Ok(None);
        };
        let Some((entries, mut trailer)) = self.section(start)? else {
            return Ok(None);
        };
        self.entries = entries;
        let place = |value: Option<Object>| value.and_then(|v| v.as_i64().ok());
        let mut seen = HashSet::new();
        let mut before = place(trailer.remove(b"Prev"));
        while let Some(offset) = before {
            if !seen.insert(offset) {
                break;
            }
            let Some((entries, older)) = self.older_section(offset)? else {
                return Ok(None);
            };
            self.add(entries);
            if let Some(offset) = place(trailer.remove(b"XRefStm")) {
                let Some((entries, _)) = self.older_section(offset)? else {
                    return Ok(None);
                };
                self.add(entries);
            }
            before = place(older.get(b"Prev").cloned().ok());
        }
        Ok(Some(trailer))
    }

    /// Entries that no newer section has.
    fn add(&mut self, entries: Entries) {
        for (number, entry) in entries {
            self.entries.entry(number).or_insert(entry);
        }
    }

    fn older_section(&mut self, offset: i64) -> Checked<Option<(Entries, Dictionary)>> {
        match usize::try_from(offset) {
            Ok(offset) => self.section(offset),
            Err(_) => Ok(None),
        }
    }

    /// The place `startxref` names at the end of the file.
    fn first_section(&self) -> Option<usize> {
        let find = |text: &[u8], from: usize, word: &[u8]| {
            let places = text.get(from..)?.windows(word.len());
            Some(from + places.into_iter().rposition(|w| w == word)?)
        };
        let from = self.bytes.len().saturating_sub(512);
        let end = find(self.bytes, from, b"%%EOF").filter(|end| *end > 25)?;
        let at = find(&self.bytes[..end], end - 25, b"startxref")?;
        let (offset, _) = integer(after_space(&self.bytes[at + 9..]))?;
        usize::try_from(offset).ok()
    }

    /// The cross-reference section at `offset`: a table, or a stream of
    /// whatever type.
    fn section(&mut self, offset: usize) -> Checked<Option<(Entries, Dictionary)>> {
        let Some(text) = self.bytes.get(offset..) else {
            return Ok(None);
        };
        if text.starts_with(b"xref") {
            return self.table(text);
        }
        let Some((id, source)) = numbered(text) else {
            return Ok(None);
        };
        take(&mut self.again, object_end(source), TOO_LARGE)?;
        let Some(Object::Stream(mut stream)) = self.object_at(id, offset) else {
            return Ok(None);
        };
        take(&mut self.again, stream.content.len(), TOO_LARGE)?;
        let content = unpacked(&stream, MAX_STREAM).map_err(|_| TOO_LARGE)?;
        take(&mut self.again, content.len(), TOO_LARGE)?;
        // One entry for each number of the ranges it lists, whether the
        // stream holds anything for it or not.
        let numbers = |key: &[u8]| -> Option<Vec<i64>> {
            let items = stream.dict.get(key).ok()?.as_array().ok()?;
            items.iter().map(|item| item.as_i64().ok()).collect()
        };
        let size = stream.dict.get(b"Size").and_then(Object::as_i64);
        let listed = match (numbers(b"Index"), size) {
            (Some(ranges), _) => ranges
                .chunks_exact(2)
                .fold(0i64, |sum, range| sum.saturating_add(range[1].max(0))),
            (None, Ok(size)) => size.max(0),
            (None, Err(_)) => return Ok(None),
        };
        // Where each entry takes a byte, the content ends the list.
        let width: i64 = numbers(b"W")
            .into_iter()
            .flatten()
            .take(3)
            .fold(0, i64::saturating_add);
        let listed = usize::try_from(listed).unwrap_or(usize::MAX);
        let listed = match usize::try_from(width) {
            Ok(width @ 1..) => listed.min(content.len() / width + 1),
            _ => listed,
        };
        take(&mut self.listed, listed, TOO_MANY)?;
        stream.set_plain_content(content);
        let section = decode_xref_stream(stream).ok();
        Ok(section.map(|(xref, trailer)| (xref.entries, trailer)))
    }

    /// `xref`, ranges of numbered places, and the trailer.
    fn table(&mut self, text: &[u8]) -> Checked<Option<(Entries, Dictionary)>> {
        fn range(text: &[u8]) -> Option<(usize, &[u8])> {
            let (first, text) = unsigned::<usize>(text)?;
            let (_, text) = unsigned::<u32>(text.strip_prefix(b" ")?)?;
            Some((first, end_of_line(text.strip_prefix(b" ").unwrap_or(text))?))
        }
        type Place = (u32, u32, bool);
        fn place(text: &[u8]) -> Option<(Place, &[u8])> {
            let (offset, text) = unsigned(text)?;
            let (generation, text) = unsigned(text.strip_prefix(b" ")?)?;
            let text = text.strip_prefix(b" ")?;
            let used = match text.first()? {
                b'n' => true,
                b'f' => false,
                _ => return None,
            };
            let ends: [&[u8]; 3] = [b" \r", b" \n", b"\r\n"];
            let text = ends.iter().find_map(|end| text[1..].strip_prefix(*end))?;
            Some(((offset, generation, used), text))
        }
        let whole = text.len();
        let text = &text[4..];
        let Some(mut text) = end_of_line(text.strip_prefix(b" ").unwrap_or(text)) else {
            return Ok(None);
        };
        let mut entries = Entries::new();
        while let Some((first, rest)) = range(text) {
            text = rest;
            let mut number = first;
            while let Some(((offset, generation, used), rest)) = place(text) {
                text = rest;
                take(&mut self.listed, 1, TOO_MANY)?;
                if used && let Ok(generation) = generation.try_into() {
                    entries.insert(number as u32, XrefEntry::Normal { offset, generation });
                }
                number = number.wrapping_add(1);
            }
        }
        take(&mut self.again, whole - text.len(), TOO_LARGE)?;
        let Some(source) = after_space(text).strip_prefix(b"trailer") else {
            return Ok(None);
        };
        let source = &source[..source.len().min(MAX_TRAILER)];
        take(&mut self.again, object_end(source), TOO_LARGE)?;
        // Read as an object of its own.
        let source = [b"0 0 obj ", source].concat();
        let mut reader = reader(&source);
        let entry = XrefEntry::Normal {
            offset: 0,
            generation: 0,
        };
        reader.document.reference_table.insert(0, entry);
        let trailer = match reader.get_object((0, 0), &mut HashSet::new()) {
            Ok(Object::Dictionary(trailer)) => trailer,
            Ok(Object::Stream(stream)) => stream.dict,
            _ => return Ok(None),
        };
        Ok(Some((entries, trailer)))
    }

    /// Every object the entries name, as the reader keeps it, and what the
    /// object streams among them unpack to.
    fn objects(&mut self, trailer: Dictionary) -> Checked<()> {
        let encrypted = trailer.has(b"Encrypt");
        if encrypted {
            self.raw_objects()?;
            self.key = self.key_of(trailer)?;
            if self.key.is_none() {
                return Ok(());
            }
        }
        let mut holders = HashSet::new();
        let mut places = Vec::new();
        for entry in self.entries.values() {
            match entry {
                XrefEntry::Normal { offset, .. } => places.push(*offset as usize),
                XrefEntry::Compressed { container, .. } => {
                    holders.insert(*container);
                }
                _ => {}
            }
        }
        for offset in places {
            let Some((id, source)) = self.bytes.get(offset..).and_then(numbered) else {
                continue;
            };
            let end = object_end(source);
            take(&mut self.kept, end, TOO_LARGE)?;
            take(&mut self.values, values_in(&source[..end], true), TOO_MANY)?;
            if !after_space(&source[end..]).starts_with(b"stream") {
                continue;
            }
            let Some(stream) = self.stream_at(id, offset, &mut vec![id])? else {
                continue;
            };
            take(&mut self.kept, stream.content.len(), TOO_LARGE)?;
            if stream.dict.has_type(b"ObjStm") || (encrypted && holders.contains(&id.0)) {
                self.object_stream(id, stream)?;
            }
        }
        Ok(())
    }

    /// The key of an encrypted file that opens without a password. The reader
    /// finds the settings by the number they carry, under whatever number the
    /// entries list them.
    fn key_of(&mut self, trailer: Dictionary) -> Checked<Option<EncryptionState>> {
        let mut document = Document::new();
        if let Ok(id) = trailer.get(b"Encrypt").and_then(Object::as_reference) {
            let mut places: Vec<usize> = self
                .entries
                .values()
                .filter_map(|entry| match entry {
                    XrefEntry::Normal { offset, .. } => Some(*offset as usize),
                    _ => None,
                })
                .filter(|offset| {
                    let found = self.bytes.get(*offset..).and_then(numbered);
                    found.is_some_and(|(found, _)| found == id)
                })
                .collect();
            places.dedup();
            let settings = match places[..] {
                [] => return Ok(None),
                [place] => self.object_at(id, place),
                _ => return Err(TWO_KEYS),
            };
            let Some(settings) = settings else {
                return Ok(None);
            };
            document.objects.insert(id, settings);
        }
        document.trailer = trailer;
        if document.authenticate_password("").is_err() {
            return Ok(None);
        }
        Ok(EncryptionState::decode(&document, "").ok())
    }

    /// The source of every object of an encrypted file, up to its `endobj`,
    /// which the reader copies before it looks for the key.
    fn raw_objects(&mut self) -> Checked<()> {
        const END: &[u8] = b"endobj";
        let windows = self.bytes.windows(END.len()).enumerate();
        let ends: Vec<usize> = windows
            .filter(|(_, w)| *w == END)
            .map(|(at, _)| at + END.len())
            .collect();
        for entry in self.entries.values() {
            let XrefEntry::Normal { offset, .. } = entry else {
                continue;
            };
            let offset = *offset as usize;
            if offset > self.bytes.len() {
                continue;
            }
            let after = ends.partition_point(|end| *end < offset + END.len());
            let end = ends.get(after).copied().unwrap_or(self.bytes.len());
            take(&mut self.kept, end - offset, TOO_LARGE)?;
        }
        Ok(())
    }

    /// Where the object `id` lies in the file, when it is not in a stream.
    fn place_of(&self, id: ObjectId) -> Option<usize> {
        match self.entries.get(&id.0)? {
            XrefEntry::Normal { offset, generation } if *generation == id.1 => {
                Some(*offset as usize)
            }
            _ => None,
        }
    }

    /// The stream `id` at `offset` with its content as it stands in the file;
    /// `None` when no stream is read there. `chain` holds the objects that
    /// are being read for the length of one another, the last of them this.
    fn stream_at(
        &mut self,
        id: ObjectId,
        offset: usize,
        chain: &mut Vec<ObjectId>,
    ) -> Checked<Option<Stream>> {
        let Some(Object::Stream(mut stream)) = self.object_at(id, offset) else {
            return Ok(None);
        };
        let length = stream.dict.get(b"Length").and_then(Object::as_reference);
        if let (Ok(length), Some(start)) = (length, stream.start_position)
            && let Some(length) = self.length(length, chain)?
            && let Ok(length) = usize::try_from(length)
            && let Some(content) = self.bytes.get(start..start.saturating_add(length))
        {
            stream.content = content.to_vec();
        }
        Ok(Some(stream))
    }

    /// The whole number that the object `id` is, looked for as the reader
    /// does for each stream that names it as its length.
    fn length(&mut self, id: ObjectId, chain: &mut Vec<ObjectId>) -> Checked<Option<i64>> {
        if chain.contains(&id) {
            return Ok(None);
        }
        if chain.len() > MAX_CHAIN {
            return Err(TOO_DEEP);
        }
        chain.push(id);
        if let Some(XrefEntry::Compressed { container, .. }) = self.entries.get(&id.0) {
            let holder = (*container, 0);
            if !self.numbers.contains_key(&holder.0) {
                let Some(offset) = self.place_of(holder) else {
                    return Ok(None);
                };
                chain.push(holder);
                let Some(stream) = self.stream_at(holder, offset, chain)? else {
                    return Ok(None);
                };
                self.object_stream(holder, stream)?;
            }
            let Some((numbers, cost)) = self.numbers.get(&holder.0) else {
                return Ok(None);
            };
            take(&mut self.again, *cost, TOO_LARGE)?;
            return Ok(numbers.get(&id.0).copied());
        }
        let Some(offset) = self.place_of(id) else {
            return Ok(None);
        };
        let Some((found, source)) = self.bytes.get(offset..).and_then(numbered) else {
            return Ok(None);
        };
        let end = object_end(source);
        take(&mut self.again, end, TOO_LARGE)?;
        if after_space(&source[end..]).starts_with(b"stream") {
            // No number, but the reader reads all of it to see that.
            if let Some(stream) = self.stream_at(found, offset, chain)? {
                take(&mut self.again, stream.content.len(), TOO_LARGE)?;
            }
            return Ok(None);
        }
        Ok(integer(source).map(|(number, _)| number))
    }

    /// The object stream `id`, unpacked, and every object its index names.
    fn object_stream(&mut self, id: ObjectId, stream: Stream) -> Checked<()> {
        let mut object = Object::Stream(stream);
        if let Some(key) = &self.key {
            let _ = decrypt_object(key, id, &mut object);
        }
        let Object::Stream(stream) = object else {
            return Ok(());
        };
        let content = unpacked(&stream, MAX_STREAM).map_err(|_| TOO_LARGE)?;
        // The stream stays unpacked in the document.
        take(&mut self.kept, content.len(), TOO_LARGE)?;
        let mut numbers = HashMap::new();
        let mut cost = content.len();
        let first = stream.dict.get(b"First").and_then(Object::as_i64).ok();
        let first = first.and_then(|first| usize::try_from(first).ok());
        let index = first.and_then(|first| content.get(..first));
        let index = index.and_then(|index| std::str::from_utf8(index).ok());
        let mut words = index.unwrap_or("").split_whitespace();
        while let (Some(number), Some(offset)) = (words.next(), words.next()) {
            let (Ok(number), Ok(offset)) = (number.parse::<u32>(), offset.parse::<u32>()) else {
                continue;
            };
            let at = first.unwrap_or(0).saturating_add(offset as usize);
            let Some(source) = content.get(at..) else {
                continue;
            };
            let blank = source.iter().take_while(|b| b.is_ascii_whitespace());
            let source = &source[blank.count()..];
            let end = object_end(source);
            take(&mut self.kept, end, TOO_LARGE)?;
            let values = values_in(&source[..end], true);
            take(&mut self.values, values, TOO_MANY)?;
            cost = cost.saturating_add(end);
            if let Some((value, _)) = integer(source) {
                numbers.insert(number, value);
            }
        }
        self.numbers.insert(id.0, (numbers, cost));
        Ok(())
    }
}
