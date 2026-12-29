// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/paths.py, graphify/security.py
//! Port of graphify/security.py at 20a20d30d8e7eef77675651f0199d87f913bd3e7.
//! Transport uses native Rust HTTP/TLS with a validated, pinned DNS address.
use crate::{
    Result, fsutil, ip_policy_data,
    python_compat::{repr_string, string},
};
use reqwest::Url;
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    io::Read,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

pub const MAX_FETCH_BYTES: usize = 52_428_800;
pub const MAX_TEXT_BYTES: usize = 10_485_760;
pub const MAX_GRAPH_FILE_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_LABEL_LEN: usize = 256;
pub const METADATA_MAX_VALUE_LEN: usize = 512;
pub const METADATA_MAX_LIST_ITEMS: usize = 50;
pub const METADATA_MAX_ATTRIBUTES: usize = 100; // Upstream defines but does not enforce it.
/// The output directory when `GRAPHICLE_OUT` is not set.
pub const DEFAULT_OUT_DIR: &str = ".graphicle";
/// The output directory: `GRAPHICLE_OUT` (a name relative to the project root
/// or an absolute path), else [`DEFAULT_OUT_DIR`] (see [`out_dir_from`]).
pub static OUT_DIR: LazyLock<String> = LazyLock::new(|| {
    let raw = std::env::var("GRAPHICLE_OUT").ok();
    let (dir, warning) = out_dir_from(raw.as_deref());
    if let Some(warning) = warning {
        eprintln!("{warning}");
    }
    dir
});
/// `_out_from_env` (Graphify 0.9.86, #4329): `GRAPHICLE_OUT` stripped, or the
/// default when it is unset or blank, or names the project itself or a parent
/// of it (`.`, `..`, `../..`): output there would land in the project root and
/// `uninstall --purge` would delete the project. The second value is the
/// warning a rejected value earns.
pub fn out_dir_from(raw: Option<&str>) -> (String, Option<String>) {
    let whitespace = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let value = raw.unwrap_or("").trim_matches(whitespace);
    if value.is_empty() {
        return (DEFAULT_OUT_DIR.into(), None);
    }
    let normalized = crate::paths::normpath(value);
    let only_parents = std::path::Path::new(&normalized)
        .components()
        .all(|c| matches!(c, std::path::Component::ParentDir));
    if normalized == "." || only_parents {
        let warning = format!(
            "warning: GRAPHICLE_OUT={} points at the project or a parent of it; using {} instead",
            crate::python_compat::repr_string(value),
            crate::python_compat::repr_string(DEFAULT_OUT_DIR)
        );
        return (DEFAULT_OUT_DIR.into(), Some(warning));
    }
    (value.into(), None)
}

pub fn out_dir_name(output: &str) -> String {
    crate::paths::out_dir_name(output)
}

pub fn max_graph_file_bytes_from(raw: &str, default: u64) -> u64 {
    let whitespace = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let raw = raw.trim_matches(whitespace).to_uppercase();
    let (number, multiplier) = if let Some(value) = raw.strip_suffix("GB") {
        (value.trim_matches(whitespace), 1024u64 * 1024 * 1024)
    } else if let Some(value) = raw.strip_suffix("MB") {
        (value.trim_matches(whitespace), 1024u64 * 1024)
    } else {
        (raw.as_str(), 1)
    };
    // int() accepts single internal underscores, but not a leading/trailing one.
    let digits = number.strip_prefix('+').unwrap_or(number);
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return default;
    }
    let mut decimal = String::new();
    for c in digits.chars() {
        if c == '_' {
            decimal.push(c);
            continue;
        }
        let cp = c as u32;
        let index = crate::decimal_data::DECIMAL.partition_point(|(start, _)| *start <= cp);
        if index == 0 || cp > crate::decimal_data::DECIMAL[index - 1].1 {
            return default;
        }
        decimal
            .push((b'0' + ((cp - crate::decimal_data::DECIMAL[index - 1].0) % 10) as u8) as char);
    }
    let parsed = decimal
        .replace('_', "")
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0);
    parsed
        .and_then(|n| n.checked_mul(multiplier))
        .unwrap_or(default)
}

pub fn max_graph_file_bytes() -> u64 {
    max_graph_file_bytes_from(
        &std::env::var("GRAPHICLE_MAX_GRAPH_BYTES").unwrap_or_default(),
        MAX_GRAPH_FILE_BYTES,
    )
}

pub fn ip_is_blocked(ip: IpAddr) -> bool {
    let (value, ranges) = match ip {
        IpAddr::V4(ip) => (u32::from(ip) as u128, ip_policy_data::BLOCKED_V4),
        IpAddr::V6(ip) => {
            let value = u128::from(ip);
            if value >> 32 == 0x0064_ff9b_0000_0000_0000_0000 {
                (u128::from(value as u32), ip_policy_data::BLOCKED_V4)
            } else {
                (value, ip_policy_data::BLOCKED_V6)
            }
        }
    };
    let index = ranges.partition_point(|(start, _)| *start <= value);
    index > 0 && value <= ranges[index - 1].1
}

pub trait Resolver {
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>>;
}

pub struct SystemResolver;
impl Resolver for SystemResolver {
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        (host.trim_matches(['[', ']']), port)
            .to_socket_addrs()
            .map(Iterator::collect)
            .map_err(|error| format!("OSError: {error}"))
            .map_err(crate::Error::from)
    }
}

fn parsed_url(url: &str) -> Result<Url> {
    // `urllib.parse.urlsplit`: the text before the first `:` is a scheme
    // only when it starts with an ASCII letter and holds nothing but
    // letters, digits, `+`, `-` and `.`; anything else (`user:pw@host`,
    // `//token@host:8443`) has no scheme, so no part of it is echoed.
    let (scheme, rest) = url
        .split_once(':')
        .filter(|(s, _)| {
            s.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        })
        .map(|(s, rest)| (s.to_ascii_lowercase(), rest))
        .unwrap_or_default();
    // No refusal echoes the URL: the scheme check runs before the
    // credential check, so `ftp://user:pw@host` would leak its secret
    // (Graphify 0.9.131, #6100).
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "ValueError: Blocked URL scheme '{scheme}' - only http and https are allowed."
        )
        .into());
    }
    check_netloc(url, rest)?;
    Ok(Url::parse(url).map_err(|error| format!("ValueError: Invalid URL: {error}"))?)
}
/// Graphify 0.9.94 (#4643, #4644, #4645): embedded `user:pass@` credentials,
/// a non-numeric, out-of-range or zero port, and a missing hostname are
/// refused before any request, and again on every redirect. The netloc is
/// split the way Python's `urllib.parse.urlparse` splits it: the text after
/// `//` up to the first `/`, `?` or `#`, with tabs and line breaks removed.
fn check_netloc(_url: &str, rest: &str) -> Result<()> {
    let refuse = |what: &str| -> crate::Error { format!("ValueError: Blocked URL {what}").into() };
    let rest = rest.replace(['\t', '\r', '\n'], "");
    let netloc = match rest.strip_prefix("//") {
        Some(after) => &after[..after.find(['/', '?', '#']).unwrap_or(after.len())],
        None => "",
    };
    // Any `@` gives Python a (possibly empty) username.
    if netloc.contains('@') {
        return Err(refuse(
            "containing embedded credentials (credentials redacted from error)",
        ));
    }
    if netloc.contains('\\') {
        return Err(refuse("containing a backslash in the authority"));
    }
    let (host, port) = match netloc.split_once('[') {
        Some((_, bracketed)) => {
            let (host, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            (host, after.split_once(':').map_or("", |(_, port)| port))
        }
        None => netloc.split_once(':').unwrap_or((netloc, "")),
    };
    if !port.is_empty() {
        let number = port
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| port.parse::<u32>().ok())
            .flatten()
            .filter(|n| *n <= 65535);
        match number {
            None => return Err(refuse("with an invalid port")),
            Some(0) => return Err(refuse("with port 0")),
            Some(_) => {}
        }
    }
    if host.is_empty() {
        return Err(refuse("without a hostname"));
    }
    Ok(())
}

/// A redirect's URL as Python's `urljoin(current, location)` writes it, for
/// [`check_netloc`]: a Location with another scheme, or with a netloc of its
/// own, as given (a scheme-relative one under the current scheme); otherwise
/// `joined`, which keeps the current, already checked netloc. As `urlsplit`,
/// leading control characters and spaces, and tabs and line breaks, are
/// dropped first.
fn urljoin_text(current: &Url, location: &str, joined: &Url) -> String {
    let cleaned: String = location
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    // Some(true): another scheme, or this one with a netloc of its own.
    let as_written = cleaned
        .split_once(':')
        .filter(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        })
        .map(|(scheme, rest)| {
            !scheme.eq_ignore_ascii_case(current.scheme()) || rest.starts_with("//")
        });
    match as_written {
        Some(true) => cleaned,
        None if cleaned.starts_with("//") => format!("{}:{cleaned}", current.scheme()),
        _ => joined.as_str().to_owned(),
    }
}

pub fn redact_url(raw: &str) -> String {
    if let Ok(mut parsed) = Url::parse(raw) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        return parsed.to_string();
    }
    let stripped = raw.split(['?', '#']).next().unwrap_or(raw);
    redact_secrets(stripped)
}

pub(crate) fn validate_and_resolve_url_with(
    url: &str,
    resolver: &impl Resolver,
    https_only: bool,
) -> Result<(Url, Option<SocketAddr>)> {
    let parsed = parsed_url(url)?;
    if https_only && parsed.scheme() != "https" {
        return Err(format!(
            "ValueError: Blocked URL scheme '{}' - only https is allowed.",
            parsed.scheme()
        )
        .into());
    }
    let resolved = if let Some(host) = parsed.host_str() {
        // A trailing dot (`metadata.google.internal.`) names the same host
        // and must not slip past the block list (Graphify 0.9.131, #6100).
        let host = host.trim_end_matches('.');
        if host.is_empty() {
            return Err("ValueError: Blocked URL with empty hostname after normalization".into());
        }
        if matches!(
            host.to_ascii_lowercase().as_str(),
            "metadata.google.internal" | "metadata.google.com"
        ) {
            return Err(format!("ValueError: Blocked cloud metadata endpoint '{host}'").into());
        }
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if https_only { 443 } else { 80 });
        // A resolved address is a typed IP, so upstream's unparseable
        // address case cannot arise here.
        let addresses = resolver
            .resolve(host, port)
            .map_err(|error| format!("ValueError: DNS resolution failed for '{host}': {error}"))?;
        let mut first = None;
        for address in addresses {
            if ip_is_blocked(address.ip()) {
                return Err(format!(
                    "ValueError: Blocked private/internal IP {} (resolved from '{host}')",
                    address.ip()
                )
                .into());
            }
            if first.is_none() {
                first = Some(address);
            }
        }
        if first.is_none() {
            return Err(
                format!("OSError: SSRF blocked: no usable address resolved from '{host}'").into(),
            );
        }
        first
    } else {
        None
    };
    Ok((parsed, resolved))
}

pub fn validate_url_with(url: &str, resolver: &impl Resolver) -> Result<String> {
    validate_and_resolve_url_with(url, resolver, false)?;
    Ok(url.to_owned())
}

pub fn validate_url(url: &str) -> Result<String> {
    validate_url_with(url, &SystemResolver)
}

pub fn resolve_and_validate(host: &str, port: u16, resolver: &impl Resolver) -> Result<SocketAddr> {
    let addresses = resolver.resolve(host, port)?;
    if let Some(address) = addresses.into_iter().next() {
        if ip_is_blocked(address.ip()) {
            return Err(format!(
                "OSError: SSRF blocked: IP {} resolved from '{host}' is private/reserved",
                address.ip()
            )
            .into());
        }
        return Ok(address);
    }
    Err(format!("OSError: SSRF blocked: no usable address resolved from '{host}'").into())
}

pub struct FetchResponse {
    pub status: u16,
    pub location: Option<String>,
    pub body: Box<dyn Read + Send>,
}

pub trait Transport {
    fn get(&mut self, url: &Url, address: SocketAddr, timeout: Duration) -> Result<FetchResponse>;
}

pub struct PinnedHttpTransport;

fn http_error(error: reqwest::Error) -> String {
    use std::error::Error;
    // The URL may be a redirect target with a signed query.
    let error = error.without_url();
    let mut details = vec![error.to_string()];
    let mut cause = error.source();
    while let Some(error) = cause {
        details.push(error.to_string());
        cause = error.source();
    }
    crate::net::with_hint(format!("URLError: {}", details.join(": ")))
}
impl Transport for PinnedHttpTransport {
    fn get(&mut self, url: &Url, address: SocketAddr, timeout: Duration) -> Result<FetchResponse> {
        let host = url.host_str().ok_or("ValueError: URL has no hostname")?;
        let client = crate::net::blocking_client(|builder| {
            builder
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(timeout)
                .resolve_to_addrs(host, &[address])
                .user_agent(concat!("Mozilla/5.0 graphicle/", env!("CARGO_PKG_VERSION")))
        })
        .map_err(http_error)?;
        // The URL keeps the original hostname for Host, SNI and certificate checks.
        let response = client.get(url.clone()).send().map_err(http_error)?;
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        Ok(FetchResponse {
            status,
            location,
            body: Box::new(response),
        })
    }
}

pub(crate) fn safe_fetch_stream_with(
    url: &str,
    max_bytes: u64,
    timeout: Duration,
    https_only: bool,
    resolver: &impl Resolver,
    transport: &mut impl Transport,
    mut on_chunk: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u64> {
    let started = std::time::Instant::now();
    let (mut current, mut address) = validate_and_resolve_url_with(url, resolver, https_only)?;
    let mut redirects = HashMap::new();
    let mut redirect_count = 0;
    loop {
        let remaining = timeout
            .checked_sub(started.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or("OSError: download timed out")?;
        let addr = address.ok_or("ValueError: URL has no hostname")?;
        let mut response = transport.get(&current, addr, remaining)?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = response.location
        {
            let target = current
                .join(&location)
                .map_err(|error| format!("ValueError: Invalid redirect: {error}"))?;
            // Checked first as upstream checks it: urllib hands
            // `redirect_request` the URL as `urljoin` writes it, with an
            // absolute or scheme-relative Location's netloc as given, so
            // `https://@example.com/` is refused (an empty username) instead
            // of being normalised to `https://example.com/` and followed.
            validate_and_resolve_url_with(
                &urljoin_text(&current, &location, &target),
                resolver,
                https_only,
            )?;
            let (validated, next_addr) =
                validate_and_resolve_url_with(target.as_str(), resolver, https_only)?;
            let count = redirects.entry(validated.as_str().to_owned()).or_insert(0);
            *count += 1;
            redirect_count += 1;
            if *count > 4 || redirect_count > 10 {
                return Err(format!("HTTPError: {}: redirect loop", response.status).into());
            }
            current = validated;
            address = next_addr;
            continue;
        }
        if !(200..300).contains(&response.status) {
            return Err(format!("HTTPError: {}: HTTP {}", response.status, response.status).into());
        }
        let mut total = 0u64;
        let mut buffer = [0u8; 65_536];
        loop {
            if started.elapsed() > timeout {
                return Err("OSError: download timed out".into());
            }
            let count = response
                .body
                .read(&mut buffer)
                .map_err(|error| format!("OSError: {error}"))?;
            if count == 0 {
                break;
            }
            let next_total = total.saturating_add(count as u64);
            if next_total > max_bytes {
                return Err(format!(
                    "OSError: Response from {} exceeds size limit ({} MB). Aborting download.",
                    repr_string(&redact_url(url)),
                    max_bytes / 1_048_576
                )
                .into());
            }
            on_chunk(&buffer[..count])?;
            total = next_total;
        }
        return Ok(total);
    }
}

pub fn safe_fetch_with(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
    resolver: &impl Resolver,
    transport: &mut impl Transport,
) -> Result<Vec<u8>> {
    let mut content = Vec::new();
    safe_fetch_stream_with(
        url,
        max_bytes as u64,
        timeout,
        false,
        resolver,
        transport,
        |chunk| {
            content.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    Ok(content)
}

pub fn safe_fetch(url: &str, max_bytes: usize, timeout: Duration) -> Result<Vec<u8>> {
    safe_fetch_with(
        url,
        max_bytes,
        timeout,
        &SystemResolver,
        &mut PinnedHttpTransport,
    )
}
pub fn safe_fetch_text(url: &str, max_bytes: usize, timeout: Duration) -> Result<String> {
    Ok(String::from_utf8_lossy(&safe_fetch(url, max_bytes, timeout)?).into_owned())
}

pub fn validate_graph_path_with(
    path: &Path,
    base: Option<&Path>,
    output: &str,
    output_name: &str,
) -> Result<PathBuf> {
    let resolved = fsutil::resolve_missing(path).map_err(|error| format!("OSError: {error}"))?;
    let base = if let Some(base) = base {
        base.to_path_buf()
    } else {
        resolved
            .ancestors()
            .find(|candidate| {
                candidate
                    .file_name()
                    .is_some_and(|name| name == output_name)
            })
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(output))
    };
    let base = fsutil::resolve_missing(&base).map_err(|error| format!("OSError: {error}"))?;
    if !base.exists() {
        return Err(format!(
            "ValueError: Graph base directory does not exist: {}. Run /graphicle first to build the graph.",
            base.display()
        ).into());
    }
    if !resolved.starts_with(&base) {
        return Err(format!(
            "ValueError: Path {} escapes the allowed directory {}. Only paths inside .graphicle/ are permitted.",
            repr_string(&fsutil::path_string(path)),
            base.display()
        ).into());
    }
    if !resolved.exists() {
        return Err(format!(
            "FileNotFoundError: Graph file not found: {}",
            resolved.display()
        )
        .into());
    }
    Ok(resolved)
}
pub fn validate_graph_path(path: &Path, base: Option<&Path>) -> Result<PathBuf> {
    validate_graph_path_with(path, base, &OUT_DIR, &out_dir_name(&OUT_DIR))
}

fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('_');
        }
        out.push(c);
    }
    out
}

pub fn check_graph_file_size_cap_with(path: &Path, cap: u64) -> Result<()> {
    if let Ok(metadata) = path.metadata()
        && metadata.len() > cap
    {
        return Err(format!(
            "ValueError: graph file {} is {} bytes, exceeds {}-byte cap\n(set GRAPHICLE_MAX_GRAPH_BYTES=<bytes> or GRAPHICLE_MAX_GRAPH_BYTES=<N>GB to raise the limit)",
            fsutil::path_string(path),
            grouped(metadata.len()),
            grouped(cap)
        ).into());
    }
    Ok(())
}
pub fn check_graph_file_size_cap(path: &Path) -> Result<()> {
    check_graph_file_size_cap_with(path, max_graph_file_bytes())
}

/// The size cap where the engine reads a graph to update, serve or query it:
/// [`check_graph_file_size_cap`], except that a graph.json this engine wrote
/// itself ([`note_written_graph`]) is read whatever its size, unless
/// `GRAPHICLE_MAX_GRAPH_BYTES` is set. The cap guards against a graph file
/// from elsewhere (one a repository ships, or another machine wrote) that
/// would exhaust memory; the engine's own output of a large project, such as
/// kubernetes (over 512 MiB), is not one, and refusing it stopped every
/// `update` after the first. Graphicle's own rule; upstream caps every read.
///
/// A large graph.json without a record stays refused, whoever wrote it: one
/// an earlier release wrote (before the records) is refused like one from
/// elsewhere, and the error says how to rebuild it once so that it gets one.
pub fn check_own_graph_size_cap(path: &Path) -> Result<()> {
    let Err(error) = check_graph_file_size_cap(path) else {
        return Ok(());
    };
    if std::env::var("GRAPHICLE_MAX_GRAPH_BYTES").is_ok() {
        return Err(error);
    }
    if graph_stamp(path).is_some_and(|(stamp, text)| {
        std::fs::read_to_string(stamp).is_ok_and(|saved| saved == text)
    }) {
        return Ok(());
    }
    Err(format!(
        "{error}\n(this engine reads a graph.json it wrote itself at any size, but has no record \
         of writing this one, as for one an earlier release wrote: if it is the project's own, \
         rebuild it once with `GRAPHICLE_MAX_GRAPH_BYTES=<N>GB {} extract --force <project>` \
         (add --code-only without an LLM backend); the graph.json that writes is read without \
         the setting)",
        crate::cli::program()
    )
    .into())
}

/// The most bytes to read of the graph file at `path` once
/// [`check_own_graph_size_cap`] lets it through: the cap, or the size of a
/// larger graph this engine wrote itself.
pub fn own_graph_read_limit(path: &Path) -> Result<u64> {
    check_own_graph_size_cap(path)?;
    let size = path.metadata().map_or(0, |metadata| metadata.len());
    Ok(size.max(max_graph_file_bytes()))
}

/// The folder of the per-user records of large graph files this engine wrote:
/// `~/.graphicle-graph/graph-stamps`, outside every project, so a repository
/// cannot ship one.
fn graph_stamp_folder() -> Option<PathBuf> {
    crate::global_graph::GlobalStore::default_location()
        .ok()
        .map(|store| store.directory.join("graph-stamps"))
}

/// The record of the graph file at `path` as it is now: its record file
/// (named by a digest of the resolved path) and the text it holds, the path,
/// size, modification time and, on Unix, device and inode. Any later change
/// of the file makes the text differ.
fn graph_stamp(path: &Path) -> Option<(PathBuf, String)> {
    use sha2::Digest;
    let real = std::fs::canonicalize(path).ok()?;
    let metadata = std::fs::metadata(&real).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}", metadata.dev(), metadata.ino())
    };
    #[cfg(not(unix))]
    let file = String::new();
    let name = fsutil::path_string(&real);
    let key = format!("{:x}", sha2::Sha256::digest(name.as_bytes()));
    let text = serde_json::json!({"path": name, "bytes": metadata.len(),
        "modified_ns": modified.to_string(), "file": file})
    .to_string();
    Some((
        graph_stamp_folder()?.join(format!("{}.json", &key[..32])),
        text,
    ))
}

/// Called after every rename into place (`paths::os_replace_with_fallback_with`,
/// which atomic writes, `paths::replace_file` and the rebuild's temporary
/// graph go through): a graph.json, or its history.json, larger than the
/// default cap gets a record for [`check_own_graph_size_cap`]; a smaller one
/// drops a record its path had. Failures are ignored: without a record the
/// cap applies, as before.
pub fn note_written_graph(path: &Path) {
    let name = path.file_name().and_then(|name| name.to_str());
    if !matches!(name, Some("graph.json" | "history.json")) {
        return;
    }
    let Some((stamp, text)) = graph_stamp(path) else {
        return;
    };
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_GRAPH_FILE_BYTES) {
        if let Some(folder) = stamp.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let _ = std::fs::write(&stamp, text);
    } else {
        let _ = std::fs::remove_file(&stamp);
    }
}

fn no_controls(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| *c > '\x1f' && *c != '\x7f')
}
/// `_SECRET_SHAPE_RE` (Graphify 0.9.93, #4566; 0.9.97): credential shapes
/// redacted from free text copied into labels: vendor-prefixed tokens, JWTs,
/// `Bearer` tokens and URL userinfo. The PEM private-key block is
/// [`PRIVATE_KEY_BLOCK`]. Shape-based only, so risk reduction rather than a
/// guarantee. Boundaries are alphanumeric-only lookarounds rather than `\b`,
/// so a token glued to an identifier by `_` still matches (0.9.97); Slack
/// `xoxe-`/`xoxo-` tokens count; the `\b` of `Bearer` is spelled with
/// Python's word class (`regex_compat::word_class`); `\s` is Python's
/// whitespace (`fsutil::PY_WHITESPACE`).
static SECRET_SHAPE: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
    let space = crate::fsutil::PY_WHITESPACE
        .trim_start_matches('[')
        .trim_end_matches(']');
    // Userinfo up to the last `@` before the host: the user may be empty
    // (`redis://:pw@host`) and the password may hold `@` or `/`.
    let userinfo = format!("(?<=://)[^{space}/@]*:[^{space}?#]*(?=@[^{space}@/?#]+)");
    fancy_regex::Regex::new(&format!("{}|{userinfo}", token_pattern()))
        .expect("verified credential pattern")
});
/// [`SECRET_SHAPE`] without URL userinfo, which [`Userinfo`] finds instead.
/// Without that alternative the search takes a few steps per character, so a
/// line of several megabytes stays under this limit; the default gives up on
/// one of about 120 KB.
static TOKEN_SHAPE: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
    fancy_regex::RegexBuilder::new(&token_pattern())
        .backtrack_limit(100_000_000)
        .build()
        .expect("verified credential pattern")
});
fn token_pattern() -> String {
    let w = crate::regex_compat::word_class();
    let alnum = "[A-Za-z0-9]";
    [
        format!("(?<!{alnum})(?:AKIA|ASIA)[0-9A-Z]{{16}}(?!{alnum})"),
        format!("(?<!{alnum})gh[pousr]_[A-Za-z0-9]{{36,}}"),
        format!("(?<!{alnum})github_pat_[A-Za-z0-9_]{{22,}}"),
        format!("(?<!{alnum})xox[abeoprs]-[A-Za-z0-9-]{{10,}}"),
        format!("(?<!{alnum})[sr]k_(?:live|test)_[A-Za-z0-9]{{10,}}"),
        // A digit is required, so hyphenated prose (`sk-learn-...`) stays.
        format!("(?<!{alnum})sk-(?:ant-|proj-)?(?=[A-Za-z0-9_-]*[0-9])[A-Za-z0-9_-]{{20,}}"),
        format!("(?<!{alnum})AIza[0-9A-Za-z_-]{{35}}"),
        // The payload segment may be tiny (`e30` is `{}`).
        format!("(?<!{alnum})eyJ[A-Za-z0-9_-]{{10,}}\\.[A-Za-z0-9_-]{{2,}}\\.[A-Za-z0-9_-]{{10,}}"),
        // `(?<=\bBearer )`: the seven characters before are `Bearer ` and the
        // one before those is no word character.
        format!("(?<=Bearer )(?<!{w}.{{7}})[A-Za-z0-9._~+/=-]{{16,}}"),
    ]
    .join("|")
}
/// A PEM private-key block from its header through the END line, or to the
/// end of the text when the block is cut off: the base64 body is the secret,
/// not the header (Graphify 0.9.97). Upstream's single pattern holds it as an
/// alternative; here it spans lines, so it is cut out before the
/// line-by-line pass.
static PRIVATE_KEY_BLOCK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?:.*?-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|.*)",
    )
    .expect("verified private-key pattern")
});
pub const REDACTED_MARKER: &str = "[redacted]";
/// `redact_secrets`: credential-shaped substrings of `text` replaced with
/// `[redacted]`, applied to docstring and comment text before it becomes a
/// rationale label.
///
/// The text is searched one line at a time, which gives upstream's
/// whole-text `re.sub` result: no shape matches across a line break (its
/// classes and `.` exclude `\n`, and its lookarounds see a line's edge as
/// they see the `\n` beside it). The engine's backtracking limit then applies
/// to each line rather than to the whole text, which a long docstring of
/// ordinary prose exhausted (from about 50,000 characters), so that it came
/// back as `[redacted]` whole. A line the engine cannot finish is still
/// redacted whole rather than keep a possible secret: a known difference for
/// a single line of tens of thousands of characters.
pub fn redact_secrets(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    // A PEM private-key block spans lines: each is cut out first, and the
    // text around it is searched line by line (Graphify 0.9.97), so the
    // marker itself is never searched again.
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for block in PRIVATE_KEY_BLOCK.find_iter(text) {
        out.push_str(&redact_lines(&text[last..block.start()]));
        out.push_str(REDACTED_MARKER);
        last = block.end();
    }
    out.push_str(&redact_lines(&text[last..]));
    out
}
/// The bytes `start..end` of `text` without the parts of credentials that
/// either cut splits, as the range `(head, tail)` left between them (empty or
/// reversed when nothing is left). A private-key block without its END line
/// counts over its key lines only, so a header named in prose hides nothing
/// after it.
pub(crate) fn cut_secrets(text: &str, start: usize, end: usize) -> (usize, usize) {
    // The widest look around a cut inside one line; a signed token with many
    // claims is a few kilobytes long.
    const REACH: usize = 16_384;
    let (mut head, mut tail) = (start, end);
    let mut keys: Vec<(usize, usize)> = vec![];
    for block in PRIVATE_KEY_BLOCK.find_iter(text) {
        let body = block.as_str();
        let closed = body
            .rfind("-----END ")
            .is_some_and(|i| body[i..].contains("PRIVATE KEY") && body.ends_with("-----"));
        if closed {
            keys.push((block.start(), block.end()));
            continue;
        }
        // A block that never ends runs to the end of the text: every header
        // in it has key lines of its own.
        for (i, _) in body.match_indices("-----BEGIN ") {
            let rest = &body[i..];
            if rest
                .lines()
                .next()
                .is_some_and(|l| l.contains("PRIVATE KEY"))
            {
                keys.push((block.start() + i, block.start() + i + key_lines(rest)));
            }
        }
    }
    for (from, to) in keys {
        if from < start && start < to {
            head = head.max(to.min(end));
        }
        if from < end && end < to {
            tail = tail.min(from.max(start));
        }
    }
    for (at, first) in [(start, true), (end, false)] {
        let from = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let from = from.max(text.floor_char_boundary(at.saturating_sub(REACH)));
        let to = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let to = to.min(text.ceil_char_boundary((at + REACH).min(text.len())));
        for found in line_secrets(&text[from..to]).unwrap_or_default() {
            let (from, to) = (from + found.start, from + found.end);
            // What the pattern only looks at, `Bearer ` or `://` before the
            // credential and `@h` after URL userinfo, gives it its shape: a
            // cut there leaves the credential whole and unrecognisable.
            let before = ["Bearer ", "://"]
                .into_iter()
                .find(|p| text[..from].ends_with(p))
                .map_or(0, str::len);
            let after = text[to..]
                .strip_prefix('@')
                .filter(|_| before == 3)
                .map_or(0, |host| 1 + host.chars().next().map_or(0, char::len_utf8));
            if first && from - before < start && start < to {
                head = head.max(to.min(end));
            }
            if !first && from < end && end < to + after {
                tail = tail.min(from.max(start));
            }
        }
    }
    (head, tail)
}
/// The length of a cut-off private-key block from its header over the lines
/// that can be its body: base64, `Name: value` headers and blank lines.
fn key_lines(block: &str) -> usize {
    let mut length = 0;
    for (i, line) in block.split_inclusive('\n').enumerate() {
        let body = line.trim();
        let header = body.split_once(": ").is_some_and(|(name, _)| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        let base64 = body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
        if i > 0 && !header && !base64 {
            break;
        }
        length += line.len();
    }
    length
}
/// The URL userinfo alternative of upstream's pattern,
/// `(?<=://)[^\s/@]*:[^\s?#]*(?=@[^\s@/?#]+)`: up to the last `@` before the
/// host. As a pattern it tries every colon against the rest of the line for
/// every `://`, which a line of minified JSON or HTML exhausts.
struct Userinfo<'a> {
    line: &'a str,
    /// The last run of text without whitespace, `?` or `#` looked at: its
    /// end, and its last `@` that a host character follows.
    run: Option<(usize, Option<usize>)>,
}
impl Userinfo<'_> {
    /// The first userinfo that starts at or after `from`.
    fn next(&mut self, from: usize) -> Option<std::ops::Range<usize>> {
        let space = crate::dedup_strings::whitespace;
        // The `://` itself may lie before `from`.
        let mut at = self.line.floor_char_boundary(from.saturating_sub(3));
        while let Some(found) = self.line[at..].find("://") {
            let start = at + found + 3;
            at = start;
            if start < from {
                continue;
            }
            let rest = &self.line[start..];
            let user = &rest[..rest
                .find(|c: char| c == '/' || c == '@' || space(c))
                .unwrap_or(rest.len())];
            // The password starts after the user's last colon: an earlier one
            // reaches no `@` that this one does not.
            let Some(colon) = user.rfind(':') else {
                continue;
            };
            let password = start + colon + 1;
            let last = match self.run {
                Some((end, last)) if password <= end => last,
                _ => {
                    let rest = &self.line[password..];
                    let end = rest
                        .find(|c: char| c == '?' || c == '#' || space(c))
                        .unwrap_or(rest.len());
                    let host = |c: char| !space(c) && !matches!(c, '@' | '/' | '?' | '#');
                    let last = rest[..end]
                        .rmatch_indices('@')
                        .map(|(i, _)| i)
                        .find(|i| rest[i + 1..].chars().next().is_some_and(host))
                        .map(|i| password + i);
                    self.run = Some((password + end, last));
                    last
                }
            };
            if let Some(last) = last.filter(|last| *last >= password) {
                return Some(start..last);
            }
        }
        None
    }
}
/// The credentials of one line, leftmost first. A line that exhausts the
/// engine's backtracking limit on [`SECRET_SHAPE`] is searched in two parts
/// with the same result; an error when that reaches the limit too.
fn line_secrets(
    line: &str,
) -> std::result::Result<Vec<std::ops::Range<usize>>, Box<fancy_regex::Error>> {
    let whole: Option<Vec<_>> = SECRET_SHAPE
        .find_iter(line)
        .map(|found| found.ok().map(|m| m.range()))
        .collect();
    match whole {
        Some(found) => Ok(found),
        None => line_secrets_in_parts(line),
    }
}
/// [`line_secrets`] with the URL userinfo found by a scan.
fn line_secrets_in_parts(
    line: &str,
) -> std::result::Result<Vec<std::ops::Range<usize>>, Box<fancy_regex::Error>> {
    let mut userinfo = Userinfo { line, run: None };
    let mut out = vec![];
    let mut from = 0;
    let mut token = TOKEN_SHAPE.find_from_pos(line, 0)?.map(|m| m.range());
    let mut user = userinfo.next(0);
    loop {
        // The other shapes come first in the pattern, so they win a tie.
        let hit = match (&token, &user) {
            (Some(t), Some(u)) if u.start < t.start => u.clone(),
            (Some(t), _) => t.clone(),
            (None, Some(u)) => u.clone(),
            (None, None) => return Ok(out),
        };
        from = from.max(hit.end);
        out.push(hit);
        if token.as_ref().is_some_and(|t| t.start < from) {
            token = TOKEN_SHAPE.find_from_pos(line, from)?.map(|m| m.range());
        }
        if user.as_ref().is_some_and(|u| u.start < from) {
            user = userinfo.next(from);
        }
    }
}
/// [`redact_secrets`] without the PEM blocks, one line at a time.
fn redact_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (body, newline) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        match line_secrets(body) {
            Ok(found) => {
                let mut last = 0;
                for secret in found {
                    out.push_str(&body[last..secret.start]);
                    out.push_str(REDACTED_MARKER);
                    last = secret.end;
                }
                out.push_str(&body[last..]);
            }
            Err(_) => out.push_str(REDACTED_MARKER),
        }
        out.push_str(newline);
    }
    out
}
pub fn sanitize_label(text: &Value) -> String {
    if text.is_null() {
        String::new()
    } else {
        no_controls(&string(text)).take(MAX_LABEL_LEN).collect()
    }
}
pub fn sanitize_metadata_string(value: &Value) -> String {
    let mut escaped = String::new();
    for c in no_controls(&string(value)) {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            _ => escaped.push(c),
        }
    }
    escaped.chars().take(METADATA_MAX_VALUE_LEN).collect()
}
pub fn sanitize_metadata_value(value: &Value) -> Value {
    match value {
        Value::String(_) => Value::String(sanitize_metadata_string(value)),
        Value::Object(_) => Value::Object(sanitize_metadata(Some(value))),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .take(METADATA_MAX_LIST_ITEMS)
                .map(sanitize_metadata_value)
                .collect(),
        ),
        _ => value.clone(),
    }
}
pub fn sanitize_metadata(value: Option<&Value>) -> Map<String, Value> {
    let mut result = Map::new();
    if let Some(Value::Object(metadata)) = value {
        for (key, value) in metadata {
            let key = sanitize_metadata_string(&Value::String(key.clone()));
            if !key.is_empty() {
                result.insert(key, sanitize_metadata_value(value));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    // Graphify 0.9.93 tests/test_security.py, `redact_secrets` cases.
    #[test]
    fn redact_secrets_replaces_credential_shapes_only() {
        for secret in [
            format!("ghp_{}", "a".repeat(36)),
            "AKIAIOSFODNN7EXAMPLE".to_owned(),
            format!("sk_live_{}", "x".repeat(24)),
            "xoxb-1234567890-abcdefghij".to_owned(),
            "-----BEGIN OPENSSH PRIVATE KEY-----".to_owned(),
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijk".to_owned(),
        ] {
            let out = redact_secrets(&format!("see {secret} here"));
            assert!(
                !out.contains(&secret) && out.contains(REDACTED_MARKER),
                "{secret}"
            );
        }
        assert_eq!(
            redact_secrets("postgres://svc:hunter2@db.internal/app"),
            "postgres://[redacted]@db.internal/app"
        );
        assert_eq!(
            redact_secrets("Authorization: Bearer abcDEF123456ghiJKL789mnop"),
            "Authorization: Bearer [redacted]"
        );
        for benign in [
            "use chunked processing; see https://example.com/a/b",
            "see commit 1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b for context",
            "digest sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "run id 550e8400-e29b-41d4-a716-446655440000 completed",
            "class AkiaConfigProvider implements Provider",
            "",
        ] {
            assert_eq!(redact_secrets(benign), benign);
        }
    }
    /// A long docstring of ordinary prose comes back whole: the backtracking
    /// limit applies per line, and a whole-text search of 200,000 characters
    /// exhausted it (the text came back as `[redacted]`). Secrets on any line
    /// are still found, and line breaks are kept.
    #[test]
    fn a_long_docstring_is_searched_line_by_line() {
        let prose = "This module explains how the parser handles nested blocks and why.\n";
        let long = prose.repeat(200_000 / prose.len() + 1);
        assert!(long.len() > 200_000);
        assert_eq!(redact_secrets(&long), long);
        let token = format!("ghp_{}", "a".repeat(36));
        let text = format!("{long}token {token}\r\nend\n\nBearer abcDEF123456ghiJKL789mnop");
        let out = redact_secrets(&text);
        assert_eq!(
            out,
            format!("{long}token [redacted]\r\nend\n\nBearer [redacted]")
        );
        // The same result as one whole-text search where that one finishes.
        let short = format!("{prose}see {token} and postgres://u:p@h/db\n{prose}");
        assert_eq!(
            redact_secrets(&short),
            SECRET_SHAPE
                .replace_all(&short, fancy_regex::NoExpand(REDACTED_MARKER))
                .into_owned()
        );
    }
    /// The two-part search finds what the whole pattern finds.
    #[test]
    fn a_line_searched_in_parts_reads_as_the_whole_pattern() {
        let pieces = [
            "://",
            ":",
            "@",
            "/",
            "?",
            "#",
            " ",
            "\u{a0}",
            "a",
            "é",
            "h.x",
            "Bearer ",
            "sk_live_abcdefghij12",
            "abcdefghijklmnop1",
        ];
        // A fixed linear congruential sequence: the same lines on every run.
        let mut state = 7u64;
        let mut next = |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize % n
        };
        for _ in 0..20_000 {
            let line: String = (0..3 + next(14))
                .map(|_| pieces[next(pieces.len())])
                .collect();
            let whole: Vec<_> = SECRET_SHAPE
                .find_iter(&line)
                .map(|found| found.unwrap().range())
                .collect();
            assert_eq!(line_secrets_in_parts(&line).unwrap(), whole, "{line:?}");
        }
    }
    /// Graphify 0.9.97 tests/test_security.py: URL userinfo edge cases, the
    /// whole PEM block, tokens glued to identifiers, Slack refresh tokens,
    /// short JWT payloads and `sk-` prose.
    #[test]
    fn redact_secrets_0_9_97_shapes() {
        assert_eq!(
            redact_secrets("redis://:s3cretpass@cache.internal"),
            "redis://[redacted]@cache.internal"
        );
        assert_eq!(
            redact_secrets("https://svc:p@ss@host/x"),
            "https://[redacted]@host/x"
        );
        assert_eq!(
            redact_secrets("https://svc:ab/cd@host"),
            "https://[redacted]@host"
        );
        for benign in [
            "https://host:8080/path?email=a@b.com",
            "see https://example.com:443/a and mail ops@example.com",
            "# NOTE: use the sk-learn-compatible-estimator-wrapper here",
        ] {
            assert_eq!(redact_secrets(benign), benign);
        }
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC";
        let full = format!(
            "key:\n-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\nafter"
        );
        assert_eq!(redact_secrets(&full), "key:\n[redacted]\nafter");
        assert!(!redact_secrets(&format!("-----BEGIN PRIVATE KEY-----\n{body}")).contains(body));
        for (secret, text) in [
            (
                "AKIAIOSFODNN7EXAMPLE".to_owned(),
                "AKIAIOSFODNN7EXAMPLE_prod".to_owned(),
            ),
            (
                format!("ghp_{}", "a".repeat(36)),
                format!("token_ghp_{}", "a".repeat(36)),
            ),
            (
                format!("AIza{}", "b".repeat(35)),
                format!("AIza{}_backup", "b".repeat(35)),
            ),
        ] {
            let out = redact_secrets(&text);
            assert!(
                !out.contains(&secret) && out.contains(REDACTED_MARKER),
                "{text}"
            );
        }
        for secret in [
            format!("xoxe-1-{}", "c".repeat(40)),
            format!("eyJhbGciOiJIUzI1NiJ9.e30.{}", "d".repeat(43)),
        ] {
            let out = redact_secrets(&format!("see {secret} here"));
            assert!(
                !out.contains(&secret) && out.contains(REDACTED_MARKER),
                "{secret}"
            );
        }
        assert!(
            redact_secrets(&format!("key sk-proj-{}", "a1".repeat(12))).contains(REDACTED_MARKER)
        );
    }
    struct FixedDns(Vec<SocketAddr>);
    impl Resolver for FixedDns {
        fn resolve(&self, _: &str, _: u16) -> Result<Vec<SocketAddr>> {
            Ok(self.0.clone())
        }
    }
    struct Canned {
        status: u16,
        content: Vec<u8>,
        location: Option<String>,
        calls: usize,
    }
    impl Transport for Canned {
        fn get(&mut self, url: &Url, address: SocketAddr, _: Duration) -> Result<FetchResponse> {
            self.calls += 1;
            assert_eq!(url.host_str(), Some("example.com"));
            assert_eq!(address.ip(), "93.184.215.14".parse::<IpAddr>().unwrap());
            Ok(FetchResponse {
                status: self.status,
                location: self.location.clone(),
                body: Box::new(std::io::Cursor::new(self.content.clone())),
            })
        }
    }
    #[test]
    fn every_resolved_address_and_redirect_is_checked() {
        let dns = FixedDns(vec![
            "93.184.215.14:443".parse().unwrap(),
            "127.0.0.1:443".parse().unwrap(),
        ]);
        assert!(validate_url_with("https://example.com/", &dns).is_err());
        let public = FixedDns(vec!["93.184.215.14:443".parse().unwrap()]);
        let mut redirect = Canned {
            status: 302,
            location: Some("file:///etc/passwd".into()),
            content: vec![],
            calls: 0,
        };
        assert!(
            safe_fetch_with(
                "https://example.com/",
                100,
                Duration::from_secs(1),
                &public,
                &mut redirect
            )
            .unwrap_err()
            .to_string()
            .contains("Blocked URL scheme")
        );
        assert_eq!(redirect.calls, 1);
    }
    #[test]
    fn bounded_reads_reject_overflow_and_non_success_status() {
        let dns = FixedDns(vec!["93.184.215.14:443".parse().unwrap()]);
        let mut source = Canned {
            status: 200,
            location: None,
            content: b"hello".to_vec(),
            calls: 0,
        };
        assert_eq!(
            safe_fetch_with(
                "https://example.com/",
                5,
                Duration::from_secs(1),
                &dns,
                &mut source
            )
            .unwrap(),
            b"hello"
        );
        assert!(
            safe_fetch_with(
                "https://example.com/",
                4,
                Duration::from_secs(1),
                &dns,
                &mut source
            )
            .unwrap_err()
            .to_string()
            .contains("size limit")
        );
        source.status = 404;
        assert!(
            safe_fetch_with(
                "https://example.com/",
                100,
                Duration::from_secs(1),
                &dns,
                &mut source
            )
            .unwrap_err()
            .to_string()
            .starts_with("HTTPError:")
        );
    }
    /// Graphify 0.9.131 (#6100): no refusal echoes the URL's credentials,
    /// the scheme refusal included.
    #[test]
    fn a_malformed_scheme_is_not_echoed() {
        for url in [
            "//super_secret_token@example.com:8443/path",
            "example.com/hook?api_key=secret123&next=https://ok.example",
        ] {
            let error = validate_url_with(url, &NoDns).unwrap_err().to_string();
            assert!(error.contains("Blocked URL scheme ''"), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
        // `alice` is a well-formed scheme name, as urlsplit reads it; what
        // follows the colon is never shown.
        let error = validate_url_with("alice:super_secret_pw@example.com/path", &NoDns)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Blocked URL scheme 'alice'"), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    #[test]
    fn url_refusals_do_not_leak_credentials() {
        let public = FixedDns(vec!["93.184.215.14:443".parse().unwrap()]);
        for url in [
            "https://alice:super_secret_pw@example.com/path",
            "https://alice@example.com/path",
        ] {
            let error = validate_url_with(url, &public).unwrap_err().to_string();
            assert!(
                !error.contains("alice") && !error.contains("super_secret_pw"),
                "{error}"
            );
            assert!(error.to_lowercase().contains("credentials"), "{error}");
        }
        for url in ["ftp://user:topsecret@host/x", "gopher://alice:pw123@host/x"] {
            let error = validate_url_with(url, &public).unwrap_err().to_string();
            assert!(
                !error.contains("topsecret") && !error.contains("pw123"),
                "{error}"
            );
        }
    }
    /// A resolver that must not be asked, and one that records the host.
    struct NoDns;
    impl Resolver for NoDns {
        fn resolve(&self, host: &str, _: u16) -> Result<Vec<SocketAddr>> {
            panic!("DNS must not be called for a blocked host: {host}")
        }
    }
    struct RecordingDns(std::cell::RefCell<Vec<String>>);
    impl Resolver for RecordingDns {
        fn resolve(&self, host: &str, _: u16) -> Result<Vec<SocketAddr>> {
            self.0.borrow_mut().push(host.to_string());
            Ok(vec!["93.184.216.34:80".parse().unwrap()])
        }
    }
    /// Graphify 0.9.131 (#6100): a trailing-dot metadata host is blocked
    /// before any lookup, and a trailing dot is dropped before resolving.
    #[test]
    fn trailing_dot_hosts_are_normalised() {
        for url in [
            "http://metadata.google.internal./",
            "http://metadata.google.com./",
        ] {
            let error = validate_url_with(url, &NoDns)
                .unwrap_err()
                .to_string()
                .to_lowercase();
            assert!(
                error.contains("blocked") || error.contains("metadata"),
                "{error}"
            );
        }
        let dns = RecordingDns(Default::default());
        assert_eq!(
            validate_url_with("http://example.com./path", &dns).unwrap(),
            "http://example.com./path"
        );
        assert_eq!(*dns.0.borrow(), vec!["example.com".to_string()]);
    }
    /// Graphify 0.9.94-0.9.95 (#4643-#4645, #4708): credentials, bad ports
    /// and hostless URLs are refused before resolving, on the first fetch and
    /// on a redirect; multicast and unspecified addresses are blocked.
    #[test]
    fn malformed_and_credential_urls_and_multicast_hosts_are_refused() {
        let public = FixedDns(vec!["93.184.215.14:443".parse().unwrap()]);
        for (url, reason) in [
            ("http://", "without a hostname"),
            ("http:///etc/passwd", "without a hostname"),
            ("https:///example.com/path", "without a hostname"),
            ("http:example.com", "without a hostname"),
            ("http://example.com:abc/path", "with an invalid port"),
            ("https://example.com:65536/path", "with an invalid port"),
            ("http://example.com:0/path", "with port 0"),
            ("http://[::1]:0/", "with port 0"),
            (
                "https://user:secret@example.com/path",
                "containing embedded credentials",
            ),
            (
                "https://user@example.com/path",
                "containing embedded credentials",
            ),
        ] {
            let error = validate_url_with(url, &public).unwrap_err().to_string();
            assert!(
                error.contains(&format!("Blocked URL {reason}")),
                "{url}: {error}"
            );
        }
        for url in [
            "https://example.com:65535/a@b?c=@",
            "https://example.com/path@x",
            "http://example.com:0080/",
        ] {
            assert_eq!(validate_url_with(url, &public).unwrap(), url);
        }
        let mut redirect = Canned {
            status: 302,
            location: Some("https://user:pw@example.com/".into()),
            content: vec![],
            calls: 0,
        };
        let error = safe_fetch_with(
            "https://example.com/",
            100,
            Duration::from_secs(1),
            &public,
            &mut redirect,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("embedded credentials"), "{error}");
        // The Location is checked as written, as upstream's redirect handler
        // checks urllib's joined URL: an empty username is refused, not
        // normalised away, also scheme-relative; a relative path is followed.
        for location in [
            "https://@example.com/",
            "HTTPS://:@example.com/next",
            "//@example.com/next",
            " \thttps://@example.com/",
        ] {
            let mut redirect = Canned {
                status: 302,
                location: Some(location.into()),
                content: vec![],
                calls: 0,
            };
            let error = safe_fetch_with(
                "https://example.com/",
                100,
                Duration::from_secs(1),
                &public,
                &mut redirect,
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("embedded credentials"),
                "{location}: {error}"
            );
            assert_eq!(redirect.calls, 1, "{location}");
        }
        let mut relative = Canned {
            status: 302,
            location: Some("/next".into()),
            content: vec![],
            calls: 0,
        };
        let error = safe_fetch_with(
            "https://example.com/",
            100,
            Duration::from_secs(1),
            &public,
            &mut relative,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("redirect loop"), "{error}");
        assert!(relative.calls > 1);
        for ip in ["224.0.0.1", "239.1.1.1", "ff02::1", "0.0.0.0", "::"] {
            assert!(ip_is_blocked(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(!ip_is_blocked(ip.parse().unwrap()), "{ip}");
        }
    }
}
