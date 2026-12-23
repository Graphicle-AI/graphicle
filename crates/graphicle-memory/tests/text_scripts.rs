//! Words of scripts without spaces and of letters with combining marks, and
//! paragraphs in text with Windows line ends. Other text must give the words,
//! stems and passages it always gave: a stored passage index counts on it.
use graphicle_memory::{ingest, packing, retrieval, stem, text};
use serde_json::{Value, json};

fn row(identity: &str, body: &str) -> Value {
    json!({"identity":identity,"kind":"source","origin":identity,"title":"","text":body,
        "source":{"id":identity,"byte_start":0,"byte_end":body.len()}})
}

/// The sources `rank` finds for `question`, best first.
fn found(question: &str, bodies: &[(&str, &str)]) -> Vec<String> {
    let rows: Vec<Value> = bodies.iter().map(|(id, body)| row(id, body)).collect();
    let ranked = retrieval::rank(
        &json!({"scope":"text-scripts","question":question,"rows":rows,
        "stem":true,"speaker":"auto"}),
    )
    .unwrap();
    ranked["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_question_finds_a_sentence_in_a_script_without_spaces() {
    let chinese = [
        ("diet", "user: 我对花生过敏，也是素食者。"),
        ("move", "user: 会议改到星期五下午三点。"),
    ];
    assert_eq!(found("我对什么过敏？", &chinese)[0], "diet");
    assert_eq!(found("星期五几点开会", &chinese)[0], "move");
    let japanese = [
        ("budget", "user: 東京大学の予算は三億円です。"),
        ("trip", "user: 来週は京都へ旅行します。"),
    ];
    assert_eq!(found("東京の予算はいくらですか", &japanese)[0], "budget");
    let thai = [
        ("cat", "user: แมวของฉันชื่อมะลิ"),
        ("car", "user: รถของฉันเสียเมื่อวานนี้"),
    ];
    assert_eq!(found("แมวชื่ออะไร", &thai)[0], "cat");
    let khmer = [("rice", "user: ខ្ញុំចូលចិត្តញ៉ាំបាយ"), ("rain", "user: ថ្ងៃនេះមានភ្លៀង")];
    assert_eq!(found("ភ្លៀង", &khmer), ["rain"]);
}

#[test]
fn a_letter_keeps_its_combining_marks() {
    assert_eq!(text::words("हिन्दी में समझौता"), ["हिन्दी", "में", "समझौता"]);
    assert_eq!(text::words("தமிழ் மொழி"), ["தமிழ்", "மொழி"]);
    // A joiner inside a conjunct is not part of the spelling.
    assert_eq!(text::words("क्\u{200d}ष"), text::words("क्ष"));
    // An accent, a Hangul syllable and a kana voicing written in parts are
    // the same word as written whole.
    for (whole, parts) in [
        ("résumé of José", "re\u{301}sume\u{301} of Jose\u{301}"),
        ("Đà Nẵng", "Đa\u{300} Na\u{306}\u{303}ng"),
        ("한국어 문서", "\u{1112}\u{1161}\u{11ab}국어 문서"),
        ("が", "か\u{3099}"),
    ] {
        assert_ne!(whole, parts);
        assert_eq!(text::words(whole), text::words(parts), "{whole}");
    }
    assert_eq!(text::words("re\u{301}sume\u{301}"), ["résumé"]);
    // Arabic and Hebrew vowel points are optional in writing.
    assert_eq!(text::words("كِتَابٌ"), ["كتاب"]);
    assert_eq!(text::words("שָׁלוֹם"), ["שלום"]);
    // An emoji's marks join nothing: a keycap is its digit.
    assert_eq!(
        text::words("1\u{fe0f}\u{20e3}2\u{fe0f}\u{20e3} go"),
        ["1", "2", "go"]
    );
}

#[test]
fn a_run_of_two_scripts_is_cut_where_the_script_changes() {
    assert_eq!(
        text::words("使用Python3编程，在2024年"),
        ["使用", "python3", "编程", "在", "2024", "年"]
    );
    assert_eq!(text::words("花"), ["花"]);
    assert_eq!(text::words("素食者"), ["素食", "食者"]);
    // Pairs are of whole characters with their marks.
    assert_eq!(text::words("ที่นี่"), ["ที่นี่"]);
    // Numbers in Thai digits are one word.
    assert_eq!(text::words("ปี ๒๕๖๗"), ["ปี", "๒๕๖๗"]);
}

/// `text::words` as it was before the rules for scripts and marks.
fn words_before(value: &str) -> Vec<String> {
    use std::sync::LazyLock;
    static CAMEL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"([a-z0-9])([A-Z])").unwrap());
    static WORDS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{L}\p{N}]+").unwrap());
    let split = CAMEL.replace_all(value, "$1 $2").to_lowercase();
    WORDS
        .find_iter(&split)
        .map(|m| m.as_str().to_owned())
        .collect()
}

/// The passages of `ingest::spans_of` as they were before Windows line ends.
fn spans_before(content: &str, characters: usize, tokens: usize) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    while start < content.len() {
        let mut quote = text::prefix(&content[start..], tokens, characters);
        if quote.len() < content.len() - start {
            let floor = quote.len() * 2 / 5;
            let cut = quote
                .rfind("\n\n")
                .map(|x| x + 2)
                .filter(|x| *x >= floor)
                .or_else(|| quote.rfind('\n').map(|x| x + 1).filter(|x| *x >= floor));
            if let Some(cut) = cut {
                quote.truncate(cut);
            }
        }
        spans.push((start, start + quote.len()));
        start += quote.len();
    }
    spans
}

/// A small fixed generator, so that a failure repeats.
struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }
    fn of(&mut self, ranges: &[(u32, u32)]) -> char {
        let (a, b) = ranges[self.roll(ranges.len())];
        char::from_u32(a + self.roll((b - a + 1) as usize) as u32).unwrap_or(' ')
    }
}

/// Letters and signs without combining marks and without the scripts written
/// without spaces: Latin in every block, digits, Greek, Cyrillic, Hebrew and
/// Arabic letters, Hangul syllables, signs, joiners and emoji.
const PLAIN: &[(u32, u32)] = &[
    (0x61, 0x7a),
    (0x61, 0x7a),
    (0x61, 0x7a),
    (0x41, 0x5a),
    (0x30, 0x39),
    (0x20, 0x2f),
    (0x20, 0x20),
    (0x0a, 0x0a),
    (0xa0, 0x24f),
    (0x130, 0x131),
    (0x250, 0x2ff),
    (0x1d00, 0x1dbf),
    (0x1e00, 0x1fff),
    (0x2c60, 0x2c7f),
    (0xa720, 0xa7ff),
    (0xfb00, 0xfb06),
    (0xff21, 0xff5a),
    (0x212a, 0x212b),
    (0x370, 0x482),
    (0x48a, 0x52f),
    (0x5d0, 0x5ea),
    (0x620, 0x64a),
    (0x660, 0x669),
    (0xac00, 0xd7a3),
    (0x200b, 0x200f),
    (0x2010, 0x2060),
    (0x1f300, 0x1f3fa),
];

#[test]
fn text_without_marks_keeps_its_words_stems_and_passages() {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut stemmer = stem::Stemmer::default();
    let samples = [
        "The planned migration of userAccounts v2 failed twice; retries: 3.",
        "İstanbul'da naïve café, Zürich straße Æsir ŒUVRE ﬁne K Å",
        "getHTTPResponse2 snake_case kebab-case 3.14 e-mail o'clock",
    ];
    let mut checked = 0;
    let mut check = |value: &str| {
        let (now, before) = (text::words(value), words_before(value));
        assert_eq!(now, before, "{value:?}");
        for (a, b) in now.iter().zip(&before) {
            assert_eq!(stemmer.stem(a), stem::stem(b), "{value:?}");
        }
        assert!(!text::has_script_rules(value), "{value:?}");
        checked += now.len();
    };
    for sample in samples {
        check(sample);
    }
    for _ in 0..20_000 {
        let length = 1 + dice.roll(80);
        // Half of them in ASCII and Latin letters alone, as most text is.
        let ranges = if dice.roll(2) == 0 {
            &PLAIN[..18]
        } else {
            PLAIN
        };
        let value: String = (0..length).map(|_| dice.of(ranges)).collect();
        check(&value);
    }
    assert!(checked > 100_000, "{checked}");
    for _ in 0..200 {
        let length = 200 + dice.roll(4_000);
        let mut value: String = (0..length)
            .map(|_| match dice.roll(12) {
                0 => "\n".to_string(),
                1 => "\n\n".to_string(),
                2 => "\r\n".to_string(),
                _ => dice.of(&PLAIN[..18]).to_string(),
            })
            .collect();
        while value.contains("\n\r\n") {
            value = value.replace("\n\r\n", "\n");
        }
        let (characters, tokens) = (100 + dice.roll(1_500), 40 + dice.roll(600));
        let spans: Vec<(usize, usize)> = ingest::spans_of(&value, characters, tokens)
            .unwrap()
            .iter()
            .map(|span| (span.start, span.end))
            .collect();
        assert_eq!(spans, spans_before(&value, characters, tokens));
    }
}

/// `has_script_rules` is what an index upgrade trusts to keep a file's
/// counts: wherever it says no, the words are the earlier ones.
#[test]
fn a_text_the_new_rules_do_not_name_counts_as_before() {
    let mut dice = Dice(0x2545_f491_4f6c_dd1d);
    let mut ranges = PLAIN.to_vec();
    ranges.extend([
        (0x300, 0x36f),
        (0x483, 0x489),
        (0x591, 0x5c7),
        (0x610, 0x61a),
        (0x64b, 0x670),
        (0x900, 0xdff),
        (0xe00, 0x109f),
        (0x1100, 0x11ff),
        (0x1780, 0x17ff),
        (0x3000, 0x30ff),
        (0x4e00, 0x9fff),
        (0xfe00, 0xfe0f),
        (0x20d0, 0x20f0),
    ]);
    let (mut same, mut other) = (0, 0);
    for _ in 0..40_000 {
        let length = 1 + dice.roll(8);
        let value: String = (0..length).map(|_| dice.of(&ranges)).collect();
        if text::has_script_rules(&value) {
            other += 1;
        } else {
            same += 1;
            assert_eq!(text::words(&value), words_before(&value), "{value:?}");
        }
        // No letter is lost, whatever the rules: every word holds one.
        for word in text::words(&value) {
            assert!(
                word.chars().next().is_some_and(|c| c.is_alphanumeric()),
                "{value:?}"
            );
        }
    }
    assert!(same > 1_000 && other > 1_000, "{same} {other}");
}

#[test]
fn a_document_with_windows_line_ends_is_cut_and_focused_at_its_paragraphs() {
    let session = |sentences: usize| {
        let filler = "assistant: ".to_string()
            + &"Here is a long general answer about many unrelated topics. ".repeat(sentences);
        let unix = format!(
            "Conversation date: 2023/05/20\n\n{filler}\n\n{filler}\n\nuser: My new aquarium holds six neon tetras.\n\nassistant: Nice.\n"
        );
        let windows = unix.replace('\n', "\r\n");
        (unix, windows)
    };
    let (unix, windows) = session(20);
    // The same passages, apart from the line ends themselves.
    let passages = |content: &str| -> Vec<String> {
        ingest::spans_of(content, 1_500, 640)
            .unwrap()
            .iter()
            .map(|span| content[span.start..span.end].replace("\r\n", "\n"))
            .collect()
    };
    assert_eq!(passages(&windows), passages(&unix));
    let (unix, windows) = session(40);
    let pack = |body: &str| {
        packing::pack(&json!({"repo":{"name":"r","snapshot":"s"},
            "question":"How many neon tetras are in my aquarium?","memories":[],
            "max_tokens":500,"max_chars":4000,"pack_focus":{"stem":true},
            "hits":[{"identity":"h","text":body,"source":{"id":"file:s.txt","path":"s.txt",
                "source_kind":"repository_file","byte_start":0,"byte_end":body.len(),"line":1,"sha256":"x"}}]}))
        .unwrap()
    };
    let packed = pack(&windows);
    let markdown = packed["markdown"].as_str().unwrap();
    assert!(markdown.contains("six neon tetras"), "{markdown}");
    // The header the excerpt skips stands beside it, without its line end.
    assert_eq!(
        packed["sources"][0]["source_context"]["text"],
        "Conversation date: 2023/05/20"
    );
    assert_eq!(
        packed["sources"][0]["line"],
        pack(&unix)["sources"][0]["line"]
    );
}

#[test]
fn a_focused_excerpt_follows_a_question_in_a_script_without_spaces() {
    let filler = "助手：".to_string() + &"这里是一个关于许多无关话题的长篇回答。".repeat(60);
    let body = format!("{filler}\n\n{filler}\n\n用户：我对花生过敏。\n\n助手：好的。\n");
    let packed = packing::pack(&json!({"repo":{"name":"r","snapshot":"s"},
        "question":"我对什么过敏？","memories":[],"max_tokens":600,"max_chars":4000,"pack_focus":{"stem":true},
        "hits":[{"identity":"h","text":body,"source":{"id":"file:s.txt","path":"s.txt",
            "source_kind":"repository_file","byte_start":0,"byte_end":body.len(),"line":1,"sha256":"x"}}]}))
    .unwrap();
    let markdown = packed["markdown"].as_str().unwrap();
    assert!(markdown.contains("我对花生过敏"), "{markdown}");
}
