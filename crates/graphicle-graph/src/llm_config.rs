// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/llm.py
//! Backend configuration and environment precedence from graphify/llm.py.
use crate::{Result, build::Diagnostics, dedup_strings::whitespace, python_compat::repr_string};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    net::{IpAddr, ToSocketAddrs},
    path::{Path, PathBuf},
};
pub type Environment = BTreeMap<String, String>;
/// Values of `GRAPHICLE_BACKEND` that turn every LLM backend off (#4361).
pub const DISABLE_SENTINELS: [&str; 4] = ["none", "off", "disable", "disabled"];
pub fn get<'a>(env: &'a Environment, key: &str) -> &'a str {
    env.get(key).map(String::as_str).unwrap_or("")
}
pub fn trim(s: &str) -> &str {
    s.trim_matches(whitespace)
}
pub fn yes(env: &Environment, key: &str) -> bool {
    matches!(
        trim(get(env, key)).to_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}
pub fn parse_integer(s: &str) -> Option<i64> {
    let s = trim(s);
    let mut normalized = String::new();
    let mut digit = false;
    let mut underscore = false;
    for (i, c) in s.chars().enumerate() {
        if i == 0 && matches!(c, '+' | '-') {
            normalized.push(c);
            continue;
        }
        if c == '_' {
            if !digit || underscore {
                return None;
            }
            underscore = true;
            continue;
        }
        let d = crate::decimal_data::DECIMAL
            .iter()
            .find(|(a, b)| (*a..=*b).contains(&(c as u32)))
            .map(|(a, _)| (c as u32 - a) % 10)?;
        normalized.push(char::from_digit(d, 10)?);
        digit = true;
        underscore = false;
    }
    if !digit || underscore {
        None
    } else {
        normalized.parse().ok()
    }
}
/// The opt-in seed for built-in Ollama requests, `GRAPHICLE_OLLAMA_SEED`
/// (Graphify 0.9.86, #4168): `None` when unset or blank, an error unless it
/// is an ASCII integer in `0..=i64::MAX` (leading zeros allowed).
pub fn resolve_ollama_seed(env: &Environment) -> std::result::Result<Option<i64>, String> {
    const MAX: &str = "9223372036854775807";
    let value = trim(get(env, "GRAPHICLE_OLLAMA_SEED"));
    if value.is_empty() {
        return Ok(None);
    }
    let digits = value.trim_start_matches('0');
    let normalized = if digits.is_empty() { "0" } else { digits };
    if !value.bytes().all(|b| b.is_ascii_digit())
        || normalized.len() > MAX.len()
        || (normalized.len() == MAX.len() && normalized > MAX)
    {
        return Err(format!(
            "GRAPHICLE_OLLAMA_SEED must be an ASCII integer in the range 0..{MAX}."
        ));
    }
    normalized
        .parse::<i64>()
        .map(Some)
        .map_err(|e| e.to_string())
}
pub fn resolve_nonnegative(env: &Environment, key: &str, default: i64, positive: bool) -> i64 {
    parse_integer(get(env, key))
        .filter(|v| if positive { *v > 0 } else { *v >= 0 })
        .unwrap_or(default)
}
pub fn max_tokens(env: &Environment, default: i64) -> i64 {
    resolve_nonnegative(env, "GRAPHICLE_MAX_OUTPUT_TOKENS", default, true)
}
pub fn max_retries(env: &Environment, default: i64) -> i64 {
    resolve_nonnegative(env, "GRAPHICLE_MAX_RETRIES", default, false)
}
pub fn max_retry_depth(env: &Environment, default: i64) -> i64 {
    resolve_nonnegative(env, "GRAPHICLE_MAX_RETRY_DEPTH", default, false).min(8)
}
pub fn timeout(env: &Environment, default: f64) -> f64 {
    parse_float(get(env, "GRAPHICLE_API_TIMEOUT"))
        .filter(|v| *v > 0.0 && v.is_finite())
        .unwrap_or(default)
}
fn parse_float(s: &str) -> Option<f64> {
    let normalized: String = trim(s)
        .chars()
        .map(|c| {
            crate::decimal_data::DECIMAL
                .iter()
                .find(|(a, b)| (*a..=*b).contains(&(c as u32)))
                .and_then(|(a, _)| char::from_digit((c as u32 - a) % 10, 10))
                .unwrap_or(c)
        })
        .collect();
    let chars: Vec<_> = normalized.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c == '_'
            && (i == 0
                || i + 1 == chars.len()
                || !chars[i - 1].is_ascii_digit()
                || !chars[i + 1].is_ascii_digit())
        {
            return None;
        }
    }
    normalized
        .replace('_', "")
        .to_ascii_lowercase()
        .parse()
        .ok()
}
pub fn requires_default_temperature(model: &str) -> bool {
    let low = model.to_lowercase();
    let base = low.rsplit('/').next().unwrap_or("");
    base.starts_with("gpt-5")
        || base.starts_with("gpt-6")
        || ["o1", "o3", "o4"]
            .iter()
            .any(|s| base == *s || base.starts_with(&format!("{s}-")))
}
/// `gpt-6-luna`, bare, dated or behind a gateway prefix.
pub(crate) fn is_luna(model: &str) -> bool {
    let low = model.to_lowercase();
    let base = low.rsplit('/').next().unwrap_or("");
    base == "gpt-6-luna" || base.starts_with("gpt-6-luna-")
}
/// Whether a request turns Luna's reasoning off. It is on by default and
/// counts against the output limit, so the small label and triage budgets
/// could come back empty. Only OpenAI itself and gateways that route to it
/// (which name models `openai/gpt-6-luna`) get the setting: a local server or
/// another provider behind a gateway (`my-org/gpt-6-luna-q4`,
/// `azure/gpt-6-luna`, a weights folder such as `/models/openai/gpt-6-luna`)
/// may reject it.
pub(crate) fn luna_reasoning_off(base_url: &str, model: &str) -> bool {
    let host = url_parts(base_url).map(|(_, h)| h).unwrap_or_default();
    let host = host.trim_end_matches('.');
    let low = model.to_lowercase();
    let via_openai = low.rsplit_once('/').is_some_and(|(prefix, _)| {
        !prefix.starts_with(['/', '.']) && prefix.rsplit('/').next() == Some("openai")
    });
    is_luna(model) && (host == "api.openai.com" || host.ends_with(".api.openai.com") || via_openai)
}
pub fn temperature(
    env: &Environment,
    default: Option<f64>,
    model: &str,
    d: &mut Diagnostics,
) -> Option<f64> {
    let raw = trim(get(env, "GRAPHICLE_LLM_TEMPERATURE"));
    if !raw.is_empty() {
        if ["none", "omit", "default"].contains(&raw.to_lowercase().as_str()) {
            return None;
        }
        if let Some(v) = parse_float(raw) {
            return Some(v);
        }
        d.stderr.push(format!("[graphicle] GRAPHICLE_LLM_TEMPERATURE={} is not a number or 'none'; falling back to the backend default.",repr_string(raw)));
    }
    if requires_default_temperature(model) {
        None
    } else {
        default
    }
}
pub fn bedrock_inference(
    env: &Environment,
    max_tokens: i64,
    model: &str,
    d: &mut Diagnostics,
) -> Value {
    let mut v = json!({"maxTokens":max_tokens});
    if let Some(t) = temperature(env, Some(0.0), model, d) {
        v["temperature"] = json!(t)
    }
    v
}
pub fn resolve_ollama_base_url(env: &Environment, default: &str) -> String {
    if let Some(v) = env.get("OLLAMA_BASE_URL") {
        return v.clone();
    }
    let Some(raw) = env.get("OLLAMA_HOST") else {
        return default.into();
    };
    let raw = trim(raw);
    if raw.is_empty() {
        return default.into();
    }
    static DIGITS: std::sync::LazyLock<Vec<(u32, u32)>> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("assets/export/digit_ranges.json")).unwrap()
    });
    let digit = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| DIGITS.iter().any(|(a, b)| (*a..=*b).contains(&(c as u32))))
    };
    let mut host = if digit(raw) {
        format!("localhost:{raw}")
    } else if raw.starts_with(':') && digit(&raw[1..]) {
        format!("localhost{raw}")
    } else {
        raw.into()
    };
    if !host.starts_with("http://") && !host.starts_with("https://") {
        host = format!("http://{host}")
    }
    // Keep explicit ports (including :80/:443) and URL spelling; URL serializers
    // would erase default ports that the upstream urllib parser retains.
    if let Some((scheme, rest)) = host.split_once("://") {
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let after_user = authority.rsplit('@').next().unwrap_or("");
        let parsed = if after_user.starts_with('[') {
            after_user.find(']').map(|i| {
                (
                    &after_user[..=i],
                    after_user[i + 1..].strip_prefix(':').unwrap_or(""),
                )
            })
        } else if let Some((name, port)) = after_user.rsplit_once(':') {
            (!name.contains(':')).then_some((name, port))
        } else {
            Some((after_user, ""))
        };
        if let Some((name, port)) = parsed.filter(|(name, _)| !name.is_empty())
            && port.is_empty()
        {
            let userinfo = authority
                .rsplit_once('@')
                .map(|(user, _)| format!("{user}@"))
                .unwrap_or_default();
            host = format!(
                "{scheme}://{userinfo}{}:11434{}",
                name.to_lowercase(),
                &rest[end..]
            );
        }
    }
    host = host.trim_end_matches('/').to_owned();
    if !host.ends_with("/v1") {
        host.push_str("/v1")
    }
    host
}
fn url_parts(url: &str) -> Result<(String, String)> {
    let trimmed = trim(url);
    let scheme = trimmed
        .split_once(':')
        .map(|(s, _)| s.to_lowercase())
        .unwrap_or_default();
    if !["http", "https"].contains(&scheme.as_str()) {
        return Ok((scheme, String::new()));
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "unparseable URL")?;
    let host = parsed
        .host_str()
        .unwrap_or("")
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_lowercase();
    if host.is_empty() {
        return Err("URL missing host".into());
    }
    Ok((scheme, host))
}
fn loopback(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).trim_end_matches('.');
    ["localhost", "127.0.0.1", "::1"].contains(&h) || h.starts_with("127.")
}
pub fn provider_base_url_ok(url: &str, name: &str, warn: bool, d: &mut Diagnostics) -> bool {
    let Ok((scheme, host)) = url_parts(url) else {
        if warn {
            d.stderr.push(format!(
                "[graphicle] WARNING: provider {} has an unparseable base_url; ignoring.",
                repr_string(name)
            ))
        }
        return false;
    };
    if !["http", "https"].contains(&scheme.as_str()) {
        if warn {
            d.stderr.push(format!(
                "[graphicle] WARNING: provider {} base_url scheme {} is not http/https; ignoring.",
                repr_string(name),
                repr_string(&scheme)
            ))
        }
        return false;
    }
    if metadata_host(&host) {
        if warn {
            d.stderr.push(format!(
                "[graphicle] WARNING: provider {} base_url points to a blocked metadata/link-local address; ignoring.",
                repr_string(name)
            ))
        }
        return false;
    }
    if warn && scheme == "http" && !loopback(&host) {
        d.stderr.push(format!("[graphicle] WARNING: provider {} sends your corpus to {} over plaintext http. Use https unless this is a trusted local endpoint.",repr_string(name),repr_string(&host)))
    }
    true
}
fn ip_is_metadata_or_link_local(ip: IpAddr) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    };
    match ip {
        IpAddr::V4(a) => {
            a.is_link_local()
                || a.is_unspecified()
                || a == Ipv4Addr::new(100, 100, 100, 200)
                || a == Ipv4Addr::new(169, 254, 169, 254)
        }
        IpAddr::V6(a) => {
            a.is_unicast_link_local()
                || a.is_unspecified()
                || a == "fd00:ec2::254".parse::<Ipv6Addr>().unwrap()
        }
    }
}
pub fn metadata_host_with(host: &str, addresses: &[IpAddr]) -> bool {
    let norm = host
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if [
        "metadata.google.internal",
        "metadata.google.com",
        "metadata",
        "0.0.0.0",
        "::",
        "169.254.169.254",
        "100.100.100.200",
        "fd00:ec2::254",
    ]
    .contains(&norm.as_str())
        || norm.starts_with("169.254.")
    {
        return true;
    }
    if let Ok(ip) = norm.parse::<IpAddr>()
        && ip_is_metadata_or_link_local(ip)
    {
        return true;
    }
    addresses.iter().copied().any(ip_is_metadata_or_link_local)
}
pub fn metadata_host(host: &str) -> bool {
    if metadata_host_with(host, &[]) {
        return true;
    }
    let norm = host.trim().trim_matches(['[', ']']).trim_end_matches('.');
    let ips = (norm, 0)
        .to_socket_addrs()
        .map(|v| v.map(|a| a.ip()).collect::<Vec<_>>())
        .unwrap_or_default();
    metadata_host_with(norm, &ips)
}
pub fn validate_ollama_url_with(
    url: &str,
    warn: bool,
    blocked: impl FnOnce(&str) -> bool,
    d: &mut Diagnostics,
) -> Result<()> {
    let Ok((scheme, host)) = url_parts(url) else {
        return Err(format!(
            "OLLAMA_BASE_URL={} is not a parseable URL.",
            repr_string(url)
        )
        .into());
    };
    if !["http", "https"].contains(&scheme.as_str()) {
        return Err(format!(
            "OLLAMA_BASE_URL has unexpected scheme {}; expected http or https.",
            repr_string(&scheme)
        )
        .into());
    }
    if blocked(&host) {
        return Err(format!(
            "OLLAMA_BASE_URL points at a link-local/metadata address ({}); refusing to send the corpus there. Set it to a real Ollama host.",
            repr_string(&host)
        ).into());
    }
    if warn && !loopback(&host) {
        d.stderr.push(format!("[graphicle] WARNING: OLLAMA_BASE_URL points to non-loopback host {}{}. Your full corpus will be sent to that endpoint. Set OLLAMA_BASE_URL=http://localhost:11434/v1 to keep extraction local.",repr_string(&host),if scheme=="http"{" (UNENCRYPTED)"}else{""}))
    }
    Ok(())
}

#[derive(Clone)]
pub struct Configuration {
    pub backends: Map<String, Value>,
    pub env: Environment,
}
impl Configuration {
    pub fn builtins(env: Environment) -> Self {
        let mut backends = serde_json::from_str::<Value>(include_str!("assets/llm/backends.json"))
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        for (backend, key, env_key) in [
            ("claude", "base_url", "ANTHROPIC_BASE_URL"),
            ("claude", "default_model", "ANTHROPIC_MODEL"),
            ("kimi", "base_url", "KIMI_BASE_URL"),
            ("ollama", "default_model", "OLLAMA_MODEL"),
            ("gemini", "base_url", "GEMINI_BASE_URL"),
            ("openai", "base_url", "OPENAI_BASE_URL"),
            ("openai", "default_model", "OPENAI_MODEL"),
            ("deepseek", "base_url", "DEEPSEEK_BASE_URL"),
        ] {
            if let Some(v) = env.get(env_key) {
                backends[backend][key] = json!(v)
            }
        }
        backends["ollama"]["base_url"] =
            json!(resolve_ollama_base_url(&env, "http://localhost:11434/v1"));
        if let Some(v) = env
            .get("AZURE_OPENAI_DEPLOYMENT")
            .or_else(|| env.get("GRAPHICLE_AZURE_MODEL"))
        {
            backends["azure"]["default_model"] = json!(v)
        }
        Self { backends, env }
    }
    pub fn from_environment(d: &mut Diagnostics) -> Self {
        let mut cfg = Self::builtins(std::env::vars().collect());
        let global = std::env::home_dir()
            .unwrap_or_default()
            .join(".graphicle-graph/providers.json");
        cfg.load_custom(&global, Path::new(".graphicle-graph/providers.json"), d);
        cfg
    }
    pub fn load_custom(&mut self, global: &Path, local: &Path, d: &mut Diagnostics) {
        let allow = ["1", "true", "yes"].contains(
            &trim(get(&self.env, "GRAPHICLE_ALLOW_LOCAL_PROVIDERS"))
                .to_lowercase()
                .as_str(),
        );
        // It comes with the project, so a link there to another machine is not
        // followed (GHSA-g6c9-j4vm-mwq4).
        let local = Some(local)
            .filter(|local| !crate::fsutil::chosen_folder_leads_away(local) && local.is_file());
        if let Some(local) = local.filter(|_| !allow) {
            d.stderr.push(format!("[graphicle] WARNING: ignoring project-local {} (custom providers control where your corpus and API key are sent). Set GRAPHICLE_ALLOW_LOCAL_PROVIDERS=1 to load it.",local.display()))
        }
        for path in local.filter(|_| allow).into_iter().chain([global]) {
            let Ok(bytes) = crate::fsutil::read_local_bounded(path, 1_048_576) else {
                continue;
            };
            let Some(data) = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
            else {
                continue;
            };
            let Some(rows) = data.as_object() else {
                continue;
            };
            for (name, cfg) in rows {
                let Some(cfg) = cfg.as_object() else { continue };
                if self.backends.contains_key(name) {
                    continue;
                }
                let url = crate::python_compat::string(cfg.get("base_url").unwrap_or(&json!("")));
                if !provider_base_url_ok(&url, name, true, d) {
                    continue;
                }
                let mut cfg = cfg.clone();
                cfg.entry("pricing")
                    .or_insert(json!({"input":0.0,"output":0.0}));
                self.backends.insert(name.clone(), json!(cfg));
            }
        }
    }
    pub fn backend(&self, name: &str) -> Result<&Value> {
        Ok(self
            .backends
            .get(name)
            .ok_or_else(|| format!("Unknown backend {}", repr_string(name)))?)
    }
    pub fn env_keys(&self, backend: &str) -> Result<Vec<String>> {
        let cfg = self.backend(backend)?;
        if let Some(v) = cfg
            .get("env_keys")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            return v
                .iter()
                .map(|s| {
                    s.as_str()
                        .map(str::to_owned)
                        .ok_or("Expected API-key environment name".into())
                })
                .collect();
        }
        Ok(cfg["env_key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.into()])
            .unwrap_or_default())
    }
    pub fn api_key(&self, backend: &str) -> Result<String> {
        Ok(self
            .env_keys(backend)?
            .iter()
            .find_map(|k| self.env.get(k).filter(|v| !v.is_empty()).cloned())
            .unwrap_or_default())
    }
    pub fn format_env_keys(&self, backend: &str) -> Result<String> {
        let keys = self.env_keys(backend)?;
        Ok(if keys.is_empty() {
            "AWS_PROFILE or AWS_REGION".into()
        } else {
            keys.join(" or ")
        })
    }
    pub fn model(&self, backend: &str) -> Result<String> {
        let cfg = self.backend(backend)?;
        if let Some(key) = cfg["model_env_key"].as_str() {
            let v = get(&self.env, key);
            if !v.is_empty() {
                return Ok(v.into());
            }
        }
        cfg["default_model"]
            .as_str()
            .map(str::to_owned)
            .ok_or("Backend has no default model".into())
    }
    pub fn vision(&self, backend: &str) -> bool {
        if backend == "ollama" {
            trim(get(&self.env, "GRAPHICLE_OLLAMA_VISION")) == "1"
        } else {
            self.backends
                .get(backend)
                .is_some_and(|v| crate::exporters::common::truth(&v["vision"]))
        }
    }
    pub fn detection_env_vars(&self) -> Vec<String> {
        let mut out = vec![];
        for name in self.backends.keys() {
            for key in self.env_keys(name).unwrap_or_default() {
                if !out.contains(&key) {
                    out.push(key)
                }
            }
        }
        for key in [
            "AZURE_OPENAI_ENDPOINT",
            "AWS_PROFILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "OLLAMA_BASE_URL",
            "OLLAMA_HOST",
            // The explicit selector and disable switch (Graphify 0.9.92, #4361).
            "GRAPHICLE_BACKEND",
        ] {
            if !out.iter().any(|v| v == key) {
                out.push(key.into())
            }
        }
        out
    }
    /// `_graphify_backend_setting` (Graphify 0.9.92, #4361): the stripped
    /// `GRAPHICLE_BACKEND`, or `None` when it is unset or blank. Unlike the
    /// ambient API keys it is a deliberate choice, so it wins over detection.
    pub fn backend_setting(&self) -> Option<String> {
        let value = trim(get(&self.env, "GRAPHICLE_BACKEND"));
        (!value.is_empty()).then(|| value.to_owned())
    }
    /// `backend_disabled_by_env` (#4361): `GRAPHICLE_BACKEND` is `none`,
    /// `off`, `disable` or `disabled` in any case, which turns every LLM
    /// backend off, so a caller can tell "the user said no provider" apart from
    /// "no provider was found".
    pub fn backend_disabled_by_env(&self) -> bool {
        self.backend_setting()
            .is_some_and(|value| DISABLE_SENTINELS.contains(&value.to_lowercase().as_str()))
    }
    pub fn detect_backend(&self, d: &mut Diagnostics) -> Result<Option<String>> {
        Ok(self.detect_backend_with_source(d)?.0)
    }
    /// `detect_backend_with_source` (Graphify 0.9.92, #4361): the backend to
    /// use and the setting that chose it, for a log line, so an auto-detected
    /// cloud run is never a surprise. An explicit `GRAPHICLE_BACKEND` wins (a
    /// disable sentinel gives no backend); otherwise the environment is probed
    /// in priority order: gemini, kimi, claude, openai, deepseek, azure,
    /// bedrock, then ollama (last, so an incidental OLLAMA_BASE_URL never
    /// shadows a paid key), then any custom backend.
    pub fn detect_backend_with_source(
        &self,
        d: &mut Diagnostics,
    ) -> Result<(Option<String>, String)> {
        if let Some(setting) = self.backend_setting() {
            let source = format!("GRAPHICLE_BACKEND={setting}");
            if DISABLE_SENTINELS.contains(&setting.to_lowercase().as_str()) {
                return Ok((None, source));
            }
            return Ok((Some(setting), source));
        }
        let detected = |backend: &str| -> Result<(Option<String>, String)> {
            let env = self
                .env_keys(backend)?
                .into_iter()
                .find(|k| !get(&self.env, k).is_empty())
                .unwrap_or_else(|| backend.to_owned());
            Ok((
                Some(backend.to_owned()),
                format!("auto-detected from {env}"),
            ))
        };
        for backend in ["gemini", "kimi", "claude", "openai", "deepseek"] {
            if !self.api_key(backend)?.is_empty() {
                return detected(backend);
            }
        }
        if !self.api_key("azure")?.is_empty() && !get(&self.env, "AZURE_OPENAI_ENDPOINT").is_empty()
        {
            return Ok((
                Some("azure".into()),
                "auto-detected from AZURE_OPENAI_ENDPOINT".into(),
            ));
        }
        if ["AWS_PROFILE", "AWS_REGION", "AWS_DEFAULT_REGION"]
            .iter()
            .any(|k| !get(&self.env, k).is_empty())
        {
            return Ok((
                Some("bedrock".into()),
                "auto-detected from AWS credentials".into(),
            ));
        }
        let url = resolve_ollama_base_url(&self.env, "");
        if !url.is_empty() {
            validate_ollama_url_with(&url, true, metadata_host, d)?;
            return Ok((
                Some("ollama".into()),
                "auto-detected from Ollama configuration".into(),
            ));
        }
        for backend in self.backends.keys() {
            if ![
                "gemini",
                "kimi",
                "claude",
                "openai",
                "deepseek",
                "azure",
                "bedrock",
                "ollama",
                "claude-cli",
            ]
            .contains(&backend.as_str())
                && !self.api_key(backend)?.is_empty()
            {
                return detected(backend);
            }
        }
        Ok((None, "no backend configured".into()))
    }
    pub fn estimate_cost(&self, backend: &str, input: f64, output: f64) -> f64 {
        self.backends
            .get(backend)
            .map(|c| {
                (input * c["pricing"]["input"].as_f64().unwrap_or(0.0)
                    + output * c["pricing"]["output"].as_f64().unwrap_or(0.0))
                    / 1e6
            })
            .unwrap_or(0.0)
    }
}
/// A variable from `env`. Windows variable names are case-insensitive, so a
/// missing exact name falls back to any spelling (`Path` for `PATH`).
fn env_value<'a>(env: &'a Environment, key: &str) -> &'a str {
    #[cfg(windows)]
    if !env.contains_key(key)
        && let Some(value) = env
            .iter()
            .find_map(|(k, v)| k.eq_ignore_ascii_case(key).then_some(v))
    {
        return value;
    }
    get(env, key)
}
pub fn executable(name: &str, env: &Environment) -> Option<PathBuf> {
    if name.contains(std::path::MAIN_SEPARATOR) {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    let path = env_value(env, "PATH");
    // A relative entry (`.`, `bin`) names a folder of whatever project the
    // command runs in: no program is taken from there.
    for directory in std::env::split_paths(path).filter(|folder| folder.is_absolute()) {
        let p = directory.join(name);
        if p.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if p.metadata()
                    .ok()
                    .is_none_or(|m| m.permissions().mode() & 0o111 == 0)
                {
                    continue;
                }
            }
            return Some(p);
        }
        #[cfg(windows)]
        for ext in env_value(env, "PATHEXT").split(';') {
            let candidate = directory.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
pub fn claude_command(env: &Environment) -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(p) = executable("claude.cmd", env) {
        return Some(p);
    }
    executable("claude", env)
}

#[cfg(all(test, windows))]
mod windows_path_tests {
    use super::{Environment, executable};

    #[test]
    fn path_and_pathext_are_found_in_any_case() {
        let system = std::path::Path::new(&std::env::var("SystemRoot").unwrap()).join("System32");
        let env: Environment = [
            ("Path".to_string(), system.to_string_lossy().into_owned()),
            ("PathExt".to_string(), ".COM;.EXE".to_string()),
        ]
        .into_iter()
        .collect();
        let found = executable("cmd", &env).unwrap();
        assert!(found.starts_with(&system), "{}", found.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_openai_defaults_to_luna_at_documented_prices() {
        let config = Configuration::builtins(Environment::new());
        let openai = config.backend("openai").unwrap();
        assert_eq!(openai["default_model"], json!("gpt-6-luna"));
        assert_eq!(openai["pricing"]["input"], json!(0.1));
        assert_eq!(openai["pricing"]["output"], json!(0.5));
        assert_eq!(config.backends["azure"]["default_model"], json!("gpt-4o"));
    }

    #[test]
    fn gpt_6_models_use_provider_default_temperature() {
        for model in [
            "gpt-6-luna",
            "openai/gpt-6-luna",
            "gpt-6.2-sol",
            "gateway/openai/GPT-6.2-ASTRA",
            "gpt-6.1-sol",
        ] {
            assert!(requires_default_temperature(model), "{model}");
        }
        let mut diagnostics = Diagnostics::default();
        let env = [("GRAPHICLE_LLM_TEMPERATURE".into(), "0".into())]
            .into_iter()
            .collect();
        assert_eq!(
            temperature(&env, Some(0.7), "gpt-6-luna", &mut diagnostics),
            Some(0.0)
        );
    }

    #[test]
    fn luna_reasoning_is_off_only_where_the_setting_is_known() {
        let openai = "https://api.openai.com/v1";
        let local = "http://localhost:8080/v1";
        for (base, model, off) in [
            (openai, "gpt-6-luna", true),
            (openai, "GPT-6-Luna-2026-11-01", true),
            ("https://eu.api.openai.com/v1", "gpt-6-luna", true),
            ("https://gateway.example/v1", "openai/gpt-6-luna", true),
            (local, "gpt-6-luna", false),
            ("https://api.openai.com.example/v1", "gpt-6-luna", false),
            (openai, "gpt-6-lunar", false),
            (openai, "gpt-6.2-sol", false),
            (openai, "gpt-4o", false),
        ] {
            assert_eq!(luna_reasoning_off(base, model), off, "{base} {model}");
        }
    }

    #[test]
    fn luna_reasoning_needs_an_openai_host_or_an_openai_gateway_prefix() {
        let local = "http://localhost:8080/v1";
        let gateway = "https://gateway.example/v1";
        for (base, model, off) in [
            (local, "my-org/gpt-6-luna-q4", false),
            (local, "/models/gpt-6-luna", false),
            (local, "/models/openai/gpt-6-luna-q4", false),
            (local, "./openai/gpt-6-luna", false),
            (gateway, "azure/gpt-6-luna", false),
            (gateway, "openai-compatible/gpt-6-luna", false),
            (gateway, "OpenAI/gpt-6-luna", true),
            (gateway, "router/openai/gpt-6-luna", true),
            ("https://api.openai.com./v1", "gpt-6-luna", true),
            ("https://API.OPENAI.COM:443/v1", "gpt-6-luna", true),
        ] {
            assert_eq!(luna_reasoning_off(base, model), off, "{base} {model}");
        }
    }

    #[test]
    fn metadata_hosts_and_invalid_urls_fail_closed() {
        for blocked in [
            "169.254.169.254",
            "169.254.169.254.",
            "::ffff:169.254.169.254",
            "100.100.100.200",
            "fd00:ec2::254",
            "0.0.0.0",
            "::",
            "metadata.google.internal.",
        ] {
            assert!(metadata_host(blocked), "{blocked}");
        }
        let mut d = Diagnostics::default();
        assert!(!provider_base_url_ok("not a url", "custom", true, &mut d));
        assert!(!provider_base_url_ok(
            "http://[::ffff:169.254.169.254]/v1",
            "custom",
            true,
            &mut d
        ));
        assert!(
            validate_ollama_url_with("ftp://localhost:11434/v1", true, metadata_host, &mut d)
                .is_err()
        );
        let env: Environment = [("GRAPHICLE_MAX_RETRY_DEPTH".into(), "99".into())]
            .into_iter()
            .collect();
        assert_eq!(max_retry_depth(&env, 2), 8);
    }
}
