// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/sln.py
//! Native filesystem helpers for the translated application modules.
use std::cell::RefCell;
use std::collections::HashSet;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn read_text_lossy(path: &Path) -> io::Result<String> {
    crate::extractors::parse_cache::read(path).map(|bytes| {
        String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
    })
}

/// Whether `path` names, on Windows, something other than a local drive:
/// it begins with two path separators of either kind (`\\host\share`,
/// `//host/share`, `\\?\UNC\host\share`, a device such as `\\.\pipe\x`)
/// or with the NT prefix `\??\`, except for a drive in those spellings
/// (`\\?\C:\`, `\\.\C:\`, `\??\C:\`). Opening, reading or resolving a
/// path on another machine makes Windows connect to that host and offer the
/// user's credentials (GHSA-g6c9-j4vm-mwq4), so a path that a scanned file
/// names is refused in this form before any filesystem call ([`may_look_at`]).
/// Elsewhere such a path is local, but no repository needs one.
pub fn is_unc_like(path: &Path) -> bool {
    remote_spelling(path.as_os_str().as_encoded_bytes())
}

/// [`is_unc_like`] on the bytes of a path.
pub fn remote_spelling(bytes: &[u8]) -> bool {
    let sep = |b: u8| b == b'\\' || b == b'/';
    if bytes.len() < 2 || !sep(bytes[0]) {
        return false;
    }
    let nt = bytes.len() >= 4 && bytes[1] == b'?' && bytes[2] == b'?' && sep(bytes[3]);
    if !nt && !sep(bytes[1]) {
        return false;
    }
    let local_namespace = bytes.len() >= 4 && matches!(bytes[2], b'?' | b'.') && sep(bytes[3]);
    if !nt && !local_namespace {
        return true;
    }
    let rest = &bytes[4..];
    // A drive with its folder separator: `C:\`, not the raw volume `C:`.
    let drive = rest.len() >= 3 && rest[0].is_ascii_alphabetic() && rest[1] == b':' && sep(rest[2]);
    // A local volume by its GUID, with its folder separator
    // (`\\?\Volume{...}\`): a volume mounted on a folder, such as a Dev Drive.
    let volume = rest.len() > 7
        && rest[..7].eq_ignore_ascii_case(b"volume{")
        && rest
            .iter()
            .position(|b| *b == b'}')
            .is_some_and(|at| rest.get(at + 1).copied().is_some_and(sep));
    // Windows normalises a `\\.\` path, and the NT prefix is passed on as it
    // is, so `..` there can climb out of the drive (`\\.\C:\..\UNC\host`).
    // Only the exact bytes `\\?\` make a verbatim path, which is not
    // normalised and stays on the drive; `//?/` is normalised like `\\.\`.
    let verbatim = !nt && &bytes[..4] == br"\\?\";
    let climbs = !verbatim && rest.split(|b| sep(*b)).any(|part| part == b"..");
    !(drive || volume) || climbs
}

/// The roots of the scans in progress in this process ([`begin_scan`]).
static SCANS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// A scan in progress, for [`may_look_at`]; dropping it ends the scan.
#[must_use = "the scan ends when the scope is dropped"]
pub struct ScanScope(Option<PathBuf>);
impl Drop for ScanScope {
    fn drop(&mut self) {
        if let Some(root) = self.0.take() {
            let mut scans = SCANS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = scans.iter().position(|r| *r == root) {
                scans.swap_remove(index);
            }
            // Only when the last scan of this root ends: an extractor's own
            // scan of a file inside a running scan changes nothing.
            if !scans.contains(&root) {
                SCAN_GENERATION.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}
/// Begin a scan of `root`: until the scope is dropped, every thread treats
/// a path on another machine as [`may_look_at`] does during a scan. Process
/// wide, so the passes after extraction (assembly, normalisation, caches)
/// and other threads are covered as well as the extractor's own thread.
#[must_use = "the scan ends when the scope is dropped"]
pub fn begin_scan(root: &Path) -> ScanScope {
    let root = crate::detect_ignore::absolute_lexical(root);
    let mut scans = SCANS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !scans.contains(&root) {
        SCAN_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
    scans.push(root.clone());
    ScanScope(Some(root))
}

/// An extraction root its caller named (`ExtractOptions::root`): as given
/// (absolute) and with links resolved.
#[derive(Clone, Debug)]
pub(crate) struct NamedPaths {
    pub(crate) spelled: PathBuf,
    pub(crate) resolved: PathBuf,
}

impl NamedPaths {
    /// `root` as given and resolved.
    pub(crate) fn of(root: &Path) -> Self {
        let spelled = crate::detect_ignore::absolute_lexical(root);
        let resolved = resolve_missing(&spelled).unwrap_or_else(|_| spelled.clone());
        Self { spelled, resolved }
    }

    /// Whether `path` (absolute) lies in the root, compared as spelled or,
    /// with `real` its resolved form, with links resolved.
    pub(crate) fn holds(&self, path: &Path, real: Option<&Path>) -> bool {
        lexically_within(&self.spelled, path)
            || real.is_some_and(|real| {
                lexically_within(&self.spelled, real) || real.starts_with(&self.resolved)
            })
    }
}

thread_local! {
    /// The root the caller named for the extraction running on this thread
    /// ([`name_root`]); work moved to another thread carries it
    /// ([`crate::par::with_parse_stack`]).
    static NAMED_ROOT: RefCell<Option<NamedPaths>> = const { RefCell::new(None) };
}

/// An extraction whose root its caller named, for [`named_root`]; dropping
/// it restores what the thread had before. It stays on the thread that
/// made it (not `Send`): dropped on another, it would restore that
/// thread's state instead.
#[must_use = "the root stops counting as named when the scope is dropped"]
pub struct NamedRoot(
    Option<Option<NamedPaths>>,
    std::marker::PhantomData<*const ()>,
);
impl Drop for NamedRoot {
    fn drop(&mut self) {
        if let Some(outer) = self.0.take() {
            NAMED_ROOT.with(|named| *named.borrow_mut() = outer);
        }
    }
}

/// Record, for this thread until the scope is dropped, that the caller of
/// the extraction running here named `root` as its root: a reader that
/// looks beyond a file for its project (the Shopify theme root) stops at it.
/// It belongs to this extraction alone: another extraction of the same
/// folder, on another thread, is not affected.
pub fn name_root(root: &Path) -> NamedRoot {
    carry_named_root(Some(NamedPaths::of(root)))
}

/// Make `named` this thread's named root ([`name_root`]), as the thread
/// that handed work over had it.
pub(crate) fn carry_named_root(named: Option<NamedPaths>) -> NamedRoot {
    NamedRoot(
        Some(NAMED_ROOT.with(|slot| slot.replace(named))),
        std::marker::PhantomData,
    )
}

/// The root the caller of this thread's extraction named, if any.
pub(crate) fn named_root() -> Option<NamedPaths> {
    NAMED_ROOT.with(|named| named.borrow().clone())
}

/// Whether a reader may look at `path` (GHSA-g6c9-j4vm-mwq4). A local path
/// may always be looked at. One on another machine ([`is_unc_like`]) only
/// while no scan is in progress and it is on a share the user chose
/// ([`crate::stored_paths::is_chosen`]: the working folder's, one in the
/// arguments or the environment, or that of a folder given to
/// [`share_home`]), or when it lies inside the scan root and that root is
/// itself on a network share the user chose. [`crate::inputs`], [`resolve_missing`] and the realpath cache call
/// this before any filesystem call, so a path a scanned file names never
/// reaches another machine.
pub fn may_look_at(path: &Path) -> bool {
    if !is_unc_like(path) {
        return true;
    }
    // An extractor's own scan root decides for its thread; the process-wide
    // scans decide elsewhere (assembly and the passes after it).
    if let Some(root) = crate::extractors::markdown::active_scan_root() {
        return is_unc_like(&root) && lexically_within(&root, path);
    }
    let scans = SCANS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (scans.is_empty() && crate::stored_paths::is_chosen(path))
        || scans
            .iter()
            .any(|root| is_unc_like(root) && lexically_within(root, path))
}

/// Whether `path` is `root` or below it, compared as normalised text (no
/// filesystem call).
pub fn lexically_within(root: &Path, path: &Path) -> bool {
    let text = |p: &Path| {
        let text = crate::paths::normpath(&path_string(p));
        // Windows compares paths without regard to case.
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    let (root, path) = (text(root), text(path));
    // On Unix, the root folder `/` holds every path but the `//` spelling.
    if cfg!(unix) && root == "/" {
        return path.starts_with('/') && !path.starts_with("//");
    }
    let root = root.trim_end_matches(['/', '\\']);
    if root.is_empty() {
        return false;
    }
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with(['/', '\\']))
}

/// Whether `path`, through a symbolic link anywhere on the way (its last
/// part or a folder above it), leads to another machine ([`resolve_missing`]
/// refuses it): following it with `is_dir` or `exists` would connect there.
/// Only the links themselves are read.
pub fn link_points_remote(path: &Path) -> bool {
    resolve_missing(path).is_err_and(|e| is_refusal(&e))
}

/// Options for every git run in a repository being indexed: git does not
/// take the folder itself for a bare repository it finds there (whose config
/// an archive could ship), and does not start a file-system monitor that a
/// shipped config names.
pub const GIT_SAFE_ARGS: [&str; 4] = [
    "-c",
    "safe.bareRepository=explicit",
    "-c",
    "core.fsmonitor=false",
];

/// Whether a folder entry is a symbolic link to another machine: a walk
/// skips it rather than follow it with `is_dir` or `metadata`
/// (GHSA-g6c9-j4vm-mwq4). Only links are resolved.
pub fn entry_points_remote(entry: &std::fs::DirEntry) -> bool {
    entry.file_type().is_ok_and(|kind| kind.is_symlink()) && link_points_remote(&entry.path())
}

/// Forget the folders every thread has found free of links to another
/// machine ([`may_follow`]), for work outside a scan that must see links
/// made since (each watch batch and rebuild).
pub fn forget_link_checks() {
    SCAN_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Bumped whenever a scan of a new root begins or the last scan of a root
/// ends, and by [`forget_link_checks`], so the folders each thread has
/// found free of links to another machine ([`may_follow`]) are checked again.
static SCAN_GENERATION: AtomicU64 = AtomicU64::new(0);

/// [`SCAN_GENERATION`]: answers cached against it hold until a scan begins
/// or ends or [`forget_link_checks`] runs.
pub(crate) fn scan_generation() -> u64 {
    SCAN_GENERATION.load(Ordering::Relaxed)
}
thread_local! {
    static LINK_FREE: RefCell<(u64, HashSet<PathBuf>)> = RefCell::new((0, HashSet::new()));
}

/// [`may_look_at`], and no symbolic link on the way to `path` leads to
/// another machine, so a check such as `is_file` may follow it. Inside the
/// scan root that `path` lies in, every part below the root is checked; the
/// root and the folders above it are the user's choice. A path in no scan
/// root is checked whole. Each part already found plain is remembered by the
/// thread until a scan begins or ends or [`forget_link_checks`] runs, so
/// repeated checks under the same folders read nothing.
pub fn may_follow(path: &Path) -> bool {
    // Checked as spelled (Windows applies `..` in a `\\.\` path before the
    // drive is known) and on the absolute path, as [`resolve_missing`]
    // checks it: a relative one under a working folder on a share is on
    // that share.
    if !may_look_at(path) {
        return false;
    }
    let path = crate::detect_ignore::absolute_lexical(path);
    if !may_look_at(&path) {
        return false;
    }
    let skip = scan_root_of(&path).map_or(0, |root| root.components().count());
    let generation = SCAN_GENERATION.load(Ordering::Relaxed);
    LINK_FREE.with(|known| {
        let mut known = known.borrow_mut();
        if known.0 != generation || known.1.len() > 200_000 {
            *known = (generation, HashSet::new());
        }
        let mut current = PathBuf::new();
        for (index, part) in path.components().enumerate() {
            current.push(part);
            if index < skip || !matches!(part, Component::Normal(_)) || known.1.contains(&current) {
                continue;
            }
            match std::fs::symlink_metadata(&current) {
                // Nothing below a missing part exists to be followed.
                Err(_) => return true,
                Ok(meta) if meta.file_type().is_symlink() && link_points_remote(&current) => {
                    return false;
                }
                Ok(_) => {
                    known.1.insert(current.clone());
                }
            }
        }
        true
    })
}

/// The scan root `path` (absolute, normalised) lies in: the thread's own when
/// it has one, otherwise a process-wide one.
pub(crate) fn scan_root_of(path: &Path) -> Option<PathBuf> {
    if let Some(root) = crate::extractors::markdown::active_scan_root() {
        let root = crate::detect_ignore::absolute_lexical(&root);
        return lexically_within(&root, path).then_some(root);
    }
    SCANS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|root| lexically_within(root, path))
        .cloned()
}

/// [`scan_root_of`] for `path` (absolute) as spelled or, with `real` its
/// resolved form, with links resolved on either side: a scan begun through
/// a link holds the files under the folder it names. Of several scans that
/// hold it (a folder and a repository inside it, scanned at once), the
/// deepest, by its root with links resolved, is the one it lies in.
pub(crate) fn scan_root_holding(path: &Path, real: Option<&Path>) -> Option<PathBuf> {
    // The thread's own scan root decides alone, as in `scan_root_of`.
    let roots = match crate::extractors::markdown::active_scan_root() {
        Some(root) => vec![crate::detect_ignore::absolute_lexical(&root)],
        None => SCANS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    };
    let several = roots.len() > 1;
    let mut deepest: Option<(usize, PathBuf)> = None;
    for root in roots {
        let lexical =
            lexically_within(&root, path) || real.is_some_and(|real| lexically_within(&root, real));
        // Resolved only when it decides whether the scan holds `path`, or
        // which of several scans is the deepest.
        let resolved = (several || !lexical)
            .then(|| resolve_missing(&root).ok())
            .flatten();
        let holds = lexical
            || real.is_some_and(|real| {
                resolved
                    .as_ref()
                    .is_some_and(|resolved| real.starts_with(resolved))
            });
        if !holds {
            continue;
        }
        let depth = resolved.as_ref().unwrap_or(&root).components().count();
        if deepest.as_ref().is_none_or(|(most, _)| depth > *most) {
            deepest = Some((depth, root));
        }
    }
    deepest.map(|(_, root)| root)
}

/// Read a file whose path, or a link on the way to it, a scanned repository
/// may have chosen: resolved first ([`resolve_missing`] refuses a link to
/// another machine), then read only when [`may_look_at`] allows the result.
pub fn read_local(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = open_local(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    // A size hint only: a sparse or lying size that cannot be allocated is
    // no reason to abort (`read_to_end` reports running out of memory).
    let _ = bytes.try_reserve_exact(usize::try_from(meta.len()).unwrap_or(0));
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Read up to `max_bytes` from a regular local file without following symlinks
/// at the leaf, inside an active scan root, or remote/network paths, failing
/// with `InvalidData` if larger.
pub fn read_local_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    if !may_follow(path) {
        return Err(refused());
    }
    let abs = crate::detect_ignore::absolute_lexical(path);
    if let Some(root) = scan_root_of(&abs) {
        let skip = root.components().count();
        let mut cur = PathBuf::new();
        for (idx, part) in abs.components().enumerate() {
            cur.push(part);
            if idx >= skip
                && matches!(part, Component::Normal(_))
                && std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(refused());
            }
        }
    }
    let lmeta = std::fs::symlink_metadata(path)?;
    if lmeta.file_type().is_symlink() {
        return Err(refused());
    }
    if !lmeta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    read_bounded(open_no_follow(path)?, max_bytes)
}

/// [`read_local_bounded`] for a source file of a scan: a link is followed
/// when what it names lies inside the scan root, as detection lists such a
/// file. Any other link is refused.
pub fn read_source_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    if !may_follow(path) {
        return Err(refused());
    }
    let real = resolve_missing(path)?;
    let abs = crate::detect_ignore::absolute_lexical(path);
    let inside = scan_root_holding(&abs, Some(&real))
        .and_then(|root| resolve_missing(&root).ok())
        .is_some_and(|root| real.starts_with(root));
    if inside {
        return read_bounded(open_no_follow(&real)?, max_bytes);
    }
    read_local_bounded(path, max_bytes)
}

/// Up to `max_bytes` of the regular file `file`, failing with `InvalidData`
/// if it is larger.
fn read_bounded(file: std::fs::File, max_bytes: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    let hint = usize::try_from(meta.len().min(max_bytes)).unwrap_or(0);
    let _ = bytes.try_reserve_exact(hint);
    let limit = max_bytes.saturating_add(1);
    file.take(limit).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds maximum size of {max_bytes} bytes"),
        ));
    }
    Ok(bytes)
}

/// `FILE_FLAG_OPEN_REPARSE_POINT`: open a symbolic link or junction itself
/// rather than what it names.
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
/// `FILE_ATTRIBUTE_REPARSE_POINT`.
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Open a file for reading as [`read_local`] reads it: resolved first
/// ([`resolve_missing`] refuses a link to another machine), then the
/// resolved path is opened without following a link at its last part
/// (`O_NOFOLLOW` on Unix, `FILE_FLAG_OPEN_REPARSE_POINT` on Windows, with
/// the handle's own metadata checked). A link that appeared there after
/// the resolution is refused ([`is_refusal`]) instead of being followed.
/// A folder above the last part replaced by a link between the two steps
/// is still followed (the open goes by path).
pub fn open_local(path: &Path) -> io::Result<std::fs::File> {
    let real = resolve_missing(path)?;
    if !may_look_at(&real) {
        return Err(refused());
    }
    open_no_follow(&real)
}

/// Open `real` for reading without following a symbolic link at its last
/// part: such a link is refused ([`is_refusal`]). The folders above it are
/// the caller's to have checked (for example with [`may_follow`]).
pub fn open_no_follow(real: &Path) -> io::Result<std::fs::File> {
    if !may_look_at(real) {
        return Err(refused());
    }
    open_no_follow_unchecked(real)
}

/// [`open_no_follow`] without [`may_look_at`]: for a path the user chose.
fn open_no_follow_unchecked(real: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Not blocking either: a named pipe a repository ships in a file's
        // place would otherwise hang the open until a writer comes. A
        // regular file reads as usual.
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match options.open(real) {
        Ok(file) => file,
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(nix::libc::ELOOP) => return Err(refused()),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let meta = file.metadata()?;
        if meta.file_type().is_symlink() {
            return Err(refused());
        }
        // Another kind of reparse point (a cloud placeholder, a
        // deduplicated file) is not a link: it is opened as usual so that
        // its content is read.
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            drop(file);
            return std::fs::File::open(real);
        }
    }
    Ok(file)
}

/// The error [`open_write_no_follow`] returns for a symbolic link at the
/// name it was to write.
fn link_not_written(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "{} is a symbolic link; nothing is written through it",
            path.display()
        ),
    )
}

/// Whether `path` itself (not what it names) is a symbolic link, a Windows
/// junction included.
pub fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Whether a folder in Graphicle's output folder `out` is Graphicle's own to
/// write in and to clear: no part below `out` on the way to `folder` is a
/// symbolic link (a Windows junction included). A repository can ship such a
/// link (`.graphicle/wiki -> ../../notes`), and what lies behind it is not
/// this project's. `out` itself may be a link, one the user made to keep the
/// output elsewhere, and so may a folder the user names. A part that does
/// not exist yet is fine. The error names the link.
pub fn own_output_folder(out: &Path, folder: &Path) -> io::Result<()> {
    let below = folder.strip_prefix(out).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not below {}", folder.display(), out.display()),
        )
    })?;
    let mut part = out.to_path_buf();
    for name in below.components() {
        part.push(name);
        if is_link(&part) {
            return Err(link_not_written(&part));
        }
    }
    Ok(())
}

/// Open `path` for writing as `requested` says (create, truncate, append),
/// without following a symbolic link at its last part: a link there (a
/// junction too) is refused, never written through, so a name in an output
/// folder that a repository shipped as a link to `.git/config` changes
/// nothing there. A named pipe there is not waited on. The folders above
/// the name are the caller's to have checked.
pub fn open_write_no_follow(
    path: &Path,
    requested: &std::fs::OpenOptions,
) -> io::Result<std::fs::File> {
    if is_link(path) {
        return Err(link_not_written(path));
    }
    // An existing reparse point that is no link (a cloud placeholder, a
    // deduplicated file) cannot be overwritten through a handle that opens
    // the reparse point itself: it is opened as usual.
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && !meta.file_type().is_symlink()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return requested.open(path);
        }
    }
    let mut options = requested.clone();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(nix::libc::ELOOP) => {
            return Err(link_not_written(path));
        }
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let meta = file.metadata()?;
        if meta.file_type().is_symlink() {
            return Err(link_not_written(path));
        }
        // Another kind of reparse point (a cloud placeholder) is no link:
        // it is opened as usual.
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            drop(file);
            return requested.open(path);
        }
    }
    Ok(file)
}

/// Write `bytes` to `path` as a regular file (created or truncated), never
/// through a symbolic link at its last part ([`open_write_no_follow`]).
pub fn write_no_follow(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    open_write_no_follow(path, &options)?.write_all(bytes)
}

/// Read `path` as text without following a symbolic link at its last part
/// (refused, [`is_refusal`]). The folders above it are the caller's to
/// have checked.
pub fn read_text_no_follow(path: &Path) -> io::Result<String> {
    use std::io::Read;
    if is_link(path) {
        return Err(refused());
    }
    let mut file = open_no_follow_unchecked(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

/// The metadata of `path` without following a link to another machine:
/// resolved first ([`resolve_missing`]), then the resolved path's own
/// metadata, refused should its last part have become a link meanwhile.
pub fn local_metadata(path: &Path) -> io::Result<std::fs::Metadata> {
    let real = resolve_missing(path)?;
    if !may_look_at(&real) {
        return Err(refused());
    }
    let meta = std::fs::symlink_metadata(&real)?;
    if meta.file_type().is_symlink() {
        return Err(refused());
    }
    Ok(meta)
}

/// Whether an output folder (`.graphicle/` or the one configured), which a
/// repository can ship, leads to another machine: the folder itself, through
/// a link on the way, or one of its entries is a link to another machine.
/// Graphicle then neither reads nor writes there (GHSA-g6c9-j4vm-mwq4). Only
/// the folder's own entries are listed; a folder with more than
/// [`OUTPUT_ENTRIES_CHECKED`] entries counts as leading away.
pub fn output_leads_away(out: &Path) -> bool {
    if chosen_folder_leads_away(out) {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(out) else {
        return false;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        count += 1;
        // An entry's link is judged as the folder is (the user's choice): a
        // link on the folder's own share is no link away, during a scan of
        // another folder too.
        if count > OUTPUT_ENTRIES_CHECKED
            || (entry.file_type().is_ok_and(|kind| kind.is_symlink())
                && chosen_folder_leads_away(&entry.path()))
        {
            return true;
        }
    }
    false
}
/// Whether a folder the user named (a watched, served or output folder)
/// leads to another machine through a symbolic link on the way: a link from
/// a local folder to another machine, or from a folder on a share to another
/// share. Unlike [`link_points_remote`], a folder on a share is not refused
/// for its own spelling while a scan of another folder runs: the user chose
/// it. Only the links on the way are read.
pub fn chosen_folder_leads_away(folder: &Path) -> bool {
    let absolute = crate::detect_ignore::absolute_lexical(folder);
    let share = share_of(&absolute);
    EXPANSIONS.with(|count| count.set(0));
    resolve_inner(
        &absolute,
        &mut HashSet::new(),
        Home::chosen(share.as_deref()),
    )
    .is_err_and(|error| is_refusal(&error))
}
/// The share (`//server/share`, lower case) a folder the user named lies on,
/// as spelled (made absolute, not resolved); `None` for a local folder.
/// Links cannot move a folder off that share: [`resolve_missing`] and
/// [`chosen_folder_leads_away`] refuse a link from it to another share.
/// The share is recorded as the user's choice, so [`may_look_at`] admits it
/// from here on: never call this with a folder that a file of the project
/// names.
pub fn share_home(folder: &Path) -> Option<String> {
    let share = share_of(&crate::detect_ignore::absolute_lexical(folder));
    if let Some(share) = &share {
        crate::stored_paths::choose_share(share);
    }
    share
}
/// Whether `path`, a path a repository named (a git pointer, a config
/// value) or one git printed, is on another machine than the share `home`
/// ([`share_home`] of the folder the user chose): any network spelling when
/// that folder is local, and on a share any path on another host or share,
/// or one with a `..` part, which Windows may apply to the text before
/// the share is known (`\\.\UNC\host\share\..\..\other`). A path on the
/// user's own share reaches no machine the user did not choose
/// (GHSA-g6c9-j4vm-mwq4).
pub fn leaves_share(home: Option<&str>, path: &Path) -> bool {
    spelling_leaves_share(home, path.as_os_str().as_encoded_bytes())
}
/// [`leaves_share`] on the bytes of a path; text that is not Unicode leaves
/// the share.
pub fn spelling_leaves_share(home: Option<&str>, bytes: &[u8]) -> bool {
    if !remote_spelling(bytes) {
        return false;
    }
    let Some(home) = home else {
        return true;
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return true;
    };
    text.split(['/', '\\']).any(|part| part == "..")
        || share_of(Path::new(text)).as_deref() != Some(home)
}
/// Read a file the user chose (git's user-wide excludes file under a home
/// folder on a share, for example), during a scan of another folder as well:
/// unlike [`read_local`], a file on a share is not refused for its own
/// spelling, but a link on the way that leads to another machine is, as
/// [`chosen_folder_leads_away`] decides. The resolved path is opened
/// without following a link at its last part ([`open_no_follow`]).
pub fn read_chosen(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let absolute = crate::detect_ignore::absolute_lexical(path);
    let share = share_of(&absolute);
    EXPANSIONS.with(|count| count.set(0));
    let real = resolve_inner(
        &absolute,
        &mut HashSet::new(),
        Home::chosen(share.as_deref()),
    )
    .map(unverbatim)?;
    // Resolving does not leave the share; checked again on the result.
    if is_unc_like(&real) && share_of(&real) != share {
        return Err(refused());
    }
    let mut file = open_no_follow_unchecked(&real)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}
thread_local! {
    static OUTPUT_FOLDERS: RefCell<(u64, std::collections::HashMap<PathBuf, bool>)> =
        RefCell::new((0, std::collections::HashMap::new()));
}
/// Whether an output or cache folder may be used: it does not lead to
/// another machine through a link on the way
/// ([`chosen_folder_leads_away`]), so a folder the user configured on a
/// share stays usable during a scan while one a repository shipped as a
/// link elsewhere does not. Remembered per thread until a scan begins or
/// ends or [`forget_link_checks`] runs.
pub fn may_use_output(folder: &Path) -> bool {
    let folder = crate::detect_ignore::absolute_lexical(folder);
    let generation = SCAN_GENERATION.load(Ordering::Relaxed);
    let cached = OUTPUT_FOLDERS.with(|known| {
        let known = known.borrow();
        if known.0 == generation {
            known.1.get(&folder).copied()
        } else {
            None
        }
    });
    if let Some(usable) = cached {
        return usable;
    }
    let usable = !chosen_folder_leads_away(&folder);
    OUTPUT_FOLDERS.with(|known| {
        let mut known = known.borrow_mut();
        if known.0 != generation || known.1.len() > 10_000 {
            *known = (generation, std::collections::HashMap::new());
        }
        known.1.insert(folder, usable);
    });
    usable
}
/// The most entries [`output_leads_away`] lists in an output folder.
pub const OUTPUT_ENTRIES_CHECKED: usize = 1_000_000;

/// `//server/share` (lower case) of a path on another machine
/// ([`is_unc_like`]), in any of its spellings; `None` for a local path.
fn share_of(path: &Path) -> Option<String> {
    if !is_unc_like(path) {
        return None;
    }
    let text = path_string(path).replace('\\', "/").to_lowercase();
    let text = text.trim_start_matches('/');
    let text = ["?/unc/", "./unc/", "??/unc/"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .unwrap_or(text);
    let mut parts = text.split('/').filter(|part| !part.is_empty());
    Some(format!("//{}/{}", parts.next()?, parts.next()?))
}

/// What a refused path's error carries, so [`is_refusal`] tells it from an
/// ordinary permission error.
#[derive(Debug)]
struct Refused;
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a path on another machine named by a scanned file is not looked at")
    }
}
impl std::error::Error for Refused {}

/// The error a reader returns for a path [`may_look_at`] refuses.
pub fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, Refused)
}

/// Whether `error` is a [`refused`] path's, not another failure.
pub fn is_refusal(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Refused>())
}

pub fn path_string(path: &Path) -> String {
    #[cfg(not(windows))]
    {
        crate::path_syntax::posix_join(&crate::path_syntax::posix_parts(&path.to_string_lossy()))
    }
    #[cfg(windows)]
    {
        crate::path_syntax::windows_posix(&path.to_string_lossy())
    }
}

/// A root-relative path as the engine reports it: `/`-separated on every
/// host (`as_posix()`); on Unix exactly `to_string_lossy`.
pub fn rel_string(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy().replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

/// `path` without a Win32 verbatim prefix (`\\?\C:\x` is `C:\x`), for paths
/// that come from `canonicalize` or the command line. Unchanged elsewhere.
pub fn plain(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let std::borrow::Cow::Borrowed(text) = path.to_string_lossy() else {
            return path.to_path_buf();
        };
        match crate::path_syntax::strip_verbatim(text) {
            std::borrow::Cow::Owned(stripped) => stripped.into(),
            std::borrow::Cow::Borrowed(same) if same.len() != text.len() => same.into(),
            _ => path.to_path_buf(),
        }
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// A root a caller hands the library, in the spelling the scan, the command
/// line and the watcher use: on Windows without a verbatim prefix
/// (`\\?\C:\repo` is `C:\repo`, `\\?\UNC\host\share` is `\\host\share`), as
/// `std::fs::canonicalize` returns it. A verbatim path whose plain spelling
/// would name another file (a part ending in a dot or a space) keeps its
/// prefix, as [`resolve_missing`] keeps it. Unchanged elsewhere.
pub fn plain_root(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        match path.to_str().and_then(plain_root_text) {
            Some(text) => text.into(),
            None => path.to_path_buf(),
        }
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// [`plain_root`] on the text of a path: `None` when it stays as it is.
#[cfg(any(windows, test))]
fn plain_root_text(text: &str) -> Option<String> {
    if verbatim_renames(text) {
        return None;
    }
    match crate::path_syntax::strip_verbatim(text) {
        std::borrow::Cow::Borrowed(same) if same.len() == text.len() => None,
        stripped => Some(stripped.into_owned()),
    }
}

/// The comparison key for path identity (`os.path.normcase` after dropping
/// the verbatim prefix, as graphify's cache `_normalize_path` does): on
/// Windows `\`-separated and lower-cased, on Unix the path itself.
pub fn path_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        plain(path)
            .to_string_lossy()
            .replace('/', "\\")
            .to_lowercase()
            .into()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// `path.starts_with(root)` under [`path_key`] identity.
pub fn path_starts_with(path: &Path, root: &Path) -> bool {
    path_key(path).starts_with(path_key(root))
}

/// Path.resolve(strict=False): resolve existing symlinks while retaining missing tails.
/// On Windows the result never carries a verbatim prefix (junction targets
/// and `\\?\` arguments come back as `C:\...`), as `Path.resolve()` does.
pub fn resolve_missing(path: &Path) -> io::Result<PathBuf> {
    // Checked on the absolute path: a relative one under a working folder on
    // a share is on that share.
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    if !may_look_at(&absolute) {
        return Err(refused());
    }
    let share = share_of(&absolute);
    EXPANSIONS.with(|count| count.set(0));
    resolve_inner(
        &absolute,
        &mut HashSet::new(),
        Home::scanned(share.as_deref()),
    )
    .map(unverbatim)
}

/// Resolve `tail` starting from an already-resolved `base`. Because path
/// resolution walks components left to right, this equals resolving
/// `base_unresolved.join(tail)` in one pass, which lets callers memoise
/// directory prefixes.
pub fn resolve_missing_from(base: &Path, tail: &Path) -> io::Result<PathBuf> {
    let joined = base.join(tail);
    if !may_look_at(&joined) {
        return Err(refused());
    }
    let share = share_of(&joined);
    EXPANSIONS.with(|count| count.set(0));
    resolve_components(
        base.to_path_buf(),
        tail,
        &mut HashSet::new(),
        Home::scanned(share.as_deref()),
    )
    .map(unverbatim)
}

/// [`plain`] on Windows; elsewhere the path itself, moved. A verbatim path
/// that names another file once its prefix is dropped (a part ending in a
/// dot or a space, which Win32 trims) keeps its prefix, so the result names
/// the file that was resolved ([`verbatim_renames`]).
fn unverbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let renames = path.to_str().is_none_or(verbatim_renames);
        if renames { path } else { plain(&path) }
    }
    #[cfg(not(windows))]
    {
        path
    }
}

/// Where the path being resolved lies, for the links on the way: `share`,
/// the share it is on when it is on another machine; `chosen`, whether the
/// user chose it (a watched or output folder, a file of the user's own), so
/// that a link elsewhere on that share is followed during a scan of another
/// folder too ([`chosen_folder_leads_away`]).
#[derive(Clone, Copy)]
struct Home<'a> {
    share: Option<&'a str>,
    chosen: bool,
}
impl<'a> Home<'a> {
    fn scanned(share: Option<&'a str>) -> Self {
        Self {
            share,
            chosen: false,
        }
    }
    fn chosen(share: Option<&'a str>) -> Self {
        Self {
            share,
            chosen: true,
        }
    }
}

fn resolve_inner(path: &Path, active: &mut HashSet<PathBuf>, home: Home) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    // `\\?\C:/repo/link`: std takes `C:/repo/link` for the verbatim prefix
    // itself, so its parts would be no components to follow; the plain
    // spelling ([`unverbatim`]) splits at each `/`.
    #[cfg(windows)]
    let absolute = verbatim_backslashed(&absolute).unwrap_or(absolute);
    resolve_components(PathBuf::new(), &absolute, active, home)
}

/// A verbatim path (`\\?\`) spelled with `/` anywhere, with `\` instead:
/// what its plain spelling names, which [`resolve_components`] walks part by
/// part (a `/` inside a part already separates there). `None` for any other
/// path, and for one that is not Unicode (refused later, part by part).
#[cfg(any(windows, test))]
fn verbatim_backslashed(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    let rest = text.strip_prefix(r"\\?\")?;
    rest.contains('/')
        .then(|| PathBuf::from(format!(r"\\?\{}", rest.replace('/', "\\"))))
}

/// Links followed while resolving one path. A chain such as `s1 -> s0/s0`,
/// `s2 -> s1/s1`, ... doubles the work at each step without a loop or a deep
/// chain, so the total is capped as well as the depth.
const MAX_EXPANSIONS: u32 = 4096;
thread_local! {
    static EXPANSIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// `share`: the share the path being resolved is on, when it is on another
/// machine (one the user named): a link may lead elsewhere on that share and
/// nowhere else; a link from a local path to another machine is refused
/// before it is followed (GHSA-g6c9-j4vm-mwq4).
fn resolve_components(
    mut result: PathBuf,
    path: &Path,
    active: &mut HashSet<PathBuf>,
    home: Home,
) -> io::Result<PathBuf> {
    // How many parts at the end of `result` are a folder that does not exist
    // and parts below it, which cannot exist either and are not looked at.
    let mut missing = 0_usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => result.push(component.as_os_str()),
            Component::CurDir => (),
            Component::ParentDir => {
                result.pop();
                missing = missing.saturating_sub(1);
            }
            Component::Normal(name) => match verbatim_slashed(name)? {
                // Under a verbatim prefix `/` is no separator to std, but
                // the path without the prefix ([`unverbatim`]) splits there
                // and `..` climbs: walk the parts that path names.
                Some(parts) => {
                    for part in parts {
                        match part {
                            "" | "." => (),
                            ".." => {
                                result.pop();
                                missing = missing.saturating_sub(1);
                            }
                            part => {
                                let name = std::ffi::OsStr::new(part);
                                result = follow_part(result, name, &mut missing, active, home)?;
                            }
                        }
                    }
                }
                None => result = follow_part(result, name, &mut missing, active, home)?,
            },
        }
    }
    Ok(result)
}

/// The `/`-separated parts of a path part that holds a `/` (only a verbatim
/// path can: elsewhere `/` separates). A part that is not Unicode as well is
/// refused rather than guessed at.
fn verbatim_slashed(name: &std::ffi::OsStr) -> io::Result<Option<std::str::Split<'_, char>>> {
    if !name.as_encoded_bytes().contains(&b'/') {
        return Ok(None);
    }
    match name.to_str() {
        Some(text) => Ok(Some(text.split('/'))),
        None => Err(refused()),
    }
}

/// Push `name` onto `result`, following it when it is a symbolic link
/// ([`resolve_components`]). `missing` counts the parts from the first one
/// that does not exist: while it is above zero nothing is looked up, so a
/// path of thousands of folders that are not there costs one lookup.
fn follow_part(
    mut result: PathBuf,
    name: &std::ffi::OsStr,
    missing: &mut usize,
    active: &mut HashSet<PathBuf>,
    home: Home,
) -> io::Result<PathBuf> {
    result.push(name);
    if *missing > 0 {
        *missing += 1;
        return Ok(result);
    }
    let found = std::fs::symlink_metadata(&result);
    let gone = matches!(&found, Err(e) if e.kind() == io::ErrorKind::NotFound);
    if gone && !trimmed_by_win32(name) {
        *missing = 1;
    }
    if found.is_ok_and(|m| m.file_type().is_symlink()) {
        let link = result.clone();
        let expansions = EXPANSIONS.with(|count| {
            count.set(count.get() + 1);
            count.get()
        });
        if expansions > MAX_EXPANSIONS || active.len() >= 64 || !active.insert(link.clone()) {
            return Err(io::Error::other("Symlink loop"));
        }
        let target = std::fs::read_link(&result)?;
        let target = if target.is_absolute() {
            target
        } else {
            result.parent().unwrap_or(Path::new(".")).join(target)
        };
        if link_target_refused(&target, home) {
            return Err(refused());
        }
        result = resolve_inner(&target, active, home)?;
        active.remove(&link);
    }
    Ok(result)
}

/// Whether Win32 may look for another name than `name` when it ends a path:
/// it drops dots and spaces there, but not in the middle of a path, so a
/// folder not found by such a name may still have files below it.
fn trimmed_by_win32(name: &std::ffi::OsStr) -> bool {
    cfg!(windows) && matches!(name.as_encoded_bytes().last(), Some(b'.' | b' '))
}

/// Whether a link's target (joined to the link's folder when relative)
/// leads away from `home`: a target on another machine is followed only on
/// the share the resolved path is on, judged after its `..` parts climb
/// (`\\.\UNC\host\share\..\..\other` names `other`), and, unless the
/// user chose the path, only where [`may_look_at`] allows it.
fn link_target_refused(target: &Path, home: Home) -> bool {
    if !is_unc_like(target) {
        return false;
    }
    let same_share = home.share.is_some() && lexical_share(target).as_deref() == home.share;
    !same_share || (!home.chosen && !may_look_at(target))
}

/// [`share_of`] of a link's target as resolving it reaches the share: when
/// the host and share sit in the path's prefix (`\\host\share`,
/// `\\?\UNC\host\share`), `..` stops at the share; in any other spelling
/// (`\\.\UNC\host\share`, `\??\UNC\...`) they are plain parts that a
/// `..` removes, so such a target with a `..` part is on no known share.
fn lexical_share(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let bytes = text.as_bytes();
    let sep = |b: u8| b == b'\\' || b == b'/';
    let share_in_prefix = (bytes.len() > 2
        && sep(bytes[0])
        && sep(bytes[1])
        && !sep(bytes[2])
        && !matches!(bytes[2], b'?' | b'.'))
        || bytes.starts_with(br"\\?\UNC\");
    let climbs = text.split(['/', '\\']).any(|part| part == "..");
    if climbs && !share_in_prefix {
        return None;
    }
    share_of(path)
}

/// Whether dropping the verbatim prefix of `text` (`\\?\`) would make it
/// name another file: Win32 trims a trailing dot or space from each part,
/// which a verbatim path keeps (`\\?\C:\repo\link.` is not
/// `C:\repo\link`). False for a path without the prefix.
#[cfg(any(windows, test))]
fn verbatim_renames(text: &str) -> bool {
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return false;
    };
    rest.split(['\\', '/'])
        .skip(1)
        .any(|part| part != "." && part != ".." && (part.ends_with('.') || part.ends_with(' ')))
}

pub fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut remaining = text;
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        if let Some((offset, separator)) = remaining.char_indices().find(|(_, c)| {
            matches!(
                c,
                '\n' | '\r'
                    | '\x0b'
                    | '\x0c'
                    | '\x1c'
                    | '\x1d'
                    | '\x1e'
                    | '\u{85}'
                    | '\u{2028}'
                    | '\u{2029}'
            )
        }) {
            let line = &remaining[..offset];
            let mut next = offset + separator.len_utf8();
            if separator == '\r' && remaining.as_bytes().get(next) == Some(&b'\n') {
                next += 1;
            }
            remaining = &remaining[next..];
            Some(line)
        } else {
            let line = remaining;
            remaining = "";
            Some(line)
        }
    })
}

pub const PY_WHITESPACE: &str = r"[\t\n\r\x0B\x0C\x1C-\x1F\x20\x85\u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}]";

#[cfg(test)]
mod resolve_tests {
    use super::*;

    /// GHSA-g6c9-j4vm-mwq4: the spellings refused and kept, and the readers
    /// that refuse a path on another machine while a scan runs. On Unix
    /// `//x` is the local path `/x`, so a real file reached that way shows
    /// the check comes before any look.
    #[test]
    fn remote_paths_are_not_looked_at_during_a_scan() {
        for remote in [
            r"\\host\share",
            "//host/share",
            r"\/host\share",
            r"/\host/share",
            r"\\?\UNC\host\share",
            r"\\.\pipe\x",
            r"\??\UNC\host\share",
            r"\\.\C:\..\UNC\host\share",
            "//./C:/../UNC/host/share",
            r"\??\C:\..\UNC\host\share",
            r"\\?\GLOBALROOT\Device\Mup\host\share",
            r"\\.\C:",
            r"\\?\C:",
            r"\\?\Volume{0b1c2d3e-0000-0000-0000-100000000000}",
            r"\\.\Volume{x}\..\UNC\host\share",
        ] {
            assert!(is_unc_like(Path::new(remote)), "{remote}");
        }
        for local in [
            r"\\?\C:\repo",
            r"\\?\C:\repo\src\..\a.rs",
            r"\\?\Volume{0b1c2d3e-0000-0000-0000-100000000000}\repo",
            r"\\.\D:\x",
            r"\??\C:\x",
            r"C:\repo",
            "/repo",
            "repo",
            r"\??",
            "",
        ] {
            assert!(!is_unc_like(Path::new(local)), "{local}");
        }
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let root = resolve_missing(dir.path()).unwrap();
            let file = root.join("a.md");
            std::fs::write(&file, "x").unwrap();
            let remote = PathBuf::from(format!("/{}", file.display()));
            // (Outside a scan the paths the user gives are looked at; not
            // asserted here, since other tests may hold a scan meanwhile.)
            let scan = crate::extractors::markdown::enter_scan_root(Some(&root));
            assert!(crate::inputs::is_file(&file));
            assert!(!crate::inputs::is_file(&remote));
            assert!(!crate::inputs::exists(&remote));
            let remote_dir = PathBuf::from(format!("/{}", root.display()));
            assert!(!crate::inputs::is_dir(&remote_dir));
            assert!(resolve_missing(&remote).is_err());
            assert!(crate::extractors::resolution_paths::resolve_cached(&remote).is_err());
            assert!(crate::extractors::parse_cache::read(&remote).is_err());
            // A link to another machine is not followed, in a scan or not.
            let link = root.join("link");
            std::os::unix::fs::symlink(format!("/{}", root.display()), &link).unwrap();
            assert!(link_points_remote(&link));
            assert!(resolve_missing(&link.join("a.md")).is_err());
            // The shared readers and walks do not follow such a link either:
            // a folder link, a file below it, and a file link.
            let file_link = root.join("b.md");
            std::os::unix::fs::symlink(format!("/{}", file.display()), &file_link).unwrap();
            assert!(!crate::inputs::is_dir(&link));
            assert!(!crate::inputs::exists(&link.join("a.md")));
            assert!(!crate::inputs::is_file(&file_link));
            assert!(crate::extractors::parse_cache::read(&file_link).is_err());
            assert!(crate::inputs::is_file(&file));
            let entry = |name: &str| {
                std::fs::read_dir(&root)
                    .unwrap()
                    .flatten()
                    .find(|e| e.file_name() == name)
                    .unwrap()
            };
            assert!(entry_points_remote(&entry("link")));
            assert!(entry_points_remote(&entry("b.md")));
            assert!(!entry_points_remote(&entry("a.md")));
            drop(scan);
            assert!(link_points_remote(&link));
            assert!(!link_points_remote(&file));
            // A scan root on a share admits paths inside it only, and an
            // empty root admits nothing.
            let share = Path::new("//server/share/repo");
            assert!(lexically_within(
                share,
                Path::new("//server/share/repo/a.md")
            ));
            assert!(!lexically_within(
                share,
                Path::new("//server/share/repo2/a.md")
            ));
            assert!(!lexically_within(
                Path::new("//"),
                Path::new("//server/share")
            ));
            assert_eq!(
                share_of(Path::new(r"\\?\UNC\Server\Share\x")).as_deref(),
                Some("//server/share")
            );
            assert_eq!(share_of(&file), None);
            let _share = crate::extractors::markdown::enter_scan_root(Some(share));
            assert!(may_look_at(Path::new("//server/share/repo/a.md")));
            assert!(!may_look_at(Path::new("//server/share/other/a.md")));
            assert!(!may_look_at(Path::new("//elsewhere/share/a.md")));
        }
    }

    /// Review round 3: only the exact bytes `\\?\` make a verbatim path; a
    /// root of `/` holds every local path; a chain of links that doubles at
    /// each step stops; and a folder found plain is checked again when a
    /// new scan begins.
    #[test]
    fn verbatim_spelling_root_folder_link_chains_and_scan_generations() {
        for remote in ["//?/C:/../UNC/host/share", r"\\?/C:\..\UNC\host\share"] {
            assert!(is_unc_like(Path::new(remote)), "{remote}");
        }
        assert!(!is_unc_like(Path::new(r"\\?\C:\repo\..\a.rs")));
        assert!(!is_unc_like(Path::new("//?/C:/repo/a.rs")));
        #[cfg(unix)]
        {
            assert!(lexically_within(Path::new("/"), Path::new("/app/lib.sh")));
            assert!(lexically_within(Path::new("/"), Path::new("/")));
            assert!(!lexically_within(Path::new("/"), Path::new("//host/share")));

            let dir = tempfile::tempdir().unwrap();
            let root = resolve_missing(dir.path()).unwrap();
            std::os::unix::fs::symlink(".", root.join("s0")).unwrap();
            for step in 1..=24 {
                let prior = format!("s{}", step - 1);
                std::os::unix::fs::symlink(
                    format!("{prior}/{prior}"),
                    root.join(format!("s{step}")),
                )
                .unwrap();
            }
            let started = std::time::Instant::now();
            assert!(resolve_missing(&root.join("s24/x")).is_err());
            assert!(started.elapsed() < std::time::Duration::from_secs(10));

            let folder = root.join("a");
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("f.txt"), "x").unwrap();
            {
                let _scan = begin_scan(&root);
                assert!(may_follow(&folder.join("f.txt")));
            }
            std::fs::rename(&folder, root.join("real")).unwrap();
            std::os::unix::fs::symlink(format!("/{}", root.join("real").display()), &folder)
                .unwrap();
            let _scan = begin_scan(&root);
            assert!(!may_follow(&folder.join("f.txt")));
            assert!(!crate::inputs::is_file(&folder.join("f.txt")));
        }
    }

    #[test]
    fn forgotten_link_checks_see_a_folder_made_into_a_link() {
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let root = resolve_missing(dir.path()).unwrap();
            let folder = root.join("a");
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("f.txt"), "x").unwrap();
            assert!(may_follow(&folder.join("f.txt")));
            std::fs::rename(&folder, root.join("real")).unwrap();
            std::os::unix::fs::symlink(format!("/{}", root.join("real").display()), &folder)
                .unwrap();
            forget_link_checks();
            assert!(!may_follow(&folder.join("f.txt")));
        }
    }

    #[test]
    fn path_identity_is_the_path_itself_on_unix() {
        #[cfg(not(windows))]
        {
            let p = Path::new("/Repo/./src//A.py");
            assert_eq!(path_key(p).as_os_str(), p.as_os_str());
            assert_eq!(plain(p).as_os_str(), p.as_os_str());
            assert_eq!(rel_string(Path::new("src/a\\b.py")), "src/a\\b.py");
            assert!(!path_starts_with(Path::new("/repo/a"), Path::new("/Repo")));
            assert!(path_starts_with(Path::new("/repo/a"), Path::new("/repo")));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_identity_ignores_case_separators_and_verbatim_prefixes() {
        assert_eq!(
            path_string(Path::new(r"C:\Repo\src\a.py")),
            "C:/Repo/src/a.py"
        );
        assert_eq!(path_string(Path::new(r"\\?\C:\Repo\src")), "C:/Repo/src");
        assert_eq!(
            path_string(Path::new(r"\\server\share\repo")),
            "//server/share/repo"
        );
        assert_eq!(rel_string(Path::new(r"src\pkg\a.py")), "src/pkg/a.py");
        assert_eq!(plain(Path::new(r"\\?\C:\Repo")), PathBuf::from(r"C:\Repo"));
        assert_eq!(
            plain(Path::new(r"\\?\UNC\server\share\repo")),
            PathBuf::from(r"\\server\share\repo")
        );
        assert!(path_starts_with(
            Path::new(r"\\?\C:\Repo\src\a.py"),
            Path::new("c:/repo")
        ));
        assert!(path_starts_with(
            Path::new("C:/REPO/src"),
            Path::new(r"C:\repo\")
        ));
        assert!(!path_starts_with(
            Path::new(r"C:\repo2\a"),
            Path::new(r"C:\repo")
        ));
        assert_eq!(
            path_key(Path::new("C:/Repo/A.py")),
            PathBuf::from(r"c:\repo\a.py")
        );
    }

    /// 0.1.21 (O8): a verbatim path walks the parts its plain spelling
    /// names (`/` separates, `..` climbs), and keeps its prefix when the
    /// plain spelling would name another file (a trailing dot or space).
    #[test]
    fn verbatim_paths_walk_what_their_plain_spelling_names() {
        assert!(verbatim_renames(r"\\?\C:\repo\link.\f"));
        assert!(verbatim_renames(r"\\?\C:\repo\link \f"));
        assert!(!verbatim_renames(r"\\?\C:\repo\.\a\..\b.rs"));
        assert!(!verbatim_renames(r"C:\repo\link.\f"));
        assert!(!verbatim_renames(r"\\?\C:\repo\src\a.rs"));
        let parts = verbatim_slashed(std::ffi::OsStr::new("x/../link"))
            .unwrap()
            .unwrap()
            .collect::<Vec<_>>();
        assert_eq!(parts, ["x", "..", "link"]);
        assert!(
            verbatim_slashed(std::ffi::OsStr::new("plain"))
                .unwrap()
                .is_none()
        );
        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().unwrap();
            let root = resolve_missing(dir.path()).unwrap();
            std::fs::create_dir(root.join("x")).unwrap();
            let link = root.join("link");
            // Creating a link needs Developer Mode or the privilege.
            if std::os::windows::fs::symlink_dir(r"\\graphicle-test.invalid\share", &link).is_ok() {
                let verbatim = format!(r"\\?\{}\x/..\link\f", root.display());
                let error = resolve_missing(Path::new(&verbatim)).unwrap_err();
                assert!(is_refusal(&error), "{error}");
                let dotted = format!(r"\\?\{}\link.\f", root.display());
                let kept = resolve_missing(Path::new(&dotted)).unwrap();
                assert!(
                    kept.to_string_lossy().starts_with(r"\\?\"),
                    "{}",
                    kept.display()
                );
            }
        }
    }

    /// A root a library caller got from `canonicalize` (`\\?\C:\repo`) is
    /// spelled as the scan spells it; a share keeps its two leading
    /// separators, and a root whose plain spelling names another file, or
    /// that has no plain spelling, stays as it is.
    #[test]
    fn plain_root_drops_the_verbatim_prefix_of_drive_and_share_roots() {
        assert_eq!(
            plain_root_text(r"\\?\C:\Users\me\repo").as_deref(),
            Some(r"C:\Users\me\repo")
        );
        assert_eq!(plain_root_text(r"\\?\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(
            plain_root_text("//?/C:/Users/me/repo").as_deref(),
            Some("C:/Users/me/repo")
        );
        assert_eq!(
            plain_root_text(r"\\?\UNC\host\share\repo").as_deref(),
            Some(r"\\host\share\repo")
        );
        assert_eq!(plain_root_text(r"\\?\C:\repo\link.\src"), None);
        assert_eq!(plain_root_text(r"\\?\C:\repo\link \src"), None);
        assert_eq!(plain_root_text(r"\\?\Volume{1234}\repo"), None);
        assert_eq!(plain_root_text(r"C:\Users\me\repo"), None);
        assert_eq!(plain_root_text("C:/repo"), None);
        assert_eq!(plain_root_text(r"\\host\share"), None);
        assert_eq!(plain_root_text("/home/me/repo"), None);
        assert_eq!(plain_root_text(""), None);
        // Off Windows a root is never respelled: `\` is a filename character.
        #[cfg(not(windows))]
        {
            let root = Path::new(r"\\?\C:\repo");
            assert_eq!(plain_root(root), root);
        }
        #[cfg(windows)]
        {
            let root = Path::new(r"\\?\C:\repo");
            assert_eq!(plain_root(root), Path::new(r"C:\repo"));
        }
    }

    /// 0.1.21 (TOCTOU class): reads open the resolved path without following
    /// a link at its last part, metadata is read from the resolved path, and
    /// an output folder that is, or holds, a link to another machine is
    /// reported.
    #[test]
    fn handle_reads_and_output_folders_refuse_links_to_another_machine() {
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let root = resolve_missing(dir.path()).unwrap();
            let file = root.join("a.toml");
            std::fs::write(&file, "x = 1").unwrap();
            std::os::unix::fs::symlink(&file, root.join("local")).unwrap();
            assert_eq!(read_local(&root.join("local")).unwrap(), b"x = 1");
            assert!(local_metadata(&root.join("local")).unwrap().is_file());
            let remote = root.join("remote");
            std::os::unix::fs::symlink(format!("/{}", file.display()), &remote).unwrap();
            assert!(is_refusal(&read_local(&remote).unwrap_err()));
            assert!(is_refusal(&open_local(&remote).unwrap_err()));
            assert!(is_refusal(&local_metadata(&remote).unwrap_err()));
            assert!(local_metadata(&root.join("missing")).is_err());

            let out = root.join("out");
            std::fs::create_dir(&out).unwrap();
            std::fs::write(out.join("graph.json"), "{}").unwrap();
            assert!(!output_leads_away(&out));
            assert!(!output_leads_away(&root.join("not-made-yet")));
            std::os::unix::fs::symlink(format!("/{}", file.display()), out.join("cache")).unwrap();
            assert!(output_leads_away(&out));
            let linked_out = root.join("linked-out");
            std::os::unix::fs::symlink(format!("/{}", root.join("x").display()), &linked_out)
                .unwrap();
            assert!(output_leads_away(&linked_out));
            assert!(!may_use_output(&linked_out));
            assert!(!may_use_output(&out.join("cache")));
            assert!(may_use_output(&out));
            // A folder the user configured on a share stays usable during a
            // scan of a local folder; a reader's check would refuse it.
            let _scan = begin_scan(&root.join("repo"));
            let share_spelled = PathBuf::from(format!("/{}", out.display()));
            assert!(may_use_output(&share_spelled));
            assert!(!may_follow(&share_spelled));
        }
    }

    /// 0.1.21 (C9): a path a repository names stays on the share the
    /// chosen folder is on only with the same host and share, in any of
    /// Windows' spellings, and without `..`; from a local folder every
    /// network path leaves. Text only: nothing is looked at.
    #[test]
    fn only_paths_on_the_chosen_share_stay_on_it() {
        let home = share_home(Path::new("//Nas/Team/repo"));
        assert_eq!(home.as_deref(), Some("//nas/team"));
        let home = home.as_deref();
        for path in [
            "//nas/team/main/.git",
            r"\\NAS\team\main\.git",
            r"\\?\UNC\nas\team\main",
            "relative/path",
        ] {
            assert!(!leaves_share(home, Path::new(path)), "{path}");
        }
        for path in [
            "//nas/other/x",
            "//evil/team/x",
            "//nas/team/../other/x",
            r"\\.\UNC\nas\team\..\..\evil\s\x",
            r"\\.\pipe\x",
        ] {
            assert!(leaves_share(home, Path::new(path)), "{path}");
        }
        assert!(spelling_leaves_share(home, b"//nas/team/\xff"));
        assert!(leaves_share(None, Path::new("//nas/team/x")));
        assert!(!leaves_share(None, Path::new("/local/x")));
    }

    /// 0.1.21 review (r3): a link's target is on the folder's share only as
    /// resolving it reaches the share (`..` removes a host and share that
    /// are no prefix); a folder the user chose on a share keeps its links on
    /// that share during a scan of another folder; a verbatim path spelled
    /// with `/` is walked part by part; a named pipe in a file's place is not
    /// waited on; the no-follow open refuses a link at the last part.
    #[test]
    fn link_targets_chosen_shares_verbatim_slashes_and_pipes() {
        let home = Home::chosen(Some("//good/share"));
        for target in [
            r"\\.\UNC\good\share\..\..\evil\x",
            "//./UNC/good/share/../../evil/x",
            r"\??\UNC\good\share\..\..\evil\x",
            r"\\?\unc\good\share\..\..\evil\x",
            "//evil/share/x",
            "//good/other/x",
        ] {
            assert!(link_target_refused(Path::new(target), home), "{target}");
        }
        for target in [
            "//good/share/other/x",
            r"\\good\share\repo\..\b",
            r"\\?\UNC\good\share\..\b",
            "//GOOD/Share/x",
            "/local/x",
        ] {
            assert!(!link_target_refused(Path::new(target), home), "{target}");
        }
        assert!(link_target_refused(
            Path::new("//good/share/x"),
            Home::chosen(None)
        ));
        assert_eq!(
            verbatim_backslashed(Path::new(r"\\?\C:/repo/link\f")),
            Some(PathBuf::from(r"\\?\C:\repo\link\f"))
        );
        assert_eq!(verbatim_backslashed(Path::new(r"\\?\C:\repo\a")), None);
        assert_eq!(verbatim_backslashed(Path::new("/repo/a/b")), None);
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let root = resolve_missing(dir.path()).unwrap();
            let release = root.join("releases/v1");
            std::fs::create_dir_all(release.join("out")).unwrap();
            std::fs::write(release.join("out/graph.json"), "{}").unwrap();
            // On the "share" `//<root>` (on Unix `//x` is `/x`): a link to
            // another folder on it, and a link inside the output folder.
            std::os::unix::fs::symlink(format!("/{}", release.display()), root.join("current"))
                .unwrap();
            std::os::unix::fs::symlink("graph.json", release.join("out/latest.json")).unwrap();
            let out = PathBuf::from(format!("/{}", root.join("current/out").display()));
            let _scan = begin_scan(&root.join("another-repo"));
            assert!(!chosen_folder_leads_away(&out));
            assert!(may_use_output(&out));
            assert!(!output_leads_away(&out));
            // A link from it to another share still leads away.
            std::os::unix::fs::symlink("//another-host/share/x", release.join("out/away")).unwrap();
            assert!(output_leads_away(&out));

            let pipe = root.join("pipe");
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&pipe)
                    .status()
                    .unwrap()
                    .success()
            );
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(read_local(&pipe).map(|bytes| bytes.len()).ok());
            });
            assert!(
                finished
                    .recv_timeout(std::time::Duration::from_secs(20))
                    .is_ok(),
                "reading a named pipe waited for a writer"
            );

            let link = root.join("graph-link");
            std::os::unix::fs::symlink(release.join("out/graph.json"), &link).unwrap();
            assert!(is_refusal(&open_no_follow(&link).unwrap_err()));
        }
        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().unwrap();
            let root = resolve_missing(dir.path()).unwrap();
            std::fs::create_dir(root.join("x")).unwrap();
            // Creating a link needs Developer Mode or the privilege.
            if std::os::windows::fs::symlink_dir(
                r"\\graphicle-test.invalid\share",
                root.join("link"),
            )
            .is_ok()
            {
                let climbed = format!(r"\\?\{}\x\..\.\link\f", root.display());
                let error = resolve_missing(Path::new(&climbed)).unwrap_err();
                assert!(is_refusal(&error), "{error}");
                let slashed = format!(
                    r"\\?\{}/link/f",
                    root.display().to_string().replace('\\', "/")
                );
                let error = resolve_missing(Path::new(&slashed)).unwrap_err();
                assert!(is_refusal(&error), "{error}");
            }
        }
    }

    #[test]
    fn resolving_from_a_prefix_matches_a_full_resolve() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(real.join("pkg")).unwrap();
        std::fs::write(real.join("pkg/a.py"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
        // Windows: creating a symlink needs Developer Mode or the privilege;
        // without it there is no link to resolve through.
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&real, dir.path().join("link")).is_err() {
            return;
        }
        let via_link = dir.path().join("link/pkg/../pkg/a.py");
        let full = resolve_missing(&via_link).unwrap();
        let base = resolve_missing(&dir.path().join("link/pkg/..")).unwrap();
        let stepwise = resolve_missing_from(&base, Path::new("pkg")).unwrap();
        let stepwise = resolve_missing_from(&stepwise, Path::new("a.py")).unwrap();
        assert_eq!(full, stepwise);
        assert_eq!(full, resolve_missing(&real.join("pkg/a.py")).unwrap());
        // Nothing is looked up below a folder that does not exist, until `..`
        // climbs back out of it: the link after it is followed.
        let climbed = dir.path().join("none/x/../../link/pkg/a.py");
        assert_eq!(full, resolve_missing(&climbed).unwrap());
        let inside = dir.path().join("none/x/../link/pkg");
        let kept = resolve_missing(dir.path()).unwrap().join("none/link/pkg");
        assert_eq!(kept, resolve_missing(&inside).unwrap());
    }

    #[test]
    fn read_local_bounded_enforces_size_limit_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.txt");
        let big = dir.path().join("big.txt");
        std::fs::write(&small, b"hello").unwrap();
        std::fs::write(&big, vec![b'a'; 64]).unwrap();
        assert_eq!(read_local_bounded(&small, 5).unwrap(), b"hello");
        let err = read_local_bounded(&big, 16).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        #[cfg(unix)]
        {
            let link = dir.path().join("link.txt");
            std::os::unix::fs::symlink(&small, &link).unwrap();
            assert!(read_local_bounded(&link, 1024).is_err());
        }
        assert!(read_local_bounded(dir.path(), 1024).is_err());
    }
}
