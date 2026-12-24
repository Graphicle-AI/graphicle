//! PDF pages whose fonts do not say which characters their glyphs are.
use graphicle_runtime::documents::extract_in_process;

/// A PDF of one line per page. Each page's font maps the letters A to Z to
/// the characters from `first` on.
fn pdf(pages: &[(u16, &str)]) -> Vec<u8> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Count {} /Kids [{}] >>",
            pages.len(),
            (0..pages.len())
                .map(|n| format!("{} 0 R", 3 + 4 * n))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    ];
    let stream = |text: String| format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len());
    for (n, (first, line)) in pages.iter().enumerate() {
        let at = 3 + 4 * n;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents {} 0 R /Resources << /Font << /F1 {} 0 R >> >> >>",
            at + 1,
            at + 2
        ));
        objects.push(stream(format!("BT /F1 12 Tf 50 700 Td ({line}) Tj ET")));
        objects.push(format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode {} 0 R >>",
            at + 3
        ));
        objects.push(stream(format!(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n1 beginbfrange\n<41> <5A> <{first:04X}>\nendbfrange\nendcmap\nend\nend"
        )));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (n, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", n + 1).bytes());
    }
    let table = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    out
}
const LATIN: u16 = 0x41;
const PRIVATE: u16 = 0xE041;

#[test]
fn a_page_of_unmapped_glyphs_is_left_out_and_named() {
    let parsed = extract_in_process(
        "report.pdf",
        &pdf(&[
            (LATIN, "FIRST PAGE"),
            (PRIVATE, "HIDDEN"),
            (LATIN, "LAST PAGE"),
        ]),
    )
    .unwrap();
    let text = parsed["text"].as_str().unwrap();
    assert!(text.contains("FIRST") && text.contains("LAST"), "{text:?}");
    assert!(
        !text.chars().any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)),
        "{text:?}"
    );
    assert_eq!(parsed["unreadable_pages"], serde_json::json!([2]));
}

#[test]
fn a_readable_pdf_keeps_its_text_and_a_stray_symbol() {
    let readable = extract_in_process("a.pdf", &pdf(&[(LATIN, "FIRST PAGE")])).unwrap();
    assert!(readable.get("unreadable_pages").is_none());
    assert!(readable["text"].as_str().unwrap().contains("FIRST"));
    // Lower-case letters have no entry in the map, so the encoding names them.
    let icon = extract_in_process("b.pdf", &pdf(&[(PRIVATE, "Xlong readable line")])).unwrap();
    assert!(icon["text"].as_str().unwrap().contains('\u{E058}'));
    assert!(icon.get("unreadable_pages").is_none());
}

/// A stray symbol does not change how the text of the other pages is joined.
#[test]
fn a_stray_symbol_leaves_the_whole_text_as_it_was() {
    let pages = [(PRIVATE, "Xlong readable line"), (LATIN, "LAST PAGE")];
    let bytes = pdf(&pages);
    let whole = pdf_extract::extract_text_from_mem(&bytes).unwrap();
    assert!(whole.contains('\u{E058}'));
    assert_eq!(extract_in_process("e.pdf", &bytes).unwrap()["text"], whole);
}

/// Nothing readable is the same as no text: the document goes to OCR where
/// the helper is installed, and is refused where it is not.
#[test]
fn a_pdf_without_any_readable_page_is_not_stored_as_symbols() {
    let refused = extract_in_process("c.pdf", &pdf(&[(PRIVATE, "HIDDEN")])).unwrap_err();
    assert!(refused.message.contains("OCR"), "{refused}");
}

/// A PDF that is refused before it is read says so. The missing helper is the
/// reason only where a page has no text for want of OCR.
#[test]
fn a_pdf_that_cannot_be_read_gives_that_as_the_reason() {
    let valid = pdf(&[(LATIN, "FIRST PAGE")]);
    let sized = String::from_utf8(valid.clone())
        .unwrap()
        .replace("/MediaBox", "/Columns 99999999999 /MediaBox");
    let damaged = &valid[..valid.len() / 4];
    for bytes in [sized.as_bytes(), damaged] {
        let refused = extract_in_process("f.pdf", bytes).unwrap_err();
        assert!(
            refused.message.starts_with("The PDF cannot be read")
                && !refused.message.contains("helper"),
            "{refused}"
        );
    }
}

/// A glyph mapped to NUL refused the whole document.
#[test]
fn one_glyph_mapped_to_nul_does_not_refuse_the_document() {
    // From 0 on, A is NUL.
    let parsed = extract_in_process("d.pdf", &pdf(&[(0, "Areadable line of text")])).unwrap();
    let text = parsed["text"].as_str().unwrap();
    assert!(
        text.contains("readable") && !text.contains('\0'),
        "{text:?}"
    );
}
