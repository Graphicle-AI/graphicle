//! What an XLSX workbook takes to read, asked before the reader opens it.
//!
//! The reader (`calamine`) writes out what a workbook says once for each
//! record that names it: the font's name and the number format in every cell
//! style, the path and the name in every sheet and table. It unpacks a part
//! again for every sheet that names it, and looks for a sheet among all the
//! others. A small file with one long name and many short records takes all
//! memory that way, or hours. [`open`] goes through the parts once, keeps
//! nothing of them, and gives the reader a file that cannot be read over and
//! over.
//!
//! Graphify reads workbooks with openpyxl, where styles share their fonts.
use calamine::{Reader, Xlsx};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

/// The most bytes the reader may take for the cell styles, the sheets and the
/// tables of a workbook, each with a copy of the longest text it can name.
const MAX_COPIED: usize = 512 << 20;
/// What a cell style, a font, a fill, a border or a number format counts for
/// besides its text.
const STYLE: usize = 512;
/// What a sheet or a table counts for besides its text: 65,536 of them at
/// most, since each is looked for among the others.
const SHEET: usize = 8192;
/// The most shared strings; each takes 24 bytes besides its text.
const MAX_STRINGS: usize = 1 << 23;
/// The most cells with a value in one sheet; each takes 40 bytes besides its
/// text.
pub(crate) const MAX_CELLS: usize = 1 << 24;

pub(crate) type Workbook = Xlsx<Reads>;

/// The workbook at `path` (an archive within its size limits), opened; an
/// error when that takes more than the limits allow, or cannot be done.
pub(crate) fn open(path: &Path) -> crate::Result<Workbook> {
    let mut file = BufReader::new(File::open(path)?);
    let mut start = [0; 8];
    file.read_exact(&mut start)?;
    // The reader first looks whether the file is a compound file, as an
    // encrypted workbook is, and would read it as one, with the archive
    // behind it.
    if start == [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1] {
        return Err("the workbook is a compound file".into());
    }
    let mut archive = zip::ZipArchive::new(file).map_err(crate::Error::from)?;
    let mut needs = Needs::default();
    let (mut sizes, mut left) = (HashMap::new(), 1 << 20);
    let mut part = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(crate::Error::from)?;
        part.clear();
        part.reserve_exact(usize::try_from(entry.size()).unwrap_or(0));
        entry.read_to_end(&mut part)?;
        needs.count(entry.name_raw(), &part);
        let size = part.len() as u64 + 1;
        left += 2 * size;
        if let Some(start) = entry.data_start() {
            let known = sizes.entry(start).or_insert(size);
            *known = size.max(*known);
        }
    }
    drop(part);
    needs.within()?;
    let file = Reads {
        file: BufReader::new(File::open(path)?),
        sizes,
        left,
    };
    Xlsx::new(file).map_err(crate::Error::from)
}

/// A workbook's file, which may be read twice over: a part counts with its
/// size unpacked each time it is begun.
pub(crate) struct Reads {
    file: BufReader<File>,
    /// The size of each part by the place where its data starts.
    sizes: HashMap<u64, u64>,
    left: u64,
}

impl Read for Reads {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Seek for Reads {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = self.file.seek(to)?;
        if let Some(size) = self.sizes.get(&at) {
            self.left = self
                .left
                .checked_sub(*size)
                .ok_or_else(|| io::Error::other("the workbook names its parts too often"))?;
        }
        Ok(at)
    }
}

/// What the parts of a workbook hold that the reader keeps.
#[derive(Default)]
struct Needs {
    styles: usize,
    style_text: usize,
    strings: usize,
    /// Sheets, and tables of sheets.
    sheets: usize,
    sheet_text: usize,
    target: usize,
}

impl Needs {
    /// Count `part`, found as `name`. The reader takes a part by the end of
    /// its name, in any letter case; the one that lists the sheets can have
    /// any name.
    fn count(&mut self, name: &[u8], part: &[u8]) {
        let name = name.to_ascii_lowercase();
        let styles = name.ends_with(b"styles.xml");
        let strings = name.ends_with(b"sharedstrings.xml");
        let before = self.sheets;
        for element in opened(part) {
            match element {
                b"xf" | b"font" | b"fill" | b"border" | b"numFmt" if styles => self.styles += 1,
                b"si" if strings => self.strings += 1,
                b"sheet" => self.sheets += 1,
                _ => {}
            }
        }
        if styles {
            self.style_text = self.style_text.max(longest_value(part));
        }
        if self.sheets > before {
            self.sheet_text = self.sheet_text.max(longest_value(part));
        }
        if name.ends_with(b".rels") {
            const TABLE: &[u8] = b"relationships/table";
            self.target = self.target.max(longest_value(part));
            self.sheets += part.windows(TABLE.len()).filter(|w| *w == TABLE).count();
        }
    }

    fn within(&self) -> crate::Result<()> {
        let styles = self.styles.saturating_mul(STYLE + 2 * self.style_text);
        let text = self.sheet_text + self.target;
        let sheets = self.sheets.saturating_mul(SHEET + 4 * text);
        if styles.saturating_add(sheets) > MAX_COPIED {
            return Err("the styles and sheets of the workbook take more than 512 MiB".into());
        }
        if self.strings > MAX_STRINGS {
            return Err("the workbook has more than 8,388,608 shared strings".into());
        }
        Ok(())
    }
}

/// The names of the elements that start in `part`. One in a comment is given
/// too: more may be counted than there is, never less.
fn opened(part: &[u8]) -> impl Iterator<Item = &[u8]> {
    part.split(|byte| *byte == b'<')
        .skip(1)
        .map(|tag| element(tag).0)
}

/// The name, without its prefix, of the element whose tag `tag` is from just
/// after its `<`, and what follows the name.
fn element(tag: &[u8]) -> (&[u8], &[u8]) {
    let end = tag
        .iter()
        .position(|byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'))
        .unwrap_or(tag.len());
    let (name, rest) = tag.split_at(end);
    let local = name.rsplit(|byte| *byte == b':').next().unwrap_or(name);
    (local, rest)
}

/// The length of the longest attribute value in `part`: what lies between a
/// quote after `=` and the next quote of its kind, wherever that stands.
fn longest_value(part: &[u8]) -> usize {
    let mut longest = 0;
    for quote in [b'"', b'\''] {
        let mut opened = None;
        for (at, _) in part.iter().enumerate().filter(|(_, byte)| **byte == quote) {
            if let Some(from) = opened {
                longest = longest.max(at - from - 1);
            }
            let equals = part[..at].trim_ascii_end().last() == Some(&b'=');
            opened = equals.then_some(at);
        }
    }
    longest
}

/// The attributes, as written, of the element that states which cells a
/// worksheet uses (`ref="A1:C9"`). It stands before the cells, so `xml` may be
/// the start of the part only.
pub(crate) fn dimension(xml: &str) -> Option<&str> {
    let mut rest = xml;
    loop {
        rest = &rest[rest.find('<')? + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            rest = &comment[comment.find("-->")?..];
            continue;
        }
        let (name, attributes) = element(rest.as_bytes());
        match name {
            b"sheetData" => return None,
            b"dimension" => {
                let attributes = &rest[rest.len() - attributes.len()..];
                return Some(attributes[..attributes.find('>')?].trim_end_matches('/'));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_and_values_are_found_as_the_reader_finds_them() {
        let part = b"<?xml version='1'?><a:xf n = \"1<2>3\"/><xf\n/><!-- <xf> --></xf><xfs><b c='d\"e'>=\"";
        let names: Vec<_> = opened(part).collect();
        let xf = names.iter().filter(|name| **name == b"xf").count();
        // `2>3` counts as an element, a closing tag as one without a name.
        assert_eq!((xf, names.len()), (3, 9), "{names:?}");
        assert_eq!(longest_value(part), 5);
        assert_eq!(longest_value(b"a='bcd' e=\"\""), 3);
        // A quote that belongs to text hides no value after it.
        assert_eq!(longest_value(b"=\" <a b=\"12345\"/>"), 6);
        assert_eq!(longest_value(b"no 'quoted value' here"), 0);
    }

    #[test]
    fn the_cells_a_sheet_says_it_uses_stand_before_them() {
        let start = "<?xml version=\"1.0\"?><x:worksheet><!-- <dimension ref='Z9'/> -->";
        let cut = format!("{start}<x:dimension\nref=\"A1:C9\"/><x:sheetViews><x:she");
        assert_eq!(dimension(&cut), Some("\nref=\"A1:C9\""));
        let after = format!("{start}<sheetData></sheetData><dimension ref=\"A1\"/>");
        assert_eq!(dimension(&after), None);
        assert_eq!(dimension("<worksheet><dimension ref=\"A1"), None);
        assert_eq!(dimension("<!-- <dimension ref='A1'/>"), None);
    }
}
