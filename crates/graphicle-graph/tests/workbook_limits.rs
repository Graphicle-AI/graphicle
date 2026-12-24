//! A small workbook takes no more to read than it is worth: how often its
//! styles, sheets and tables repeat a text, how often it names a part, and
//! how many attributes an element has, have limits, asked before the reader
//! does the work. Each of these files would take all memory or hours.
use graphicle::detect::{
    DocumentLimits, docx_to_markdown, xlsx_extract_structure, xlsx_to_markdown,
};
use std::{fs, io::Write, path::PathBuf};

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PACKAGE: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

/// Links of a part: the id, the last part of the type and the target of each.
fn links(targets: &[(&str, &str, &str)]) -> String {
    let links: String = targets
        .iter()
        .map(|(id, kind, target)| {
            format!(r#"<Relationship Id="{id}" Type="{OFFICE}/{kind}" Target="{target}"/>"#)
        })
        .collect();
    format!(r#"<Relationships xmlns="{PACKAGE}">{links}</Relationships>"#)
}

/// The part that lists the sheets.
fn book(sheets: &str) -> String {
    format!(r#"<workbook xmlns="{MAIN}" xmlns:r="{OFFICE}"><sheets>{sheets}</sheets></workbook>"#)
}

fn sheet(before: &str, rows: &str) -> String {
    format!(r#"<worksheet xmlns="{MAIN}">{before}<sheetData>{rows}</sheetData></worksheet>"#)
}

/// A cell of text and one of a date.
const ROW: &str =
    r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" s="1"><v>45000</v></c></row>"#;

/// The parts of a workbook with one sheet, `S`.
fn workbook() -> Vec<(&'static str, String)> {
    vec![
        (
            "_rels/.rels",
            links(&[("r1", "officeDocument", "xl/workbook.xml")]),
        ),
        (
            "xl/workbook.xml",
            book(r#"<sheet name="S" sheetId="1" r:id="r1"/>"#),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            links(&[("r1", "worksheet", "worksheets/sheet1.xml")]),
        ),
        (
            "xl/worksheets/sheet1.xml",
            sheet(r#"<dimension ref="A1:C1"/>"#, ROW),
        ),
        (
            "xl/sharedStrings.xml",
            format!(r#"<sst xmlns="{MAIN}"><si><t>total</t></si></sst>"#),
        ),
        ("xl/styles.xml", styles("Calibri", "yyyy-mm-dd", 2)),
    ]
}
const READ: &str = "## Sheet: S\n| total | 2023-03-15 00:00:00 |  |\n| --- | --- | --- |";

/// Cell styles that all name one font and one number format.
fn styles(font: &str, format: &str, records: usize) -> String {
    let records = r#"<xf numFmtId="164" fontId="0" fillId="0" borderId="0"/>"#.repeat(records);
    format!(
        r#"<styleSheet xmlns="{MAIN}"><numFmts><numFmt numFmtId="164" formatCode="{format}"/></numFmts><fonts><font><sz val="11"/><name val="{font}"/></font></fonts><fills><fill><patternFill patternType="none"/></fill></fills><borders><border><left/><right/></border></borders><cellXfs>{records}</cellXfs></styleSheet>"#
    )
}

/// The archive of `parts`, a later part in the place of an earlier one of its
/// name; nothing is packed, so that no limit on that is met.
fn archive(parts: &[(&str, String)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (at, (name, content)) in parts.iter().enumerate() {
        if parts[at + 1..].iter().all(|(later, _)| later != name) {
            archive.start_file(*name, stored).unwrap();
            archive.write_all(content.as_bytes()).unwrap();
        }
    }
    archive.finish().unwrap().into_inner()
}

struct File(tempfile::TempDir);
impl File {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn with(&self, bytes: &[u8]) -> PathBuf {
        let path = self.0.path().join("a.xlsx");
        fs::write(&path, bytes).unwrap();
        path
    }
    /// The text of a workbook like [`workbook`] with these parts changed.
    fn text(&self, changed: &[(&'static str, String)]) -> String {
        let parts = [workbook(), changed.to_vec()].concat();
        xlsx_to_markdown(&self.with(&archive(&parts)), DocumentLimits::default())
    }
}

#[test]
fn ordinary_workbooks_are_read() {
    let file = File::new();
    assert_eq!(file.text(&[]), READ);
    // As many styles as Excel allows, with the longest names it allows.
    let most = styles(&"f".repeat(31), &"0".repeat(255), 65_490);
    let text = file.text(&[("xl/styles.xml", most)]);
    assert!(text.starts_with("## Sheet: S\n| total | "), "{text}");
    // Two sheets of one part.
    let sheets = r#"<sheet name="S" r:id="r1"/><sheet name="T" r:id="r1"/>"#;
    assert_eq!(
        file.text(&[("xl/workbook.xml", book(sheets))]),
        format!("{READ}\n{}", READ.replace(": S", ": T"))
    );
}

#[test]
fn a_long_text_that_many_styles_name_is_not_copied_to_each() {
    let file = File::new();
    let long = "x".repeat(400_000);
    for styles in [
        styles(&long, "yyyy-mm-dd", 65_000),
        styles("Calibri", &long, 65_000),
    ] {
        assert_eq!(file.text(&[("xl/styles.xml", styles.clone())]), "");
        // The reader takes the part in any letter case.
        let renamed = [workbook(), vec![("xl/Styles.XML", styles)]].concat();
        let renamed: Vec<_> = renamed
            .into_iter()
            .filter(|(name, _)| *name != "xl/styles.xml")
            .collect();
        let path = file.with(&archive(&renamed));
        assert_eq!(xlsx_to_markdown(&path, DocumentLimits::default()), "");
    }
}

#[test]
fn a_long_path_that_many_sheets_name_is_not_copied_to_each() {
    let file = File::new();
    let target = format!("worksheets/{}.xml", "x".repeat(1_000_000));
    let sheets = r#"<sheet name="S" r:id="r1"/>"#.repeat(20_000);
    let text = file.text(&[
        ("xl/workbook.xml", book(&sheets)),
        (
            "xl/_rels/workbook.xml.rels",
            links(&[("r1", "worksheet", &target)]),
        ),
    ]);
    assert_eq!(text, "");
}

#[test]
fn a_part_that_many_sheets_name_is_not_read_for_each() {
    let file = File::new();
    let sheets: String = (0..20_000)
        .map(|number| format!(r#"<sheet name="S{number}" r:id="r1"/>"#))
        .collect();
    let long = format!("<!-- {} -->", "x".repeat(4 << 20));
    let started = std::time::Instant::now();
    let text = file.text(&[
        ("xl/workbook.xml", book(&sheets)),
        (
            "xl/worksheets/sheet1.xml",
            sheet("", &format!("{ROW}{long}")),
        ),
    ]);
    assert_eq!(text, "");
    assert!(started.elapsed().as_secs() < 60);
}

/// The reader looks for an encrypted workbook in a compound file first. Its
/// table of sectors is as long as the file says, not as the file is.
#[test]
fn a_workbook_behind_a_compound_file_is_not_read() {
    const SECTORS: usize = 5_000;
    let mut start = vec![0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
    start.resize(24, 0);
    for number in [0x3e_u16, 4, 0xfffe, 12, 6, 0, 0, 0] {
        start.extend(number.to_le_bytes());
    }
    // One directory sector, one table sector, no small sectors; the list of
    // table sectors goes on in sector 1, and names that one each time.
    for number in [1_u32, 1, 0, 0, 4096, 0xffff_fffe, 0, 1, SECTORS as u32] {
        start.extend(number.to_le_bytes());
    }
    start.resize(2 * 4096, 0);
    for sector in 1..=SECTORS as u32 {
        start.extend(1_u32.to_le_bytes().repeat(1023));
        let next = if sector == SECTORS as u32 {
            0xffff_fffe
        } else {
            sector + 1
        };
        start.extend(next.to_le_bytes());
    }
    start.extend(archive(&workbook()));
    let file = File::new();
    let path = file.with(&start);
    assert_eq!(xlsx_to_markdown(&path, DocumentLimits::default()), "");
}

#[test]
fn a_long_header_that_many_columns_name_is_not_copied_to_each() {
    let file = File::new();
    let table = |columns: usize| {
        let cells = r#"<c t="s"><v>0</v></c>"#.repeat(columns);
        let text = "h".repeat(if columns > 9 { 1 << 20 } else { 5 });
        [
            workbook(),
            vec![
                ("xl/worksheets/sheet1.xml", sheet("", &format!(r#"<row r="1">{cells}</row>"#))),
                ("xl/worksheets/_rels/sheet1.xml.rels", links(&[("r1", "table", "../tables/table1.xml")])),
                (
                    "xl/tables/table1.xml",
                    format!(r#"<table xmlns="{MAIN}" id="1" name="T" displayName="T" ref="A1:XFD2"><tableColumns count="1"><tableColumn id="1" name="old"/></tableColumns></table>"#),
                ),
                ("xl/sharedStrings.xml", format!(r#"<sst xmlns="{MAIN}"><si><t>{text}</t></si></sst>"#)),
            ],
        ]
        .concat()
    };
    let read = |columns| {
        let path = file.with(&archive(&table(columns)));
        xlsx_extract_structure(&path, DocumentLimits::default())
    };
    let small = read(2);
    let labels: Vec<_> = small["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["a.xlsx", "S (sheet)", "T", "hhhhh"]);
    assert_eq!(small["edges"].as_array().unwrap().len(), 4);
    assert_eq!(read(16_384)["nodes"], serde_json::json!([]));
}

/// The parser compares each attribute of an element with those before it.
#[test]
fn a_document_with_an_element_of_many_attributes_is_not_read() {
    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let file = File::new();
    let read = |count: usize| {
        let attributes: String = (0..count).map(|n| format!(" a{n}=''")).collect();
        let text = format!(
            r#"<w:document xmlns:w="{W}"><w:body><w:p{attributes}><w:r><w:t>text</w:t></w:r></w:p></w:body></w:document>"#
        );
        let path = file.with(&archive(&[("word/document.xml", text)]));
        docx_to_markdown(&path, DocumentLimits::default())
    };
    assert_eq!(read(1_000), "text");
    assert_eq!(read(400_000), "");
}
