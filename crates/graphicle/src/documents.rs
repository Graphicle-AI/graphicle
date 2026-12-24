//! Bounded document decoding. Binary originals and extracted text have different identities.
use crate::db::params;
use crate::{Error, Result};
use crate::{
    id, now,
    store::{Store, decode, one, repo, s},
    string,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use calamine::{Reader, open_workbook_auto_from_rs};
use quick_xml::{Reader as XmlReader, events::Event};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{Cursor, Read},
    path::{Path, PathBuf},
};

/// The largest document (PDF, Office, EPUB, HTML, image) read:
/// `limits.document_bytes` (default 128 MiB; earlier builds 16 MiB).
pub fn max_binary() -> usize {
    crate::limits::current().document_bytes
}
/// The most text extracted from one document, and the text of one connector
/// or uploaded document: `limits.document_text_bytes` (default 8 MiB;
/// earlier builds 512 KiB).
pub fn max_text() -> usize {
    crate::limits::current().document_text_bytes
}
/// The most an Office or EPUB archive may expand to: `limits.archive_bytes`
/// (default 512 MiB; earlier builds 64 MiB).
fn max_expanded() -> u64 {
    crate::limits::current().archive_bytes as u64
}
/// The most entries an Office or EPUB archive may hold:
/// `limits.archive_entries` (default 40,000; earlier builds 5,000).
fn max_entries() -> usize {
    crate::limits::current().archive_entries
}

/// The refusal of extracted text past [`max_text`].
fn too_much_text(what: &str) -> Error {
    Error::bad(format!(
        "Extracted {what} exceeds {}; split it into smaller documents, or raise the limit with {}",
        crate::limits::size(max_text()),
        crate::limits::raise("document_text_bytes")
    ))
}

/// The refusal of a document outside 1 byte to [`max_binary`].
fn document_size() -> Error {
    Error::bad(format!(
        "Document must be between 1 byte and {}; raise the limit with {}",
        crate::limits::size(max_binary()),
        crate::limits::raise("document_bytes")
    ))
}

pub fn supported(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "pdf"
            | "doc"
            | "docx"
            | "pptx"
            | "xlsx"
            | "xls"
            | "xlsb"
            | "ods"
            | "odt"
            | "odp"
            | "epub"
            | "html"
            | "htm"
            | "rtf"
            | "png"
            | "jpg"
            | "jpeg"
            | "tiff"
            | "tif"
            | "webp"
    )
}

/// Whether a project folder's sync converts the file `name` to text: the
/// [`supported`] formats except HTML. A folder's `.html` and `.htm` files are
/// read as they are, like its other text files: they are templates and pages
/// that a change edits, so a pack, a search hit or an edit's search text
/// needs their own lines, which converted text does not keep. An upload's
/// HTML, and a page that the Confluence connector brings in, is still
/// converted ([`extract`]): it is a page to read, with no lines on disk to
/// point at. The GitHub and Google Drive connectors keep `.html` files as
/// they are. A folder's HTML file past the text-file limit, or one that is
/// not UTF-8 text (a Latin-1 or Shift-JIS page), is still converted, as
/// every one was before 0.1.10 ([`folder_html_converted`]).
pub fn converted_in_folder(name: &str) -> bool {
    supported(name) && !html(name)
}

/// Whether `name` is an HTML page by its extension (`.html`, `.htm`).
pub fn html(name: &str) -> bool {
    matches!(extension(name).as_str(), "html" | "htm")
}

/// Whether a project folder's HTML file of `size` bytes goes in as
/// converted text ([`extract`]) instead of as it is: past the text-file
/// limit `file_bytes`, or, once read, when its `contents` are not UTF-8
/// text.
pub fn folder_html_converted(size: u64, contents: Option<&[u8]>, file_bytes: usize) -> bool {
    size > file_bytes as u64 || contents.is_some_and(|bytes| !utf8_text(bytes))
}

/// Whether `bytes` read as a text file: UTF-8 without a NUL.
pub fn utf8_text(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|text| !text.contains('\0'))
}
fn extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}
fn bounded(text: String) -> Result<String> {
    if text.len() > max_text() {
        return Err(too_much_text("document text"));
    }
    if text.trim().is_empty() {
        return Err(Error::bad(
            "No readable text was extracted; OCR may be required",
        ));
    }
    // A converter emits a NUL for a glyph with no Unicode mapping; the store refuses text with one.
    if text.contains('\0') {
        return Err(Error::bad("Extracted text contains a NUL character"));
    }
    Ok(text)
}
pub fn xml_text(bytes: &[u8]) -> Result<String> {
    let mut reader = XmlReader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    let mut output = String::new();
    let mut depth = 0usize;
    let mut skip = 0usize;
    loop {
        match reader
            .read_event()
            .map_err(|_| Error::bad("Malformed document XML"))?
        {
            Event::Start(e) => {
                depth += 1;
                if depth > 256 {
                    return Err(Error::bad("Document XML nesting exceeds limits"));
                }
                let name = e.local_name();
                if [b"script".as_slice(), b"style", b"del", b"delText"].contains(&name.as_ref()) {
                    skip += 1;
                }
                if name.as_ref() == b"tab" && skip == 0 {
                    output.push('\t');
                }
            }
            Event::End(e) => {
                let name = e.local_name();
                if [b"script".as_slice(), b"style", b"del", b"delText"].contains(&name.as_ref()) {
                    skip = skip.saturating_sub(1);
                }
                if skip == 0
                    && [
                        b"p".as_slice(),
                        b"h",
                        b"tr",
                        b"row",
                        b"br",
                        b"div",
                        b"li",
                        b"title",
                    ]
                    .contains(&name.as_ref())
                {
                    output.push('\n');
                }
                depth = depth.saturating_sub(1);
            }
            Event::Empty(e) if skip == 0 => match e.local_name().as_ref() {
                b"br" | b"line-break" => output.push('\n'),
                b"tab" => output.push('\t'),
                _ => {}
            },
            Event::Text(e) if skip == 0 => {
                let text = e
                    .decode()
                    .map_err(|_| Error::bad("Invalid document encoding"))?;
                output.push_str(
                    &quick_xml::escape::unescape(&text)
                        .map_err(|_| Error::bad("Invalid document entity"))?,
                );
            }
            Event::GeneralRef(e) if skip == 0 => {
                let reference = format!("&{};", String::from_utf8_lossy(e.as_ref()));
                output.push_str(
                    &quick_xml::escape::unescape(&reference)
                        .map_err(|_| Error::bad("Unknown document entity"))?,
                );
            }
            Event::CData(e) if skip == 0 => output.push_str(
                &e.decode()
                    .map_err(|_| Error::bad("Invalid document encoding"))?,
            ),
            Event::DocType(_) => {
                return Err(Error::bad("External document types are not accepted"));
            }
            Event::Eof => break,
            _ => {}
        }
        if output.len() > max_text() {
            return Err(too_much_text("document text"));
        }
    }
    Ok(output)
}
fn archive(bytes: &[u8]) -> Result<zip::ZipArchive<Cursor<&[u8]>>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| Error::bad("Invalid Office/document archive"))?;
    if archive.len() > max_entries() {
        return Err(Error::bad(format!(
            "Document has more than {} archive entries",
            crate::limits::grouped(max_entries())
        )));
    }
    let mut expanded = 0u64;
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|_| Error::bad("Unreadable document archive"))?;
        expanded = expanded
            .checked_add(file.size())
            .ok_or_else(|| Error::bad("Document size overflow"))?;
        if expanded > max_expanded() || file.size() > max_binary() as u64 {
            return Err(Error::bad("Expanded document exceeds limits"));
        }
        // A name zip cannot decode has no enclosed name either.
        if file.enclosed_name().is_none() || file.name().is_ok_and(|name| name.contains('\\')) {
            return Err(Error::bad("Document contains a traversal path"));
        }
    }
    Ok(archive)
}
fn member(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Vec<u8>> {
    let file = archive
        .by_name(name)
        .map_err(|_| Error::bad("Document member is missing"))?;
    let mut part = Vec::new();
    file.take(max_binary() as u64 + 1).read_to_end(&mut part)?;
    if part.len() > max_binary() {
        return Err(Error::bad("Document part exceeds limits"));
    }
    Ok(part)
}
fn epub_spine(archive: &mut zip::ZipArchive<Cursor<&[u8]>>) -> Result<Vec<String>> {
    fn entries(
        bytes: &[u8],
        name: &[u8],
    ) -> Result<Vec<std::collections::BTreeMap<String, String>>> {
        let mut reader = XmlReader::from_reader(bytes);
        let mut out = Vec::new();
        let mut count = 0;
        loop {
            match reader
                .read_event()
                .map_err(|_| Error::bad("Invalid EPUB manifest"))?
            {
                Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == name => {
                    let mut attrs = std::collections::BTreeMap::new();
                    for a in e.attributes() {
                        let a = a.map_err(|_| Error::bad("Invalid EPUB attribute"))?;
                        attrs.insert(
                            String::from_utf8_lossy(a.key.as_ref()).to_string(),
                            a.decoded_and_normalized_value(
                                quick_xml::XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )
                            .map_err(|_| Error::bad("Invalid EPUB attribute"))?
                            .into_owned(),
                        );
                    }
                    out.push(attrs);
                }
                Event::DocType(_) => {
                    return Err(Error::bad("External EPUB document types are not accepted"));
                }
                Event::Eof => break,
                _ => {}
            }
            count += 1;
            if count > 100000 {
                return Err(Error::bad("EPUB manifest exceeds limits"));
            }
        }
        Ok(out)
    }
    let container = member(archive, "META-INF/container.xml")?;
    let roots = entries(&container, b"rootfile")?;
    let package = roots
        .first()
        .and_then(|r| r.get("full-path"))
        .ok_or_else(|| Error::bad("EPUB package path missing"))?;
    crate::store::path(package)?;
    let bytes = member(archive, package)?;
    let items = entries(&bytes, b"item")?;
    let references = entries(&bytes, b"itemref")?;
    let directory = Path::new(package).parent().unwrap_or(Path::new(""));
    let mut names = Vec::new();
    for reference in references {
        if reference.get("linear").is_some_and(|s| s == "no") {
            continue;
        }
        let item = items
            .iter()
            .find(|i| i.get("id") == reference.get("idref"))
            .ok_or_else(|| Error::bad("EPUB spine references a missing item"))?;
        let href = item
            .get("href")
            .ok_or_else(|| Error::bad("EPUB spine path missing"))?;
        if href.contains([':', '#', '?']) {
            return Err(Error::bad("External EPUB spine paths are not supported"));
        }
        let relative = directory.join(href).to_string_lossy().replace('\\', "/");
        crate::store::path(&relative)?;
        names.push(relative);
    }
    if names.is_empty() {
        return Err(Error::bad("EPUB has no readable spine"));
    }
    Ok(names)
}
fn zip_text(bytes: &[u8], ext: &str) -> Result<String> {
    let mut archive = archive(bytes)?;
    let mut names = if ext == "epub" {
        epub_spine(&mut archive)?
    } else {
        // Every name decodes: archive() refuses an archive with one that
        // does not.
        archive
            .file_names()
            .filter_map(std::result::Result::ok)
            .filter(|name| match ext {
                "docx" => {
                    *name == "word/document.xml"
                        || *name == "word/footnotes.xml"
                        || *name == "word/endnotes.xml"
                }
                "pptx" => {
                    name.starts_with("ppt/slides/slide")
                        && name.ends_with(".xml")
                        && !name.contains("/_rels/")
                }
                "odt" | "odp" => *name == "content.xml",
                _ => false,
            })
            .map(std::borrow::Cow::into_owned)
            .collect()
    };
    if ext != "epub" {
        names.sort_by_key(|n| {
            let num = n
                .rsplit('/')
                .next()
                .unwrap_or(n)
                .trim_start_matches("slide")
                .trim_end_matches(".xml")
                .parse::<usize>()
                .unwrap_or(0);
            (num, n.clone())
        });
    }
    let mut output = String::new();
    for name in names {
        let part = member(&mut archive, &name)?;
        let text = if ext == "epub" {
            html_text(&part)?
        } else {
            xml_text(&part)?
        };
        if text.trim().is_empty() {
            continue;
        }
        output.push_str(&format!("\n[{name}]\n{text}"));
        if output.len() > max_text() {
            return Err(too_much_text("document text"));
        }
    }
    bounded(output)
}
fn html_text(bytes: &[u8]) -> Result<String> {
    let text = html2text::from_read(Cursor::new(bytes), 100)
        .map_err(|_| Error::bad("HTML conversion failed"))?;
    bounded(text)
}
/// Most cells a spreadsheet's part may lay out, empty ones between the filled
/// ones included.
const SHEET_CELLS: u64 = 200_000;
/// Most cells the rows of an OpenDocument part may hold in all.
const OPEN_DOCUMENT_CELLS: u64 = 5_000_000;

/// A reader that goes on wherever the spreadsheet library's own does, past a
/// wrong end tag for one, so that both see the same cells.
fn sheet_reader(xml: &[u8]) -> XmlReader<&[u8]> {
    let mut reader = XmlReader::from_reader(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.check_comments = false;
    config.allow_unmatched_ends = true;
    reader
}

/// Refuse a worksheet (`<row>` and `<c>`) whose cells lie so far apart that
/// the reader's dense range would be huge. A row or a cell without an address
/// follows the one before it. A part that is not `known` to be a worksheet is
/// read as one from its `<sheetData>` on: other parts (the calculation chain)
/// have a `<c>` of their own.
fn sheet_coordinates(xml: &[u8], known: bool) -> Result<()> {
    let invalid = || Error::bad("Invalid spreadsheet coordinate");
    let address = |element: &quick_xml::events::BytesStart<'_>| -> Result<Option<(u64, u64)>> {
        for attribute in element.attributes() {
            let attribute = attribute.map_err(|_| invalid())?;
            if attribute.key.as_ref() != b"r" {
                continue;
            }
            let (mut column, mut row) = (0u64, 0u64);
            for b in attribute.value.iter() {
                if b.is_ascii_alphabetic() {
                    column = column
                        .saturating_mul(26)
                        .saturating_add((b.to_ascii_uppercase() - b'A' + 1) as u64);
                } else if b.is_ascii_digit() {
                    row = row.saturating_mul(10).saturating_add((b - b'0') as u64);
                } else {
                    return Err(invalid());
                }
            }
            return Ok(Some((column, row)));
        }
        Ok(None)
    };
    let mut reader = sheet_reader(xml);
    let (mut row, mut column) = (0u64, 0u64);
    let (mut max_row, mut max_column) = (0u64, 0u64);
    let mut sheet = known;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => match e.local_name().as_ref() {
                b"sheetData" => sheet = true,
                _ if !sheet => {}
                b"row" => {
                    row = address(&e)?.map_or(row.saturating_add(1), |(_, row)| row);
                    column = 0;
                }
                b"c" => {
                    (column, row) = address(&e)?.unwrap_or((column.saturating_add(1), row));
                    max_row = max_row.max(row);
                    max_column = max_column.max(column);
                    if max_row.saturating_mul(max_column) > SHEET_CELLS {
                        return Err(Error::bad("Spreadsheet coordinate limit reached"));
                    }
                }
                _ => {}
            },
            Ok(Event::DocType(_)) if known => {
                return Err(Error::bad(
                    "Spreadsheet external entities are not supported",
                ));
            }
            Ok(Event::Eof) => return Ok(()),
            // A part that is no sheet may be anything.
            Err(_) if !sheet => return Ok(()),
            Err(_) => return Err(Error::bad("Invalid spreadsheet XML")),
            _ => {}
        }
    }
}

/// Refuse an OpenDocument sheet whose repeated rows and cells would unfold
/// into a huge table. Empty cells at the end of a row take no room.
fn open_document_cells(xml: &[u8]) -> Result<()> {
    let repeated = |element: &quick_xml::events::BytesStart<'_>, name: &[u8]| -> u64 {
        element
            .attributes()
            .flatten()
            .find(|attribute| attribute.key.local_name().as_ref() == name)
            .and_then(|attribute| {
                std::str::from_utf8(&attribute.value)
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            })
            .unwrap_or(1)
    };
    let filled = |element: &quick_xml::events::BytesStart<'_>| {
        element.attributes().flatten().any(|attribute| {
            matches!(
                attribute.key.local_name().as_ref(),
                b"formula"
                    | b"value"
                    | b"value-type"
                    | b"string-value"
                    | b"date-value"
                    | b"time-value"
                    | b"boolean-value"
            )
        })
    };
    let mut reader = sheet_reader(xml);
    let (mut rows, mut width, mut empty, mut total) = (1u64, 0u64, 0u64, 0u64);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => match e.local_name().as_ref() {
                b"table-row" => {
                    (rows, width, empty) = (repeated(&e, b"number-rows-repeated"), 0, 0);
                }
                b"table-cell" | b"covered-table-cell" => {
                    let cells = repeated(&e, b"number-columns-repeated").min(16_384);
                    if filled(&e) {
                        width = width.saturating_add(empty).saturating_add(cells);
                        empty = 0;
                        total = total
                            .saturating_add(width.min(16_384).saturating_mul(rows.min(1_048_576)));
                        if total > OPEN_DOCUMENT_CELLS {
                            return Err(Error::bad("Spreadsheet cell limit reached"));
                        }
                        // Counted: the row goes on from here.
                        width = 0;
                    } else {
                        empty = empty.saturating_add(cells);
                    }
                }
                _ => {}
            },
            Ok(Event::DocType(_)) => {
                return Err(Error::bad(
                    "Spreadsheet external entities are not supported",
                ));
            }
            Ok(Event::Eof) => return Ok(()),
            Err(_) => return Err(Error::bad("Invalid spreadsheet XML")),
            _ => {}
        }
    }
}

fn sheets(bytes: &[u8]) -> Result<String> {
    if bytes.starts_with(b"PK") {
        let mut zipped = archive(bytes)?;
        // Reject oversized sparse coordinates and repeated cells before
        // Calamine constructs a dense range. A post-allocation cell count
        // would be too late. A worksheet can be a part of any name.
        for i in 0..zipped.len() {
            let mut part = zipped
                .by_index(i)
                .map_err(|_| Error::bad("Invalid spreadsheet archive"))?;
            let (worksheet, content) = part.name().map_or((false, false), |name| {
                (
                    name.starts_with("xl/worksheets/") && name.ends_with(".xml"),
                    name == "content.xml",
                )
            });
            let mut xml = Vec::new();
            part.read_to_end(&mut xml)?;
            // No spreadsheet program writes UTF-16, which hides the cells
            // from the checks below.
            if [b"\xff\xfe", b"\xfe\xff", b"<\0", b"\0<"]
                .iter()
                .any(|start| xml.starts_with(*start))
            {
                return Err(Error::bad("Invalid spreadsheet XML"));
            }
            let markup = xml
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&xml)
                .trim_ascii_start()
                .starts_with(b"<");
            if content {
                open_document_cells(&xml)?;
            }
            if worksheet {
                sheet_coordinates(&xml, true)?;
            } else if markup {
                sheet_coordinates(&xml, false)?;
            }
        }
    }
    let mut book = open_workbook_auto_from_rs(Cursor::new(bytes.to_vec()))
        .map_err(|_| Error::bad("Invalid spreadsheet"))?;
    let names = book.sheet_names();
    if names.len() > 200 {
        return Err(Error::bad("Spreadsheet has too many sheets"));
    }
    let mut output = String::new();
    for name in names {
        let range = book
            .worksheet_range(&name)
            .map_err(|_| Error::bad("Spreadsheet worksheet is unreadable"))?;
        if range.get_size().0.saturating_mul(range.get_size().1) > 200000 {
            return Err(Error::bad("Spreadsheet cell limit reached"));
        }
        output.push_str(&format!("\n[Sheet: {name}]\n"));
        for row in range.rows() {
            output.push_str(
                &row.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
            output.push('\n');
            if output.len() > max_text() {
                return Err(too_much_text("spreadsheet text"));
            }
        }
    }
    bounded(output)
}
/// What a conversion process that fails reports.
const WORKER_FAILED: &str = "Document conversion failed or exceeded its resource limits";

/// The most memory the conversion process may take for one document, in bytes.
/// Linux holds it to that itself (`RLIMIT_AS`). macOS does not, nor does
/// Windows, so on every system the process also watches itself
/// ([`watch_memory`]).
const WORKER_MEMORY: usize = 1 << 30;
/// The variable that gives the conversion process its limit, in bytes.
const WORKER_MEMORY_VARIABLE: &str = "GRAPHICLE_DOCUMENT_WORKER_MEMORY";
/// What the conversion process exits with at that limit; the program uses the
/// code for nothing else.
const OUT_OF_MEMORY: i32 = 79;

/// Why a conversion process that exited with `code` gave no text.
fn worker_failed(code: Option<i32>) -> Error {
    if code == Some(OUT_OF_MEMORY) {
        return Error::bad(format!(
            "The document needs more than {} of memory to convert",
            crate::limits::size(WORKER_MEMORY)
        ));
    }
    Error::bad(WORKER_FAILED)
}

/// The most memory this process has held so far, in bytes; 0 when the system
/// does not say.
#[cfg(unix)]
fn peak_memory() -> u64 {
    // SAFETY: a structure of numbers, which getrusage fills.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return 0;
    }
    // macOS gives bytes, the other systems kilobytes.
    let unit = if cfg!(target_vendor = "apple") {
        1
    } else {
        1024
    };
    u64::try_from(usage.ru_maxrss)
        .unwrap_or(0)
        .saturating_mul(unit)
}

/// The most memory this process has asked Windows for so far, in bytes; 0
/// when Windows does not say.
#[cfg(windows)]
fn peak_memory() -> u64 {
    use std::ffi::c_void;
    /// `PROCESS_MEMORY_COUNTERS`.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        _page_faults: u32,
        _sizes: [usize; 7],
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, size: u32)
        -> i32;
    }
    let size = std::mem::size_of::<Counters>() as u32;
    let mut counters = Counters {
        size,
        ..Counters::default()
    };
    // SAFETY: plain Win32 calls on this process; the structure is the one the
    // API documents and says its own size.
    let known = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    if known == 0 {
        return 0;
    }
    counters.peak_pagefile_usage as u64
}

/// End this process with [`OUT_OF_MEMORY`] once it has taken `limit` bytes
/// more than it ever held before this call. (On Linux a new process counts
/// what the one that started it held, so the start is no zero.)
fn watch_memory(limit: u64) -> std::io::Result<()> {
    let most = peak_memory().saturating_add(limit);
    std::thread::Builder::new()
        .name("document-memory".into())
        .stack_size(128 * 1024)
        .spawn(move || end_past(most))?;
    Ok(())
}
fn end_past(most: u64) {
    while peak_memory() <= most {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    // SAFETY: ends the process at once, whatever the thread that converts is
    // in the middle of.
    unsafe { libc::_exit(OUT_OF_MEMORY) }
}

/// Formats only the native document helper converts (OCR and legacy
/// formats; [`extract_in_process`] hands them to it).
fn helper_only(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "png" | "jpg" | "jpeg" | "tiff" | "tif" | "webp" | "rtf" | "doc"
    )
}

/// The native document helper (`graphicle-document`, which the Mac app
/// bundles): non-empty `GRAPHICLE_DOCUMENT_HELPER`, else next to this program.
/// `None` when it is not installed.
fn helper() -> Option<PathBuf> {
    helper_with(
        std::env::var_os("GRAPHICLE_DOCUMENT_HELPER"),
        std::env::current_exe().ok(),
    )
}

/// [`helper`] from the variable's value and this program's path: an empty
/// value counts as unset; a set value that is no absolute file means none.
fn helper_with(variable: Option<OsString>, program: Option<PathBuf>) -> Option<PathBuf> {
    variable
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| program.and_then(|p| p.parent().map(|p| p.join("graphicle-document"))))
        .filter(|p| p.is_absolute() && p.is_file())
}

/// Whether the native document helper is installed ([`helper`]).
pub(crate) fn helper_installed() -> bool {
    helper().is_some()
}

/// Why a document named `name` cannot be converted here, when only the
/// helper converts its format and the helper is not installed.
pub(crate) fn helper_missing(name: &str) -> Option<Error> {
    (helper_only(name) && helper().is_none()).then(no_helper)
}
fn no_helper() -> Error {
    Error::bad("OCR/legacy document helper is not installed; use the Mac app build")
}

/// The pause between two looks at a conversion process: 1 ms, doubling up
/// to 20 ms, so a quick conversion is not held for a fixed tick.
fn next_pause(pause: std::time::Duration) -> std::time::Duration {
    (pause * 2).min(std::time::Duration::from_millis(20))
}

pub fn extract(name: &str, bytes: &[u8]) -> Result<Value> {
    if bytes.is_empty() || bytes.len() > max_binary() {
        return Err(document_size());
    }
    let executable = std::env::current_exe()?;
    // Library callers retain an in-process interface. The shipped service uses
    // an isolated conversion process so malformed documents cannot hold its worker.
    if executable.file_stem().and_then(|s| s.to_str()) != Some("graphicle") {
        return extract_in_process(name, bytes);
    }
    // Without the helper, the conversion process fails on these formats (it
    // looks for the helper as this process does): the same refusal, without
    // starting a process for each image of a folder.
    if helper_only(name) && helper().is_none() {
        return Err(Error::bad(WORKER_FAILED));
    }
    let dir = tempfile::tempdir()?;
    let input = dir.path().join(format!("source.{}", extension(name)));
    std::fs::write(&input, bytes)?;
    let mut command = crate::platform::program(executable);
    command
        .arg("document-worker")
        .arg(&input)
        .env(WORKER_MEMORY_VARIABLE, WORKER_MEMORY.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                let cpu = libc::rlimit {
                    rlim_cur: 30,
                    rlim_max: 30,
                };
                if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                #[cfg(target_os = "linux")]
                {
                    let memory = libc::rlimit {
                        rlim_cur: WORKER_MEMORY as libc::rlim_t,
                        rlim_max: WORKER_MEMORY as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &memory) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn()?;
    let output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut result = Vec::new();
        output
            .take((max_text() * 6 + 16384) as u64)
            .read_to_end(&mut result)
            .map(|_| result)
    });
    let start = std::time::Instant::now();
    let mut pause = std::time::Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > std::time::Duration::from_secs(65) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(Error::bad("Document conversion exceeded its process limit"));
        }
        std::thread::sleep(pause);
        pause = next_pause(pause);
    };
    let output = reader
        .join()
        .map_err(|_| Error::bad("Document conversion worker failed"))??;
    if !status.success() {
        return Err(worker_failed(status.code()));
    }
    let result: Value = serde_json::from_slice(&output)?;
    string(&result, "text", max_text())?;
    if result["original_sha256"] != graphicle_memory::text::sha256(bytes) {
        return Err(Error::bad("Converted document identity mismatch"));
    }
    Ok(result)
}

pub fn extract_in_process(name: &str, bytes: &[u8]) -> Result<Value> {
    // Only the conversion process that [`extract`] starts has the variable.
    if let Some(limit) = std::env::var(WORKER_MEMORY_VARIABLE)
        .ok()
        .and_then(|limit| limit.parse().ok())
    {
        watch_memory(limit)?;
    }
    if bytes.is_empty() || bytes.len() > max_binary() {
        return Err(document_size());
    }
    let ext = extension(name);
    let mut unreadable = Vec::new();
    let (text, parser) = match ext.as_str() {
        "docx" | "pptx" | "odt" | "odp" | "epub" => (zip_text(bytes, &ext)?, "rust-office-xml"),
        "xls" | "xlsx" | "xlsb" | "ods" => (sheets(bytes)?, "calamine"),
        "html" | "htm" => (html_text(bytes)?, "html2text"),
        "pdf" => {
            if !bytes.starts_with(b"%PDF-") {
                return Err(Error::bad("Invalid PDF signature"));
            }
            let text = std::panic::catch_unwind(|| pdf_text(bytes)).ok().flatten();
            if let Some((text, pages)) = text.filter(|(text, _)| !text.trim().is_empty()) {
                unreadable = pages;
                (bounded(text)?, "pdf-extract")
            } else {
                return native_document(name, bytes);
            }
        }
        "png" | "jpg" | "jpeg" | "tiff" | "tif" | "webp" | "rtf" | "doc" => {
            return native_document(name, bytes);
        }
        _ => (
            bounded(
                String::from_utf8(bytes.to_vec())
                    .map_err(|_| Error::bad("Unsupported binary document"))?,
            )?,
            "utf8",
        ),
    };
    let mut parsed = json!({"text":text,"original_sha256":graphicle_memory::text::sha256(bytes),"text_sha256":graphicle_memory::text::sha256(text.as_bytes()),"parser":parser,"bytes":bytes.len(),"ocr":false,"coordinates":"extracted text; original object is retained separately"});
    if !unreadable.is_empty() {
        parsed["unreadable_pages"] = json!(unreadable);
    }
    Ok(parsed)
}
/// The text of a PDF, and the numbers of the pages left out of it because
/// most of their characters name no letter: a font without a Unicode map
/// gives private-use code points or NULs, which nobody can search or read. A
/// stray symbol on a readable page stays, a NUL as U+FFFD (the store refuses
/// text with one). `None` for a PDF that cannot be read.
fn pdf_text(bytes: &[u8]) -> Option<(String, Vec<u32>)> {
    if !graphicle::pdf_within_limits(bytes) {
        return None;
    }
    let unnamed = |c: char| matches!(c, '\0' | '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}');
    let text = pdf_extract::extract_text_from_mem(bytes).ok()?;
    if !text.contains(unnamed) {
        return Some((text, Vec::new()));
    }
    let mut document = pdf_extract::Document::load_mem(bytes).ok()?;
    if document.is_encrypted() {
        document.decrypt("").ok()?;
    }
    let mut kept = String::new();
    let mut unreadable = Vec::new();
    for page in document.get_pages().into_keys() {
        let mut content = String::new();
        pdf_extract::output_doc_page(
            &document,
            &mut pdf_extract::PlainTextOutput::new(&mut content),
            page,
        )
        .ok()?;
        let (mut seen, mut nameless) = (0usize, 0usize);
        for c in content.chars().filter(|c| !c.is_whitespace()) {
            seen += 1;
            nameless += usize::from(unnamed(c));
        }
        if nameless * 2 > seen {
            unreadable.push(page);
        } else {
            kept.push_str(&content);
        }
    }
    // Without a page to leave out, the text is the whole document's own.
    let text = if unreadable.is_empty() { text } else { kept };
    Some((text.replace('\0', "\u{FFFD}"), unreadable))
}
fn native_document(name: &str, bytes: &[u8]) -> Result<Value> {
    let executable = helper().ok_or_else(no_helper)?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(format!("source.{}", extension(name)));
    std::fs::write(&path, bytes)?;
    let mut child = crate::platform::program(executable)
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| Error::bad("Document helper output unavailable"))?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        output
            .take((max_text() + 8192) as u64)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let started = std::time::Instant::now();
    let mut pause = std::time::Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > std::time::Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(Error::bad(
                "Document conversion exceeded its 60 second limit",
            ));
        }
        std::thread::sleep(pause);
        pause = next_pause(pause);
    };
    let output = reader
        .join()
        .map_err(|_| Error::bad("Document helper failed"))??;
    if !status.success() {
        return Err(Error::bad("Document conversion/OCR failed"));
    }
    let mut value: Value = serde_json::from_slice(&output)?;
    let text = bounded(string(&value, "text", max_text())?.to_string())?;
    value["original_sha256"] = json!(graphicle_memory::text::sha256(bytes));
    value["text_sha256"] = json!(graphicle_memory::text::sha256(text.as_bytes()));
    value["bytes"] = json!(bytes.len());
    value["coordinates"] = json!("extracted text; page markers retained for PDF");
    Ok(value)
}

impl Store {
    pub fn import_binary(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace, token, "collect", |db, p| {
            repo(db, p, string(args, "repository_id", 100)?)
        })?;
        let name = string(args, "name", 1000)?;
        let encoded = string(args, "base64", max_binary() * 4 / 3 + 4)?;
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| Error::bad("Invalid base64 document"))?;
        let parsed = extract(name, &bytes)?;
        self.authorized(workspace,token,"collect",|db,p|{
            let repository=repo(db,p,string(args,"repository_id",100)?)?;
            let mut connector=one(db,"SELECT * FROM am_connectors WHERE repository_id=? AND id=? AND kind='jsonl' AND state='active'",params![s(&repository,"id"),string(args,"connector_id",100)?])?.ok_or_else(||Error::bad("Choose a file-import connector"))?;
            decode(&mut connector,"config")?;
            if !crate::memory::acl_allows(&connector["config"]["acl"],p){return Err(Error::denied());}
            let source_id=args["source_id"].as_str().unwrap_or(name);
            if source_id.is_empty()||source_id.len()>500{return Err(Error::bad("Invalid document source ID"));}
            let document=json!({"id":source_id,"title":name,"content":parsed["text"],"source_timestamp":args["source_timestamp"],"metadata":{"original_sha256":parsed["original_sha256"],"parser":parsed["parser"],"original_bytes":bytes.len(),"coordinates":parsed["coordinates"]}});
            if crate::connectors::forgotten_here(db,&connector,&crate::connectors::namesakes(db,&connector)?,&document)?{return Err(Error::conflict("This document was forgotten, so it is not stored again. Import it with another source_id if it is another document"));}
            let full_id=format!("connector:{}:{source_id}",s(&connector,"id"));
            crate::connectors::original_room(db,s(&repository,"id"),&full_id,s(&parsed,"original_sha256"),bytes.len(),self.limits()?.retained_original_bytes)?;
            let scan=id();
            crate::connectors::stage(db,&connector,&scan,&document)?;
            crate::connectors::snapshot_room(db,&connector,&scan)?;
            crate::connectors::activate(db,&connector,&scan,false,&std::collections::BTreeSet::new())?;
            crate::doc_links::after_sync(db,s(&repository,"id"),s(&connector,"id"),p)?;
            db.execute("INSERT INTO am_original_documents VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",params![s(&repository,"id"),s(&connector,"id"),full_id,s(&parsed,"original_sha256"),name,s(&parsed,"parser"),s(&parsed,"text_sha256"),bytes,now()])?;
            Ok(json!({"source_id":full_id,"original_sha256":parsed["original_sha256"],"text_sha256":parsed["text_sha256"],"parser":parsed["parser"],"unreadable_pages":parsed["unreadable_pages"],"original_retained":true}))
        })
    }
    pub fn original_document(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace,token,"read",|db,p|{
            let repository=repo(db,p,string(args,"repository_id",100)?)?;
            let docs=crate::memory::documents(db,&repository,p)?;
            let source_id=string(args,"source_id",1500)?;
            let doc=docs.iter().find(|d|s(d,"id")==source_id).ok_or_else(Error::denied)?;
            if args["sha256"].as_str().is_some_and(|expected|expected!=s(doc,"sha256")) || args["original_sha256"].as_str().is_some_and(|expected|expected!=s(&doc["metadata"],"original_sha256")) {
                return Err(Error::conflict("The original document changed; reopen the current source"));
            }
            let mut stmt=db.prepare("SELECT sha256,name,parser,text_sha256,bytes FROM am_original_documents WHERE repository_id=? AND source_id=? AND text_sha256=? AND sha256=? LIMIT 1")?;
            let mut rows=stmt.query(params![s(&repository,"id"),source_id,s(doc,"sha256"),s(&doc["metadata"],"original_sha256")])?;
            let row=rows.next()?.ok_or_else(||Error::bad("Original binary object unavailable"))?;
            let bytes:Vec<u8>=row.get(4)?;let hash:String=row.get(0)?;
            if graphicle_memory::text::sha256(&bytes)!=hash{return Err(Error::bad("Original document integrity check failed"));}
            Ok(json!({"name":row.get::<_,String>(1)?,"parser":row.get::<_,String>(2)?,"sha256":hash,"base64":STANDARD.encode(bytes)}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_helper_treats_an_empty_variable_as_unset() {
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("graphicle");
        let bundled = directory.path().join("graphicle-document");
        let configured = directory.path().join("configured-helper");
        std::fs::write(&bundled, b"").unwrap();
        std::fs::write(&configured, b"").unwrap();

        assert_eq!(
            helper_with(None, Some(program.clone())),
            Some(bundled.clone())
        );
        assert_eq!(
            helper_with(Some(OsString::new()), Some(program.clone())),
            Some(bundled)
        );
        assert_eq!(
            helper_with(
                Some(configured.clone().into_os_string()),
                Some(program.clone())
            ),
            Some(configured)
        );
        assert_eq!(
            helper_with(
                Some(directory.path().join("missing-helper").into_os_string()),
                Some(program.clone())
            ),
            None
        );
        assert_eq!(
            helper_with(Some(OsString::from("relative-helper")), Some(program)),
            None
        );
        assert_eq!(
            helper_with(Some(directory.path().as_os_str().to_owned()), None),
            None
        );
        let elsewhere = tempfile::tempdir().unwrap();
        assert_eq!(
            helper_with(
                Some(OsString::new()),
                Some(elsewhere.path().join("graphicle"))
            ),
            None
        );
        assert_eq!(helper_with(None, None), None);
        // Only an empty value is unset; whitespace is a (relative) path.
        assert_eq!(
            helper_with(
                Some(OsString::from(" ")),
                Some(directory.path().join("graphicle"))
            ),
            None
        );
    }

    /// The process under test is this test binary again, running this test
    /// only: it watches itself and takes memory until something stops it.
    #[test]
    fn a_process_past_its_memory_limit_ends_with_the_code_that_says_so() {
        const CHILD: &str = "GRAPHICLE_TEST_TAKES_MEMORY";
        const STEP: usize = 16 << 20;
        if std::env::var_os(CHILD).is_some() {
            let enough = peak_memory() + (512 << 20);
            watch_memory(64 << 20).unwrap();
            let mut held = Vec::new();
            while ((held.len() * STEP) as u64) < enough {
                held.push(vec![1u8; STEP]);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            return;
        }
        assert!(peak_memory() > 1 << 20, "{}", peak_memory());
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "documents::tests::a_process_past_its_memory_limit_ends_with_the_code_that_says_so",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(OUT_OF_MEMORY), "{output:?}");
        assert_eq!(
            worker_failed(output.status.code()).message,
            "The document needs more than 1 GiB of memory to convert"
        );
        for code in [None, Some(1), Some(101)] {
            assert_eq!(worker_failed(code).message, WORKER_FAILED);
        }
    }

    #[test]
    fn a_folder_reads_html_as_it_is_and_converts_other_documents() {
        for name in ["index.html", "page.HTM", "templates/view.htm"] {
            assert!(supported(name), "{name}");
            assert!(!converted_in_folder(name), "{name}");
        }
        for name in [
            "plan.docx",
            "sheet.xlsx",
            "report.pdf",
            "book.epub",
            "scan.png",
        ] {
            assert!(converted_in_folder(name), "{name}");
        }
        for name in ["main.rs", "README.md", "index.html.tmpl"] {
            assert!(!converted_in_folder(name), "{name}");
        }
        // HTML past the text-file limit or not UTF-8 is converted, as before.
        let utf8 = "<p>Caf\u{e9}</p>\n".as_bytes();
        let latin1 = b"<p>Caf\xe9</p>\n";
        let shift_jis = b"<p>\x82\xa0</p>\n";
        assert!(!folder_html_converted(100, None, 100));
        assert!(!folder_html_converted(100, Some(utf8), 100));
        assert!(folder_html_converted(101, None, 100));
        assert!(folder_html_converted(16, Some(latin1), 100));
        assert!(folder_html_converted(9, Some(shift_jis), 100));
        assert!(folder_html_converted(5, Some(b"<p>\0</p>"), 100));
    }

    #[test]
    fn extracted_text_with_a_nul_is_refused() {
        let error = bounded("before\u{0}after".to_string()).unwrap_err();
        assert!(error.message.contains("NUL"), "{error:?}");
    }
}
