// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/base.py
//! Port of graphify/extractors/base.py.
pub use super::builtins_data::LANGUAGE_BUILTIN_GLOBALS;
use super::parse_cache::Source;
use crate::path_syntax::{posix_join, posix_name, posix_parts, suffix};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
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

/// The children of `node`, in order. They are read with a cursor:
/// `Node::child(i)` counts from the first child for every `i`, and in a file
/// that does not parse one node can have a child for each token.
pub fn each_child(node: tree_sitter::Node<'_>) -> impl Iterator<Item = tree_sitter::Node<'_>> {
    in_time();
    let mut cursor = node.walk();
    let mut more = cursor.goto_first_child();
    std::iter::from_fn(move || {
        let child = more.then(|| cursor.node());
        more = more && cursor.goto_next_sibling();
        child
    })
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

const MAX_WARNED_SOURCE_ENCODINGS: usize = 4096;
const MAX_SOURCE_READ_BYTES: u64 = 128 << 20;

#[derive(Default)]
struct BoundedEncodingWarnings {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl BoundedEncodingWarnings {
    fn insert(&mut self, key: String) -> bool {
        if self.set.contains(&key) {
            return false;
        }
        if self.order.len() >= MAX_WARNED_SOURCE_ENCODINGS
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
        true
    }
}

/// Paths already named by the not-UTF-8 warning in this process.
static WARNED_SOURCE_ENCODINGS: LazyLock<Mutex<BoundedEncodingWarnings>> =
    LazyLock::new(Mutex::default);

/// `_read_source_bytes`: read a source file as the UTF-8 bytes tree-sitter
/// parses (see [`decode_source`]). A file read through a guessed encoding is
/// named once per process on stderr when `warn` is set; secondary passes that
/// re-read a file its extractor already read pass `warn = false`. Like
/// upstream it reads the file itself on every call, never the run cache
/// ([`super::parse_cache::read`]), whose entries outlive a rewrite of the file while
/// another extraction run in the process keeps the cache open.
pub fn read_source_bytes(path: &Path, warn: bool) -> io::Result<Source> {
    use std::io::Read;
    super::parse_cache::refuse_remote(path)?;
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut raw = Vec::new();
    let _ =
        raw.try_reserve_exact(usize::try_from(meta.len().min(MAX_SOURCE_READ_BYTES)).unwrap_or(0));
    file.take(MAX_SOURCE_READ_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_SOURCE_READ_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "source file exceeds maximum read budget",
        ));
    }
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
/// deeper than this (generated or hostile input: hundreds of nested
/// closures or blocks) is skipped instead of walked, before its depth can
/// exhaust a thread's stack. Every thread that extracts has
/// [`crate::par::PARSE_STACK`] (32 MiB). Measured on that stack in a debug
/// build (whose frames are larger than a release build's), 9 Dec 2026:
/// nested brackets extract to 2,005 levels (Go) and 4,000 or more (the
/// other families); nested closures, blocks and switch cases in JavaScript
/// and TypeScript, and nested lambdas in Python, extract at 1,000 levels and
/// overflow by 1,200. The limit keeps a fifth below 1,000. Graphicle's own
/// limit: upstream raises Python's recursion limit to 10,000 frames and
/// skips a file that exceeds it (`_safe_extract`), with the same error.
pub const MAX_TREE_DEPTH: usize = 800;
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

/// `Some(depth)` when `tree` nests deeper than [`MAX_TREE_DEPTH`].
pub fn too_deep(tree: &tree_sitter::Tree) -> Option<usize> {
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

/// How long reading one file may take in all, its parses included. Ordinary
/// files take less than a second for a MiB. In a few shapes, thousands of
/// members below hundreds of nested classes for one, the walk of a small file
/// would take hours: a node of the runtime is asked for its parent from the
/// root down.
fn file_time(bytes: u64) -> std::time::Duration {
    std::time::Duration::from_secs(120 + 60 * (bytes >> 20))
}

thread_local! {
    /// When the file being extracted on this thread ([`FileTime`]) is given up.
    static FILE_ENDS: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
    static STEPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// What the extraction of a file unwinds with once its time is over
/// ([`in_time`]); caught at the file.
pub struct TookTooLong;

/// The extraction of one file on this thread, for at most [`file_time`].
pub struct FileTime {
    outer: Option<std::time::Instant>,
}

impl FileTime {
    pub fn begin(path: &Path) -> Self {
        let bytes = std::fs::metadata(path).map_or(0, |file| file.len());
        Self::of(file_time(bytes))
    }

    pub(crate) fn of(limit: std::time::Duration) -> Self {
        let outer = FILE_ENDS.get();
        let ends = std::time::Instant::now() + limit;
        FILE_ENDS.set(Some(outer.map_or(ends, |outer| outer.min(ends))));
        Self { outer }
    }
}

impl Drop for FileTime {
    fn drop(&mut self) {
        FILE_ENDS.set(self.outer);
    }
}

/// Unwinds with [`TookTooLong`] when the file being extracted on this thread
/// has had its time. Called for the nodes an extractor looks at; the clock is
/// read for every 256th.
#[inline]
pub fn in_time() {
    let step = STEPS.get().wrapping_add(1);
    STEPS.set(step);
    if step & 0xff == 0 {
        checkpoint();
    }
}

/// [`in_time`] with a look at the clock each time. Called for each match of a
/// pattern in a loop: where one alternative finds no end (an open comment)
/// and another matches, every match is found only after a look at the whole
/// rest of the text.
pub fn checkpoint() {
    if FILE_ENDS
        .get()
        .is_some_and(|ends| std::time::Instant::now() > ends)
    {
        // Not again while this unwinds.
        FILE_ENDS.set(None);
        std::panic::resume_unwind(Box::new(TookTooLong));
    }
}

/// How long one parse may take: a file of ordinary code takes less than a
/// second for a MiB, but some grammars read a text that never closes a comment
/// or a bracket again from its start for every token.
fn parse_time(bytes: usize) -> std::time::Duration {
    std::time::Duration::from_secs(20 + 20 * (bytes >> 20) as u64)
}

/// `parser.parse(source, None)`, `None` also when the parser needs longer than
/// [`parse_time`]. While a file is extracted ([`FileTime`]), such a parse ends
/// that file's extraction. Every parse of a file goes through here.
pub fn parse(
    parser: &mut tree_sitter::Parser,
    source: impl AsRef<[u8]>,
) -> Option<tree_sitter::Tree> {
    let source = source.as_ref();
    parse_for(parser, source, parse_time(source.len()))
}

fn parse_for(
    parser: &mut tree_sitter::Parser,
    source: &[u8],
    limit: std::time::Duration,
) -> Option<tree_sitter::Tree> {
    let started = std::time::Instant::now();
    let mut watch = |_: &tree_sitter::ParseState| Go::unless(started.elapsed() > limit);
    let tree = parser.parse_with_options(
        &mut |at, _| source.get(at..).unwrap_or_default(),
        None,
        Some(tree_sitter::ParseOptions::new().progress_callback(&mut watch)),
    );
    if tree.is_none() {
        // The next parse would go on with this one.
        parser.reset();
        if started.elapsed() > limit && FILE_ENDS.take().is_some() {
            std::panic::resume_unwind(Box::new(TookTooLong));
        }
    }
    tree
}

/// What the runtime's progress callback answers: whether to stop, up to 0.25,
/// and whether to go on since.
trait Go {
    fn unless(stop: bool) -> Self;
}
impl Go for bool {
    fn unless(stop: bool) -> Self {
        stop
    }
}
impl Go for std::ops::ControlFlow<()> {
    fn unless(stop: bool) -> Self {
        if stop {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    }
}

/// Maximum single-file wall-clock budget for tree-sitter parsing (5 seconds).
pub const PARSE_TIMEOUT_MICROS: u64 = 5_000_000;

/// Parse `source` with a bounded wall-clock timeout and progress-callback
/// cancellation check so pathological inputs cannot stall workers indefinitely.
pub fn parse_with_timeout(
    parser: &mut tree_sitter::Parser,
    source: &[u8],
) -> Option<tree_sitter::Tree> {
    parse_with_timeout_micros(parser, source, PARSE_TIMEOUT_MICROS)
}

/// Configurable variant of [`parse_with_timeout`] (also useful in tests).
pub fn parse_with_timeout_micros(
    parser: &mut tree_sitter::Parser,
    source: &[u8],
    timeout_micros: u64,
) -> Option<tree_sitter::Tree> {
    let len = source.len();
    let timeout = std::time::Duration::from_micros(timeout_micros);
    let start = std::time::Instant::now();
    let mut ticks: u32 = 0;
    let mut on_progress = |_: &tree_sitter::ParseState| {
        ticks = ticks.wrapping_add(1);
        let stop = timeout_micros > 0
            && (ticks & 0x3f == 0 || timeout_micros <= 1_000)
            && start.elapsed() >= timeout;
        Go::unless(stop)
    };
    let options = tree_sitter::ParseOptions::new().progress_callback(&mut on_progress);
    let tree = parser.parse_with_options(
        &mut |i, _| {
            if i < len {
                &source[i..]
            } else {
                Default::default()
            }
        },
        None,
        Some(options),
    );
    if tree.is_none() {
        parser.reset();
    }
    tree
}

/// [`parse`], or why there is no tree: `Err(Some(depth))`
/// for a tree that nests deeper than [`MAX_TREE_DEPTH`] (refused, and noted
/// for the file being extracted), `Err(None)` when the parser produced none.
/// For the tree an extractor walks; a speculative re-parse whose refusal
/// only means falling back to a tree already checked uses
/// [`parse_or_decline`].
pub fn parse_checked(
    parser: &mut tree_sitter::Parser,
    source: impl AsRef<[u8]>,
) -> std::result::Result<tree_sitter::Tree, Option<usize>> {
    let tree = parse(parser, source).ok_or(None)?;
    if let Some(depth) = too_deep(&tree) {
        note_too_deep(None, depth);
        return Err(Some(depth));
    }
    Ok(tree)
}

/// [`parse`], refusing (`None`, noted for the file being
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
    let tree = parse(parser, source)?;
    too_deep(&tree).is_none().then_some(tree)
}

/// The most levels a grammar's scanner may recurse ([`scanner_depth`]). Its
/// frames are small, a few hundred bytes for all functions of a level in an
/// unoptimised build, so [`crate::par::PARSE_STACK`] holds them twice over.
pub const MAX_SCANNER_DEPTH: usize = 50_000;

/// The most levels the C scanner of the grammar `language` can recurse on
/// `source`: OCaml's once per comment opened in a comment, Astro's once per
/// `${` in a template string. Counted as every opening in the file, since
/// only the scanner knows which of them stand in strings. 0 for the other
/// grammars, whose scanners count levels instead.
pub fn scanner_depth(language: &str, source: &[u8]) -> usize {
    let opening = match language {
        "ocaml" | "ocaml_interface" => b"(*",
        "astro" => b"${",
        _ => return 0,
    };
    source.windows(2).filter(|pair| *pair == opening).count()
}

/// `text` unless its elements nest deeper than [`MAX_TREE_DEPTH`], checked
/// before it is parsed: the XML parser (roxmltree) recurses once per
/// element level, with no limit of its own, and the XML readers (Office
/// documents, project files, XAML, Maven POMs) walk elements recursively
/// too. A deeper document is refused with [`TOO_DEEP_ERROR`] and noted for
/// the file being extracted, as [`parse_checked`] does. The nesting is
/// counted as [`xml_depth`] counts it. A document of more elements and
/// attributes than the parser gets through is refused as well
/// ([`MAX_XML_PARTS`]).
const XML_EXPANSION_ERROR: &str = "the entities of the document expand to more than 8 MiB";

pub fn xml_within_depth(text: &str) -> crate::Result<&str> {
    let (deepest, parts, overflow) = xml_counts(text);
    if deepest > MAX_TREE_DEPTH {
        note_too_deep(None, deepest);
        return Err(TOO_DEEP_ERROR.into());
    }
    if overflow {
        return Err(XML_EXPANSION_ERROR.into());
    }
    parts.within()?;
    Ok(text)
}

/// [`xml_within_depth`] for a document whose refusal does not skip the file
/// being extracted (a part of an Office file read only for names or
/// styles): refused the same way, but not noted.
pub fn xml_within_depth_unnoted(text: &str) -> crate::Result<&str> {
    let (deepest, parts, overflow) = xml_counts(text);
    if deepest > MAX_TREE_DEPTH {
        return Err(TOO_DEEP_ERROR.into());
    }
    if overflow {
        return Err(XML_EXPANSION_ERROR.into());
    }
    parts.within()?;
    Ok(text)
}

/// The nesting of the XML `text` and what else its tags take to parse.
fn xml_counts(text: &str) -> (usize, XmlParts, bool) {
    let mut state = XmlDepth::new(text, MAX_TREE_DEPTH);
    let (deepest, _) = state.content(text, true, XML_ENTITY_NESTING);
    (deepest, state.parts, state.entity_overflow)
}

/// The most tags, comments and attributes of an XML document: the parser
/// keeps some 80 bytes for each, and for the text after it.
pub const MAX_XML_PARTS: usize = 1 << 23;
/// The most attributes of one element.
pub const MAX_XML_ATTRIBUTES: usize = 1024;
/// The most names the parser may compare: each attribute of an element with
/// those before it, each prefix with the namespaces in scope, and, where an
/// element declares a namespace, all of those with one another.
pub const MAX_XML_COMPARED: usize = 1 << 31;

/// What the tags of an XML document take to parse, besides their nesting.
#[derive(Default)]
struct XmlParts {
    parts: usize,
    attributes: usize,
    compared: usize,
}

impl XmlParts {
    /// An element with `attributes` attributes of which `declared` declare
    /// a namespace, where `scope` are declared already.
    fn element(&mut self, attributes: usize, declared: usize, scope: usize) {
        let known = scope + declared;
        self.parts += attributes;
        self.attributes = self.attributes.max(attributes);
        self.compared = self
            .compared
            .saturating_add((attributes + 1).saturating_mul(attributes + known));
        if declared > 0 {
            self.compared = self.compared.saturating_add(known.saturating_mul(known));
        }
    }

    fn within(&self) -> crate::Result<()> {
        if self.parts > MAX_XML_PARTS {
            return Err("the document has more than 8,388,608 tags and attributes".into());
        }
        if self.attributes > MAX_XML_ATTRIBUTES {
            return Err("an element of the document has more than 1,024 attributes".into());
        }
        if self.compared > MAX_XML_COMPARED {
            return Err("the document declares too many namespaces and attributes".into());
        }
        Ok(())
    }
}

/// How deep the elements of the XML `text` nest, counted over the tags
/// without recursion and without parsing; the count stops once it passes
/// `stop`. Comments, CDATA sections, processing instructions and quoted
/// attribute values are skipped. The document type declaration is read
/// with its internal subset (whose comments, literals and declarations may
/// hold any `<` or `>`), and a reference to an entity it declares counts
/// the elements the entity's text expands to, at the depth of the
/// reference: a parser that allows a document type expands them.
pub fn xml_depth(text: &str, stop: usize) -> usize {
    XmlDepth::new(text, stop)
        .content(text, true, XML_ENTITY_NESTING)
        .0
}

/// The most bytes the entities of an XML document may expand to, all their
/// references together: where expat, the parser upstream reads XML with,
/// begins to refuse a document that grows a hundredfold.
pub const MAX_XML_EXPANSION: usize = 8 << 20;

/// How many bytes the references of the XML `text` to entities it declares
/// expand to, wherever they stand, an entity in another counted each time:
/// a parser that allows a document type writes each of them out.
pub fn xml_expansion(text: &str) -> usize {
    let mut state = XmlDepth::new(text, MAX_TREE_DEPTH);
    state.content(text, true, XML_ENTITY_NESTING);
    if state.entities.is_empty() {
        return 0;
    }
    state.expansion(text, XML_ENTITY_NESTING, &mut HashMap::new())
}

/// How many entity references deep [`xml_depth`] follows: above the XML
/// parser's own limit (roxmltree refuses references nested more than 10
/// deep, which also ends any entity that refers back to itself), and
/// bounded so that the count itself recurses only that far.
const XML_ENTITY_NESTING: usize = 16;

/// The state of [`xml_depth`]: the general entities of the internal subset
/// (their text as written) and the depth + expanded byte size each expands to
/// with a number of references left to follow, once counted.
struct XmlDepth<'t> {
    text: &'t str,
    entities: HashMap<String, String>,
    depths: HashMap<(String, usize), (usize, usize)>,
    stop: usize,
    parts: XmlParts,
    entity_limit: usize,
    total_entity_bytes: usize,
    entity_overflow: bool,
}

impl<'t> XmlDepth<'t> {
    fn new(text: &'t str, stop: usize) -> Self {
        Self {
            text,
            entities: HashMap::new(),
            depths: HashMap::new(),
            stop,
            parts: XmlParts::default(),
            entity_limit: MAX_XML_EXPANSION,
            total_entity_bytes: 0,
            entity_overflow: false,
        }
    }

    /// The deepest nesting and expanded byte estimate in `text` (the document,
    /// or an entity's text), following entity references `budget` deep.
    fn content(&mut self, text: &str, document: bool, budget: usize) -> (usize, usize) {
        let bytes = text.as_bytes();
        let (mut i, mut depth, mut deepest) = (0usize, 0usize, 0usize);
        let mut expanded_bytes = if document { 0 } else { text.len() };
        if !document && expanded_bytes > self.entity_limit {
            self.entity_overflow = true;
            return (deepest, expanded_bytes);
        }
        // The namespaces declared around each open element that declares
        // some, with its depth.
        let mut scopes = vec![(0usize, 0usize)];
        while i < bytes.len()
            && deepest <= self.stop
            && self.parts.within().is_ok()
            && !self.entity_overflow
        {
            let Some(p) = text[i..].find(['<', '&']) else {
                break;
            };
            self.parts.parts += 1;
            let at = i + p;
            let rest = &bytes[at..];
            if rest[0] == b'&' {
                let end = xml_name_end(bytes, at + 1);
                let name = &text[at + 1..end];
                if end > at + 1
                    && bytes.get(end) == Some(&b';')
                    && !matches!(name, "lt" | "gt" | "amp" | "apos" | "quot")
                {
                    let (ent_depth, ent_bytes) = self.entity(name, budget);
                    deepest = deepest.max(depth + ent_depth);
                    if document {
                        self.total_entity_bytes = self.total_entity_bytes.saturating_add(ent_bytes);
                        if self.total_entity_bytes > self.entity_limit {
                            self.entity_overflow = true;
                            break;
                        }
                    } else {
                        expanded_bytes = expanded_bytes.saturating_add(ent_bytes);
                        if expanded_bytes > self.entity_limit {
                            self.entity_overflow = true;
                            break;
                        }
                    }
                    i = end + 1;
                } else {
                    i = end.max(at + 1);
                }
            } else if rest.starts_with(b"<!--") {
                i = skip_past(text, at + 4, "-->");
            } else if rest.starts_with(b"<![CDATA[") {
                i = skip_past(text, at + 9, "]]>");
            } else if rest.starts_with(b"<?") {
                i = skip_past(text, at + 2, "?>");
            } else if document && rest.starts_with(b"<!DOCTYPE") {
                i = self.doctype(at + 9);
            } else if rest.starts_with(b"<!") {
                i = skip_declaration(text, at + 2);
            } else if rest.starts_with(b"</") {
                if scopes.len() > 1 && scopes.last().is_some_and(|scope| scope.0 >= depth) {
                    scopes.pop();
                }
                depth = depth.saturating_sub(1);
                i = skip_past(text, at + 2, ">");
            } else {
                // An opening tag: to its `>`, charging entity expansion inside
                // quoted attribute values without changing element depth.
                let (mut j, mut quote, mut closed) = (at + 1, None, false);
                let mut attributes = 0;
                while j < bytes.len() && !self.entity_overflow {
                    match (quote, bytes[j]) {
                        (Some(q), b) if b == q => {
                            quote = None;
                            j += 1;
                        }
                        (Some(_), b'&') => {
                            let end = xml_name_end(bytes, j + 1);
                            let name = &text[j + 1..end];
                            if end > j + 1
                                && bytes.get(end) == Some(&b';')
                                && !matches!(name, "lt" | "gt" | "amp" | "apos" | "quot")
                            {
                                let (_ent_depth, ent_bytes) = self.entity(name, budget);
                                if document {
                                    self.total_entity_bytes =
                                        self.total_entity_bytes.saturating_add(ent_bytes);
                                    if self.total_entity_bytes > self.entity_limit {
                                        self.entity_overflow = true;
                                        break;
                                    }
                                } else {
                                    expanded_bytes = expanded_bytes.saturating_add(ent_bytes);
                                    if expanded_bytes > self.entity_limit {
                                        self.entity_overflow = true;
                                        break;
                                    }
                                }
                                j = end + 1;
                            } else {
                                j = end.max(j + 1);
                            }
                        }
                        (Some(_), _) => j += 1,
                        (None, b'"' | b'\'') => {
                            quote = Some(bytes[j]);
                            attributes += 1;
                            j += 1;
                        }
                        (None, b'>') => {
                            closed = true;
                            break;
                        }
                        _ => j += 1,
                    }
                }
                let scope = scopes.last().map_or(0, |scope| scope.1);
                let declared = if attributes > 0 {
                    text[at..j].matches("xmlns").count().min(attributes)
                } else {
                    0
                };
                self.parts.element(attributes, declared, scope);
                if closed && bytes[j - 1] != b'/' {
                    depth += 1;
                    deepest = deepest.max(depth);
                    if declared > 0 {
                        scopes.push((depth, scope + declared));
                    }
                }
                i = (j + 1).min(bytes.len());
            }
        }
        (deepest, expanded_bytes)
    }

    /// The document type declaration from just after `<!DOCTYPE`: the
    /// offset past its closing `>`, its internal subset's entities recorded.
    fn doctype(&mut self, from: usize) -> usize {
        let text = self.text;
        let bytes = text.as_bytes();
        let (mut i, mut quote) = (from, None);
        while i < bytes.len() {
            match (quote, bytes[i]) {
                (Some(q), b) if b == q => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => quote = Some(bytes[i]),
                (None, b'[') => {
                    i = self.internal_subset(i + 1);
                    continue;
                }
                (None, b'>') => return i + 1,
                _ => {}
            }
            i += 1;
        }
        bytes.len()
    }

    /// The internal subset from just after its `[`: the offset past its
    /// `]`.
    fn internal_subset(&mut self, from: usize) -> usize {
        let text = self.text;
        let bytes = text.as_bytes();
        let mut i = from;
        while i < bytes.len() {
            let rest = &bytes[i..];
            if rest[0] == b']' {
                return i + 1;
            } else if rest.starts_with(b"<!--") {
                i = skip_past(text, i + 4, "-->");
            } else if rest.starts_with(b"<?") {
                i = skip_past(text, i + 2, "?>");
            } else if rest.starts_with(b"<!ENTITY") {
                i = self.entity_declaration(i + 8);
            } else if rest.starts_with(b"<!") {
                i = skip_declaration(text, i + 2);
            } else {
                i += 1;
            }
        }
        bytes.len()
    }

    /// `<!ENTITY` from just after the keyword: a general entity with a
    /// literal value is recorded (the first declaration of a name counts,
    /// as in a parser); the offset past the declaration's `>`.
    fn entity_declaration(&mut self, from: usize) -> usize {
        let text = self.text;
        let bytes = text.as_bytes();
        let skip_space = |mut i: usize| {
            while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
                i += 1;
            }
            i
        };
        let mut i = skip_space(from);
        let parameter = bytes.get(i) == Some(&b'%');
        if parameter {
            i = skip_space(i + 1);
        }
        let end = xml_name_end(bytes, i);
        let name = &text[i..end];
        i = skip_space(end);
        if let Some(&quote) = bytes.get(i).filter(|b| matches!(**b, b'"' | b'\'')) {
            let close = text[i + 1..]
                .find(char::from(quote))
                .map_or(bytes.len(), |p| i + 1 + p);
            if !parameter && !name.is_empty() && close < bytes.len() {
                // Kept as written: the parser reads the text of an entity
                // where it is referenced, so a character reference in it
                // stays a character, never markup.
                let value = text[i + 1..close].to_string();
                self.entities.entry(name.to_string()).or_insert(value);
            }
            i = (close + 1).min(bytes.len());
        }
        skip_declaration(text, i)
    }

    /// The bytes that the references in `text` expand to, `budget` deep;
    /// `known` holds what each entity expands to with a budget.
    fn expansion(
        &self,
        text: &str,
        budget: usize,
        known: &mut HashMap<(String, usize), usize>,
    ) -> usize {
        let bytes = text.as_bytes();
        let mut total = 0usize;
        for (at, _) in text.match_indices('&') {
            let end = xml_name_end(bytes, at + 1);
            let name = &text[at + 1..end];
            if budget == 0 || bytes.get(end) != Some(&b';') {
                continue;
            }
            let Some(value) = self.entities.get(name) else {
                continue;
            };
            let key = (name.to_string(), budget);
            let size = match known.get(&key) {
                Some(size) => *size,
                None => {
                    let inner = self.expansion(value, budget - 1, known);
                    let size = inner.saturating_add(value.len());
                    known.insert(key, size);
                    size
                }
            };
            total = total.saturating_add(size);
        }
        total
    }

    /// How deep the elements of entity `name`'s text nest when `budget`
    /// references may still be followed (0 for an entity not declared, or
    /// with no budget left: the parser refuses a document whose references
    /// nest that deep).
    fn entity(&mut self, name: &str, budget: usize) -> (usize, usize) {
        if budget == 0 || self.entity_overflow {
            return (0, 0);
        }
        let key = (name.to_string(), budget);
        if let Some(&cached) = self.depths.get(&key) {
            return cached;
        }
        let result = match self.entities.remove(name) {
            Some(value) => {
                let result = self.content(&value, false, budget - 1);
                self.entities.insert(name.to_string(), value);
                result
            }
            None => (0, 0),
        };
        self.depths.insert(key, result);
        result
    }
}

/// The offset past the first `end` at or after `from` (the end of `text`
/// without one).
fn skip_past(text: &str, from: usize, end: &str) -> usize {
    text.get(from..)
        .and_then(|rest| rest.find(end))
        .map_or(text.len(), |p| from + p + end.len())
}

/// The offset past the `>` that ends a markup declaration, from `from`,
/// past quoted literals.
fn skip_declaration(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let (mut i, mut quote) = (from, None);
    while i < bytes.len() {
        match (quote, bytes[i]) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(bytes[i]),
            (None, b'>') => return i + 1,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// The end of the XML name that starts at `from` (`from` itself when none
/// does); every byte of a multibyte character counts as a name byte.
fn xml_name_end(bytes: &[u8], from: usize) -> usize {
    let mut i = from;
    while bytes.get(i).is_some_and(|&b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-') || b >= 0x80
    }) {
        i += 1;
    }
    i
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
    /// A parse that takes longer than its limit gives no tree, and the parser
    /// reads the next text from its start.
    #[test]
    fn a_parse_past_its_time_gives_no_tree() {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .unwrap();
        let long = "x = f(1, 2)\n".repeat(20_000);
        let none = std::time::Duration::ZERO;
        assert!(super::parse_for(&mut parser, long.as_bytes(), none).is_none());
        let tree = super::parse(&mut parser, "y = 1\n").unwrap();
        assert_eq!(tree.root_node().end_byte(), 6);
        assert!(!tree.root_node().has_error());
        let tree = super::parse(&mut parser, &long).unwrap();
        assert_eq!(tree.root_node().end_byte(), long.len());
        assert!(super::parse_time(0) >= std::time::Duration::from_secs(10));
    }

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

    /// The XML nesting count before parsing: comments, literals and
    /// declarations of the internal subset hold no elements; entities count
    /// where they are referenced, as the parser expands them.
    #[test]
    fn xml_depth_counts_what_the_parser_nests() {
        let deep = |n: usize| format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
        assert_eq!(xml_depth("<r><a/><b><c>x</c></b></r>", 900), 3);
        assert_eq!(
            xml_depth(
                "<r a='>' b=\"<\"><!-- <x><x> --><![CDATA[<y>]]><?p <z>?></r>",
                900
            ),
            1
        );
        let subset = format!(
            "<!DOCTYPE r [<!-- > {0} --><!ENTITY e \"a > {0}\"><!ATTLIST r x CDATA \"<q>\">]><r></r>",
            "<a>".repeat(900)
        );
        assert_eq!(xml_depth(&subset, 900), 1);
        let chained = format!(
            "<!DOCTYPE r [<!ENTITY i \"{}\"><!ENTITY o \"<b>&i;</b>\">]><r><s>&o;</s></r>",
            deep(10)
        );
        assert_eq!(xml_depth(&chained, 900), 2 + 1 + 10);
        // A comment opened in one entity's text and closed in another's
        // hides nothing.
        let hidden = format!(
            "<!DOCTYPE r [<!ENTITY a \"x><!--\"><!ENTITY d \"{}\"><!ENTITY c \"-->\">]><r>&d;</r>",
            deep(50)
        );
        assert_eq!(xml_depth(&hidden, 900), 51);
        // Character references stay characters; an entity that refers to
        // itself, or an undeclared one, adds nothing.
        let quiet = "<!DOCTYPE r [<!ENTITY t \"&#60;a&#62;&t;\">]><r>&t;&u;&lt;</r>";
        assert_eq!(xml_depth(quiet, 900), 1);
        // The count stops once it passes the limit given.
        assert!(xml_depth(&deep(100_000), 10) <= 12);
        assert!(xml_within_depth(&deep(MAX_TREE_DEPTH + 1)).is_err());
        assert!(xml_within_depth_unnoted(&deep(MAX_TREE_DEPTH + 1)).is_err());
        assert!(xml_within_depth(&deep(MAX_TREE_DEPTH)).is_ok());
    }

    #[test]
    fn xml_expansion_counts_every_reference() {
        let document = |entities: &str, body: &str| {
            xml_expansion(&format!("<!DOCTYPE r [{entities}]><r>{body}</r>"))
        };
        assert_eq!(xml_expansion("<r>&amp;&#60;</r>"), 0);
        assert_eq!(document("<!ENTITY a 'xyz'>", "&lt;&b;& a;"), 0);
        assert_eq!(document("<!ENTITY a 'xyz'>", "&a;<b c='&a;'/>"), 6);
        let nested = "<!ENTITY a 'xyz'><!ENTITY b '&a;&a;'>";
        // Those in the declaration count too.
        assert_eq!(document(nested, "&b;"), 6 + (3 + 3) + (3 + 3));
        // Ten entities of ten references each, and one that names itself.
        let ladder: String = (1..=9)
            .map(|i| format!("<!ENTITY l{i} '{}'>", format!("&l{};", i - 1).repeat(10)))
            .collect();
        let ladder = format!("<!ENTITY l0 'lol'>{ladder}");
        assert!(document(&ladder, "&l9;") > 3_000_000_000);
        assert!(document("<!ENTITY a '&a;x'>", "&a;") < 200);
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
