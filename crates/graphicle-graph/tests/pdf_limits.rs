//! A small PDF takes no more to read than it is worth: what its streams
//! unpack to, how many objects it says it has, how often it names one and how
//! deep its parts lie in one another have limits, asked before the reader
//! does the work. Each of these files would take all memory, the whole stack
//! or hours.
use pdf_extract::{
    Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream, dictionary,
};
use std::io::Write;

/// `mib` MiB of `byte`, packed: one block of it after the other.
fn packed(byte: u8, mib: usize) -> Vec<u8> {
    use flate2::{Compress, Compression, FlushCompress};
    let mut encoder = Compress::new(Compression::best(), false);
    let mut block = Vec::with_capacity(1 << 16);
    let part = vec![byte; 1 << 20];
    encoder
        .compress_vec(&part, &mut block, FlushCompress::Full)
        .unwrap();
    assert_eq!(encoder.total_in(), 1 << 20);
    // The head of a zlib stream, and an empty last block.
    let mut out = vec![0x78, 0xda];
    out.extend(block.repeat(mib));
    out.extend([3, 0]);
    out
}

fn deflated(content: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(content).unwrap();
    encoder.finish().unwrap()
}

/// A stream of `fields` with its content as given.
fn stream(fields: &str, content: &[u8]) -> Vec<u8> {
    let head = format!("<< {fields} /Length {} >>\nstream\n", content.len());
    [head.as_bytes(), content, b"\nendstream"].concat()
}

/// The parts of a file with one page: the catalog, the page tree, the page
/// (its contents are object 4, its resources `resources`).
fn page(resources: &str) -> Vec<(u32, Vec<u8>)> {
    [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 99 99] >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << {resources} >> >>"),
    ]
    .into_iter()
    .zip(1..)
    .map(|(object, number)| (number, object.into_bytes()))
    .collect()
}

const FONT: &str = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >>";
const TEXT: &[u8] = b"BT /F1 12 Tf 9 9 Td (Hello) Tj ET";

/// `objects` one after the other, and where each lies.
fn body(objects: &[(u32, Vec<u8>)]) -> (Vec<u8>, Vec<(u32, usize)>) {
    let (mut out, mut places) = (b"%PDF-1.5\n".to_vec(), vec![]);
    for (number, object) in objects {
        places.push((*number, out.len()));
        out.extend(format!("{number} 0 obj\n").into_bytes());
        out.extend(object);
        out.extend(b"\nendobj\n");
    }
    (out, places)
}

/// A file of `objects` with a cross-reference table.
fn with_table(objects: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let (mut out, places) = body(objects);
    let start = out.len();
    out.extend(b"xref\n");
    for (number, place) in &places {
        out.extend(format!("{number} 1\n{place:010} 00000 n \n").into_bytes());
    }
    let end = format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
        places.len()
    );
    out.extend(end.into_bytes());
    out
}

/// A file of `objects` whose last one is a cross-reference stream, made by
/// `section` from the entries `(type, place, index)`.
fn with_stream(
    objects: &[(u32, Vec<u8>)],
    held: &[(u32, u32, u32)],
    section: impl Fn(Vec<u8>) -> (String, Vec<u8>),
) -> Vec<u8> {
    let (mut out, mut places) = body(objects);
    let own = 1 + objects
        .iter()
        .map(|o| o.0)
        .chain(held.iter().map(|h| h.0))
        .max()
        .unwrap();
    let start = out.len();
    places.push((own, start));
    let mut entries = vec![(0u8, 0u32, 0u16); own as usize + 1];
    for (number, place) in places {
        entries[number as usize] = (1, place as u32, 0);
    }
    for (number, holder, index) in held {
        entries[*number as usize] = (2, *holder, *index as u16);
    }
    let mut rows = vec![];
    for (kind, place, index) in entries {
        rows.push(kind);
        rows.extend(place.to_be_bytes());
        rows.extend(index.to_be_bytes());
    }
    let (fields, rows) = section(rows);
    let fields = format!("/Type /XRef /Root 1 0 R {fields}");
    out.extend(format!("{own} 0 obj\n").into_bytes());
    out.extend(stream(&fields, &rows));
    out.extend(format!("\nendobj\nstartxref\n{start}\n%%EOF\n").into_bytes());
    out
}

fn plain_rows(rows: Vec<u8>) -> (String, Vec<u8>) {
    let fields = format!("/W [1 4 2] /Size {} /Filter /FlateDecode", rows.len() / 7);
    (fields, deflated(&rows))
}

fn text_of(bytes: &[u8]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.pdf");
    std::fs::write(&path, bytes).unwrap();
    graphicle::detect::extract_pdf_text(&path, graphicle::detect::DocumentLimits::default())
}

fn assert_read(bytes: &[u8]) {
    assert!(graphicle::pdf_within_limits(bytes));
    let text = text_of(bytes);
    assert_eq!(text.trim(), "Hello");
}

/// The file is refused, in a moment.
fn assert_refused(bytes: &[u8]) {
    assert!(bytes.len() < 8 << 20, "{}", bytes.len());
    let started = std::time::Instant::now();
    assert!(!graphicle::pdf_within_limits(bytes));
    assert_eq!(text_of(bytes), "");
    assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
}

/// `page` with contents.
fn with_contents(resources: &str, contents: Vec<u8>) -> Vec<(u32, Vec<u8>)> {
    let mut objects = page(resources);
    objects.push((4, contents));
    objects
}

#[test]
fn ordinary_files_are_read() {
    let objects = with_contents(FONT, stream("", TEXT));
    assert_read(&with_table(&objects));
    assert_read(&with_stream(&objects, &[], plain_rows));
    let twice = "/Filter [/FlateDecode /FlateDecode]";
    let objects = with_contents(FONT, stream(twice, &deflated(&deflated(TEXT))));
    assert_read(&with_table(&objects));
    // The page and the length of its contents in an object stream.
    let mut objects = page(FONT);
    let (_, leaf) = objects.pop().unwrap();
    let length = TEXT.len().to_string();
    let index = format!("3 0 5 {} ", leaf.len() + 1);
    let held = [index.as_bytes(), &leaf, b" ", length.as_bytes()].concat();
    let fields = format!(
        "/Type /ObjStm /N 2 /First {} /Filter /FlateDecode",
        index.len()
    );
    objects.push((6, stream(&fields, &deflated(&held))));
    let contents = [b"<< /Length 5 0 R >>\nstream\n", TEXT, b"\nendstream"].concat();
    objects.push((4, contents));
    assert_read(&with_stream(&objects, &[(3, 6, 0), (5, 6, 1)], plain_rows));
    // Saved again, with an older section, and encrypted without a password.
    let first = with_table(&with_contents(FONT, stream("", TEXT)));
    let mut document = Document::load_mem(&first).unwrap();
    encrypt(&mut document);
    let mut encrypted = vec![];
    document.save_to(&mut encrypted).unwrap();
    assert_read(&encrypted);
}

#[test]
fn a_content_that_unpacks_to_gigabytes_is_not_read() {
    let once = packed(b' ', 4096);
    let contents = stream("/Filter /FlateDecode", &once);
    assert_refused(&with_table(&with_contents(FONT, contents)));
}

#[test]
fn a_content_packed_twice_is_not_read() {
    let twice = deflated(&packed(b' ', 4096));
    assert!(twice.len() < 100_000);
    let contents = stream("/Filter [/FlateDecode /FlateDecode]", &twice);
    assert_refused(&with_table(&with_contents(FONT, contents)));
}

#[test]
fn a_content_named_over_and_over_is_not_read() {
    let mut objects = page(FONT);
    objects.push((4, format!("[{}]", "5 0 R ".repeat(100_000)).into_bytes()));
    objects.push((5, stream("/Filter /FlateDecode", &packed(b' ', 1))));
    assert_refused(&with_table(&objects));
}

#[test]
fn a_cross_reference_stream_that_unpacks_to_gigabytes_is_not_read() {
    let objects = with_contents(FONT, stream("", TEXT));
    let packed = deflated(&packed(1, 4096));
    assert_refused(&with_stream(&objects, &[], |_| {
        let fields = "/W [1 4 2] /Size 600000000 /Filter [/FlateDecode /FlateDecode]";
        (fields.into(), packed.clone())
    }));
}

#[test]
fn a_cross_reference_stream_without_entries_lists_none() {
    let objects = with_contents(FONT, stream("", TEXT));
    assert_refused(&with_stream(&objects, &[], |_| {
        let fields = "/W [0 0 0] /Index [0 4000000000] /Size 9";
        (fields.into(), b"x".to_vec())
    }));
}

#[test]
fn an_object_stream_that_unpacks_to_gigabytes_is_not_read() {
    let mut objects = with_contents(FONT, stream("", TEXT));
    let fields = "/Type /ObjStm /N 1 /First 4 /Filter [/FlateDecode /FlateDecode]";
    objects.push((5, stream(fields, &deflated(&packed(b' ', 4096)))));
    assert_refused(&with_stream(&objects, &[(6, 5, 0)], plain_rows));
}

#[test]
fn an_object_stream_that_names_one_object_over_and_over_is_not_read() {
    let mut objects = with_contents(FONT, stream("", TEXT));
    let index: String = (0..100_000).map(|i| format!("{} 0 ", 10 + i)).collect();
    let held = format!("{index}[{}]", "0 ".repeat(100_000));
    let fields = format!(
        "/Type /ObjStm /N 100000 /First {} /Filter /FlateDecode",
        index.len()
    );
    objects.push((5, stream(&fields, &deflated(held.as_bytes()))));
    assert_refused(&with_stream(&objects, &[(6, 5, 0)], plain_rows));
}

#[test]
fn entries_that_name_one_place_over_and_over_are_not_read() {
    let mut objects = with_contents(FONT, stream("", TEXT));
    objects.push((5, stream("", &vec![b' '; 1 << 20])));
    let (_, places) = body(&objects);
    let place = places[4].1 as u32;
    assert_refused(&with_stream(&objects, &[], |rows| {
        let mut rows = rows;
        for _ in 0..100_000 {
            rows.push(1);
            rows.extend(place.to_be_bytes());
            rows.extend([0, 0]);
        }
        plain_rows(rows)
    }));
}

#[test]
fn lengths_taken_from_one_another_end() {
    let mut objects = with_contents(FONT, stream("", TEXT));
    for number in 5..50_000u32 {
        let object = format!("<< /Length {} 0 R >>\nstream\n\nendstream", number + 1);
        objects.push((number, object.into_bytes()));
    }
    assert_refused(&with_table(&objects));
}

/// An encrypted file whose page is in an object stream with `content`.
fn encrypted_holder(filters: Vec<Object>, content: Vec<u8>) -> Vec<u8> {
    let first = with_table(&with_contents(FONT, stream("", TEXT)));
    let mut document = Document::load_mem(&first).unwrap();
    // `lopdf` leaves object streams out when it saves: named one afterwards.
    let fields = dictionary! { "Type" => "ObjStX", "N" => 1, "First" => 4, "Filter" => filters };
    let holder = document.add_object(Stream::new(fields, content));
    document.objects.remove(&(3, 0));
    encrypt(&mut document);
    let mut saved = vec![];
    document.save_to(&mut saved).unwrap();
    let find = |text: &[u8], word: &[u8]| text.windows(word.len()).position(|w| w == word);
    let objects: Vec<(u32, Vec<u8>)> = document
        .objects
        .keys()
        .map(|(number, _)| {
            let head = format!("\n{number} 0 obj\n");
            let rest = &saved[find(&saved, head.as_bytes()).unwrap() + head.len()..];
            let mut object = rest[..find(rest, b"\nendobj").unwrap()].to_vec();
            if let Some(at) = find(&object, b"/ObjStX") {
                object[at + 6] = b'm';
            }
            (*number, object)
        })
        .collect();
    let settings = document.trailer.get(b"Encrypt");
    let settings = settings.and_then(Object::as_reference).unwrap().0;
    with_stream(&objects, &[(3, holder.0, 0)], |rows| {
        let (fields, rows) = plain_rows(rows);
        (
            format!("/Encrypt {settings} 0 R /ID [(a) (a)] {fields}"),
            rows,
        )
    })
}

/// Encrypted with a key that needs no password to read.
fn encrypt(document: &mut Document) {
    let id = vec![Object::string_literal("a"), Object::string_literal("a")];
    document.trailer.set("ID", id);
    let state = EncryptionState::try_from(EncryptionVersion::V2 {
        document,
        owner_password: "owner",
        user_password: "",
        key_length: 128,
        permissions: Permissions::all(),
    })
    .unwrap();
    document.encrypt(&state).unwrap();
}

#[test]
fn an_encrypted_object_stream_that_unpacks_to_gigabytes_is_not_read() {
    let leaf = [b"3 0 ", &page(FONT)[2].1[..]].concat();
    let once = || vec!["FlateDecode".into()];
    assert_read(&encrypted_holder(once(), deflated(&leaf)));
    let twice = [once(), once()].concat();
    let content = deflated(&packed(b' ', 4096));
    assert_refused(&encrypted_holder(twice, content));
}

#[test]
fn a_colour_space_copied_with_each_state_is_not_read() {
    let resources = format!("{FONT} /ColorSpace << /C [/ICCBased 5 0 R] >>");
    let states = format!("/C cs {}", "q ".repeat(1_000_000));
    let contents = stream("/Filter /FlateDecode", &deflated(states.as_bytes()));
    let mut objects = with_contents(&resources, contents);
    objects.push((5, stream("/N 3 /Filter /FlateDecode", &packed(0, 1))));
    assert_refused(&with_table(&objects));
}

/// A font whose character map is `map`, and a page that shows `shown` in it.
fn mapped(map: &[u8], shown: &str) -> Vec<(u32, Vec<u8>)> {
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 6 0 R >>";
    let contents = deflated(format!("BT /F1 9 Tf {shown} ET").as_bytes());
    let contents = stream("/Filter /FlateDecode", &contents);
    let mut objects = with_contents("/Font << /F1 5 0 R >>", contents);
    objects.push((5, font.as_bytes().to_vec()));
    objects.push((6, stream("/Filter /FlateDecode", &deflated(map))));
    objects
}

#[test]
fn a_character_map_of_strings_in_one_another_is_not_read() {
    let map = |depth: usize| {
        let nested = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        format!("{nested} 1 beginbfchar <48> <0048> endbfchar")
    };
    assert_read(&with_table(&mapped(map(9).as_bytes(), "(Hello) Tj")));
    let map = map(100_000);
    assert_refused(&with_table(&mapped(map.as_bytes(), "(Hello) Tj")));
}

#[test]
fn a_code_that_stands_for_a_megabyte_is_not_shown_over_and_over() {
    let map = format!("1 beginbfchar <41> <{}> endbfchar", "0041".repeat(500_000));
    let shown = format!("({}) Tj", "A".repeat(100_000));
    assert_refused(&with_table(&mapped(map.as_bytes(), &shown)));
}

#[test]
fn a_font_of_many_names_is_not_loaded_for_each() {
    let map = b"1 beginbfrange <0000> <FFFF> <0000> endbfrange";
    let names: Vec<String> = (0..20_000).map(|i| format!("/N{i}")).collect();
    let chosen: String = names.iter().map(|name| format!("{name} 9 Tf ")).collect();
    let mut objects = mapped(map, &chosen);
    let fonts: String = names.iter().map(|name| format!("{name} 5 0 R ")).collect();
    objects[2].1 = format!(
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R {fonts} >> >> >>"
    )
    .into_bytes();
    assert_refused(&with_table(&objects));
}
