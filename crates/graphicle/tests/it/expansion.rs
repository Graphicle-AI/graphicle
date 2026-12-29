use axum::{
    Json, Router,
    extract::{Form, State},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use graphicle_runtime::{
    documents, model, oauth, permissions,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Write},
    sync::{Arc, Mutex},
};

/// Installs the edition under test before a fixture is built: nothing in this
/// Core test binary. An extension crate can re-run this suite from its own
/// test binary, whose root `edition_setup` installs its extensions (`crate::`
/// names the root of whichever test binary the suite is compiled into).
#[allow(dead_code)]
fn edition_setup() {}

fn fixture() -> (tempfile::TempDir, Store, String, String, String) {
    crate::edition_setup();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let workspace = store.create_workspace("Expansion test").unwrap();
    let ws = s(&workspace, "id").to_string();
    let token = s(&workspace, "capability").to_string();
    let repo = store
        .register(
            &ws,
            &token,
            &json!({"project_key":"expansion","name":"Expansion"}),
        )
        .unwrap();
    let project = s(&repo, "id").to_string();
    (dir, store, ws, token, project)
}
fn office(parts: &[(&str, &str)]) -> Vec<u8> {
    let parts: Vec<_> = parts
        .iter()
        .map(|(name, contents)| (*name, contents.as_bytes()))
        .collect();
    archive(&parts)
}
fn archive(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, contents) in parts {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
#[test]
fn docx_preserves_order_entities_and_omits_deleted_text() {
    let bytes = office(&[(
        "word/document.xml",
        "<w:document xmlns:w='w'><w:p><w:r><w:t>Mira &amp; Arun</w:t></w:r></w:p><w:del><w:r><w:delText>obsolete entrance</w:delText></w:r></w:del><w:p><w:r><w:t>Use the west entrance.</w:t></w:r></w:p></w:document>",
    )]);
    let result = documents::extract("plan.docx", &bytes).unwrap();
    let text = s(&result, "text");
    assert!(text.contains("Mira & Arun"));
    assert!(text.contains("west entrance"));
    assert!(!text.contains("obsolete"));
    assert_eq!(
        result["original_sha256"],
        graphicle_memory::text::sha256(&bytes)
    );
}
#[test]
fn pptx_uses_numeric_slide_order() {
    let bytes = office(&[
        ("ppt/slides/slide10.xml", "<p>tenth</p>"),
        ("ppt/slides/slide2.xml", "<p>second</p>"),
        ("ppt/slides/slide1.xml", "<p>first</p>"),
    ]);
    let result = documents::extract("deck.pptx", &bytes).unwrap();
    let text = s(&result, "text");
    assert!(text.find("first").unwrap() < text.find("second").unwrap());
    assert!(text.find("second").unwrap() < text.find("tenth").unwrap());
}
#[test]
fn rejects_external_entities_and_archive_traversal() {
    assert!(
        documents::xml_text(b"<!DOCTYPE x SYSTEM 'file:///etc/passwd'><x>&secret;</x>").is_err()
    );
    let bytes = office(&[("../word/document.xml", "<p>escape</p>")]);
    assert!(documents::extract("bad.docx", &bytes).is_err());
}
/// A sheet that a few bytes make huge is refused before it is laid out:
/// distant cells, in a part of any name and without addresses of their own,
/// and repeated cells and rows of an OpenDocument sheet.
#[test]
fn a_sheet_that_would_unfold_into_a_huge_table_is_refused() {
    let workbook = |target: &str, sheet: &str| {
        office(&[
            (
                "_rels/.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="One" sheetId="1" r:id="r1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                &format!(
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="/{target}"/></Relationships>"#
                ),
            ),
            (target, sheet),
            // Cells of several sheets, which say nothing about one of them.
            (
                "xl/calcChain.xml",
                r#"<calcChain><c r="A1048576" i="1"/><c r="XFD1" i="2"/></calcChain>"#,
            ),
        ])
    };
    let cells = "<c><v>1</v></c>".repeat(300);
    let small = format!(
        r#"<worksheet><sheetData><row r="1">{cells}</row><row r="600"><c r="A600"><v>7</v></c></row></sheetData></worksheet>"#
    );
    let huge = format!(
        r#"<worksheet><sheetData><row r="1">{cells}</row><row r="1048576"><c><v>7</v></c></row></sheetData></worksheet>"#
    );
    for target in [
        "xl/worksheets/sheet1.xml",
        "xl/elsewhere/data.bin",
        "content.xml",
    ] {
        let error = documents::extract("sheet.xlsx", &workbook(target, &huge)).unwrap_err();
        assert!(
            error.message.contains("coordinate limit"),
            "{target}: {error}"
        );
        let read = documents::extract("sheet.xlsx", &workbook(target, &small));
        assert!(
            read.as_ref()
                .is_ok_and(|read| s(read, "text").contains('7')),
            "{target}: {read:?}"
        );
    }
    // The library reads on where a strict reader stops.
    let broken = huge.replacen("<sheetData>", "</other><sheetData>", 1);
    let declared = format!("<!DOCTYPE worksheet>{huge}");
    for sheet in [&broken, &declared] {
        let error = documents::extract("sheet.xlsx", &workbook("xl/data.bin", sheet)).unwrap_err();
        assert!(error.message.contains("coordinate limit"), "{error}");
    }
    let open_document = |rows: &str| {
        office(&[
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
            (
                "META-INF/manifest.xml",
                r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/></manifest:manifest>"#,
            ),
            (
                "content.xml",
                &format!(
                    r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="One">{rows}</table:table></office:spreadsheet></office:body></office:document-content>"#
                ),
            ),
        ])
    };
    let filled = r#"<table:table-cell office:value-type="string"><text:p>quince</text:p></table:table-cell>"#;
    let tail = r#"<table:table-cell table:number-columns-repeated="16384"/>"#;
    // As a program writes an ordinary sheet: empty to the end each way.
    let ordinary = format!(
        r#"<table:table-row>{filled}{tail}</table:table-row><table:table-row table:number-rows-repeated="1048575">{tail}</table:table-row>"#
    );
    let read = documents::extract("sheet.ods", &open_document(&ordinary)).unwrap();
    assert!(s(&read, "text").contains("quince"), "{read}");
    let wide = format!(r#"<table:table-row>{tail}{filled}</table:table-row>"#).repeat(400);
    let deep = format!(
        r#"<table:table-row table:number-rows-repeated="1048576">{filled}{filled}{filled}{filled}{filled}</table:table-row>"#
    );
    for rows in [wide, deep] {
        let error = documents::extract("sheet.ods", &open_document(&rows)).unwrap_err();
        assert!(error.message.contains("cell limit"), "{error}");
    }
}
/// An `.xlsx` workbook of one sheet of that kind, `target` its part, with
/// `string` as its one shared string.
fn xlsx(kind: &str, target: &str, sheet: &str, string: &str) -> Vec<u8> {
    office(&[
        (
            "_rels/.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="One" sheetId="1" r:id="r1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            &format!(
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" Target="/{target}"/></Relationships>"#
            ),
        ),
        (
            "xl/sharedStrings.xml",
            &format!("<sst><si><t>{string}</t></si></sst>"),
        ),
        (target, sheet),
    ])
}
/// An `.xlsb` workbook of one sheet of numbers, in the order of its rows.
fn xlsb(cells: &[(u32, u32, f64)]) -> Vec<u8> {
    let cells: Vec<_> = cells.iter().map(|(r, c, v)| (*r, *c, Some(*v))).collect();
    xlsb_sheet([0; 4], &cells, &[])
}
/// An `.xlsb` workbook of one sheet that declares its size (first and last
/// row, first and last column), then holds these cells, those without a
/// number only styled, and last these rows without cells.
fn xlsb_sheet(size: [u32; 4], cells: &[(u32, u32, Option<f64>)], empty_rows: &[u32]) -> Vec<u8> {
    fn record(part: &mut Vec<u8>, kind: u16, data: &[u8]) {
        if kind < 0x80 {
            part.push(kind as u8);
        } else {
            part.extend([kind as u8 | 0x80, (kind >> 7) as u8]);
        }
        let mut length = data.len();
        while length > 0x7F {
            part.push(length as u8 | 0x80);
            length >>= 7;
        }
        part.push(length as u8);
        part.extend(data);
    }
    let wide = |text: &str| {
        let mut data = (text.len() as u32).to_le_bytes().to_vec();
        data.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        data
    };
    let mut book = Vec::new();
    record(&mut book, 0x83, &[]);
    record(&mut book, 0x8F, &[]);
    let named = [vec![0, 0, 0, 0, 1, 0, 0, 0], wide("rId1"), wide("One")].concat();
    record(&mut book, 0x9C, &named);
    record(&mut book, 0x90, &[]);
    record(&mut book, 0x9D, &[]);
    record(&mut book, 0x84, &[]);
    let mut sheet = Vec::new();
    record(&mut sheet, 0x81, &[]);
    record(&mut sheet, 0x94, &size.map(u32::to_le_bytes).concat());
    record(&mut sheet, 0x91, &[]);
    let row_header = |sheet: &mut Vec<u8>, row: u32| {
        let mut data = row.to_le_bytes().to_vec();
        data.resize(17, 0);
        record(sheet, 0x00, &data);
    };
    let mut current = None;
    for (row, column, value) in cells {
        if current != Some(*row) {
            current = Some(*row);
            row_header(&mut sheet, *row);
        }
        let mut data = column.to_le_bytes().to_vec();
        data.resize(8, 0);
        match value {
            Some(value) => {
                data.extend(value.to_le_bytes());
                record(&mut sheet, 0x05, &data);
            }
            None => record(&mut sheet, 0x01, &data),
        }
    }
    for row in empty_rows {
        row_header(&mut sheet, *row);
    }
    record(&mut sheet, 0x92, &[]);
    record(&mut sheet, 0x82, &[]);
    archive(&[
        (
            "_rels/.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.bin"/></Relationships>"#,
        ),
        ("xl/workbook.bin", &book),
        (
            "xl/_rels/workbook.bin.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.bin"/></Relationships>"#,
        ),
        ("xl/worksheets/sheet1.bin", &sheet),
    ])
}
/// An `.ods` spreadsheet with these tables, each with the parts that a
/// program writes before the rows.
fn ods(tables: &[&str]) -> Vec<u8> {
    let tables: String = tables
        .iter()
        .enumerate()
        .map(|(n, rows)| {
            format!(
                r#"<table:table table:name="Table {n}" table:style-name="ta1"><office:forms form:automatic-focus="false"/><table:table-column table:style-name="co1" table:number-columns-repeated="16384" table:default-cell-style-name="Default"/>{rows}</table:table>"#
            )
        })
        .collect();
    office(&[
        ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
        (
            "META-INF/manifest.xml",
            r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/></manifest:manifest>"#,
        ),
        (
            "content.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:calcext="urn:org:documentfoundation:names:experimental:calc:xmlns:calcext:1.0" xmlns:form="urn:oasis:names:tc:opendocument:xmlns:form:1.0"><office:body><office:spreadsheet><table:calculation-settings/>{tables}<table:named-expressions/></office:spreadsheet></office:body></office:document-content>"#
            ),
        ),
    ])
}
const ODS_ONE: &str = r#"<table:table-cell office:value-type="float" office:value="1" calcext:value-type="float"><text:p>1</text:p></table:table-cell>"#;
/// The rows with which a program ends a table: empty to the last of the sheet.
const ODS_END: &str = r#"<table:table-row table:style-name="ro1" table:number-rows-repeated="1000000"><table:table-cell table:number-columns-repeated="16384"/></table:table-row><table:table-row table:style-name="ro1"><table:table-cell table:number-columns-repeated="16384"/></table:table-row>"#;

/// Why a document is refused, or how its text begins when it is not.
fn refusal(name: &str, bytes: &[u8]) -> String {
    match documents::extract(name, bytes) {
        Ok(read) => format!("read: {:.60}", s(&read, "text")),
        Err(error) => error.message,
    }
}
/// The empty rows between filled ones, the cells that a row holds while it is
/// read, and the text of repeated cells all take room, in one table or in
/// many. The refusal names the limit before anything is laid out.
#[test]
fn an_open_document_table_counts_as_it_is_laid_out() {
    let far = format!(
        r#"<table:table-row><table:table-cell table:number-columns-repeated="16383"/>{ODS_ONE}</table:table-row>"#
    );
    let first = format!("<table:table-row>{ODS_ONE}</table:table-row>");
    let empty = |count: &str| {
        format!(
            r#"<table:table-row table:number-rows-repeated="{count}"><table:table-cell/></table:table-row>"#
        )
    };
    let gap = format!("{far}{}{first}", empty("6000"));
    // 7 rows of 16,384 cells, which one table may span.
    let some = format!("{far}{}{first}", empty("5"));
    let spelled = format!("{far}{}{first}", empty("&#54;&#x30;00"));
    // Nothing is filled, and the last cell alone takes no room.
    let held = r#"<table:table-row><table:table-cell table:number-columns-repeated="16383"/><table:table-cell/></table:table-row>"#.repeat(400);
    let text = format!(
        r#"<table:table-row><table:table-cell office:value-type="string" table:number-columns-repeated="16384"><text:p>{}</text:p></table:table-cell></table:table-row>"#,
        "quince ".repeat(10_000)
    );
    let formula = format!(
        r#"<table:table-row table:number-rows-repeated="9000"><table:table-cell table:formula="of:={}" office:value-type="float" office:value="1"/></table:table-row>"#,
        "1+".repeat(40_000)
    );
    let spaces = r#"<table:table-row><table:table-cell office:value-type="string"><text:p>a<text:s text:c="2147483647"/></text:p></table:table-cell></table:table-row>"#.to_string();
    // A table within a cell is part of the cell, and ends nothing.
    let nested = format!(
        r#"{far}<table:table-row><table:table-cell><table:table table:name="In"></table:table></table:table-cell></table:table-row>{}{first}"#,
        empty("6000")
    );
    let many = vec![some.as_str(); 44];
    let mut wrong = Vec::new();
    for (what, tables) in [
        ("gap", vec![gap.as_str()]),
        ("many tables", many),
        ("spelled count", vec![spelled.as_str()]),
        ("held cells", vec![held.as_str()]),
        ("repeated text", vec![text.as_str()]),
        ("repeated formula", vec![formula.as_str()]),
        ("spaces", vec![spaces.as_str()]),
        ("nested", vec![nested.as_str()]),
    ] {
        let answer = refusal("sheet.ods", &ods(&tables));
        if !answer.contains("unfold into more than 5,000,000") {
            wrong.push((what, answer));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let read = documents::extract("sheet.ods", &ods(&[&some])).unwrap();
    assert_eq!(s(&read, "text").lines().count(), 2 + 7, "{read:.200}");
}
/// A sheet is measured by the cells that the reader finds in it, whatever the
/// name of its part, what stands before its first element, and what stands
/// before the archive itself.
#[test]
fn a_sheet_is_measured_by_the_cells_the_reader_finds() {
    let far = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c></row><row r="6000"><c r="XFD6000"><v>1</v></c></row></sheetData></worksheet>"#;
    let sheets = [
        ("xl/data.bin", format!("x{far}")),
        ("xl/data.bin", format!("\u{feff}{far}")),
        ("xl/data.bin", format!("\u{1}\u{2}x<!-- a -->{far}")),
        ("xl/worksheets/sheet1.xml", far.to_string()),
        ("XL/Worksheets/Sheet1.XML", far.to_string()),
    ];
    let mut wrong = Vec::new();
    for (target, sheet) in &sheets {
        let bytes = xlsx("worksheet", target, sheet, "");
        for bytes in [[b"before".as_slice(), &bytes].concat(), bytes] {
            let answer = refusal("sheet.xlsx", &bytes);
            if !answer.contains("coordinate limit") {
                wrong.push((*target, bytes.starts_with(b"PK"), answer));
            }
        }
    }
    let answer = refusal("sheet.xlsb", &xlsb(&[(0, 0, 1.0), (5_999, 16_383, 1.0)]));
    if !answer.contains("coordinate limit") {
        wrong.push(("sheet.xlsb", true, answer));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // One cell given many times, which the range would hold once.
    let twice = r#"<c r="A1"><v>1</v></c>"#.repeat(200_001);
    let sheet =
        format!(r#"<worksheet><sheetData><row r="1">{twice}</row></sheetData></worksheet>"#);
    let bytes = xlsx("worksheet", "xl/worksheets/sheet1.xml", &sheet, "");
    let error = documents::extract("sheet.xlsx", &bytes).unwrap_err();
    assert!(error.message.contains("coordinate limit"), "{error}");
    let gap = format!(
        r#"<table:table-row><table:table-cell table:number-columns-repeated="16383"/>{ODS_ONE}</table:table-row><table:table-row table:number-rows-repeated="6000"><table:table-cell/></table:table-row><table:table-row>{ODS_ONE}</table:table-row>"#
    );
    let bytes = [b"before".as_slice(), &ods(&[&gap])].concat();
    let error = documents::extract("sheet.ods", &bytes).unwrap_err();
    assert!(error.message.contains("unfold"), "{error}");
}
/// `.xlsx` and `.xlsb` follow one rule: the cells from the first filled one to
/// the last count. A size the sheet declares, cells that hold only a style and
/// rows without cells do not, however far they reach.
#[test]
fn a_sheet_is_measured_by_its_filled_cells_in_both_formats() {
    let xml = |size: &str, rows: &str| {
        let sheet = format!(
            r#"<worksheet><dimension ref="{size}"/><sheetData>{rows}</sheetData></worksheet>"#
        );
        xlsx("worksheet", "xl/worksheets/sheet1.xml", &sheet, "")
    };
    let one = r#"<row r="1"><c r="A1"><v>7</v></c></row>"#;
    let whole = [0, 1_048_575, 0, 16_383];
    let filled = (0, 0, Some(7.0));
    let mut wrong = Vec::new();
    for (what, sheet, binary) in [
        (
            "declared size",
            xml("A1:XFD1048576", one),
            xlsb_sheet(whole, &[filled], &[]),
        ),
        (
            "styled cells",
            xml(
                "A1",
                &format!(r#"{one}<row r="6000"><c r="XFD6000" s="0"/></row>"#),
            ),
            xlsb_sheet([0; 4], &[filled, (5_999, 16_383, None)], &[]),
        ),
        (
            "rows without cells",
            xml(
                "A1",
                r#"<row r="1"><c r="A1"><v>7</v></c><c r="C1"><v>7</v></c></row><row r="1048576"/>"#,
            ),
            xlsb_sheet([0; 4], &[filled, (0, 2, Some(7.0))], &[1_048_575]),
        ),
    ] {
        for (name, bytes) in [("sheet.xlsx", sheet), ("sheet.xlsb", binary)] {
            let answer = refusal(name, &bytes);
            if !(answer.starts_with("read: ") && answer.contains('7')) {
                wrong.push((what, name, answer));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let far = xml(
        "A1",
        &format!(r#"{one}<row r="6000"><c r="XFD6000"><v>7</v></c></row>"#),
    );
    let far_binary = xlsb_sheet([0; 4], &[filled, (5_999, 16_383, Some(7.0))], &[]);
    for (name, bytes) in [("sheet.xlsx", far), ("sheet.xlsb", far_binary)] {
        let answer = refusal(name, &bytes);
        assert!(answer.contains("coordinate limit"), "{name}: {answer}");
    }
}
/// The sheets and tables that `documents_reject_sparse_row_and_ods_repeats...`
/// (tests/db_hardening.rs) gives as archives without a workbook, here in whole
/// workbooks: what is refused is refused for its size, and a sheet whose rows
/// are only far apart or empty is read.
#[test]
fn whole_workbooks_with_sparse_rows_are_judged_by_their_size() {
    let sheet = |rows: &str| {
        let sheet = format!("<worksheet><sheetData>{rows}</sheetData></worksheet>");
        xlsx("worksheet", "xl/worksheets/sheet1.xml", &sheet, "")
    };
    let cells = |count: usize| "<c><v>1</v></c>".repeat(count);
    for (what, rows) in [
        ("empty row", r#"<row r="500000"/>"#.to_string()),
        (
            "cells without a place",
            format!(r#"<row r="199999">{}</row>"#, cells(100)),
        ),
        (
            "rows without a place",
            format!("{}<row>{}</row>", "<row/>".repeat(100_000), cells(10)),
        ),
    ] {
        let answer = refusal("sheet.xlsx", &sheet(&rows));
        assert!(answer.starts_with("read: "), "{what}: {answer}");
    }
    // The same rows with one cell in the first: the span is what counts.
    let far = format!(
        r#"<row r="1"><c r="A1"><v>1</v></c></row><row r="199999">{}</row>"#,
        cells(100)
    );
    let answer = refusal("sheet.xlsx", &sheet(&far));
    assert!(answer.contains("coordinate limit"), "{answer}");
    let rows = format!(
        r#"<table:table-row table:number-rows-repeated="300000">{ODS_ONE}</table:table-row>"#
    );
    let answer = refusal("sheet.ods", &ods(&[&rows]));
    assert!(
        answer.contains("Spreadsheet cell limit reached"),
        "{answer}"
    );
    let columns = format!(
        r#"<table:table-row><table:table-cell table:number-columns-repeated="500000"/>{ODS_ONE}</table:table-row>"#
    );
    // A row keeps 16,384 columns: the cell after them is dropped, and the
    // sheet is small.
    let answer = refusal("sheet.ods", &ods(&[&columns]));
    assert!(answer.starts_with("read: "), "{answer}");
}
/// A string that many cells share is written once for each until the text is
/// too long, and is not copied into all of them first.
#[test]
fn a_shared_string_is_not_copied_into_every_cell_that_shows_it() {
    let row = format!("<row>{}</row>", r#"<c t="s"><v>0</v></c>"#.repeat(100));
    let sheet = format!(
        "<worksheet><sheetData>{}</sheetData></worksheet>",
        row.repeat(100)
    );
    let bytes = xlsx(
        "worksheet",
        "xl/worksheets/sheet1.xml",
        &sheet,
        &"quince ".repeat(150_000),
    );
    let (code, _, error) = converted("shared.xlsx", &bytes, 256);
    assert_eq!(code, Some(1), "{error}");
    assert!(error.contains("spreadsheet text exceeds 8 MiB"), "{error}");
}
/// The largest sheet that is read spans 200,000 cells, in every format, and
/// takes little memory; one row more is refused.
#[test]
fn a_sheet_of_two_hundred_thousand_cells_is_read_in_every_format() {
    let value = |row: u32, column: u32| f64::from(row * 10 + column);
    let sheet = |rows: u32, format: &str| {
        let cells = (0..rows).flat_map(|row| (0..10).map(move |column| (row, column)));
        match format {
            "xls" => {
                let cells: Vec<_> = cells
                    .map(|(row, column)| (row as u16, column as u16, Some(value(row, column))))
                    .collect();
                xls(&[], &cells)
            }
            "xlsb" => {
                let cells: Vec<_> = cells
                    .map(|(row, column)| (row, column, value(row, column)))
                    .collect();
                xlsb(&cells)
            }
            "ods" => {
                let mut table = String::new();
                for row in 0..rows {
                    table.push_str(r#"<table:table-row table:style-name="ro1">"#);
                    for column in 0..10 {
                        let value = value(row, column);
                        table.push_str(&format!(
                            r#"<table:table-cell office:value-type="float" office:value="{value}" calcext:value-type="float"><text:p>{value}</text:p></table:table-cell>"#
                        ));
                    }
                    table.push_str(
                        r#"<table:table-cell table:number-columns-repeated="16374"/></table:table-row>"#,
                    );
                }
                table.push_str(ODS_END);
                ods(&[&table])
            }
            _ => {
                let mut table = String::from("<worksheet><sheetData>");
                for row in 0..rows {
                    table.push_str(&format!(r#"<row r="{}">"#, row + 1));
                    for column in 0..10u8 {
                        table.push_str(&format!(
                            r#"<c r="{}{}"><v>{}</v></c>"#,
                            char::from(b'A' + column),
                            row + 1,
                            value(row, column.into())
                        ));
                    }
                    table.push_str("</row>");
                }
                table.push_str("</sheetData></worksheet>");
                xlsx("worksheet", "xl/worksheets/sheet1.xml", &table, "")
            }
        }
    };
    for format in ["xlsx", "xlsb", "xls", "ods"] {
        let name = format!("large.{format}");
        let (code, output, error) = converted(&name, &sheet(20_000, format), 512);
        assert_eq!(code, Some(0), "{format}: {error}");
        let parsed: Value = serde_json::from_str(&output).unwrap();
        let lines: Vec<&str> = s(&parsed, "text").lines().skip(2).collect();
        assert_eq!(lines.len(), 20_000, "{format}");
        assert_eq!(
            lines[19_999],
            (199_990..200_000)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\t"),
            "{format}"
        );
        let error = documents::extract(&name, &sheet(20_001, format)).unwrap_err();
        assert!(error.message.contains("limit reached"), "{format}: {error}");
    }
}
/// A few cells far from the others, a sheet that begins far down, and cells
/// that only have a format are ordinary, and so is a sheet without cells.
#[test]
fn a_sheet_with_a_few_distant_cells_is_read() {
    let read = |name: &str, bytes: &[u8]| {
        let read = documents::extract(name, bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        s(&read, "text").to_string()
    };
    let part = "xl/worksheets/sheet1.xml";
    let sheet = r#"<worksheet><dimension ref="A1:XFD1048576"/><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="XFD1" s="1"/></row><row r="7600"><c r="Z7600"><v>2</v></c></row><row r="1048576"><c r="A1048576" s="1"/></row></sheetData></worksheet>"#;
    let text = read("far.xlsx", &xlsx("worksheet", part, sheet, ""));
    assert_eq!(text.lines().count(), 2 + 7_600);
    assert!(text.ends_with(&format!("{}2\n", "\t".repeat(25))));
    let sheet = r#"<worksheet><sheetData><row r="1048575"><c r="XFC1048575"><v>1</v></c></row><row r="1048576"><c r="XFD1048576"><v>2</v></c></row></sheetData></worksheet>"#;
    assert_eq!(
        read("end.xlsx", &xlsx("worksheet", part, sheet, "")),
        "\n[Sheet: One]\n1\t\n\t2\n"
    );
    let chart = "<chartsheet><drawing/></chartsheet>";
    assert_eq!(
        read(
            "chart.xlsx",
            &xlsx("chartsheet", "xl/chartsheets/sheet1.xml", chart, "")
        ),
        "\n[Sheet: One]\n"
    );
    // The library does not decode UTF-16: refused, not read as empty.
    let sheet: String =
        r#"<worksheet><sheetData><row><c><v>1</v></c></row></sheetData></worksheet>"#
            .chars()
            .flat_map(|c| [c, '\0'])
            .collect();
    let bytes = xlsx("worksheet", part, &sheet, "");
    let error = documents::extract("wide.xlsx", &bytes).unwrap_err();
    assert!(error.message.contains("unreadable"), "{error}");
    let error = documents::extract("page.xls", b"<table><tr><td>1</td></tr></table>").unwrap_err();
    assert_eq!(error.message, "Invalid spreadsheet");
    let cells = [(3, 2, 1.0), (7_602, 27, 2.0)];
    let text = read("far.xlsb", &xlsb(&cells));
    assert_eq!(text.lines().count(), 2 + 7_600);
    let cells = [(3, 2, Some(1.0)), (7_602, 27, Some(2.0))];
    let text = read("far.xls", &xls(&[], &cells));
    assert_eq!(text.lines().count(), 2 + 7_600);
    // The rows and cells as LibreOffice Calc writes them.
    let table = format!(
        r#"<table:table-row table:style-name="ro1"><table:table-cell office:value-type="string" calcext:value-type="string"><text:p>Fruit &amp; <text:span text:style-name="T1">nuts</text:span></text:p><text:p>two<text:s text:c="3"/>lines</text:p></table:table-cell><table:table-cell table:style-name="ce1" table:number-columns-repeated="3"/><table:table-cell table:number-columns-repeated="16380"/></table:table-row><table:table-row table:style-name="ro1" table:number-rows-repeated="7598"><table:table-cell table:number-columns-repeated="16384"/></table:table-row><table:table-row table:style-name="ro1"><table:table-cell table:number-columns-repeated="24"/><table:table-cell table:number-columns-repeated="2" table:formula="of:=[.A1]" office:value-type="float" office:value="2" calcext:value-type="float"><text:p>2</text:p></table:table-cell><table:table-cell table:number-columns-repeated="16358"/></table:table-row>{ODS_END}"#
    );
    let text = read("far.ods", &ods(&[&table, ODS_END, &table]));
    let sheet = format!(
        "Fruit & nuts\ntwo   lines{}\n{}{}2\t2\n",
        "\t".repeat(25),
        format!("{}\n", "\t".repeat(25)).repeat(7_598),
        "\t".repeat(24)
    );
    assert_eq!(
        text,
        format!("\n[Sheet: Table 0]\n{sheet}\n[Sheet: Table 1]\n\n[Sheet: Table 2]\n{sheet}")
    );
}
/// What the conversion process gives for a document when it may take that many
/// mebibytes of memory: its exit code, its output and its error text.
fn converted(name: &str, bytes: &[u8], mebibytes: u64) -> (Option<i32>, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_graphicle"));
    command
        .arg("document-worker")
        .arg(&path)
        .env(
            "GRAPHICLE_DOCUMENT_WORKER_MEMORY",
            (mebibytes << 20).to_string(),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = crate::fork_guard::spawn(&mut command)
        .unwrap()
        .wait_with_output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}
/// An `.xls` workbook of one sheet: `strings` in its first row, then the
/// `cells`, a cell with `None` showing the first string.
fn xls(strings: &[&str], cells: &[(u16, u16, Option<f64>)]) -> Vec<u8> {
    fn record(stream: &mut Vec<u8>, kind: u16, data: &[u8]) {
        stream.extend(kind.to_le_bytes());
        stream.extend((data.len() as u16).to_le_bytes());
        stream.extend(data);
    }
    fn begin(stream: &mut Vec<u8>, kind: u16) {
        let mut data = [0u8; 16];
        data[..2].copy_from_slice(&0x0600u16.to_le_bytes());
        data[2..4].copy_from_slice(&kind.to_le_bytes());
        record(stream, 0x0809, &data);
    }
    let mut stream = Vec::new();
    begin(&mut stream, 0x0005);
    // The sheet's name, after the place where the sheet begins.
    let place = stream.len() + 4;
    record(&mut stream, 0x0085, b"\0\0\0\0\0\0\x03\0One");
    let count = (strings.len() as u32).to_le_bytes();
    let mut table = [count, count].concat();
    for string in strings {
        table.extend((string.len() as u16).to_le_bytes());
        table.push(0);
        table.extend(string.as_bytes());
    }
    record(&mut stream, 0x00FC, &table);
    record(&mut stream, 0x000A, &[]);
    let sheet = (stream.len() as u32).to_le_bytes();
    stream[place..place + 4].copy_from_slice(&sheet);
    begin(&mut stream, 0x0010);
    let mut label = |row: u16, column: u16, string: u32| {
        let mut data = [row, column, 0].map(u16::to_le_bytes).concat();
        data.extend(string.to_le_bytes());
        record(&mut stream, 0x00FD, &data);
    };
    for column in 0..strings.len() {
        label(0, column as u16, column as u32);
    }
    for (row, column, _) in cells.iter().filter(|(_, _, value)| value.is_none()) {
        label(*row, *column, 0);
    }
    for (row, column, value) in cells {
        if let Some(value) = value {
            let mut data = [*row, *column, 0].map(u16::to_le_bytes).concat();
            data.extend(value.to_le_bytes());
            record(&mut stream, 0x0203, &data);
        }
    }
    record(&mut stream, 0x000A, &[]);
    compound_file(stream)
}
/// A compound file whose one stream is `Workbook`.
fn compound_file(mut stream: Vec<u8>) -> Vec<u8> {
    const FREE: u32 = 0xFFFF_FFFF;
    const END: u32 = 0xFFFF_FFFE;
    const TABLE: u32 = 0xFFFF_FFFD;
    // A shorter stream has another place in the file.
    stream.resize(stream.len().max(4096).next_multiple_of(512), 0);
    let sectors = stream.len() / 512;
    let tables = (1..).find(|n| n * 128 > n + sectors).unwrap();
    // The allocation tables, the directory, the stream.
    let mut next = vec![TABLE; tables];
    next.push(END);
    next.extend((1..sectors).map(|n| (tables + 1 + n) as u32));
    next.push(END);
    next.resize(tables * 128, FREE);
    let mut file = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1".to_vec();
    file.resize(24, 0);
    for number in [0x3E, 3, 0xFFFE, 9, 6, 0, 0, 0] {
        file.extend(u16::to_le_bytes(number));
    }
    let tables = tables as u32;
    for number in [0, tables, tables, 0, 4096, END, 0, END, 0] {
        file.extend(u32::to_le_bytes(number));
    }
    for n in 0..109 {
        file.extend(if n < tables { n } else { FREE }.to_le_bytes());
    }
    file.extend(next.iter().flat_map(|entry| entry.to_le_bytes()));
    for (name, kind, child, start, size) in [
        ("Root Entry", 5, 1, END, 0),
        ("Workbook", 2, FREE, tables + 1, stream.len() as u32),
        ("", 0, FREE, 0, 0),
        ("", 0, FREE, 0, 0),
    ] {
        let mut entry: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let length = if name.is_empty() { 0 } else { entry.len() + 2 };
        entry.resize(64, 0);
        entry.extend((length as u16).to_le_bytes());
        entry.extend([kind, 1]);
        for number in [FREE, FREE, child] {
            entry.extend(number.to_le_bytes());
        }
        entry.resize(116, 0);
        entry.extend(start.to_le_bytes());
        entry.extend(size.to_le_bytes());
        entry.resize(128, 0);
        file.extend(entry);
    }
    file.extend(stream);
    file
}
/// An `.xls` workbook lays out its sheets, and copies a string into each cell
/// that shows it, while it is opened, and an `.xlsx` workbook copies a font
/// into each format that names it. The conversion process ends itself when
/// that takes more memory than it may, on every system.
#[test]
fn a_document_that_takes_too_much_memory_ends_the_conversion_process() {
    let small = xls(
        &["quince", "medlar"],
        &[(1, 0, Some(1.5)), (2, 1, Some(2.0)), (2, 0, None)],
    );
    let (code, output, error) = converted("small.xls", &small, 256);
    assert_eq!(code, Some(0), "{error}");
    let parsed: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(
        s(&parsed, "text"),
        "\n[Sheet: One]\nquince\tmedlar\n1.5\t\nquince\t2\n"
    );
    let far = xls(&[], &[(0, 0, Some(1.0)), (65_535, 1_499, Some(1.0))]);
    let long = "quince ".repeat(9_000);
    let shown: Vec<_> = (1..60_000).map(|row| (row, 0, None)).collect();
    let copied = xls(&[&long], &shown);
    let styled = archive(&[
        (
            "_rels/.rels",
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/styles.xml",
            format!(
                r#"<styleSheet><fonts><font><name val="{long}"/></font></fonts><cellXfs>{}</cellXfs></styleSheet>"#,
                r#"<xf fontId="0"/>"#.repeat(60_000)
            )
            .as_bytes(),
        ),
    ]);
    for (name, bytes) in [
        ("far.xls", far),
        ("copied.xls", copied),
        ("styled.xlsx", styled),
    ] {
        assert!(bytes.len() < 2 << 20);
        let (code, output, error) = converted(name, &bytes, 256);
        assert_eq!(code, Some(79), "{name}: {output:.200} {error}");
    }
}
/// A sync goes on past such a document and says why it is left out.
#[test]
fn a_sync_leaves_out_a_document_that_takes_too_much_memory() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (home, data, folder) = (base.join("home"), base.join("data"), base.join("project"));
    for path in [&home, &data, &folder] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(folder.join("note.txt"), "Use the west entrance.\n").unwrap();
    std::fs::write(
        folder.join("far.xls"),
        xls(&[], &[(0, 0, Some(1.0)), (65_535, 1_499, Some(1.0))]),
    )
    .unwrap();
    std::fs::write(folder.join("near.xls"), xls(&["quince"], &[])).unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_graphicle"));
    crate::child_env::home(&mut command, &home)
        .current_dir(&folder)
        .arg("--data-dir")
        .arg(&data)
        .args(["sync", ".", "--no-graph"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = crate::fork_guard::spawn(&mut command)
        .unwrap()
        .wait_with_output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
    let synced: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(synced["files"], 2, "{synced}");
    // Linux refuses the memory itself, before the process can name it.
    let reason = if cfg!(target_os = "linux") {
        "Document conversion failed or exceeded its resource limits"
    } else {
        "The document needs more than 1 GiB of memory to convert"
    };
    assert_eq!(
        synced["skipped"],
        json!([{"path":"far.xls","reason":format!("Document not converted: {reason}")}]),
        "{synced}"
    );
}
#[test]
fn binary_original_follows_permissions_and_cascade_deletion() {
    let (_dir, store, ws, token, project) = fixture();
    let connector=store.connector_add(&ws,&token,&json!({"repository_id":project,"kind":"jsonl","name":"Documents","config":{"acl":{"workspace_readers":false,"credentials":[]}}})).unwrap();
    let bytes = office(&[(
        "word/document.xml",
        "<document><p>Use the west entrance.</p></document>",
    )]);
    let result=store.import_binary(&ws,&token,&json!({"repository_id":project,"connector_id":connector["id"],"name":"plan.docx","base64":STANDARD.encode(&bytes)})).unwrap();
    let original = store
        .original_document(
            &ws,
            &token,
            &json!({"repository_id":project,"source_id":result["source_id"]}),
        )
        .unwrap();
    assert_eq!(STANDARD.decode(s(&original, "base64")).unwrap(), bytes);
    let reader = store
        .grant(&ws, &token, &json!({"role":"reader","label":"Reader"}))
        .unwrap();
    assert!(
        store
            .original_document(
                &ws,
                s(&reader, "capability"),
                &json!({"repository_id":project,"source_id":result["source_id"]})
            )
            .is_err()
    );
    store
        .maintain(
            &ws,
            &token,
            "connector.delete",
            &json!({"repository_id":project,"connector_id":connector["id"]}),
        )
        .unwrap();
    let remaining: i64 = store
        .connect()
        .unwrap()
        .query_row("SELECT count(*) FROM am_original_documents", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 0);
}
#[test]
fn secrets_are_encrypted_and_workspace_bound() {
    let (_dir, store, ws, token, project) = fixture();
    let secret = store
        .put_credential(
            &ws,
            &token,
            &json!({"name":"test-source","value":"TEST-ONLY-credential-12345"}),
        )
        .unwrap();
    let ciphertext: Vec<u8> = store
        .connect()
        .unwrap()
        .query_row(
            "SELECT ciphertext FROM am_secrets WHERE id=?",
            [s(&secret, "id")],
            |r| r.get(0),
        )
        .unwrap();
    let needle = b"TEST-ONLY-credential-12345";
    assert!(!ciphertext.windows(needle.len()).any(|w| w == needle));
    let other = store.create_workspace("Another workspace").unwrap();
    let repo = store
        .register(
            s(&other, "id"),
            s(&other, "capability"),
            &json!({"project_key":"other","name":"Other"}),
        )
        .unwrap();
    let config =
        json!({"repository":"org/repo","acl":{"workspace_readers":false,"credentials":[]}});
    assert!(store.connector_add(s(&other,"id"),s(&other,"capability"),&json!({"repository_id":repo["id"],"name":"wrong workspace","kind":"github","config":config,"credential_ref":secret["credential_ref"]})).is_err());
    let c=store.connector_add(&ws,&token,&json!({"repository_id":project,"name":"source","kind":"github","config":config,"credential_ref":secret["credential_ref"]})).unwrap();
    store.remove_credential(&ws, &token, &secret).unwrap();
    assert_eq!(
        store
            .connector_list(&ws, &token, &json!({"repository_id":project}))
            .unwrap()["connectors"][0]["id"],
        c["id"]
    );
    assert_eq!(
        store
            .connector_list(&ws, &token, &json!({"repository_id":project}))
            .unwrap()["connectors"][0]["state"],
        "paused"
    );
}
#[test]
fn provider_membership_expiry_and_revocation_change_recall() {
    let (_dir, store, ws, token, project) = fixture();
    let reader = store
        .grant(&ws, &token, &json!({"role":"reader","label":"Teammate"}))
        .unwrap();
    // A verified mapping, as the commercial edition's provider.identity.map records it.
    store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO am_provider_identities VALUES(?,?,?,?,?)",
            graphicle_runtime::params![
                ws,
                "slack",
                "U123",
                s(&reader, "id"),
                graphicle_runtime::now()
            ],
        )
        .unwrap();
    store.authorized(&ws,s(&reader,"capability"),"read",|db,p|{
        let current=json!({"complete":true,"checked_at":graphicle_runtime::now(),"principals":[{"type":"user","id":"U123"}]});assert!(permissions::allows(db,&ws,"slack",&current,p,300)?);
        assert!(!permissions::allows(db,&ws,"slack",&json!({"complete":true,"checked_at":graphicle_runtime::now(),"principals":[]}),p,300)?);
        assert!(!permissions::allows(db,&ws,"slack",&json!({"complete":true,"checked_at":"2000-01-01T00:00:00Z","principals":[{"type":"user","id":"U123"}]}),p,300)?);
        Ok(())
    }).unwrap();
    let _ = project;
}
#[derive(Clone, Default)]
struct AuthState(Arc<Mutex<Vec<Value>>>);
async fn exchange(
    State(state): State<AuthState>,
    Form(form): Form<std::collections::BTreeMap<String, String>>,
) -> Json<Value> {
    state.0.lock().unwrap().push(json!(form));
    Json(
        json!({"access_token":"test-provider-access","refresh_token":"test-provider-refresh","expires_in":3600,"scope":"read"}),
    )
}
async fn identity() -> Json<Value> {
    Json(json!({"id":123,"login":"fixture-user"}))
}
#[tokio::test]
async fn oauth_pkce_roundtrip_and_replay_rejection() {
    let (_dir, store, ws, token, _project) = fixture();
    let state = AuthState::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/token", post(exchange))
        .route("/user", get(identity))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    oauth::configure(&store,&ws,&token,&json!({"provider":"github","config":{"client_id":"test-client","client_secret_ref":null,"authorization_url":format!("{base}/authorize"),"token_url":format!("{base}/token"),"identity_url":format!("{base}/user"),"scopes":["read"],"pkce":true}})).unwrap();
    let started = oauth::start(
        &store,
        &ws,
        &token,
        "github",
        &format!("{base}/oauth/callback/github"),
    )
    .unwrap();
    let url = url::Url::parse(s(&started, "authorization_url")).unwrap();
    let params: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    let result = oauth::callback(
        &store,
        &model::client().unwrap(),
        "github",
        &params["state"],
        "test-code",
    )
    .await
    .unwrap();
    assert_eq!(result["connected"], true);
    assert!(
        oauth::callback(
            &store,
            &model::client().unwrap(),
            "github",
            &params["state"],
            "test-code"
        )
        .await
        .is_err()
    );
    let requests = state.0.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["code"], "test-code");
    use sha2::{Digest, Sha256};
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(s(&requests[0], "code_verifier").as_bytes()));
    assert_eq!(challenge, params["code_challenge"]);
    drop(requests);
    oauth::disconnect(&store, &ws, &token, s(&result, "account_id")).unwrap();
    assert!(
        oauth::status(&store, &ws, &token).unwrap()["accounts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    server.abort();
}
/// A provider on loopback, configured as the workspace's GitHub connection.
async fn provider(
    store: &Store,
    ws: &str,
    token: &str,
) -> (AuthState, tokio::task::JoinHandle<()>, String) {
    let state = AuthState::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/token", post(exchange))
        .route("/user", get(identity))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    oauth::configure(store,ws,token,&json!({"provider":"github","config":{"client_id":"test-client","client_secret_ref":null,"authorization_url":format!("{base}/authorize"),"token_url":format!("{base}/token"),"identity_url":format!("{base}/user"),"scopes":["read"],"pkce":true}})).unwrap();
    (state, server, base)
}
fn state_of(started: &Value) -> String {
    url::Url::parse(s(started, "authorization_url"))
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1
        .into_owned()
}
#[tokio::test]
async fn a_full_credential_store_still_takes_a_renewed_token() {
    let (_dir, store, ws, token, _project) = fixture();
    let (state, server, base) = provider(&store, &ws, &token).await;
    let client = model::client().unwrap();
    let redirect = format!("{base}/oauth/callback/github");
    let started = oauth::start(&store, &ws, &token, "github", &redirect).unwrap();
    let connected = oauth::callback(&store, &client, "github", &state_of(&started), "code")
        .await
        .unwrap();
    let account = s(&connected, "account_id");
    let put = |n: usize| {
        store.put_credential(
            &ws,
            &token,
            &json!({"name":format!("filler-{n}"),"value":"TEST-ONLY"}),
        )
    };
    let refused = (0..300).find_map(|n| put(n).err());
    assert!(refused.is_some(), "the workspace has a credential limit");
    let stored = || {
        store
            .connect()
            .unwrap()
            .query_row(
                "SELECT token_secret,refresh_secret FROM am_oauth_accounts WHERE id=?",
                [account],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .unwrap()
    };
    let before = stored();
    // Twice: renewing takes no place, so it does not fill the store either.
    for _ in 0..2 {
        oauth::refresh(&store, &client, &ws, &token, account)
            .await
            .unwrap();
    }
    let after = stored();
    assert!(before.0 != after.0 && before.1 != after.1);
    assert_eq!(state.0.lock().unwrap().len(), 3);
    assert!(put(300).is_err(), "the limit still holds");
    server.abort();
}
#[tokio::test]
async fn two_connections_opened_in_one_browser_both_complete() {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    use tower::ServiceExt;
    let (_dir, store, ws, token, _project) = fixture();
    let (_state, server, _base) = provider(&store, &ws, &token).await;
    let router = graphicle_runtime::api::router(
        graphicle_runtime::api::App::new(
            store.clone(),
            model::Config::default(),
            vec!["localhost".into()],
        )
        .unwrap(),
    );
    // The browser's one cookie, and the state of each connection it opened.
    let mut held = String::new();
    let mut states = vec![];
    for _ in 0..2 {
        let request = Request::post(format!("/api/workspaces/{ws}/oauth/start"))
            .header(header::HOST, "localhost")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, held.clone())
            .body(Body::from(json!({"provider":"github"}).to_string()))
            .unwrap();
        let reply = router.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(
            cookie.split("; ").any(|part| part == "Path=/"),
            "the next start sees it: {cookie}"
        );
        held = cookie.split(';').next().unwrap().to_owned();
        let body = to_bytes(reply.into_body(), 8192).await.unwrap();
        states.push(state_of(&serde_json::from_slice(&body).unwrap()));
    }
    for state in &states {
        let request = Request::get(format!("/oauth/callback/github?state={state}&code=c"))
            .header(header::HOST, "localhost")
            .header(header::COOKIE, held.clone())
            .body(Body::empty())
            .unwrap();
        let reply = router.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        assert!(
            !reply.headers().contains_key(header::SET_COOKIE),
            "the other connection still needs the cookie"
        );
    }
    server.abort();
}
#[test]
fn expanded_grammars_find_real_java_and_go_definitions() {
    let java = graphicle_memory::structure::analyze(
        "Service.java",
        "class Service { public int count() { return 3; } }",
    )
    .unwrap();
    assert_eq!(java["language"], "java");
    assert!(
        java["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"].as_str().unwrap_or("").contains("count"))
    );
    let go = graphicle_memory::structure::analyze(
        "main.go",
        "package main\nfunc count() int { return 3 }\n",
    )
    .unwrap();
    assert!(
        go["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "count")
    );
}
