// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/pg_introspect.py
//! PostgreSQL catalog → DDL → native SQL extraction. The optional `postgres`
//! feature uses libpq directly, preserving its DSN, environment and TLS support.
use crate::{Result, extractors::sql, path_syntax};
use serde_json::{Map, Value, json};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::Path;

#[cfg(feature = "postgres")]
const MAX_PG_ROWS: i32 = 50_000;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
const MAX_CONNECT_TIMEOUT_SECS: u64 = 30;
const ALLOWED_PG_PARAMS: &[&str] = &[
    "host",
    "hostaddr",
    "port",
    "dbname",
    "user",
    "password",
    "sslmode",
    "sslrootcert",
    "connect_timeout",
    "application_name",
    "target_session_attrs",
    "channel_binding",
];
const BLOCKED_PG_PARAMS: &[&str] = &[
    "passfile",
    "pgpassfile",
    "service",
    "servicefile",
    "sslkey",
    "sslcert",
    "sslpassword",
    "krbsrvname",
    "gsslib",
    "requirepeer",
    "options",
];

fn pg_ip_blocked(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    };
    match ip {
        IpAddr::V4(v4) => {
            v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.octets() == [100, 100, 100, 200]
        }
        IpAddr::V6(v6) => {
            v6.is_unspecified()
                || v6.is_multicast()
                || ((v6.segments()[0] & 0xffc0) == 0xfe80)
                || v6.segments() == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254]
        }
    }
}

fn pg_ip_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.is_loopback(),
            None => v6.is_loopback(),
        },
        IpAddr::V4(v4) => v4.is_loopback(),
    }
}

fn check_pg_host_token(host: &str, is_hostaddr: bool) -> Result<bool> {
    let h = host.trim();
    if h.is_empty() {
        return Err("Refusing empty PostgreSQL host".into());
    }
    if h.starts_with('/') {
        if is_hostaddr || h.contains("..") {
            return Err("Refusing invalid PostgreSQL socket path".into());
        }
        return Ok(true);
    }
    let clean = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(h)
        .trim_end_matches('.');
    if clean.is_empty() || clean.contains('\\') || clean.contains('/') {
        return Err("Refusing malformed PostgreSQL host".into());
    }
    if crate::llm_config::metadata_host(clean) {
        return Err(format!("Refusing blocked PostgreSQL host: {clean}").into());
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        if pg_ip_blocked(ip) {
            return Err(format!("Refusing blocked PostgreSQL IP: {clean}").into());
        }
        return Ok(pg_ip_loopback(ip));
    }
    if is_hostaddr {
        return Err(format!("Refusing non-IP hostaddr: {clean}").into());
    }
    if clean.eq_ignore_ascii_case("localhost") {
        return Ok(true);
    }
    if let Ok(addrs) = (clean, 5432).to_socket_addrs() {
        let mut saw_any = false;
        let mut all_loopback = true;
        for addr in addrs {
            saw_any = true;
            if pg_ip_blocked(addr.ip()) {
                return Err(
                    format!("Refusing PostgreSQL host {clean}: resolves to blocked IP").into(),
                );
            }
            if !pg_ip_loopback(addr.ip()) {
                all_loopback = false;
            }
        }
        if saw_any {
            return Ok(all_loopback);
        }
    }
    Ok(false)
}

fn check_pg_param(key: &str, value: &str) -> Result<()> {
    if key.chars().any(|c| c.is_control()) || value.chars().any(|c| c.is_control()) {
        return Err("Refusing control character in PostgreSQL DSN".into());
    }
    if BLOCKED_PG_PARAMS.contains(&key) || !ALLOWED_PG_PARAMS.contains(&key) {
        return Err(format!("Refusing disallowed PostgreSQL DSN parameter: {key}").into());
    }
    if key == "sslrootcert" && (value.contains("..") || value.starts_with("\\\\")) {
        return Err("Refusing unsafe PostgreSQL sslrootcert path".into());
    }
    if key == "port"
        && !value
            .split(',')
            .all(|p| p.trim().parse::<u16>().is_ok_and(|port| port > 0))
    {
        return Err("Invalid PostgreSQL port".into());
    }
    Ok(())
}

fn parse_conninfo_kv(dsn: &str) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let bytes = dsn.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let kstart = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = dsn[kstart..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err("Invalid PostgreSQL key=value DSN syntax".into());
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'\'' {
            i += 1;
            let mut val = String::new();
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i >= bytes.len() {
                        return Err("Trailing escape in PostgreSQL DSN".into());
                    }
                    let ch = dsn[i..].chars().next().ok_or("Invalid UTF-8 in DSN")?;
                    val.push(ch);
                    i += ch.len_utf8();
                } else if bytes[i] == b'\'' {
                    closed = true;
                    i += 1;
                    break;
                } else {
                    let ch = dsn[i..].chars().next().ok_or("Invalid UTF-8 in DSN")?;
                    val.push(ch);
                    i += ch.len_utf8();
                }
            }
            if !closed {
                return Err("Unclosed quoted value in PostgreSQL DSN".into());
            }
            val
        } else {
            let mut val = String::new();
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i >= bytes.len() {
                        return Err("Trailing escape in PostgreSQL DSN".into());
                    }
                }
                let ch = dsn[i..].chars().next().ok_or("Invalid UTF-8 in DSN")?;
                val.push(ch);
                i += ch.len_utf8();
            }
            val
        };
        if key.is_empty() {
            return Err("Empty parameter key in PostgreSQL DSN".into());
        }
        pairs.push((key, value));
    }
    Ok(pairs)
}

fn quote_conninfo_val(val: &str) -> String {
    let needs_quote = val.is_empty()
        || val
            .chars()
            .any(|c| c.is_whitespace() || c == '\'' || c == '\\');
    if !needs_quote {
        return val.to_string();
    }
    let escaped = val.replace('\\', "\\\\").replace('\'', "\\'");
    format!("'{escaped}'")
}

/// Validates a PostgreSQL DSN (URI or `key=value`) against unsafe libpq
/// parameters (`passfile`, `sslkey`, `service`, `options`, etc.), SSRF
/// metadata/link-local targets, TLS requirements for non-loopback hosts, and
/// `connect_timeout` bounds (`1..=30` seconds). With
/// `GRAPHICLE_DATABASE_ALLOW_PLAINTEXT=1` it asks for no TLS.
pub fn validate_pg_dsn(dsn: &str) -> Result<String> {
    let plaintext = std::env::var(PLAINTEXT_ENV).is_ok_and(|v| v.trim() == "1");
    validate_pg_dsn_with(dsn, plaintext)
}

/// The user's leave to read a server on another machine without TLS; the
/// store's own connection reads the same variable.
const PLAINTEXT_ENV: &str = "GRAPHICLE_DATABASE_ALLOW_PLAINTEXT";
const TLS_REQUIRED: &str = "Non-loopback PostgreSQL DSN requires sslmode=require, verify-ca, or verify-full; on a network you trust, set GRAPHICLE_DATABASE_ALLOW_PLAINTEXT=1 to connect without TLS";

/// [`validate_pg_dsn`], with the leave to connect without TLS given.
pub fn validate_pg_dsn_with(dsn: &str, plaintext: bool) -> Result<String> {
    if dsn.chars().any(|c| c.is_control()) {
        return Err("Refusing control character in PostgreSQL DSN".into());
    }
    let trimmed = dsn.trim();
    if trimmed.is_empty() {
        return Ok(format!("connect_timeout={DEFAULT_CONNECT_TIMEOUT_SECS}"));
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut all_loopback = true;
    let mut saw_host = false;
    let mut sslmode: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;

    if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
        let mut parsed =
            reqwest::Url::parse(trimmed).map_err(|_| "Invalid PostgreSQL connection URI")?;
        if !parsed.fragment().unwrap_or("").is_empty() {
            return Err("Refusing URI fragment in PostgreSQL DSN".into());
        }
        if let Some(host) = parsed.host_str() {
            saw_host = true;
            if !check_pg_host_token(host, false)? {
                all_loopback = false;
            }
        } else {
            return Err("PostgreSQL URI must specify a host".into());
        }
        // libpq reads `%20` as a space and `+` as itself.
        if let Some(query) = parsed.query() {
            let query = query.replace('+', "%2B");
            parsed.set_query(Some(&query));
        }
        let mut pairs = Vec::new();
        for (k, v) in parsed.query_pairs() {
            let key = k.to_ascii_lowercase();
            let val = v.into_owned();
            check_pg_param(&key, &val)?;
            match key.as_str() {
                "host" => {
                    saw_host = true;
                    for h in val.split(',') {
                        if !check_pg_host_token(h, false)? {
                            all_loopback = false;
                        }
                    }
                }
                "hostaddr" => {
                    saw_host = true;
                    for h in val.split(',') {
                        if !check_pg_host_token(h, true)? {
                            all_loopback = false;
                        }
                    }
                }
                "sslmode" => sslmode = Some(val.to_ascii_lowercase()),
                "connect_timeout" => {
                    let t = val
                        .parse::<u64>()
                        .ok()
                        .filter(|&n| n >= 1)
                        .ok_or("PostgreSQL connect_timeout must be >= 1")?;
                    timeout_secs = Some(t.min(MAX_CONNECT_TIMEOUT_SECS));
                }
                _ => {}
            }
            if key != "connect_timeout" {
                pairs.push((key, val));
            }
        }
        if !plaintext && (!all_loopback || !saw_host) {
            match sslmode.as_deref() {
                Some("require" | "verify-ca" | "verify-full") => {}
                _ => return Err(TLS_REQUIRED.into()),
            }
        }
        let bounded_timeout = timeout_secs.unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS);
        pairs.push(("connect_timeout".into(), bounded_timeout.to_string()));
        parsed.set_query(None);
        {
            let mut qp = parsed.query_pairs_mut();
            for (k, v) in &pairs {
                qp.append_pair(k, v);
            }
        }
        let query = parsed.query().unwrap_or("").replace('+', "%20");
        parsed.set_query(Some(&query));
        return Ok(parsed.to_string());
    }

    let pairs = parse_conninfo_kv(trimmed)?;
    let mut out_pairs = Vec::new();
    for (key, val) in pairs {
        check_pg_param(&key, &val)?;
        match key.as_str() {
            "host" => {
                saw_host = true;
                for h in val.split(',') {
                    if !check_pg_host_token(h, false)? {
                        all_loopback = false;
                    }
                }
            }
            "hostaddr" => {
                saw_host = true;
                for h in val.split(',') {
                    if !check_pg_host_token(h, true)? {
                        all_loopback = false;
                    }
                }
            }
            "sslmode" => sslmode = Some(val.to_ascii_lowercase()),
            "connect_timeout" => {
                let t = val
                    .parse::<u64>()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or("PostgreSQL connect_timeout must be >= 1")?;
                timeout_secs = Some(t.min(MAX_CONNECT_TIMEOUT_SECS));
                continue;
            }
            _ => {}
        }
        out_pairs.push((key, val));
    }
    if !saw_host {
        // Empty host defaults to local Unix socket, which stays on-host.
        all_loopback = true;
    }
    if !plaintext && !all_loopback {
        match sslmode.as_deref() {
            Some("require" | "verify-ca" | "verify-full") => {}
            _ => return Err(TLS_REQUIRED.into()),
        }
    }
    let bounded_timeout = timeout_secs.unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS);
    out_pairs.push(("connect_timeout".into(), bounded_timeout.to_string()));
    Ok(out_pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={}", quote_conninfo_val(&v)))
        .collect::<Vec<_>>()
        .join(" "))
}
pub const TRANSACTION: &str = include_str!("assets/postgres/transaction.sql");
pub const QUERIES: [&str; 4] = [
    include_str!("assets/postgres/tables.sql"),
    include_str!("assets/postgres/views.sql"),
    include_str!("assets/postgres/routines.sql"),
    include_str!("assets/postgres/foreign_keys.sql"),
];
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
pub fn connection_error(message: &str) -> String {
    format!(
        "could not connect to PostgreSQL: {}",
        crate::security::redact_secrets(message.split('\n').next().unwrap_or(""))
    )
}
pub trait CatalogConnection {
    fn begin_readonly(&mut self) -> Result<()>;
    fn query(&mut self, sql: &str) -> Result<Vec<Vec<Value>>>;
}
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Catalog {
    pub tables: Vec<Vec<Value>>,
    pub views: Vec<Vec<Value>>,
    pub routines: Vec<Vec<Value>>,
    pub fks: Vec<Vec<Value>>,
}
pub fn read_catalog(connection: &mut impl CatalogConnection) -> Result<Catalog> {
    connection.begin_readonly()?;
    Ok(Catalog {
        tables: connection.query(QUERIES[0])?,
        views: connection.query(QUERIES[1])?,
        routines: connection.query(QUERIES[2])?,
        fks: connection.query(QUERIES[3])?,
    })
}
fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .ok_or_else(|| "TypeError: expected catalog text".into())
}
fn row(row: &[Value], length: usize) -> Result<&[Value]> {
    if row.len() != length {
        Err(format!(
            "ValueError: expected {length} catalog columns, got {}",
            row.len()
        )
        .into())
    } else {
        Ok(row)
    }
}
fn nonempty(v: &Value) -> bool {
    !v.is_null() && v != &json!("")
}
pub fn reconstruct_ddl(c: &Catalog) -> Result<String> {
    let mut ddl = Vec::new();
    for r in &c.tables {
        let r = row(r, 3)?;
        if r[2] == "BASE TABLE" {
            ddl.push(format!(
                "CREATE TABLE {}.{} (id INT);",
                quote_ident(text(&r[0])?),
                quote_ident(text(&r[1])?)
            ));
        }
    }
    // Foreign keys right after the tables, before any view or routine body:
    // a body the grammar cannot parse sends error recovery through every
    // later statement (#1854; views too since Graphify 0.9.130, #6040).
    for r in &c.fks {
        let r = row(r, 7)?;
        let cols = |v: &Value| -> Result<String> {
            v.as_array()
                .ok_or("TypeError: expected foreign key columns")?
                .iter()
                .map(|v| Ok(quote_ident(text(v)?)))
                .collect::<Result<Vec<_>>>()
                .map(|v| v.join(", "))
        };
        ddl.push(format!(
            "ALTER TABLE {}.{} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{}({});",
            quote_ident(text(&r[1])?),
            quote_ident(text(&r[2])?),
            quote_ident(text(&r[0])?),
            cols(&r[3])?,
            quote_ident(text(&r[4])?),
            quote_ident(text(&r[5])?),
            cols(&r[6])?
        ));
    }
    for r in &c.views {
        let r = row(r, 3)?;
        let body = if nonempty(&r[2]) {
            text(&r[2])?
        } else {
            "SELECT 1"
        };
        ddl.push(format!(
            "CREATE VIEW {}.{} AS {body};",
            quote_ident(text(&r[0])?),
            quote_ident(text(&r[1])?)
        ));
    }
    for r in &c.routines {
        let r = row(r, 5)?;
        let language = if nonempty(&r[4]) {
            text(&r[4])?
        } else {
            "plpgsql"
        }
        .to_lowercase();
        if r[2] == "FUNCTION" || r[2] == "PROCEDURE" {
            let body = if nonempty(&r[3]) {
                text(&r[3])?
            } else {
                "BEGIN SELECT 1; END;"
            };
            ddl.push(format!(
                "CREATE FUNCTION {}.{}() RETURNS void AS $gfx$ {body} $gfx$ LANGUAGE {language};",
                quote_ident(text(&r[0])?),
                quote_ident(text(&r[1])?)
            ));
        }
    }
    Ok(ddl.join("\n"))
}
pub fn extract_catalog(c: &Catalog, info: &Map<String, Value>) -> Result<Value> {
    let host = info
        .get("host")
        .map(text)
        .transpose()?
        .unwrap_or("localhost");
    let db = info.get("dbname").map(text).transpose()?.unwrap_or("db");
    let virtual_path = path_syntax::posix_join(&path_syntax::posix_parts(&format!(
        "postgresql://{host}/{db}"
    )));
    let ddl = reconstruct_ddl(c)?;
    let result = sql::extract_sql(Path::new(&virtual_path), Some(ddl.as_bytes()))?;
    if let Some(error) = result.get("error").filter(|v| nonempty(v)) {
        return Err(format!(
            "{} (required by PostgreSQL introspection)",
            crate::python_compat::string(error)
        )
        .into());
    }
    Ok(result)
}

#[cfg(feature = "postgres")]
mod driver {
    use super::*;
    use pq_sys as pq;
    use std::{
        ffi::{CStr, CString},
        ptr::NonNull,
    };
    fn cstring(s: &str) -> Result<CString> {
        CString::new(s).map_err(|_| "embedded null byte".into())
    }
    unsafe fn message(p: *const std::ffi::c_char) -> String {
        if p.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }
    struct PgResult(NonNull<pq::PGresult>);
    impl Drop for PgResult {
        fn drop(&mut self) {
            unsafe { pq::PQclear(self.0.as_ptr()) }
        }
    }
    pub struct Connection(NonNull<pq::PGconn>);
    impl Drop for Connection {
        fn drop(&mut self) {
            unsafe { pq::PQfinish(self.0.as_ptr()) }
        }
    }
    impl Connection {
        pub fn connect(dsn: &str) -> Result<Self> {
            let safe_dsn = validate_pg_dsn(dsn)?;
            let dsn = cstring(&safe_dsn)?;
            let pointer = NonNull::new(unsafe { pq::PQconnectdb(dsn.as_ptr()) })
                .ok_or("PostgreSQL connection allocation failed")?;
            let c = Self(pointer);
            if unsafe { pq::PQstatus(c.0.as_ptr()) } != pq::ConnStatusType::CONNECTION_OK {
                return Err((connection_error(&unsafe {
                    message(pq::PQerrorMessage(c.0.as_ptr()))
                }))
                .into());
            }
            let encoding = cstring("UTF8")?;
            if unsafe { pq::PQsetClientEncoding(c.0.as_ptr(), encoding.as_ptr()) } != 0 {
                return Err("PostgreSQL client could not select UTF-8".into());
            }
            Ok(c)
        }
        fn execute(&mut self, query: &str) -> Result<Vec<Vec<Value>>> {
            let query = cstring(query)?;
            let pointer = NonNull::new(unsafe { pq::PQexec(self.0.as_ptr(), query.as_ptr()) })
                .ok_or("PostgreSQL result allocation failed")?;
            let result = PgResult(pointer);
            let p = result.0.as_ptr();
            let status = unsafe { pq::PQresultStatus(p) };
            if status != pq::ExecStatusType::PGRES_TUPLES_OK
                && status != pq::ExecStatusType::PGRES_COMMAND_OK
            {
                return Err(unsafe { (message(pq::PQresultErrorMessage(p))).into() });
            }
            let ntuples = unsafe { pq::PQntuples(p) };
            if ntuples > MAX_PG_ROWS {
                return Err(format!(
                    "PostgreSQL query returned {ntuples} rows (cap {MAX_PG_ROWS})"
                )
                .into());
            }
            let mut rows = Vec::with_capacity(ntuples.max(0) as usize);
            for i in 0..ntuples {
                let mut row = Vec::new();
                for j in 0..unsafe { pq::PQnfields(p) } {
                    if unsafe { pq::PQgetisnull(p, i, j) } != 0 {
                        row.push(Value::Null);
                    } else {
                        let value = unsafe { message(pq::PQgetvalue(p, i, j)) };
                        let kind = unsafe { pq::PQftype(p, j) };
                        row.push(if kind == 1003 || kind == 1009 {
                            json!(parse_text_array(&value)?)
                        } else {
                            json!(value)
                        });
                    }
                }
                rows.push(row);
            }
            Ok(rows)
        }
    }
    impl CatalogConnection for Connection {
        fn begin_readonly(&mut self) -> Result<()> {
            self.execute("BEGIN")?;
            self.execute(TRANSACTION)?;
            self.execute("SET LOCAL statement_timeout = '30s'")?;
            self.execute("SET LOCAL lock_timeout = '5s'")?;
            Ok(())
        }
        fn query(&mut self, q: &str) -> Result<Vec<Vec<Value>>> {
            self.execute(q)
        }
    }
    pub fn conninfo(dsn: &str) -> Result<Map<String, Value>> {
        let safe_dsn = validate_pg_dsn(dsn)?;
        let dsn = cstring(&safe_dsn)?;
        let mut error = std::ptr::null_mut();
        let options = unsafe { pq::PQconninfoParse(dsn.as_ptr(), &mut error) };
        if options.is_null() {
            let msg = unsafe { message(error) };
            if !error.is_null() {
                unsafe { pq::PQfreemem(error.cast()) };
            }
            return Err((msg).into());
        }
        let mut map = Map::new();
        let mut index = 0;
        loop {
            let option = unsafe { &*options.add(index) };
            if option.keyword.is_null() {
                break;
            }
            if !option.val.is_null() {
                let key = unsafe { message(option.keyword) };
                let val = unsafe { message(option.val) };
                if matches!(key.as_str(), "password" | "sslpassword") {
                    if !val.is_empty() {
                        map.insert(key, json!("[redacted]"));
                    }
                } else {
                    map.insert(key, json!(val));
                }
            }
            index += 1;
        }
        unsafe { pq::PQconninfoFree(options) };
        Ok(map)
    }
}
pub fn parse_text_array(raw: &str) -> Result<Vec<Option<String>>> {
    let raw = if raw.starts_with('[') {
        raw.split_once('=')
            .map(|(_, s)| s)
            .ok_or("Invalid PostgreSQL array bounds")?
    } else {
        raw
    };
    let inner = raw
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or("Invalid PostgreSQL text array")?;
    if inner.is_empty() {
        return Ok(vec![]);
    }
    let mut chars = inner.chars().peekable();
    let mut out = Vec::new();
    loop {
        let mut value = String::new();
        let quoted = chars.peek() == Some(&'"');
        if quoted {
            chars.next();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '"' {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    value.push(chars.next().ok_or("Invalid array escape")?);
                } else {
                    value.push(c);
                }
            }
            if !closed {
                return Err("Unclosed array quote".into());
            }
        } else {
            while chars.peek().is_some_and(|c| *c != ',') {
                let c = chars.next().unwrap();
                if c == '\\' {
                    value.push(chars.next().ok_or("Invalid array escape")?);
                } else if c == '{' || c == '}' {
                    return Err("Expected one-dimensional catalog array".into());
                } else {
                    value.push(c);
                }
            }
        }
        out.push(if !quoted && value == "NULL" {
            None
        } else {
            Some(value)
        });
        match chars.next() {
            Some(',') => {}
            None => break,
            _ => return Err("Invalid array separator".into()),
        }
    }
    Ok(out)
}
pub fn introspect_postgres(dsn: Option<&str>) -> Result<Value> {
    #[cfg(feature = "postgres")]
    {
        let dsn = dsn.unwrap_or("");
        let mut conn = driver::Connection::connect(dsn)?;
        let catalog = read_catalog(&mut conn)?;
        drop(conn);
        extract_catalog(&catalog, &driver::conninfo(dsn)?)
    }
    #[cfg(not(feature = "postgres"))]
    {
        let _ = dsn;
        Err("PostgreSQL support requires the native `postgres` Cargo feature (libpq).".into())
    }
}
pub fn dispatch(r: &Value) -> Result<Value> {
    match r["operation"].as_str().unwrap_or("") {
        "postgres.quote" => Ok(json!(quote_ident(text(&r["name"])?))),
        "postgres.connection_error" => Ok(json!(connection_error(text(&r["message"])?))),
        "postgres.array" => Ok(json!(parse_text_array(text(&r["text"])?)?)),
        "postgres.catalog" | "postgres.ddl" => {
            let catalog: serde_json::Value = r.get("catalog").cloned().unwrap_or_else(|| r.clone());
            let c: Catalog = serde_json::from_value(catalog).map_err(crate::Error::from)?;
            if r["operation"] == "postgres.ddl" {
                Ok(json!(reconstruct_ddl(&c)?))
            } else {
                extract_catalog(&c, r["info"].as_object().ok_or("Expected connection info")?)
            }
        }
        "postgres.queries" => Ok(json!({"transaction":TRANSACTION,"queries":QUERIES})),
        "postgres.introspect" => introspect_postgres(r["dsn"].as_str()),
        #[cfg(feature = "postgres")]
        "postgres.conninfo" => Ok(json!(driver::conninfo(r["dsn"].as_str().unwrap_or(""))?)),
        _ => Err("Unknown PostgreSQL operation".into()),
    }
}
