use crate::platform::CanonicalExt;
use crate::{Error, Result, string};
use crate::{
    extension::{Access, McpTool},
    jobs::Worker,
    model,
    store::{Store, repo, rows, s},
};
use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRequestParts, MatchedPath, Path, Query, RawPathParams,
        State,
    },
    http::{HeaderMap, Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const LOCAL_SESSION_TICKET_TTL: Duration = Duration::from_secs(180);
const MAX_LOCAL_SESSIONS: usize = 64;
const MAX_LOCAL_SESSIONS_PER_WORKSPACE: usize = 8;
/// How long a browser stays signed in, by the clock.
const BROWSER_SESSION_TTL: Duration = Duration::from_secs(43_200);
/// Browsers signed in at one time; one more ends the oldest session.
const MAX_BROWSER_SESSIONS: usize = 1024;

#[derive(Clone)]
pub struct LocalSessionEntry {
    created: Instant,
    workspace: String,
    project: Option<String>,
    capability: String,
}

/// What the random number in a browser's session cookie stands for.
struct BrowserSession {
    created: SystemTime,
    capability: String,
}
impl BrowserSession {
    fn open(&self) -> bool {
        // An error is a clock set back since then: the session is new.
        self.created
            .elapsed()
            .map_or(true, |age| age < BROWSER_SESSION_TTL)
    }
}

#[derive(Clone)]
pub struct App {
    pub worker: Worker,
    pub allowed_hosts: Arc<Vec<String>>,
    pub mcp_learning: bool,
    /// Publish the agent's work-state tools (`work_state_write`/`_read`).
    pub mcp_work_state: bool,
    /// The rest of what the MCP server publishes and fixes.
    pub mcp: McpOptions,
    pub public_origin: Option<String>,
    pub local_sessions: Arc<Mutex<HashMap<String, LocalSessionEntry>>>,
    /// The browsers signed in here, by the hash of the number in their
    /// cookie. In memory only: a server that starts anew has none.
    browser_sessions: Arc<Mutex<HashMap<String, BrowserSession>>>,
    /// The secret of a local `serve`: `/health?challenge=`
    /// answers with a proof of it ([`crate::terminal::server_proof`]), so
    /// that `graphicle open` signs in only to the server of its own data
    /// folder, which keeps the secret in `server.json`.
    pub instance_secret: Option<Arc<String>>,
    /// The background jobs this server's own worker runs.
    pub jobs: crate::serve_jobs::ServeJobs,
    /// Where a running `serve` listens; `None` for a router without a socket.
    pub address: Option<SocketAddr>,
}
impl App {
    pub fn new(store: Store, config: model::Config, hosts: Vec<String>) -> Result<Self> {
        Ok(Self {
            worker: Worker::new(store, config)?,
            allowed_hosts: Arc::new(hosts),
            mcp_learning: false,
            mcp_work_state: false,
            mcp: McpOptions::default(),
            public_origin: None,
            local_sessions: Arc::new(Mutex::new(HashMap::new())),
            browser_sessions: Arc::new(Mutex::new(HashMap::new())),
            instance_secret: None,
            jobs: Default::default(),
            address: None,
        })
    }
    pub fn hosted(mut self, origin: &str) -> Result<Self> {
        let parsed = model::checked_url(origin)?;
        if parsed.scheme() != "https"
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(Error::bad(
                "Public origin must be an HTTPS origin without a path or query",
            ));
        }
        let origin = parsed.origin().ascii_serialization();
        let host = origin.strip_prefix("https://").unwrap().to_string();
        Arc::make_mut(&mut self.allowed_hosts).push(host);
        self.public_origin = Some(origin);
        Ok(self)
    }
    /// The names a session cookie may have here, the one this server gives
    /// first. Browsers send a cookie to every port of a host, so a local
    /// server's own name holds its port; an extension's sign-in uses the
    /// name without one.
    fn session_cookie_names(&self) -> Vec<String> {
        let name = session_cookie_name(self.public_origin.is_some());
        match self.address {
            Some(address) if self.public_origin.is_none() => {
                vec![format!("{name}_{}", address.port()), name.into()]
            }
            _ => vec![name.into()],
        }
    }
    /// Sign a browser in: the random number for its cookie, which stands for
    /// `capability` on this server until the session ends.
    fn start_browser_session(&self, capability: String) -> Result<String> {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let number = URL_SAFE_NO_PAD.encode(raw);
        let mut sessions = self
            .browser_sessions
            .lock()
            .map_err(|_| Error::bad("Session lock unavailable"))?;
        sessions.retain(|_, session| session.open());
        if sessions.len() >= MAX_BROWSER_SESSIONS
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, session)| session.created)
                .map(|(hash, _)| hash.clone())
        {
            sessions.remove(&oldest);
        }
        sessions.insert(
            graphicle_memory::text::sha256(number.as_bytes()),
            BrowserSession {
                created: SystemTime::now(),
                capability,
            },
        );
        Ok(number)
    }
    /// What a request's session cookie stands for: the credential of a
    /// browser signed in here, else the cookie's own value, which may be the
    /// session token of an installed extension.
    fn session_credential(&self, headers: &HeaderMap) -> Option<String> {
        let names = self.session_cookie_names();
        let held: Vec<&str> = names
            .iter()
            .filter_map(|name| cookie(headers, name))
            .collect();
        let sessions = self.browser_sessions.lock().ok()?;
        held.iter()
            .find_map(|value| {
                sessions
                    .get(&graphicle_memory::text::sha256(value.as_bytes()))
                    .filter(|session| session.open())
                    .map(|session| session.capability.clone())
            })
            .or_else(|| held.last().map(|value| value.to_string()))
    }
    /// End the sessions whose numbers the request's cookies hold.
    fn end_browser_sessions(&self, headers: &HeaderMap) -> Result<()> {
        let mut sessions = self
            .browser_sessions
            .lock()
            .map_err(|_| Error::bad("Session lock unavailable"))?;
        for name in self.session_cookie_names() {
            if let Some(value) = cookie(headers, &name) {
                sessions.remove(&graphicle_memory::text::sha256(value.as_bytes()));
            }
        }
        Ok(())
    }
    pub fn browser_ticket(&self, session: Value) -> Result<String> {
        let workspace = string(&session, "workspace", 100)?.to_owned();
        let capability = string(&session, "capability", 512)?.to_owned();
        if capability.chars().any(|c| c == ';' || c.is_control()) {
            return Err(Error::denied());
        }
        let project = session
            .get("project")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let ticket = URL_SAFE_NO_PAD.encode(raw);
        let ticket_hash = graphicle_memory::text::sha256(ticket.as_bytes());
        let mut sessions = self
            .local_sessions
            .lock()
            .map_err(|_| Error::bad("Session lock unavailable"))?;
        sessions.retain(|_, entry| entry.created.elapsed() < LOCAL_SESSION_TICKET_TTL);
        let ws_count = sessions
            .values()
            .filter(|entry| entry.workspace == workspace)
            .count();
        if ws_count >= MAX_LOCAL_SESSIONS_PER_WORKSPACE {
            return Err(Error::bad(
                "Too many pending browser sign-in tickets for this workspace",
            ));
        }
        if sessions.len() >= MAX_LOCAL_SESSIONS {
            return Err(Error::bad("Too many pending browser sign-in tickets"));
        }
        sessions.insert(
            ticket_hash,
            LocalSessionEntry {
                created: Instant::now(),
                workspace,
                project,
                capability,
            },
        );
        Ok(ticket)
    }
}
/// One MCP server: what `graphicle mcp` (stdio) or
/// `graphicle serve` (the HTTP route) publishes beside the learning and
/// work-state tools, and the retrieval switches it fixes.
#[derive(Clone, Debug, Default)]
pub struct McpOptions {
    /// `--tools`: the whole server, one half of it (two servers over one
    /// store can then serve the halves separately), or its five essential
    /// tools.
    pub tools: ToolSet,
    /// `--set`: switches of `recall_project` ([`RECALL_SWITCHES`]) fixed by
    /// the server: a request that names one
    /// with another value is refused, the packet's `mechanisms` reports them
    /// under `server_fixed`, and no published schema lists them.
    pub fixed: serde_json::Map<String, Value>,
    /// `graphicle mcp --pull-requests`: publish the engine's pull-request
    /// tools, which run `gh` in the project's folder (stdio only).
    pub pull_requests: bool,
    /// The folder `graphicle mcp` runs in: over stdio a tool's `repo` may
    /// name a synced folder, resolved from here. `None` over HTTP.
    pub cwd: Option<std::path::PathBuf>,
}

/// Which tools a server publishes (`--tools`). The two halves partition the
/// tools: every tool is in exactly one, so two servers over one store, one
/// of each, offer the same tools as one server. The essentials are five of
/// them, set up for an agent that loads tools on demand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolSet {
    /// Both: the one integrated server (the default).
    #[default]
    All,
    /// The code-graph half: every tool that reads the typed code graph
    /// ([`reads_code_graph`]): the graph engine's tools under Graphify's names
    /// (and the resources), the graph-history tools (`graph_episodes`,
    /// `graph_as_of`, `graph_history_stats`, `graph_link`) and an edition's
    /// code-graph tools.
    Graph,
    /// The memory half: the other tools (sources, recall, memory, captured
    /// sessions and work state). `recall_project` still reads the code graph
    /// through its code-graph arm unless the server fixes `graph_retrieval`
    /// off (`--set`).
    Memory,
    /// The five tools an agent needs to find code ([`ESSENTIAL_TOOLS`]), with
    /// descriptions that start with what an agent searches for and carry the
    /// citation details, and short instructions on when to call them: what
    /// `graphicle setup` gives Claude Code, which loads only tool names and
    /// instructions until a tool is searched for. A workspace connection adds
    /// `list_projects`; the server's opt-ins add their tools
    /// ([`OPT_IN_OPERATIONS`]).
    Essentials,
}

/// The tools of [`ToolSet::Essentials`].
pub const ESSENTIAL_TOOLS: [&str; 5] = [
    "query_graph",
    "get_node",
    "get_neighbors",
    "recall_project",
    "read_project_source",
];
/// The operations of the tools a server publishes only when asked, which the
/// essentials keep: `propose_memory` (`--allow-learning`; the other
/// proposal tools need their prepare tools, which the essentials leave out),
/// the work-state tools (`--work-state`) and the pull-request tools
/// (`--pull-requests`).
pub const OPT_IN_OPERATIONS: [&str; 4] = [
    "memory.propose",
    "work_state.write",
    "work_state.read",
    crate::graph_tools::PULL_REQUEST,
];

impl ToolSet {
    /// `all`, `essentials`, `graph` or `memory`.
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "all" => Ok(Self::All),
            "graph" => Ok(Self::Graph),
            "memory" => Ok(Self::Memory),
            "essentials" => Ok(Self::Essentials),
            _ => Err(Error::bad("Use --tools all, essentials, graph or memory")),
        }
    }
    /// The value `--tools` takes for this set.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Graph => "graph",
            Self::Memory => "memory",
            Self::Essentials => "essentials",
        }
    }
    pub fn publishes(self, tool: &McpTool) -> bool {
        match self {
            Self::All => true,
            Self::Graph => reads_code_graph(tool),
            Self::Memory => !reads_code_graph(tool),
            Self::Essentials => {
                ESSENTIAL_TOOLS.contains(&tool.name())
                    || tool.name() == "list_projects"
                    || OPT_IN_OPERATIONS.contains(&tool.operation)
            }
        }
    }
}

/// Whether a tool belongs to the code-graph half of the server
/// ([`ToolSet::Graph`]): its operation is in the `graph.` family (the
/// engine's navigation and pull-request tools, the graph-history tools), or
/// the `impact.` or `overlay.` families an edition serves over the code graph.
pub fn reads_code_graph(tool: &McpTool) -> bool {
    ["graph.", "impact.", "overlay."]
        .iter()
        .any(|family| tool.operation.starts_with(family))
}

/// Parse `--set switch=true|false` values (and `scope=project|workspace`)
/// into fixed switches; only the switches of [`RECALL_SWITCHES`] and
/// [`RECALL_SCOPE`] can be fixed, each at most once. An unknown name is
/// refused, never ignored.
pub fn fixed_switches(values: &[String]) -> Result<serde_json::Map<String, Value>> {
    let mut fixed = serde_json::Map::new();
    for value in values {
        let (name, setting) = value
            .split_once('=')
            .ok_or_else(|| Error::bad("Use --set <switch>=true or false"))?;
        let setting = if name == RECALL_SCOPE {
            match setting {
                "project" | "workspace" => json!(setting),
                _ => return Err(Error::bad("scope is project or workspace")),
            }
        } else if RECALL_SWITCHES.contains(&name) {
            let value = match setting {
                "true" => json!(true),
                "false" => json!(false),
                "auto" => json!("auto"),
                number => number.parse::<u64>().map_or(Value::Null, |n| json!(n)),
            };
            if let Some(refused) = switch_refusal(name, &value) {
                return Err(Error::bad(refused));
            }
            value
        } else {
            return Err(Error::bad(format!(
                "{name} cannot be fixed; the server fixes {} and {RECALL_SCOPE}",
                RECALL_SWITCHES.join(", ")
            )));
        };
        if fixed.insert(name.to_string(), setting).is_some() {
            return Err(Error::bad(format!("{name} is set twice; give it once")));
        }
    }
    Ok(fixed)
}

pub fn router(app: App) -> Router {
    Router::new()
        .merge(crate::product::routes())
        .route("/", get(index))
        .route("/app.js", get(script))
        .route("/theme.js", get(theme_script))
        .route("/settings.js", get(settings_script))
        .route("/extensions.js", get(extensions_script))
        .route("/style.css", get(style))
        .route("/fonts/inter-latin.woff2", get(font_inter))
        .route("/fonts/space-grotesk-latin.woff2", get(font_space_grotesk))
        .route("/health", get(health))
        .route(
            "/api/workspaces",
            post(create_workspace).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/local-session",
            post(local_session).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/local-session/logout",
            post(local_session_logout).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route("/api/workspaces/{workspace}", get(workspace))
        .route(
            "/api/workspaces/{workspace}/browser-session",
            post(browser_session).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/workspaces/{workspace}/repositories", get(projects))
        .route(
            "/api/workspaces/{workspace}/repositories/command",
            post(http_command).layer(DefaultBodyLimit::max(crate::product::command_body_limit())),
        )
        .route(
            "/api/workspaces/{workspace}/repositories/{repository}/graph/project",
            post(graph_project).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/workspaces/{workspace}/repositories/{repository}/graph/episodes",
            get(graph_episodes),
        )
        .route(
            "/api/workspaces/{workspace}/repositories/{repository}/impact",
            post(graph_impact).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route(
            "/api/workspaces/{workspace}/repositories/{repository}/graph/as_of",
            post(graph_as_of).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route(
            "/api/workspaces/{workspace}/graph/link",
            post(graph_link).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/workspaces/{workspace}/repositories/{repository}/graph/cross_edges",
            get(graph_cross_edges),
        )
        .route(
            "/api/workspaces/{workspace}/repositories/{repository}/graph/stats",
            get(graph_stats),
        )
        .route(
            "/api/workspaces/{workspace}/repositories/{repository}/access",
            post(graph_access).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/v1/workspaces/{workspace}/repos/{repo}/impact/report",
            post(impact_report).layer(DefaultBodyLimit::max(
                crate::limits::REQUEST_BYTES + 1024 * 1024,
            )),
        )
        .route(
            "/v1/workspaces/{workspace}/repos/{repo}/coverage",
            post(coverage_upload).layer(DefaultBodyLimit::max(
                crate::limits::REQUEST_BYTES + 1024 * 1024,
            )),
        )
        .route(
            "/v1/workspaces/{workspace}/repos/{repo}/graph/labels",
            post(graph_label).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/workspaces/{workspace}/memory-namespaces/{namespace}/stats",
            get(namespace_stats),
        )
        .route(
            "/api/workspaces/{workspace}/memory-namespaces/{namespace}/export",
            get(namespace_export),
        )
        .route(
            "/api/workspaces/{workspace}/memory-namespaces/{namespace}/import",
            // An archive `export` made may exceed the default body limit
            // below; this limit, nearest the handler, is the one applied.
            post(namespace_import).layer(DefaultBodyLimit::max(
                crate::namespace_owner::IMPORT_BODY_LIMIT,
            )),
        )
        .route(
            "/api/workspaces/{workspace}/memory-namespaces/{namespace}/delete",
            post(namespace_delete).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/workspaces/{workspace}/credentials",
            post(grant).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/workspaces/{workspace}/credentials/{credential}/revoke",
            post(revoke).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/models", get(models))
        .route("/api/workspaces/{workspace}/models", get(workspace_models))
        .route(
            "/api/workspaces/{workspace}/oauth/start",
            post(oauth_start).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/oauth/callback/{provider}", get(oauth_callback))
        .route(
            "/mcp/{workspace}",
            post(mcp_http_workspace).layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        )
        .route(
            "/mcp/{workspace}/{repository}",
            post(mcp_http).layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        )
        .layer(middleware::from_fn(time_limit))
        // Inside the layers below: extension routes keep the
        // request meter and the host, origin and browser-session boundary.
        // A body limit an extension sets on its own route is the one applied.
        .merge(
            crate::extension::installed()
                .routes()
                .layer(middleware::from_fn(long_time_limit))
                .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        )
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            crate::product::meter,
        ))
        .layer(middleware::from_fn_with_state(app.clone(), admission))
        .layer(middleware::from_fn_with_state(app.clone(), boundary))
        .with_state(app)
}
/// A route that names a workspace, before the request meter: an installed
/// extension may refuse it for the request's credential or limit the tokens
/// of its response (`extension::admit`, `Access::Route`). The limit applies
/// to the response of a GET or HEAD route, unless the operation it serves
/// checked its result already (`metering::SizeChecked`). Core installs none,
/// so nothing changes there.
async fn admission(State(app): State<App>, request: Request<Body>, next: Next) -> Response {
    if crate::extension::installed().is_empty() {
        return next.run(request).await;
    }
    let Some(pattern) = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned())
    else {
        return next.run(request).await;
    };
    let (mut parts, body) = request.into_parts();
    let workspace = RawPathParams::from_request_parts(&mut parts, &app)
        .await
        .ok()
        .and_then(|params| {
            params
                .iter()
                .find(|(name, _)| *name == "workspace")
                .map(|(_, value)| value.to_owned())
        });
    let credential = token(&parts.headers).ok().map(str::to_owned);
    let method = parts.method.as_str().to_owned();
    // A read's response only: a write's is never refused once it is saved.
    let reads = matches!(method.as_str(), "GET" | "HEAD");
    let request = Request::from_parts(parts, body);
    let (Some(workspace), Some(credential)) = (workspace, credential) else {
        return next.run(request).await;
    };
    let store = app.worker.store.clone();
    let admitted = crate::product::blocking(move || {
        crate::extension::admit(
            &store,
            &workspace,
            &credential,
            Access::Route {
                method: &method,
                pattern: &pattern,
            },
            None,
        )
    })
    .await;
    let limit = match admitted {
        Ok(admitted) => admitted.max_tokens.filter(|_| reads),
        Err(error) => return error.into_response(),
    };
    let response = next.run(request).await;
    if limit.is_none()
        || !response.status().is_success()
        || response
            .extensions()
            .get::<crate::metering::SizeChecked>()
            .is_some()
    {
        return response;
    }
    let max_bytes = limit
        .map(|tokens| {
            tokens
                .saturating_mul(32)
                .saturating_add(64 * 1024)
                .min(crate::limits::REQUEST_BYTES)
        })
        .unwrap_or(crate::limits::REQUEST_BYTES);
    let (parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, max_bytes).await else {
        return Error::bad("Response unavailable").into_response();
    };
    // Counting a large response is CPU work: off the async executor.
    let checked = crate::product::blocking(move || {
        crate::extension::within_limit(limit, &String::from_utf8_lossy(&bytes))?;
        Ok(bytes)
    })
    .await;
    match checked {
        Ok(bytes) => Response::from_parts(parts, Body::from(bytes)),
        Err(error) => error.into_response(),
    }
}
/// Seconds a request may take: `GRAPHICLE_HTTP_TIMEOUT_SECS` for every route,
/// else five minutes, or an hour for a route whose work grows with the
/// project. The work goes on after the limit, so a client that then tries
/// again starts it twice.
fn time_limit_secs(long: bool, configured: Option<&str>) -> u64 {
    configured
        .and_then(|value| value.parse::<u64>().ok())
        .map(|secs| secs.clamp(10, 3600))
        .unwrap_or(if long { 3600 } else { 300 })
}
/// Whether the core route `pattern` projects, syncs, exports, imports or
/// deletes what a project or namespace holds, or runs any operation.
fn long_route(pattern: &str) -> bool {
    pattern.starts_with("/mcp/")
        || [
            "/command",
            "/commands",
            "/graph/project",
            "/graph/link",
            "/export",
            "/import",
            "/delete",
        ]
        .iter()
        .any(|end| pattern.ends_with(end))
}
async fn time_limit(request: Request<Body>, next: Next) -> Response {
    let long = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|path| long_route(path.as_str()));
    within_time(long, request, next).await
}
/// [`time_limit`] for an extension's routes, whose work the core cannot tell.
async fn long_time_limit(request: Request<Body>, next: Next) -> Response {
    within_time(true, request, next).await
}
async fn within_time(long: bool, request: Request<Body>, next: Next) -> Response {
    let configured = std::env::var("GRAPHICLE_HTTP_TIMEOUT_SECS").ok();
    let limit = Duration::from_secs(time_limit_secs(long, configured.as_deref()));
    tokio::time::timeout(limit, next.run(request))
        .await
        .unwrap_or_else(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                Json(json!({"error":"Request timed out"})),
            )
                .into_response()
        })
}
async fn boundary(State(app): State<App>, mut request: Request<Body>, next: Next) -> Response {
    // This header is internal only; untrusted HTTP clients cannot supply session authority.
    request.headers_mut().remove("x-graphicle-browser-session");
    // A cross-site form post that an installed extension authenticates by
    // itself (a sign-in callback that another site's page posts to) carries
    // no browser session and skips the origin and browser-mutation checks;
    // the host check stays.
    let cross_site = request.method() == axum::http::Method::POST
        && crate::extension::installed().cross_site_post(request.uri().path());
    if !cross_site && let Some(credential) = app.session_credential(request.headers()) {
        let explicit = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|v| !v.is_empty())
            || request
                .headers()
                .get("x-workspace-capability")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| !v.is_empty());
        if !explicit
            && !matches!(
                *request.method(),
                axum::http::Method::GET | axum::http::Method::HEAD
            )
            && request
                .headers()
                .get("x-graphicle-request")
                .is_none_or(|v| v != "1")
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({"error":"Browser mutation requires a same-origin request"})),
            )
                .into_response();
        }
        if !explicit && let Ok(value) = header::HeaderValue::from_str(&credential) {
            request
                .headers_mut()
                .insert("x-graphicle-browser-session", value);
        }
    }
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !app
        .allowed_hosts
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(host))
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Unexpected server host"})),
        )
            .into_response();
    }
    if !cross_site
        && let Some(origin) = request
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        && !app.public_origin.as_ref().map_or_else(
            || {
                origin.eq_ignore_ascii_case(&format!("http://{host}"))
                    || origin.eq_ignore_ascii_case(&format!("https://{host}"))
            },
            |public| {
                origin.eq_ignore_ascii_case(public)
                    && public.eq_ignore_ascii_case(&format!("https://{host}"))
            },
        )
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Cross-origin access denied"})),
        )
            .into_response();
    }
    static IN_FLIGHT: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    let max_concurrent = std::env::var("GRAPHICLE_HTTP_MAX_CONCURRENT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|n| n.clamp(16, 4096))
        .unwrap_or(256);
    let semaphore = IN_FLIGHT.get_or_init(|| tokio::sync::Semaphore::new(max_concurrent));
    // A busy server still tells a health check that it is up.
    let _permit = if request.uri().path() == "/health" {
        None
    } else if let Ok(Ok(permit)) =
        tokio::time::timeout(Duration::from_secs(5), semaphore.acquire()).await
    {
        Some(permit)
    } else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"Server is busy; retry shortly"})),
        )
            .into_response();
    };
    let hosted = app.public_origin.is_some();
    let mut result = model::scope_hosted_mode(hosted, next.run(request)).await;
    let headers = result.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "referrer-policy",
        header::HeaderValue::from_static("no-referrer"),
    );
    headers.insert("content-security-policy",header::HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"));
    result
}
fn session_cookie_name(hosted: bool) -> &'static str {
    if hosted {
        "__Host-graphicle_session"
    } else {
        "graphicle_session"
    }
}
/// The cookie that binds the OAuth sign-ins open in a browser to it, and its
/// attributes. Its path is `/`, so that a second start sees it and keeps its
/// value: the callback of the first one is still accepted.
fn oauth_cookie_spec(public_origin: Option<&str>) -> (&'static str, &'static str) {
    if public_origin.is_some_and(|origin| origin.starts_with("https://")) {
        (
            "__Host-graphicle_oauth",
            "HttpOnly; SameSite=Lax; Path=/; Max-Age=600; Secure",
        )
    } else {
        (
            "graphicle_oauth",
            "HttpOnly; SameSite=Lax; Path=/; Max-Age=600",
        )
    }
}
/// The value of the one cookie named `name`; none when it is absent, empty,
/// longer than 512 bytes or sent more than once.
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let values: Vec<_> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|v| v.trim().split_once('='))
        .map(|(k, v)| (k.trim_matches([' ', '\t']), v.trim_matches([' ', '\t'])))
        .filter(|(k, _)| *k == name)
        .map(|(_, v)| v)
        .collect();
    (values.len() == 1)
        .then(|| values[0])
        .filter(|v| !v.is_empty() && v.len() <= 512)
}
/// The request's credential: `X-Workspace-Capability`, else a bearer token,
/// else the browser session the boundary middleware mapped from its cookie.
pub fn token(headers: &HeaderMap) -> Result<&str> {
    headers
        .get("x-workspace-capability")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
        })
        .or_else(|| {
            headers
                .get("x-graphicle-browser-session")
                .and_then(|v| v.to_str().ok())
        })
        .filter(|v| !v.is_empty() && v.len() <= 512)
        .ok_or_else(Error::denied)
}
async fn index() -> impl IntoResponse {
    (
        [("content-type", "text/html; charset=utf-8")],
        include_str!("../web/index.html"),
    )
}
async fn script() -> impl IntoResponse {
    (
        [("content-type", "text/javascript; charset=utf-8")],
        include_str!("../web/app.js"),
    )
}
/// The colour theme (`web/theme.js`), which every page loads before its
/// stylesheets so the theme is set before the first paint.
async fn theme_script() -> impl IntoResponse {
    (
        [("content-type", "application/javascript; charset=utf-8")],
        include_str!("../web/theme.js"),
    )
}
async fn settings_script() -> impl IntoResponse {
    (
        [("content-type", "application/javascript; charset=utf-8")],
        include_str!("../web/settings.js"),
    )
}
/// The installed extensions' scripts (`Extension::ui_script`); empty in Core.
async fn extensions_script() -> impl IntoResponse {
    (
        [("content-type", "application/javascript; charset=utf-8")],
        crate::extension::installed().ui_script(),
    )
}
async fn style() -> impl IntoResponse {
    (
        [("content-type", "text/css; charset=utf-8")],
        include_str!("../web/style.css"),
    )
}
async fn font_inter() -> impl IntoResponse {
    (
        [("content-type", "font/woff2")],
        include_bytes!("../web/fonts/inter-latin.woff2").as_slice(),
    )
}
async fn font_space_grotesk() -> impl IntoResponse {
    (
        [("content-type", "font/woff2")],
        include_bytes!("../web/fonts/space-grotesk-latin.woff2").as_slice(),
    )
}
async fn health(
    State(app): State<App>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Json<Value> {
    let mut health = json!({"product":"Graphicle","version":env!("CARGO_PKG_VERSION"),"runtime":"rust","status":"ok","hosted":app.public_origin.is_some(),"public_origin":app.public_origin,"self_service_workspace_creation":app.public_origin.is_none()});
    // Only when asked: a proof that this server holds its data folder's
    // secret (the secret itself never leaves the server).
    if let (Some(secret), Some(challenge)) = (&app.instance_secret, query.get("challenge"))
        && !challenge.is_empty()
        && challenge.len() <= 128
    {
        health["proof"] = json!(crate::terminal::server_proof(secret, challenge));
    }
    Json(health)
}
async fn local_session(
    State(app): State<App>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Result<Response> {
    // A browser's command line, with the ticket in its address, can be read
    // by the other accounts of some systems. The ticket stays valid.
    if let (Some(Extension(ConnectInfo(peer))), Some(address)) = (peer, app.address)
        && crate::platform::another_accounts_connection(peer, address)
    {
        return Err(Error::denied());
    }
    let ticket = string(&args, "ticket", 200)?;
    let ticket_hash = graphicle_memory::text::sha256(ticket.as_bytes());
    let entry = {
        let mut pending = app.local_sessions.lock().map_err(|_| Error::denied())?;
        pending.retain(|_, item| item.created.elapsed() < LOCAL_SESSION_TICKET_TTL);
        pending.remove(&ticket_hash).ok_or_else(Error::denied)?
    };
    let store = app.worker.store.clone();
    let workspace = entry.workspace.clone();
    let capability = entry.capability.clone();
    crate::product::blocking(move || store.workspace(&workspace, &capability).map(|_| ())).await?;
    // The new cookie takes the place of the one this browser held.
    app.end_browser_sessions(&headers)?;
    let number = app.start_browser_session(entry.capability)?;
    let names = app.session_cookie_names();
    let name = &names[0];
    let secure = if app.public_origin.is_some() {
        "; Secure"
    } else {
        ""
    };
    let set_cookie = format!(
        "{name}={number}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{secure}",
        BROWSER_SESSION_TTL.as_secs()
    );
    let mut response = Json(json!({
        "workspace": entry.workspace,
        "project": entry.project
    }))
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        header::HeaderValue::from_str(&set_cookie).map_err(|_| Error::denied())?,
    );
    Ok(response)
}
async fn local_session_logout(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    if headers.get("x-graphicle-request").is_none_or(|v| v != "1") {
        return Err(Error::denied());
    }
    app.end_browser_sessions(&headers)?;
    let secure = if app.public_origin.is_some() {
        "; Secure"
    } else {
        ""
    };
    let mut response = Json(json!({"signed_out": true})).into_response();
    for name in app.session_cookie_names() {
        let set_cookie = format!("{name}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{secure}");
        response.headers_mut().append(
            header::SET_COOKIE,
            header::HeaderValue::from_str(&set_cookie).map_err(|_| Error::denied())?,
        );
    }
    Ok(response)
}
async fn browser_session(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Result<Json<Value>> {
    let capability = token(&headers)?.to_owned();
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let store = app.worker.store.clone();
    let w = workspace.clone();
    let c = capability.clone();
    let p = project.clone();
    crate::product::blocking(move || {
        store.workspace(&w, &c)?;
        if let Some(project) = p.as_deref() {
            let projects = store.projects(&w, &c)?;
            if !projects
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| s(row, "id") == project))
            {
                return Err(Error::denied());
            }
        }
        Ok(())
    })
    .await?;
    let ticket = app
        .browser_ticket(json!({"workspace":workspace,"capability":capability,"project":project}))?;
    Ok(Json(json!({"ticket":ticket,"expires_in_seconds":180})))
}
async fn models(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>> {
    if app.public_origin.is_some() {
        let cap = token(&headers)?.to_owned();
        let store = app.worker.store.clone();
        let active = crate::product::blocking(move || store.verify_any_credential(&cap)).await?;
        if !active {
            return Err(Error::denied());
        }
        let mut status = app.worker.config.status();
        if let Some(items) = status.get_mut("models").and_then(Value::as_array_mut) {
            for item in items {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("credentials_available");
                }
            }
        }
        return Ok(Json(status));
    }
    Ok(Json(app.worker.config.status()))
}
async fn workspace_models(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || {
            crate::settings::status(&app.worker.store, &workspace, &cap, &app.worker.config)
        })
        .await?,
    ))
}
/// The header that carries the secret of this server's record in its data
/// folder ([`crate::terminal::record_server`]).
pub const INSTANCE_HEADER: &str = "x-graphicle-instance";
/// What a request for a workspace without a proof is answered with.
const CREATION_NEEDS_OWNER: &str = "Only somebody who owns a workspace here can create another one. New here? Run `graphicle open` in a terminal: it creates your workspace and signs you in";
/// Whether a request comes from somebody who already runs a workspace of this
/// local server: it holds the owner key of the workspace `owner_of`, or the
/// secret that only the data folder's owner can read. Every account of the
/// computer reaches a local server, so the address alone proves nothing.
async fn owns_a_workspace(app: &App, headers: &HeaderMap, args: &Value) -> bool {
    use subtle::ConstantTimeEq;
    if let (Some(secret), Some(given)) = (&app.instance_secret, headers.get(INSTANCE_HEADER)) {
        return bool::from(secret.as_bytes().ct_eq(given.as_bytes()));
    }
    let (Some(workspace), Ok(key)) = (args["owner_of"].as_str(), token(headers)) else {
        return false;
    };
    let store = app.worker.store.clone();
    let workspace = workspace.to_owned();
    let key = key.to_owned();
    let hosted = app.public_origin.is_some();
    crate::product::blocking(move || {
        model::with_hosted_mode(hosted, || {
            Ok(store
                .workspace(&workspace, &key)
                .is_ok_and(|found| found["credential_role"] == "owner"))
        })
    })
    .await
    .unwrap_or(false)
}
async fn create_workspace(
    State(app): State<App>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Result<Json<Value>> {
    if app.public_origin.is_some() {
        return Err(Error::bad(
            "This server uses administrator-created workspaces. Ask your workspace owner for access.",
        ));
    }
    if !owns_a_workspace(&app, &headers, &args).await {
        return Err(Error {
            message: CREATION_NEEDS_OWNER.into(),
            ..Error::denied()
        });
    }
    let name = string(&args, "name", 100)?.to_owned();
    let hosted = app.public_origin.is_some();
    Ok(Json(
        crate::product::blocking(move || {
            model::with_hosted_mode(hosted, || app.worker.store.create_workspace(&name))
        })
        .await?,
    ))
}
async fn workspace(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || {
            let mut value = app.worker.store.workspace(&workspace, &cap)?;
            // A local app's MCP snippet passes `--data-dir` when this
            // store is not in the platform's default folder. Only the owner sees the
            // store's path, and a hosted service never shows its folders.
            if app.public_origin.is_none()
                && value["credential_role"] == "owner"
                && let Ok(directory) = app.worker.store.directory.canonical()
                && crate::local::default_data_dir().canonical().ok() != Some(directory.clone())
            {
                value["local_mcp"] = json!({"data_dir": directory});
            }
            Ok(value)
        })
        .await?,
    ))
}
async fn projects(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || app.worker.store.projects(&workspace, &cap)).await?,
    ))
}
async fn grant(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || app.worker.store.grant(&workspace, &cap, &args)).await?,
    ))
}
async fn namespace_stats(
    State(app): State<App>,
    Path((workspace, namespace)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || {
            app.worker
                .store
                .namespace_stats(&workspace, &cap, &namespace)
        })
        .await?,
    ))
}
async fn namespace_export(
    State(app): State<App>,
    Path((workspace, namespace)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || {
            app.worker
                .store
                .namespace_export(&workspace, &cap, &namespace)
        })
        .await?,
    ))
}
async fn namespace_import(
    State(app): State<App>,
    Path((workspace, namespace)): Path<(String, String)>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || {
            app.worker
                .store
                .namespace_import(&workspace, &cap, &namespace, &args)
        })
        .await?,
    ))
}
async fn namespace_delete(
    State(app): State<App>,
    Path((workspace, namespace)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || {
            app.worker
                .store
                .namespace_delete(&workspace, &cap, &namespace)
        })
        .await?,
    ))
}
async fn revoke(
    State(app): State<App>,
    Path((workspace, credential)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || app.worker.store.revoke(&workspace, &cap, &credential))
            .await?,
    ))
}
async fn graph_project(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let token = token(&headers)?.to_string();
    let store = app.worker.store.clone();
    let hosted = app.public_origin.is_some();
    // Extraction is CPU-bound; keep it off the async executor like document.import.
    tokio::task::spawn_blocking(move || {
        model::with_hosted_mode(hosted, || {
            store.graph_project(&workspace, &token, &repository)
        })
    })
    .await
    .map(|result| result.map(Json))
    .map_err(|_| Error::bad("Graph projection interrupted"))?
}
async fn graph_episodes(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let store = &app.worker.store;
    let reader = store.clone();
    let run = async {
        let cap = token(&headers)?.to_owned();
        let (w, r) = (workspace.clone(), repository.clone());
        crate::product::blocking(move || reader.graph_episodes(&w, &cap, &r)).await
    };
    crate::metering::serve_route(
        store,
        &headers,
        &workspace,
        &repository,
        "graph.episodes",
        run,
    )
    .await
}
/// `graph.impact`: base-versus-head impact between two graph episodes.
async fn graph_impact(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    overridable(
        app,
        &headers,
        (workspace, repository),
        "graph.impact",
        args,
        "Impact analysis interrupted",
    )
    .await
}
async fn graph_link(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (store, link) = (&app.worker.store, app.worker.store.clone());
    let hosted = app.public_origin.is_some();
    let run = async {
        let (token, workspace) = (token(&headers)?.to_string(), workspace.clone());
        tokio::task::spawn_blocking(move || {
            model::with_hosted_mode(hosted, || link.graph_link(&workspace, &token))
        })
        .await
        .map_err(|_| Error::bad("Cross-repository linking interrupted"))?
    };
    // Workspace-wide: admitted as a metered operation, and not counted.
    crate::metering::serve_route(store, &headers, &workspace, "", "graph.link", run).await
}
async fn graph_cross_edges(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let store = &app.worker.store;
    let reader = store.clone();
    let run = async {
        let cap = token(&headers)?.to_owned();
        let (w, r) = (workspace.clone(), repository.clone());
        crate::product::blocking(move || reader.graph_cross_edges(&w, &cap, &r)).await
    };
    crate::metering::serve_route(
        store,
        &headers,
        &workspace,
        &repository,
        "graph.cross_edges",
        run,
    )
    .await
}
async fn graph_stats(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let store = &app.worker.store;
    let reader = store.clone();
    let run = async {
        let cap = token(&headers)?.to_owned();
        let (w, r) = (workspace.clone(), repository.clone());
        crate::product::blocking(move || reader.graph_stats(&w, &cap, &r)).await
    };
    crate::metering::serve_route(store, &headers, &workspace, &repository, "graph.stats", run).await
}
async fn graph_access(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
    Json(mut args): Json<Value>,
) -> Result<Json<Value>> {
    let cap = token(&headers)?.to_owned();
    args["repository_id"] = json!(repository);
    Ok(Json(
        crate::product::blocking(move || app.worker.store.graph_access(&workspace, &cap, &args))
            .await?,
    ))
}
async fn graph_as_of(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    let (store, reader) = (&app.worker.store, app.worker.store.clone());
    let hosted = app.public_origin.is_some();
    let run = async {
        let token = token(&headers)?.to_string();
        let (workspace, repository) = (workspace.clone(), repository.clone());
        tokio::task::spawn_blocking(move || {
            model::with_hosted_mode(hosted, || {
                reader.graph_as_of(&workspace, &token, &repository, &args)
            })
        })
        .await
        .map_err(|_| Error::bad("Episode reconstruction interrupted"))?
    };
    crate::metering::serve_route(store, &headers, &workspace, &repository, "graph.as_of", run).await
}
/// `impact.report`: the PR change-impact report.
async fn impact_report(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    overridable(
        app,
        &headers,
        (workspace, repository),
        "impact.report",
        args,
        "Impact report interrupted",
    )
    .await
}
/// `coverage.upload`: store an execution-coverage run.
async fn coverage_upload(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    overridable(
        app,
        &headers,
        (workspace, repository),
        "coverage.upload",
        args,
        "Coverage upload interrupted",
    )
    .await
}
/// A repository route for an overridable operation
/// (`extension::OVERRIDABLE_OPERATIONS`), run through [`command`]: an installed
/// extension serves it, and without one it answers 501 after authorization.
/// The repository comes from the path. The work can be CPU-bound (projecting
/// the head set first, parsing large coverage runs), so it runs off the
/// executor. It is admitted, size-checked and counted as through the command
/// routes (`crate::metering::admit`).
async fn overridable(
    app: App,
    headers: &HeaderMap,
    (workspace, repository): (String, String),
    operation: &'static str,
    mut args: Value,
    interrupted: &'static str,
) -> Response {
    let token = match token(headers) {
        Ok(token) => token.to_string(),
        Err(error) => return error.into_response(),
    };
    if let Some(map) = args.as_object_mut() {
        map.insert("repository_id".into(), json!(repository));
    }
    let store = app.worker.store.clone();
    let mut admission =
        match crate::metering::admit_request(&store, &workspace, &token, headers, operation, &args)
            .await
        {
            Ok(admission) => admission,
            Err(error) => return crate::metering::refusal(error),
        };
    let args = admission.take_arguments().unwrap_or(args);
    let hosted = app.public_origin.is_some();
    let result = tokio::task::spawn_blocking(move || {
        model::with_hosted_mode(hosted, || {
            dispatch(&app, &workspace, &token, operation, &args)
        })
    })
    .await
    .map_err(|_| Error::bad(interrupted))
    .and_then(|result| result);
    let served = match result {
        Ok(value) => crate::metering::served(&store, admission, value).await,
        Err(error) => Err(error),
    };
    match served {
        Ok(value) => {
            let mut response = Json(value).into_response();
            response
                .extensions_mut()
                .insert(crate::metering::SizeChecked);
            response
        }
        Err(error) => error.into_response(),
    }
}
async fn graph_label(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Result<Json<Value>> {
    if !args.is_object() {
        return Err(Error::bad("Label arguments must be an object"));
    }
    let cap = token(&headers)?.to_owned();
    let label = string(&args, "label", 128)?.to_owned();
    let episode = string(&args, "episode", 128)?.to_owned();
    Ok(Json(
        crate::product::blocking(move || {
            app.worker
                .store
                .graph_label(&workspace, &cap, &repository, &label, &episode)
        })
        .await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    operation: String,
    #[serde(default)]
    arguments: Value,
}
async fn http_command(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Command>,
) -> Result<Response> {
    let capability = token(&headers)?;
    // The one admission (`crate::metering::admit`): an installed extension
    // authorizes the operation, then a metered one's quota; it runs; then a
    // read's result is size-checked and a metered result counted.
    let mut admission = match crate::metering::admit_request(
        &app.worker.store,
        &workspace,
        capability,
        &headers,
        &body.operation,
        &body.arguments,
    )
    .await
    {
        Ok(admission) => admission,
        Err(error) => return Ok(crate::metering::refusal(error)),
    };
    let narrowed = admission.take_arguments();
    let value = dispatch_async(
        &app,
        &workspace,
        capability,
        &body.operation,
        narrowed.as_ref().unwrap_or(&body.arguments),
    )
    .await?;
    Ok(Json(crate::metering::served(&app.worker.store, admission, value).await?).into_response())
}
/// Run one operation for `capability`, as `graphicle call` and the SDKs do:
/// an installed extension authorizes it (`Access::Operation`) and may narrow
/// its arguments, and a read's result must fit the credential's per-call cap
/// (`crate::metering::admit`). The command routes, MCP and the routes that
/// serve an operation also ask for its quota and count it.
pub async fn command_async(
    app: &App,
    workspace: &str,
    capability: &str,
    operation: &str,
    args: &Value,
) -> Result<Value> {
    let hosted = app.public_origin.is_some();
    model::scope_hosted_mode(hosted, async {
        let mut admission = model::with_hosted_mode(hosted, || {
            operation_admission(app, workspace, capability, operation, args)
        })?;
        let narrowed = admission.take_arguments();
        let result = dispatch_async(
            app,
            workspace,
            capability,
            operation,
            narrowed.as_ref().unwrap_or(args),
        )
        .await?;
        crate::metering::served(&app.worker.store, admission, result).await
    })
    .await
}
/// The admission of `command` and `command_async`: authorized, never asked
/// for a quota or counted here (the local command line counts what it
/// prints, `metering::served_locally`), and size-checked when it is a read.
fn operation_admission(
    app: &App,
    workspace: &str,
    capability: &str,
    operation: &str,
    args: &Value,
) -> Result<crate::metering::Admission> {
    crate::metering::admit(
        &app.worker.store,
        capability,
        crate::metering::Ask {
            access: Access::Operation(operation),
            arguments: Some(args),
            call: crate::metering::Call {
                workspace: workspace.into(),
                repository: String::new(),
                credential: String::new(),
                session: String::new(),
                channel: crate::metering::Channel::Cli,
                kind: operation.into(),
            },
            metered: false,
            read: crate::metering::meter(operation) == Some(crate::metering::Meter::Read),
        },
    )
}
pub(crate) async fn dispatch_async(
    app: &App,
    workspace: &str,
    capability: &str,
    operation: &str,
    args: &Value,
) -> Result<Value> {
    // An extension operation without an async form runs through `dispatch`
    // on a blocking thread (the fallback arm below).
    if let Some(run) = crate::extension::installed()
        .operation(operation)
        .and_then(|extension| extension.command_async(app, workspace, capability, operation, args))
    {
        return run.await;
    }
    match operation {
        "document.import" => {
            let store = app.worker.store.clone();
            let workspace = workspace.to_string();
            let capability = capability.to_string();
            let args = args.clone();
            let hosted = app.public_origin.is_some();
            tokio::task::spawn_blocking(move || {
                model::with_hosted_mode(hosted, || {
                    store.import_binary(&workspace, &capability, &args)
                })
            })
            .await
            .map_err(|_| Error::bad("Document converter interrupted"))?
        }
        "oauth.refresh" => {
            crate::oauth::refresh(
                &app.worker.store,
                &app.worker.client,
                workspace,
                capability,
                string(args, "account_id", 100)?,
            )
            .await
        }
        "oauth.resources" => {
            crate::oauth::resources(
                &app.worker.store,
                &app.worker.client,
                workspace,
                capability,
                args,
            )
            .await
        }
        "graph.neo4j.publish" | "graph.neo4j.search" => {
            crate::graph::neo4j(
                &app.worker.store,
                &app.worker.client,
                workspace,
                capability,
                args,
                operation == "graph.neo4j.publish",
            )
            .await
        }
        "vector.publish" => {
            crate::vector::publish(
                &app.worker.store,
                &app.worker.client,
                workspace,
                capability,
                args,
            )
            .await
        }
        _ => {
            // SQLite, graph traversal and optional CPU inference are
            // synchronous. They must not occupy an async HTTP worker.
            let hosted = app.public_origin.is_some();
            let app = app.clone();
            let workspace = workspace.to_owned();
            let capability = capability.to_owned();
            let operation = operation.to_owned();
            let args = args.clone();
            tokio::task::spawn_blocking(move || {
                model::with_hosted_mode(hosted, || {
                    dispatch(&app, &workspace, &capability, &operation, &args)
                })
            })
            .await
            .map_err(|_| Error::bad("Command interrupted"))?
        }
    }
}
async fn oauth_start(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Result<Response> {
    let provider = string(&args, "provider", 20)?.to_owned();
    let cap = token(&headers)?.to_owned();
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(Error::denied)?;
    let origin = app
        .public_origin
        .clone()
        .unwrap_or_else(|| format!("http://{host}"));
    let redirect = format!("{origin}/oauth/callback/{provider}");
    let (cookie_name, cookie_attrs) = oauth_cookie_spec(app.public_origin.as_deref());
    let nonce = cookie(&headers, cookie_name)
        .filter(|open| {
            URL_SAFE_NO_PAD
                .decode(open)
                .is_ok_and(|raw| raw.len() == 32)
        })
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let mut raw = [0u8; 32];
            OsRng.fill_bytes(&mut raw);
            URL_SAFE_NO_PAD.encode(raw)
        });
    let initiator_hash = graphicle_memory::text::sha256(nonce.as_bytes());
    let payload = crate::product::blocking(move || {
        crate::oauth::start_with_initiator(
            &app.worker.store,
            &workspace,
            &cap,
            &provider,
            &redirect,
            Some(&initiator_hash),
        )
    })
    .await?;
    let mut response = Json(payload).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        header::HeaderValue::from_str(&format!("{cookie_name}={nonce}; {cookie_attrs}"))
            .map_err(|_| Error::denied())?,
    );
    Ok(response)
}
async fn oauth_callback(
    State(app): State<App>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    Query(args): Query<std::collections::BTreeMap<String, String>>,
) -> Result<Response> {
    if args.contains_key("error") {
        return Err(Error::bad("Provider declined account connection"));
    }
    let (cookie_name, _) = oauth_cookie_spec(app.public_origin.as_deref());
    let nonce = cookie(&headers, cookie_name).ok_or_else(Error::denied)?;
    let initiator_hash = graphicle_memory::text::sha256(nonce.as_bytes());
    crate::oauth::callback_with_initiator(
        &app.worker.store,
        &app.worker.client,
        &provider,
        args.get("state").map(String::as_str).unwrap_or(""),
        args.get("code").map(String::as_str).unwrap_or(""),
        Some(&initiator_hash),
    )
    .await?;
    // The cookie stays until it expires: another sign-in may still be open. Each
    // connection request is used once all the same.
    Ok((
        [("content-type", "text/html; charset=utf-8")],
        "<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>Account connected — Graphicle</title><h1>Account connected</h1><p>Your credential is encrypted in this workspace.</p><p><a href=/>Return to Graphicle</a></p></html>",
    )
        .into_response())
}
/// Every operation `command` and `command_async` serve themselves. An
/// extension may not claim one of these, except the overridable ones
/// (`extension::OVERRIDABLE_OPERATIONS`); a test keeps the list in step with
/// the match arms below.
pub const CORE_OPERATIONS: &[&str] = &[
    "build.info",
    "claim.history",
    "connector.add",
    "connector.delete",
    "connector.import",
    "connector.list",
    "connector.observe",
    "connector.schedule",
    "connector.sharing",
    "connector.state",
    "context",
    "conversation.delete",
    "conversation.store",
    "coverage.upload",
    "credential.list",
    "credential.remove",
    "credential.store",
    "deletion.receipts",
    "deletion.state",
    "deletion.verify",
    "document.import",
    "document.original",
    "document.versions",
    "evidence.read",
    "files",
    "graph.access",
    "graph.as_of",
    "graph.cross_edges",
    "graph.doc_links",
    "graph.episodes",
    "graph.impact",
    "graph.link",
    "graph.map",
    "graph.navigate",
    "graph.neo4j.configure",
    "graph.neo4j.publish",
    "graph.neo4j.search",
    "graph.project",
    "graph.query",
    "graph.source",
    "graph.stats",
    "history",
    "impact.report",
    "interpretation.prepare",
    "interpretation.propose",
    "learning.confirm",
    "learning.refresh.prepare",
    "learning.refresh.propose",
    "learning.relink",
    "learning.review",
    "memories",
    "memory.delete",
    "memory.export",
    "memory.history",
    "memory.import",
    "memory.import_pack",
    "memory.propose",
    "memory.search",
    "memory.state",
    "memory.template",
    "model.configure",
    "model.status",
    "note",
    "oauth.configure",
    "oauth.disconnect",
    "oauth.refresh",
    "oauth.resources",
    "oauth.status",
    "observer.context",
    "observer.status",
    "pack",
    "project.delete",
    "project.list",
    "projection.retry",
    "projection.status",
    "read",
    "register",
    "retention.apply",
    "retention.preview",
    "runtime.status",
    "session.commits",
    "session.forget",
    "session.timeline",
    "source.forget",
    "status",
    "storage.prune",
    "sync.abort",
    "sync.commit",
    "sync.prepare",
    "sync.upload",
    "vector.configure",
    "vector.publish",
    "work_state.read",
    "work_state.write",
    "worker.configure",
    "workflow.cancel",
    "workflow.enqueue",
    "workflow.retry",
    "workflow.status",
    "workspace.members",
];
pub fn command(
    app: &App,
    workspace: &str,
    capability: &str,
    operation: &str,
    args: &Value,
) -> Result<Value> {
    if !args.is_object() {
        return Err(Error::bad("Command arguments must be an object"));
    }
    model::with_hosted_mode(app.public_origin.is_some(), || {
        // As `command_async`: authorized, run, and a read's result size-checked.
        let mut admission = operation_admission(app, workspace, capability, operation, args)?;
        let narrowed = admission.take_arguments();
        let result = dispatch(
            app,
            workspace,
            capability,
            operation,
            narrowed.as_ref().unwrap_or(args),
        )?;
        admission.serve_value(&app.worker.store, &result)?;
        Ok(result)
    })
}
/// Run one operation, once it was admitted (`command`, `command_async`, the
/// command routes and MCP `tools/call`, through `crate::metering::admit`).
pub(crate) fn dispatch(
    app: &App,
    workspace: &str,
    capability: &str,
    operation: &str,
    args: &Value,
) -> Result<Value> {
    if !args.is_object() {
        return Err(Error::bad("Command arguments must be an object"));
    }
    if let Some(extension) = crate::extension::installed().operation(operation) {
        return extension.command(app, workspace, capability, operation, args);
    }
    let store = &app.worker.store;
    match operation {
        "build.info" => {
            store.workspace(workspace, capability)?;
            Ok(crate::core_capabilities::capabilities())
        }
        "register" => store.register(workspace, capability, args),
        "status" | "runtime.status" => store.project_status(workspace, capability, args),
        "sync.prepare" => store.sync_prepare(workspace, capability, args),
        "sync.upload" => store.sync_upload(workspace, capability, args),
        "sync.commit" => store.sync_commit(workspace, capability, args),
        "read" | "evidence.read" => {
            let mut arguments = args.clone();
            if let Some(id) = args.get("evidence_id") {
                arguments["source_id"] = id.clone();
            }
            if let Some(hash) = args.get("expected_sha256") {
                arguments["sha256"] = hash.clone();
            }
            store.read_project_source(workspace, capability, &arguments)
        }
        "context" => {
            // An unsupported option is refused before any profile it names is
            // resolved (see crate::archived).
            crate::archived::check(crate::archived::Surface::Context, args)?;
            if args.get("local_embedding_profile").is_none_or(Value::is_null)
                && args.get("local_reranker_profile").is_none_or(Value::is_null) {
                store.project_context(workspace, capability, args)
            } else {
                let configuration=crate::settings::configuration(store,workspace,&app.worker.config)?;
                let selected=|field:&str|->Result<Option<&crate::model::Profile>> {
                    if args.get(field).is_none_or(Value::is_null) { Ok(None) }
                    else { configuration.profile(Some(crate::string(args,field,100)?)).map(|(_,p)|Some(p)) }
                };
                store.project_context_local(workspace,capability,args,
                    selected("local_embedding_profile")?,selected("local_reranker_profile")?)
            }
        },
        "note" => store.note(workspace, capability, args),
        // A tokenizer is a local file: the command line names one, a call
        // over HTTP or MCP counts by estimate.
        "pack" => {
            let mut args = args.clone();
            if let Some(fields) = args.as_object_mut() {
                fields.remove("tokenizer");
            }
            store.project_pack(workspace, capability, &args)
        }
        "memory.search" => store.memory_search(workspace, capability, args),
        "learning.refresh.prepare" => store.refresh_context(workspace, capability, args),
        "learning.confirm" => store.confirm_memory(workspace, capability, args),
        "learning.relink" => store.relink_memories(workspace, capability, args),
        "learning.review" => store.review_memory(workspace, capability, args),
        "claim.history" => store.claim_history(workspace, capability, args),
        "workflow.enqueue" => store.enqueue(workspace, capability, args, &app.worker.config),
        "workflow.status" => store
            .job_status(workspace, capability, args)
            .map(|status| app.jobs.explain(status)),
        // Change impact and execution coverage, which an installed
        // extension serves (above); without one: 501 after authorization.
        "impact.report" | "coverage.upload" | "graph.impact" => {
            crate::core_capabilities::not_included(
                store,
                workspace,
                capability,
                crate::string(args, "repository_id", 100)?,
            )
        }
        "graph.source" => store.graph_source(workspace, capability, args),
        "graph.project" => store.graph_project(workspace, capability, string(args, "repository_id", 100)?),
        "graph.episodes" => {
            store.episode_listing(workspace, capability, crate::string(args, "repository_id", 100)?)
        }
        "graph.as_of" => {
            store.graph_as_of(workspace, capability, crate::string(args, "repository_id", 100)?, args)
        }
        "graph.link" => store.graph_link(workspace, capability),
        // The projects the caller may read, the imports between them and
        // what each holds.
        "graph.map" => store.workspace_map(workspace, capability, args),
        // Documents' mention links to code, read
        // as the caller may read them now.
        "graph.doc_links" => crate::doc_links::read(store, workspace, capability, args),
        "graph.access" => store.graph_access(workspace, capability, args),
        "graph.cross_edges" => {
            store.graph_cross_edges(workspace, capability, crate::string(args, "repository_id", 100)?)
        }
        "graph.stats" => {
            store.graph_stats(workspace, capability, crate::string(args, "repository_id", 100)?)
        }
        // The engine's navigation tools on a recorded episode.
        "graph.navigate" => crate::graph_tools::call(store, workspace, capability, args),
        "retention.preview" => store.retention_preview(workspace, capability, args),
        // Captured agent sessions (connector documents): browse and forget.
        "session.commits" => store.session_commits(workspace, capability, args),
        "session.timeline" => store.session_timeline(workspace, capability, args),
        "session.forget" => store.forget_session(workspace, capability, args),
        "work_state.write" => store.work_state_write(workspace, capability, args),
        "work_state.read" => store.work_state_read(workspace, capability, args),
        "workflow.cancel" => store.cancel_job(workspace, capability, args),
        "workflow.retry" => store.retry_job(workspace, capability, args, &app.worker.config),
        "observer.status" => store.authorized_read(workspace, capability, "read", |db, p| {
            let repo = crate::store::repo(db, p, crate::string(args, "repository_id", 100)?)?;
            let documents = crate::memory::documents(db, &repo, p)?;
            crate::observer::status(db, crate::store::s(&repo, "id"), &documents, args)
        }),
        "observer.context" => {
            // Optional local embedding profile for the ranked view, resolved
            // as `context` resolves `local_embedding_profile`.
            let embedding = if args.get("local_embedding_profile").is_none_or(Value::is_null) {
                None
            } else {
                let configuration = crate::settings::configuration(store, workspace, &app.worker.config)?;
                let (_, profile) = configuration.profile(Some(crate::string(args, "local_embedding_profile", 100)?))?;
                if profile.protocol != "local_onnx" {
                    return Err(crate::Error::bad("Local retrieval requires local_onnx profiles"));
                }
                Some(profile.clone())
            };
            store.authorized_read(workspace, capability, "read", |db, p| {
                let repo = crate::store::repo(db, p, crate::string(args, "repository_id", 100)?)?;
                let documents = crate::memory::documents(db, &repo, p)?;
                crate::observer::context_with(db, crate::store::s(&repo, "id"), &documents, args, embedding.as_ref())
            })
        }
        "deletion.verify" => crate::deletion::verify(store, workspace, capability, args),
        "deletion.receipts" => crate::deletion::list(store, workspace, capability),
        "deletion.state" => crate::deletion::state_api(store, workspace, capability, args),
        "connector.add" => {
            crate::connectors::check_new(args)?;
            store.connector_add(workspace, capability, args)
        }
        "connector.list" => store.connector_list(workspace, capability, args),
        "document.versions" => store.document_versions(workspace, capability, args),
        "connector.sharing" => store.connector_sharing(workspace, capability, args),
        "connector.import" => store.import_documents(workspace, capability, args).map(|mut imported| {
            // A connector with an observe policy may now be over its threshold.
            if let Some(decision) = store
                .auto_observe(&app.worker.config, args["connector_id"].as_str())
                .ok()
                .and_then(|d| d.into_iter().next())
            {
                imported["observe"] = decision;
            }
            imported
        }),
        "connector.observe" => store.connector_observe(workspace, capability, args),
        "document.import" => store.import_binary(workspace, capability, args),
        "document.original" => store.original_document(workspace, capability, args),
        "credential.store" => store.put_credential(workspace, capability, args),
        "model.configure" => {
            // A folder of the server, which its operator chooses.
            let folder = &args["profile"]["base_url"];
            if app.public_origin.is_some()
                && args["profile"]["protocol"] == "local_onnx"
                && !app.worker.config.models.values().any(|profile| {
                    profile.protocol == "local_onnx" && *folder == json!(profile.base_url)
                })
            {
                return Err(crate::Error::bad(
                    "On a server with a public address, a local model's folder is one that the server's own configuration file names",
                ));
            }
            crate::settings::configure_with_hosted(
                store,
                workspace,
                capability,
                &app.worker.config,
                args,
                app.public_origin.is_some(),
            )
        }
        "model.status" => crate::settings::status(store, workspace, capability, &app.worker.config),
        "project.list" => store.project_list(workspace, capability, args),
        "projection.status" => crate::projection::status(store,workspace,capability),
        "projection.retry" => crate::projection::retry(store,workspace,capability,args),
        "workspace.members" => store.authorized_read(workspace,capability,"admin",|db,_|Ok(json!({"members":crate::store::rows(db,"SELECT id,label,role,created_at,expires_at,revoked_at FROM credentials WHERE workspace_id=? ORDER BY created_at",[workspace])?}))),
        "credential.list" => store.list_credentials(workspace, capability),
        "credential.remove" => store.remove_credential(workspace, capability, args),
        "oauth.configure" => crate::oauth::configure_with_hosted(
            store,
            workspace,
            capability,
            args,
            app.public_origin.is_some(),
        ),
        "graph.query" => crate::graph::read(store, workspace, capability, args),
        "graph.neo4j.configure" => {
            crate::graph::configure_neo4j(store, workspace, capability, args)
        }
        "worker.configure" => crate::distributed::configure(store, workspace, capability, args),
        "vector.configure" => crate::vector::configure(store, workspace, capability, args),
        "oauth.status" => crate::oauth::status(store, workspace, capability),
        "oauth.disconnect" => crate::oauth::disconnect(
            store,
            workspace,
            capability,
            string(args, "account_id", 100)?,
        ),
        "connector.schedule" => store.connector_schedule(workspace, capability, args),
        "conversation.store" => store.conversation_store(workspace, capability, args),
        "conversation.delete" => store.conversation_delete(workspace, capability, args),
        "connector.state" | "connector.delete" | "source.forget" | "project.delete"
        | "storage.prune" | "retention.apply" => store.maintain(workspace, capability, operation, args),
        "files" | "memories" | "memory.history" | "memory.export" | "memory.template"
        | "history" => {
            store.project_read(workspace, capability, operation, args)
        }
        "sync.abort"
        | "memory.state"
        | "memory.delete"
        | "memory.import"
        | "memory.import_pack"
        | "memory.propose"
        | "learning.refresh.propose" => {
            store.project_mutate(workspace, capability, operation, args)
        }
        "interpretation.prepare" => store.interpretation(workspace, capability, args, false),
        "interpretation.propose" => store.interpretation(workspace, capability, args, true),
        _ => Err(Error::bad("Unsupported native project operation")),
    }
}
/// An MCP tool contract: an object input schema that admits no other
/// properties, and read-only or write annotations.
pub fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    write: bool,
) -> Value {
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        "annotations":{"readOnlyHint":!write,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}})
}
pub fn mcp_tools(learning: bool) -> Value {
    mcp_tools_with(learning, false)
}
/// The tools a project connection of a server with default options
/// publishes (its `tools/list`): the core tools, then the installed
/// extensions' tools, each as [`McpTool::confined`] gives it.
pub fn mcp_tools_with(learning: bool, work_state: bool) -> Value {
    mcp_tools_for(learning, work_state, &McpOptions::default())
}
/// The tools a project connection publishes for `options`,
/// as its `tools/list` lists them (each as [`McpTool::confined`] gives it).
pub fn mcp_tools_for(learning: bool, work_state: bool, options: &McpOptions) -> Value {
    let tools: Vec<Value> = published_tools(learning, work_state, options)
        .into_iter()
        .filter_map(McpTool::confined)
        .map(|tool| tool.spec)
        .collect();
    json!({"tools":tools})
}
/// The published tools: the core tools (the service's, then the graph
/// engine's navigation tools), the engine's pull-request tools when
/// `options` asks for them, then the installed extensions' tools; only those
/// of `options.tools`, the essential tools with their own descriptions
/// ([`essential_description`]).
fn published_tools(learning: bool, work_state: bool, options: &McpOptions) -> Vec<McpTool> {
    let mut tools = core_mcp_tools(learning, work_state);
    if options.pull_requests {
        tools.extend(
            crate::graph_tools::tools(true)
                .into_iter()
                .filter(|tool| tool.operation == crate::graph_tools::PULL_REQUEST),
        );
    }
    tools.extend(crate::extension::installed().mcp_tools(learning, work_state));
    tools.retain(|tool| options.tools.publishes(tool));
    if options.tools == ToolSet::Essentials {
        for tool in &mut tools {
            if let Some(description) = essential_description(tool.name()) {
                tool.spec["description"] = json!(description);
            }
        }
    }
    for tool in &mut tools {
        if let Some(sentence) = instead_of_grep(tool.name()) {
            let description = format!("{} {sentence}", s(&tool.spec, "description"));
            tool.spec["description"] = json!(description);
        }
    }
    tools
}
/// The sentence a tool's description ends with, in every set, on when to
/// call it instead of searching files with grep
/// ([`crate::agent_instructions::ROUTING_WHEN`] says the same for the
/// tools together).
pub fn instead_of_grep(name: &str) -> Option<&'static str> {
    Some(match name {
        "recall_project" => {
            "Use it instead of grep when you do not know the exact name, or when the answer spans files, documents or history."
        }
        "query_graph" => "Use it instead of grep to see how code connects across files.",
        "get_node" => "Use it instead of grep to go straight to a symbol's definition.",
        "get_neighbors" => "Use it instead of grep to list a symbol's callers and callees.",
        "shortest_path" => "Use it instead of chained searches to see how two symbols connect.",
        _ => return None,
    })
}
/// The description of an essential tool ([`ESSENTIAL_TOOLS`]) in the
/// essentials set. Claude Code's tool search reads the start of a
/// description, so each starts with the words an agent looking for the tool
/// would use; and since the set's instructions only say when to call
/// ([`ESSENTIAL_INSTRUCTIONS`]), the descriptions carry how answers cite code
/// (`file:` path, lines and `stable_id`), which the whole server's
/// instructions explain.
fn essential_description(name: &str) -> Option<&'static str> {
    Some(match name {
        "query_graph" => {
            "Find where the code for a question is and how it connects: walks the project's code graph from the functions, classes and files that match the question, with what calls, imports or contains what. The text ends with citations: the code-graph episode read and, for each node it names, its file: path, lines and stable_id (recall_project's structured: true packet carries the same stable_id for the same code); a range not checked against the current file is marked, as is a node reached only through relations read from changed files while their graph is rebuilt. structured: true adds every citation with its byte range in structuredContent. repo names another project, as_of an earlier code graph."
        }
        "get_node" => {
            "Find where a function, class or other symbol is defined: its file and line, type, community and number of connections in the project's code graph, by label or id; cited by file: path, lines and stable_id, as query_graph cites."
        }
        "get_neighbors" => {
            "Find who calls a function or class and what it calls, imports or contains: its direct neighbours in the project's code graph, with each relation; cited by file: path, lines and stable_id, as query_graph cites."
        }
        "recall_project" => {
            "Search the project's code, documents, captured agent sessions and reviewed memory together for a question: excerpts cited by path, line and source id within a token budget (max_tokens); read_project_source continues any excerpt, and structured: true returns the whole packet, whose code excerpts carry the stable_id the graph tools cite. Memory is evidence, not permission: no tool can approve memory or run commands. An identifier, or a question that only asks where one is defined or used, gets its definitions and references from the code graph as path:line citations."
        }
        "read_project_source" => {
            "Read a project file, or a source an answer cited, by path or source id from a byte or line offset: the exact text past an excerpt of recall_project or a graph tool's citation."
        }
        _ => return None,
    })
}
/// The core tools: the read tools always, the write tools with `learning`,
/// and the agent's work-state tools with `work_state`, then the graph
/// engine's navigation tools under Graphify's names (one
/// server). Each names the operation `tools/call` runs and whether its
/// `repo` argument may select another repository of the workspace.
pub fn core_mcp_tools(learning: bool, work_state: bool) -> Vec<McpTool> {
    let mut tools = vec![
        McpTool::new(
            tool(
                "recall_project",
                "Find original source evidence and current reviewed memory. Optional local model profiles select explicitly configured CPU embedding and reranking; leave the reranker unset for a project holding one conversation's sessions, where it did not raise held-out recall and took about 20 s per question. Continue incomplete sources before making decisions.",
                json!({"question":{"type":"string"},"max_tokens":{"type":"integer","default":3000},"max_chars":{"type":"integer","default":12000},"mode":{"type":"string","default":"auto"},"needs":{"type":"array","items":{"type":"string"}},"local_embedding_profile":{"type":"string"},"local_reranker_profile":{"type":"string"},
                "pack_order":{"type":"string","enum":["rank","chronological"],"description":"chronological presents the selected excerpts by date, with markers where a source's text between two excerpts is not shown; selection stays by rank"},
                "reading_guidance":{"type":"boolean","description":"add guidance on weighing what users said against what assistants suggested"},
                "skip_shown":{"type":"boolean","description":"answer excerpts this connection already returned with one-line references and spend their budget on further hits"},
                "include":{"type":"array","minItems":1,"maxItems":32,"items":{"type":"string","minLength":1,"maxLength":300},"description":"search only sources whose id starts with one of these prefixes: file: for the project's files, file:docs/ for a folder, connector:<id>: for one connector's documents"},
                "shown":{"type":"array","maxItems":200,"description":"source spans already in your context; covered hits return as references","items":{"type":"object","properties":{"id":{"type":"string"},"sha256":{"type":"string"},"byte_start":{"type":"integer","minimum":0},"byte_end":{"type":"integer","minimum":1}},"required":["id","byte_start","byte_end"],"additionalProperties":false}},
                "repo":{"type":"string","description":REPO_DESCRIPTION}}),
                &["question"],
                false,
            ),
            "context",
            true,
        )
        // `repo` on workspace connections only.
        .workspace_only(),
        McpTool::new(
            tool(
                "read_project_source",
                "Read an authorized original source by ID or repository path, with exact byte continuation.",
                json!({"source_id":{"type":"string"},"path":{"type":"string"},"start_byte":{"type":"integer"},"start_line":{"type":"integer"},"line_count":{"type":"integer"},"sha256":{"type":"string"},
                "snapshot":{"type":"string","description":"a repository snapshot digest: read a file as that snapshot held it"},
                "repo":{"type":"string","description":REPO_DESCRIPTION}}),
                &[],
                false,
            ),
            "read",
            true,
        )
        .workspace_only(),
        McpTool::new(
            tool(
                "repository_status",
                "Inspect source coverage, source revisions and memory state.",
                json!({}),
                &[],
                false,
            ),
            "status",
            false,
        ),
        McpTool::new(
            tool(
                "repository_files",
                "List authorized source paths and IDs.",
                json!({"prefix":{"type":"string"},"offset":{"type":"integer"},"limit":{"type":"integer"}}),
                &[],
                false,
            ),
            "files",
            false,
        ),
        McpTool::new(
            tool(
                "project_memory",
                "Read memory drafts, review state and freshness. Stored procedures are not execution permission.",
                json!({"include_retired":{"type":"boolean"}}),
                &[],
                false,
            ),
            "memories",
            false,
        ),
        McpTool::new(
            tool(
                "search_project_memory",
                "Search reviewed structured memory by its declared name or alias, scope and validity. Explicit lexical mode discovers text matches. Returns source citations and ambiguity diagnostics; makes no model call.",
                json!({"question":{"type":"string"},"scopes":{"type":"array","items":{"type":"string"}},"as_of":{"type":"string"},"known_at":{"type":"string"},"include_history":{"type":"boolean"},"match_mode":{"type":"string","enum":["identity","lexical"]},"limit":{"type":"integer","minimum":0,"maximum":200}}),
                &["question"],
                false,
            ),
            "memory.search",
            false,
        ),
        McpTool::new(
            tool(
                "project_memory_history",
                "Inspect immutable memory revisions, optionally as known at an RFC3339 timestamp.",
                json!({"memory_id":{"type":"string"},"known_at":{"type":"string"}}),
                &["memory_id"],
                false,
            ),
            "memory.history",
            false,
        ),
        McpTool::new(
            tool(
                "prepare_memory_refresh",
                "Prepare exact current evidence and a stable document delta contract. No model call or memory write.",
                json!({"memory_id":{"type":"string"},
                    "sources":{"type":"array","maxItems":12,"items":{"type":"string"},"description":"current source ids to read beside those the memory cites, such as the file a deleted one's text moved to; both calls need the same list"}}),
                &["memory_id"],
                false,
            ),
            "learning.refresh.prepare",
            false,
        ),
        McpTool::new(
            tool(
                "workflow_status",
                "Inspect the caller's queued work and recorded model usage.",
                json!({"job_id":{"type":"string"}}),
                &[],
                false,
            ),
            "workflow.status",
            false,
        ),
        // The projects a `repo` argument can name, on
        // workspace connections only.
        McpTool::new(
            tool(
                "list_projects",
                "List the projects of this workspace you can read: their ids (for repo), names and when they were last synced, 100 at a time (offset and limit page through them).",
                json!({"offset":{"type":"integer"},"limit":{"type":"integer"}}),
                &[],
                false,
            ),
            "project.list",
            false,
        )
        .workspace_level()
        .workspace_only(),
    ];
    tools.push(McpTool::new(
        tool(
            "graph_episodes",
            "List recorded graph episodes and their labels for a repository.",
            json!({"repo":{"type":"string"}}),
            &[],
            false,
        ),
        "graph.episodes",
        true,
    ));
    tools.push(McpTool::new(tool(
        "graph_as_of",
        "Query either valid_at/known_at/branch for independent world and recording time, or the repository's typed code graph at an episode selector (`as_of`: episode id, commit sha label, `latest` or `working`), reconstructed from recorded history without re-extraction. Narrow with `node` (exact id), `query` (id substring) or `relations`; includes parent episode, labels and cardinality-one contradictions recorded at that episode.",
        json!({"repo":{"type":"string"},"as_of":{"type":"string"},"valid_at":{"type":"string"},"known_at":{"type":"string"},"branch":{"type":"string"},"canonical":{"type":"boolean"},"node":{"type":"string"},"query":{"type":"string"},"relations":{"type":"array","items":{"type":"string"}},"limit":{"type":"integer","minimum":1,"maximum":2000}}),
        &[],
        false,
    ), "graph.as_of", true));
    tools.push(McpTool::new(tool(
        "graph_link",
        "Resolve imports between the independently indexed repositories of this workspace (Python, TypeScript/JavaScript, Go) by package identity and persist the cross-repository edges with both episodes; re-running after new episodes closes stale edges. Then recompute and persist the links from documents to the code symbols they name. Only repositories the caller may read take part.",
        json!({}),
        &[],
        // It persists edges, so it is not read-only.
        true,
    ), "graph.link", false).workspace_level());
    // The workspace map, on workspace connections only.
    tools.push(McpTool::new(tool(
        "workspace_map",
        "Map the projects of this workspace you can read: for each, its files, connector documents, code symbols and memories, and its links (imports from and into other projects, document mentions linked to its code, code symbols its memories are anchored to); and the imports graph_link recorded between the projects, by pair, with the modules imported. 8 projects at a time, up to 32 (offset and limit page through them).",
        json!({"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":crate::workspace_map::MAX_PAGE},"include_scratch":{"type":"boolean","description":"also map the scratch projects graphicle pr keeps"}}),
        &[],
        false,
    ), "graph.map", false).workspace_level().workspace_only());
    // The service's own statistics tool; the engine's `graph_stats` keeps
    // Graphify's name in the same list.
    tools.push(McpTool::new(tool(
        "graph_history_stats",
        "Storage and timing summary for a repository's graph history: row counts and content bytes per table (nodes, edges, edge_sources, coverage, cross_edges, unresolved_calls), episode count, recent coverage uploads with their format and granularity, the latest change-impact report's wall-clock time, and the retention defaults in force.",
        json!({"repo":{"type":"string"}}),
        &[],
        false,
    ), "graph.stats", true));
    tools.push(McpTool::new(tool("prepare_observations","Prepare current source excerpts, existing claim targets and the interpretation contract. Use your own model; no provider call.",json!({"source_id":{"type":"string"},"start_byte":{"type":"integer"},"limit":{"type":"integer"},"prompt_rules":{"type":"string","enum":["v2"]}}),&[],false), "interpretation.prepare", false));
    tools.push(McpTool::new(tool(
        "session_timeline",
        "Browse captured coding-agent turns (Claude Code, Codex) of this project: the latest session by default, or the session of an anchor turn, with turns before and after it and the recent sessions. Returns titles, times and source ids; read_project_source returns a whole turn.",
        json!({"session_id":{"type":"string"},"anchor_source_id":{"type":"string"},"before":{"type":"integer","minimum":0,"maximum":20},"after":{"type":"integer","minimum":0,"maximum":20}}),
        &[],
        false,
    ), "session.timeline", false));
    if learning {
        tools.push(McpTool::new(tool("propose_observations","Validate source citations and save proposed facts, corrections or retractions as drafts. Separate review is required.",json!({"source_id":{"type":"string"},"start_byte":{"type":"integer"},"limit":{"type":"integer"},"context_sha256":{"type":"string"},"claims":graphicle_memory::semantic::schema()}),&["context_sha256","claims"],true), "interpretation.propose", false));
        tools.push(McpTool::new(tool("propose_memory_refresh","Save a source-checked draft. A separate maintainer reviews it. Cannot approve or execute.",json!({"memory_id":{"type":"string"},"context_sha256":{"type":"string"},"operations":crate::native("document.contract",json!({})).unwrap_or(json!({})),"evidence":crate::workflows::evidence_schema(),"sources":{"type":"array","maxItems":12,"items":{"type":"string"},"description":"current source ids to read beside those the memory cites, such as the file a deleted one's text moved to; both calls need the same list"}}),&["memory_id","context_sha256","operations","evidence"],true), "learning.refresh.propose", false));
        tools.push(McpTool::new(tool(
            "propose_memory",
            "Propose a decision, preference, procedure, task state or note as a draft memory. Every evidence quote must appear verbatim in a current source (for example a captured turn or a file). A quote that lies inside one code symbol anchors the memory to that symbol: an edit elsewhere in the file leaves the memory current, an edit inside the symbol withholds it. symbols names code symbols the memory is about; files are whole-file dependencies (any change to them withholds the memory). A member reviews the draft; it is never served as reviewed memory before that. Reusing the idempotency key with the same proposal replays it.",
            json!({"kind":{"type":"string","enum":["decision","preference","procedure","task_state","note"]},"title":{"type":"string","maxLength":500},"body":{"type":"string","maxLength":64000},"reason":{"type":"string","maxLength":2000},"files":{"type":"array","maxItems":50,"items":{"type":"string"},"description":"project files the memory depends on as a whole"},"symbols":{"type":"array","maxItems":50,"description":"code symbols the memory is about: a stable_id from the code graph, or a path and qualified_name (with kind or ordinal when several symbols share them)","items":{"type":"object","properties":{"stable_id":{"type":"string"},"path":{"type":"string"},"qualified_name":{"type":"string"},"kind":{"type":"string"},"ordinal":{"type":"integer","minimum":0}},"additionalProperties":false}},"evidence":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object","properties":{"source_id":{"type":"string"},"quote":{"type":"string","minLength":8}},"required":["source_id","quote"],"additionalProperties":false}},"idempotency_key":{"type":"string","maxLength":200},"recall":{"type":"object","properties":{"name":{"type":"string"},"aliases":{"type":"array","items":{"type":"string"},"maxItems":32},"scopes":{"type":"array","items":{"type":"string"},"maxItems":32},"state":{"type":"string","enum":["active","historical","resolved","open_question"]},"valid_from":{"type":["string","null"]},"valid_to":{"type":["string","null"]},"superseded_by":{"type":["string","null"]}},"required":["name"],"additionalProperties":false}}),
            &["kind", "title", "body", "evidence", "idempotency_key"],
            true,
        ), "memory.propose", false));
    }
    if work_state {
        let mut write = tool(
            "work_state_write",
            "Record progress on a to-do list or other tracked work in this project. Name the list and only the fields that change: with a \"task\" field the write updates that item (\"status\": \"todo\", \"doing\", \"done\" or \"dropped\", plus any details), otherwise the list's own state. The latest value of each key wins and null clears it; \"done\" or \"dropped\" closes the item or the list. To close an item, send its #id as close_task_id: \"done\" under a reworded name is another item and closes nothing. Open items are shown at the start of later sessions. String values are stored with private spans dropped and credentials redacted.",
            json!({"list":{"type":"string","minLength":1,"maxLength":crate::work_state::MAX_LIST_CHARS},
                "fields":{"type":"object","minProperties":1,"additionalProperties":{"type":["string","number","boolean","null"]}},
                "close_task_id":{"type":"integer","minimum":1,"description":"close the item with this #id, whatever words name it now; fields may add details"}}),
            &["list"],
            true,
        );
        // Each write appends an entry; repeating one refreshes its time.
        write["annotations"]["idempotentHint"] = json!(false);
        tools.push(McpTool::new(write, "work_state.write", false));
        tools.push(McpTool::new(tool(
            "work_state_read",
            "This project's work-state lists, the most recently written first: open items only unless include_closed. Name a list to read only that one.",
            json!({"list":{"type":"string","maxLength":crate::work_state::MAX_LIST_CHARS},"include_closed":{"type":"boolean","default":false}}),
            &[],
            false,
        ), "work_state.read", false));
        let mut store = tool(
            "store_conversation",
            "Store a conversation word for word as a source of this project, which recall can then quote. Leave conversation_id out to store a new one, with the date it took place if you know it; give the id of a stored conversation to add these messages to its end, sending only the new ones. The same conversation again is stored once. Private spans are dropped and credentials redacted. It is a source, not a reviewed memory. Store only what the user asked you to keep.",
            json!({"messages":{"type":"array","minItems":1,"maxItems":crate::conversations::MAX_MESSAGES,"items":{"type":"object","properties":{"role":{"type":"string","minLength":1,"maxLength":60,"description":"who speaks: user, assistant, ..."},"name":{"type":"string","maxLength":200,"description":"the speaker's name"},"content":{"type":"string"}},"required":["role","content"],"additionalProperties":false}},
                "date":{"type":"string","maxLength":100,"description":"when the conversation took place, for example 2026-05-01 or 2026-05-01T18:30:00-07:00"},
                "conversation_id":{"type":"string","maxLength":300,"description":"add the messages to this stored conversation"}}),
            &["messages"],
            true,
        );
        // Adding the same messages to a conversation twice stores them twice.
        store["annotations"]["idempotentHint"] = json!(false);
        tools.push(McpTool::new(store, "conversation.store", false));
        let mut delete = tool(
            "delete_conversation",
            "Delete one conversation that store_conversation stored, by its conversation_id, with everything derived from it. It cannot be undone, and the same conversation is not stored again. Other sources and captured sessions cannot be deleted here. Only when the user asks for it.",
            json!({"conversation_id":{"type":"string","maxLength":300,"description":"the conversation_id that store_conversation returned, or the source ID recall cites it by"}}),
            &["conversation_id"],
            true,
        );
        delete["annotations"]["destructiveHint"] = json!(true);
        tools.push(McpTool::new(delete, "conversation.delete", false));
    }
    tools.extend(crate::graph_tools::tools(false));
    // After the tools of 0.1.0's one server, which keep their order.
    tools.push(
        McpTool::new(
            tool(
                "pack",
                PACK_DESCRIPTION,
                json!({"question":{"type":"string","description":"the question or change request; leave it out for a whole-repository overview"},
                "budget":{"type":"integer","default":crate::code_pack::MCP_DEFAULT_BUDGET,"minimum":crate::code_pack::MIN_BUDGET,"maximum":crate::code_pack::MCP_MAX_BUDGET,"description":"the pack's size in tokens, a hard limit"},
                "repo":{"type":"string","description":REPO_DESCRIPTION}}),
                &[],
                false,
            ),
            "pack",
            true,
        )
        .workspace_only(),
    );
    tools
}
/// `identifier_route` when a call to `recall_project` leaves it out: on in
/// the essentials set, which setup gives Claude Code, otherwise
/// [`crate::query::IDENTIFIER_ROUTE_DEFAULT`] (off), so the whole server
/// keeps 0.1.0's recall.
pub fn identifier_route_default(tools: ToolSet) -> bool {
    match tools {
        ToolSet::Essentials => true,
        _ => crate::query::IDENTIFIER_ROUTE_DEFAULT,
    }
}
/// The switches `recall_project` accepts beside its published contract
///: each turns one retrieval
/// mechanism off or on for the call, and the packet's `mechanisms` reports
/// it. `doc_links: true` follows documents'
/// mention links to code, and `symbol_links: true` reviewed memory's links
/// to code symbols (left out, each is counted, not followed; `false` reads
/// none). `cross_repo` turns workspace recall's cross-repository import step
/// alone off or on (left out, it follows `graph_retrieval`). `notes_first:
/// true` asks for the notes-first order, one window per file and dated
/// excerpts (left out: [`crate::query::NOTES_FIRST_DEFAULT`]).
/// `identifier_route: true` answers a question that is an identifier, or
/// only asks where named identifiers are defined or used, from the code
/// graph ([`crate::identifier_route`]); left out, it is
/// [`identifier_route_default`] (on in the essentials set, off in the
/// others), and `false` keeps the full retrieval. A server can
/// fix each (`--set`), and every packet echoes the values in force
/// (`mechanisms.switches`, [`crate::query::switches`]). The code-question
/// switches take `true`, `false` or `"auto"` ([`THREE_WAY_SWITCHES`]:
/// `code_first`, `query_focus`, `identifier_arm`), and `more_files` a number
/// of files from 0 to 40 ([`crate::code_question`], [`crate::query`]).
pub const RECALL_SWITCHES: [&str; 11] = [
    "graph_retrieval",
    "memory_retrieval",
    "doc_links",
    "symbol_links",
    "cross_repo",
    "notes_first",
    "identifier_route",
    "code_first",
    "query_focus",
    "identifier_arm",
    "more_files",
];

/// The switches of [`RECALL_SWITCHES`] that take `true`, `false` or
/// `"auto"`.
pub const THREE_WAY_SWITCHES: [&str; 3] = ["code_first", "query_focus", "identifier_arm"];

/// Why `value` is no value of the switch `field` of [`RECALL_SWITCHES`], or
/// `None` when it is one: `more_files` takes a number from 0 to 40, the
/// [`THREE_WAY_SWITCHES`] `true`, `false` or `"auto"`, the others `true` or
/// `false`.
pub fn switch_refusal(field: &str, value: &Value) -> Option<String> {
    let (fits, takes) = if THREE_WAY_SWITCHES.contains(&field) {
        (value.is_boolean() || value == "auto", "true, false or auto")
    } else if field == "more_files" {
        (
            value
                .as_u64()
                .is_some_and(|n| n <= graphicle_memory::packing::MAX_NEXT_FILES as u64),
            "a number from 0 to 40",
        )
    } else {
        (value.is_boolean(), "true or false")
    };
    (!fits).then(|| format!("{field} must be {takes}"))
}
/// `recall_project`'s scope switch, accepted beside the
/// published contract like [`RECALL_SWITCHES`]: `project`
/// or `workspace`. A workspace connection recalls over the workspace unless
/// the call names a project with `repo`; a project connection reads its own
/// project and refuses `workspace`.
pub const RECALL_SCOPE: &str = "scope";
/// The `repo` argument of `recall_project` and `read_project_source`, which
/// workspace connections publish.
/// The `pack` tool's description: when an agent should call it.
const PACK_DESCRIPTION: &str = "Pack the project's code for a question into one block of text within a token budget (budget, default 32000): an architecture summary, the most relevant code (small files whole, large ones as excerpts with line numbers), callers and callees, tests, docs and a manifest of what is in and what was left out. Call it once before a repository-wide question or a change that spans files, instead of many searches and reads; cite code from it as path:line.";
const REPO_DESCRIPTION: &str = "The project to read, by id or key (list_projects lists the ids). Without it, recall_project searches every project of the workspace you can read, and read_project_source needs it.";
/// What one MCP connection has been given, for `recall_project`'s opt-in
/// `skip_shown` (Mastra's navigable recall, a86dc4240): the source spans of
/// its recent recall packets, newest last, at most 200.
#[derive(Default)]
pub struct McpSession {
    shown: std::collections::VecDeque<Value>,
    /// The client's name from `initialize`, for the metering label.
    client: Option<String>,
    /// The connection's agent-session label (`metering::new_session`).
    label: Option<String>,
}
impl McpSession {
    const LIMIT: usize = 200;
    /// This connection's agent-session label for metering, made at its
    /// first tool call.
    fn label(&mut self) -> String {
        self.label
            .get_or_insert_with(|| {
                crate::metering::new_session(self.client.as_deref().unwrap_or("mcp"))
            })
            .clone()
    }
    fn record(&mut self, packet: &Value) {
        for source in packet["sources"].as_array().into_iter().flatten() {
            // Each span names its project: source ids such as
            // `file:README.md` repeat across the projects of a workspace.
            let project = source
                .get("repository_id")
                .filter(|id| id.is_string())
                .unwrap_or(&packet["repository_id"]);
            let span = json!({"id":source["id"],"sha256":source["sha256"],
                "byte_start":source["byte_start"],"byte_end":source["byte_end"],"repository_id":project});
            if span["id"].is_string() && span["byte_start"].is_u64() && span["byte_end"].is_u64() {
                self.shown.retain(|held| held != &span);
                self.shown.push_back(span);
            }
        }
        while self.shown.len() > Self::LIMIT {
            self.shown.pop_front();
        }
    }
    /// The caller's own spans first, then this connection's newest.
    fn spans(&self, explicit: Option<&Value>) -> Value {
        let mut spans: Vec<Value> = explicit
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let room = Self::LIMIT.saturating_sub(spans.len());
        let skip = self.shown.len().saturating_sub(room);
        spans.extend(self.shown.iter().skip(skip).cloned());
        json!(spans)
    }
}
pub fn mcp(
    app: &App,
    workspace: &str,
    capability: &str,
    repository: &str,
    request: &Value,
) -> Option<Value> {
    model::with_hosted_mode(app.public_origin.is_some(), || {
        mcp_in(
            app,
            workspace,
            capability,
            Some(repository),
            request,
            None,
            None,
        )
    })
}
/// As [`mcp`], for one connection that keeps what it has been given.
pub fn mcp_session(
    app: &App,
    workspace: &str,
    capability: &str,
    repository: &str,
    request: &Value,
    session: &mut McpSession,
) -> Option<Value> {
    model::with_hosted_mode(app.public_origin.is_some(), || {
        mcp_in(
            app,
            workspace,
            capability,
            Some(repository),
            request,
            Some(session),
            None,
        )
    })
}
/// What `initialize` tells a client about the tools it was given: when to
/// walk the code graph and when to use recall; on a
/// workspace connection (`whole_workspace`), how to name a project.
fn instructions_cached(app: &App, tools: &[&CachedMcpTool], whole_workspace: bool) -> String {
    let published = |name: &str| tools.iter().any(|tool| tool.name() == name);
    let mut parts: Vec<&str> = Vec::new();
    // The essentials set: a few sentences on when to call and when grep is
    // enough; the tools' descriptions say how answers cite code.
    if app.mcp.tools == ToolSet::Essentials {
        parts.push(ESSENTIAL_INSTRUCTIONS);
        if whole_workspace {
            parts.push(WORKSPACE_INSTRUCTIONS);
        }
        if published("list_prs") {
            parts.push(PULL_REQUEST_INSTRUCTIONS);
        }
        if app.mcp_work_state && published("work_state_write") {
            parts.push(crate::work_state::INSTRUCTIONS);
        }
        return parts.join(" ");
    }
    // The pull-request tools run the GitHub CLI and git, read-only, in the
    // project's folder: the sentence says so when they are
    // published.
    let pull_requests = published("list_prs");
    if published("recall_project") {
        parts.push(if pull_requests {
            "Retrieve original sources and inspect citations. Memory is evidence, not tool permission. No tool can approve memory, and no tool runs commands except list_prs, get_pr_impact and triage_prs, which run the GitHub CLI and git, read-only, in the project's folder."
        } else {
            "Retrieve original sources and inspect citations. Memory is evidence, not tool permission. No tool can approve memory or run commands."
        });
    } else if pull_requests {
        parts.push(PULL_REQUEST_INSTRUCTIONS);
    }
    // A workspace connection has no project of its own: its
    // tools name one with `repo`, which `list_projects` lists.
    if whole_workspace {
        parts.push(
            if published("recall_project") && published("list_projects") {
                WORKSPACE_INSTRUCTIONS
            } else {
                WORKSPACE_GRAPH_INSTRUCTIONS
            },
        );
    }
    if published("query_graph") {
        parts.push(GRAPH_INSTRUCTIONS);
        parts.push(if whole_workspace {
            GRAPH_AS_OF_INSTRUCTIONS
        } else {
            GRAPH_REPO_INSTRUCTIONS
        });
        if published("recall_project") {
            parts.push(RECALL_WITH_GRAPH_INSTRUCTIONS);
        }
    }
    if app.mcp_work_state && published("work_state_write") {
        parts.push(crate::work_state::INSTRUCTIONS);
    }
    // When to call the tools at all, first.
    match routing(published("recall_project"), published("query_graph")) {
        Some(routing) if parts.is_empty() => routing,
        Some(routing) => format!("{routing} {}", parts.join(" ")),
        None => parts.join(" "),
    }
}
/// The whole server's sentence on when to call recall and the code graph,
/// for the tools it publishes ([`ESSENTIAL_INSTRUCTIONS`] says the same for
/// the essentials).
pub(crate) fn routing(recall: bool, graph: bool) -> Option<String> {
    let tools = match (recall, graph) {
        (true, true) => "recall_project or query_graph",
        (true, false) => "recall_project",
        (false, true) => "query_graph",
        (false, false) => return None,
    };
    Some(format!(
        "Use {tools} {}; {}. Answers cite file and lines.",
        crate::agent_instructions::ROUTING_WHEN,
        crate::agent_instructions::ROUTING_GREP
    ))
}
/// The instructions of the essentials set ([`ToolSet::Essentials`]): when
/// to call the tools, and when grep is enough
/// ([`crate::agent_instructions::ROUTING_WHEN`]). Claude Code shows them,
/// with the tool names, in every request; the tools' descriptions, which it
/// loads only with a tool, say how answers cite code.
pub const ESSENTIAL_INSTRUCTIONS: &str = "Use recall_project (code, documents and reviewed memory) or query_graph (the code graph) for where or how something works, for questions across files or history, and before changing unfamiliar code; get_node and get_neighbors show one symbol with its callers and callees. For an exact identifier you already know, grep is enough. Every answer cites file and lines.";
/// The sentence for the pull-request tools when recall is not published.
const PULL_REQUEST_INSTRUCTIONS: &str = "list_prs, get_pr_impact and triage_prs run the GitHub CLI and git, read-only, in the project's folder.";
/// The graph tools' part of the `initialize` instructions.
const GRAPH_INSTRUCTIONS: &str = "Walk the project's code graph with the graph tools: query_graph for the symbols around a question, get_node and get_neighbors for one symbol and what it calls or what calls it, shortest_path between two symbols, god_nodes and get_community for the structure. Each answer is the graph's text, then a citations block: the code-graph episode read and, for the nodes the text names, their file: line ranges and stable_id, marking a range not checked against the current file and, while the current files' graph waits for its projection, a node reached only through relations read from changed files (structuredContent has every citation with its byte range).";
/// How a project connection's graph tools name what they read.
const GRAPH_REPO_INSTRUCTIONS: &str =
    "Name another project with repo, or an earlier code graph with as_of.";
/// The same on a workspace connection, whose tools all name their project.
const GRAPH_AS_OF_INSTRUCTIONS: &str = "Name an earlier code graph with as_of.";
/// A workspace connection's sentence.
const WORKSPACE_INSTRUCTIONS: &str = "This connection serves every project of the workspace you can read: list_projects names them, recall_project searches them all unless repo names one, and the other tools need repo.";
/// The same when the connection publishes the code-graph half only
/// (`--tools graph`), without `list_projects` and `recall_project`.
const WORKSPACE_GRAPH_INSTRUCTIONS: &str = "This connection serves every project of the workspace you can read: name one with repo (a project id or key).";
/// How recall and the graph tools fit together, when both are published.
const RECALL_WITH_GRAPH_INSTRUCTIONS: &str = "Use recall_project for what the code, the documents and reviewed memory say together about a question: it cites the same stable_id for code. read_project_source reads any cited window exactly.";
/// A workspace connection (`POST /mcp/{workspace}`,
/// `graphicle mcp --workspace`): no project of its own. It publishes the
/// tools that take `repo` and the workspace-level tools; `recall_project`
/// searches every project the caller may read unless `repo` names one, and
/// the other `repo` tools need it.
pub fn mcp_workspace(
    app: &App,
    workspace: &str,
    capability: &str,
    request: &Value,
) -> Option<Value> {
    model::with_hosted_mode(app.public_origin.is_some(), || {
        mcp_in(app, workspace, capability, None, request, None, None)
    })
}
/// As [`mcp_workspace`], for one connection that keeps what it has been
/// given.
pub fn mcp_workspace_session(
    app: &App,
    workspace: &str,
    capability: &str,
    request: &Value,
    session: &mut McpSession,
) -> Option<Value> {
    model::with_hosted_mode(app.public_origin.is_some(), || {
        mcp_in(
            app,
            workspace,
            capability,
            None,
            request,
            Some(session),
            None,
        )
    })
}
/// The refusal of a project connection's call that reaches beyond its
/// project.
fn confined(what: &str) -> Error {
    Error::bad(format!(
        "{what} needs a workspace connection (graphicle mcp --workspace, or POST /mcp/WORKSPACE_ID): this connection reads its own project"
    ))
}
/// The format of [`manifest`].
pub const MANIFEST_FORMAT: &str = "graphicle.manifest.v1";

/// The schema files compiled into this program, in the order a store
/// applies them.
const SCHEMA_FILES: [&str; 6] = [
    include_str!("schema.sql"),
    include_str!("workflow_schema.sql"),
    include_str!("expansion_schema.sql"),
    include_str!("projection_schema.sql"),
    include_str!("temporal_schema.sql"),
    include_str!("product_schema.sql"),
];

/// What one MCP server configuration serves, for a record a later run can
/// be checked against (`graphicle mcp --manifest`): the program (version,
/// edition, the sha256 of its executable), the tools a connection of this
/// kind lists and the instructions it sends, each with its sha256, the
/// switches (`--tools`, `--allow-learning`, `--work-state` and the values
/// `--set` fixes, with the switches a request may set), the retrieval
/// defaults, and the schema and format versions: the schema compiled in,
/// the store's own tables, and the contracts of deletion receipts, state
/// digests, exports, templates and the cross-repository link state. Reads
/// only.
pub fn manifest(
    app: &App,
    workspace: &str,
    capability: &str,
    repository: Option<&str>,
) -> Result<Value> {
    model::with_hosted_mode(app.public_origin.is_some(), || {
        let tools: Vec<&CachedMcpTool> = cached_connection_tools(app, repository).iter().collect();
        let specs: Vec<&Value> = tools.iter().map(|tool| &tool.spec).collect();
        let text = instructions_cached(app, &tools, repository.is_none());
        let sha = |bytes: &[u8]| graphicle_memory::text::sha256(bytes);
        let executable = std::env::current_exe().ok();
        let binary_sha256 = executable
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .map(|bytes| sha(&bytes));
        let store = app.worker.store.authorized_read(workspace, capability, "read", |db, _| {
            // Each table with its definition: SQLite's schema text, or on
            // PostgreSQL each table's columns and types.
            let sqlite = db.engine() == crate::db::Engine::Sqlite;
            let tables = if sqlite {
                rows(
                    db,
                    "SELECT name,coalesce(sql,'') AS sql FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                    [],
                )?
            } else { rows(
                db,
                "SELECT t.table_name AS name, coalesce((SELECT string_agg(c.column_name||' '||c.data_type, ', ' ORDER BY c.ordinal_position) FROM information_schema.columns c WHERE c.table_schema=t.table_schema AND c.table_name=t.table_name),'') AS sql FROM information_schema.tables t WHERE t.table_schema=current_schema() AND t.table_type='BASE TABLE' ORDER BY t.table_name",
                [],
            )? };
            let user_version: i64 = if sqlite {
                db.query_row("PRAGMA user_version", [], |row| row.get(0))?
            } else {
                0
            };
            Ok(json!({"tables":tables.len(),"tables_sha256":sha(json!(tables).to_string().as_bytes()),
                "user_version":user_version}))
        })?;
        let mut switches: Vec<&str> = RECALL_SWITCHES.to_vec();
        switches.push(RECALL_SCOPE);
        Ok(json!({
            "format": MANIFEST_FORMAT,
            "program": {"version": env!("CARGO_PKG_VERSION"),
                "edition": crate::extension::installed().edition().name(),
                "executable": executable.map(|path| path.display().to_string()),
                "sha256": binary_sha256},
            "connection": if repository.is_some() { "project" } else { "workspace" },
            "tools": {"names": tools.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
                "count": specs.len(), "sha256": sha(json!(specs).to_string().as_bytes()),
                "instructions_sha256": sha(text.as_bytes())},
            "switches": {"tools": app.mcp.tools.name(), "allow_learning": app.mcp_learning,
                "work_state": app.mcp_work_state, "pull_requests": app.mcp.pull_requests,
                "server_fixed": app.mcp.fixed, "request": switches,
                "notes_first_default": crate::query::NOTES_FIRST_DEFAULT,
                "identifier_route_default": identifier_route_default(app.mcp.tools)},
            "retrieval_defaults": crate::query::recipe_defaults(),
            "schemas": {"compiled_sha256": sha(SCHEMA_FILES.concat().as_bytes()), "store": store,
                "deletion": crate::deletion::CONTRACT, "state": crate::deletion::STATE_CONTRACT,
                "export": "graphicle.memories.v1", "template": crate::packs::TEMPLATE_FORMAT,
                "cross_link_state": crate::graph_projection::LINK_STATE_FORMAT},
        }))
    })
}

struct CachedMcpTool {
    spec: Value,
    operation: &'static str,
    repo_arg: bool,
    workspace: bool,
    workspace_only: bool,
    is_graph_tool: bool,
    validator: Option<jsonschema::Validator>,
}

impl CachedMcpTool {
    fn from_tool(tool: McpTool) -> Self {
        let is_graph_tool = crate::graph_tools::is_graph_tool(&tool);
        let validator = jsonschema::validator_for(&tool.spec["inputSchema"]).ok();
        Self {
            spec: tool.spec,
            operation: tool.operation,
            repo_arg: tool.repo_arg,
            workspace: tool.workspace,
            workspace_only: tool.workspace_only,
            is_graph_tool,
            validator,
        }
    }
    fn name(&self) -> &str {
        self.spec["name"].as_str().unwrap_or("")
    }
    fn access(&self) -> Access<'_> {
        Access::Tool {
            name: self.name(),
            writes: self.spec["annotations"]["readOnlyHint"] != true,
        }
    }
}

fn tool_cache_slot(app: &App, repository: Option<&str>) -> usize {
    let ext = usize::from(!crate::extension::installed().is_empty());
    let learning = usize::from(app.mcp_learning);
    let work_state = usize::from(app.mcp_work_state);
    let pull_requests = usize::from(app.mcp.pull_requests);
    let tools = match app.mcp.tools {
        ToolSet::All => 0,
        ToolSet::Graph => 1,
        ToolSet::Memory => 2,
        ToolSet::Essentials => 3,
    };
    let project = usize::from(repository.is_some());
    (((((ext * 2 + learning) * 2 + work_state) * 2 + pull_requests) * 4 + tools) * 2) + project
}

fn cached_connection_tools(app: &App, repository: Option<&str>) -> &'static [CachedMcpTool] {
    static TOOL_CACHE: [std::sync::OnceLock<Vec<CachedMcpTool>>; 128] =
        [const { std::sync::OnceLock::new() }; 128];
    TOOL_CACHE[tool_cache_slot(app, repository)].get_or_init(|| {
        connection_tools(app, repository)
            .into_iter()
            .map(CachedMcpTool::from_tool)
            .collect()
    })
}

/// The tools a connection publishes, of those the server's options give
/// (`--tools`, `--pull-requests`). A project connection
/// publishes each tool as [`McpTool::confined`] gives it, so it reads its own
/// project only: no `repo` on `recall_project` and `read_project_source`, no
/// `list_projects`. A workspace connection (`repository` is `None`) publishes
/// the tools that take `repo` (the graph engine's navigation tools among
/// them) and the workspace-level ones.
fn connection_tools(app: &App, repository: Option<&str>) -> Vec<McpTool> {
    let tools = published_tools(app.mcp_learning, app.mcp_work_state, &app.mcp);
    match repository {
        Some(_) => tools.into_iter().filter_map(McpTool::confined).collect(),
        None => tools
            .into_iter()
            .filter(|tool| tool.repo_arg || tool.workspace)
            .collect(),
    }
}
/// One MCP message. `session` is a stdio connection's state; `http_session`
/// the `Mcp-Session-Id` an HTTP client sent back (metering labels).
fn mcp_in(
    app: &App,
    workspace: &str,
    capability: &str,
    repository: Option<&str>,
    request: &Value,
    session: Option<&mut McpSession>,
    http_session: Option<&str>,
) -> Option<Value> {
    mcp_in_inner(
        app,
        workspace,
        capability,
        repository,
        request,
        session,
        http_session,
        false,
    )
}
#[allow(clippy::too_many_arguments)]
fn mcp_in_inner(
    app: &App,
    workspace: &str,
    capability: &str,
    repository: Option<&str>,
    request: &Value,
    mut session: Option<&mut McpSession>,
    http_session: Option<&str>,
    http_freshness: bool,
) -> Option<Value> {
    if request["jsonrpc"] != "2.0" {
        return Some(
            json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32600,"message":"Invalid JSON-RPC request"}}),
        );
    }
    request.get("id")?;
    let mut http_fresh: Option<crate::fresh::Outcome> = None;
    let result: Result<Value> = (|| {
        match repository {
            // A check that only reads: a snapshot, so a connection's every
            // message does not wait for the write lock behind an indexing
            // job.
            Some(repository) => {
                app.worker
                    .store
                    .authorized_read(workspace, capability, "read", |db, p| {
                        repo(db, p, repository)?;
                        Ok(())
                    })?
            }
            None => {
                app.worker.store.workspace(workspace, capability)?;
            }
        }
        // A server that fixes the scope serves only connections of that
        // scope: one project's, or the workspace's.
        match (
            app.mcp.fixed.get(RECALL_SCOPE).and_then(Value::as_str),
            repository,
        ) {
            (Some("project"), None) => {
                return Err(Error::bad(
                    "This server fixes scope to project: serve one project (graphicle mcp without --workspace, or a project's access key)",
                ));
            }
            (Some("workspace"), Some(_)) => {
                return Err(Error::bad(
                    "This server fixes scope to workspace: serve the workspace (graphicle mcp --workspace, or a workspace access key)",
                ));
            }
            _ => {}
        }
        let all_tools = cached_connection_tools(app, repository);
        // The tools an installed extension allows this credential
        // (`Access::Tool`; every tool in Core): the connection lists and
        // describes only these. `tools/call` asks again for the tool it
        // calls, so calling a refused one says why.
        let allowed = crate::extension::admit_each(
            &app.worker.store,
            workspace,
            capability,
            &all_tools
                .iter()
                .map(CachedMcpTool::access)
                .collect::<Vec<_>>(),
        )?;
        let (tools, refused): (Vec<&CachedMcpTool>, Vec<&CachedMcpTool>) = {
            let mut allowed = allowed.into_iter();
            all_tools
                .iter()
                .partition(|_| allowed.next().unwrap_or(false))
        };
        // The engine's resources come with its tools, on
        // a project connection: they describe one project's code graph, and
        // a workspace connection has no project of its own.
        let resources = repository.filter(|_| tools.iter().any(|tool| tool.is_graph_tool));
        match s(request, "method") {
            "initialize" => {
                if let Some(session) = session.as_deref_mut() {
                    session.client = request["params"]["clientInfo"]["name"]
                        .as_str()
                        .map(str::to_owned);
                }
                let capabilities = if resources.is_some() {
                    json!({"tools":{},"resources":{}})
                } else {
                    json!({"tools":{}})
                };
                // The work-state tools are a project's: a workspace
                // connection publishes neither them nor their sentence.
                let text = instructions_cached(app, &tools, repository.is_none());
                Ok(
                    json!({"protocolVersion":request["params"]["protocolVersion"].as_str().filter(|v|["2024-11-05","2025-03-26","2025-06-18","2025-11-25"].contains(v)).unwrap_or("2025-11-25"),"capabilities":capabilities,"serverInfo":{"name":"Graphicle","version":env!("CARGO_PKG_VERSION")},"instructions":text}),
                )
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                Ok(json!({"tools":tools.into_iter().map(|tool| &tool.spec).collect::<Vec<_>>()}))
            }
            "resources/list" if resources.is_some() => {
                Ok(json!({"resources":crate::graph_tools::resources()}))
            }
            "resources/templates/list" if resources.is_some() => {
                Ok(json!({"resourceTemplates":[]}))
            }
            "resources/read" if resources.is_some() => {
                let uri = string(&request["params"], "uri", 200)?;
                // A resource reads the code graph as the navigation tools
                // do: the one admission authorizes it as their operation and
                // asks for its quota; its text is then size-checked and
                // counted (`crate::metering`).
                let admission = crate::metering::admit(
                    &app.worker.store,
                    capability,
                    crate::metering::Ask {
                        access: Access::Operation(crate::graph_tools::NAVIGATE),
                        arguments: None,
                        call: crate::metering::Call {
                            workspace: workspace.to_string(),
                            repository: resources.unwrap_or_default().to_string(),
                            credential: String::new(),
                            session: agent_session(
                                app,
                                workspace,
                                session.as_deref_mut(),
                                http_session,
                            ),
                            channel: crate::metering::Channel::Mcp,
                            kind: "resources/read".into(),
                        },
                        metered: true,
                        read: true,
                    },
                )?;
                let text = crate::graph_tools::read_resource(
                    &app.worker.store,
                    workspace,
                    capability,
                    resources.unwrap_or_default(),
                    uri,
                )?;
                admission.serve(&app.worker.store, text.clone(), Vec::new())?;
                let kind = if uri.starts_with("graphicle-graph://report") {
                    "text/markdown"
                } else {
                    "text/plain"
                };
                Ok(json!({"contents":[{"uri":uri,"mimeType":kind,"text":text}]}))
            }
            "tools/call" => {
                let name = string(&request["params"], "name", 100)?;
                let tool = tools
                    .iter()
                    .chain(&refused)
                    .copied()
                    .find(|tool| tool.name() == name)
                    .ok_or_else(|| Error::bad("Tool unavailable"))?;
                // An installed extension may refuse the tool for this
                // credential; its operation is admitted again in `command`.
                crate::extension::admit(
                    &app.worker.store,
                    workspace,
                    capability,
                    tool.access(),
                    None,
                )?;
                let operation = tool.operation;
                let graph_tool = tool.is_graph_tool;
                let mut args = request["params"]
                    .get("arguments")
                    .cloned()
                    .unwrap_or(json!({}));
                if !args.is_object() {
                    return Err(Error::bad("Tool arguments must be an object"));
                }
                if args.get("repository_id").is_some() || args.get("workspace_id").is_some() {
                    return Err(Error::denied());
                }
                // The engine's own server reads any graph file a path names;
                // this one reads the projects of its store.
                if graph_tool && args.get("project_path").is_some() {
                    return Err(Error::bad(
                        "This server reads the projects of its Graphicle store: name another project with repo (its id or key, or with graphicle mcp a synced folder), not project_path",
                    ));
                }
                // An unsupported `context` field is refused with its unit,
                // or left out at an inert value, before the published
                // contract (which no longer lists it) is checked.
                if operation == "context" {
                    crate::archived::check(crate::archived::Surface::Context, &args)?;
                    args = crate::archived::without_inert(crate::archived::Surface::Context, &args);
                }
                // `recall_project` honours the switches of RECALL_SWITCHES
                // (`graph_retrieval`, `doc_links`, `notes_first` and the
                // others), which its published contract leaves out, to keep the ablation
                // switches out of the schemas agents read. They are taken out
                // before the contract is checked and passed on. A switch the
                // server fixes (`--set`) takes its fixed value, and a request
                // for another value is refused.
                let mut switches = Vec::new();
                if name == "recall_project" {
                    for field in RECALL_SWITCHES {
                        let asked = args.as_object_mut().and_then(|a| a.remove(field));
                        if let Some(refused) = asked
                            .as_ref()
                            .and_then(|value| switch_refusal(field, value))
                        {
                            return Err(Error::bad(refused));
                        }
                        match (app.mcp.fixed.get(field), asked) {
                            (Some(fixed), Some(asked)) if *fixed != asked => {
                                return Err(Error::bad(format!(
                                    "{field} is fixed to {fixed} by this server"
                                )));
                            }
                            (Some(fixed), _) => switches.push((field, fixed.clone())),
                            (None, Some(asked)) => switches.push((field, asked)),
                            (None, None) => {}
                        }
                    }
                    // The scope switch likewise. A project
                    // connection reads its own project only: the workspace
                    // takes a workspace connection.
                    let asked = args.as_object_mut().and_then(|a| a.remove(RECALL_SCOPE));
                    let fixed = app.mcp.fixed.get(RECALL_SCOPE);
                    if let (Some(fixed), Some(asked)) = (fixed, &asked)
                        && fixed != asked
                    {
                        return Err(Error::bad(format!(
                            "{RECALL_SCOPE} is fixed to {} by this server",
                            fixed.as_str().unwrap_or("")
                        )));
                    }
                    if let Some(value) = asked.or_else(|| fixed.cloned()) {
                        match value.as_str() {
                            Some("project") => {}
                            Some("workspace") if repository.is_none() => {}
                            Some("workspace") => return Err(confined("scope workspace")),
                            _ => return Err(Error::bad("scope must be project or workspace")),
                        }
                        switches.push((RECALL_SCOPE, value));
                    }
                }
                // The essentials set (`--tools essentials`) answers
                // recall_project and the graph tools with the text an agent
                // reads (crate::query::lean_reply), and `structured: true`,
                // likewise beside their contracts, asks for the 0.1.0 reply
                // with the whole answer in `structuredContent`. Every other
                // set (`all`, `graph`, `memory`) answers as 0.1.0 did: the
                // 0.1.0 reply, and recall in 0.1.0's order without the
                // character cap (`structured` is taken there too, and
                // changes nothing).
                let lean = app.mcp.tools == ToolSet::Essentials;
                let structured =
                    crate::query::take_structured(name, graph_tool, &mut args)? || !lean;
                // Likewise `repo`, which a project connection does not
                // publish on these tools: say why rather than only that the
                // contract was not met.
                if repository.is_some() && tool.workspace_only && args.get("repo").is_some() {
                    return Err(confined("repo"));
                }
                let validator = tool
                    .validator
                    .as_ref()
                    .ok_or_else(|| Error::bad("Invalid tool contract"))?;
                if !validator.is_valid(&args) {
                    return Err(Error::bad(
                        "Tool arguments do not match the published contract",
                    ));
                }
                for (field, value) in switches {
                    args[field] = value;
                }
                if name == "recall_project" && !structured {
                    crate::query::cap_recall(&mut args);
                }
                if name == "pack" && args.get("budget").is_none_or(Value::is_null) {
                    args["budget"] = json!(crate::code_pack::MCP_DEFAULT_BUDGET);
                }
                // 0.1.0's order: test files where the ranking puts them, and
                // 0.1.0's excerpts: no dates or age marks (`source_age`).
                if name == "recall_project" && !lean {
                    args["include_tests"] = json!(true);
                    args["source_age"] = json!(false);
                }
                // The essentials' recall takes the identifier route unless
                // the call or the server says otherwise; the packet then
                // reports the switch as defaulted, as the call left it out.
                let route_defaulted = name == "recall_project"
                    && identifier_route_default(app.mcp.tools)
                    && args.get(crate::identifier_route::FIELD).is_none();
                if route_defaulted {
                    args[crate::identifier_route::FIELD] = json!(true);
                }
                if name == "recall_project"
                    && args
                        .as_object_mut()
                        .and_then(|a| a.remove("skip_shown"))
                        .is_some_and(|v| v == true)
                    && let Some(session) = session.as_deref()
                {
                    args["shown"] = session.spans(args.get("shown"));
                }
                // Tools with a `repo` argument may name another project of the
                // same workspace (resolved below); `repo()` re-authorizes
                // it under the calling principal, as for every project read
                // (recall and source reads too, on workspace
                // connections).
                let named = args["repo"]
                    .as_str()
                    .is_some_and(|r| tool.repo_arg && !r.is_empty());
                match (named, repository) {
                    (true, _) => {}
                    (false, Some(repository)) => args["repository_id"] = json!(repository),
                    // A workspace connection: recall searches the workspace
                    // unless the call asks for one project, which it must name.
                    (false, None) if name == "recall_project" => {
                        if args[RECALL_SCOPE] == "project" {
                            return Err(Error::bad(
                                "Name the project with repo: this connection serves the whole workspace (list_projects lists its projects)",
                            ));
                        }
                        args[RECALL_SCOPE] = json!("workspace");
                    }
                    (false, None) if tool.workspace => {}
                    (false, None) => {
                        return Err(Error::bad(
                            "Name the project with repo: this connection serves the whole workspace (list_projects lists its projects)",
                        ));
                    }
                }
                if graph_tool && operation == crate::graph_tools::NAVIGATE {
                    args["tool"] = json!(name);
                }
                // Every tool result goes through the one admission
                // (`crate::metering::admit`): an installed extension
                // authorizes the operation and may narrow its arguments, then
                // asks for the credential's quota; the tool runs; a read's
                // reply must fit the per-call cap, on the text served (a
                // write's reply is never refused once it is saved); the reply
                // is counted. The pull-request tools read as their contract
                // says (`readOnlyHint`).
                let pull_request = operation == crate::graph_tools::PULL_REQUEST;
                let read = if pull_request {
                    tool.spec["annotations"]["readOnlyHint"] == true
                } else {
                    crate::metering::meter(operation) != Some(crate::metering::Meter::Write)
                };
                let agent_session =
                    agent_session(app, workspace, session.as_deref_mut(), http_session);
                let result = (|| -> Result<_> {
                    // Graph tools may name another project of the workspace by
                    // its id or key, and over stdio by its folder; it is
                    // authorized again for the caller.
                    if tool.repo_arg
                        && let Some(named) = args["repo"].as_str().filter(|r| !r.is_empty())
                    {
                        let named = app.worker.store.authorized_read(
                            workspace,
                            capability,
                            "read",
                            |db, p| crate::folders::named(db, p, named, app.mcp.cwd.as_deref()),
                        )?;
                        args["repository_id"] = json!(named);
                    }
                    // A call that names no project (a recall over the
                    // workspace) is counted on the projects its reply serves;
                    // one that serves none (`list_projects`) is not counted.
                    let mut admission = crate::metering::admit(
                        &app.worker.store,
                        capability,
                        crate::metering::Ask {
                            access: Access::Operation(operation),
                            arguments: Some(&args),
                            call: crate::metering::Call {
                                workspace: workspace.to_string(),
                                repository: args["repository_id"]
                                    .as_str()
                                    .or(repository)
                                    .unwrap_or("")
                                    .to_string(),
                                credential: String::new(),
                                session: agent_session,
                                channel: crate::metering::Channel::Mcp,
                                kind: name.to_string(),
                            },
                            metered: true,
                            read,
                        },
                    )?;
                    let mut narrowed = admission.take_arguments();
                    // A lean reply serves the packet's Markdown, which the
                    // call's budgets bound (`cap_recall`), not its JSON: the
                    // packet is not sized by its JSON for the per-call cap
                    // (`query::RESPONSE_TOKENS`).
                    if !structured
                        && let Some(fields) = narrowed.as_mut().and_then(Value::as_object_mut)
                    {
                        fields.remove(crate::query::RESPONSE_TOKENS);
                    }
                    let args = narrowed.as_ref().unwrap_or(&args);
                    if http_freshness
                        && app.public_origin.is_none()
                        && let Some(repo_id) = repository
                    {
                        http_fresh = mcp_freshness(app, workspace, capability, repo_id);
                    }
                    let packet = if pull_request {
                        let repository = repository.ok_or_else(|| {
                            Error::bad("The pull-request tools serve a project connection")
                        })?;
                        crate::graph_tools::pull_request(
                            &app.worker.store,
                            workspace,
                            capability,
                            repository,
                            name,
                            args,
                        )?
                    } else {
                        dispatch(app, workspace, capability, operation, args)?
                    };
                    Ok((packet, admission))
                })();
                let (mut packet, admission) = match result {
                    Ok(admitted) => admitted,
                    Err(error) => return Ok(tool_error(&error.message)),
                };
                // A project connection keeps memory and documents on its
                // project, also in get_node's back-links of a symbol that
                // `repo` reads in another project's code graph.
                if graph_tool && let Some(own) = repository {
                    crate::symbol_links::confine(&mut packet, own);
                }
                if route_defaulted && packet[crate::identifier_route::REPORT].is_object() {
                    packet[crate::identifier_route::REPORT]["defaulted"] = json!(true);
                }
                if name == "recall_project"
                    && !app.mcp.fixed.is_empty()
                    && packet["mechanisms"].is_object()
                {
                    packet["mechanisms"]["server_fixed"] = Value::Object(app.mcp.fixed.clone());
                }
                // A recall packet this connection records once it is served.
                let shown = (name == "recall_project" && session.is_some()).then(|| packet.clone());
                let shares = if admission.needs_shares() {
                    crate::metering::shares(&packet)
                } else {
                    Vec::new()
                };
                // The essentials' text, else the full reply; a pack's
                // markdown in every set.
                let reply = match (!structured)
                    .then(|| crate::query::lean_reply(name, graph_tool, &packet))
                    .flatten()
                {
                    Some(lean) => lean,
                    None if name == "pack" => crate::code_pack::mcp_reply(packet),
                    None => tool_reply(graph_tool, packet),
                };
                if let Err(error) = admission.serve(&app.worker.store, served_text(&reply), shares)
                {
                    return Ok(tool_error(&error.message));
                }
                if let (Some(packet), Some(session)) = (&shown, session.as_deref_mut()) {
                    session.record(packet);
                }
                Ok(reply)
            }
            _ => Err(Error::bad(UNSUPPORTED_METHOD)),
        }
    })();
    let mut envelope = match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":request["id"],"result":value}),
        Err(error) => {
            // JSON-RPC's "Method not found" for a method this connection
            // does not serve, so that a client can tell it from a refused
            // call.
            let code = if error.message == UNSUPPORTED_METHOD {
                -32601
            } else {
                -32602
            };
            json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":code,"message":error.message}})
        }
    };
    if let Some(fresh) = http_fresh.as_ref() {
        fresh.attach_mcp(&mut envelope);
    }
    Some(envelope)
}
/// The error message of a method a connection does not serve.
const UNSUPPORTED_METHOD: &str = "Unsupported MCP method";
/// A tool's reply as the full answer: for the graph engine's tools, the
/// engine's text as its own server answers, then (for the navigation tools)
/// a short citations block, which clients that show the model `content` only
/// also pass on; `structuredContent` has the episode and the nodes the text
/// names. For the other tools, the answer as JSON text and structured content.
fn tool_reply(graph_tool: bool, value: Value) -> Value {
    if graph_tool {
        let mut content = vec![json!({"type":"text","text":value["text"]})];
        if value["nodes"].is_array() {
            content.push(json!({"type":"text","text":crate::graph_tools::citations_text(&value)}));
        }
        json!({"content":content,"structuredContent":value,"isError":false})
    } else {
        json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":if value.is_object(){value}else{json!({"items":value})},"isError":false})
    }
}
/// A tool call's error, as the tool's reply.
fn tool_error(message: &str) -> Value {
    json!({"content":[{"type":"text","text":message}],"isError":true})
}
/// The text a tool reply serves (`metering`): its text content, joined.
fn served_text(reply: &Value) -> String {
    reply["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
/// The agent session an MCP call is counted under: a stdio connection's own
/// label, else the label of the `Mcp-Session-Id` an HTTP client sent back.
fn agent_session(
    app: &App,
    workspace: &str,
    session: Option<&mut McpSession>,
    http_session: Option<&str>,
) -> String {
    match (session, http_session) {
        (Some(connection), _) => connection.label(),
        (None, Some(id)) => crate::metering::http_session(&app.worker.store, workspace, id),
        (None, None) => String::new(),
    }
}
async fn mcp_http(
    State(app): State<App>,
    Path((workspace, repository)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Result<Response> {
    let token = token(&headers)?.to_owned();
    let (session, client) = mcp_http_session(&headers, &request);
    let hosted = app.public_origin.is_some();
    let reply = tokio::task::spawn_blocking(move || {
        model::with_hosted_mode(hosted, || {
            // Keep transport-level authentication (including notifications) in
            // the blocking job too: it queries the store.
            app.worker.store.workspace(&workspace, &token)?;
            let reply = mcp_in_inner(
                &app,
                &workspace,
                &token,
                Some(&repository),
                &request,
                None,
                session.as_deref(),
                true,
            );
            let issued = issued_session(&app, &workspace, &request, reply.as_ref(), &client);
            Ok::<_, Error>((reply, issued))
        })
    })
    .await
    .map_err(|_| Error::bad("MCP request interrupted"))??;
    Ok(mcp_http_response(reply))
}
/// `POST /mcp/{workspace}`: a workspace connection ([`mcp_workspace`]).
async fn mcp_http_workspace(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Result<Response> {
    let token = token(&headers)?.to_owned();
    let (session, client) = mcp_http_session(&headers, &request);
    let hosted = app.public_origin.is_some();
    let reply = tokio::task::spawn_blocking(move || {
        model::with_hosted_mode(hosted, || {
            app.worker.store.workspace(&workspace, &token)?;
            let reply = mcp_in(
                &app,
                &workspace,
                &token,
                None,
                &request,
                None,
                session.as_deref(),
            );
            let issued = issued_session(&app, &workspace, &request, reply.as_ref(), &client);
            Ok::<_, Error>((reply, issued))
        })
    })
    .await
    .map_err(|_| Error::bad("MCP request interrupted"))??;
    Ok(mcp_http_response(reply))
}
/// An HTTP MCP request's agent session for metering: the `Mcp-Session-Id`
/// this server issued and signed at `initialize`, which the client sends
/// back, and the client's name from `initialize`. Nothing else depends on
/// it, so a client without one is served as before.
fn mcp_http_session(headers: &HeaderMap, request: &Value) -> (Option<String>, String) {
    let session = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty() && value.len() <= 200)
        .map(str::to_owned);
    let client = request["params"]["clientInfo"]["name"]
        .as_str()
        .unwrap_or("mcp")
        .to_owned();
    (session, client)
}
/// A new signed session id for a successful `initialize`
/// (`metering::issue_http_session`); `None` for any other message.
fn issued_session(
    app: &App,
    workspace: &str,
    request: &Value,
    reply: Option<&Value>,
    client: &str,
) -> Option<String> {
    (request["method"] == "initialize" && reply.is_some_and(|value| value.get("result").is_some()))
        .then(|| crate::metering::issue_http_session(&app.worker.store, workspace, client))
        .flatten()
}
/// The HTTP response to an MCP message: its reply with the session id issued
/// at `initialize`, or 202 for a notification.
fn mcp_http_response((reply, issued): (Option<Value>, Option<String>)) -> Response {
    match reply {
        Some(value) => {
            let mut response = Json(value).into_response();
            if let Some(id) = issued.and_then(|id| header::HeaderValue::from_str(&id).ok()) {
                response.headers_mut().insert("mcp-session-id", id);
            }
            response
        }
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// The freshness of an HTTP MCP tool call: what `graphicle mcp` does before
/// each one ([`crate::fresh::ensure`], with its limits: a few changed files
/// synced within its time budget, else a stale note). The sync runs as this
/// data folder's local session, the owner folder syncs on this computer run
/// as, as with `graphicle mcp`; so only a caller in that owner's workspace
/// who may read the project gets it. `None` for any other call.
fn mcp_freshness(
    app: &App,
    workspace: &str,
    token: &str,
    repository: &str,
) -> Option<crate::fresh::Outcome> {
    if app.public_origin.is_some() {
        return None;
    }
    let store = &app.worker.store;
    let owner = crate::local::session(store, false)
        .ok()
        .filter(|owner| owner.workspace == workspace)?;
    store
        .authorized_read(workspace, token, "collect", |db, p| {
            if !(p.permits("collect") || p.role == "owner") {
                return Err(Error::denied());
            }
            repo(db, p, repository).map(|_| ())
        })
        .ok()?;
    Some(crate::fresh::ensure(
        store,
        &owner,
        repository,
        crate::fresh::Options::answer(&app.worker.config),
    ))
}

#[cfg(test)]
mod operation_table_tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The operation names of the match arms of `command_async` and `command`.
    fn match_arm_names() -> BTreeSet<String> {
        let source = include_str!("api.rs");
        let body = |start: &str, end: &str| {
            let from = source.find(start).expect(start);
            let to = from + source[from..].find(end).expect(end);
            &source[from..to]
        };
        // A quoted name before `=>` or `|`, or after `|`.
        let arm =
            regex::Regex::new(r#""([a-z_][a-z0-9_.]*)"\s*(?:=>|\|)|\|\s*"([a-z_][a-z0-9_.]*)""#)
                .unwrap();
        let mut names = BTreeSet::new();
        for text in [
            body("pub async fn command_async(", "\nasync fn oauth_start("),
            body("pub fn command(", "\npub fn tool("),
        ] {
            for found in arm.captures_iter(text) {
                let name = found.get(1).or_else(|| found.get(2)).unwrap();
                names.insert(name.as_str().to_string());
            }
        }
        names
    }

    #[test]
    fn core_operations_list_every_match_arm() {
        let listed: BTreeSet<String> = CORE_OPERATIONS.iter().map(|s| s.to_string()).collect();
        assert_eq!(listed.len(), CORE_OPERATIONS.len(), "no duplicates");
        assert_eq!(listed, match_arm_names());
    }

    #[tokio::test]
    async fn every_listed_core_operation_is_dispatched() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let created = store.create_workspace("Operations").unwrap();
        let (workspace, owner) = (s(&created, "id"), s(&created, "capability"));
        let app = App::new(store.clone(), model::Config::default(), vec![]).unwrap();
        let unsupported = "Unsupported native project operation";
        for operation in CORE_OPERATIONS {
            if let Err(error) = command_async(&app, workspace, owner, operation, &json!({})).await {
                assert_ne!(error.message, unsupported, "{operation}");
            }
        }
        let error = command_async(&app, workspace, owner, "zz.unknown", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.message, unsupported);
    }
}

#[cfg(test)]
mod time_limit_tests {
    use super::*;

    #[test]
    fn work_that_grows_with_a_project_has_an_hour() {
        let limit = |pattern, configured| time_limit_secs(long_route(pattern), configured);
        for long in [
            "/mcp/{workspace}/{repository}",
            "/api/workspaces/{workspace}/repositories/command",
            "/v1/workspaces/{workspace}/repos/{repository}/commands",
            "/api/workspaces/{workspace}/repositories/{repository}/graph/project",
            "/api/workspaces/{workspace}/memory-namespaces/{namespace}/export",
            "/api/workspaces/{workspace}/memory-namespaces/{namespace}/import",
        ] {
            assert_eq!(limit(long, None), 3600, "{long}");
            assert_eq!(limit(long, Some("600")), 600, "{long}");
        }
        for short in ["/", "/health", "/api/workspaces/{workspace}"] {
            assert_eq!(limit(short, None), 300, "{short}");
            assert_eq!(limit(short, Some("not a number")), 300, "{short}");
            assert_eq!(limit(short, Some("1")), 10, "{short}");
        }
    }
}
