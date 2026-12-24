//! How deep the pages of a PDF nest, asked before its text is read.
//!
//! The text reader (`pdf_extract`) calls itself for every form a page draws
//! and for every form those draw (the operator `Do`), and once per folder of
//! the page tree it looks through for a page's resources, without a limit:
//! a form that draws itself, or a page tree that is a circle, ends the
//! process. [`nests_within_limits`] walks the same way with one.
use pdf_extract::{Dictionary, Document, Object, Stream, content::Content};
use std::collections::HashMap;

/// The most forms that draw each other, one in the other.
const MAX_FORMS: usize = 50;
/// The most forms that are drawn in all, each time one is drawn counted.
const MAX_DRAWN: usize = 100_000;
/// The most folders of the page tree above a page.
const MAX_FOLDERS: usize = 100;

/// Whether the text reader can read `document` without running out of its
/// stack, and draws no more than [`MAX_DRAWN`] forms.
pub fn nests_within_limits(document: &Document) -> bool {
    let empty = Dictionary::new();
    let mut walk = Walk {
        document,
        drawn: HashMap::new(),
    };
    let mut total = 0usize;
    for page in document.get_pages().into_values() {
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
                return false;
            }
        }
        let Ok(content) = document.get_page_content(page) else {
            continue;
        };
        let Some(drawn) = walk.drawn_by(&content, resources.unwrap_or(&empty), 0) else {
            return false;
        };
        total = total.saturating_add(drawn);
        if total > MAX_DRAWN {
            return false;
        }
    }
    true
}

struct Walk<'a> {
    document: &'a Document,
    /// How many forms a form draws, itself included, with the resources it is
    /// drawn with; `None` while it is being counted. Both stay where they are
    /// in the document, so their places stand for them.
    drawn: HashMap<(*const Stream, *const Dictionary), Option<usize>>,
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

    /// How many forms `content` draws with `resources`, `depth` forms deep;
    /// `None` past a limit or in a circle.
    fn drawn_by(
        &mut self,
        content: &[u8],
        resources: &'a Dictionary,
        depth: usize,
    ) -> Option<usize> {
        let Ok(content) = Content::decode(content) else {
            return Some(0);
        };
        let forms = self.dictionary(resources, b"XObject");
        let mut total = 0usize;
        for operation in &content.operations {
            if operation.operator != "Do" {
                continue;
            }
            let form = operation
                .operands
                .first()
                .and_then(|name| name.as_name().ok())
                .and_then(|name| self.value(forms?, name))
                .and_then(|form| form.as_stream().ok());
            if let Some(form) = form {
                total = total.saturating_add(self.drawn_with(form, resources, depth + 1)?);
                if total > MAX_DRAWN {
                    return None;
                }
            }
        }
        Some(total)
    }

    fn drawn_with(
        &mut self,
        form: &'a Stream,
        resources: &'a Dictionary,
        depth: usize,
    ) -> Option<usize> {
        // A form without resources of its own uses those it is drawn with.
        let resources = self
            .dictionary(&form.dict, b"Resources")
            .unwrap_or(resources);
        let key = (std::ptr::from_ref(form), std::ptr::from_ref(resources));
        if let Some(known) = self.drawn.get(&key) {
            return *known;
        }
        if depth > MAX_FORMS {
            return None;
        }
        self.drawn.insert(key, None);
        let content = if form.filters().is_ok() {
            form.decompressed_content()
                .unwrap_or_else(|_| form.content.clone())
        } else {
            form.content.clone()
        };
        let drawn = 1 + self.drawn_by(&content, resources, depth)?;
        self.drawn.insert(key, Some(drawn));
        Some(drawn)
    }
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
