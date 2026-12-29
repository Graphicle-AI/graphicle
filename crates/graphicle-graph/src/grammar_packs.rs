//! Grammar packs: long-tail tree-sitter grammars as separate shared libraries.
//!
//! A default build links every grammar. A build without a `grammar-*`
//! feature loads that grammar at first use from a pack: a shared library
//! (`<pack>.dylib`, `.so` or `.dll`) exporting the grammar's
//! `tree_sitter_<name>` function, built from the same pinned grammar sources
//! by `tools/build_grammar_packs.py`. Packs are looked up in
//! `GRAPHICLE_GRAMMAR_DIR` (a path list), then `~/.graphicle-graph/grammars`, then a
//! `grammars` directory next to the executable. A pack is used only when the
//! grammar it provides has the pinned node-kind and parse-state counts, so a
//! pack from another grammar version is refused instead of changing output.
//!
//! Loading a shared library runs its code, so a pack is verified before it
//! is loaded: its SHA-256 must be one this binary was built to accept (the
//! `pack=sha256,...` list in `GRAPHICLE_PACK_DIGESTS` at build time, for
//! release builds that ship their packs). Unsigned co-located `manifest.json`
//! files are refused unless `GRAPHICLE_GRAMMAR_UNVERIFIED=1` is explicitly set
//! for local unverified development packs.
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
};
use tree_sitter::Language;

/// `pack=sha256` pairs accepted by this build (required unless
/// `GRAPHICLE_GRAMMAR_UNVERIFIED=1` is explicitly set).
const BUILT_IN_DIGESTS: Option<&str> = option_env!("GRAPHICLE_PACK_DIGESTS");
const MAX_PACK_BYTES: u64 = 64 * 1024 * 1024;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn verify_bytes_with(
    pack: &str,
    path: &Path,
    bytes: &[u8],
    built_in_digests: Option<&str>,
    allow_unverified: bool,
) -> Result<(), String> {
    let digest = hex(&Sha256::digest(bytes));
    if let Some(list) = built_in_digests.filter(|l| !l.trim().is_empty()) {
        let accepted = list
            .split(',')
            .filter_map(|item| item.trim().split_once('='))
            .any(|(p, d)| p == pack && d.eq_ignore_ascii_case(&digest));
        return if accepted {
            Ok(())
        } else {
            Err(format!(
                "grammar pack {} (sha256 {digest}) is not one this build ships with",
                path.display()
            ))
        };
    }
    if allow_unverified {
        return Ok(());
    }
    Err(format!(
        "refusing unverified grammar pack {} (sha256 {digest}): binary has no built-in \
         GRAPHICLE_PACK_DIGESTS root of trust and unsigned manifest.json is not trusted; \
         set GRAPHICLE_GRAMMAR_UNVERIFIED=1 to load local packs anyway",
        path.display()
    ))
}

/// Checks the already-read pack `bytes` before loading (see the module docs).
fn verify_bytes(pack: &str, path: &Path, bytes: &[u8]) -> Result<(), String> {
    let allow_unverified = std::env::var("GRAPHICLE_GRAMMAR_UNVERIFIED").is_ok_and(|v| v == "1");
    verify_bytes_with(pack, path, bytes, BUILT_IN_DIGESTS, allow_unverified)
}

fn check_dir_safe(dir: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("cannot inspect grammar directory {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "refusing symlink or non-directory grammar directory {}",
            dir.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let euid = nix::unistd::geteuid().as_raw();
        if meta.uid() != euid && meta.uid() != 0 {
            return Err(format!(
                "refusing grammar directory {} not owned by current user or root",
                dir.display()
            ));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(format!(
                "refusing writable grammar directory {} (mode {:o})",
                dir.display(),
                meta.mode() & 0o7777
            ));
        }
    }
    Ok(())
}

fn open_verified_pack(dir: &Path, path: &Path) -> Result<(std::fs::File, Vec<u8>), String> {
    check_dir_safe(dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("cannot open grammar pack {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat grammar pack {}: {e}", path.display()))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x0400 != 0 {
            return Err(format!(
                "refusing reparse-point grammar pack {}",
                path.display()
            ));
        }
    }
    if !meta.is_file() {
        return Err(format!(
            "refusing non-regular grammar pack {}",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let euid = nix::unistd::geteuid().as_raw();
        if meta.uid() != euid && meta.uid() != 0 {
            return Err(format!(
                "refusing grammar pack {} not owned by current user or root",
                path.display()
            ));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(format!(
                "refusing writable grammar pack {} (mode {:o})",
                path.display(),
                meta.mode() & 0o7777
            ));
        }
    }
    if meta.len() > MAX_PACK_BYTES {
        return Err(format!(
            "grammar pack {} exceeds {} byte cap",
            path.display(),
            MAX_PACK_BYTES
        ));
    }
    let mut bytes = Vec::new();
    let _ = bytes.try_reserve_exact(usize::try_from(meta.len()).unwrap_or(0));
    (&file)
        .take(MAX_PACK_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read grammar pack {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_PACK_BYTES {
        return Err(format!(
            "grammar pack {} exceeds {} byte cap",
            path.display(),
            MAX_PACK_BYTES
        ));
    }
    Ok((file, bytes))
}

/// (pack, symbol, node kinds, parse states) of every grammar a pack can
/// provide; counts are those of the pinned grammar crates.
pub const PACKS: &[(&str, &str, usize, usize)] = &[
    ("verilog", "tree_sitter_verilog", 1223, 20534),
    ("ocaml", "tree_sitter_ocaml", 470, 8356),
    ("ocaml", "tree_sitter_ocaml_interface", 469, 7337),
    ("fortran", "tree_sitter_fortran", 692, 9251),
    ("julia", "tree_sitter_julia", 245, 19618),
    ("objc", "tree_sitter_objc", 588, 6799),
    ("elixir", "tree_sitter_elixir", 235, 7001),
    ("powershell", "tree_sitter_powershell", 419, 2142),
    ("zig", "tree_sitter_zig", 274, 1852),
    ("dm", "tree_sitter_dm", 264, 1805),
    ("commonlisp", "tree_sitter_commonlisp", 182, 4165),
];

/// The grammars linked into every build, with the node-kind and parse-state
/// counts of the engine's own copy (those of [`PACKS`] are listed there).
const LINKED: &[(&str, usize, usize)] = &[
    ("tree_sitter_json", 25, 32),
    ("tree_sitter_python", 274, 2786),
    ("tree_sitter_javascript", 265, 1870),
    ("tree_sitter_typescript", 383, 5870),
    ("tree_sitter_tsx", 400, 5986),
    ("tree_sitter_java", 321, 1385),
    ("tree_sitter_groovy", 348, 2928),
    ("tree_sitter_kotlin", 289, 11432),
    ("tree_sitter_php", 432, 3371),
    ("tree_sitter_c", 363, 2015),
    ("tree_sitter_cpp", 543, 8637),
    ("tree_sitter_ruby", 351, 5989),
    ("tree_sitter_c_sharp", 533, 8053),
    ("tree_sitter_scala", 455, 18261),
    ("tree_sitter_swift", 563, 10321),
    ("tree_sitter_lua", 143, 282),
    ("tree_sitter_bash", 280, 7571),
    ("tree_sitter_go", 219, 1442),
    ("tree_sitter_rust", 355, 3825),
    ("tree_sitter_hcl", 121, 678),
    ("tree_sitter_sql", 729, 17329),
    ("tree_sitter_pascal", 371, 2776),
    ("tree_sitter_vb_dotnet", 320, 12992),
    ("tree_sitter_solidity", 531, 977),
    ("tree_sitter_r", 135, 2072),
    ("tree_sitter_erlang", 338, 1464),
    ("tree_sitter_blood", 374, 6965),
];

/// The grammars of this program that are not the engine's own copy, one line
/// each; empty when all are. Another library in the same program can define
/// the same C function (`tree_sitter_python`), and the linker keeps one: the
/// graph would then be read by a grammar the engine is not tested with.
#[doc(hidden)]
pub fn foreign_grammars() -> Vec<String> {
    let mut linked: Vec<(&str, Language)> = vec![
        ("tree_sitter_json", tree_sitter_json::LANGUAGE.into()),
        ("tree_sitter_python", tree_sitter_python::LANGUAGE.into()),
        (
            "tree_sitter_javascript",
            tree_sitter_javascript::LANGUAGE.into(),
        ),
        (
            "tree_sitter_typescript",
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        ),
        (
            "tree_sitter_tsx",
            tree_sitter_typescript::LANGUAGE_TSX.into(),
        ),
        ("tree_sitter_java", tree_sitter_java::LANGUAGE.into()),
        (
            "tree_sitter_groovy",
            graphicle_tree_sitter_groovy::LANGUAGE.into(),
        ),
        (
            "tree_sitter_kotlin",
            graphicle_tree_sitter_kotlin::LANGUAGE.into(),
        ),
        (
            "tree_sitter_php",
            graphicle_tree_sitter_php::LANGUAGE_PHP.into(),
        ),
        ("tree_sitter_c", tree_sitter_c::LANGUAGE.into()),
        ("tree_sitter_cpp", tree_sitter_cpp::LANGUAGE.into()),
        ("tree_sitter_ruby", tree_sitter_ruby::LANGUAGE.into()),
        ("tree_sitter_c_sharp", tree_sitter_c_sharp::LANGUAGE.into()),
        ("tree_sitter_scala", tree_sitter_scala::LANGUAGE.into()),
        ("tree_sitter_swift", tree_sitter_swift::LANGUAGE.into()),
        ("tree_sitter_lua", tree_sitter_lua::LANGUAGE.into()),
        ("tree_sitter_bash", tree_sitter_bash::LANGUAGE.into()),
        ("tree_sitter_go", tree_sitter_go::LANGUAGE.into()),
        ("tree_sitter_rust", tree_sitter_rust::LANGUAGE.into()),
        (
            "tree_sitter_hcl",
            graphicle_tree_sitter_hcl::LANGUAGE.into(),
        ),
        (
            "tree_sitter_sql",
            graphicle_tree_sitter_sql::LANGUAGE.into(),
        ),
        (
            "tree_sitter_pascal",
            graphicle_tree_sitter_pascal::LANGUAGE.into(),
        ),
        (
            "tree_sitter_vb_dotnet",
            graphicle_tree_sitter_vb_dotnet::LANGUAGE.into(),
        ),
        (
            "tree_sitter_solidity",
            graphicle_tree_sitter_solidity::LANGUAGE.into(),
        ),
        ("tree_sitter_r", graphicle_tree_sitter_r::LANGUAGE.into()),
        (
            "tree_sitter_erlang",
            graphicle_tree_sitter_erlang::LANGUAGE.into(),
        ),
        (
            "tree_sitter_blood",
            graphicle_tree_sitter_blood::LANGUAGE.into(),
        ),
    ];
    #[cfg(feature = "grammar-verilog")]
    linked.push(("tree_sitter_verilog", tree_sitter_verilog::LANGUAGE.into()));
    #[cfg(feature = "grammar-ocaml")]
    linked.extend([
        (
            "tree_sitter_ocaml",
            tree_sitter_ocaml::LANGUAGE_OCAML.into(),
        ),
        (
            "tree_sitter_ocaml_interface",
            tree_sitter_ocaml::LANGUAGE_OCAML_INTERFACE.into(),
        ),
    ]);
    #[cfg(feature = "grammar-fortran")]
    linked.push(("tree_sitter_fortran", tree_sitter_fortran::LANGUAGE.into()));
    #[cfg(feature = "grammar-julia")]
    linked.push(("tree_sitter_julia", tree_sitter_julia::LANGUAGE.into()));
    #[cfg(feature = "grammar-objc")]
    linked.push(("tree_sitter_objc", tree_sitter_objc::LANGUAGE.into()));
    #[cfg(feature = "grammar-elixir")]
    linked.push(("tree_sitter_elixir", tree_sitter_elixir::LANGUAGE.into()));
    #[cfg(feature = "grammar-powershell")]
    linked.push((
        "tree_sitter_powershell",
        tree_sitter_powershell::LANGUAGE.into(),
    ));
    #[cfg(feature = "grammar-zig")]
    linked.push(("tree_sitter_zig", tree_sitter_zig::LANGUAGE.into()));
    #[cfg(feature = "grammar-dm")]
    linked.push(("tree_sitter_dm", tree_sitter_dm::LANGUAGE.into()));
    #[cfg(feature = "grammar-commonlisp")]
    linked.push((
        "tree_sitter_commonlisp",
        tree_sitter_commonlisp::LANGUAGE_COMMONLISP.into(),
    ));
    let own = |symbol: &str| {
        LINKED
            .iter()
            .copied()
            .chain(
                PACKS
                    .iter()
                    .map(|&(_, s, kinds, states)| (s, kinds, states)),
            )
            .find(|(s, _, _)| *s == symbol)
            .map(|(_, kinds, states)| (kinds, states))
    };
    linked
        .iter()
        .filter_map(|(symbol, language)| {
            let found = (language.node_kind_count(), language.parse_state_count());
            (own(symbol) != Some(found))
                .then(|| format!("{symbol}: {found:?}, the engine's own {:?}", own(symbol)))
        })
        .collect()
}

fn extension() -> &'static str {
    if cfg!(target_os = "windows") {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    }
}

/// Directories searched for packs, in order.
pub fn search_path() -> Vec<PathBuf> {
    let mut dirs = vec![];
    if let Some(v) = std::env::var_os("GRAPHICLE_GRAMMAR_DIR") {
        dirs.extend(std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()));
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        dirs.push(
            PathBuf::from(home)
                .join(crate::paths::CONFIG_DIR)
                .join("grammars"),
        );
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.join("grammars"));
    }
    dirs
}

static LOADED: LazyLock<Mutex<HashMap<&'static str, Language>>> = LazyLock::new(Mutex::default);
static PACK_LOCKS: [Mutex<()>; PACKS.len()] = [const { Mutex::new(()) }; PACKS.len()];

/// The grammar `symbol` from its pack, loaded once per process.
/// Never caches errors and never holds the global `LOADED` mutex across I/O
/// or `dlopen`.
pub fn load(symbol: &'static str) -> Result<Language, String> {
    let Some(pack_index) = PACKS.iter().position(|p| p.1 == symbol) else {
        return Err(format!("{symbol} is not a grammar pack"));
    };
    {
        let loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(language) = loaded.get(symbol) {
            return Ok(language.clone());
        }
    }
    let _guard = PACK_LOCKS[pack_index]
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    {
        let loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(language) = loaded.get(symbol) {
            return Ok(language.clone());
        }
    }
    let language = load_uncached(symbol)?;
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(loaded.entry(symbol).or_insert(language).clone())
}

fn load_library_no_toctou(
    pack: &str,
    symbol: &str,
    display_path: &Path,
    file: &std::fs::File,
    bytes: &[u8],
    kinds: usize,
    states: usize,
) -> Result<Language, String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        // The loader knows a library by the name it was opened under. This
        // descriptor stays open with the library, so its number, and with it
        // the name, never comes back for another pack.
        let held = file
            .try_clone()
            .map_err(|e| format!("cannot open grammar pack {}: {e}", display_path.display()))?;
        let fd_path = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
        if fd_path.exists() {
            let language = open_library_at(&fd_path, display_path, pack, symbol, kinds, states)?;
            std::mem::forget(held);
            return Ok(language);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;

    let temp_dir = tempfile::Builder::new()
        .prefix("graphicle-pack-")
        .tempdir()
        .map_err(|e| format!("cannot create private grammar staging dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temp_dir.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot lock down grammar staging dir: {e}"))?;
    }
    let staged = temp_dir.path().join(format!("{pack}.{}", extension()));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o700);
        }
        let mut out = opts
            .open(&staged)
            .map_err(|e| format!("cannot stage verified grammar pack: {e}"))?;
        out.write_all(bytes)
            .and_then(|()| out.flush())
            .map_err(|e| format!("cannot write verified grammar pack: {e}"))?;
    }
    let language = open_library_at(&staged, display_path, pack, symbol, kinds, states)?;
    #[cfg(windows)]
    std::mem::forget(temp_dir);
    Ok(language)
}

fn open_library_at(
    load_path: &Path,
    display_path: &Path,
    pack: &str,
    symbol: &str,
    kinds: usize,
    states: usize,
) -> Result<Language, String> {
    // SAFETY: `load_path` is either `/proc/self/fd/<verified-fd>` or a freshly
    // written private `0700` file containing the exact SHA-256-verified bytes.
    // The `Library` stays leaked only after `symbol` resolves and the
    // node-kind / parse-state counts match the pinned grammar.
    unsafe {
        let lib = libloading::Library::new(load_path)
            .map_err(|e| format!("cannot load grammar pack {}: {e}", display_path.display()))?;
        let f: libloading::Symbol<unsafe extern "C" fn() -> *const ()> = lib
            .get(symbol.as_bytes())
            .map_err(|e| format!("{} does not export {symbol}: {e}", display_path.display()))?;
        let raw = *f;
        let language = Language::new(tree_sitter_language::LanguageFn::from_raw(raw));
        if (language.node_kind_count(), language.parse_state_count()) != (kinds, states) {
            let found_kinds = language.node_kind_count();
            let found_states = language.parse_state_count();
            drop(language);
            drop(lib);
            return Err(format!(
                "grammar pack {} is a different {pack} grammar ({found_kinds} node kinds, \
                 {found_states} parse states; this build needs {kinds} and {states})",
                display_path.display(),
            ));
        }
        std::mem::forget(lib);
        Ok(language)
    }
}

fn load_uncached(symbol: &str) -> Result<Language, String> {
    let (pack, _, kinds, states) = *PACKS
        .iter()
        .find(|p| p.1 == symbol)
        .ok_or_else(|| format!("{symbol} is not a grammar pack"))?;
    let file_name = format!("{pack}.{}", extension());
    let dirs = search_path();
    let mut found = None;
    for dir in &dirs {
        let candidate = dir.join(&file_name);
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => {
                found = Some((dir.as_path(), candidate));
                break;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "cannot inspect grammar pack {}: {e}",
                    candidate.display()
                ));
            }
        }
    }
    let (dir, path) = found.ok_or_else(|| {
        format!(
            "grammar pack `{file_name}` is not installed (this build does not link {pack}); \
             build it with tools/build_grammar_packs.py and put it in one of: {}",
            dirs.iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let (file, bytes) = open_verified_pack(dir, &path)?;
    // The digest check comes before dlopen: loading runs the library's code.
    verify_bytes(pack, &path, &bytes)?;
    load_library_no_toctou(pack, symbol, &path, &file, &bytes, kinds, states)
}

/// A grammar: linked in when its feature is enabled, else from its pack.
#[macro_export]
#[doc(hidden)]
macro_rules! grammar {
    ($feature:literal, $symbol:literal, $linked:expr) => {{
        #[cfg(feature = $feature)]
        let language: ::std::result::Result<::tree_sitter::Language, String> =
            Ok(::tree_sitter::Language::from($linked));
        #[cfg(not(feature = $feature))]
        let language = $crate::grammar_packs::load($symbol);
        language
    }};
}

/// `grammars`: where each long-tail grammar comes from in this build.
pub fn report() -> String {
    let mut lines = vec![];
    for (pack, symbol, _, _) in PACKS {
        let linked = linked(symbol);
        let state = if linked {
            "linked".to_string()
        } else {
            match load(symbol) {
                Ok(_) => "pack".into(),
                Err(e) => format!("missing: {e}"),
            }
        };
        lines.push(format!("{pack:<11} {symbol:<30} {state}"));
    }
    lines.push(format!(
        "pack search path: {}",
        search_path()
            .iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    lines.join("\n")
}

// The arms are cfg-dependent, so they are not a `matches!`.
#[allow(clippy::match_like_matches_macro)]
fn linked(symbol: &str) -> bool {
    match symbol {
        "tree_sitter_verilog" => cfg!(feature = "grammar-verilog"),
        "tree_sitter_ocaml" | "tree_sitter_ocaml_interface" => cfg!(feature = "grammar-ocaml"),
        "tree_sitter_fortran" => cfg!(feature = "grammar-fortran"),
        "tree_sitter_julia" => cfg!(feature = "grammar-julia"),
        "tree_sitter_objc" => cfg!(feature = "grammar-objc"),
        "tree_sitter_elixir" => cfg!(feature = "grammar-elixir"),
        "tree_sitter_powershell" => cfg!(feature = "grammar-powershell"),
        "tree_sitter_zig" => cfg!(feature = "grammar-zig"),
        "tree_sitter_dm" => cfg!(feature = "grammar-dm"),
        "tree_sitter_commonlisp" => cfg!(feature = "grammar-commonlisp"),
        _ => false,
    }
}

#[cfg(test)]
mod verify_tests {
    /// The engine alone links its own grammars; the counts are theirs.
    #[test]
    fn the_table_holds_the_counts_of_the_engines_own_grammars() {
        let foreign = super::foreign_grammars();
        assert!(foreign.is_empty(), "{}", foreign.join("\n"));
    }

    #[test]
    fn unsigned_manifest_is_rejected_and_built_in_digests_are_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let pack_bytes = b"not really a library";
        let pack = dir.path().join("zig.so");
        std::fs::write(&pack, pack_bytes).unwrap();
        let digest = super::hex(&<sha2::Sha256 as sha2::Digest>::digest(pack_bytes));
        // Even with a matching co-located manifest.json, loading fails closed
        // when no built-in digests exist and unverified mode is not opted in.
        std::fs::write(
            dir.path().join("manifest.json"),
            serde_json::json!({"packs": {"zig": {"file": "zig.so", "sha256": digest}}}).to_string(),
        )
        .unwrap();
        assert!(
            super::verify_bytes_with("zig", &pack, pack_bytes, None, false)
                .unwrap_err()
                .contains("unsigned manifest.json is not trusted")
        );

        let digests = format!("zig={digest}");
        super::verify_bytes_with("zig", &pack, pack_bytes, Some(&digests), false).unwrap();
        // A pack is checked against its own entry, not any entry.
        assert!(super::verify_bytes_with("dm", &pack, pack_bytes, Some(&digests), false).is_err());
        // Built-in digests cannot be bypassed by allow_unverified.
        assert!(super::verify_bytes_with("zig", &pack, b"swapped", Some(&digests), true).is_err());
        // Explicit unverified opt-in works only when built-in digests are absent.
        super::verify_bytes_with("zig", &pack, pack_bytes, None, true).unwrap();
    }
}

#[cfg(all(test, feature = "grammars-extra"))]
mod tests {
    /// The pinned counts a pack must match are those of the linked grammars.
    #[test]
    fn pack_table_matches_the_linked_grammars() {
        let linked: [(&str, tree_sitter::Language); 11] = [
            ("tree_sitter_verilog", tree_sitter_verilog::LANGUAGE.into()),
            (
                "tree_sitter_ocaml",
                tree_sitter_ocaml::LANGUAGE_OCAML.into(),
            ),
            (
                "tree_sitter_ocaml_interface",
                tree_sitter_ocaml::LANGUAGE_OCAML_INTERFACE.into(),
            ),
            ("tree_sitter_fortran", tree_sitter_fortran::LANGUAGE.into()),
            ("tree_sitter_julia", tree_sitter_julia::LANGUAGE.into()),
            ("tree_sitter_objc", tree_sitter_objc::LANGUAGE.into()),
            ("tree_sitter_elixir", tree_sitter_elixir::LANGUAGE.into()),
            (
                "tree_sitter_powershell",
                tree_sitter_powershell::LANGUAGE.into(),
            ),
            ("tree_sitter_zig", tree_sitter_zig::LANGUAGE.into()),
            ("tree_sitter_dm", tree_sitter_dm::LANGUAGE.into()),
            (
                "tree_sitter_commonlisp",
                tree_sitter_commonlisp::LANGUAGE_COMMONLISP.into(),
            ),
        ];
        assert_eq!(linked.len(), super::PACKS.len());
        for ((symbol, language), (_, pack_symbol, kinds, states)) in linked.iter().zip(super::PACKS)
        {
            assert_eq!(symbol, pack_symbol);
            assert_eq!(
                (language.node_kind_count(), language.parse_state_count()),
                (*kinds, *states),
                "{symbol}"
            );
            assert!(super::linked(symbol));
        }
    }

    /// Two packs loaded one after the other, each file closed after its load,
    /// are two libraries, though the second file gets the first one's
    /// descriptor number.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_second_pack_is_not_taken_for_the_first() {
        let dir = tempfile::tempdir().unwrap();
        for (pack, kinds) in [("first", 3usize), ("second", 5)] {
            let symbol = format!("tree_sitter_{pack}");
            let source = dir.path().join(format!("{pack}.c"));
            // The head of a `TSLanguage`: version, symbols, aliases, tokens,
            // external tokens, states.
            std::fs::write(
                &source,
                format!(
                    "static const unsigned language[256] = {{14, {kinds}, 0, 0, 0, 7}};\n\
                     const void *{symbol}(void) {{ return language; }}\n"
                ),
            )
            .unwrap();
            let library = dir.path().join(format!("{pack}.so"));
            let built = std::process::Command::new("cc")
                .args(["-shared", "-fPIC", "-o"])
                .args([&library, &source])
                .status()
                .unwrap();
            assert!(built.success());
            let bytes = std::fs::read(&library).unwrap();
            let file = std::fs::File::open(&library).unwrap();
            let language =
                super::load_library_no_toctou(pack, &symbol, &library, &file, &bytes, kinds, 7)
                    .unwrap();
            assert_eq!(language.node_kind_count(), kinds, "{pack}");
        }
    }
}
