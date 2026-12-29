// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/llm.py
//! Native HTTP, CLI and AWS transports for llm.py.

#[derive(Clone, Copy)]
pub struct CallOptions<'a> {
    pub backend: &'a str,
    pub model: Option<&'a str>,
    pub api_key: Option<&'a str>,
    pub user: &'a str,
    pub images: &'a [ImageRef],
    pub max_tokens: i64,
    pub extract: Option<bool>,
}
use crate::{
    build::Diagnostics,
    llm::{Error, Result},
    llm_config::{self as cfg, Configuration, Environment},
    llm_parse,
    llm_source::{self as source, ImageRef},
    python_compat::repr_string,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    process::Command,
    sync::Mutex,
    time::{Duration, SystemTime},
};
#[derive(Clone, Serialize)]
pub struct Request {
    pub backend: String,
    pub model: String,
    pub url: String,
    pub body: Value,
    pub timeout: f64,
    pub retries: i64,
    pub cli_args: Vec<String>,
    pub cli_input: String,
    pub cli_schema: bool,
    #[serde(skip)]
    pub(crate) headers: Vec<(String, String)>,
    #[serde(skip)]
    pub(crate) env: Environment,
    /// Ollama's native `/api/chat` request, tried before this one (0.9.91,
    /// #4413): the OpenAI-compatible `/v1` endpoint ignores `options`, so
    /// `num_ctx` only reaches the server through the native endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ollama_native: Option<Box<Request>>,
}
/// Ollama roots that answered `/api/chat` with 404/405: servers that only
/// speak `/v1` (LM Studio, llama.cpp). Later requests skip the native call.
const MAX_OLLAMA_NO_NATIVE: usize = 256;
static OLLAMA_NO_NATIVE: std::sync::LazyLock<Mutex<BTreeSet<String>>> =
    std::sync::LazyLock::new(|| Mutex::new(BTreeSet::new()));
/// `request` through `transport`, first as Ollama's native `/api/chat` call
/// when the plan has one (upstream `_call_ollama_native`). The native answer
/// is returned in the OpenAI-compatible shape the response readers expect.
/// A 404/405 that does not name the model marks the server as `/v1`-only,
/// warns once, and falls back to the `/v1` request.
pub fn send(transport: &dyn Transport, request: &Request, d: &mut Diagnostics) -> Result<Value> {
    if let Some(native) = &request.ollama_native {
        let root = native
            .url
            .strip_suffix("/api/chat")
            .unwrap_or(&native.url)
            .to_owned();
        let known = OLLAMA_NO_NATIVE
            .lock()
            .map_err(|_| Error::runtime("ollama endpoint cache lock poisoned"))?
            .contains(&root);
        if !known {
            match transport.send(native) {
                Ok(data) => return Ok(ollama_native_response(&data)),
                Err(e)
                    if matches!(e.http_status, Some(404 | 405))
                        && !e.message.to_lowercase().contains("model") =>
                {
                    let mut guard = OLLAMA_NO_NATIVE
                        .lock()
                        .map_err(|_| Error::runtime("ollama endpoint cache lock poisoned"))?;
                    if guard.len() >= MAX_OLLAMA_NO_NATIVE {
                        guard.clear();
                    }
                    guard.insert(root.clone());
                    d.stderr.push(format!("[graphicle] {root}/api/chat is not available; falling back to the OpenAI-compatible /v1 endpoint, which ignores num_ctx."));
                }
                Err(e) => return Err(e),
            }
        }
    }
    transport.send(request)
}
/// An `/api/chat` reply as an OpenAI chat completion: the message content,
/// `prompt_eval_count`/`eval_count` as usage, and `done_reason == "length"`
/// as the finish reason.
pub fn ollama_native_response(data: &Value) -> Value {
    let count = |key: &str| {
        data.get(key)
            .filter(|v| crate::build::truthy(v))
            .cloned()
            .unwrap_or(json!(0))
    };
    let content = data
        .get("message")
        .filter(|m| crate::build::truthy(m))
        .and_then(|m| m.get("content"))
        .cloned()
        .unwrap_or(Value::Null);
    let finish = if data.get("done_reason").and_then(Value::as_str) == Some("length") {
        "length"
    } else {
        "stop"
    };
    json!({
        "choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": finish}],
        "usage": {"prompt_tokens": count("prompt_eval_count"), "completion_tokens": count("eval_count")},
    })
}
/// `_ollama_request_extras`: `num_ctx` sized to the prompt (the
/// GRAPHICLE_OLLAMA_NUM_CTX setting wins, with warnings for a bad or too
/// small value) and `keep_alive`.
/// `_estimate_prompt_tokens`: characters past Latin Extended (CJK,
/// Devanagari, Cyrillic, ...) count one token each, the rest four characters
/// per token (Graphify 0.9.96).
pub(crate) fn estimate_prompt_tokens(text: &str) -> i64 {
    let (mut total, mut non_latin) = (0i64, 0i64);
    for c in text.chars() {
        total += 1;
        if c > '\u{024F}' {
            non_latin += 1
        }
    }
    (total - non_latin) / 4 + non_latin
}
fn ollama_request_extras(
    env: &Environment,
    user: &str,
    system: &str,
    max_tokens: i64,
    d: &mut Diagnostics,
) -> (i64, Value) {
    // The system prompt is measured, not assumed to be 400 tokens (Graphify
    // 0.9.96).
    let input = estimate_prompt_tokens(user) + estimate_prompt_tokens(system);
    let auto = (input + max_tokens + 2000).clamp(8192, 131072);
    let raw = cfg::trim(cfg::get(env, "GRAPHICLE_OLLAMA_NUM_CTX"));
    let n = if raw.is_empty() {
        auto
    } else if let Some(n) = cfg::parse_integer(raw) {
        if n < input {
            d.stderr.push(format!("[graphicle] warning: GRAPHICLE_OLLAMA_NUM_CTX={n} is smaller than the estimated chunk input (~{input} tokens). Ollama will silently truncate the prompt and return empty responses. Try --token-budget {} or increase NUM_CTX.",1024.max(n.div_euclid(3))))
        }
        n
    } else {
        d.stderr.push(format!(
            "[graphicle] GRAPHICLE_OLLAMA_NUM_CTX={} is not a valid integer; using auto-derived value ({auto}).",
            repr_string(raw)
        ));
        auto
    };
    let keep_alive = json!(
        env.get("GRAPHICLE_OLLAMA_KEEP_ALIVE")
            .map(String::as_str)
            .unwrap_or("30m")
    );
    (n, keep_alive)
}
pub trait Transport: Send + Sync {
    fn send(&self, request: &Request) -> Result<Value>;
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration)
    }
}
/// `_provider_extra_headers` (Graphify 0.9.105, #3680): the usable entries
/// of a provider's `extra_headers` object, with a warning for each one
/// dropped.
fn provider_extra_headers(
    raw: Option<&Value>,
    name: &str,
    d: &mut Diagnostics,
) -> Vec<(String, String)> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return vec![];
    };
    let name = crate::python_compat::repr_string(name);
    let Some(map) = raw.as_object() else {
        d.stderr.push(format!(
            "[graphicle] WARNING: provider {name} extra_headers is not an object; ignoring."
        ));
        return vec![];
    };
    let mut headers = vec![];
    for (key, value) in map {
        let key_repr = crate::python_compat::repr_string(key);
        let Some(value) = value.as_str() else {
            d.stderr.push(format!("[graphicle] WARNING: provider {name} extra_headers entry {key_repr} is not a string pair; ignoring it."));
            continue;
        };
        if key.trim().eq_ignore_ascii_case("authorization") {
            d.stderr.push(format!("[graphicle] WARNING: provider {name} extra_headers cannot set Authorization; ignoring it."));
            continue;
        }
        headers.push((key.clone(), value.to_string()));
    }
    headers
}
pub fn plan(
    config: &Configuration,
    context: CallOptions<'_>,
    d: &mut Diagnostics,
) -> Result<Request> {
    let CallOptions {
        backend,
        model,
        api_key,
        user,
        images,
        max_tokens,
        extract,
    } = context;

    let c = config.backend(backend).map_err(Error::value)?;
    let env = &config.env;
    // A plain call validates the seed before anything else; an extraction
    // validates it with the request (as `_call_openai_compat` does).
    let mut ollama_seed = if backend == "ollama" && extract.is_none() {
        cfg::resolve_ollama_seed(env).map_err(Error::value)?
    } else {
        None
    };
    let explicit_model = model.is_some();
    let model = match model.filter(|s| !s.is_empty()) {
        Some(m) => m.into(),
        None => config.model(backend).map_err(Error::value)?,
    };
    let mut key = api_key
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or(config.api_key(backend).map_err(Error::value)?);
    if backend == "ollama" {
        let url = cfg::resolve_ollama_base_url(env, c["base_url"].as_str().unwrap_or(""));
        cfg::validate_ollama_url_with(&url, key.is_empty(), cfg::metadata_host, d)
            .map_err(Error::value)?;
        if key.is_empty() {
            if extract.is_some() {
                d.stderr.push(format!("[graphicle] WARNING: ollama backend selected with no OLLAMA_API_KEY set; sending corpus to {url}. Set OLLAMA_API_KEY (any non-empty value) to suppress this warning."))
            }
            key = "ollama".into();
        }
    }
    if key.is_empty() && !["bedrock", "claude-cli"].contains(&backend) {
        return Err(Error::value(format!(
            "No API key for backend '{backend}'. Set {}{}",
            config.format_env_keys(backend).map_err(Error::value)?,
            if extract.is_some() {
                " or pass api_key=."
            } else {
                "."
            }
        )));
    }
    let mut request = Request {
        backend: backend.into(),
        model: model.clone(),
        url: String::new(),
        body: Value::Null,
        timeout: cfg::timeout(env, 600.0),
        retries: cfg::max_retries(env, 6),
        headers: vec![],
        env: env.clone(),
        cli_args: vec![],
        cli_input: String::new(),
        cli_schema: false,
        ollama_native: None,
    };
    let system = extract.map(crate::llm::extraction_system);
    match backend {
        "claude-cli" => {
            request.cli_args = vec![
                "-p".into(),
                "--output-format".into(),
                "json".into(),
                "--no-session-persistence".into(),
                "--strict-mcp-config".into(),
                "--mcp-config".into(),
                r#"{"mcpServers":{}}"#.into(),
            ];
            if extract.is_some() && !images.is_empty() {
                // Not `--allowedTools`, which would let it read every file of
                // the computer unasked; the pictures' folders are added below.
                request.cli_args.extend(["--tools".into(), "Read".into()]);
            } else {
                request.cli_args.extend(["--tools".into(), String::new()]);
            }
            // Extra flags, shell-quoted, for both call paths (Graphify
            // 0.9.123, 7fae1535, #1743), filtered against unsafe flags.
            let extra_cli =
                crate::detect_types::shell_split(cfg::get(env, "GRAPHICLE_CLAUDE_CLI_ARGS"))
                    .map_err(|e| Error::value(format!("Invalid GRAPHICLE_CLAUDE_CLI_ARGS: {e}")))?;
            let mut idx = 0usize;
            while idx < extra_cli.len() {
                let tok = &extra_cli[idx];
                let (flag, inline_val) = match tok.split_once('=') {
                    Some((f, v)) => (f, Some(v)),
                    None => (tok.as_str(), None),
                };
                let lower = flag.to_ascii_lowercase();
                if lower == "--strict-mcp-config" {
                    idx += 1;
                    continue;
                }
                if lower == "--mcp-config" {
                    let val = if let Some(v) = inline_val {
                        v
                    } else if let Some(next) = extra_cli.get(idx + 1) {
                        idx += 1;
                        next.as_str()
                    } else {
                        return Err(Error::value(
                            "Invalid GRAPHICLE_CLAUDE_CLI_ARGS: --mcp-config missing value",
                        ));
                    };
                    let compact: String = val.chars().filter(|c| !c.is_whitespace()).collect();
                    if compact != r#"{"mcpServers":{}}"# {
                        return Err(Error::value(
                            "Disallowed non-empty --mcp-config in GRAPHICLE_CLAUDE_CLI_ARGS",
                        ));
                    }
                    idx += 1;
                    continue;
                }
                if matches!(
                    lower.as_str(),
                    "--dangerously-skip-permissions"
                        | "--allow-dangerously-skip-permissions"
                        | "--tools"
                        | "--allowedtools"
                        | "--allowed-tools"
                        | "--disallowedtools"
                        | "--disallowed-tools"
                        | "--add-dir"
                        | "--setting-sources"
                        | "--plugin-dir"
                        | "--permission-mode"
                        | "--permission-prompt-tool"
                        | "--system-prompt"
                        | "--append-system-prompt"
                        | "--system-prompt-file"
                        | "--append-system-prompt-file"
                        | "--output-format"
                        | "--input-format"
                        | "--json-schema"
                        | "--resume"
                        | "--continue"
                        | "-c"
                        | "-r"
                        | "--fork-session"
                        | "--session-id"
                        | "--exec"
                        | "--eval"
                ) {
                    return Err(Error::value(format!(
                        "Disallowed flag in GRAPHICLE_CLAUDE_CLI_ARGS: {flag}"
                    )));
                }
                idx += 1;
            }
            request.cli_args.extend(extra_cli);
            if let Some(system) = system {
                let mut dirs = BTreeSet::new();
                for r in images {
                    // Absolute: the program does not start in this folder.
                    let path = std::path::absolute(&r.path).unwrap_or_else(|_| r.path.clone());
                    let parent = path.parent().unwrap_or(std::path::Path::new("."));
                    if !crate::fsutil::may_follow(parent) {
                        continue;
                    }
                    let dir = parent.to_string_lossy().into_owned();
                    if dirs.insert(dir.clone()) {
                        request.cli_args.extend(["--add-dir".into(), dir]);
                    }
                }
                let cli_model = cfg::trim(cfg::get(env, "GRAPHICLE_CLAUDE_CLI_MODEL"));
                if !cli_model.is_empty() {
                    request
                        .cli_args
                        .extend(["--model".into(), cli_model.into()])
                }
                request.cli_schema = true;
                request.cli_input = format!(
                    "{system}\n\n---\nNow extract the knowledge graph from the following source file(s) and output ONLY the JSON object described above. No prose, no preamble, no markdown fences.\n\n{}",
                    source::with_image_notes(user, images, !images.is_empty())
                );
            } else {
                // An explicit model wins; otherwise GRAPHICLE_CLAUDE_CLI_MODEL
                // applies to plain calls too (Graphify 0.9.87, #3846).
                let cli_model = if explicit_model {
                    model.clone()
                } else {
                    cfg::trim(cfg::get(env, "GRAPHICLE_CLAUDE_CLI_MODEL")).to_string()
                };
                if !cli_model.is_empty() {
                    request.cli_args.extend(["--model".into(), cli_model])
                }
                request.cli_input = user.into();
            }
        }
        "bedrock" => {
            request.body = json!({"modelId":model,"messages":[{"role":"user","content":if extract.is_some(){source::bedrock_content(user,images)}else{json!([{"text":user}])}}],"inferenceConfig":cfg::bedrock_inference(env,max_tokens,&model,d)});
            if let Some(s) = system {
                request.body["system"] = json!([{"text":s}])
            }
            request.retries = request.retries.saturating_add(1);
        }
        "claude" => {
            let base = c["base_url"]
                .as_str()
                .unwrap_or("https://api.anthropic.com")
                .trim_end_matches('/');
            if !cfg::provider_base_url_ok(base, backend, false, d) {
                return Err(Error::value(format!(
                    "Refusing unsafe or invalid base_url for backend '{backend}'"
                )));
            }
            request.url = format!("{base}/v1/messages");
            request.headers = vec![
                ("x-api-key".into(), key),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];
            request.body = json!({"model":model,"max_tokens":max_tokens,"messages":[{"role":"user","content":if extract.is_some(){source::anthropic_content(user,images)}else{json!(user)}}]});
            if let Some(s) = system {
                // The extraction system prompt is the same on every call, so
                // it is marked cacheable: later calls bill it as a cache read
                // (Graphify 0.9.100, #4835). GRAPHICLE_CLAUDE_PROMPT_CACHE=0
                // turns this off for an endpoint that rejects it.
                let raw = cfg::trim(cfg::get(env, "GRAPHICLE_CLAUDE_PROMPT_CACHE")).to_lowercase();
                let cache = match raw.as_str() {
                    "" | "1" | "true" | "yes" | "on" => true,
                    "0" | "false" | "no" | "off" => false,
                    _ => {
                        return Err(Error::value(
                            "GRAPHICLE_CLAUDE_PROMPT_CACHE must be 1/true/yes/on or 0/false/no/off",
                        ));
                    }
                };
                request.body["system"] = if cache {
                    json!([{"type": "text", "text": s, "cache_control": {"type": "ephemeral"}}])
                } else {
                    json!(s)
                };
            }
        }
        _ => {
            let base = c["base_url"].as_str().unwrap_or("");
            let mut messages = vec![];
            if let Some(s) = system {
                messages.push(json!({"role":"system","content":s}))
            }
            messages.push(json!({"role":"user","content":if extract.is_some()&&backend!="azure"{source::openai_content(user,images)}else{json!(user)}}));
            request.body =
                json!({"model":model,"messages":messages,"max_completion_tokens":max_tokens});
            // DeepSeek documents `max_tokens` and ignores
            // `max_completion_tokens` (Graphify 0.9.96).
            if backend == "deepseek" {
                request.body = json!({"model":model,"messages":request.body["messages"].take(),"max_tokens":max_tokens});
            }
            let default = c
                .get("temperature")
                .map(|v| v.as_f64())
                .unwrap_or(Some(0.0));
            if let Some(t) = cfg::temperature(env, default, &model, d) {
                request.body["temperature"] = json!(t)
            }
            if backend == "azure" {
                let endpoint = cfg::trim(cfg::get(env, "AZURE_OPENAI_ENDPOINT"));
                if endpoint.is_empty() {
                    return Err(Error::value(if extract.is_some() {
                        "Azure OpenAI backend requires AZURE_OPENAI_ENDPOINT to be set (e.g. https://my-resource.openai.azure.com/)."
                    } else {
                        "Azure OpenAI backend requires AZURE_OPENAI_ENDPOINT to be set."
                    }));
                }
                if !cfg::provider_base_url_ok(endpoint, backend, false, d) {
                    return Err(Error::value(
                        "Azure OpenAI AZURE_OPENAI_ENDPOINT is invalid or points to a blocked metadata address.",
                    ));
                }
                let mut url = reqwest::Url::parse(&format!(
                    "{}/openai/deployments/",
                    endpoint.trim_end_matches('/')
                ))
                .map_err(|e| Error::value(e.to_string()))?;
                url.path_segments_mut()
                    .map_err(|_| Error::value("Invalid Azure endpoint"))?
                    .pop_if_empty()
                    .push(&model)
                    .push("chat")
                    .push("completions");
                url.query_pairs_mut().append_pair(
                    "api-version",
                    cfg::trim(
                        env.get("AZURE_OPENAI_API_VERSION")
                            .map(String::as_str)
                            .unwrap_or("2024-12-01-preview"),
                    ),
                );
                request.url = url.to_string();
                request.headers = vec![("api-key".into(), key)];
            } else {
                if !cfg::provider_base_url_ok(base, backend, false, d) {
                    return Err(Error::value(format!(
                        "Refusing unsafe or invalid base_url for backend '{backend}'"
                    )));
                }
                request.url = format!("{}/chat/completions", base.trim_end_matches('/'));
                request.headers = vec![("authorization".into(), format!("Bearer {key}"))];
                // A custom provider's `extra_headers` go with every request
                // (some gateways need one); string pairs only, and never an
                // Authorization header, so the key always comes from the
                // provider's env_key (Graphify 0.9.105, #3680).
                request
                    .headers
                    .extend(provider_extra_headers(c.get("extra_headers"), backend, d));
                request.body["stream"] = json!(false);
                if let Some(v) = c.get("reasoning_effort").filter(|v| {
                    !v.is_null() && (extract.is_some() || crate::exporters::common::truth(v))
                }) {
                    request.body["reasoning_effort"] = v.clone()
                } else if backend == "openai" && cfg::luna_reasoning_off(base, &model) {
                    request.body["reasoning_effort"] = json!("none")
                }
                if backend == "ollama" && extract.is_some() {
                    ollama_seed = cfg::resolve_ollama_seed(env).map_err(Error::value)?;
                }
                // Opt-in reproducibility for built-in Ollama (#4168).
                if let Some(seed) = ollama_seed {
                    request.body["seed"] = json!(seed)
                }
                let explicit = c.get("extra_body").filter(|v| !v.is_null());
                let mut extra = explicit.cloned().or_else(|| {
                    if base.contains("moonshot") || cfg::yes(env, "GRAPHICLE_DISABLE_THINKING") {
                        Some(json!({"thinking":{"type":"disabled"}}))
                    } else {
                        None
                    }
                });
                if backend == "ollama"
                    && extract.is_some()
                    && cfg::trim(cfg::get(env, "GRAPHICLE_MAX_RETRIES")).is_empty()
                {
                    request.retries = 0
                }
                // The num_ctx default applies to extraction and, since 0.9.91
                // (#4413), to plain calls (community labels) too. A provider
                // with its own extra_body has opted out.
                let ollama = backend == "ollama" && explicit.is_none();
                if ollama {
                    // Extraction sizes for its system prompt too; a plain
                    // call (community labels) sends none (Graphify 0.9.96).
                    let system_prompt = extract.map(crate::llm::extraction_system);
                    let (n, keep_alive) = ollama_request_extras(
                        env,
                        user,
                        system_prompt.as_deref().unwrap_or(""),
                        max_tokens,
                        d,
                    );
                    // Merge, don't assign: GRAPHICLE_DISABLE_THINKING may have
                    // set the body above (Graphify 69d87e0, #3988).
                    let mut merged = extra
                        .take()
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default();
                    merged.insert("options".into(), json!({"num_ctx": n}));
                    merged.insert("keep_alive".into(), keep_alive);
                    extra = Some(Value::Object(merged));
                }
                if let Some(extra) = extra {
                    let Some(m) = extra.as_object() else {
                        return Err(Error::value("extra_body must be a JSON object"));
                    };
                    for (k, v) in m {
                        request.body[k] = v.clone()
                    }
                }
                if ollama {
                    request.ollama_native = Some(Box::new(ollama_native_request(
                        &request, base, user, images, max_tokens,
                    )));
                }
            }
        }
    }
    Ok(request)
}
/// `_call_ollama_native`'s request: the planned `/v1` request's model,
/// leading messages, options (with `num_predict`, and the temperature and
/// seed when set) and keep-alive, sent to `<root>/api/chat`, where root is
/// the base URL without a trailing `/v1`. Images go as base64 beside the
/// text; `think: false` when GRAPHICLE_DISABLE_THINKING is set.
fn ollama_native_request(
    request: &Request,
    base: &str,
    user: &str,
    images: &[ImageRef],
    max_tokens: i64,
) -> Request {
    let root = base.trim_end_matches('/');
    let root = root.strip_suffix("/v1").unwrap_or(root);
    let body = &request.body;
    let mut options = body["options"].as_object().cloned().unwrap_or_default();
    options.insert("num_predict".into(), json!(max_tokens));
    for key in ["temperature", "seed"] {
        if let Some(v) = body.get(key) {
            options.insert(key.into(), v.clone());
        }
    }
    let mut user_message =
        json!({"role": "user", "content": source::with_image_notes(user, images, false)});
    let pixels: Vec<String> = images
        .iter()
        .filter(|r| r.raw.is_some())
        .map(ImageRef::b64)
        .collect();
    if !pixels.is_empty() {
        user_message["images"] = json!(pixels);
    }
    let mut messages: Vec<Value> = body["messages"].as_array().cloned().unwrap_or_default();
    messages.pop();
    messages.push(user_message);
    let mut native = json!({
        "model": body["model"],
        "messages": messages,
        "stream": false,
        "options": options,
        "keep_alive": body.get("keep_alive").cloned().unwrap_or(json!("30m")),
    });
    if cfg::yes(&request.env, "GRAPHICLE_DISABLE_THINKING") {
        native["think"] = json!(false);
    }
    Request {
        url: format!("{root}/api/chat"),
        body: native,
        ollama_native: None,
        ..request.clone()
    }
}
#[derive(Default)]
pub struct NativeTransport {
    claude: crate::agent_cli::Claude,
    http_client: std::sync::OnceLock<reqwest::blocking::Client>,
    cli_help: Mutex<HashMap<PathBuf, String>>,
}
impl NativeTransport {
    fn help_for(&self, executable: &std::path::Path, env: &Environment) -> String {
        let abs = std::path::absolute(executable).unwrap_or_else(|_| executable.to_path_buf());
        if let Some(cached) = self.cli_help.lock().ok().and_then(|m| m.get(&abs).cloned()) {
            return cached;
        }
        let text = if let Ok(place) = crate::agent_cli::Place::new() {
            let mut command = Command::new(&abs);
            command.arg("--help").envs(env);
            place.enter(&mut command);
            no_window(&mut command);
            crate::process::capture(&mut command, Duration::from_secs(30))
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        if let Ok(mut map) = self.cli_help.lock() {
            map.insert(abs, text.clone());
        }
        text
    }
    fn shared_client(&self) -> Result<&reqwest::blocking::Client> {
        if let Some(client) = self.http_client.get() {
            return Ok(client);
        }
        let built = crate::net::blocking_client(|builder| {
            builder
                .connect_timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
        })
        .map_err(|e| Error::transport(crate::net::describe(e)))?;
        let _ = self.http_client.set(built);
        Ok(self
            .http_client
            .get()
            .expect("OnceLock initialized immediately above"))
    }
    fn cli(&self, r: &Request) -> Result<Value> {
        let executable=cfg::claude_command(&r.env).ok_or_else(||Error::runtime("Claude Code CLI not found on $PATH. Install from https://claude.ai/code and run `claude` once to authenticate."))?;
        let help = self.help_for(&executable, &r.env);
        let mut filtered_args = Vec::with_capacity(r.cli_args.len());
        let mut i = 0usize;
        while i < r.cli_args.len() {
            let arg = &r.cli_args[i];
            let flag = arg.split_once('=').map_or(arg.as_str(), |(f, _)| f);
            let is_gating_flag = matches!(
                flag,
                "--strict-mcp-config" | "--mcp-config" | "--tools" | "--allowedTools"
            );
            if is_gating_flag && !help.contains(flag) {
                if !arg.contains('=')
                    && matches!(flag, "--mcp-config" | "--tools" | "--allowedTools")
                {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            filtered_args.push(arg.clone());
            i += 1;
        }
        // Never in the working folder: see `agent_cli`.
        let output = self
            .claude
            .run(
                &executable,
                &r.env,
                &filtered_args,
                r.cli_schema
                    .then_some(include_str!("assets/llm/extraction_schema.json")),
                duration(r.timeout)?,
                Some(r.cli_input.as_bytes().to_vec()),
            )
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::TimedOut {
                    Error::timeout(format!("claude -p timed out after {} seconds", r.timeout))
                } else {
                    Error::runtime(e.to_string())
                }
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let parsed_env = llm_parse::cli_envelope(&stdout);
        let error = parsed_env
            .as_ref()
            .map(llm_parse::cli_error_from)
            .unwrap_or_default();
        if !output.success {
            let detail = if !cfg::trim(&stderr).is_empty() {
                cfg::trim(&stderr)
            } else if !error.is_empty() {
                &error
            } else {
                "(no stderr, no error envelope)"
            };
            return Err(Error::runtime(format!(
                "claude -p exited {}: {}",
                output.code.unwrap_or(-1),
                source::cap(detail, 500)
            )));
        }
        if !error.is_empty() {
            return Err(Error::runtime(format!(
                "claude -p reported an error: {}",
                source::cap(&error, 500)
            )));
        }
        parsed_env.map_err(Error::runtime)
    }
    fn http(&self, r: &Request) -> Result<Value> {
        use std::io::Read;
        let timeout = duration(r.timeout)?;
        let client = self.shared_client()?;
        let bytes = serde_json::to_vec(&r.body).map_err(|e| Error::value(e.to_string()))?;
        let max_retries = r.retries.clamp(0, 16);
        for attempt in 0..=max_retries {
            let mut request = client
                .post(&r.url)
                .timeout(timeout)
                .header("content-type", "application/json")
                .header("accept", "application/json")
                .body(bytes.clone());
            for (k, v) in &r.headers {
                request = request.header(k, v)
            }
            match request.send() {
                Ok(response) => {
                    let status = response.status();
                    let headers = response.headers().clone();
                    let max_body = crate::security::MAX_FETCH_BYTES;
                    let mut raw = Vec::new();
                    let read_res = response.take(max_body as u64 + 1).read_to_end(&mut raw);
                    let body = match read_res {
                        Ok(_) if raw.len() > max_body => {
                            return Err(Error::value(format!(
                                "{} API response exceeded {} byte limit",
                                r.backend, max_body
                            )));
                        }
                        Ok(_) => String::from_utf8_lossy(&raw).into_owned(),
                        Err(e) => {
                            if attempt < max_retries {
                                self.sleep(retry_delay(&headers, attempt));
                                continue;
                            }
                            return Err(body_error(&e));
                        }
                    };
                    if status.is_success() {
                        return serde_json::from_str(&body).map_err(|e| {
                            Error::value(format!("LLM returned invalid response JSON: {e}"))
                        });
                    }
                    let forced = headers.get("x-should-retry").and_then(|v| v.to_str().ok());
                    let retry = forced == Some("true")
                        || (forced != Some("false")
                            && (matches!(status.as_u16(), 408 | 409 | 429)
                                || status.is_server_error()));
                    if attempt < max_retries && retry {
                        self.sleep(retry_delay(&headers, attempt));
                        continue;
                    }
                    return Err(Error::http(
                        status.as_u16(),
                        format!(
                            "{} API error (HTTP {}): {}",
                            r.backend,
                            status.as_u16(),
                            source::cap(&body, 4000)
                        ),
                    ));
                }
                Err(e) => {
                    if attempt < max_retries {
                        self.sleep(Duration::from_secs_f64(
                            (0.5 * 2_f64.powi(attempt.min(4) as i32)).min(8.0),
                        ));
                        continue;
                    }
                    return Err(transport_error(e));
                }
            }
        }
        Err(Error::runtime("HTTP retry budget was invalid"))
    }
}
/// A failed request as a timeout or a transport error, with its causes
/// ([`crate::net::describe`]).
fn transport_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::timeout(crate::net::describe(e))
    } else {
        Error::transport(crate::net::describe(e))
    }
}
/// A failure while the answer was read, as a timeout or a transport error.
/// reqwest's own error is inside the I/O error, whose kind does not name it.
fn body_error(e: &std::io::Error) -> Error {
    let mut cause = e.get_ref().map(|c| c as &(dyn std::error::Error + 'static));
    let mut timed_out = e.kind() == std::io::ErrorKind::TimedOut;
    while let Some(inner) = cause {
        timed_out |= inner
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_timeout);
        cause = inner.source();
    }
    if timed_out {
        Error::timeout(e)
    } else {
        Error::transport(e)
    }
}
fn duration(s: f64) -> Result<Duration> {
    Duration::try_from_secs_f64(s)
        .map_err(|_| Error::value("API timeout must be a finite positive duration"))
}
pub(crate) fn no_window(_command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        _command.creation_flags(0x08000000);
    }
}
fn retry_delay(headers: &reqwest::header::HeaderMap, attempt: i64) -> Duration {
    let mut delay = headers
        .get("retry-after-ms")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<f64>().ok())
        .map(|n| n / 1000.0);
    if delay.is_none()
        && let Some(s) = headers.get("retry-after").and_then(|h| h.to_str().ok())
    {
        delay = s.parse::<f64>().ok().or_else(|| {
            httpdate::parse_http_date(s)
                .ok()
                .and_then(|v| v.duration_since(SystemTime::now()).ok())
                .map(|d| d.as_secs_f64())
        })
    }
    let seconds = delay.filter(|v| *v > 0.0 && *v <= 60.0).unwrap_or_else(|| {
        (0.5 * 2_f64.powi(attempt.min(4) as i32)).min(8.0) * (1.0 - rand::random::<f64>() * 0.25)
    });
    Duration::from_secs_f64(seconds)
}
impl Transport for NativeTransport {
    fn send(&self, r: &Request) -> Result<Value> {
        match r.backend.as_str() {
            "claude-cli" => self.cli(r),
            "bedrock" => {
                #[cfg(feature = "bedrock")]
                {
                    crate::llm_bedrock::send(r)
                }
                #[cfg(not(feature = "bedrock"))]
                {
                    Err(Error::runtime(
                        "This build does not include the bedrock feature",
                    ))
                }
            }
            _ => self.http(r),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn openai_request(model: Option<&str>, extract: Option<bool>, env: Environment) -> Request {
        let config = Configuration::builtins(env);
        plan(
            &config,
            CallOptions {
                backend: "openai",
                model,
                api_key: Some("fixture"),
                user: "hello",
                images: &[],
                max_tokens: 100,
                extract,
            },
            &mut Diagnostics::default(),
        )
        .unwrap()
    }

    #[test]
    fn an_answer_that_stops_half_way_is_a_timeout() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut request = openai_request(None, None, Environment::new());
        request.url = format!("http://{}/v1", listener.local_addr().unwrap());
        request.timeout = 1.0;
        request.retries = 0;
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                .unwrap();
            // Until the client gives up.
            let _ = stream.read_to_end(&mut Vec::new());
        });
        let error = NativeTransport::default().http(&request).unwrap_err();
        assert_eq!(error.kind, crate::llm::ErrorKind::Timeout, "{error}");
        server.join().unwrap();
    }

    #[test]
    fn luna_extraction_and_plain_calls_disable_reasoning() {
        for extract in [Some(false), None] {
            let request = openai_request(None, extract, Environment::new());
            assert_eq!(request.model, "gpt-6-luna");
            assert_eq!(request.body["max_completion_tokens"], json!(100));
            assert_eq!(request.body["reasoning_effort"], json!("none"));
            assert!(request.body.get("temperature").is_none());
            assert!(request.body.get("max_tokens").is_none());
        }
        let prefixed = openai_request(Some("gateway/gpt-6-luna"), None, Environment::new());
        assert_eq!(prefixed.body["reasoning_effort"], json!("none"));
        // A server that ignores the model name keeps a plain request.
        let env = [("OPENAI_BASE_URL".into(), "http://localhost:8080/v1".into())];
        let local = openai_request(None, None, env.into_iter().collect());
        assert!(local.body.get("reasoning_effort").is_none());
    }

    #[test]
    fn a_configured_openai_reasoning_effort_is_kept() {
        let mut config = Configuration::builtins(Environment::new());
        config.backends["openai"]["reasoning_effort"] = json!("low");
        for model in [None, Some("gpt-5")] {
            let request = plan(
                &config,
                CallOptions {
                    backend: "openai",
                    model,
                    api_key: Some("fixture"),
                    user: "hello",
                    images: &[],
                    max_tokens: 100,
                    extract: None,
                },
                &mut Diagnostics::default(),
            )
            .unwrap();
            assert_eq!(request.body["reasoning_effort"], json!("low"));
        }
    }

    #[test]
    fn other_openai_models_get_no_reasoning_effort() {
        for model in ["gpt-4o", "my-local-model"] {
            let request = openai_request(Some(model), None, Environment::new());
            assert_eq!(request.body["temperature"], json!(0.0));
            assert!(request.body.get("reasoning_effort").is_none(), "{model}");
        }
        for (key, model) in [
            ("OPENAI_MODEL", "gpt-4o"),
            ("GRAPHICLE_OPENAI_MODEL", "my-local-model"),
        ] {
            let env = [(key.into(), model.into())].into_iter().collect();
            let request = openai_request(None, None, env);
            assert_eq!(request.model, model);
            assert_eq!(request.body["temperature"], json!(0.0));
            assert!(request.body.get("reasoning_effort").is_none(), "{key}");
        }
        let sol = openai_request(Some("gpt-6.2-sol"), None, Environment::new());
        assert!(sol.body.get("temperature").is_none());
        assert!(sol.body.get("reasoning_effort").is_none());
    }

    #[test]
    fn explicit_temperature_still_overrides_luna_default() {
        let env = [("GRAPHICLE_LLM_TEMPERATURE".into(), "0".into())]
            .into_iter()
            .collect();
        let request = openai_request(None, None, env);
        assert_eq!(request.body["temperature"], json!(0.0));
        assert_eq!(request.body["reasoning_effort"], json!("none"));
    }
    #[test]
    fn ollama_num_ctx_merges_with_disabled_thinking() {
        // Graphify 69d87e0 (#3988): num_ctx used to replace the thinking body.
        let mut env = crate::llm_config::Environment::new();
        env.insert("GRAPHICLE_DISABLE_THINKING".into(), "1".into());
        let config = Configuration::builtins(env);
        let mut d = Diagnostics::default();
        let options = CallOptions {
            backend: "ollama",
            model: Some("m"),
            api_key: None,
            user: "hello",
            images: &[],
            max_tokens: 100,
            extract: Some(false),
        };
        let request = plan(&config, options, &mut d).unwrap();
        assert_eq!(request.body["thinking"], json!({"type": "disabled"}));
        assert_eq!(request.body["options"], json!({"num_ctx": 8192}));
        assert_eq!(request.body["keep_alive"], json!("30m"));
    }
    #[test]
    fn custom_provider_extra_headers_are_sent_without_authorization() {
        // test_llm.py (Graphify 0.9.105, #3680)
        let mut config = Configuration::builtins(crate::llm_config::Environment::new());
        config.backends.insert(
            "gw".into(),
            json!({"base_url": "https://gw.example.com/v1", "default_model": "m",
                "env_key": "GW_KEY", "pricing": {"input": 0.0, "output": 0.0},
                "extra_headers": {"x-opencode-session": "s1", "Authorization": "Bearer other", "n": 1}}),
        );
        let mut d = Diagnostics::default();
        let options = CallOptions {
            backend: "gw",
            model: Some("m"),
            api_key: Some("k"),
            user: "hello",
            images: &[],
            max_tokens: 100,
            extract: None,
        };
        let request = plan(&config, options, &mut d).unwrap();
        assert!(
            request
                .headers
                .contains(&("x-opencode-session".into(), "s1".into()))
        );
        let auth = request
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .collect::<Vec<_>>();
        assert_eq!(
            auth,
            [&("authorization".to_string(), "Bearer k".to_string())]
        );
        assert!(
            d.stderr
                .iter()
                .any(|w| w.contains("cannot set Authorization")),
            "{:?}",
            d.stderr
        );
    }
    #[test]
    fn ollama_num_ctx_counts_non_latin_text_and_the_system_prompt() {
        // test_ollama_ctx_sizing.py (Graphify 0.9.96): chars/4 undercounts
        // CJK and Devanagari, and the system prompt is measured.
        assert_eq!(estimate_prompt_tokens("abcdefgh"), 2);
        assert_eq!(estimate_prompt_tokens("\u{4e2d}\u{6587}abcd"), 3);
        let config = Configuration::builtins(crate::llm_config::Environment::new());
        let user = "\u{4e2d}".repeat(20_000);
        let mut d = Diagnostics::default();
        let options = CallOptions {
            backend: "ollama",
            model: Some("m"),
            api_key: None,
            user: &user,
            images: &[],
            max_tokens: 100,
            extract: Some(false),
        };
        let request = plan(&config, options, &mut d).unwrap();
        let system = estimate_prompt_tokens(&crate::llm::extraction_system(false));
        assert_eq!(
            request.body["options"]["num_ctx"],
            json!(20_000 + system + 100 + 2000)
        );
    }

    #[test]
    fn claude_cli_locks_down_mcp_and_tools_and_blocks_dangerous_flags() {
        let config = Configuration::builtins(crate::llm_config::Environment::new());
        let mut d = Diagnostics::default();
        let req = plan(
            &config,
            CallOptions {
                backend: "claude-cli",
                model: None,
                api_key: None,
                user: "hi",
                images: &[],
                max_tokens: 64,
                extract: Some(true),
            },
            &mut d,
        )
        .unwrap();
        assert!(req.cli_args.contains(&"--strict-mcp-config".into()));
        assert!(req.cli_args.windows(2).any(|w| w == ["--tools", ""]));

        let mut bad_env = crate::llm_config::Environment::new();
        bad_env.insert(
            "GRAPHICLE_CLAUDE_CLI_ARGS".into(),
            "--dangerously-skip-permissions".into(),
        );
        let bad_cfg = Configuration::builtins(bad_env);
        assert!(
            plan(
                &bad_cfg,
                CallOptions {
                    backend: "claude-cli",
                    model: None,
                    api_key: None,
                    user: "hi",
                    images: &[],
                    max_tokens: 64,
                    extract: None,
                },
                &mut d,
            )
            .is_err()
        );
    }
}
