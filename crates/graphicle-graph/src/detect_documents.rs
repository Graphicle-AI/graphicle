// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/detect.py
//! Native Office/PDF readers used by the translated discovery pipeline.
use crate::{
    Result, fsutil, google_workspace, paths,
    workbook_limits::{self, MAX_CELLS, Workbook},
};
use calamine::{Cell, Data, DataRef, Reader, XlsxError};
use roxmltree::Node;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DocumentLimits {
    pub raw_bytes: u64,
    pub decompressed_bytes: u64,
    pub compression_ratio: u64,
}
impl Default for DocumentLimits {
    fn default() -> Self {
        Self {
            raw_bytes: 50 * 1024 * 1024,
            decompressed_bytes: 512 * 1024 * 1024,
            compression_ratio: 200,
        }
    }
}
pub fn file_within_size_cap(path: &Path, cap: u64) -> bool {
    crate::fsutil::may_follow(path)
        && fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= cap)
}
fn open_checked_doc(path: &Path) -> Result<File> {
    if !crate::fsutil::may_follow(path) {
        return Err(crate::Error::Io(crate::fsutil::refused()));
    }
    if !fs::metadata(path).map_err(crate::Error::from)?.is_file() {
        return Err("Not a regular file".into());
    }
    let file = File::open(path).map_err(crate::Error::from)?;
    if !file.metadata().map_err(crate::Error::from)?.is_file() {
        return Err("Not a regular file".into());
    }
    Ok(file)
}
pub fn zip_within_caps(path: &Path, limits: DocumentLimits) -> bool {
    if !file_within_size_cap(path, limits.raw_bytes) {
        return false;
    }
    let check = || -> Result<()> {
        let mut archive =
            zip::ZipArchive::new(open_checked_doc(path)?).map_err(crate::Error::from)?;
        let (mut compressed, mut declared) = (0u128, 0u128);
        for i in 0..archive.len() {
            let f = archive.by_index_raw(i).map_err(crate::Error::from)?;
            compressed += f.compressed_size() as u128;
            declared += f.size() as u128;
        }
        if declared > limits.decompressed_bytes as u128
            || declared > compressed.max(1) * limits.compression_ratio as u128
        {
            return Err("Office resource cap".into());
        }
        let mut total = 0u64;
        let mut chunk = vec![0u8; 1024 * 1024];
        for i in 0..archive.len() {
            let mut f = archive.by_index(i).map_err(crate::Error::from)?;
            loop {
                let n = f.read(&mut chunk).map_err(crate::Error::from)?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > limits.decompressed_bytes {
                    return Err("Office decompression cap".into());
                }
            }
        }
        Ok(())
    };
    check().is_ok()
}
fn xml_member(archive: &mut zip::ZipArchive<File>, name: &str) -> Result<String> {
    let mut text = String::new();
    archive
        .by_name(name)
        .map_err(crate::Error::from)?
        .read_to_string(&mut text)
        .map_err(crate::Error::from)?;
    Ok(text)
}
fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == name)
        .map(|a| a.value())
}
/// `text` parsed, refused first when its elements nest past the depth
/// limit ([`crate::extractors::base::xml_within_depth`]).
fn parse_xml(text: &str) -> crate::Result<roxmltree::Document<'_>> {
    roxmltree::Document::parse(crate::extractors::base::xml_within_depth(text)?)
        .map_err(crate::Error::from)
}
/// [`parse_xml`] for a part whose failure is tolerated (styles, a sheet's
/// size): refused past the limit the same way, without counting against
/// the file being extracted.
fn parse_xml_part(text: &str) -> crate::Result<roxmltree::Document<'_>> {
    roxmltree::Document::parse(crate::extractors::base::xml_within_depth_unnoted(text)?)
        .map_err(crate::Error::from)
}
fn named(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}
fn child<'a, 'd>(node: Node<'a, 'd>, name: &str) -> Option<Node<'a, 'd>> {
    node.children().find(|n| named(*n, name))
}
fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
const DOCX_W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const DOCX_MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
/// A WordprocessingML element named `name` (namespace included, as python-docx
/// and lxml match tags).
fn docx_is(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(DOCX_W)
        && node.tag_name().name() == name
}
/// Text under these is not part of the document as it reads: tracked
/// deletions, text moved away, the ruby guide over its base text, text boxes
/// (read as blocks of their own) and the fallback copy Word writes of every
/// text box.
fn docx_skipped(node: Node<'_, '_>) -> bool {
    ["del", "moveFrom", "rt", "txbxContent"]
        .iter()
        .any(|name| docx_is(node, name))
        || (node.is_element()
            && node.tag_name().namespace() == Some(DOCX_MC)
            && node.tag_name().name() == "Fallback")
}
/// `_docx_inside`: an ancestor of `element` below `stop` is skipped content.
fn docx_inside(element: Node<'_, '_>, stop: Node<'_, '_>) -> bool {
    element
        .ancestors()
        .skip(1)
        .take_while(|n| *n != stop)
        .any(docx_skipped)
}
/// Content controls and custom XML wrap paragraphs, rows and cells without
/// changing them; this is what they wrap.
fn docx_unwrapped<'a, 'd>(wrapper: Node<'a, 'd>) -> Node<'a, 'd> {
    wrapper
        .children()
        .find(|n| docx_is(*n, "sdtContent"))
        .unwrap_or(wrapper)
}
fn docx_wrapper(node: Node<'_, '_>) -> bool {
    docx_is(node, "sdt") || docx_is(node, "customXml")
}
/// `_docx_paragraph_text` (0.9.72): every run text element of the paragraph
/// in document order (tracked insertions, content controls, fields and smart
/// tags included), as python-docx renders each, minus skipped content.
fn docx_paragraph_text(p: Node<'_, '_>) -> String {
    let mut out = String::new();
    for e in p.descendants() {
        let text = if docx_is(e, "t") {
            e.text().unwrap_or("")
        } else if docx_is(e, "br") {
            if attr(e, "type").is_none_or(|v| v == "textWrapping") {
                "\n"
            } else {
                ""
            }
        } else if docx_is(e, "cr") {
            "\n"
        } else if docx_is(e, "noBreakHyphen") {
            "-"
        } else if docx_is(e, "ptab") || docx_is(e, "tab") {
            "\t"
        } else {
            continue;
        };
        if !docx_inside(e, p) {
            out.push_str(text);
        }
    }
    out
}
/// `_docx_blocks`: the paragraphs and tables of a container in document order,
/// looking through content controls and custom XML, with each text box's
/// content after its paragraph.
fn docx_blocks<'a, 'd>(container: Node<'a, 'd>, out: &mut Vec<Node<'a, 'd>>) {
    for child in container.children().filter(Node::is_element) {
        if docx_is(child, "p") {
            out.push(child);
            for text_box in child.descendants().filter(|n| docx_is(*n, "txbxContent")) {
                if !docx_inside(text_box, child) {
                    docx_blocks(text_box, out);
                }
            }
        } else if docx_is(child, "tbl") {
            out.push(child);
        } else if docx_wrapper(child) {
            docx_blocks(docx_unwrapped(child), out);
        }
    }
}
/// `_docx_children`: `parent`'s `tag` children, looking through wrappers.
fn docx_children<'a, 'd>(parent: Node<'a, 'd>, tag: &str, out: &mut Vec<Node<'a, 'd>>) {
    for child in parent.children().filter(Node::is_element) {
        if docx_is(child, tag) {
            out.push(child);
        } else if docx_wrapper(child) {
            docx_children(docx_unwrapped(child), tag, out);
        }
    }
}
fn py_whitespace(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}
/// `_docx_cell_markdown`: a cell's text on one line with pipes escaped, so it
/// cannot break its table row; a nested table is flattened into the cell.
fn docx_cell_markdown(tc: Node<'_, '_>) -> String {
    let mut blocks = Vec::new();
    docx_blocks(tc, &mut blocks);
    let mut parts = Vec::new();
    for block in blocks {
        if docx_is(block, "p") {
            parts.push(docx_paragraph_text(block));
        } else {
            let mut rows = Vec::new();
            docx_children(block, "tr", &mut rows);
            for row in rows {
                let mut cells = Vec::new();
                docx_children(row, "tc", &mut cells);
                parts.extend(cells.into_iter().map(docx_cell_markdown));
            }
        }
    }
    parts
        .iter()
        .filter(|part| !trim(part).is_empty())
        .map(|part| {
            part.split(py_whitespace)
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}
pub fn docx_to_markdown(path: &Path, limits: DocumentLimits) -> String {
    if !zip_within_caps(path, limits) {
        return String::new();
    }
    let convert = || -> Result<String> {
        let mut archive =
            zip::ZipArchive::new(open_checked_doc(path)?).map_err(crate::Error::from)?;
        let styles = xml_member(&mut archive, "word/styles.xml").unwrap_or_default();
        let style_doc = parse_xml_part(&styles).ok();
        let mut style_names = HashMap::new();
        let mut default_style = String::new();
        if let Some(doc) = &style_doc {
            for n in doc.descendants().filter(|n| named(*n, "style")) {
                if let (Some(id), Some(name)) = (
                    attr(n, "styleId"),
                    child(n, "name").and_then(|v| attr(v, "val")),
                ) {
                    let display = if let Some(number) = name.strip_prefix("heading ") {
                        format!("Heading {number}")
                    } else {
                        name.to_string()
                    };
                    style_names.insert(id.to_string(), display.clone());
                    if attr(n, "default") == Some("1") && attr(n, "type") == Some("paragraph") {
                        default_style = display;
                    }
                }
            }
        }
        let text = xml_member(&mut archive, "word/document.xml")?;
        let doc = parse_xml(&text)?;
        let body = doc
            .descendants()
            .find(|n| named(*n, "body"))
            .ok_or("DOCX body missing")?;
        let mut lines = Vec::new();
        // The body in document order (0.9.72, #3833), so a table stays under
        // the heading it belongs to.
        let mut blocks = Vec::new();
        docx_blocks(body, &mut blocks);
        let mut rendered = Rendered::new(limits);
        for block in blocks {
            if docx_is(block, "tbl") {
                docx_table_lines(block, &mut rendered, &mut lines)?;
                continue;
            }
            let para = block;
            let value = docx_paragraph_text(para);
            let value = trim(&value);
            let style = child(para, "pPr")
                .and_then(|n| child(n, "pStyle"))
                .and_then(|n| attr(n, "val"))
                .and_then(|id| style_names.get(id))
                .unwrap_or(&default_style);
            let prefix = if value.is_empty() {
                ""
            } else if style.starts_with("Heading 1") {
                "# "
            } else if style.starts_with("Heading 2") {
                "## "
            } else if style.starts_with("Heading 3") {
                "### "
            } else if style.starts_with("List") {
                "- "
            } else {
                ""
            };
            let line = format!("{prefix}{value}");
            rendered.take(line.len() as u64)?;
            lines.push(line);
        }
        Ok(lines.join("\n"))
    };
    convert().unwrap_or_default()
}
/// The most columns of a table row: a spreadsheet's (Word allows 63). A
/// document states spans as numbers, which become cells.
const MAX_COLUMNS: usize = 16384;
/// The text a document's tables have been rendered to so far, refused past
/// the limit of the document's own size unpacked: a span or a shared text
/// repeats a cell without the file growing.
struct Rendered {
    bytes: u64,
    limit: u64,
}
impl Rendered {
    fn new(limits: DocumentLimits) -> Self {
        Self {
            bytes: 0,
            limit: limits.decompressed_bytes,
        }
    }
    /// Count `cells` cells of `text`, before they are written.
    fn add(&mut self, text: &str, cells: usize) -> Result<()> {
        self.take((text.len() as u64 + 3).saturating_mul(cells as u64))
    }
    fn take(&mut self, bytes: u64) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.limit {
            return Err("rendered table text cap".into());
        }
        Ok(())
    }
}
/// `| a | b |` of the cells of one row.
fn table_line<'a>(cells: impl Iterator<Item = &'a str>) -> String {
    let mut line = String::from("|");
    let mut empty = true;
    for cell in cells {
        line.push(' ');
        line.push_str(cell);
        line.push_str(" |");
        empty = false;
    }
    if empty {
        line.push_str("  |");
    }
    line
}
/// python-docx `Table.rows` / `_Row.cells` as Markdown lines: each row's cells
/// with a horizontal span repeated per grid column and a vertical-merge
/// continuation reading the cell above; each cell as `docx_cell_markdown`.
/// The first row is the header.
fn docx_table_lines(
    table: Node<'_, '_>,
    rendered: &mut Rendered,
    lines: &mut Vec<String>,
) -> Result<()> {
    let mut above: Vec<std::rc::Rc<str>> = Vec::new();
    let mut header = true;
    for row in table.children().filter(|n| docx_is(*n, "tr")) {
        let before = child(row, "trPr")
            .and_then(|n| child(n, "gridBefore"))
            .and_then(|n| attr(n, "val"))
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        if before > MAX_COLUMNS {
            return Err("Invalid DOCX grid offset".into());
        }
        rendered.add("", before)?;
        let empty: std::rc::Rc<str> = "".into();
        let mut grid = vec![empty.clone(); before];
        for cell in row.children().filter(|n| docx_is(*n, "tc")) {
            let props = child(cell, "tcPr");
            let span = props
                .and_then(|n| child(n, "gridSpan"))
                .and_then(|n| attr(n, "val"))
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1);
            if span > MAX_COLUMNS || grid.len() + span > 2 * MAX_COLUMNS {
                return Err("Invalid DOCX grid span".into());
            }
            let continuation = props
                .and_then(|n| child(n, "vMerge"))
                .is_some_and(|n| attr(n, "val") != Some("restart"));
            let content = if continuation {
                above.get(grid.len()).cloned().unwrap_or(empty.clone())
            } else {
                docx_cell_markdown(cell).into()
            };
            rendered.add(&content, span)?;
            grid.extend(std::iter::repeat_n(content, span));
        }
        let cells = &grid[before..];
        lines.push(table_line(cells.iter().map(|cell| &**cell)));
        if header {
            lines.push(table_line(cells.iter().map(|_| "---")));
            header = false;
        }
        above = grid;
    }
    Ok(())
}
fn sheet_dimensions(path: &Path) -> HashMap<String, u32> {
    // Retain explicitly stored empty trailing columns; Calamine's used range
    // intentionally drops them while openpyxl iter_rows preserves dimensions.
    let parse = || -> Result<HashMap<String, u32>> {
        let mut archive =
            zip::ZipArchive::new(open_checked_doc(path)?).map_err(crate::Error::from)?;
        let wb = xml_member(&mut archive, "xl/workbook.xml")?;
        let rel = xml_member(&mut archive, "xl/_rels/workbook.xml.rels")?;
        let wb = parse_xml_part(&wb)?;
        let rel = parse_xml_part(&rel)?;
        let targets: HashMap<_, _> = rel
            .descendants()
            .filter(|n| named(*n, "Relationship"))
            .filter_map(|n| Some((attr(n, "Id")?, attr(n, "Target")?)))
            .collect();
        let mut out = HashMap::new();
        let mut widths = HashMap::new();
        for sheet in wb.descendants().filter(|n| named(*n, "sheet")) {
            if let (Some(name), Some(target)) = (
                attr(sheet, "name"),
                attr(sheet, "id").and_then(|id| targets.get(id)),
            ) {
                let part = if target.starts_with('/') {
                    target.trim_start_matches('/').to_string()
                } else {
                    paths::normpath(&format!("xl/{target}"))
                };
                let width = widths
                    .entry(part)
                    .or_insert_with_key(|part| stated_width(&mut archive, part));
                if let Some(width) = width {
                    out.insert(name.into(), *width);
                }
            }
        }
        Ok(out)
    };
    parse().unwrap_or_default()
}
/// The last column that the worksheet `part` says it uses. It says so before
/// the cells, which are not read here.
fn stated_width(archive: &mut zip::ZipArchive<File>, part: &str) -> Option<u32> {
    let mut start = Vec::new();
    let member = archive.by_name(part).ok()?;
    member.take(1 << 20).read_to_end(&mut start).ok()?;
    let start = String::from_utf8_lossy(&start);
    let element = format!("<dimension {}/>", workbook_limits::dimension(&start)?);
    let element = parse_xml_part(&element).ok()?;
    let reference = attr(element.root_element(), "ref")?;
    let last = reference.rsplit(':').next().unwrap_or(reference);
    let column = last
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .fold(0u32, |n, c| {
            n.saturating_mul(26)
                .saturating_add(c.to_ascii_uppercase() as u32 - 'A' as u32 + 1)
        });
    Some(column.min(16384))
}
fn cell_string(value: &Data) -> String {
    match value {
        Data::Empty => String::new(),
        Data::Bool(v) => if *v { "True" } else { "False" }.into(),
        Data::DateTime(d) => {
            if d.is_duration() {
                let total = (d.as_f64() * 86400000.0).round() as i64;
                let days = total.div_euclid(86400000);
                let rem = total.rem_euclid(86400000);
                let t = format!(
                    "{}:{:02}:{:02}",
                    rem / 3600000,
                    (rem / 60000) % 60,
                    (rem / 1000) % 60
                );
                let fraction = if rem % 1000 == 0 {
                    String::new()
                } else {
                    format!(".{:06}", (rem % 1000) * 1000)
                };
                if days == 0 {
                    format!("{t}{fraction}")
                } else {
                    format!(
                        "{days} day{}, {t}{fraction}",
                        if days == 1 { "" } else { "s" }
                    )
                }
            } else if let Some(dt) = d.as_datetime() {
                if (0.0..1.0).contains(&d.as_f64()) {
                    dt.format("%H:%M:%S%.f").to_string()
                } else {
                    dt.format("%Y-%m-%d %H:%M:%S%.f").to_string()
                }
            } else {
                d.to_string()
            }
        }
        Data::Float(n) if n.fract() == 0.0 && n.abs() < 1e21 => format!("{n:.0}"),
        Data::Float(n) => crate::python_compat::string(&json!(n)),
        _ => value.to_string(),
    }
}
/// The non-empty cells of a sheet in row and column order, a cell given twice
/// in the order the sheet gives it; none for a chart or another part that is
/// no worksheet. An error past [`MAX_CELLS`].
fn sheet_cells<'a>(workbook: &'a mut Workbook, name: &str) -> Result<Vec<Cell<DataRef<'a>>>> {
    let mut reader = match workbook.worksheet_cells_reader(name) {
        Ok(reader) => reader,
        Err(XlsxError::NotAWorksheet(_)) => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let mut cells = Vec::new();
    while let Some(cell) = reader.next_cell().map_err(crate::Error::from)? {
        if !matches!(cell.get_value(), DataRef::Empty) {
            if cells.len() == MAX_CELLS {
                return Err("the sheet has more than 16,777,216 cells".into());
            }
            cells.push(cell);
        }
    }
    cells.sort_by_key(Cell::get_position);
    Ok(cells)
}
pub fn xlsx_to_markdown(path: &Path, limits: DocumentLimits) -> String {
    if !zip_within_caps(path, limits) {
        return String::new();
    }
    let convert = || -> Result<String> {
        let mut workbook = workbook_limits::open(path)?;
        let dimensions = sheet_dimensions(path);
        let mut sections = Vec::new();
        let mut rendered = Rendered::new(limits);
        for name in workbook.sheet_names().to_vec() {
            // The cells the sheet holds, not calamine's range of them: that
            // has an entry for each cell between the first and the last, and
            // two cells far apart make one of 100 million.
            let cells = sheet_cells(&mut workbook, &name)?;
            let position = |cell: &Cell<DataRef<'_>>| cell.get_position();
            let Some(last_col) = cells.iter().map(|cell| position(cell).1).max() else {
                continue;
            };
            let width = dimensions
                .get(&name)
                .copied()
                .unwrap_or(0)
                .max(last_col.saturating_add(1)) as usize;
            sections.push(format!("## Sheet: {name}"));
            for (index, row) in cells
                .chunk_by(|a, b| position(a).0 == position(b).0)
                .enumerate()
            {
                let mut line = String::new();
                let mut written = 0;
                let mut row = row.iter().peekable();
                while let Some(cell) = row.next() {
                    // A cell given twice has its last value.
                    if row
                        .peek()
                        .is_some_and(|next| position(next) == position(cell))
                    {
                        continue;
                    }
                    let column = position(cell).1 as usize;
                    rendered.add("", column - written)?;
                    line.extend(std::iter::repeat_n("|  ", column - written));
                    let text = cell_string(&cell.get_value().clone().into());
                    rendered.add(&text, 1)?;
                    line.push_str("| ");
                    line.push_str(&text);
                    line.push(' ');
                    written = column + 1;
                }
                rendered.add("", width - written)?;
                line.extend(std::iter::repeat_n("|  ", width - written));
                line.push('|');
                sections.push(line);
                if index == 0 {
                    sections.push(table_line(std::iter::repeat_n("---", width)));
                }
            }
        }
        Ok(sections.join("\n"))
    };
    convert().unwrap_or_default()
}
fn structure_id(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|p| p.to_lowercase())
        .collect::<Vec<_>>()
        .join("_")
        .trim_matches('_')
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
fn table_header_ranges(path: &Path) -> HashMap<String, (u32, u32, u32)> {
    let read = || -> Result<HashMap<String, (u32, u32, u32)>> {
        let mut zip = zip::ZipArchive::new(open_checked_doc(path)?).map_err(crate::Error::from)?;
        // zip decodes a name when it is read; one it cannot decode is not a
        // table part.
        let names = zip
            .file_names()
            .filter_map(std::result::Result::ok)
            .filter(|name| name.starts_with("xl/tables/") && name.ends_with(".xml"))
            .map(std::borrow::Cow::into_owned)
            .collect::<Vec<_>>();
        let coordinate = |s: &str| -> Option<(u32, u32)> {
            let column = s
                .chars()
                .filter(char::is_ascii_alphabetic)
                .fold(0u32, |n, c| {
                    n.checked_mul(26)
                        .and_then(|n| n.checked_add(c.to_ascii_uppercase() as u32 - 'A' as u32 + 1))
                        .unwrap_or(u32::MAX)
                });
            let row = s
                .chars()
                .filter(char::is_ascii_digit)
                .collect::<String>()
                .parse::<u32>()
                .ok()?;
            Some((row.checked_sub(1)?, column.checked_sub(1)?))
        };
        let mut ranges = HashMap::new();
        for name in names {
            let xml = xml_member(&mut zip, &name)?;
            let doc = parse_xml(&xml)?;
            let table = doc.root_element();
            if let (Some(name), Some(reference)) = (attr(table, "name"), attr(table, "ref")) {
                let (start, end) = reference.split_once(':').unwrap_or((reference, reference));
                if let (Some((row, left)), Some((_, right))) = (coordinate(start), coordinate(end))
                    && right < 16384
                    && right >= left
                {
                    ranges.insert(name.into(), (row, left, right));
                }
            }
        }
        Ok(ranges)
    };
    read().unwrap_or_default()
}
/// The most bytes of the nodes and edges made of one workbook's structure.
const MAX_STRUCTURE: u64 = 256 << 20;
pub fn xlsx_extract_structure(path: &Path, limits: DocumentLimits) -> Value {
    let empty = || json!({"nodes":[],"edges":[]});
    // Upstream's unused structure helper lacked the guards used by both live
    // converters. The native API applies those same caps before exposing it.
    if !zip_within_caps(path, limits) {
        return empty();
    }
    let mut workbook = match workbook_limits::open(path) {
        Ok(v) => v,
        Err(_) => return empty(),
    };
    if workbook.load_tables().is_err() {
        return empty();
    }
    let header_ranges = table_header_ranges(path);
    let source = fsutil::path_string(path);
    let file = structure_id(&[&source]);
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let node = |id: &str, label: &str| json!({"id":id,"label":label,"file_type":"document","source_file":source,"source_location":null});
    let edge = |src: &str, tgt: &str| json!({"source":src,"target":tgt,"relation":"contains","confidence":"EXTRACTED","source_file":source,"source_location":null,"weight":1.0});
    // A sheet's name stands in the id of each of its tables, a table's in that
    // of each header, and a row of headers can belong to many tables.
    let mut taken = Rendered {
        bytes: 0,
        limit: MAX_STRUCTURE,
    };
    let mut fits = |id: &str, label: &str| {
        let bytes = 512 + 2 * (id.len() + label.len() + source.len());
        taken.take(bytes as u64).is_ok()
    };
    let mut nodes = vec![node(
        &file,
        &path.file_name().unwrap_or_default().to_string_lossy(),
    )];
    let mut edges = Vec::new();
    let mut seen = HashSet::from([file.clone()]);
    for name in workbook.sheet_names().to_vec() {
        let sheet = structure_id(&[&stem, &name]);
        if !fits(&sheet, &name) {
            return empty();
        }
        if seen.insert(sheet.clone()) {
            nodes.push(node(&sheet, &format!("{name} (sheet)")));
        }
        edges.push(edge(&file, &sheet));
        let table_names = workbook
            .table_names_in_sheet(&name)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        // The rows that hold a table's header, from the cells the sheet has: a
        // table's stated range can name every cell of a sheet.
        let header_rows = table_names
            .iter()
            .filter_map(|table| Some(header_ranges.get(table)?.0))
            .collect::<HashSet<_>>();
        let cells = if table_names.is_empty() {
            BTreeMap::new()
        } else {
            match sheet_cells(&mut workbook, &name) {
                Ok(cells) => cells
                    .into_iter()
                    .filter(|cell| header_rows.contains(&cell.get_position().0))
                    .map(|cell| (cell.get_position(), cell.get_value().clone()))
                    .collect::<BTreeMap<_, _>>(),
                Err(_) => continue,
            }
        };
        for table_name in table_names {
            let id = structure_id(&[&stem, &name, &table_name]);
            if !fits(&id, &table_name) {
                return empty();
            }
            if seen.insert(id.clone()) {
                nodes.push(node(&id, &table_name));
            }
            edges.push(edge(&sheet, &id));
            // Read actual cells from the first row of the table reference.
            // Table metadata may retain old names after a header is edited.
            let Some(&(row, left, right)) = header_ranges.get(&table_name) else {
                continue;
            };
            for (_, cell) in cells.range((row, left)..=(row, right)) {
                let filled = match cell {
                    DataRef::Empty => false,
                    DataRef::Bool(v) => *v,
                    DataRef::Int(v) => *v != 0,
                    DataRef::Float(v) => *v != 0.0,
                    DataRef::String(v) => !v.is_empty(),
                    DataRef::SharedString(v) => !v.is_empty(),
                    _ => true,
                };
                if !filled {
                    continue;
                }
                let header = cell_string(&cell.clone().into());
                if !header.is_empty() {
                    let cid = structure_id(&[&stem, &table_name, &header]);
                    if !fits(&cid, &header) {
                        return empty();
                    }
                    if seen.insert(cid.clone()) {
                        nodes.push(node(&cid, &header));
                    }
                    edges.push(edge(&id, &cid));
                }
            }
        }
    }
    json!({"nodes":nodes,"edges":edges})
}
/// Plain text of a PDF. A file that cannot be read (malformed, encrypted)
/// gives `""`, the same as a PDF with no text, but first warns once per path,
/// naming the file and the error, so a failed read is not mistaken for an
/// empty document (Graphify 0.9.93, #4527).
pub fn extract_pdf_text(path: &Path, limits: DocumentLimits) -> String {
    if !file_within_size_cap(path, limits.raw_bytes) {
        return String::new();
    }
    let read = || {
        let file = open_checked_doc(path).map_err(|e| format!("PDF error: IO error: {e}"))?;
        let mut bytes = Vec::new();
        file.take(limits.raw_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| format!("PDF error: IO error: {e}"))?;
        if bytes.len() as u64 > limits.raw_bytes {
            return Err("PDF error: file exceeds size limit".to_string());
        }
        crate::detect_pdf::text_by_pages(&bytes)
    };
    let error = match std::panic::catch_unwind(read) {
        Ok(Ok(pages)) => {
            return pages
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
        }
        Ok(Err(error)) => error,
        Err(panic) => panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "the PDF parser stopped".into()),
    };
    static WARNED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
        std::sync::LazyLock::new(Default::default);
    let key = fsutil::path_string(path);
    if WARNED
        .lock()
        .is_ok_and(|mut warned| warned.len() < 1024 && warned.insert(key.clone()))
    {
        crate::rcfile::warn(format!(
            "[graphicle] WARNING: could not extract text from {key} ({error}); it contributes no content to the graph."
        ));
    }
    String::new()
}
/// `_BINARY_MEDIA_EXTENSIONS` (Graphify 0.9.95, #4548): images other than
/// SVG, and audio and video. Their bytes are not text, so they never count
/// toward the corpus word total; an SVG is XML text and still counts.
pub fn is_binary_media(path: &Path) -> bool {
    let suffix = crate::detect_types::suffix(path);
    suffix != ".svg"
        && crate::detect_types::strings("IMAGE_EXTENSIONS")
            .chain(crate::detect_types::strings("VIDEO_EXTENSIONS"))
            .any(|ext| ext == suffix)
}
pub fn convert_office_file(
    path: &Path,
    out: &Path,
    root: Option<&Path>,
    limits: DocumentLimits,
) -> Result<Option<PathBuf>> {
    let text = match path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .as_str()
    {
        "docx" => docx_to_markdown(path, limits),
        "xlsx" => xlsx_to_markdown(path, limits),
        _ => return Ok(None),
    };
    if trim(&text).is_empty() {
        return Ok(None);
    }
    // The converted folder can come with the repository: neither it nor the
    // copy's name there is written through as a symbolic link.
    if let Some(reason) = google_workspace::sidecar_link_refusal(path, out, root) {
        return Err(format!("converted copy not written: {reason}").into());
    }
    fs::create_dir_all(out).map_err(crate::Error::from)?;
    let output = google_workspace::sidecar_path(path, out, root)?;
    if output.exists() {
        match (
            fs::metadata(&output).and_then(|m| m.modified()),
            fs::metadata(path).and_then(|m| m.modified()),
        ) {
            (Ok(a), Ok(b)) if a >= b => return Ok(Some(output)),
            (Err(_), _) | (_, Err(_)) => return Ok(Some(output)),
            _ => (),
        }
    }
    fsutil::write_no_follow(
        &output,
        format!(
            "<!-- converted from {} -->\n\n{text}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
        .as_bytes(),
    )
    .map_err(crate::Error::from)?;
    Ok(Some(output))
}
pub fn count_words(path: &Path, limits: DocumentLimits) -> usize {
    if is_binary_media(path) {
        return 0;
    }
    let text = match path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .as_str()
    {
        "pdf" => extract_pdf_text(path, limits),
        "docx" => docx_to_markdown(path, limits),
        "xlsx" => xlsx_to_markdown(path, limits),
        _ => {
            let Ok(file) = open_checked_doc(path) else {
                return 0;
            };
            let mut bytes = Vec::new();
            if file
                .take(limits.raw_bytes.saturating_add(1))
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() as u64 > limits.raw_bytes
            {
                return 0;
            }
            decode_ignore(&bytes)
        }
    };
    text.split(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
        .filter(|s| !s.is_empty())
        .count()
}
pub fn decode_ignore(mut bytes: &[u8]) -> String {
    let mut out = String::new();
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(s) => {
                out.push_str(s);
                break;
            }
            Err(e) => {
                out.push_str(std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap());
                let Some(n) = e.error_len() else {
                    break;
                };
                bytes = &bytes[e.valid_up_to() + n..];
            }
        }
    }
    out.replace("\r\n", "\n").replace('\r', "\n")
}
