//! Redis/Valkey inference dispatch. The coordinator alone owns sources, permissions and commits.
//! Consumers receive bounded inference requests, never workspace capabilities or provider secrets.
use crate::db::params;
use crate::{
    Error, Result, digest, id,
    jobs::{self, Job, Worker},
    model,
    store::{Store, decode, one, repo, s},
    string,
};
use redis::{
    AsyncCommands,
    streams::{StreamAutoClaimReply, StreamReadReply},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

const REQUEST_TTL_SECS: i64 = 220;
const REPLY_MAX_BYTES: usize = 4 * 1024 * 1024;
// Frozen consumer-group name: a renamed group would be created at "0" and
// re-deliver every entry still in the stream to the workers.
const GROUP: &str = "graphicle-inference-v1";
/// Stores an answer while its request still waits.
const RESULT_LUA: &str = "if redis.call('EXISTS', KEYS[1]) == 1 then return redis.call('SETEX', KEYS[2], tonumber(ARGV[1]), ARGV[2]) else return 0 end";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    pub endpoint: String,
    pub namespace: String,
    #[serde(default)]
    pub username: Option<String>,
    pub credential_ref: String,
}
pub(crate) fn validate(queue: &Queue) -> Result<url::Url> {
    let url = url::Url::parse(&queue.endpoint).map_err(|_| Error::bad("Invalid queue endpoint"))?;
    let local = matches!(
        url.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
    );
    if !(url.scheme() == "rediss" || (url.scheme() == "redis" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::bad(
            "Use a TLS Redis endpoint, or Redis on loopback, with credentials stored separately",
        ));
    }
    if queue.namespace.is_empty()
        || queue.namespace.len() > 80
        || !queue
            .namespace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(Error::bad("Use an alphanumeric queue namespace"));
    }
    Ok(url)
}
fn client_for(queue: &Queue, password: &str) -> Result<(String, redis::Client)> {
    let mut url = validate(queue)?;
    url.set_username(queue.username.as_deref().unwrap_or("default"))
        .map_err(|_| Error::bad("Invalid queue username"))?;
    url.set_password(Some(password))
        .map_err(|_| Error::bad("Invalid queue credential"))?;
    let url_str = url.as_str().to_owned();
    let pool_key = graphicle_memory::text::sha256(url_str.as_bytes());
    static CLIENTS: OnceLock<Mutex<HashMap<String, redis::Client>>> = OnceLock::new();
    let clients = CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = clients.lock()
        && let Some(client) = guard.get(&pool_key)
    {
        return Ok((pool_key, client.clone()));
    }
    let client = redis::Client::open(url_str.as_str())
        .map_err(|_| Error::bad("Invalid queue configuration"))?;
    if let Ok(mut guard) = clients.lock() {
        if guard.len() >= 32 {
            guard.clear();
        }
        guard.insert(pool_key.clone(), client.clone());
    }
    Ok((pool_key, client))
}
async fn connection(queue: &Queue, password: &str) -> Result<redis::aio::MultiplexedConnection> {
    let (_, client) = client_for(queue, password)?;
    tokio::time::timeout(
        Duration::from_secs(10),
        client.get_multiplexed_async_connection(),
    )
    .await
    .map_err(|_| Error::bad("Queue connection timed out"))?
    .map_err(|_| Error::bad("Queue authentication or connection failed"))
}
async fn worker_connection(
    worker: &Worker,
    queue: &Queue,
    password: &str,
) -> Result<(String, redis::aio::MultiplexedConnection)> {
    let (pool_key, client) = client_for(queue, password)?;
    if let Ok(guard) = worker.redis.lock()
        && let Some(conn) = guard.get(&pool_key)
    {
        return Ok((pool_key, conn.clone()));
    }
    let conn = tokio::time::timeout(
        Duration::from_secs(10),
        client.get_multiplexed_async_connection(),
    )
    .await
    .map_err(|_| Error::bad("Queue connection timed out"))?
    .map_err(|_| Error::bad("Queue authentication or connection failed"))?;
    if let Ok(mut guard) = worker.redis.lock() {
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(pool_key.clone(), conn.clone());
    }
    Ok((pool_key, conn))
}
fn evict_worker_connection(worker: &Worker, pool_key: &str) {
    if let Ok(mut guard) = worker.redis.lock() {
        guard.remove(pool_key);
    }
}
fn hmac_secret(namespace: &str, password: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    if let Some(explicit) = std::env::var("GRAPHICLE_REDIS_HMAC_KEY")
        .ok()
        .filter(|v| !v.is_empty())
    {
        hasher.update(b"graphicle-redis-hmac-env-v1\0");
        hasher.update(namespace.as_bytes());
        hasher.update(b"\0");
        hasher.update(explicit.as_bytes());
    } else {
        hasher.update(b"graphicle-redis-hmac-v1\0");
        hasher.update(namespace.as_bytes());
        hasher.update(b"\0");
        hasher.update(password.as_bytes());
    }
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}
fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> String {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for (i, &b) in key.iter().enumerate() {
        ipad[i] ^= b;
        opad[i] ^= b;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let tag = outer.finalize();
    let mut hex = String::with_capacity(64);
    for byte in tag {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}
fn verify_hmac(key: &[u8; 32], message: &[u8], provided: &str) -> bool {
    let expected = hmac_sha256(key, message);
    expected.len() == provided.len() && bool::from(expected.as_bytes().ct_eq(provided.as_bytes()))
}
fn request_signing_bytes(req: &Request) -> Result<Vec<u8>> {
    serde_json::to_vec(&json!([
        req.version,
        req.id,
        req.workspace,
        req.model_key,
        req.model,
        req.request_hash,
        req.output_limit,
        req.expires_at
    ]))
    .map_err(Into::into)
}
fn reply_signing_bytes(env: &ReplyEnvelope) -> Result<Vec<u8>> {
    serde_json::to_vec(&json!([
        env.version,
        env.request_id,
        env.workspace,
        env.model_key,
        env.request_hash,
        env.reply,
        env.error
    ]))
    .map_err(Into::into)
}
fn stream_key(namespace: &str, model_key: &str) -> String {
    format!("{namespace}:requests:{model_key}")
}
fn queue_error(_: redis::RedisError) -> Error {
    Error::bad("Queue operation failed")
}
/// The Redis database a queue lives in, however its address is written: the
/// host without regard to case, one name for this machine, and the default
/// port and database filled in.
fn server_of(queue: &Queue) -> Result<(String, u16, String)> {
    let url = validate(queue)?;
    let host = match url.host_str().unwrap_or_default() {
        "127.0.0.1" | "[::1]" | "::1" => "localhost".into(),
        host => host.trim_end_matches('.').to_ascii_lowercase(),
    };
    let database = match url.path().trim_matches('/') {
        "" => "0",
        database => database,
    };
    Ok((host, url.port().unwrap_or(6379), database.into()))
}
/// Whether a worker has ever listened on `stream`, waiting up to ten seconds
/// for one that is just starting. A queue user who may not ask is not refused.
async fn has_worker(
    conn: &mut redis::aio::MultiplexedConnection,
    stream: &str,
) -> std::result::Result<bool, redis::RedisError> {
    let start = Instant::now();
    loop {
        let groups: std::result::Result<Vec<redis::Value>, _> = redis::cmd("XINFO")
            .arg("GROUPS")
            .arg(stream)
            .query_async(conn)
            .await;
        match groups {
            Ok(groups) if !groups.is_empty() => return Ok(true),
            Ok(_) => {}
            Err(error) if error.detail().is_some_and(|d| d.contains("no such key")) => {}
            Err(error) if error.code().is_some() => return Ok(true),
            Err(error) => return Err(error),
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
/// Store and remove one answer as [`consume`] does, before a request is
/// taken: a queue user without the right to must not cost a model call.
async fn may_store_results(
    conn: &mut redis::aio::MultiplexedConnection,
    namespace: &str,
    consumer: &str,
) -> Result<()> {
    let task_key = format!("{namespace}:request:{consumer}");
    let result_key = format!("{namespace}:result:{consumer}");
    let stored: std::result::Result<(), _> = async {
        let _: () = conn.set_ex(&task_key, "", 10).await?;
        let _: redis::Value = redis::cmd("EVAL")
            .arg(RESULT_LUA)
            .arg(2)
            .arg(&task_key)
            .arg(&result_key)
            .arg(10)
            .arg("")
            .query_async(conn)
            .await?;
        conn.del(&[&task_key, &result_key]).await
    }
    .await;
    stored.map_err(|_| {
        Error::bad(
            "The queue user cannot store results. Give it the Redis permissions listed in docs/configuration.md",
        )
    })
}
pub fn configure(store: &Store, workspace: &str, token: &str, args: &Value) -> Result<Value> {
    store.authorized_read(workspace, token, "admin", |db, p| {
        repo(db, p, string(args, "repository_id", 100)?)?;
        Ok(())
    })?;
    let queue: Queue = serde_json::from_value(args["config"].clone())?;
    let server = server_of(&queue)?;
    store.resolve_credential(workspace, &queue.credential_ref)?;
    store.authorized(workspace, token, "admin", |db, p| {
        let repository = repo(db, p, string(args, "repository_id", 100)?)?;
        let repo_id = s(&repository, "id").to_string();
        // Projects of one workspace may share a queue and its workers.
        let mut stmt = db.prepare(
            "SELECT b.config FROM am_backends b JOIN repo_projects r ON r.id=b.repository_id WHERE b.kind='redis' AND r.workspace_id<>?",
        )?;
        let mut existing = stmt.query([&p.workspace])?;
        while let Some(row) = existing.next()? {
            let cfg_str: String = row.get(0)?;
            if let Ok(other) = serde_json::from_str::<Queue>(&cfg_str)
                && other.namespace.eq_ignore_ascii_case(&queue.namespace)
                && server_of(&other).is_ok_and(|other| other == server)
            {
                return Err(Error::bad(
                    "This queue namespace is not available. Choose another one",
                ));
            }
        }
        db.execute(
            "INSERT INTO am_backends VALUES(?,?,?) ON CONFLICT(repository_id,kind) DO UPDATE SET config=excluded.config",
            params![repo_id, "redis", serde_json::to_string(&queue)?],
        )?;
        Ok(json!({"configured":true,"dispatch":"explicit per job","source_authority":"coordinator"}))
    })
}
#[derive(Serialize, Deserialize)]
struct Request {
    version: u32,
    id: String,
    #[serde(default)]
    workspace: String,
    request_hash: String,
    model_key: String,
    model: String,
    instructions: String,
    input: Value,
    schema: Value,
    output_limit: usize,
    expires_at: i64,
    #[serde(default)]
    hmac: String,
}
#[derive(Serialize, Deserialize)]
struct ReplyEnvelope {
    #[serde(default = "reply_version")]
    version: u32,
    request_id: String,
    #[serde(default)]
    workspace: String,
    #[serde(default)]
    model_key: String,
    request_hash: String,
    #[serde(default)]
    reply: Option<model::Reply>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    hmac: String,
}
fn reply_version() -> u32 {
    1
}
pub async fn generate(
    worker: &Worker,
    job: &Job,
    profile: &model::Profile,
    instructions: &str,
    input: &Value,
    schema: &Value,
    output_limit: usize,
) -> Result<model::Reply> {
    let queue: Queue = jobs::guarded_read(&worker.store, job, |db, _, _| {
        let mut row = one(
            db,
            "SELECT config FROM am_backends WHERE repository_id=? AND kind='redis'",
            [&job.repository],
        )?
        .ok_or_else(|| Error::bad("Configure a distributed queue for this project"))?;
        decode(&mut row, "config")?;
        Ok(serde_json::from_value(row["config"].clone())?)
    })?;
    let password = worker
        .store
        .resolve_credential(&job.workspace, &queue.credential_ref)?;
    let secret = hmac_secret(&queue.namespace, &password);
    let (pool_key, mut conn) = worker_connection(worker, &queue, &password).await?;
    // The queue is on the way to a model: what it holds is already clean.
    let input = &crate::outgoing::value(input);
    let identifier = id();
    let model_key = model::key(profile);
    let request_hash = digest(&json!([
        model_key,
        instructions,
        input,
        schema,
        output_limit
    ]));
    let mut request = Request {
        version: 1,
        id: identifier.clone(),
        workspace: job.workspace.clone(),
        request_hash: request_hash.clone(),
        model_key: model_key.clone(),
        model: profile.model.clone(),
        instructions: instructions.into(),
        input: input.clone(),
        schema: schema.clone(),
        output_limit,
        expires_at: chrono::Utc::now().timestamp() + REQUEST_TTL_SECS,
        hmac: String::new(),
    };
    request.hmac = hmac_sha256(&secret, &request_signing_bytes(&request)?);
    let body = serde_json::to_string(&request)?;
    if body.len() > 1024 * 1024 {
        return Err(Error::bad("Distributed inference request exceeds 1 MiB"));
    }
    let stream = stream_key(&queue.namespace, &model_key);
    let task_key = format!("{}:request:{identifier}", queue.namespace);
    let result_key = format!("{}:result:{identifier}", queue.namespace);
    let length: usize = match conn.xlen(&stream).await {
        Ok(len) => len,
        Err(err) => {
            evict_worker_connection(worker, &pool_key);
            return Err(queue_error(err));
        }
    };
    if length >= 1000 {
        return Err(Error::bad("Distributed queue is full"));
    }
    match has_worker(&mut conn, &stream).await {
        Ok(true) => {}
        Ok(false) => {
            return Err(Error::bad(
                "No queue worker serves this model. Start graphicle redis-worker of the same release with the same model profile",
            ));
        }
        Err(err) => {
            evict_worker_connection(worker, &pool_key);
            return Err(queue_error(err));
        }
    }
    let enqueue_res: std::result::Result<(), _> = redis::pipe()
        .atomic()
        .cmd("SET")
        .arg(&task_key)
        .arg(&body)
        .arg("EX")
        .arg(240)
        .ignore()
        .cmd("XADD")
        .arg(&stream)
        .arg("*")
        .arg("request")
        .arg(&identifier)
        .ignore()
        .query_async(&mut conn)
        .await;
    if let Err(err) = enqueue_res {
        evict_worker_connection(worker, &pool_key);
        return Err(queue_error(err));
    }
    const RENEW_INTERVAL: Duration = Duration::from_secs(45);
    let start = Instant::now();
    let mut last_renewed = Instant::now();
    loop {
        let check = if last_renewed.elapsed() >= RENEW_INTERVAL {
            let renewed = jobs::guarded(&worker.store, job, |db, _, _| jobs::renew(db, job));
            if renewed.is_ok() {
                last_renewed = Instant::now();
            }
            renewed
        } else {
            jobs::active_lightweight(&worker.store, job)
        };
        if let Err(error) = check {
            let _: std::result::Result<usize, _> = conn.del(&[&task_key, &result_key]).await;
            return Err(error);
        }
        let result: Option<String> = match conn.get_del(&result_key).await {
            Ok(v) => v,
            Err(err) => {
                evict_worker_connection(worker, &pool_key);
                let _: std::result::Result<usize, _> = conn.del(&[&task_key, &result_key]).await;
                return Err(queue_error(err));
            }
        };
        if let Some(result) = result {
            let _: std::result::Result<usize, _> = conn.del(&[&task_key, &result_key]).await;
            if result.len() > REPLY_MAX_BYTES {
                return Err(Error::bad("Distributed result exceeds limits"));
            }
            let env: ReplyEnvelope = serde_json::from_str(&result)?;
            if env.version != 1
                || env.request_id != identifier
                || env.workspace != job.workspace
                || env.model_key != model_key
                || env.request_hash != request_hash
                || !verify_hmac(&secret, &reply_signing_bytes(&env)?, &env.hmac)
            {
                return Err(Error::bad("Distributed result authentication mismatch"));
            }
            if let Some(error) = env.error {
                if env.reply.is_some() {
                    return Err(Error::bad("Distributed result malformed"));
                }
                return Err(Error::bad(error));
            }
            let reply = env
                .reply
                .ok_or_else(|| Error::bad("Distributed result missing reply"))?;
            if reply.output_tokens > output_limit
                || reply.input_tokens > profile.input_limit.saturating_mul(2).max(output_limit)
                || reply.model.is_empty()
                || reply.model.len() > 200
                || reply.elapsed_ms > 600_000
                || reply.text.len() > REPLY_MAX_BYTES
            {
                return Err(Error::bad(
                    "Distributed result violated model budget bounds",
                ));
            }
            return Ok(reply);
        }
        if start.elapsed() > Duration::from_secs(225) {
            let _: std::result::Result<usize, _> = conn.del(&[&task_key, &result_key]).await;
            return Err(Error::bad(
                "Distributed inference timed out; provider usage may be unknown",
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn ack_and_del(
    conn: &mut redis::aio::MultiplexedConnection,
    stream: &str,
    group: &str,
    entry_id: &str,
) -> Result<()> {
    let _: () = redis::pipe()
        .atomic()
        .cmd("XACK")
        .arg(stream)
        .arg(group)
        .arg(entry_id)
        .ignore()
        .cmd("XDEL")
        .arg(stream)
        .arg(entry_id)
        .ignore()
        .query_async(conn)
        .await
        .map_err(queue_error)?;
    Ok(())
}

pub async fn consume(
    queue: &Queue,
    password: &str,
    profile: &model::Profile,
    credential: Option<&str>,
    once: bool,
) -> Result<Value> {
    let mut conn = connection(queue, password).await?;
    let secret = hmac_secret(&queue.namespace, password);
    let expected_model_key = model::key(profile);
    let stream = stream_key(&queue.namespace, &expected_model_key);
    let group = GROUP;
    let consumer = id();
    let create: std::result::Result<(), _> = redis::cmd("XGROUP")
        .arg("CREATE")
        .arg(&stream)
        .arg(group)
        .arg("0")
        .arg("MKSTREAM")
        .query_async(&mut conn)
        .await;
    if let Err(error) = create
        && error.code() != Some("BUSYGROUP")
    {
        return Err(queue_error(error));
    }
    may_store_results(&mut conn, &queue.namespace, &consumer).await?;
    let client = model::client()?;
    let mut processed = 0usize;
    let loop_result: Result<Value> = async {
        loop {
            // Requests expire after 220 seconds. Reap abandoned deliveries after five
            // minutes without repeating a possibly billed model call.
            let abandoned: StreamAutoClaimReply = redis::cmd("XAUTOCLAIM")
                .arg(&stream)
                .arg(group)
                .arg(&consumer)
                .arg(300000)
                .arg("0-0")
                .arg("COUNT")
                .arg(100)
                .query_async(&mut conn)
                .await
                .map_err(queue_error)?;
            for entry in abandoned.claimed {
                ack_and_del(&mut conn, &stream, group, &entry.id).await?;
            }
            let read: StreamReadReply = redis::cmd("XREADGROUP")
                .arg("GROUP")
                .arg(group)
                .arg(&consumer)
                .arg("COUNT")
                .arg(1)
                .arg("BLOCK")
                .arg(1000)
                .arg("STREAMS")
                .arg(&stream)
                .arg(">")
                .query_async(&mut conn)
                .await
                .map_err(queue_error)?;
            if read.keys.is_empty() {
                if once {
                    return Ok(json!({"processed": processed}));
                }
                continue;
            }
            for stream_item in read.keys {
                for item in stream_item.ids {
                    let Some(identifier) = item
                        .map
                        .get("request")
                        .and_then(|v| redis::from_redis_value::<String>(v).ok())
                        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    else {
                        ack_and_del(&mut conn, &stream, group, &item.id).await?;
                        continue;
                    };
                    let task_key = format!("{}:request:{identifier}", queue.namespace);
                    let result_key = format!("{}:result:{identifier}", queue.namespace);
                    let lock_key = format!("{}:claim:{identifier}", queue.namespace);
                    let claim: Option<String> = redis::cmd("SET")
                        .arg(&lock_key)
                        .arg(&consumer)
                        .arg("NX")
                        .arg("EX")
                        .arg(300)
                        .query_async(&mut conn)
                        .await
                        .map_err(queue_error)?;
                    if claim.is_some() {
                        let body: Option<String> = conn.get(&task_key).await.map_err(queue_error)?;
                        if let Some(body) = body {
                            let parsed = if body.len() <= 1024 * 1024 {
                                serde_json::from_str::<Request>(&body).ok()
                            } else {
                                None
                            };
                            if let Some(request) = parsed {
                                let computed = digest(&json!([
                                    request.model_key,
                                    request.instructions,
                                    request.input,
                                    request.schema,
                                    request.output_limit
                                ]));
                                let now_ts = chrono::Utc::now().timestamp();
                                let sig_ok = request_signing_bytes(&request)
                                    .is_ok_and(|bytes| verify_hmac(&secret, &bytes, &request.hmac));
                                let valid = sig_ok
                                    && request.version == 1
                                    && request.id == identifier
                                    && !request.workspace.is_empty()
                                    && request.request_hash == computed
                                    && request.model_key == expected_model_key
                                    && request.model == profile.model
                                    && request.output_limit >= 64
                                    && request.output_limit <= profile.output_limit
                                    && request.expires_at > now_ts
                                    && request.expires_at <= now_ts + REQUEST_TTL_SECS + 120;
                                let result = if valid {
                                    let remaining = (request.expires_at - now_ts).max(1) as u64;
                                    tokio::time::timeout(
                                        Duration::from_secs(remaining.min(180)),
                                        model::generate_with_credential(
                                            &client,
                                            profile,
                                            &request.instructions,
                                            &request.input,
                                            &request.schema,
                                            request.output_limit,
                                            credential,
                                        ),
                                    )
                                    .await
                                    .unwrap_or_else(|_| {
                                        Err(Error::bad("Worker model request timed out"))
                                    })
                                } else {
                                    Err(Error::bad(
                                        "Worker rejected an expired, altered or mismatched model request",
                                    ))
                                };
                                let mut env = match result {
                                    Ok(reply) => ReplyEnvelope {
                                        version: 1,
                                        request_id: identifier.clone(),
                                        workspace: request.workspace.clone(),
                                        model_key: expected_model_key.clone(),
                                        request_hash: request.request_hash.clone(),
                                        reply: Some(reply),
                                        error: None,
                                        hmac: String::new(),
                                    },
                                    Err(error) => ReplyEnvelope {
                                        version: 1,
                                        request_id: identifier.clone(),
                                        workspace: request.workspace.clone(),
                                        model_key: expected_model_key.clone(),
                                        request_hash: request.request_hash.clone(),
                                        reply: None,
                                        error: Some(error.message),
                                        hmac: String::new(),
                                    },
                                };
                                env.hmac = hmac_sha256(&secret, &reply_signing_bytes(&env)?);
                                let payload = serde_json::to_string(&env)?;
                                let _: redis::Value = redis::cmd("EVAL")
                                    .arg(RESULT_LUA)
                                    .arg(2)
                                    .arg(&task_key)
                                    .arg(&result_key)
                                    .arg(300)
                                    .arg(payload)
                                    .query_async(&mut conn)
                                    .await
                                    .map_err(queue_error)?;
                                processed += 1;
                            }
                        }
                        // Keep lock_key as a 300s tombstone against redelivery double-billing.
                        let _: usize = conn.del(&task_key).await.map_err(queue_error)?;
                    }
                    ack_and_del(&mut conn, &stream, group, &item.id).await?;
                }
            }
            if once {
                return Ok(json!({"processed": processed}));
            }
        }
    }
    .await;
    let _: std::result::Result<usize, _> = redis::cmd("XGROUP")
        .arg("DELCONSUMER")
        .arg(&stream)
        .arg(group)
        .arg(&consumer)
        .query_async(&mut conn)
        .await;
    loop_result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queue_server_is_the_same_however_its_address_is_written() {
        let server = |endpoint: &str| {
            server_of(&Queue {
                endpoint: endpoint.into(),
                namespace: "ns".into(),
                username: None,
                credential_ref: "secret:x".into(),
            })
            .unwrap()
        };
        let one = server("rediss://queue.example.com");
        for same in [
            "rediss://QUEUE.example.com:6379/",
            "rediss://queue.example.com./0",
        ] {
            assert_eq!(server(same), one, "{same}");
        }
        for other in [
            "rediss://queue.example.com:6380",
            "rediss://queue.example.com/1",
        ] {
            assert_ne!(server(other), one, "{other}");
        }
        assert_eq!(
            server("redis://127.0.0.1:6379/0"),
            server("redis://localhost")
        );
    }

    #[test]
    fn hmac_and_stream_key_reject_tampering() {
        let secret = hmac_secret("ws-ns", "queue-secret-pass");
        let req = Request {
            version: 1,
            id: "0123456789abcdef0123456789abcdef".into(),
            workspace: "ws-1".into(),
            request_hash: "abcd".into(),
            model_key: "mkey1".into(),
            model: "gpt-test".into(),
            instructions: "sys".into(),
            input: json!("user"),
            schema: json!({"type": "object"}),
            output_limit: 512,
            expires_at: 1_900_000_000,
            hmac: String::new(),
        };
        let tag = hmac_sha256(&secret, &request_signing_bytes(&req).unwrap());
        assert!(verify_hmac(
            &secret,
            &request_signing_bytes(&req).unwrap(),
            &tag
        ));
        let mut tampered = req;
        tampered.workspace = "ws-2".into();
        assert!(!verify_hmac(
            &secret,
            &request_signing_bytes(&tampered).unwrap(),
            &tag
        ));
        assert_ne!(stream_key("ns-a", "model-a"), stream_key("ns-a", "model-b"));
    }
}
