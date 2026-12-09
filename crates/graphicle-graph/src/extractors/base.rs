// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/base.py
//! Port of graphify/extractors/base.py.
pub use super::builtins_data::LANGUAGE_BUILTIN_GLOBALS;
use super::parse_cache::Source;
use crate::path_syntax::{posix_join, posix_name, posix_parts, suffix};
use std::{
    borrow::Cow,
    collections::HashSet,
    io,
    path::Path,
    sync::{LazyLock, Mutex},
};

pub fn make_id<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    crate::ids::make_id(parts)
}

pub fn is_language_builtin(name: &str) -> bool {
    LANGUAGE_BUILTIN_GLOBALS.binary_search(&name).is_ok()
}
/// `_PYTHON_BUILTIN_NAMES` (Graphify 0.9.103, #4989): Python's own builtin
/// namespace, sorted, fixed rather than read from an interpreter. Apart from
/// [`LANGUAGE_BUILTIN_GLOBALS`], which gates extraction: this set is read only
/// once a cross-file candidate is found, to require that the caller's file
/// import the symbol itself.
pub const PYTHON_BUILTIN_NAMES: &[&str] = &[
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "BaseException",
    "BaseExceptionGroup",
    "BlockingIOError",
    "BrokenPipeError",
    "BufferError",
    "BytesWarning",
    "ChildProcessError",
    "ConnectionAbortedError",
    "ConnectionError",
    "ConnectionRefusedError",
    "ConnectionResetError",
    "DeprecationWarning",
    "EOFError",
    "Ellipsis",
    "EncodingWarning",
    "EnvironmentError",
    "Exception",
    "ExceptionGroup",
    "False",
    "FileExistsError",
    "FileNotFoundError",
    "FloatingPointError",
    "FutureWarning",
    "GeneratorExit",
    "IOError",
    "ImportError",
    "ImportWarning",
    "IndentationError",
    "IndexError",
    "InterruptedError",
    "IsADirectoryError",
    "KeyError",
    "KeyboardInterrupt",
    "LookupError",
    "MemoryError",
    "ModuleNotFoundError",
    "NameError",
    "None",
    "NotADirectoryError",
    "NotImplemented",
    "NotImplementedError",
    "OSError",
    "OverflowError",
    "PendingDeprecationWarning",
    "PermissionError",
    "ProcessLookupError",
    "RecursionError",
    "ReferenceError",
    "ResourceWarning",
    "RuntimeError",
    "RuntimeWarning",
    "StopAsyncIteration",
    "StopIteration",
    "SyntaxError",
    "SyntaxWarning",
    "SystemError",
    "SystemExit",
    "TabError",
    "TimeoutError",
    "True",
    "TypeError",
    "UnboundLocalError",
    "UnicodeDecodeError",
    "UnicodeEncodeError",
    "UnicodeError",
    "UnicodeTranslateError",
    "UnicodeWarning",
    "UserWarning",
    "ValueError",
    "Warning",
    "ZeroDivisionError",
    "abs",
    "aiter",
    "all",
    "anext",
    "any",
    "ascii",
    "bin",
    "bool",
    "breakpoint",
    "bytearray",
    "bytes",
    "callable",
    "chr",
    "classmethod",
    "compile",
    "complex",
    "copyright",
    "credits",
    "delattr",
    "dict",
    "dir",
    "divmod",
    "enumerate",
    "eval",
    "exec",
    "exit",
    "filter",
    "float",
    "format",
    "frozenset",
    "getattr",
    "globals",
    "hasattr",
    "hash",
    "help",
    "hex",
    "id",
    "input",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "len",
    "license",
    "list",
    "locals",
    "map",
    "max",
    "memoryview",
    "min",
    "next",
    "object",
    "oct",
    "open",
    "ord",
    "pow",
    "print",
    "property",
    "quit",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "setattr",
    "slice",
    "sorted",
    "staticmethod",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "vars",
    "zip",
];
pub fn is_python_builtin_name(name: &str) -> bool {
    PYTHON_BUILTIN_NAMES.binary_search(&name).is_ok()
}

pub fn file_stem(path: &Path) -> String {
    let spelling = path
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    let mut parts = posix_parts(&spelling);
    let name = posix_name(&parts);
    if name.is_empty() {
        return String::new();
    }
    let name = &name[..name.len() - suffix(name).len()];
    let name = name.to_owned();
    *parts.last_mut().unwrap() = name;
    posix_join(&parts)
}

pub fn read_text(node: tree_sitter::Node<'_>, source: &[u8]) -> String {
    read_text_range(node.start_byte(), node.end_byte(), source)
}

/// Raw bytes spanned by `node`, clamped to `source` like [`read_text`].
pub fn node_bytes<'s>(node: tree_sitter::Node<'_>, source: &'s [u8]) -> &'s [u8] {
    let start = node.start_byte().min(source.len());
    let end = node.end_byte().min(source.len()).max(start);
    &source[start..end]
}

pub fn read_text_range(start: usize, end: usize, source: &[u8]) -> String {
    let start = start.min(source.len());
    let end = end.min(source.len()).max(start);
    String::from_utf8_lossy(&source[start..end]).into_owned()
}

/// Python's `cp1252` decoding table for 0x80..=0x9F; `None` marks the five
/// bytes the codec leaves undefined (it raises on them, so latin-1 is used).
const CP1252_HIGH: [Option<char>; 32] = [
    Some('\u{20AC}'),
    None,
    Some('\u{201A}'),
    Some('\u{0192}'),
    Some('\u{201E}'),
    Some('\u{2026}'),
    Some('\u{2020}'),
    Some('\u{2021}'),
    Some('\u{02C6}'),
    Some('\u{2030}'),
    Some('\u{0160}'),
    Some('\u{2039}'),
    Some('\u{0152}'),
    None,
    Some('\u{017D}'),
    None,
    None,
    Some('\u{2018}'),
    Some('\u{2019}'),
    Some('\u{201C}'),
    Some('\u{201D}'),
    Some('\u{2022}'),
    Some('\u{2013}'),
    Some('\u{2014}'),
    Some('\u{02DC}'),
    Some('\u{2122}'),
    Some('\u{0161}'),
    Some('\u{203A}'),
    Some('\u{0153}'),
    None,
    Some('\u{017E}'),
    Some('\u{0178}'),
];

/// `bytes.decode("cp1252")`, or `None` where Python's codec raises.
fn decode_cp1252(raw: &[u8]) -> Option<String> {
    raw.iter()
        .map(|&b| match b {
            0x80..=0x9F => CP1252_HIGH[usize::from(b - 0x80)],
            _ => Some(char::from(b)),
        })
        .collect()
}

/// Python's strict `"utf-16"`/`"utf-32"` codecs for input that starts with
/// the matching byte-order mark: the mark picks the byte order and is dropped;
/// a truncated unit, a lone surrogate or (UTF-32) a value outside Unicode is an
/// error, as `UnicodeDecodeError` is upstream.
fn decode_utf16_with_bom(raw: &[u8]) -> Option<String> {
    let little = raw.starts_with(b"\xff\xfe");
    let body = &raw[2..];
    if !body.len().is_multiple_of(2) {
        return None;
    }
    let units = body.chunks_exact(2).map(|u| {
        if little {
            u16::from_le_bytes([u[0], u[1]])
        } else {
            u16::from_be_bytes([u[0], u[1]])
        }
    });
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

fn decode_utf32_with_bom(raw: &[u8]) -> Option<String> {
    let little = raw.starts_with(b"\xff\xfe\x00\x00");
    let body = &raw[4..];
    if !body.len().is_multiple_of(4) {
        return None;
    }
    body.chunks_exact(4)
        .map(|u| {
            char::from_u32(if little {
                u32::from_le_bytes([u[0], u[1], u[2], u[3]])
            } else {
                u32::from_be_bytes([u[0], u[1], u[2], u[3]])
            })
        })
        .collect()
}

/// The decode `_read_source_bytes` applies to a file's raw bytes: the UTF-8
/// bytes tree-sitter parses, and the guessed encoding (`cp1252` or `latin-1`)
/// when neither UTF-8 nor a UTF-16/UTF-32 byte-order mark identified it.
///
/// Valid UTF-8, with or without a BOM, comes back unchanged (borrowed), so ids,
/// offsets and cache keys for those files do not move. A UTF-32 or UTF-16 file
/// with a BOM is decoded exactly (UTF-32 first: `FF FE 00 00` is also a UTF-16
/// little-endian BOM followed by U+0000). Anything else is read as cp1252, then
/// latin-1, which accepts every byte; line numbers hold in every case.
pub fn decode_source(raw: &[u8]) -> (Cow<'_, [u8]>, Option<&'static str>) {
    if raw.is_ascii() || std::str::from_utf8(raw).is_ok() {
        return (Cow::Borrowed(raw), None);
    }
    if (raw.starts_with(b"\xff\xfe\x00\x00") || raw.starts_with(b"\x00\x00\xfe\xff"))
        && let Some(text) = decode_utf32_with_bom(raw)
    {
        return (Cow::Owned(text.into_bytes()), None);
    }
    if (raw.starts_with(b"\xff\xfe") || raw.starts_with(b"\xfe\xff"))
        && let Some(text) = decode_utf16_with_bom(raw)
    {
        return (Cow::Owned(text.into_bytes()), None);
    }
    if let Some(text) = decode_cp1252(raw) {
        return (Cow::Owned(text.into_bytes()), Some("cp1252"));
    }
    let text: String = raw.iter().map(|&b| char::from(b)).collect();
    (Cow::Owned(text.into_bytes()), Some("latin-1"))
}

/// Paths already named by the not-UTF-8 warning in this process.
static WARNED_SOURCE_ENCODINGS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

/// `_read_source_bytes`: read a source file as the UTF-8 bytes tree-sitter
/// parses (see [`decode_source`]). A file read through a guessed encoding is
/// named once per process on stderr when `warn` is set; secondary passes that
/// re-read a file its extractor already read pass `warn = false`. Like
/// upstream it reads the file itself on every call, never the run cache
/// ([`super::parse_cache::read`]), whose entries outlive a rewrite of the file while
/// another extraction run in the process keeps the cache open.
pub fn read_source_bytes(path: &Path, warn: bool) -> io::Result<Source> {
    super::parse_cache::refuse_remote(path)?;
    let raw = std::fs::read(path)?;
    let (decoded, guessed) = match decode_source(&raw) {
        (Cow::Borrowed(_), guessed) => (None, guessed),
        (Cow::Owned(bytes), guessed) => (Some(bytes), guessed),
    };
    if let Some(encoding) = guessed
        && warn
        && first_encoding_warning(path)
    {
        eprintln!(
            "[graphicle] WARNING: {} is not valid UTF-8; read it as {encoding}. \
             Re-save it as UTF-8 if names in the graph look wrong.",
            path.display()
        );
    }
    Ok(Source::from(decoded.unwrap_or(raw)))
}

/// Record that the not-UTF-8 warning names `path`; `false` when this process
/// already named it (`_warned_source_encodings`). Every reader that warns
/// shares the set, as the LLM prompt's source reads share upstream's.
pub(crate) fn first_encoding_warning(path: &Path) -> bool {
    WARNED_SOURCE_ENCODINGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_string_lossy().into_owned())
}

/// `_read_source_text`: [`read_source_bytes`] as text, with the universal
/// newline translation `path.read_text(encoding="utf-8")` applies (`\r\n` and a
/// lone `\r` become `\n`; a BOM is kept), so for valid UTF-8 it is exactly the
/// text the regex extractors always saw.
pub fn read_source_text(path: &Path, warn: bool) -> io::Result<String> {
    let bytes = read_source_bytes(path, warn)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.into_owned()
    })
}

/// The deepest syntax tree the extractors walk. The tree-sitter walkers
/// recurse once or more per level of a file's syntax tree, so a file nested
/// deeper than this (generated or hostile input: thousands of nested
/// brackets) is skipped instead of walked, before its depth can exhaust a
/// thread's stack. Every thread that extracts has
/// [`crate::par::PARSE_STACK`] (32 MiB). Graphicle's own limit: upstream
/// raises Python's recursion limit to 10,000 frames and skips a file that
/// exceeds it (`_safe_extract`), with the same error.
pub const MAX_TREE_DEPTH: usize = 2_000;
/// The `error` a file skipped for nesting deeper than [`MAX_TREE_DEPTH`]
/// records: upstream's for a file that exceeds the recursion limit.
pub const TOO_DEEP_ERROR: &str = "recursion_limit_exceeded";

thread_local! {
    /// The file being extracted on this thread ([`TooDeepScope`]) and the
    /// depth of the deepest of its trees refused so far. Only that file's
    /// refusals are kept: one value per thread, however many trees of other
    /// files a pass refuses meanwhile.
    static TOO_DEEP: std::cell::RefCell<TooDeepState> =
        const { std::cell::RefCell::new((None, None)) };
}

/// (the file being extracted, the deepest of its trees refused).
type TooDeepState = (Option<std::path::PathBuf>, Option<usize>);

/// The depth of `tree` (its root is at depth 1), counted without recursion;
/// the count stops once it passes `stop`, so a deep tree costs no more than
/// the walk to its first node below `stop`.
pub fn tree_depth(tree: &tree_sitter::Tree, stop: usize) -> usize {
    let mut cursor = tree.walk();
    let (mut depth, mut deepest) = (1usize, 1usize);
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            if depth > deepest {
                deepest = depth;
                if deepest > stop {
                    return deepest;
                }
            }
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return deepest;
            }
            depth -= 1;
        }
    }
}

/// TEMPORARY diagnostics (remove before the final run): in a probe child
/// (`GRAPHICLE_DIAG_TREE_DEPTH=probe`) nothing is refused and the deepest
/// tree parsed is recorded.
#[doc(hidden)]
pub mod diag_tree_depth {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static DEEPEST: AtomicUsize = AtomicUsize::new(0);
    pub fn probe() -> bool {
        std::env::var("GRAPHICLE_DIAG_TREE_DEPTH").is_ok_and(|v| v == "probe")
    }
    pub fn deepest() -> usize {
        DEEPEST.load(Ordering::Relaxed)
    }
    pub fn observe(tree: &tree_sitter::Tree) -> bool {
        if probe() {
            DEEPEST.fetch_max(super::tree_depth(tree, usize::MAX), Ordering::Relaxed);
            return true;
        }
        false
    }
}

/// `Some(depth)` when `tree` nests deeper than [`MAX_TREE_DEPTH`].
pub fn too_deep(tree: &tree_sitter::Tree) -> Option<usize> {
    // TEMPORARY diagnostics (remove before the final run).
    if diag_tree_depth::observe(tree) {
        return None;
    }
    let depth = tree_depth(tree, MAX_TREE_DEPTH);
    (depth > MAX_TREE_DEPTH).then_some(depth)
}

/// Record that a tree of `path` (`None`: the file being extracted) was
/// refused for its depth, for [`TooDeepScope::take`]. A refusal of another
/// file, or one outside a [`TooDeepScope`], is not kept.
pub fn note_too_deep(path: Option<&Path>, depth: usize) {
    TOO_DEEP.with(|slot| {
        let mut state = slot.borrow_mut();
        let Some(current) = state.0.as_deref() else {
            return;
        };
        if path.is_none_or(|p| p == current) {
            state.1 = Some(state.1.map_or(depth, |d| d.max(depth)));
        }
    });
}

/// The extraction of one file on this thread: refusals noted while it is
/// open ([`note_too_deep`]) count for that file. Dropping it (or
/// [`Self::take`]) restores what an enclosing scope had noted.
pub struct TooDeepScope {
    outer: Option<TooDeepState>,
}

impl TooDeepScope {
    /// Open the scope for `path`, with nothing noted yet.
    pub fn begin(path: &Path) -> Self {
        let outer = TOO_DEEP.with(|slot| slot.replace((Some(path.to_path_buf()), None)));
        Self { outer: Some(outer) }
    }

    /// The depth of the deepest tree of the file refused since
    /// [`Self::begin`]; the scope closes.
    pub fn take(mut self) -> Option<usize> {
        let outer = self.outer.take().unwrap_or_default();
        TOO_DEEP.with(|slot| slot.replace(outer)).1
    }
}

impl Drop for TooDeepScope {
    fn drop(&mut self) {
        if let Some(outer) = self.outer.take() {
            TOO_DEEP.with(|slot| slot.replace(outer));
        }
    }
}

/// `parser.parse(source, None)`, or why there is no tree: `Err(Some(depth))`
/// for a tree that nests deeper than [`MAX_TREE_DEPTH`] (refused, and noted
/// for the file being extracted), `Err(None)` when the parser produced none.
/// For the tree an extractor walks; a speculative re-parse whose refusal
/// only means falling back to a tree already checked uses
/// [`parse_or_decline`].
pub fn parse_checked(
    parser: &mut tree_sitter::Parser,
    source: impl AsRef<[u8]>,
) -> std::result::Result<tree_sitter::Tree, Option<usize>> {
    let tree = parser.parse(source, None).ok_or(None)?;
    if let Some(depth) = too_deep(&tree) {
        note_too_deep(None, depth);
        return Err(Some(depth));
    }
    Ok(tree)
}

/// `parser.parse(source, None)`, refusing (`None`, noted for the file being
/// extracted) a tree that nests deeper than [`MAX_TREE_DEPTH`]: every
/// extractor that walks a tree recursively parses through this.
pub fn parse_within_depth(
    parser: &mut tree_sitter::Parser,
    source: impl AsRef<[u8]>,
) -> Option<tree_sitter::Tree> {
    parse_checked(parser, source).ok()
}

/// [`parse_within_depth`] for a speculative parse (a pre-pass over the
/// file's text, a masked or repaired re-parse, a fragment): a tree past the
/// limit is refused (`None`) but not noted, because the caller then falls
/// back to a tree it parses through [`parse_within_depth`] (or another
/// checked parse), and only a refusal of the tree actually walked skips the
/// file.
pub fn parse_or_decline(
    parser: &mut tree_sitter::Parser,
    source: impl AsRef<[u8]>,
) -> Option<tree_sitter::Tree> {
    let tree = parser.parse(source, None)?;
    too_deep(&tree).is_none().then_some(tree)
}

/// `doc` unless its nodes nest deeper than [`MAX_TREE_DEPTH`]: the XML
/// readers (Office documents, project files, XAML, Maven POMs) walk elements
/// recursively. A deeper document is refused with [`TOO_DEEP_ERROR`] and
/// noted for the file being extracted, as [`parse_checked`] does. Counted
/// without recursion.
pub fn xml_within_depth(doc: roxmltree::Document<'_>) -> crate::Result<roxmltree::Document<'_>> {
    // Nodes come in document order, each after its parent: one depth per
    // node id (the root's is 1).
    let mut depths: Vec<usize> = Vec::new();
    for node in doc.root().descendants() {
        let depth = node
            .parent()
            .and_then(|parent| depths.get(parent.id().get() as usize))
            .map_or(1, |d| d + 1);
        let id = node.id().get() as usize;
        if depths.len() <= id {
            depths.resize(id + 1, 0);
        }
        depths[id] = depth;
        if depth > MAX_TREE_DEPTH {
            note_too_deep(None, depth);
            return Err(TOO_DEEP_ERROR.into());
        }
    }
    Ok(doc)
}

/// `index` in the integer type a tree-sitter `Node` method takes, which
/// differs between runtimes (`named_child` takes `usize` in 0.25 and `u32` in
/// 0.27, `field_name_for_child` the other way round), so the extractors build
/// with either; `None` if it does not fit.
pub(crate) fn ts_index<T: TryFrom<I>, I>(index: I) -> Option<T> {
    T::try_from(index).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_relative_path_survives_stem_creation() {
        assert_eq!(
            file_stem(Path::new("docs/v2/api/README.md")),
            "docs/v2/api/README"
        );
        assert_eq!(file_stem(Path::new("src//./x.test.ts")), "src/x.test");
        assert_eq!(file_stem(Path::new(".")), "");
        assert_eq!(file_stem(Path::new("a.")), "a.");
    }

    fn decoded(raw: &[u8]) -> (String, Option<&'static str>) {
        let (bytes, guessed) = decode_source(raw);
        (String::from_utf8(bytes.into_owned()).unwrap(), guessed)
    }

    #[test]
    fn source_decoding_matches_the_upstream_codecs() {
        // Valid UTF-8 (with a BOM too) is returned as is.
        assert!(matches!(
            decode_source(b"caf\xc3\xa9"),
            (Cow::Borrowed(_), None)
        ));
        assert!(matches!(
            decode_source(b"\xef\xbb\xbfx"),
            (Cow::Borrowed(_), None)
        ));
        // UTF-16 with either BOM, UTF-32 with either BOM; the mark is dropped.
        assert_eq!(decoded(b"\xff\xfeC\x00\xe9\x00"), ("Cé".into(), None));
        assert_eq!(decoded(b"\xfe\xff\x00C\x00\xe9"), ("Cé".into(), None));
        assert_eq!(
            decoded(b"\xff\xfe\x00\x00C\x00\x00\x00"),
            ("C".into(), None)
        );
        assert_eq!(
            decoded(b"\x00\x00\xfe\xff\x00\x00\x00C"),
            ("C".into(), None)
        );
        // `FF FE 00 00` that is not UTF-32 is UTF-16-LE: BOM, U+0000, ...
        assert_eq!(decoded(b"\xff\xfe\x00\x00A\x00"), ("\0A".into(), None));
        // A truncated or lone-surrogate UTF-16 body falls back to cp1252.
        assert_eq!(decoded(b"\xff\xfeA").1, Some("cp1252"));
        assert_eq!(decoded(b"\xff\xfe\x00\xd8A\x00").1, Some("cp1252"));
        // cp1252, then latin-1 where cp1252 leaves a byte undefined.
        assert_eq!(decoded(b"Caf\xe9\x80"), ("Café€".into(), Some("cp1252")));
        assert_eq!(decoded(b"x\x81\xe9"), ("x\u{81}é".into(), Some("latin-1")));
    }

    #[test]
    fn source_text_folds_newlines_and_keeps_the_bom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"\xef\xbb\xbfa\r\nb\rc\xe9").unwrap();
        // Not UTF-8 (the trailing 0xE9), so cp1252 decides; BOM bytes become text.
        assert_eq!(
            read_source_text(&path, false).unwrap(),
            "\u{ef}\u{bb}\u{bf}a\nb\ncé"
        );
        std::fs::write(&path, b"\xef\xbb\xbfa\r\nb\rc").unwrap();
        assert_eq!(read_source_text(&path, false).unwrap(), "\u{feff}a\nb\nc");
    }
}
