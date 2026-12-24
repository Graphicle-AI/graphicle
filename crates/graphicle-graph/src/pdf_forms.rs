//! What the text of a PDF's pages takes to read, asked before it is read.
//!
//! The text reader (`pdf_extract`) calls itself for every form a page draws
//! and for every form those draw (the operator `Do`), and once per folder of
//! the page tree it looks through for a page's resources, without a limit:
//! a form that draws itself, or a page tree that is a circle, ends the
//! process. It also unpacks every content, font, character map and colour
//! space to its end, reads a font again for each name and page that uses it,
//! and copies its state, colour space included, for each `q`.
//! [`nests_within_limits`] walks the same way with limits.
use crate::detect_pdf::{MAX_CODES, codes_of};
use crate::pdf_unpack::{brackets_within, longest_string, unpacked, values_in};
use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream, content::Content};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The most forms that draw each other, one in the other.
const MAX_FORMS: usize = 50;
/// The most forms that are drawn in all, each time one is drawn counted.
const MAX_DRAWN: usize = 100_000;
/// The most folders of the page tree above a page.
const MAX_FOLDERS: usize = 100;
/// The most pages. The reader goes through all of them for each.
const MAX_PAGES: usize = 100_000;
/// The most bytes one page's content, one form or one font unpacks to.
const MAX_PART: usize = 256 << 20;
/// The most bytes the character map or the encoding of a font unpacks to: a
/// map of every two-byte code, each on a line of its own, takes one million.
pub(crate) const MAX_MAP: usize = 32 << 20;
/// How deep the arrays and strings of a map or a font program may nest.
const MAX_BRACKETS: usize = 100;
/// The most bytes that the contents, fonts and states of one page take
/// together while it is read.
const MAX_HELD: usize = 1 << 30;
/// What a value or an operator of a content takes once it is read, in bytes.
const VALUE: usize = 160;
/// The most values and operators that are read in all, those of a form each
/// time it is drawn.
const MAX_READ: usize = 1 << 30;
/// The most bytes that are unpacked in all, a font for each page it is on.
const MAX_AGAIN: usize = 64 << 30;
/// The most bytes the text of all pages can have.
const MAX_TEXT: usize = 1 << 30;

/// Whether the text reader can read `document` without running out of its
/// stack or its memory, and draws no more than [`MAX_DRAWN`] forms.
pub fn nests_within_limits(document: &Document) -> bool {
    pages_within_limits(document).is_some()
}

fn pages_within_limits(document: &Document) -> Option<()> {
    let empty = Dictionary::new();
    let mut walk = Walk {
        document,
        drawn: HashMap::new(),
        fonts: HashMap::new(),
        sizes: HashMap::new(),
    };
    let mut total = Cost::default();
    let pages = document.get_pages();
    if pages.len() > MAX_PAGES {
        return None;
    }
    for page in pages.into_values() {
        let Ok(mut folder) = document.get_dictionary(page) else {
            continue;
        };
        // Both are looked for in the folders above when the page has none.
        let mut resources = None;
        let mut media_box = false;
        let mut folders = 0;
        loop {
            resources = resources.or_else(|| walk.dictionary(folder, b"Resources"));
            media_box |= folder.has(b"MediaBox");
            if resources.is_some() && media_box {
                break;
            }
            let above = folder
                .get(b"Parent")
                .and_then(Object::as_reference)
                .and_then(|id| document.get_dictionary(id));
            let Ok(above) = above else {
                break;
            };
            folder = above;
            folders += 1;
            if folders > MAX_FOLDERS {
                return None;
            }
        }
        let content = walk.content_of(page)?;
        let content = walk.content(&content, resources.unwrap_or(&empty), 0)?;
        let fonts = walk.fonts_of(&content, &mut total.values)?;
        let text = content.cost.shown.checked_mul(fonts.longest)?;
        if content.cost.held.checked_add(fonts.held)? > MAX_HELD {
            return None;
        }
        total.add(&content.cost);
        total.again = total.again.saturating_add(fonts.again);
        total.shown = total.shown.saturating_add(text);
        total.within()?;
    }
    Some(())
}

/// What one content takes to read, the forms it draws included.
#[derive(Clone, Copy, Default)]
struct Cost {
    /// The forms that are drawn.
    forms: usize,
    /// The values and operators.
    values: usize,
    /// The bytes that are unpacked.
    again: usize,
    /// The bytes of the strings it shows.
    shown: usize,
    /// The bytes held at the most at one time.
    held: usize,
}

impl Cost {
    /// This, and then another. What one of them holds is given back.
    fn add(&mut self, other: &Cost) {
        self.forms = self.forms.saturating_add(other.forms);
        self.values = self.values.saturating_add(other.values);
        self.again = self.again.saturating_add(other.again);
        self.shown = self.shown.saturating_add(other.shown);
        self.held = self.held.max(other.held);
    }
    fn within(&self) -> Option<()> {
        (self.forms <= MAX_DRAWN
            && self.values <= MAX_READ
            && self.again <= MAX_AGAIN
            && self.shown <= MAX_TEXT
            && self.held <= MAX_HELD)
            .then_some(())
    }
}

/// A form with the resources it is drawn with. Both stay where they are in
/// the document, so their places stand for them.
type Key = (*const Stream, *const Dictionary);

/// A content that was read.
struct Read<'a> {
    cost: Cost,
    /// The names of the fonts it chooses, and the first font of each name.
    fonts: Vec<(Vec<u8>, &'a Dictionary)>,
    /// The forms it draws.
    draws: Vec<Key>,
}

/// What a font takes: to keep while a page is read, at the most while it is
/// loaded, and to unpack; and the longest text one of its codes stands for.
#[derive(Clone, Copy, Default)]
struct Font {
    held: usize,
    loading: usize,
    again: usize,
    longest: usize,
}

struct Walk<'a> {
    document: &'a Document,
    /// What was read of each form; `None` while it is being read.
    drawn: HashMap<Key, Option<Rc<Read<'a>>>>,
    fonts: HashMap<*const Dictionary, Font>,
    /// The bytes that a colour space or a mask takes, by its place.
    sizes: HashMap<*const Object, usize>,
}

impl<'a> Walk<'a> {
    /// The value of `key`, its reference followed.
    fn value(&self, dictionary: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
        let object = dictionary.get(key).ok()?;
        Some(self.document.dereference(object).ok()?.1)
    }

    fn dictionary(&self, dictionary: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
        self.value(dictionary, key)?.as_dict().ok()
    }

    fn stream(&self, dictionary: &'a Dictionary, key: &[u8]) -> Option<&'a Stream> {
        self.value(dictionary, key)?.as_stream().ok()
    }

    /// The contents of `page`, one after the other, as the reader joins them;
    /// `None` past [`MAX_PART`].
    fn content_of(&self, page: ObjectId) -> Option<Vec<u8>> {
        let mut content = Vec::new();
        for part in self.document.get_page_contents(page) {
            let Ok(part) = self.document.get_object(part).and_then(Object::as_stream) else {
                continue;
            };
            let part = unpacked(part, MAX_PART - content.len()).ok()?;
            content.extend_from_slice(&part);
            if content.len() >= MAX_PART {
                return None;
            }
            content.push(b'\n');
        }
        Some(content)
    }

    /// `content` read with `resources`, `depth` forms deep; `None` past a
    /// limit or in a circle.
    fn content(
        &mut self,
        content: &[u8],
        resources: &'a Dictionary,
        depth: usize,
    ) -> Option<Read<'a>> {
        let mut read = Read {
            cost: Cost {
                values: values_in(content, false),
                again: content.len(),
                ..Cost::default()
            },
            fonts: Vec::new(),
            draws: Vec::new(),
        };
        let own = content.len().checked_mul(2)?;
        let own = own.checked_add(read.cost.values.checked_mul(VALUE)?)?;
        read.cost.held = own;
        read.cost.within()?;
        let Ok(content) = Content::decode(content) else {
            return Some(read);
        };
        let forms = self.dictionary(resources, b"XObject");
        let fonts = self.dictionary(resources, b"Font");
        let states = self.dictionary(resources, b"ExtGState");
        let mut chosen = HashSet::new();
        let mut inner = Cost::default();
        // How many states are kept at once, and the largest parts of one.
        let (mut kept, mut most_kept) = (0usize, 0usize);
        let (mut colour, mut mask, mut numbers) = (0, 0, 0);
        for operation in &content.operations {
            let operands = &operation.operands;
            let name = operands.first().and_then(|name| name.as_name().ok());
            match operation.operator.as_str() {
                "Do" => {
                    let form = name
                        .and_then(|name| self.value(forms?, name))
                        .and_then(|form| form.as_stream().ok());
                    if let Some(form) = form {
                        let (key, form) = self.form(form, resources, depth + 1)?;
                        inner.add(&form.cost);
                        inner.within()?;
                        if read.draws.last() != Some(&key) {
                            read.draws.push(key);
                        }
                    }
                }
                "Tf" => {
                    if let Some(name) = name
                        && !chosen.contains(name)
                        && let Some(font) = fonts.and_then(|fonts| self.dictionary(fonts, name))
                    {
                        chosen.insert(name);
                        read.fonts.push((name.to_vec(), font));
                    }
                }
                "Tj" => read.cost.shown += operands.first().map_or(0, text_length),
                "TJ" => {
                    let parts = operands.first().and_then(|parts| parts.as_array().ok());
                    let parts = parts.into_iter().flatten();
                    read.cost.shown += parts.map(text_length).sum::<usize>();
                }
                "cs" | "CS" => {
                    if let Some(space) = name.and_then(|name| {
                        self.value(self.dictionary(resources, b"ColorSpace")?, name)
                    }) {
                        let size = self.size(space)?;
                        read.cost.again = read.cost.again.saturating_add(size);
                        colour = colour.max(size);
                    }
                }
                "sc" | "scn" | "SC" | "SCN" => numbers = numbers.max(operands.len()),
                "gs" => {
                    if let Some(state) = name.and_then(|name| self.dictionary(states?, name))
                        && let Some(value) = self.value(state, b"SMask")
                    {
                        mask = mask.max(self.size(value)?);
                    }
                }
                "q" => {
                    kept += 1;
                    most_kept = most_kept.max(kept);
                }
                "Q" => kept = kept.saturating_sub(1),
                _ => {}
            }
        }
        // A state holds the two colour spaces, their colours and the mask.
        let state = 512usize.checked_add(mask)?;
        let state = state.checked_add(colour.checked_mul(2)?)?;
        let state = state.checked_add(numbers.checked_mul(16)?)?;
        let states = most_kept.saturating_add(1).checked_mul(state)?;
        inner.held = inner.held.checked_add(own)?.checked_add(states)?;
        read.cost.add(&inner);
        read.cost.within()?;
        Some(read)
    }

    /// What `form` takes, drawn with `resources`.
    fn form(
        &mut self,
        form: &'a Stream,
        resources: &'a Dictionary,
        depth: usize,
    ) -> Option<(Key, Rc<Read<'a>>)> {
        // A form without resources of its own uses those it is drawn with.
        let resources = self
            .dictionary(&form.dict, b"Resources")
            .unwrap_or(resources);
        let key = (std::ptr::from_ref(form), std::ptr::from_ref(resources));
        if let Some(known) = self.drawn.get(&key) {
            return known.clone().map(|known| (key, known));
        }
        if depth > MAX_FORMS {
            return None;
        }
        self.drawn.insert(key, None);
        let content = unpacked(form, MAX_PART).ok()?;
        let mut read = self.content(&content, resources, depth)?;
        read.cost.forms += 1;
        let read = Rc::new(read);
        self.drawn.insert(key, Some(read.clone()));
        Some((key, read))
    }

    /// All fonts a page chooses, in its own content or in a form: the reader
    /// loads one for each name and keeps it until the page ends.
    fn fonts_of(&mut self, content: &Read<'a>, looked: &mut usize) -> Option<Font> {
        let mut fonts: HashMap<Vec<u8>, &Dictionary> = content.fonts.iter().cloned().collect();
        let mut seen = HashSet::new();
        let mut open = content.draws.clone();
        while let Some(key) = open.pop() {
            *looked = looked.saturating_add(1);
            if !seen.insert(key) {
                continue;
            }
            if let Some(Some(form)) = self.drawn.get(&key) {
                open.extend(&form.draws);
                *looked = looked.saturating_add(form.draws.len() + form.fonts.len());
                for (name, font) in &form.fonts {
                    fonts.entry(name.clone()).or_insert(font);
                }
            }
            if *looked > MAX_READ {
                return None;
            }
        }
        let mut all = Font {
            longest: 1,
            ..Font::default()
        };
        for font in fonts.into_values() {
            let font = self.font(font)?;
            all.held = all.held.checked_add(font.held)?;
            all.loading = all.loading.max(font.loading);
            all.again = all.again.saturating_add(font.again);
            all.longest = all.longest.max(font.longest);
        }
        all.held = all.held.checked_add(all.loading)?;
        // Between two characters stand a space and a line's end at the most.
        all.longest += 2;
        (all.held <= MAX_HELD).then_some(all)
    }

    fn font(&mut self, font: &'a Dictionary) -> Option<Font> {
        let place = std::ptr::from_ref(font);
        if let Some(known) = self.fonts.get(&place) {
            return Some(*known);
        }
        let mut cost = Font {
            held: 8 << 10,
            longest: 3,
            ..Font::default()
        };
        // Read as a program of values: a map by its codes, an encoding by its
        // ranges.
        for key in [&b"ToUnicode"[..], b"Encoding"] {
            let Some(program) = self.stream(font, key) else {
                continue;
            };
            let program = unpacked(program, MAX_MAP).ok()?;
            if !brackets_within(&program, MAX_BRACKETS) {
                return None;
            }
            let codes = codes_of(&program);
            if codes > MAX_CODES {
                return None;
            }
            let codes = usize::try_from(codes).ok()?;
            cost.held += codes * 80 + program.len() * 8;
            cost.loading = cost.loading.max(program.len() * 16);
            cost.again += program.len();
            // Two bytes of a map make a character of three at the most.
            cost.longest = cost.longest.max(longest_string(&program) * 3 / 2);
        }
        let descriptor = self.dictionary(font, b"FontDescriptor");
        for key in [&b"FontFile"[..], b"FontFile2", b"FontFile3"] {
            let Some(file) = descriptor.and_then(|d| self.stream(d, key)) else {
                continue;
            };
            let file = unpacked(file, MAX_PART).ok()?;
            let program = key == b"FontFile";
            if program && !brackets_within(&file, MAX_BRACKETS) {
                return None;
            }
            cost.loading = cost.loading.max(file.len() * if program { 8 } else { 2 });
            cost.again += file.len();
        }
        // The widths are kept by code.
        let mut widths = self.value(font, b"Widths").map_or(0, item_count);
        let parts = self.value(font, b"DescendantFonts");
        let part = parts.and_then(|parts| parts.as_array().ok()?.first());
        let part = part.and_then(|part| self.document.dereference(part).ok()?.1.as_dict().ok());
        if let Some(items) = part.and_then(|part| self.value(part, b"W")) {
            widths += item_count(items);
        }
        cost.held += widths * 48;
        self.fonts.insert(place, cost);
        Some(cost)
    }

    /// The bytes a colour space or a mask takes in the reader's state: those
    /// of the streams it names, unpacked, and of its values.
    fn size(&mut self, object: &'a Object) -> Option<usize> {
        let place = std::ptr::from_ref(object);
        if let Some(size) = self.sizes.get(&place) {
            return Some(*size);
        }
        let mut size = 0usize;
        // A colour space names another one, and that one its streams.
        let mut open = vec![(object, 0)];
        while let Some((object, depth)) = open.pop() {
            size = size.checked_add(VALUE)?;
            let (_, object) = match object {
                Object::Reference(_) if depth > 3 => continue,
                object => self
                    .document
                    .dereference(object)
                    .ok()
                    .unwrap_or((None, object)),
            };
            match object {
                Object::Array(items) => open.extend(items.iter().map(|item| (item, depth + 1))),
                Object::Dictionary(fields) => {
                    // A mask is copied with its values, not with what those
                    // refer to.
                    let own = fields.iter().map(|(_, value)| value);
                    let own = own.filter(|value| !matches!(value, Object::Reference(_)));
                    open.extend(own.map(|value| (value, depth + 1)));
                    size = size.checked_add(fields.len() * VALUE)?;
                }
                Object::Stream(stream) => {
                    size = size.checked_add(unpacked(stream, MAX_PART).ok()?.len())?;
                }
                Object::String(text, _) => size = size.checked_add(text.len())?,
                _ => {}
            }
            if size > MAX_HELD {
                return None;
            }
        }
        self.sizes.insert(place, size);
        Some(size)
    }
}

fn text_length(object: &Object) -> usize {
    object.as_str().map_or(0, <[u8]>::len)
}

/// The items of an array and of the arrays in it.
fn item_count(object: &Object) -> usize {
    let items = object.as_array().into_iter().flatten();
    items
        .map(|item| 1 + item.as_array().map_or(0, Vec::len))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdf_extract::dictionary;

    /// A page that draws `F0`; form `Fi` draws the forms `draws(i)`, by the
    /// page's resources or by its own.
    fn document(forms: usize, own: bool, draws: impl Fn(usize) -> Vec<usize>) -> Document {
        let mut document = Document::with_version("1.5");
        let tree = document.new_object_id();
        let resources = document.new_object_id();
        let mut names = Dictionary::new();
        for form in 0..forms {
            let content: String = draws(form)
                .into_iter()
                .map(|other| format!("/F{other} Do\n"))
                .collect();
            let mut dictionary = dictionary! { "Type" => "XObject", "Subtype" => "Form" };
            if own {
                dictionary.set("Resources", resources);
            }
            let id = document.add_object(Stream::new(dictionary, content.into_bytes()));
            names.set(format!("F{form}"), id);
        }
        document
            .objects
            .insert(resources, dictionary! { "XObject" => names }.into());
        let content = document.add_object(Stream::new(Dictionary::new(), b"/F0 Do".to_vec()));
        let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => tree, "Contents" => content });
        document.objects.insert(
            tree,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 9.into(), 9.into()] }
            .into(),
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        document.trailer.set("Root", catalog);
        document
    }

    #[test]
    fn forms_that_draw_each_other_have_a_limit() {
        for own in [false, true] {
            // One form, a short chain, and a form drawn many times.
            assert!(nests_within_limits(&document(1, own, |_| vec![])));
            let chain =
                |last: usize| move |form: usize| if form < last { vec![form + 1] } else { vec![] };
            assert!(nests_within_limits(&document(40, own, chain(39))));
            assert!(nests_within_limits(&document(2, own, |form| {
                vec![1; 500 * (1 - form)]
            })));
            // Itself, a circle, a long chain, and pairs that double.
            assert!(!nests_within_limits(&document(1, own, |_| vec![0])));
            assert!(!nests_within_limits(&document(3, own, |form| vec![
                (form + 1) % 3
            ])));
            assert!(!nests_within_limits(&document(5_000, own, chain(4_999))));
            assert!(!nests_within_limits(&document(40, own, |form| {
                if form < 39 { vec![form + 1; 2] } else { vec![] }
            })));
        }
    }

    #[test]
    fn a_page_tree_that_is_a_circle_is_refused() {
        let mut document = document(1, true, |_| vec![]);
        let page = document.get_pages()[&1];
        let tree = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Parent")
            .and_then(Object::as_reference)
            .unwrap();
        let folder = document.get_dictionary_mut(tree).unwrap();
        folder.remove(b"MediaBox");
        folder.set("Parent", tree);
        assert!(!nests_within_limits(&document));
    }
}
