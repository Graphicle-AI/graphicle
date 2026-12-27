//! One scan of a remote connector: list the source, read each item, make the
//! result current. A scan may take several jobs; its place is the cursor.
//!
//! What a failed item means for its stored document ([`Trouble`]):
//! - the provider has it no more (404, 410): the document is removed;
//! - the provider refuses it (403): it is withheld at once, alone;
//! - a passing fault: it is read again after the other items, and if it still
//!   fails the stored copy stays;
//! - it cannot be read as text: the stored copy stays.
//!
//! None of the last three counts as deleted, and each is listed in the
//! result under `skipped` with its reason. Only what concerns the whole
//! source stops a scan: the account, a rate limit, a provider that answers
//! nothing, or this machine. It goes on from there at the time the cursor
//! records ([`note_failure`]).
use super::*;

/// Faults in a row after which the provider counts as down.
const FAULTS: usize = 3;
/// The most requests of one connector job.
const MAX_REQUESTS: usize = 256;
/// The longest wait a provider can ask for: one day.
const MAX_WAIT: u64 = 86400;
/// How the keys of the Slack answers a scan remembers start
/// (`super::slack_fact`).
pub(super) const SLACK_FACT: &str = "slack-fact:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trouble {
    /// The job, its budget, a rate limit, the store or the credential.
    Stop,
    /// The provider refuses the account.
    Unauthorized,
    /// The provider refuses this item.
    Denied,
    /// The provider has this item no more.
    Gone,
    /// It may work the next time.
    Temporary,
    /// This item cannot be stored as it is.
    Unusable,
}
fn trouble(error: &Error) -> Trouble {
    match error.status {
        StatusCode::UNAUTHORIZED => Trouble::Unauthorized,
        StatusCode::GONE => Trouble::Gone,
        TEMPORARY => Trouble::Temporary,
        StatusCode::BAD_REQUEST => match provider_status(error) {
            Some(401) => Trouble::Unauthorized,
            Some(403 | 451) => Trouble::Denied,
            Some(404 | 410) => Trouble::Gone,
            _ if error.message == SLACK_DECLINED => Trouble::Denied,
            _ => Trouble::Unusable,
        },
        _ => Trouble::Stop,
    }
}
/// Whether a failed request ends the run, whatever it was for.
pub(super) fn stops(error: &Error) -> bool {
    matches!(trouble(error), Trouble::Stop | Trouble::Unauthorized)
}
fn out_of_budget(error: &Error) -> bool {
    error.message.starts_with(BUDGET)
}

/// The staging area of what `scan` has listed and not read yet: the listed
/// text, by document id, beside the staged documents and outside the cursor.
pub(super) fn shelf(scan: &str) -> String {
    format!("{scan}:listed")
}
/// Marks an item of the cursor whose listed text is on the [`shelf`]. No
/// provider's own field is called so.
const SHELVED: &str = "$shelved";

// ---------------------------------------------------------------------------
// The stored copy

/// The store's present copy of a listed document.
pub(crate) struct Stored(Value);
impl Stored {
    fn load(db: &Connection, repository: &str, connector: &str, id: &str) -> Result<Option<Self>> {
        let Some(mut row) = one(
            db,
            "SELECT id,content,metadata FROM am_connector_docs WHERE connector_id=? AND id=? AND present=1",
            params![connector, id],
        )?
        else {
            return Ok(None);
        };
        decode(&mut row, "metadata")?;
        // A document whose original is no longer held is read again with it.
        if let Some(sha) = row["metadata"]["provider_metadata"]["original_sha256"].as_str() {
            let held = one(
                db,
                "SELECT sha256 FROM am_original_documents WHERE repository_id=? AND source_id=? AND sha256=?",
                params![
                    repository,
                    crate::invalidation::connector_document_id(connector, id),
                    sha
                ],
            )?;
            if held.is_none() {
                row["metadata"]["provider_metadata"]["revision"] = Value::Null;
            }
        }
        Ok(Some(Self(row)))
    }
    pub(super) fn content(&self) -> &str {
        s(&self.0, "content")
    }
    /// The provider's mark of the version the copy was read from. Copies of
    /// earlier versions of this program have none and are read once more.
    pub(super) fn revision(&self) -> Option<&str> {
        self.metadata()["revision"].as_str()
    }
    pub(super) fn metadata(&self) -> &Value {
        &self.0["metadata"]["provider_metadata"]
    }
    /// The copy as a document to stage again.
    pub(super) fn document(&self) -> Value {
        let metadata = &self.0["metadata"];
        json!({"id":self.0["id"],"title":metadata["title"],"content":self.0["content"],"url":metadata["url"],
            "source_timestamp":metadata["source_timestamp"],"metadata":self.metadata(),"code_spans":metadata["code_spans"]})
    }
    /// The copy, when `item` (a listed item, or a provider's description of
    /// it) names the version the copy was read from. What the description
    /// tells beside the text is taken from it.
    pub(super) fn unchanged(&self, connector: &Value, item: &Value) -> Option<Value> {
        let kind = s(connector, "kind");
        let now = revision(kind, item);
        if now.is_null() || now.as_str() != self.revision() {
            return None;
        }
        let mut document = self.document();
        match kind {
            "github" if item["type"] == "file" => {
                document["url"] =
                    json!(github_file_url(s(&connector["config"], "repository"), item));
                document["metadata"]["git_commit"] = item["commit"].clone();
            }
            "gdrive" => {
                document["title"] = item["name"].clone();
                document["url"] = item["webViewLink"].clone();
                document["metadata"]["updated_at"] = item["modifiedTime"].clone();
            }
            _ => {}
        }
        Some(document)
    }
}

/// What tells one version of an item from the next, in the provider's own
/// terms, or null when they do not tell: a changed item always changes it.
/// The leading number is the version of this program's conversion to text;
/// raise it when stored copies must be converted again.
///
/// Slack has none: an edited reply does not show in the channel's history.
pub(crate) fn revision(kind: &str, item: &Value) -> Value {
    match kind {
        "github" if item["type"] == "file" => match item["value"]["sha"].as_str() {
            Some(sha) => json!(format!("1:{sha}")),
            None => Value::Null,
        },
        // Everything the document says beside its comments, whose changes
        // move `updated_at`, to the second: one more change in the second it
        // was read in would not show.
        "github" if settled(s(&item["value"], "updated_at")) => {
            json!(format!("1:{}", digest(&issue(&item["value"]))))
        }
        "jira" if item["fields"]["updated"].is_string() => {
            json!(format!("1:{}", digest(&item["fields"])))
        }
        "confluence" => match item["version"]["number"].as_u64() {
            Some(number) => json!(format!("1:{number}:{}", s(&item["version"], "createdAt"))),
            None => Value::Null,
        },
        // The cells of a sheet can change without it: another sheet's, a
        // price, today's date.
        "gdrive" if item["mimeType"] == "application/vnd.google-apps.spreadsheet" => Value::Null,
        "gdrive" if item["capabilities"]["canDownload"] != false => {
            // Google's own formats have no checksum; `version` counts every
            // change on the server. A modification time alone can be set.
            let mark = item["md5Checksum"].as_str().map(|sum| format!("md5:{sum}"));
            let mark = mark.or_else(|| {
                let version = item["version"].as_str().filter(|v| !v.is_empty())?;
                Some(format!("version:{version}:{}", s(item, "modifiedTime")))
            });
            match mark {
                // The type and the name choose the parser.
                Some(mark) => json!(format!(
                    "1:{}",
                    digest(&json!([mark, item["mimeType"], item["name"]]))
                )),
                None => Value::Null,
            }
        }
        _ => Value::Null,
    }
}

/// Whether a time the provider gives to the second is over.
fn settled(time: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(time).is_ok_and(|time| {
        chrono::Utc::now().signed_duration_since(time) > chrono::Duration::seconds(5)
    })
}

// ---------------------------------------------------------------------------
// Listed items

/// The fields of a listed GitHub issue that its document is made of.
fn issue(value: &Value) -> Value {
    let mut out = json!({"user":{"login":value["user"]["login"]},"pull_request":value["pull_request"].is_object().then(|| json!({}))});
    for field in [
        "number",
        "title",
        "body",
        "state",
        "comments",
        "created_at",
        "updated_at",
        "html_url",
    ] {
        out[field] = value[field].clone();
    }
    out
}

/// The id of the document a listed item becomes; `None` for the items of a
/// source that does not say (`extension::Source::document_id`).
fn document_id(connector: &Value, item: &Value) -> Option<String> {
    let text = |value: &Value| {
        value
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 500)
            .map(str::to_string)
    };
    if item[SHELVED] == true {
        return text(&item["id"]);
    }
    let repository = s(&connector["config"], "repository");
    match s(connector, "kind") {
        "github" if item["type"] == "file" => text(&json!(format!(
            "{repository}:file:{}",
            item["value"]["path"].as_str()?
        ))),
        "github" => text(&json!(format!(
            "{repository}:issue:{}",
            item["value"]["number"].as_u64()?
        ))),
        "slack" => text(&json!(format!(
            "{}:{}",
            item["channel"].as_str()?,
            item["ts"].as_str()?
        ))),
        "jira" => text(&item["key"]),
        "notion" | "gdrive" | "confluence" => text(&item["id"]),
        kind => crate::extension::installed()
            .source(kind)?
            .document_id(item),
    }
}

/// A listed item as the cursor keeps it, and the text it was listed with,
/// which waits on the [`shelf`]: the cursor is written again after every
/// document.
fn split(connector: &Value, item: Value) -> (Value, Option<Value>) {
    let id = document_id(connector, &item);
    match (s(connector, "kind"), id) {
        ("github", Some(id)) if item["type"] == "issue" => (
            json!({"type":"issue","id":id,"value":{"number":item["value"]["number"]},(SHELVED):true}),
            Some(json!({"type":"issue","value":issue(&item["value"])})),
        ),
        ("slack", Some(id)) => (
            json!({"channel":item["channel"],"ts":item["ts"],"id":id,(SHELVED):true}),
            Some(item),
        ),
        ("jira", Some(id)) => (json!({"key":id,"id":id,(SHELVED):true}), Some(item)),
        ("confluence", Some(id)) => (
            json!({"id":id,"title":item["title"],"version":{"number":item["version"]["number"],"createdAt":item["version"]["createdAt"]}}),
            None,
        ),
        ("github", _) if item["type"] == "file" => (
            json!({"type":"file","value":{"path":item["value"]["path"],"sha":item["value"]["sha"],"size":item["value"]["size"]},"commit":item["commit"]}),
            None,
        ),
        _ => (item, None),
    }
}

// ---------------------------------------------------------------------------
// The scan

pub async fn sync(worker: &Worker, job: &Job) -> Result<Value> {
    let mut connector = jobs::guarded(&worker.store, job, |db, _, _| {
        one(
            db,
            "SELECT * FROM am_connectors WHERE repository_id=? AND id=? AND state='active'",
            params![job.repository, string(&job.payload, "connector_id", 100)?],
        )?
        .ok_or_else(|| Error::bad("Connector unavailable"))
    })?;
    decode(&mut connector, "config")?;
    decode(&mut connector, "cursor")?;
    if connector["kind"] == "jsonl" {
        return Err(Error::bad("Use document import for JSONL sources"));
    }
    if connector["config"]["permission_mode"] == "provider" && !provider_permission_sync() {
        return Err(Error::bad(PROVIDER_SYNC_UNAVAILABLE));
    }
    let configuration = digest(&connector["config"]);
    let fresh = json!({"scan_id":id(),"config_hash":configuration,"items":[],"list_cursor":null,"listed":false,"index":0});
    let pending = connector["cursor"].is_object();
    let mut cursor = if pending && connector["cursor"]["config_hash"] == configuration {
        connector["cursor"].clone()
    } else {
        if pending {
            // The configuration changed under this scan (`connector.observe`
            // does that): what it holds answers another question.
            jobs::guarded(&worker.store, job, |db, _, _| {
                ensure_connector(db, &connector)?;
                db.execute(
                    "DELETE FROM am_connector_stage WHERE connector_id=?",
                    [s(&connector, "id")],
                )?;
                write_cursor(db, &connector, &fresh)
            })?;
        }
        fresh.clone()
    };
    let result = scan(worker, job, &connector, &mut cursor).await;
    if let Err(error) = &result {
        // The failure itself is what the job reports.
        let _ = note_failure(worker, job, &connector, &fresh, error);
    }
    result
}

fn base_url(worker: &Worker, connector: &Value) -> Result<String> {
    let kind = s(connector, "kind");
    let default = match kind {
        "github" => "https://api.github.com".to_string(),
        "slack" => "https://slack.com/api".to_string(),
        "notion" => "https://api.notion.com/v1".to_string(),
        "gdrive" => "https://www.googleapis.com/drive/v3".to_string(),
        "jira" | "confluence" => string(&connector["config"], "base_url", 2000)?.to_string(),
        _ => match crate::extension::installed().source(kind) {
            Some(source) => source.base_url(&connector["config"])?,
            None => return Err(Error::bad("Unknown source connector")),
        },
    };
    let base = worker
        .config
        .connector_endpoints
        .get(kind)
        .cloned()
        .unwrap_or(default);
    model::checked_url_for(&base, model::is_hosted())?;
    Ok(base)
}

async fn scan(worker: &Worker, job: &Job, connector: &Value, cursor: &mut Value) -> Result<Value> {
    let scan = s(cursor, "scan_id").to_string();
    let limit = integer(&job.payload, "max_requests", 64, MAX_REQUESTS)?.max(1);
    let scheduled = job.payload["scheduled"] == true;
    let mut remote = Remote {
        worker,
        job,
        connector,
        base: base_url(worker, connector)?,
        calls: 0,
        limit: if scheduled && cursor["large"] == true {
            MAX_REQUESTS
        } else {
            limit
        },
        permissions: cursor["facts"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        last_renewed: None,
    };
    let mut staged_bytes: usize = match cursor["staged_bytes"].as_u64() {
        Some(bytes) => usize::try_from(bytes).unwrap_or(usize::MAX),
        None => jobs::guarded_read(&worker.store, job, |db, _, _| {
            let bytes: i64 = db.query_row(
                "SELECT coalesce(sum(octet_length(content)),0) FROM am_connector_stage WHERE connector_id=? AND scan_id!=?",
                params![s(connector, "id"), shelf(&scan)],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(bytes).unwrap_or(0))
        })?,
    };
    // Whether the provider answered in this run, and its faults since.
    let mut answered = false;
    let mut faults = 0;
    let mut known: BTreeSet<String> = if cursor["listed"] == true {
        BTreeSet::new()
    } else {
        items(cursor)
            .iter()
            .filter_map(|item| document_id(connector, item))
            .collect()
    };
    while cursor["listed"] != true && remote.calls < remote.limit {
        let before = remote.calls;
        let (found, next) = match listing(&mut remote, &cursor["list_cursor"]).await {
            Ok(page) => page,
            // The rest of this page's requests wait for the next run.
            Err(error) if out_of_budget(&error) && before > 0 => break,
            Err(error) => {
                if trouble(&error) == Trouble::Unauthorized
                    || matches!(provider_status(&error), Some(403 | 451))
                {
                    withhold(worker, job, connector)?;
                }
                return Err(error);
            }
        };
        answered |= remote.calls > before;
        jobs::guarded(&worker.store, job, |db, _, _| {
            ensure_connector(db, connector)?;
            for item in found {
                let id = document_id(connector, &item);
                let (item, text) = split(connector, item);
                if let (Some(id), Some(text)) = (&id, text) {
                    // A forgotten document's text is not even kept aside.
                    if crate::deletion::forgotten(db, s(connector, "id"), id)? {
                        continue;
                    }
                    put_aside(db, connector, &scan, id, &text)?;
                }
                // Items move between pages while a list is read.
                if id.is_none_or(|id| known.insert(id)) {
                    cursor["items"]
                        .as_array_mut()
                        .ok_or_else(|| Error::bad("Invalid scan cursor"))?
                        .push(item);
                }
            }
            let cap = crate::limits::current().connector_documents;
            if items(cursor).len() > cap {
                return Err(Error::bad(format!(
                    "Source listing exceeds {} documents; narrow the source's scope, or raise the limit with {}",
                    crate::limits::grouped(cap),
                    crate::limits::raise("connector_documents")
                )));
            }
            cursor["listed"] = json!(next.is_null());
            cursor["list_cursor"] = next;
            if remote.calls > before {
                progress(cursor);
            }
            write_cursor(db, connector, cursor)
        })?;
    }
    while cursor["listed"] == true && remote.calls < remote.limit {
        let index = cursor["index"].as_u64().unwrap_or(0) as usize;
        // The items in their order, then those a passing fault put off.
        let (position, again) = if index < items(cursor).len() {
            (index, false)
        } else if let Some(position) = cursor["deferred"][0].as_u64() {
            (position as usize, true)
        } else {
            break;
        };
        let item = items(cursor)
            .get(position)
            .cloned()
            .ok_or_else(|| Error::bad("Invalid scan cursor"))?;
        let id = document_id(connector, &item);
        let before = remote.calls;
        let read = read_item(&mut remote, &scan, &item, id.as_deref()).await;
        let learned = keep_facts(&remote, cursor);
        // The fault that puts this item off until the others are read.
        let mut fault = None;
        let outcome = match read {
            Ok(document) => {
                if remote.calls > before {
                    answered = true;
                    faults = 0;
                    progress(cursor);
                }
                Some(Outcome::Read(document))
            }
            Err(error) => match trouble(&error) {
                Trouble::Stop if out_of_budget(&error) => {
                    // The next run starts with this item and a whole budget.
                    if before > 0 || learned {
                        save(worker, job, connector, cursor)?;
                        break;
                    }
                    // It had one, and needs more.
                    if remote.limit < MAX_REQUESTS && scheduled {
                        cursor["large"] = json!(true);
                        save(worker, job, connector, cursor)?;
                        break;
                    }
                    let label = match item_label(&item) {
                        Value::String(label) => label,
                        Value::Null => "One document".to_string(),
                        label => label.to_string(),
                    };
                    let error = Error::bad(format!(
                        "{label} needs more than {} requests; the most a sync can make is max_requests {MAX_REQUESTS}",
                        remote.limit
                    ));
                    if remote.limit < MAX_REQUESTS {
                        return Err(local(error));
                    }
                    Some(Outcome::Skipped(error, Fate::Kept))
                }
                Trouble::Stop => {
                    if learned {
                        save(worker, job, connector, cursor)?;
                    }
                    return Err(error);
                }
                // Without the document's id the refusal cannot be held to it.
                Trouble::Unauthorized => {
                    withhold(worker, job, connector)?;
                    return Err(error);
                }
                Trouble::Denied if id.is_none() => {
                    withhold(worker, job, connector)?;
                    return Err(error);
                }
                Trouble::Denied => Some(Outcome::Skipped(error, Fate::Withheld)),
                Trouble::Gone => Some(Outcome::Skipped(error, Fate::Removed)),
                Trouble::Unusable => Some(Outcome::Skipped(error, Fate::Kept)),
                Trouble::Temporary => {
                    faults += 1;
                    if !again {
                        fault = Some(error);
                        None
                    } else if (answered && faults < FAULTS)
                        || (cursor["failures"].as_u64().unwrap_or(0) >= FAULTS as u64
                            && cursor["reached"].is_string())
                    {
                        // The provider answers, or did in this scan and run
                        // after run it fails on what is left: these items
                        // must not hold up the rest for ever.
                        Some(Outcome::Skipped(error, Fate::Kept))
                    } else {
                        return Err(error);
                    }
                }
            },
        };
        if let Some(Outcome::Skipped(error, _)) = &outcome
            && matches!(
                trouble(error),
                Trouble::Denied | Trouble::Gone | Trouble::Unusable
            )
            && remote.calls > before
        {
            answered = true;
            faults = 0;
            progress(cursor);
        }
        jobs::guarded(&worker.store, job, |db, _, _| {
            ensure_connector(db, connector)?;
            jobs::renew(db, job)?;
            match outcome {
                Some(outcome) => settle(
                    db,
                    connector,
                    &scan,
                    cursor,
                    SettleItem {
                        item: &item,
                        id: id.as_deref(),
                        outcome,
                    },
                    &mut staged_bytes,
                )?,
                None => push(cursor, "deferred", json!(position)),
            }
            if again {
                if let Some(deferred) = cursor["deferred"].as_array_mut() {
                    deferred.remove(0);
                }
            } else {
                cursor["index"] = json!(index + 1);
            }
            cursor["staged_bytes"] = json!(staged_bytes);
            if position % ROOM_EVERY == ROOM_EVERY - 1 {
                snapshot_room(db, connector, &scan)?;
            }
            write_cursor(db, connector, cursor)
        })?;
        if let Some(error) = fault
            && faults >= FAULTS
        {
            return Err(error);
        }
    }
    let complete = cursor["listed"] == true
        && cursor["index"].as_u64().unwrap_or(0) as usize == items(cursor).len()
        && cursor["deferred"].as_array().is_none_or(Vec::is_empty);
    let generation = if complete {
        // An item whose document has no known id was kept: which of the
        // absent documents it was cannot be told, so none is removed.
        let full = cursor["keep_all"] != true;
        let kept: BTreeSet<String> = cursor["kept"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_string))
            .collect();
        Some(jobs::guarded(&worker.store, job, |db, p, _| {
            ensure_connector(db, connector)?;
            snapshot_room(db, connector, &scan)?;
            let generation = activate(db, connector, &scan, full, &kept)?;
            // The documents are as fresh as the provider's last answer, which
            // is long ago when the scan ended on items it kept failing on.
            if let Some(reached) = cursor["reached"].as_str() {
                db.execute(
                    "UPDATE am_connectors SET last_sync=? WHERE id=?",
                    params![reached, s(connector, "id")],
                )?;
            }
            crate::doc_links::after_sync(db, &job.repository, s(connector, "id"), p)?;
            Ok(generation)
        })?)
    } else {
        None
    };
    let mut result = json!({"connector_id":connector["id"],"complete":complete,"staged_documents":cursor["index"],"listed_documents":items(cursor).len(),"requests":remote.calls,"generation":generation,"provider_permissions_synced":complete&&connector["config"]["permission_mode"]=="provider"});
    if cursor["skipped_count"].as_u64().unwrap_or(0) > 0 {
        result["skipped"] = cursor["skipped"].clone();
        result["skipped_count"] = cursor["skipped_count"].clone();
    }
    Ok(result)
}

/// What becomes of the stored copy of an item that was not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    Kept,
    Removed,
    Withheld,
}
enum Outcome {
    /// Read; `None` when the provider has it no more.
    Read(Option<Value>),
    Skipped(Error, Fate),
}

/// One item's document, from the stored copy when it is unchanged, with its
/// provider permissions where the connector asks for them.
async fn read_item(
    remote: &mut Remote<'_>,
    scan: &str,
    listed: &Value,
    id: Option<&str>,
) -> Result<Option<Value>> {
    let connector = remote.connector;
    let mut item = listed.clone();
    let mut stored = None;
    if let Some(id) = id {
        let (forgotten, text, copy) = jobs::guarded_read(&remote.worker.store, remote.job, |db, _, _| {
            Ok((
                crate::deletion::forgotten(db, s(connector, "id"), id)?,
                one(
                    db,
                    "SELECT content FROM am_connector_stage WHERE connector_id=? AND scan_id=? AND id=?",
                    params![s(connector, "id"), shelf(scan), id],
                )?,
                Stored::load(db, &remote.job.repository, s(connector, "id"), id)?,
            ))
        })
        .map_err(local)?;
        if forgotten {
            return Ok(None);
        }
        stored = copy;
        if listed[SHELVED] == true {
            let text = text.ok_or_else(|| {
                Error::bad("What this item was listed with is gone; the next sync lists it again")
            })?;
            item = serde_json::from_str(s(&text, "content"))?;
        }
    }
    let Some(mut document) = fetch_document(remote, &item, stored.as_ref()).await? else {
        return Ok(None);
    };
    if let Some(bytes) = document["content"]
        .as_str()
        .map(str::len)
        .filter(|bytes| *bytes > crate::documents::max_text())
    {
        return Err(text_too_large("the document", bytes));
    }
    if connector["config"]["permission_mode"] == "provider" {
        let permissions = crate::extension::installed()
            .source_permissions(remote, &item, &document)
            .await
            .ok_or_else(|| with_status(LOCAL, PROVIDER_SYNC_UNAVAILABLE))??;
        document["provider_permissions"] = permissions;
    }
    prepare(&document)?;
    Ok(Some(document))
}

struct SettleItem<'a> {
    item: &'a Value,
    id: Option<&'a str>,
    outcome: Outcome,
}

/// Record one item's outcome in the store and the cursor.
fn settle(
    db: &Connection,
    connector: &Value,
    scan: &str,
    cursor: &mut Value,
    settled: SettleItem<'_>,
    staged_bytes: &mut usize,
) -> Result<()> {
    let SettleItem { item, id, outcome } = settled;
    let repository = s(connector, "repository_id");
    let connector_id = s(connector, "id");
    match outcome {
        Outcome::Read(Some(document)) => {
            stage_with_bytes(db, connector, scan, &document, Some(staged_bytes))?
        }
        Outcome::Read(None) => {}
        Outcome::Skipped(error, fate) => {
            let present = match id {
                Some(id) => one(
                    db,
                    "SELECT id FROM am_connector_docs WHERE connector_id=? AND id=? AND present=1",
                    params![connector_id, id],
                )?
                .is_some(),
                None => false,
            };
            match (fate, id) {
                (Fate::Kept, Some(id)) if present => push(cursor, "kept", json!(id)),
                (Fate::Kept, None) => cursor["keep_all"] = json!(true),
                (Fate::Withheld, Some(id)) if present => {
                    let workspace = crate::invalidation::workspace_of(db, repository)?;
                    withdraw(
                        db,
                        &workspace,
                        connector_id,
                        id,
                        "connector_document_denied",
                    )?;
                    forget_answers(db, repository)?;
                }
                _ => {}
            }
            skip(cursor, item, &error, present.then_some(fate));
        }
    }
    if let Some(id) = id {
        db.execute(
            "DELETE FROM am_connector_stage WHERE connector_id=? AND scan_id=? AND id=?",
            params![connector_id, shelf(scan), id],
        )?;
    }
    Ok(())
}

/// Record a listed document left out of this scan, with the reason and what
/// became of the stored copy, if there was one: the first 1,000 are listed,
/// all are counted.
fn skip(cursor: &mut Value, item: &Value, error: &Error, fate: Option<Fate>) {
    let count = cursor["skipped_count"].as_u64().unwrap_or(0);
    cursor["skipped_count"] = json!(count + 1);
    if cursor["skipped"].as_array().map_or(0, Vec::len) < 1000 {
        let mut entry = json!({"item":item_label(item),"reason":error.message});
        if let Some(fate) = fate {
            entry["stored_copy"] = json!(match fate {
                Fate::Kept => "kept",
                Fate::Removed => "removed",
                Fate::Withheld => "withheld",
            });
        }
        push(cursor, "skipped", entry);
    }
}

fn put_aside(
    db: &Connection,
    connector: &Value,
    scan: &str,
    id: &str,
    listed: &Value,
) -> Result<()> {
    db.execute(
        "INSERT INTO am_connector_stage VALUES(?,?,?,?,'','{}',?) ON CONFLICT(connector_id,scan_id,id) DO UPDATE SET content=excluded.content",
        params![
            s(connector, "id"),
            shelf(scan),
            id,
            listed.to_string(),
            connector["config"]["acl"].to_string()
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The cursor

fn items(cursor: &Value) -> &[Value] {
    cursor["items"].as_array().map_or(&[], Vec::as_slice)
}
fn push(cursor: &mut Value, list: &str, value: Value) {
    if !cursor[list].is_array() {
        cursor[list] = json!([]);
    }
    cursor[list].as_array_mut().expect("an array").push(value);
}
/// The provider answered, now: what earlier runs failed on is over.
fn progress(cursor: &mut Value) {
    cursor["reached"] = json!(now());
    if let Some(cursor) = cursor.as_object_mut() {
        for note in ["failures", "error", "retry_at"] {
            cursor.remove(note);
        }
    }
}
/// Keep the Slack answers for the runs of this scan; whether there are new ones.
fn keep_facts(remote: &Remote<'_>, cursor: &mut Value) -> bool {
    let facts: serde_json::Map<String, Value> = remote
        .permissions
        .iter()
        .filter(|(key, _)| key.starts_with(SLACK_FACT))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let learned = facts.len() > cursor["facts"].as_object().map_or(0, |known| known.len());
    if learned {
        cursor["facts"] = Value::Object(facts);
    }
    learned
}
fn write_cursor(db: &Connection, connector: &Value, cursor: &Value) -> Result<()> {
    db.execute(
        "UPDATE am_connectors SET cursor=? WHERE id=?",
        params![cursor.to_string(), s(connector, "id")],
    )?;
    Ok(())
}
fn save(worker: &Worker, job: &Job, connector: &Value, cursor: &Value) -> Result<()> {
    jobs::guarded(&worker.store, job, |db, _, _| {
        ensure_connector(db, connector)?;
        write_cursor(db, connector, cursor)
    })
}

/// The wait a rate-limited request reported, in seconds.
fn reported_wait(error: &Error) -> Option<u64> {
    if error.status != StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    error
        .message
        .rsplit_once("retry after ")?
        .1
        .strip_suffix(" seconds")?
        .parse()
        .ok()
}
/// Record a failed run in the cursor the store holds, with the time the
/// scheduler may go on: after the wait the provider reported, else after 1,
/// 2, 4, ... minutes, at most the sync interval. The scan keeps its place.
fn note_failure(
    worker: &Worker,
    job: &Job,
    connector: &Value,
    fresh: &Value,
    error: &Error,
) -> Result<()> {
    // The job was cancelled, or the connector changed under it.
    if [StatusCode::CONFLICT, StatusCode::FORBIDDEN].contains(&error.status) {
        return Ok(());
    }
    jobs::guarded(&worker.store, job, |db, _, _| {
        ensure_connector(db, connector)?;
        let row = one(
            db,
            "SELECT cursor FROM am_connectors WHERE id=?",
            [s(connector, "id")],
        )?
        .ok_or_else(|| Error::conflict("Connector removed"))?;
        let mut cursor = match row["cursor"].as_str() {
            Some(text) => serde_json::from_str(text)?,
            None => Value::Null,
        };
        if !cursor.is_object() {
            cursor = fresh.clone();
        }
        let failures = cursor["failures"].as_u64().unwrap_or(0) + 1;
        let interval = connector["config"]["sync_every_seconds"]
            .as_u64()
            .filter(|interval| *interval > 0)
            .unwrap_or(MAX_WAIT);
        let backoff = (60 << (failures - 1).min(16)).min(interval);
        let wait = match reported_wait(error) {
            Some(wait) if failures == 1 => wait.min(MAX_WAIT),
            Some(wait) => wait.min(MAX_WAIT).max(backoff),
            None => backoff,
        };
        let at = chrono::Utc::now() + chrono::Duration::seconds(wait as i64);
        cursor["failures"] = json!(failures);
        cursor["error"] = json!(error.message.chars().take(500).collect::<String>());
        cursor["retry_at"] = json!(at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
        write_cursor(db, connector, &cursor)
    })
}
/// When a failed scan of this connector may go on.
pub(super) fn retry_at(connector: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    let cursor: Value = serde_json::from_str(connector["cursor"].as_str()?).ok()?;
    chrono::DateTime::parse_from_rfc3339(cursor["retry_at"].as_str()?)
        .ok()
        .map(|at| at.to_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_is_given_only_where_every_change_moves_it() {
        let issue = |updated: &str, comments: u64| {
            revision(
                "github",
                &json!({"type":"issue","value":{"number":1,"updated_at":updated,"comments":comments}}),
            )
        };
        let old = issue("2026-12-01T10:00:00Z", 1);
        assert!(old.is_string());
        assert_eq!(old, issue("2026-12-01T10:00:00Z", 1));
        assert_ne!(old, issue("2026-12-01T10:00:00Z", 2));
        assert_ne!(old, issue("2026-12-01T10:00:01Z", 1));
        // Another comment may follow within this second.
        assert!(issue(&now(), 1).is_null());

        let file = |fields: Value| {
            let mut file = json!({"id":"f","name":"plan","mimeType":"application/vnd.google-apps.document",
                "version":"7","modifiedTime":"2026-12-01T10:00:00.000Z"});
            for (key, value) in fields.as_object().unwrap() {
                file[key] = value.clone();
            }
            revision("gdrive", &file)
        };
        let plain = file(json!({}));
        assert!(plain.is_string());
        for changed in [
            json!({"version":"8"}),
            json!({"modifiedTime":"2026-12-01T10:00:00.001Z"}),
            json!({"name":"plan.docx"}),
            json!({"md5Checksum":"00"}),
        ] {
            assert_ne!(plain, file(changed.clone()), "{changed}");
        }
        // A modification time alone can be set by whoever uploads the file;
        // a sheet shows other sheets' cells; a file may not be downloaded.
        for silent in [
            json!({"version":null}),
            json!({"mimeType":"application/vnd.google-apps.spreadsheet"}),
            json!({"capabilities":{"canDownload":false}}),
        ] {
            assert!(file(silent.clone()).is_null(), "{silent}");
        }
        let page = |number: Value| revision("confluence", &json!({"version":{"number":number}}));
        assert_ne!(page(json!(1)), page(json!(2)));
        assert!(page(Value::Null).is_null());
        assert!(revision("slack", &json!({"ts":"1.1"})).is_null());
    }
}
