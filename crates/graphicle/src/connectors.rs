//! Read-only source adapters with resumable staging and atomic activation.
use crate::db::{Connection, params};
use crate::{Error, Result, digest, id, integer, now, string};
use crate::{
    jobs::{self, Job, Worker},
    memory, model,
    store::{self, Store, decode, one, repo, rows, s},
};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

mod scan;
pub(crate) use scan::revision;
pub use scan::sync;

/// Why a connector in `permission_mode: provider` cannot sync in this
/// program: no installed extension syncs provider permissions. Its documents
/// stay withheld once their last check is older than the connector's
/// `permission_max_age_seconds` (enforcement on read fails closed).
pub const PROVIDER_SYNC_UNAVAILABLE: &str =
    "Provider permission sync is not part of Graphicle Core";

/// Whether this program syncs provider permissions, as an installed
/// extension declares with the `provider_permission_sync` capability (it
/// then serves `Extension::source_permissions`, `schedule` and the
/// `permissions` job). Enforcement on read never depends on it.
pub fn provider_permission_sync() -> bool {
    crate::core_capabilities::capabilities()["provider_permission_sync"] == true
}

/// The connector kinds of the core. An installed extension may add others
/// (`extension::Source`).
pub const CORE_KINDS: &[&str] = &[
    "github",
    "slack",
    "notion",
    "gdrive",
    "jira",
    "confluence",
    "jsonl",
];

/// The core kinds whose provider ACL an extension can sync without naming
/// them: GitHub, Slack and Drive.
const PROVIDER_ACL_KINDS: &[&str] = &["github", "slack", "gdrive"];

/// The connector kinds whose provider permissions an installed extension
/// syncs: its `provider_permission_kinds` capability, or GitHub, Slack and
/// Drive for one that only sets `provider_permission_sync`. Empty in Core.
pub fn provider_permission_kinds() -> Vec<String> {
    let capabilities = crate::core_capabilities::capabilities();
    if capabilities["provider_permission_sync"] != true {
        return Vec::new();
    }
    match capabilities["provider_permission_kinds"].as_array() {
        Some(kinds) => kinds
            .iter()
            .filter_map(|kind| kind.as_str().map(str::to_string))
            .collect(),
        None => PROVIDER_ACL_KINDS
            .iter()
            .map(|kind| kind.to_string())
            .collect(),
    }
}

/// The provider of a connector kind's connected accounts and verified
/// identities: Atlassian for Jira and Confluence, the declared OAuth
/// provider for a kind an extension adds, else the kind itself.
pub fn identity_provider(kind: &str) -> &str {
    match kind {
        "jira" | "confluence" => "atlassian",
        _ => crate::extension::installed()
            .source(kind)
            .map_or(kind, |source| source.oauth_provider()),
    }
}

/// The kinds whose identity provider is not the kind itself, as a JSON object
/// of kind to provider (for joins in SQL).
pub fn identity_providers() -> Value {
    let mut providers = json!({"jira":"atlassian","confluence":"atlassian"});
    for source in crate::extension::installed().sources() {
        providers[source.kind()] = json!(source.oauth_provider());
    }
    providers
}

fn validate_acl(db: &Connection, workspace: &str, acl: &Value) -> Result<()> {
    let Some(fields) = acl.as_object() else {
        return Err(Error::bad(
            "Set workspace_readers and an explicit credentials list",
        ));
    };
    if !acl["workspace_readers"].is_boolean()
        || fields
            .keys()
            .any(|k| !["workspace_readers", "credentials"].contains(&k.as_str()))
    {
        return Err(Error::bad(
            "Set workspace_readers and an explicit credentials list",
        ));
    }
    let Some(ids) = acl["credentials"].as_array() else {
        return Err(Error::bad(
            "Set workspace_readers and an explicit credentials list",
        ));
    };
    if ids.len() > 200 {
        return Err(Error::bad("Too many source readers"));
    }
    for id in ids {
        if one(
            db,
            "SELECT id FROM credentials WHERE workspace_id=? AND id=? AND revoked_at IS NULL",
            params![
                workspace,
                id.as_str().ok_or_else(|| Error::bad("Invalid reader ID"))?
            ],
        )?
        .is_none()
        {
            return Err(Error::bad(
                "Source reader is not an active workspace credential",
            ));
        }
    }
    Ok(())
}
/// What a request for a new source must hold whatever the store says: a
/// configuration of its kind, and a credential of the workspace
/// ([`crate::vault::saved`]) when it names one.
pub fn check_new(args: &Value) -> Result<()> {
    match args["credential_ref"]
        .as_str()
        .or(args["credential_env"].as_str())
    {
        Some(reference) if !crate::vault::saved(reference) => {
            return Err(Error::bad(crate::vault::NOT_SAVED));
        }
        _ => {}
    }
    validate_config(string(args, "kind", 30)?, &args["config"])
}
fn validate_config(kind: &str, config: &Value) -> Result<()> {
    let mut allowed = match kind {
        "github" => vec![
            "repository",
            "branch",
            "include_issues",
            "include_files",
            "acl",
            "max_age_seconds",
        ],
        "slack" => vec!["channels", "acl", "max_age_seconds"],
        "notion" => vec!["page_ids", "acl", "max_age_seconds"],
        "gdrive" => vec!["folder_id", "file_ids", "acl", "max_age_seconds"],
        "jira" => vec![
            "base_url",
            "site_url",
            "auth_type",
            "jql",
            "acl",
            "max_age_seconds",
        ],
        "confluence" => vec![
            "base_url",
            "site_url",
            "auth_type",
            "space_id",
            "space_key",
            "acl",
            "max_age_seconds",
        ],
        "jsonl" => vec!["acl", "max_age_seconds"],
        _ => match crate::extension::installed().source(kind) {
            Some(source) => [&["acl", "max_age_seconds"], source.fields()].concat(),
            None => return Err(Error::bad("Unsupported source connector")),
        },
    };
    allowed.push("observe");
    if let Some(policy) = config.get("observe") {
        crate::auto_observe::validate(policy)?;
    }
    if kind != "jsonl" {
        allowed.push("sync_every_seconds");
        allowed.extend(["permission_mode", "permission_max_age_seconds"]);
    }
    if kind == "gdrive" {
        allowed.push("recursive");
        allowed.push("resolve_groups");
    }
    let permission_mode = config["permission_mode"].as_str().unwrap_or("explicit");
    if !["explicit", "provider"].contains(&permission_mode) {
        return Err(Error::bad("Choose explicit or provider permission mode"));
    }
    let synced = provider_permission_kinds();
    let synced = synced.iter().any(|synced| synced == kind);
    if permission_mode == "provider" && !PROVIDER_ACL_KINDS.contains(&kind) && !synced {
        return Err(Error::bad(
            "This provider does not expose the required source ACL API; use explicit sharing",
        ));
    }
    if permission_mode == "provider" && !synced {
        return Err(Error::bad(
            "Provider permission mode is not part of Graphicle Core; use explicit sharing",
        ));
    }
    integer(config, "permission_max_age_seconds", 300, 3600)?;
    let interval = integer(config, "sync_every_seconds", 0, 604800)?;
    if interval > 0 && interval < 300 {
        return Err(Error::bad(
            "Source sync interval must be at least five minutes",
        ));
    }
    let Some(config_fields) = config.as_object() else {
        return Err(Error::bad("Connector configuration must be an object"));
    };
    if config_fields.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(Error::bad("Unknown connector configuration field"));
    }
    integer(config, "max_age_seconds", 86400, 604800)?;
    if ["jira", "confluence"].contains(&kind) {
        crate::atlassian::validate(kind, config)?;
        if let Some(base) = config["base_url"].as_str() {
            model::checked_url_for(base, model::is_hosted())?;
        }
        if let Some(site) = config["site_url"].as_str() {
            model::checked_url_for(site, model::is_hosted())?;
        }
    }
    if let Some(source) = crate::extension::installed().source(kind) {
        source.validate(config)?;
    }
    if kind == "github" {
        let name = string(config, "repository", 200)?;
        let mut parts = name.split('/');
        let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(Error::bad("Use GitHub owner/repository"));
        };
        let valid_seg = |seg: &str| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && !seg.starts_with('-')
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        };
        if !valid_seg(owner) || !valid_seg(repo) {
            return Err(Error::bad("Use GitHub owner/repository"));
        }
    }
    for field in ["channels", "page_ids", "file_ids"] {
        if let Some(items) = config.get(field)
            && items.as_array().is_none_or(|v| {
                v.len() > 500
                    || v.iter().any(|v| {
                        v.as_str().is_none_or(|s| {
                            s.is_empty()
                                || s.len() > 200
                                || !s
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                        })
                    })
            })
        {
            return Err(Error::bad(format!("Invalid {field}")));
        }
    }
    if kind == "slack" && config["channels"].as_array().is_none_or(Vec::is_empty) {
        return Err(Error::bad("Select Slack channel IDs explicitly"));
    }
    if kind == "notion" && config["page_ids"].as_array().is_none_or(Vec::is_empty) {
        return Err(Error::bad("Select Notion page IDs explicitly"));
    }
    if kind == "gdrive"
        && config["folder_id"].as_str().is_none()
        && config["file_ids"].as_array().is_none_or(Vec::is_empty)
    {
        return Err(Error::bad("Select Drive file IDs or a folder"));
    }
    Ok(())
}
impl Store {
    pub fn schedule_connectors(&self) -> Result<usize> {
        // Extension work first (for example provider-permission refreshes).
        let scheduled = crate::extension::installed().schedule(self)?;
        let provider_sync = provider_permission_sync();
        self.transaction(|db| {
            let mut count=scheduled;
            for mut connector in rows(db,"SELECT c.*,w.capability_hash FROM am_connectors c JOIN repo_projects p ON p.id=c.repository_id JOIN workspaces w ON w.id=p.workspace_id WHERE c.state='active' AND c.kind!='jsonl'",[])? {
                decode(&mut connector,"config")?;
                let interval=connector["config"]["sync_every_seconds"].as_i64().unwrap_or(0);
                if interval<300 {continue;}
                // Without provider-permission sync such a connector cannot sync here.
                if connector["config"]["permission_mode"]=="provider" && !provider_sync {continue;}
                let recent=one(db,"SELECT state,updated_at,result FROM am_jobs WHERE repository_id=? AND kind='connector' AND json_extract(payload,'$.connector_id')=? ORDER BY created_at DESC LIMIT 1",params![s(&connector,"repository_id"),s(&connector,"id")])?;
                let waiting=connector["cursor"].as_str().is_some_and(|s|s!="null");
                if let Some(recent)=&recent {
                    if ["queued","running","retry"].contains(&s(recent,"state")){continue;}
                    if let Some(at)=scan::retry_at(&connector) {
                        // A failed scan says when it may go on.
                        if at>chrono::Utc::now() {continue;}
                    } else {
                        let since=chrono::DateTime::parse_from_rfc3339(s(recent,"updated_at")).map(|t|chrono::Utc::now().signed_duration_since(t).num_seconds()).unwrap_or(i64::MAX);
                        let backoff=match s(recent,"state") {"complete" if waiting=>60,"failed"=>interval.min(300),_=>interval};
                        if since<backoff {continue;}
                    }
                }
                if !waiting && connector["last_sync"].as_str().and_then(|v|chrono::DateTime::parse_from_rfc3339(v).ok()).is_some_and(|t|chrono::Utc::now().signed_duration_since(t).num_seconds()<interval){continue;}
                let queued:i64=db.query_row("SELECT count(*) FROM am_jobs WHERE repository_id=? AND state IN ('queued','retry','running')",[s(&connector,"repository_id")],|r|r.get(0))?;
                if queued>=100 {continue;}
                let payload=json!({"kind":"connector","repository_id":connector["repository_id"],"connector_id":connector["id"],"max_requests":64,"max_calls":0,"max_input_tokens":0,"max_output_tokens":0,"scheduled":true,"interval_seconds":interval});
                let input=digest(&json!({"payload":payload,"generation":connector["generation"],"cursor":connector["cursor"],"slot":chrono::Utc::now().timestamp()/60}));
                let stamp=now();
                count+=db.execute("INSERT INTO am_jobs(id,repository_id,kind,input_hash,payload,principal_hash,state,max_attempts,not_before,created_at,updated_at) VALUES(?,?,'connector',?,?,?,'queued',1,?,?,?) ON CONFLICT DO NOTHING",params![id(),s(&connector,"repository_id"),input,payload.to_string(),s(&connector,"capability_hash"),stamp,stamp,stamp])?;
            }
            Ok(count)
        })
    }
    pub fn connector_schedule(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace,token,"admin",|db,p| {
            repo(db,p,string(args,"repository_id",100)?)?;
            let mut connector=one(db,"SELECT * FROM am_connectors WHERE repository_id=? AND id=? AND kind!='jsonl'",params![s(args,"repository_id"),string(args,"connector_id",100)?])?.ok_or_else(||Error::bad("Remote connector unavailable"))?;
            decode(&mut connector,"config")?;
            connector["config"]["sync_every_seconds"]=json!(integer(args,"sync_every_seconds",0,604800)?);
            validate_config(s(&connector,"kind"),&connector["config"])?;
            db.execute("UPDATE am_connectors SET config=?,cursor=NULL,generation=generation+1 WHERE id=?",params![connector["config"].to_string(),s(&connector,"id")])?;
            db.execute("DELETE FROM am_connector_stage WHERE connector_id=?",[s(&connector,"id")])?;
            Ok(json!({"scheduled":connector["config"]["sync_every_seconds"]!=0,"sync_every_seconds":connector["config"]["sync_every_seconds"],"automatic_model_calls":connector["config"].get("observe").is_some()}))
        })
    }
    /// Set (`observe`: a policy) or clear (`observe`: null) a connector's
    /// automatic observation policy; see `auto_observe`. The connector's
    /// sources and generation are unchanged.
    pub fn connector_observe(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace,token,"admin",|db,p| {
            repo(db,p,string(args,"repository_id",100)?)?;
            let mut connector=one(db,"SELECT * FROM am_connectors WHERE repository_id=? AND id=? AND state='active'",params![s(args,"repository_id"),string(args,"connector_id",100)?])?.ok_or_else(||Error::bad("Connector unavailable"))?;
            decode(&mut connector,"config")?;
            match args.get("observe") {
                Some(Value::Null) => {connector["config"].as_object_mut().map(|c|c.remove("observe"));}
                Some(policy) => connector["config"]["observe"]=policy.clone(),
                None => return Err(Error::bad("Give an observe policy, or null to clear it")),
            }
            validate_config(s(&connector,"kind"),&connector["config"])?;
            db.execute("UPDATE am_connectors SET config=? WHERE id=?",params![connector["config"].to_string(),s(&connector,"id")])?;
            let policy=connector["config"].get("observe").cloned();
            Ok(json!({"connector_id":connector["id"],"automatic_model_calls":policy.is_some(),"observe":policy}))
        })
    }
    /// `reuse: true` (JSONL sources only) returns the project's oldest source
    /// of this name instead of adding another one. The lookup and the insert
    /// share one write transaction, so concurrent callers agree on one source.
    /// Its sharing policy and state stay as they are: `config` applies only to
    /// a source this call creates.
    pub fn connector_add(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace,token,"admin",|db,p| {
            let repository=repo(db,p,string(args,"repository_id",100)?)?;let kind=string(args,"kind",30)?;let name=string(args,"name",150)?;
            let credential=args["credential_ref"].as_str().or(args["credential_env"].as_str());
            if kind!="jsonl" && credential.is_none(){return Err(Error::bad("Connect an account or choose a saved source credential"));}
            if credential.is_some_and(|v|v.is_empty() || v.len()>100 || !v.bytes().all(|b|b.is_ascii_alphanumeric() || b"_:-".contains(&b))) {return Err(Error::bad("Invalid credential reference"));}
            if let Some(reference)=credential.filter(|v|v.starts_with("secret:"))&& one(db,"SELECT id FROM am_secrets WHERE workspace_id=? AND id=?",params![workspace,&reference[7..]])?.is_none(){return Err(Error::denied());}
            if let Some(reference)=credential.filter(|v|v.starts_with("oauth:")) {let provider=identity_provider(kind);if one(db,"SELECT id FROM am_oauth_accounts WHERE workspace_id=? AND id=? AND provider=? AND state='active'",params![workspace,&reference[6..],provider])?.is_none(){return Err(Error::denied());}}
            let config=args["config"].clone();validate_config(kind,&config)?;validate_acl(db,workspace,&config["acl"])?;
            if args["reuse"]==true {
                if kind!="jsonl" {return Err(Error::bad("Only a JSONL source can be reused by name"));}
                if let Some(row)=one(db,"SELECT id,state FROM am_connectors WHERE repository_id=? AND kind='jsonl' AND name=? ORDER BY created_at,id LIMIT 1",params![s(&repository,"id"),name])? {
                    return Ok(json!({"id":row["id"],"name":name,"kind":kind,"state":row["state"],"sharing":"explicit_workspace_policy","provider_permissions_synced":false,"reused":true}));
                }
            }
            let identifier=id();db.execute("INSERT INTO am_connectors(id,repository_id,name,kind,config,credential_env,state,created_at) VALUES(?,?,?,?,?,?,'active',?)",params![identifier,s(&repository,"id"),name,kind,config.to_string(),credential,now()])?;
            Ok(json!({"id":identifier,"name":name,"kind":kind,"state":"active","sharing":"explicit_workspace_policy","provider_permissions_synced":false}))
        })
    }
    pub fn connector_list(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized_read(workspace,token,"admin",|db,p| {
            let repository=repo(db,p,string(args,"repository_id",100)?)?;let mut values=rows(db,"SELECT id,name,kind,state,config,cursor,generation,last_sync,error FROM am_connectors WHERE repository_id=? ORDER BY name,created_at,id",[s(&repository,"id")])?;
            for value in &mut values {decode(value,"config")?;let cursor:Value=value["cursor"].as_str().map(serde_json::from_str).transpose()?.unwrap_or(Value::Null);value["pending_scan"]=json!(!cursor.is_null());
                if value["error"].is_null() {value["error"]=cursor.get("error").cloned().unwrap_or(Value::Null);value["retry_at"]=cursor.get("retry_at").cloned().unwrap_or(Value::Null);}
                value["cursor"]=cursor.get("index").cloned().unwrap_or(Value::Null);
                let max_age=value["config"]["max_age_seconds"].as_i64().unwrap_or(86400).max(60);
                value["source_snapshot_expired"]=json!(value["kind"]!="jsonl" && value["last_sync"].as_str().and_then(|v|chrono::DateTime::parse_from_rfc3339(v).ok()).is_none_or(|t|chrono::Utc::now().signed_duration_since(t).num_seconds()>max_age));
                let max_permission_age=value["config"]["permission_max_age_seconds"].as_i64().unwrap_or(300);
                let mut permissions=one(db,"SELECT count(*) AS sources,coalesce(sum(CASE WHEN p.complete=1 AND p.generation=d.generation THEN 1 ELSE 0 END),0) AS checked,min(p.checked_at) AS oldest_check FROM am_connector_docs d LEFT JOIN am_source_permissions p ON p.connector_id=d.connector_id AND p.source_id=d.id WHERE d.connector_id=? AND d.present=1",[s(value,"id")])?.unwrap_or_default();
                let fresh=permissions["oldest_check"].as_str().and_then(|v|chrono::DateTime::parse_from_rfc3339(v).ok()).is_some_and(|t|chrono::Utc::now().signed_duration_since(t).num_seconds()<=max_permission_age);
                value["provider_permissions_synced"]=json!(value["config"]["permission_mode"]=="provider" && permissions["sources"].as_i64().unwrap_or(0)>0 && permissions["checked"]==permissions["sources"] && fresh);
                permissions["max_age_seconds"]=json!(max_permission_age);value["permissions"]=permissions;
                if value["config"]["permission_mode"]=="provider" && !provider_permission_sync() {value["provider_permissions_unavailable"]=json!(PROVIDER_SYNC_UNAVAILABLE);}
            }
            Ok(json!({"connectors":values}))
        })
    }
    /// `document.versions`: the stored versions of one connector document,
    /// oldest first. Visible to a caller who can read the document now; older
    /// contents are returned only to the owner, because a document's sharing
    /// can widen after an earlier version was written.
    pub fn document_versions(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized_read(workspace, token, "read", |db, p| {
            let repository = repo(db, p, string(args, "repository_id", 100)?)?;
            let connector = string(args, "connector_id", 100)?;
            let document = string(args, "document_id", 500)?;
            let source = crate::invalidation::connector_document_id(connector, document);
            if crate::memory::document(db, &repository, p, &source)?.is_none() {
                return Err(Error::bad("Document unavailable"));
            }
            let content = p.role == "owner" && args["include_content"] == true;
            let mut versions = Vec::new();
            for mut row in rows(
                db,
                "SELECT sha256,content,metadata,created_at FROM am_connector_versions WHERE connector_id=? AND id=? ORDER BY created_at,sha256",
                params![connector, document],
            )? {
                decode(&mut row, "metadata")?;
                let mut version = json!({"sha256":row["sha256"],"created_at":row["created_at"],
                    "title":row["metadata"]["title"],"bytes":s(&row, "content").len()});
                if content {
                    version["content"] = row["content"].clone();
                }
                versions.push(version);
            }
            Ok(json!({"source_id":source,"versions":versions,"content_included":content}))
        })
    }
    pub fn connector_sharing(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace, token, "admin", |db, p| {
            repo(db, p, string(args, "repository_id", 100)?)?;
            validate_acl(db, workspace, &args["acl"])?;
            let mut connector = one(
                db,
                "SELECT * FROM am_connectors WHERE repository_id=? AND id=?",
                params![s(args, "repository_id"), string(args, "connector_id", 100)?],
            )?
            .ok_or_else(|| Error::bad("Connector unavailable"))?;
            decode(&mut connector, "config")?;
            connector["config"]["acl"] = args["acl"].clone();
            db.execute(
                "UPDATE am_connectors SET config=?,cursor=NULL,generation=generation+1 WHERE id=?",
                params![connector["config"].to_string(), s(&connector, "id")],
            )?;
            db.execute(
                "UPDATE am_connector_docs SET acl=? WHERE connector_id=?",
                params![args["acl"].to_string(), s(&connector, "id")],
            )?;
            db.execute(
                "DELETE FROM am_connector_stage WHERE connector_id=?",
                [s(&connector, "id")],
            )?;
            // Cached model input and output may include now-private data.
            db.execute(
                "DELETE FROM am_model_cache WHERE repository_id=?",
                [s(args, "repository_id")],
            )?;
            store::invalidate(db, s(args, "repository_id"))?;
            let sources: Vec<String> = rows(
                db,
                "SELECT id FROM am_connector_docs WHERE connector_id=? AND present=1",
                [s(&connector, "id")],
            )?
            .iter()
            .map(|row| {
                crate::invalidation::connector_document_id(s(&connector, "id"), s(row, "id"))
            })
            .collect();
            crate::invalidation::permissions_changed(
                db,
                workspace,
                None,
                &sources,
                "connector_acl_changed",
            )?;
            Ok(json!({"updated":true}))
        })
    }
    pub fn import_documents(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace,token,"collect",|db,p| {
            let repository=repo(db,p,string(args,"repository_id",100)?)?;
            let mut connector=one(db,"SELECT * FROM am_connectors WHERE repository_id=? AND id=? AND kind='jsonl' AND state='active'",params![s(&repository,"id"),string(args,"connector_id",100)?])?.ok_or_else(||Error::bad("Create a JSONL source connector first"))?;
            decode(&mut connector,"config")?;
            if !memory::acl_allows(&connector["config"]["acl"],p){return Err(Error::denied());}
            let documents=args["documents"].as_array().filter(|v|v.len()<=5000).ok_or_else(||Error::bad("Expected at most 5,000 documents"))?;
            let mode=args["mode"].as_str().unwrap_or("delta");if !["delta","snapshot"].contains(&mode){return Err(Error::bad("Use delta or snapshot import mode"));}
            let scan=id();let mut seen=BTreeSet::new();let mut skipped=0;
            let namesakes=namesakes(db,&connector)?;
            for (index,doc) in documents.iter().enumerate() {
                let document=string(doc,"id",500)?;
                if !seen.insert(document){return Err(Error::bad("Duplicate imported document ID"));}
                if forgotten_here(db,&connector,&namesakes,doc)? {skipped+=1;continue;}
                // A caller that read a document and writes a changed copy names the text it
                // read, so that it cannot undo a write that came between.
                if let Some(expected)=doc["expected_sha256"].as_str() {
                    let stored=one(db,"SELECT sha256 FROM am_connector_docs WHERE connector_id=? AND id=? AND present=1",params![s(&connector,"id"),document])?;
                    if stored.is_none_or(|row|row["sha256"]!=expected){return Err(Error::conflict("Source changed; read it again"));}
                }
                stage(db,&connector,&scan,doc)?;
                if index%ROOM_EVERY==ROOM_EVERY-1 {snapshot_room(db,&connector,&scan)?;}
            }
            snapshot_room(db,&connector,&scan)?;
            let generation=activate(db,&connector,&scan,mode=="snapshot",&BTreeSet::new())?;
            let mut hidden=0;
            if let Some(removed)=args["deleted_ids"].as_array(){for doc in removed {let doc=doc.as_str().ok_or_else(||Error::bad("Invalid deleted source ID"))?;hidden+=db.execute("UPDATE am_connector_docs SET present=0 WHERE connector_id=? AND id=?",params![s(&connector,"id"),doc])?;
                crate::invalidation::document_changed(db,workspace,&crate::invalidation::connector_document_id(s(&connector,"id"),doc),"connector_document_deleted")?;
                crate::observer::forget_document(db,workspace,&crate::invalidation::connector_document_id(s(&connector,"id"),doc))?;}}
            crate::doc_links::after_sync(db,s(&repository,"id"),s(&connector,"id"),p)?;
            let mut reply=json!({"imported":documents.len()-skipped,"forgotten_skipped":skipped,"generation":generation,"mode":mode});
            if hidden>0 {reply["deleted_text"]=json!("hidden now; source.forget or storage.prune erases it");}
            Ok(reply)
        })
    }
}
/// The other JSONL sources with the name of `connector` in its project.
/// Sources of one name are one source to the callers that look it up by name
/// (`reuse`).
pub(crate) fn namesakes(db: &Connection, connector: &Value) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT id FROM am_connectors WHERE repository_id=? AND kind='jsonl' AND name=? AND id!=?",
        params![
            s(connector, "repository_id"),
            s(connector, "name"),
            s(connector, "id")
        ],
    )
}
/// Whether an incoming document of `connector` was forgotten and must not be
/// stored again: in this source, or in one of its [`namesakes`] while this
/// one does not hold it.
pub(crate) fn forgotten_here(
    db: &Connection,
    connector: &Value,
    namesakes: &[Value],
    doc: &Value,
) -> Result<bool> {
    let own = s(connector, "id");
    let document = s(doc, "id");
    if crate::deletion::forgotten_document(db, own, doc)? {
        return Ok(true);
    }
    if namesakes.is_empty()
        || one(
            db,
            "SELECT id FROM am_connector_docs WHERE connector_id=? AND id=?",
            params![own, document],
        )?
        .is_some()
    {
        return Ok(false);
    }
    for other in namesakes {
        if crate::deletion::forgotten(db, s(other, "id"), document)? {
            return Ok(true);
        }
    }
    Ok(false)
}
/// How every refusal of one connector document for its size or structure
/// starts: a connector sync lists such a document under `skipped` with the
/// reason and goes on to the next.
pub(crate) const TOO_LARGE: &str = "Source document too large";

/// The refusal of one connector document past the limit `name` (`limit`).
pub(crate) fn too_large(what: &str, name: &str, limit: usize) -> Error {
    let shown = if name.ends_with("_bytes") {
        crate::limits::size(limit)
    } else {
        crate::limits::grouped(limit)
    };
    Error::bad(format!(
        "{TOO_LARGE}: {what} (the limit is {shown}); raise the limit with {}",
        crate::limits::raise(name)
    ))
}

/// One connector document's text past `limits.document_text_bytes`.
fn text_too_large(what: &str, bytes: usize) -> Error {
    too_large(
        &format!("{what} has {} of text", crate::limits::size(bytes)),
        "document_text_bytes",
        crate::documents::max_text(),
    )
}

/// A listed item for people: its path, key, number, name or ID.
fn item_label(item: &Value) -> Value {
    for value in [&item["value"], item] {
        for key in ["path", "key", "number", "name", "title", "id"] {
            if let Some(found) = value.get(key).filter(|v| v.is_string() || v.is_number()) {
                return found.clone();
            }
        }
    }
    Value::Null
}

/// A connector document that passed every check of its own: what is wrong
/// with it can be told before the store is touched.
pub(crate) struct Prepared<'a> {
    identifier: &'a str,
    content: &'a str,
    metadata: Value,
}
pub(crate) fn prepare(doc: &Value) -> Result<Prepared<'_>> {
    let identifier = string(doc, "id", 500)?;
    let content = doc["content"]
        .as_str()
        .filter(|v| !v.contains('\0'))
        .ok_or_else(|| {
            Error::bad(format!(
                "Source document {identifier} must be UTF-8 text without NUL characters"
            ))
        })?;
    if content.len() > crate::documents::max_text() {
        return Err(text_too_large(
            &format!("source document {identifier}"),
            content.len(),
        ));
    }
    let title = string(doc, "title", 1000)?;
    let timestamp = doc["source_timestamp"].as_str();
    if let Some(stamp) = timestamp {
        graphicle_memory::temporal::instant(stamp).map_err(Error::bad)?;
    }
    let url = doc["url"].as_str();
    if let Some(url) = url {
        let parsed = url::Url::parse(url).map_err(|_| Error::bad("Invalid source URL"))?;
        if !["http", "https"].contains(&parsed.scheme()) {
            return Err(Error::bad("Source URLs must use HTTP(S)"));
        }
    }
    let mut metadata = json!({"title":title,"source_timestamp":timestamp,"url":url,"observed_at":now(),"provider_metadata":doc.get("metadata").cloned().unwrap_or(json!({})),"provider_permissions":doc.get("provider_permissions").cloned().unwrap_or(Value::Null)});
    // Inline-code spans of the converted text, as
    // byte offsets beside it. The text itself, its sha256 and the source's
    // version are unchanged by them; the mention resolver reads them.
    if let Some(spans) = doc.get("code_spans").filter(|v| !v.is_null()) {
        let spans = crate::doc_links::parse_code_spans(spans, content)?;
        if !spans.is_empty() {
            metadata["code_spans"] = json!(spans.iter().map(|(a, b)| [a, b]).collect::<Vec<_>>());
        }
    }
    if metadata.to_string().len() > 64000 {
        return Err(Error::bad("Source metadata is too large"));
    }
    Ok(Prepared {
        identifier,
        content,
        metadata,
    })
}
pub(crate) fn stage(db: &Connection, connector: &Value, scan: &str, doc: &Value) -> Result<()> {
    stage_with_bytes(db, connector, scan, doc, None)
}

pub(crate) fn stage_with_bytes(
    db: &Connection,
    connector: &Value,
    scan: &str,
    doc: &Value,
    staged_bytes: Option<&mut usize>,
) -> Result<()> {
    // A forgotten document stays forgotten, even if its provider still has it.
    if crate::deletion::forgotten_document(db, s(connector, "id"), doc)? {
        return Ok(());
    }
    let Prepared {
        identifier,
        content,
        metadata,
    } = prepare(doc)?;
    let cap = crate::limits::current().connector_snapshot_bytes;
    let previous_bytes = if staged_bytes.is_some() {
        one(
            db,
            "SELECT octet_length(content) AS bytes FROM am_connector_stage WHERE connector_id=? AND scan_id=? AND id=?",
            params![s(connector, "id"), scan, identifier],
        )?
        .and_then(|r| r["bytes"].as_u64())
        .unwrap_or(0) as usize
    } else {
        0
    };
    if let Some(total) = staged_bytes.as_deref() {
        let next = total
            .saturating_sub(previous_bytes)
            .saturating_add(content.len());
        if next > cap {
            return Err(Error::bad(format!(
                "Connector snapshot exceeds {}; narrow the source's scope, or raise the limit with {}",
                crate::limits::size(cap),
                crate::limits::raise("connector_snapshot_bytes")
            )));
        }
    }
    let sha = graphicle_memory::text::sha256(content.as_bytes());
    db.execute(
        "INSERT INTO am_connector_stage VALUES(?,?,?,?,?,?,?) ON CONFLICT(connector_id,scan_id,id) DO UPDATE SET content=excluded.content,sha256=excluded.sha256,metadata=excluded.metadata,acl=excluded.acl",
        params![
            s(connector, "id"),
            scan,
            identifier,
            content,
            sha,
            metadata.to_string(),
            connector["config"]["acl"].to_string()
        ],
    )?;
    if let Some(total) = staged_bytes {
        *total = total
            .saturating_sub(previous_bytes)
            .saturating_add(content.len());
    }
    Ok(())
}
/// How many documents a scan or an import stages between two looks at the
/// size of its snapshot: the sum reads every staged document.
const ROOM_EVERY: usize = 64;
/// Refuse a scan whose staged documents exceed the connector snapshot limit.
/// What it has listed and not read yet (`scan::shelf`) is not part of them.
pub(crate) fn snapshot_room(db: &Connection, connector: &Value, scan: &str) -> Result<()> {
    let bytes: i64 = db.query_row(
        "SELECT coalesce(sum(octet_length(content)),0) FROM am_connector_stage WHERE connector_id=? AND scan_id!=?",
        params![s(connector, "id"), scan::shelf(scan)],
        |r| r.get(0),
    )?;
    // Earlier builds: 64 MiB.
    let cap = crate::limits::current().connector_snapshot_bytes;
    if usize::try_from(bytes).unwrap_or(usize::MAX) > cap {
        return Err(Error::bad(format!(
            "Connector snapshot exceeds {}; narrow the source's scope, or raise the limit with {}",
            crate::limits::size(cap),
            crate::limits::raise("connector_snapshot_bytes")
        )));
    }
    Ok(())
}
/// Make a finished scan the connector's current documents. `full`: the scan
/// saw the whole source, so a document it does not hold is gone, except the
/// ones in `kept`, which the provider has but could not be read this time.
pub(crate) fn activate(
    db: &Connection,
    connector: &Value,
    scan: &str,
    full: bool,
    kept: &BTreeSet<String>,
) -> Result<i64> {
    let identifier = s(connector, "id");
    let generation = connector["generation"].as_i64().unwrap_or(0) + 1;
    let current: i64 = db.query_row(
        "SELECT generation FROM am_connectors WHERE id=?",
        [identifier],
        |r| r.get(0),
    )?;
    if current + 1 != generation {
        return Err(Error::conflict("Another connector sync completed first"));
    }
    let workspace = crate::invalidation::workspace_of(db, s(connector, "repository_id"))?;
    for row in rows(
        db,
        "SELECT * FROM am_connector_stage WHERE connector_id=? AND scan_id=?",
        params![identifier, scan],
    )? {
        let mut previous = one(
            db,
            "SELECT sha256,metadata FROM am_connector_docs WHERE connector_id=? AND id=? AND present=1",
            params![identifier, s(&row, "id")],
        )?;
        if let Some(previous) = &mut previous {
            decode(previous, "metadata")?;
        }
        let metadata: Value = serde_json::from_str(s(&row, "metadata"))?;
        // Date, title and provider permissions affect the source version even
        // when its text is unchanged. Ignore sync-only observed_at timestamps.
        let unchanged = previous.as_ref().is_some_and(|previous| {
            previous["sha256"] == row["sha256"]
                && ["title", "source_timestamp", "provider_permissions"]
                    .iter()
                    .all(|key| previous["metadata"][key] == metadata[key])
        });
        if !unchanged {
            crate::invalidation::document_changed(
                db,
                &workspace,
                &crate::invalidation::connector_document_id(identifier, s(&row, "id")),
                "connector_document_updated",
            )?;
            crate::observer::forget_document(
                db,
                &workspace,
                &crate::invalidation::connector_document_id(identifier, s(&row, "id")),
            )?;
        }
        db.execute(
            "INSERT INTO am_connector_versions VALUES(?,?,?,?,?,?) ON CONFLICT DO NOTHING",
            params![
                identifier,
                s(&row, "id"),
                s(&row, "sha256"),
                s(&row, "content"),
                s(&row, "metadata"),
                now()
            ],
        )?;
        db.execute("INSERT INTO am_connector_docs VALUES(?,?,?,?,?,?,1,?) ON CONFLICT(connector_id,id) DO UPDATE SET content=excluded.content,sha256=excluded.sha256,metadata=excluded.metadata,acl=excluded.acl,present=1,generation=excluded.generation",params![identifier,s(&row,"id"),s(&row,"content"),s(&row,"sha256"),s(&row,"metadata"),s(&row,"acl"),generation])?;
    }
    if full {
        for row in rows(
            db,
            "SELECT id FROM am_connector_docs WHERE connector_id=? AND generation!=? AND present=1",
            params![identifier, generation],
        )? {
            if !kept.contains(s(&row, "id")) {
                withdraw(
                    db,
                    &workspace,
                    identifier,
                    s(&row, "id"),
                    "connector_document_removed",
                )?;
            }
        }
    }
    db.execute(
        "UPDATE am_connectors SET cursor=NULL,last_sync=?,generation=?,error=NULL WHERE id=?",
        params![now(), generation, identifier],
    )?;
    db.execute(
        "DELETE FROM am_connector_stage WHERE connector_id=? AND scan_id IN (?,?)",
        params![identifier, scan, scan::shelf(scan)],
    )?;
    forget_answers(db, s(connector, "repository_id"))?;
    Ok(generation)
}

/// Drop what was computed from a project's documents: cached model input and
/// output may quote one that changed or that nobody may read any more.
fn forget_answers(db: &Connection, repository: &str) -> Result<()> {
    db.execute(
        "DELETE FROM am_model_cache WHERE repository_id=?",
        [repository],
    )?;
    store::invalidate(db, repository)
}

/// Take one stored document out of what anybody can read, with everything
/// derived from it. Its versions stay, as a removed document's do.
fn withdraw(
    db: &Connection,
    workspace: &str,
    connector: &str,
    document: &str,
    reason: &str,
) -> Result<()> {
    let source = crate::invalidation::connector_document_id(connector, document);
    crate::invalidation::document_changed(db, workspace, &source, reason)?;
    crate::observer::forget_document(db, workspace, &source)?;
    db.execute(
        "UPDATE am_connector_docs SET present=0 WHERE connector_id=? AND id=?",
        params![connector, document],
    )?;
    Ok(())
}

/// Withhold every document of a connector until its next complete sync.
fn withhold(worker: &Worker, job: &Job, connector: &Value) -> Result<()> {
    worker.store.transaction(|db| {
        db.execute(
            "UPDATE am_connectors SET last_sync=NULL WHERE id=?",
            [s(connector, "id")],
        )?;
        store::invalidate(db, &job.repository)
    })
}

/// The status of an error that is not about one item: the job lost its lease
/// or its budget, or this machine's store or the saved credential failed.
const LOCAL: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
/// The status of a failure that may be over at the next request: no
/// connection, a broken reply, HTTP 408, 425 or 5xx.
const TEMPORARY: StatusCode = StatusCode::BAD_GATEWAY;
/// How the refusal of a request past the job's budget starts.
const BUDGET: &str = "Connector request budget reached";
/// Slack's refusal of a request in a reply of HTTP 200.
const SLACK_DECLINED: &str = "Slack declined the source request; check channel access and scopes";
/// The bytes of a refused request's body that are read for its reason.
const REFUSAL_BYTES: usize = 65536;

fn with_status(status: StatusCode, message: impl std::fmt::Display) -> Error {
    Error {
        status,
        ..Error::bad(message)
    }
}
fn local(error: Error) -> Error {
    if error.status == StatusCode::BAD_REQUEST {
        with_status(LOCAL, error.message)
    } else {
        error
    }
}
/// A rate limit is reported, never slept on: a worker is not pinned by a
/// server's delay. The scheduler waits ([`scan::reported_wait`]).
fn rate_limited(seconds: u64) -> Error {
    with_status(
        StatusCode::TOO_MANY_REQUESTS,
        format!("Source rate limited this sync; retry after {seconds} seconds"),
    )
}
/// The HTTP status a provider refused a request with.
fn provider_status(error: &Error) -> Option<u16> {
    error
        .message
        .strip_prefix("Provider returned HTTP ")?
        .parse()
        .ok()
}
/// The wait a refused request's headers name, in seconds: `retry-after`, or
/// the reset of a limit that is used up. GitHub sends that reset with every
/// reply, also when another, shorter limit refused the request.
fn header_wait(headers: &reqwest::header::HeaderMap, exhausted: bool) -> Option<u64> {
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
    };
    let until = |at: i64| (at - chrono::Utc::now().timestamp()).max(0) as u64;
    text("retry-after")
        .and_then(|v| {
            v.parse::<u64>().ok().or_else(|| {
                let at = chrono::DateTime::parse_from_rfc2822(v).ok()?;
                Some(until(at.timestamp()))
            })
        })
        .or_else(|| {
            let reset: i64 = text("x-ratelimit-reset")
                .filter(|_| exhausted)?
                .parse()
                .ok()?;
            // Some send the seconds left instead of a time.
            Some(match u64::try_from(reset) {
                Ok(left) if left < 1_000_000_000 => left,
                _ => until(reset),
            })
        })
}
/// Why a provider refused a request. An exhausted rate limit says nothing
/// about access, so it must not withhold what is stored the way a denial
/// does. GitHub reports one as 403 (or 429) with `x-ratelimit-remaining: 0`,
/// or names a secondary limit in its message; Google sends 403 with a reason
/// in the body; others send `retry-after`. Every GitHub reply carries the
/// rate headers, so only an exhausted count counts.
async fn refusal(kind: &str, mut response: reqwest::Response) -> Error {
    let status = response.status();
    let headers = response.headers();
    let named = headers.contains_key("retry-after");
    let exhausted = headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        == Some("0");
    let wait = header_wait(headers, exhausted);
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN && (named || exhausted))
        || (status == StatusCode::SERVICE_UNAVAILABLE && named)
    {
        return rate_limited(wait.unwrap_or(60));
    }
    if status == StatusCode::FORBIDDEN {
        let mut body = Vec::new();
        while body.len() < REFUSAL_BYTES {
            match response.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                Ok(None) => break,
                // Without its reason this may be a rate limit.
                Err(_) => return with_status(TEMPORARY, "Source response interrupted"),
            }
        }
        let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if let Some(error) = no_denial(kind, &body) {
            return error;
        }
    }
    let message = format!("Provider returned HTTP {}", status.as_u16());
    // Notion's 409 is an edit under way.
    if status.is_server_error() || [408, 409, 425].contains(&status.as_u16()) {
        with_status(TEMPORARY, message)
    } else {
        Error::bad(message)
    }
}
/// What a 403 says, by the reason in its body, when it is not about access.
fn no_denial(kind: &str, body: &Value) -> Option<Error> {
    match kind {
        "gdrive" => {
            let error = &body["error"];
            let reasons: Vec<&str> = [&error["errors"], &error["details"]]
                .into_iter()
                .filter_map(Value::as_array)
                .flatten()
                .map(|detail| s(detail, "reason"))
                .collect();
            let given = |names: &[&str]| reasons.iter().any(|reason| names.contains(reason));
            if error["status"] == "RESOURCE_EXHAUSTED"
                || given(&[
                    "rateLimitExceeded",
                    "userRateLimitExceeded",
                    "dailyLimitExceeded",
                    "quotaExceeded",
                    "RATE_LIMIT_EXCEEDED",
                ])
            {
                return Some(rate_limited(60));
            }
            if given(&["exportSizeLimitExceeded"]) {
                return Some(Error::bad(format!(
                    "{TOO_LARGE}: Google Drive does not export a file of this size"
                )));
            }
            given(&["fileNotDownloadable", "cannotDownloadAbusiveFile"])
                .then(|| Error::bad("Google Drive does not offer this file for download"))
        }
        "github" => {
            let message = s(body, "message").to_lowercase();
            if ["secondary rate limit", "abuse detection"]
                .iter()
                .any(|limit| message.contains(limit))
            {
                return Some(rate_limited(60));
            }
            body["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|error| error["code"] == "too_large")
                .then(|| {
                    Error::bad(format!(
                        "{TOO_LARGE}: GitHub does not return a file of this size"
                    ))
                })
        }
        _ => None,
    }
}
/// The address of the next page in a `Link` header (RFC 8288).
fn next_link(header: &str) -> Option<String> {
    let mut rest = header;
    while let Some((_, after)) = rest.split_once('<') {
        let (address, after) = after.split_once('>')?;
        let parameters = after.split('<').next().unwrap_or("");
        if parameters.split([';', ',']).any(|parameter| {
            parameter
                .trim()
                .strip_prefix("rel=")
                .is_some_and(|rel| rel.trim_matches('"').split(' ').any(|rel| rel == "next"))
        }) {
            return Some(address.to_string());
        }
        rest = after;
    }
    None
}
/// Slack refuses in a reply of HTTP 200.
fn slack_refusal(reply: &Value) -> Error {
    match s(reply, "error") {
        "ratelimited" | "rate_limited" => rate_limited(60),
        "invalid_auth" | "not_authed" | "token_revoked" | "token_expired" | "account_inactive" => {
            with_status(StatusCode::UNAUTHORIZED, SLACK_DECLINED)
        }
        "thread_not_found" | "message_not_found" | "user_not_found" | "user_not_visible" => {
            with_status(StatusCode::GONE, "Slack no longer has this item")
        }
        "internal_error"
        | "fatal_error"
        | "service_unavailable"
        | "request_timeout"
        | "migration_in_progress"
        | "team_added_to_org" => with_status(TEMPORARY, SLACK_DECLINED),
        _ => Error::bad(SLACK_DECLINED),
    }
}

/// Whether `base` is the address that the configuration of whoever runs this
/// program sets for connectors of `kind`, not one a workspace supplied.
fn operators_endpoint(worker: &Worker, kind: &str, base: &str) -> bool {
    worker
        .config
        .connector_endpoints
        .get(kind)
        .is_some_and(|own| own == base)
}
/// The checked address `base` of a connector of `kind`. The hosted rule
/// applies to an address a workspace supplied, not to the operator's own.
fn checked_base(worker: &Worker, kind: &str, base: &str) -> Result<url::Url> {
    model::checked_url_for(
        base,
        model::is_hosted() && !operators_endpoint(worker, kind, base),
    )
}

/// One connector job's view of its provider: the API base, the request
/// budget and the provider permissions already fetched in this run.
pub struct Remote<'a> {
    pub worker: &'a Worker,
    pub job: &'a Job,
    pub connector: &'a Value,
    pub base: String,
    pub calls: usize,
    pub limit: usize,
    pub permissions: BTreeMap<String, Value>,
    pub(crate) last_renewed: Option<std::time::Instant>,
}
impl Remote<'_> {
    fn ensure_lease(&mut self) -> Result<()> {
        const RENEW_INTERVAL: std::time::Duration = std::time::Duration::from_secs(45);
        if self
            .last_renewed
            .is_none_or(|at| at.elapsed() >= RENEW_INTERVAL)
        {
            jobs::guarded(&self.worker.store, self.job, |db, _, _| {
                jobs::renew(db, self.job)
            })?;
            self.last_renewed = Some(std::time::Instant::now());
        } else {
            jobs::active_lightweight(&self.worker.store, self.job)?;
        }
        Ok(())
    }
    /// Send one provider request within the job's budget, with the
    /// connector's credential. Any reply but a success is an error
    /// ([`refusal`]).
    async fn send(
        &mut self,
        method: reqwest::Method,
        path: &str,
        query: &[(String, String)],
        body: Option<Value>,
    ) -> Result<reqwest::Response> {
        if self.calls >= self.limit {
            return Err(with_status(
                LOCAL,
                format!("{BUDGET}; staged progress can be resumed"),
            ));
        }
        self.ensure_lease().map_err(local)?;
        self.calls += 1;
        let secret = crate::oauth::for_connector(
            &self.worker.store,
            &self.worker.client,
            self.job,
            s(self.connector, "credential_env"),
        )
        .await
        .map_err(local)?;
        let kind = s(self.connector, "kind");
        let endpoint = format!(
            "{}/{}",
            self.base.trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        let client = if operators_endpoint(self.worker, kind, &self.base) {
            self.worker.client.clone()
        } else {
            model::client_for_hosted_or_default(
                &endpoint,
                std::time::Duration::from_secs(180),
                &self.worker.client,
            )
            .map_err(local)?
        };
        let mut request = client
            .request(method, endpoint)
            .header("User-Agent", "Graphicle/0.4")
            .query(query);
        if ["jira", "confluence"].contains(&kind)
            && self.connector["config"]["auth_type"] == "basic"
        {
            let credentials: Value = serde_json::from_str(&secret).map_err(|_| {
                with_status(
                    LOCAL,
                    "Atlassian API tokens require a saved username/password credential",
                )
            })?;
            request = request.basic_auth(
                string(&credentials, "username", 254).map_err(local)?,
                Some(string(&credentials, "password", 32768).map_err(local)?),
            );
        } else {
            request = request.bearer_auth(secret);
        }
        if kind == "notion" {
            request = request.header("Notion-Version", "2025-09-03");
        }
        if kind == "github" {
            request = request
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("Accept", "application/vnd.github+json");
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|_| with_status(TEMPORARY, "Source request failed or timed out"))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let error = refusal(kind, response).await;
        if [Some(401), Some(403), Some(451)].contains(&provider_status(&error)) {
            self.denied()?;
        }
        Err(error)
    }
    /// The provider refused the connector's account. A scan judges for
    /// itself whether that concerns one document or all of them; any other
    /// job withholds the connector's documents until its next complete sync.
    fn denied(&self) -> Result<()> {
        if self.job.kind == "connector" {
            return Ok(());
        }
        withhold(self.worker, self.job, self.connector)
    }
    /// The JSON of a reply; a Slack reply must also say `ok`.
    async fn json(&self, response: reqwest::Response) -> Result<Value> {
        let reply = model::bounded_json(response).await.map_err(|error| {
            // Too long a reply is the item's own; a broken one may be whole
            // the next time.
            if error.message.contains("exceeds") {
                error
            } else {
                with_status(TEMPORARY, error.message)
            }
        })?;
        if self.connector["kind"] == "slack" && reply["ok"] != true {
            let error = slack_refusal(&reply);
            if error.status == StatusCode::UNAUTHORIZED {
                self.denied()?;
            }
            return Err(error);
        }
        Ok(reply)
    }
    /// One provider request within the job's budget, with the connector's
    /// credential; a JSON reply. 401 and 403 withhold the connector's
    /// documents until its next complete sync, except that in a scan a 403 on
    /// one item withholds that item only; rate limits are reported.
    pub async fn request(
        &mut self,
        method: reqwest::Method,
        path: &str,
        query: &[(String, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        let response = self.send(method, path, query, body).await?;
        self.json(response).await
    }
    pub async fn get(&mut self, path: &str, query: Vec<(String, String)>) -> Result<Value> {
        self.request(reqwest::Method::GET, path, &query, None).await
    }
    /// One page of a list, and what its `Link` header says of the next:
    /// `None` without that header, `Some(None)` on the last page.
    async fn page(
        &mut self,
        path: &str,
        query: &[(String, String)],
    ) -> Result<(Value, Option<Option<String>>)> {
        let response = self.send(reqwest::Method::GET, path, query, None).await?;
        let links: Vec<_> = response
            .headers()
            .get_all("link")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        let link = (!links.is_empty()).then(|| next_link(&links.join(", ")));
        Ok((self.json(response).await?, link))
    }
    async fn binary(
        &mut self,
        path: &str,
        query: Vec<(String, String)>,
        limit: usize,
    ) -> Result<Vec<u8>> {
        let mut response = self.send(reqwest::Method::GET, path, &query, None).await?;
        let mut out = Vec::new();
        while let Some(bytes) = response
            .chunk()
            .await
            .map_err(|_| with_status(TEMPORARY, "Source response interrupted"))?
        {
            if out.len() + bytes.len() > limit {
                return Err(Error::bad(format!(
                    "{TOO_LARGE}: the download exceeds {}; raise limits.document_bytes (documents) or limits.document_text_bytes (text) in the configuration file or GRAPHICLE_MAX_DOCUMENT_BYTES or GRAPHICLE_MAX_DOCUMENT_TEXT_BYTES",
                    crate::limits::size(limit)
                )));
            }
            out.extend_from_slice(&bytes);
        }
        Ok(out)
    }
    async fn text(&mut self, path: &str, query: Vec<(String, String)>) -> Result<String> {
        String::from_utf8(
            self.binary(path, query, crate::documents::max_text())
                .await?,
        )
        .map_err(|_| Error::bad("Source is not UTF-8 text"))
    }
}
pub fn pair(key: &str, value: impl ToString) -> (String, String) {
    (key.into(), value.to_string())
}
/// The text of Notion rich text (its runs' plain text, in order) and the
/// byte ranges of its runs annotated as `code`. The text is what the
/// connector stored before documents were linked to code: inline code is
/// recorded beside it, never
/// written into it.
pub fn rich_spans(value: &Value) -> (String, Vec<(usize, usize)>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    for run in value.as_array().into_iter().flatten() {
        let start = text.len();
        text.push_str(
            run["plain_text"]
                .as_str()
                .or(run["text"]["content"].as_str())
                .unwrap_or(""),
        );
        if text.len() > start && run["annotations"]["code"] == true {
            spans.push((start, text.len()));
        }
    }
    (text, spans)
}

/// The text of a Notion page from its title and its rendered blocks, each
/// with the byte ranges of its inline code, and the code spans of the whole
/// text.
pub fn notion_text(
    title: &(String, Vec<(usize, usize)>),
    blocks: &[(String, Vec<(usize, usize)>)],
) -> (String, Vec<(usize, usize)>) {
    let mut text = format!("# {}\n\n", title.0);
    let mut spans: Vec<(usize, usize)> = title.1.iter().map(|(a, b)| (a + 2, b + 2)).collect();
    for (index, (block, marked)) in blocks.iter().enumerate() {
        if index > 0 {
            text.push_str("\n\n");
        }
        let base = text.len();
        spans.extend(marked.iter().map(|(a, b)| (base + a, base + b)));
        text.push_str(block);
    }
    (text, spans)
}

/// A bounded, read-only diagnostic. It never treats one account's access as team ACL proof.
pub async fn probe(worker: &Worker, job: &Job) -> Result<Value> {
    let mut connector = jobs::guarded(&worker.store, job, |db, _, _| {
        one(
            db,
            "SELECT * FROM am_connectors WHERE repository_id=? AND id=? AND state='active'",
            params![job.repository, string(&job.payload, "connector_id", 100)?],
        )?
        .ok_or_else(|| Error::bad("Connector unavailable"))
    })?;
    decode(&mut connector, "config")?;
    let kind = s(&connector, "kind");
    let cfg = &connector["config"];
    let source = crate::extension::installed().source(kind);
    let default = match kind {
        "github" => "https://api.github.com".to_string(),
        "slack" => "https://slack.com/api".to_string(),
        "notion" => "https://api.notion.com/v1".to_string(),
        "gdrive" => "https://www.googleapis.com/drive/v3".to_string(),
        "jira" | "confluence" => string(cfg, "base_url", 2000)?.to_string(),
        _ => match source {
            Some(source) => source.base_url(cfg)?,
            None => return Err(Error::bad("This source does not use a remote account")),
        },
    };
    let endpoint = worker
        .config
        .connector_endpoints
        .get(kind)
        .cloned()
        .unwrap_or(default);
    let url = checked_base(worker, kind, &endpoint)?;
    let loopback = model::loopback(&url);
    let mut remote = Remote {
        worker,
        job,
        connector: &connector,
        base: endpoint.clone(),
        calls: 0,
        limit: 8,
        permissions: BTreeMap::new(),
        last_renewed: None,
    };
    let (identity, target) = match kind {
        "github" => {
            let who = remote.get("user", vec![]).await?;
            let target = remote
                .get(
                    &format!("repos/{}", string(cfg, "repository", 300)?),
                    vec![],
                )
                .await?;
            (
                json!({"id":who["id"],"name":who["login"]}),
                json!({"id":target["id"],"name":target["full_name"]}),
            )
        }
        "slack" => {
            let who = remote.get("auth.test", vec![]).await?;
            let channel = cfg["channels"][0]
                .as_str()
                .ok_or_else(|| Error::bad("Choose a Slack channel"))?;
            let target = remote
                .get("conversations.info", vec![pair("channel", channel)])
                .await?;
            (
                json!({"id":who["user_id"],"team_id":who["team_id"]}),
                json!({"id":target["channel"]["id"],"name":target["channel"]["name"]}),
            )
        }
        "gdrive" => {
            let who = remote.get("about", vec![pair("fields", "user")]).await?;
            let identifier = cfg["folder_id"]
                .as_str()
                .or(cfg["file_ids"][0].as_str())
                .ok_or_else(|| Error::bad("Choose a Drive folder or file"))?;
            let target = remote
                .get(
                    &format!("files/{}", segment(identifier)),
                    vec![
                        pair("fields", "id,name,mimeType"),
                        pair("supportsAllDrives", "true"),
                    ],
                )
                .await?;
            (
                json!({"id":who["user"]["permissionId"],"name":who["user"]["displayName"]}),
                target,
            )
        }
        "notion" => {
            let who = remote.get("users/me", vec![]).await?;
            let identifier = cfg["page_ids"][0]
                .as_str()
                .ok_or_else(|| Error::bad("Choose a Notion page"))?;
            let target = remote
                .get(&format!("pages/{}", segment(identifier)), vec![])
                .await?;
            (
                json!({"id":who["id"],"name":who["name"]}),
                json!({"id":target["id"],"url":target["url"]}),
            )
        }
        "jira" => {
            let who = remote.get("rest/api/3/myself", vec![]).await?;
            let target = remote
                .request(
                    reqwest::Method::POST,
                    "rest/api/3/search/jql",
                    &[],
                    Some(json!({"jql":cfg["jql"],"maxResults":1,"fields":["summary"]})),
                )
                .await?;
            let issues = target["issues"]
                .as_array()
                .ok_or_else(|| Error::bad("Jira did not return an issue listing"))?;
            (
                json!({"id":who["accountId"],"name":who["displayName"]}),
                json!({"query_accepted":true,"sample_items":issues.len(),"zero_matches_is_not_proof_of_project_access":true}),
            )
        }
        "confluence" => {
            let target = if let Some(identifier) = cfg["space_id"].as_str() {
                remote
                    .get(
                        &format!("wiki/api/v2/spaces/{}", segment(identifier)),
                        vec![],
                    )
                    .await?
            } else {
                let r = remote
                    .get(
                        "wiki/api/v2/spaces",
                        vec![
                            pair("keys", string(cfg, "space_key", 100)?),
                            pair("limit", 2),
                        ],
                    )
                    .await?;
                let rows = r["results"]
                    .as_array()
                    .filter(|v| v.len() == 1)
                    .ok_or_else(|| Error::bad("Space is missing, ambiguous, or not accessible"))?;
                rows[0].clone()
            };
            (
                json!({"credential_accepted":true}),
                json!({"id":target["id"],"name":target["name"]}),
            )
        }
        _ => match source {
            Some(source) => source.probe(&mut remote).await?,
            None => unreachable!(),
        },
    };
    jobs::guarded(&worker.store, job, |db, _, _| {
        ensure_connector(db, &connector)
    })?;
    Ok(
        json!({"status":"connected","kind":kind,"identity":identity,"target":target,"requests":remote.calls,"checked_at":now(),
        "endpoint_origin":url.origin().ascii_serialization(),"endpoint_is_loopback":loopback,
        "evidence":if loopback{"local_fixture_response"}else{"remote_api_response"},
        "scope":"Account and first configured target only. This does not certify all documents, team permission equivalence, or the next synchronization."}),
    )
}

pub fn ensure_connector(db: &Connection, connector: &Value) -> Result<()> {
    let current = one(
        db,
        "SELECT generation,config,state FROM am_connectors WHERE id=?",
        [s(connector, "id")],
    )?
    .ok_or_else(|| Error::conflict("Connector removed"))?;
    if current["state"] != "active"
        || current["generation"] != connector["generation"]
        || serde_json::from_str::<Value>(s(&current, "config"))? != connector["config"]
    {
        return Err(Error::conflict("Connector changed during sync"));
    }
    Ok(())
}
pub fn segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}
async fn listing(remote: &mut Remote<'_>, cursor: &Value) -> Result<(Vec<Value>, Value)> {
    let config = remote.connector["config"].clone();
    match s(remote.connector, "kind") {
        "jira" | "confluence" => crate::atlassian::listing(remote, cursor).await,
        "github" => {
            let repository = s(&config, "repository");
            let stage = cursor["stage"].as_str().unwrap_or("issues");
            if stage == "issues" && config["include_issues"] != false {
                // GitHub refuses `page` past 99 on a long list and names the
                // next page itself, with a cursor. A scan that an earlier
                // version left past there goes back to the last page it gives.
                let page = cursor["page"].as_u64().unwrap_or(1).min(99);
                let (path, query) = match cursor["next"].as_str() {
                    Some(next) => crate::atlassian::next_page(&remote.base, next)?,
                    None => (
                        format!("repos/{repository}/issues"),
                        vec![
                            pair("state", "all"),
                            pair("per_page", 100),
                            pair("page", page),
                        ],
                    ),
                };
                let (values, link) = remote.page(&path, &query).await?;
                let items = values
                    .as_array()
                    .ok_or_else(|| Error::bad("Invalid GitHub issue list"))?;
                let next = match link {
                    Some(Some(next)) => {
                        if cursor["next"] == next.as_str() {
                            return Err(Error::bad("GitHub repeated a continuation URL"));
                        }
                        crate::atlassian::next_page(&remote.base, &next)?;
                        json!({"stage":"issues","next":next})
                    }
                    None if items.len() == 100 && page < 99 && cursor["next"].is_null() => {
                        json!({"stage":"issues","page":page+1})
                    }
                    None if items.len() == 100 && cursor["next"].is_null() => {
                        return Err(Error::bad(
                            "GitHub did not name the next page of a long issue list",
                        ));
                    }
                    _ if config["include_files"] != false => json!({"stage":"files"}),
                    _ => Value::Null,
                };
                Ok((
                    items
                        .iter()
                        .map(|v| json!({"type":"issue","value":v}))
                        .collect(),
                    next,
                ))
            } else if config["include_files"] != false {
                let branch = if let Some(branch) = config["branch"].as_str() {
                    branch.to_string()
                } else {
                    let repo = remote.get(&format!("repos/{repository}"), vec![]).await?;
                    string(&repo, "default_branch", 200)?.to_string()
                };
                let tree = remote
                    .get(
                        &format!("repos/{repository}/git/trees/{}", segment(&branch)),
                        vec![pair("recursive", 1)],
                    )
                    .await?;
                if tree["truncated"] == true {
                    return Err(Error::bad(
                        "GitHub truncated the tree; select a smaller repository or sync its checkout locally",
                    ));
                }
                let mut items = Vec::new();
                for item in tree["tree"]
                    .as_array()
                    .ok_or_else(|| Error::bad("Missing GitHub tree"))?
                {
                    // A file over the text limit is listed too, and the
                    // scan reports it under `skipped` without fetching it.
                    if item["type"] == "blob" && item["size"].is_u64() && indexable(s(item, "path"))
                    {
                        items.push(json!({"type":"file","value":item,"commit":tree["sha"]}));
                    }
                }
                Ok((items, Value::Null))
            } else {
                Ok((Vec::new(), Value::Null))
            }
        }
        "slack" => {
            let channels = config["channels"]
                .as_array()
                .ok_or_else(|| Error::bad("Select Slack channel IDs explicitly"))?;
            let index = cursor["channel"].as_u64().unwrap_or(0) as usize;
            if index >= channels.len() {
                return Ok((vec![], Value::Null));
            }
            let channel = channels[index]
                .as_str()
                .ok_or_else(|| Error::bad("Invalid Slack channel ID"))?;
            let mut query = vec![pair("channel", channel), pair("limit", 100)];
            if let Some(next) = cursor["next"].as_str() {
                query.push(pair("cursor", next));
            }
            let response = remote.get("conversations.history", query).await?;
            let messages = response["messages"]
                .as_array()
                .ok_or_else(|| Error::bad("Missing Slack history"))?;
            let mut seen = BTreeSet::new();
            let items = messages
                .iter()
                .filter(|message| !membership_notice(message))
                .filter_map(|message| {
                    let timestamp = message["thread_ts"].as_str().or(message["ts"].as_str())?;
                    if !seen.insert(timestamp) {
                        return None;
                    }
                    Some(json!({"channel":channel,"ts":timestamp,"message":message}))
                })
                .collect();
            let next = response["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or("");
            let next = if !next.is_empty() {
                json!({"channel":index,"next":next})
            } else if index + 1 < channels.len() {
                json!({"channel":index+1})
            } else {
                Value::Null
            };
            Ok((items, next))
        }
        "notion" => Ok((
            config["page_ids"]
                .as_array()
                .ok_or_else(|| Error::bad("Select Notion page IDs explicitly"))?
                .iter()
                .map(|id| json!({"id":id}))
                .collect(),
            Value::Null,
        )),
        "gdrive" => {
            if let Some(ids) = config["file_ids"].as_array()
                && !ids.is_empty()
            {
                return Ok((ids.iter().map(|id| json!({"id":id})).collect(), Value::Null));
            }
            let root = string(&config, "folder_id", 200)?;
            let mut folders: VecDeque<String> = match cursor["folders"].as_array() {
                Some(arr) => arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect(),
                None => VecDeque::from([root.to_string()]),
            };
            let mut visited: BTreeSet<String> = cursor["visited"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut seen_pages: BTreeSet<String> = cursor["seen_pages"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if folders.is_empty() {
                return Ok((vec![], Value::Null));
            }
            let folder = folders[0].clone();
            if !folder
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            {
                return Err(Error::bad("Invalid Drive folder ID"));
            }
            let mut query = vec![
                pair("q", format!("'{folder}' in parents and trashed = false")),
                pair("pageSize", 100),
                pair(
                    "fields",
                    "nextPageToken,files(id,name,mimeType,modifiedTime,webViewLink,trashed,version,md5Checksum,capabilities(canDownload))",
                ),
                pair("supportsAllDrives", "true"),
                pair("includeItemsFromAllDrives", "true"),
            ];
            let current_page = cursor["next"].as_str().map(str::to_string);
            if let Some(next) = &current_page {
                seen_pages.insert(next.clone());
                query.push(pair("pageToken", next));
            }
            let response = remote.get("files", query).await?;
            let mut files = Vec::new();
            let mut queued: BTreeSet<String> = folders.iter().cloned().collect();
            for file in response["files"]
                .as_array()
                .ok_or_else(|| Error::bad("Missing Drive file list"))?
            {
                if file["mimeType"] == "application/vnd.google-apps.folder" {
                    if config["recursive"] != false
                        && let Some(sub_id) = file["id"].as_str()
                        && !sub_id.is_empty()
                        && !visited.contains(sub_id)
                        && queued.insert(sub_id.to_string())
                    {
                        folders.push_back(sub_id.to_string());
                    }
                } else {
                    files.push(file.clone());
                }
            }
            let cap = crate::limits::current().connector_documents;
            if folders.len() + visited.len() > cap {
                return Err(Error::bad(format!(
                    "Drive folder traversal exceeds {} folders; narrow the source's scope, or raise the limit with {}",
                    crate::limits::grouped(cap),
                    crate::limits::raise("connector_documents")
                )));
            }
            let next = if let Some(page) =
                response["nextPageToken"].as_str().filter(|p| !p.is_empty())
            {
                if !seen_pages.insert(page.to_string()) {
                    return Err(Error::bad(
                        "Drive folder listing repeated a pagination token",
                    ));
                }
                if seen_pages.len() > cap {
                    return Err(Error::bad("Drive folder listing exceeded page limit"));
                }
                let folders_vec: Vec<String> = folders.into_iter().collect();
                let visited_vec: Vec<String> = visited.into_iter().collect();
                let pages_vec: Vec<String> = seen_pages.into_iter().collect();
                json!({"folders":folders_vec,"visited":visited_vec,"seen_pages":pages_vec,"next":page})
            } else {
                if let Some(done) = folders.pop_front() {
                    visited.insert(done);
                }
                if folders.is_empty() {
                    Value::Null
                } else {
                    let folders_vec: Vec<String> = folders.into_iter().collect();
                    let visited_vec: Vec<String> = visited.into_iter().collect();
                    json!({"folders":folders_vec,"visited":visited_vec})
                }
            };
            Ok((files, next))
        }
        kind => match crate::extension::installed().source(kind) {
            Some(source) => source.listing(remote, cursor).await,
            None => Err(Error::bad("Unsupported connector listing")),
        },
    }
}
fn indexable(path: &str) -> bool {
    let excluded = [
        ".git",
        "node_modules",
        "vendor",
        "dist",
        "build",
        ".venv",
        "__pycache__",
        ".env",
        ".ssh",
    ];
    if path.split('/').any(|p| {
        excluded.contains(&p)
            || p.starts_with(".env.")
            || p.ends_with(".pem")
            || p.ends_with(".key")
    }) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or("").to_lowercase();
    let ext = name.rsplit('.').next().unwrap_or("");
    if graphicle_memory::structure::expanded_language(path).is_some() {
        return true;
    }
    [
        "md", "mdx", "markdown", "txt", "rst", "py", "js", "jsx", "ts", "tsx", "rs", "go", "java",
        "c", "h", "cpp", "hpp", "toml", "yaml", "yml", "json", "sql", "sh", "css", "html",
    ]
    .contains(&ext)
        || [
            "readme",
            "license",
            "licence",
            "changelog",
            "contributing",
            "authors",
            "notice",
            "makefile",
            "dockerfile",
        ]
        .contains(&name.as_str())
}
/// The document of one listed item; `None` when its provider has it no more.
/// `stored` is the copy the store holds (`scan::Stored`), which is returned
/// again when the provider's own mark of its version is unchanged.
async fn fetch_document(
    remote: &mut Remote<'_>,
    item: &Value,
    stored: Option<&scan::Stored>,
) -> Result<Option<Value>> {
    if let Some(document) = stored.and_then(|stored| stored.unchanged(remote.connector, item)) {
        return Ok(Some(document));
    }
    match s(remote.connector, "kind") {
        "github" => github_document(remote, item).await,
        "slack" => slack_document(remote, item, stored).await,
        "notion" => notion_document(remote, item, stored).await,
        "gdrive" => drive_document(remote, item, stored).await,
        "jira" | "confluence" => crate::atlassian::document(remote, item).await,
        kind => match crate::extension::installed().source(kind) {
            Some(source) => source.document(remote, item).await,
            None => Err(Error::bad("Unsupported connector document")),
        },
    }
}
fn github_file_url(repository: &str, item: &Value) -> String {
    format!(
        "https://github.com/{repository}/blob/{}/{}",
        s(item, "commit"),
        s(&item["value"], "path")
    )
}
async fn github_document(remote: &mut Remote<'_>, item: &Value) -> Result<Option<Value>> {
    let repository = s(&remote.connector["config"], "repository").to_string();
    let value = &item["value"];
    if item["type"] == "file" {
        let size = value["size"].as_u64().unwrap_or(0) as usize;
        if size > crate::documents::max_text() {
            return Err(text_too_large(
                &format!("GitHub file {repository}/{}", s(value, "path")),
                size,
            ));
        }
        let blob = remote
            .get(
                &format!("repos/{repository}/git/blobs/{}", segment(s(value, "sha"))),
                vec![],
            )
            .await?;
        if blob["encoding"] != "base64" {
            return Err(Error::bad("Unsupported GitHub blob encoding"));
        }
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s(&blob, "content").replace(['\n', '\r'], ""))
            .map_err(|_| Error::bad("Invalid GitHub blob"))?;
        let text =
            String::from_utf8(bytes).map_err(|_| Error::bad("GitHub source is not UTF-8"))?;
        return Ok(Some(
            json!({"id":format!("{repository}:file:{}",s(value,"path")),"title":format!("{repository}/{}",s(value,"path")),"content":text,"url":github_file_url(&repository,item),"source_timestamp":null,"metadata":{"git_blob":value["sha"],"git_commit":item["commit"],"revision":scan::revision("github",item)}}),
        ));
    }
    let number = value["number"]
        .as_u64()
        .ok_or_else(|| Error::bad("GitHub issue number missing"))?;
    let mut text = format!(
        "# {}\n\nAuthor: {}\nCreated: {}\nUpdated: {}\nStatus: {}\n\n{}",
        s(value, "title"),
        s(&value["user"], "login"),
        s(value, "created_at"),
        s(value, "updated_at"),
        s(value, "state"),
        s(value, "body")
    );
    if value["comments"].as_u64().unwrap_or(0) > 0 {
        let first = format!("repos/{repository}/issues/{number}/comments");
        let mut page = 1;
        let mut next = (
            first.clone(),
            vec![pair("per_page", 100), pair("page", page)],
        );
        loop {
            let (response, link) = remote.page(&next.0, &next.1).await?;
            let comments = response
                .as_array()
                .ok_or_else(|| Error::bad("Invalid GitHub comments"))?;
            for comment in comments {
                text.push_str(&format!(
                    "\n\nComment by {} at {} (updated {})\n{}",
                    s(&comment["user"], "login"),
                    s(comment, "created_at"),
                    s(comment, "updated_at"),
                    s(comment, "body")
                ));
            }
            if text.len() > crate::documents::max_text() {
                return Err(text_too_large(
                    &format!("GitHub discussion {repository}#{number}"),
                    text.len(),
                ));
            }
            // As in the issue list, a `Link` header knows better than the count.
            next = match link {
                Some(Some(address)) => crate::atlassian::next_page(&remote.base, &address)?,
                None if comments.len() == 100 => {
                    page += 1;
                    (
                        first.clone(),
                        vec![pair("per_page", 100), pair("page", page)],
                    )
                }
                _ => break,
            };
        }
    }
    Ok(Some(
        json!({"id":format!("{repository}:issue:{number}"),"title":value["title"],"content":text,"url":value["html_url"],"source_timestamp":null,"metadata":{"type":if value["pull_request"].is_object(){"pull_request"}else{"issue"},"created_at":value["created_at"],"updated_at":value["updated_at"],"revision":scan::revision("github",item)}}),
    ))
}
/// Whether a Slack message only says that somebody joined or left. One that
/// people answered stays: it is where their thread starts.
fn membership_notice(message: &Value) -> bool {
    ["channel_join", "channel_leave", "group_join", "group_leave"].contains(&s(message, "subtype"))
        && message["reply_count"].as_u64().unwrap_or(0) == 0
        && message["thread_ts"]
            .as_str()
            .is_none_or(|thread| message["ts"] == thread)
}
/// A Slack answer that a scan remembers under `key` (in `Remote::permissions`,
/// beside what an extension keeps there, and in the cursor between runs), so
/// that each member and the workspace are asked for once. Null when the
/// provider has no answer, false when a passing fault kept it from answering.
async fn slack_fact(
    remote: &mut Remote<'_>,
    key: String,
    method: &str,
    query: Vec<(String, String)>,
    read: impl Fn(&Value) -> Value,
) -> Result<Value> {
    if let Some(known) = remote.permissions.get(&key) {
        return Ok(known.clone());
    }
    // One refusal for want of a scope answers for the whole method.
    let refused = format!("{}{method}", scan::SLACK_FACT);
    if remote.permissions.contains_key(&refused) {
        return Ok(Value::Null);
    }
    let value = match remote.get(method, query).await {
        Ok(reply) => read(&reply),
        Err(error) if scan::stops(&error) => return Err(error),
        Err(error) if error.status == TEMPORARY => json!(false),
        Err(error) => {
            if error.status == StatusCode::BAD_REQUEST {
                remote.permissions.insert(refused, Value::Null);
            }
            Value::Null
        }
    };
    remote.permissions.insert(key, value.clone());
    Ok(value)
}
/// The name a Slack member goes by, if the token may read it (`users:read`).
/// `unnamed` is set when it could not be asked for just now.
async fn slack_name(
    remote: &mut Remote<'_>,
    member: &str,
    unnamed: &mut bool,
) -> Result<Option<String>> {
    let name = slack_fact(
        remote,
        format!("{}user:{member}", scan::SLACK_FACT),
        "users.info",
        vec![pair("user", member)],
        |reply| {
            let user = &reply["user"];
            [
                &user["profile"]["display_name"],
                &user["profile"]["real_name"],
                &user["real_name"],
                &user["name"],
            ]
            .into_iter()
            .find(|name| name.as_str().is_some_and(|name| !name.trim().is_empty()))
            .cloned()
            .unwrap_or(Value::Null)
        },
    )
    .await?;
    *unnamed |= name == false;
    Ok(name
        .as_str()
        .map(|name| name.split_whitespace().collect::<Vec<_>>().join(" ")))
}
/// The members a message text mentions as `<@U123>` or `<@U123|name>`, with
/// the text of each mention.
fn slack_mentions(text: &str) -> Vec<(&str, &str)> {
    text.match_indices("<@")
        .filter_map(|(start, _)| {
            let inner = &text[start + 2..];
            let inner = &inner[..inner.find('>')?];
            let member = inner.split('|').next().unwrap_or(inner);
            (!member.is_empty() && member.bytes().all(|b| b.is_ascii_alphanumeric()))
                .then_some((&text[start..start + inner.len() + 3], member))
        })
        .collect()
}
async fn slack_document(
    remote: &mut Remote<'_>,
    item: &Value,
    stored: Option<&scan::Stored>,
) -> Result<Option<Value>> {
    if membership_notice(&item["message"]) {
        return Ok(None);
    }
    let channel = string(item, "channel", 200)?;
    let timestamp = string(item, "ts", 100)?;
    let mut messages = Vec::new();
    let mut cursor = String::new();
    let mut seen_cursors = BTreeSet::new();
    let mut text_bytes = 0usize;
    if item["message"]["reply_count"].as_u64().unwrap_or(0) == 0
        && item["message"]["ts"] == item["ts"]
    {
        text_bytes = text_bytes.saturating_add(s(&item["message"], "text").len());
        if text_bytes > crate::documents::max_text() {
            return Err(text_too_large("a Slack thread", text_bytes));
        }
        messages.push(item["message"].clone());
    } else {
        loop {
            let mut query = vec![
                pair("channel", channel),
                pair("ts", timestamp),
                pair("limit", 100),
            ];
            if !cursor.is_empty() {
                query.push(pair("cursor", &cursor));
            }
            let response = remote.get("conversations.replies", query).await?;
            let page = response["messages"]
                .as_array()
                .ok_or_else(|| Error::bad("Missing Slack thread"))?;
            for msg in page {
                text_bytes = text_bytes.saturating_add(s(msg, "text").len() + 64);
                if text_bytes > crate::documents::max_text() {
                    return Err(text_too_large("a Slack thread", text_bytes));
                }
            }
            messages.extend(page.clone());
            let cap = crate::limits::current().connector_items;
            if messages.len() > cap {
                return Err(too_large(
                    &format!(
                        "a Slack thread has more than {} messages",
                        crate::limits::grouped(cap)
                    ),
                    "connector_items",
                    cap,
                ));
            }
            cursor = s(&response["response_metadata"], "next_cursor").to_string();
            if cursor.is_empty() {
                break;
            }
            if !seen_cursors.insert(cursor.clone()) {
                return Err(Error::bad("Slack thread pagination cursor repeated"));
            }
        }
    }
    messages.sort_by(|a, b| s(a, "ts").cmp(s(b, "ts")));
    messages.dedup_by(|a, b| a["ts"] == b["ts"]);
    let line = |message: &Value, author: &str, text: &str| {
        let ts = s(message, "ts");
        let seconds = ts.split('.').next().unwrap_or("").parse::<i64>().ok();
        let date = seconds
            .and_then(|n| chrono::DateTime::from_timestamp(n, 0))
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| ts.into());
        format!("[{date}] {author}: {text}")
    };
    let member = |message: &Value| {
        message["user"]
            .as_str()
            .or(message["bot_id"].as_str())
            .unwrap_or("unknown")
            .to_string()
    };
    // The thread as its members' IDs tell it, which is how earlier versions
    // stored it. A thread nobody changed keeps the text it has: a new display
    // name, or this version's names, must not outdate what cites it.
    let plain = messages
        .iter()
        .map(|m| line(m, &member(m), s(m, "text")))
        .collect::<Vec<_>>()
        .join("\n\n");
    let revision = format!("1:{}", graphicle_memory::text::sha256(plain.as_bytes()));
    // Names that a passing fault withheld are asked for again.
    let mut unnamed = false;
    let content = match stored {
        Some(stored)
            if stored.revision() == Some(revision.as_str())
                || (stored.content() == plain && stored.metadata()["unnamed"] != true) =>
        {
            stored.content().to_string()
        }
        _ => {
            let mut lines = Vec::new();
            for message in &messages {
                let id = member(message);
                let name = match message["user"].as_str() {
                    Some(user) => slack_name(remote, user, &mut unnamed).await?,
                    None => message["username"].as_str().map(str::to_string),
                };
                let author = name.map_or_else(|| id.clone(), |name| format!("{name} ({id})"));
                let mut text = s(message, "text").to_string();
                for (mention, mentioned) in slack_mentions(s(message, "text")) {
                    if let Some(name) = slack_name(remote, mentioned, &mut unnamed).await? {
                        text = text.replace(mention, &format!("@{name}"));
                    }
                }
                lines.push(line(message, &author, &text));
            }
            lines.join("\n\n")
        }
    };
    let mut metadata = json!({"channel_id":channel,"thread_ts":timestamp,"messages":messages.len(),"files_downloaded":false});
    if unnamed {
        metadata["unnamed"] = json!(true);
    } else {
        metadata["revision"] = json!(revision);
    }
    let site = slack_fact(
        remote,
        format!("{}site", scan::SLACK_FACT),
        "auth.test",
        vec![],
        |reply| reply["url"].clone(),
    )
    .await?;
    let url = site
        .as_str()
        .and_then(|site| url::Url::parse(site).ok())
        .filter(|site| site.scheme() == "https")
        .and_then(|site| {
            site.join(&format!(
                "/archives/{channel}/p{}",
                timestamp.replace('.', "")
            ))
            .ok()
        })
        .map(|url| url.to_string());
    Ok(Some(
        json!({"id":format!("{channel}:{timestamp}"),"title":format!("Slack {channel} · {timestamp}"),"content":content,"url":url,"source_timestamp":null,"metadata":metadata}),
    ))
}
async fn notion_document(
    remote: &mut Remote<'_>,
    item: &Value,
    stored: Option<&scan::Stored>,
) -> Result<Option<Value>> {
    let page_id = string(item, "id", 200)?;
    let page = remote
        .get(&format!("pages/{}", segment(page_id)), vec![])
        .await?;
    if page["archived"] == true || page["in_trash"] == true {
        return Ok(None);
    }
    // Notion dates an edit to the minute, so a page read within that minute
    // may have changed since without another date.
    let edited = page["last_edited_time"].as_str().filter(|edited| {
        chrono::DateTime::parse_from_rfc3339(edited).is_ok_and(|edited| {
            chrono::Utc::now().signed_duration_since(edited) > chrono::Duration::minutes(2)
        })
    });
    let revision = edited.map(|edited| format!("1:{edited}"));
    if let Some(stored) = stored
        && revision.is_some()
        && stored.revision() == revision.as_deref()
    {
        let mut document = stored.document();
        document["url"] = page["url"].clone();
        return Ok(Some(document));
    }
    // Text that belongs to another page or person shows here without this
    // page being edited when it changes.
    let mut borrowed = false;
    let titled = page["properties"]
        .as_object()
        .into_iter()
        .flat_map(|p| p.values())
        .find(|p| p["type"] == "title")
        .map(|p| rich_spans(&p["title"]))
        .filter(|(v, _)| !v.is_empty())
        .unwrap_or_else(|| (format!("Notion {page_id}"), Vec::new()));
    let title = titled.0.clone();
    // A stack holds both block rendering and paginated child fetches. Pushing
    // siblings in reverse keeps each parent's children before its next sibling.
    enum Pending {
        Page(String, usize, String),
        Block(Value, usize),
    }
    let mut work = vec![Pending::Page(page_id.to_string(), 0, String::new())];
    let mut blocks = Vec::new();
    let mut unsupported = BTreeSet::new();
    let mut seen_cursors = BTreeSet::new();
    let mut visited = 0;
    while let Some(item) = work.pop() {
        match item {
            Pending::Page(block_id, depth, cursor) => {
                if depth > 20 {
                    return Err(Error::bad("Notion block tree exceeds depth limit"));
                }
                let mut query = vec![pair("page_size", 100)];
                if !cursor.is_empty() {
                    query.push(pair("start_cursor", cursor));
                }
                let result = remote
                    .get(&format!("blocks/{}/children", segment(&block_id)), query)
                    .await?;
                let children = result["results"]
                    .as_array()
                    .ok_or_else(|| Error::bad("Missing Notion blocks"))?;
                if result["has_more"] == true {
                    let next_cursor = string(&result, "next_cursor", 500)?.to_string();
                    if !seen_cursors.insert((block_id.clone(), next_cursor.clone())) {
                        return Err(Error::bad("Notion block pagination cursor repeated"));
                    }
                    work.push(Pending::Page(block_id, depth, next_cursor));
                }
                for child in children.iter().rev() {
                    work.push(Pending::Block(child.clone(), depth));
                }
            }
            Pending::Block(block, depth) => {
                visited += 1;
                let cap = crate::limits::current().connector_items;
                if visited > cap {
                    return Err(too_large(
                        &format!(
                            "a Notion page has more than {} blocks",
                            crate::limits::grouped(cap)
                        ),
                        "connector_items",
                        cap,
                    ));
                }
                if block["archived"] == true || block["in_trash"] == true {
                    continue;
                }
                let kind = s(&block, "type");
                let value = &block[kind];
                borrowed |= ["child_page", "child_database", "synced_block"].contains(&kind)
                    || value.to_string().contains("\"type\":\"mention\"");
                let (mut text, mut spans) = rich_spans(&value["rich_text"]);
                if kind == "table_row" {
                    let mut row = String::new();
                    spans.clear();
                    for (index, cell) in value["cells"].as_array().into_iter().flatten().enumerate()
                    {
                        if index > 0 {
                            row.push_str(" | ");
                        }
                        let (cell, marked) = rich_spans(cell);
                        spans.extend(marked.iter().map(|(a, b)| (row.len() + a, row.len() + b)));
                        row.push_str(&cell);
                    }
                    text = row;
                }
                if kind == "child_page" {
                    text = s(value, "title").to_string();
                    spans.clear();
                }
                if kind == "code" {
                    // A code block is code, not a mention of it.
                    text = format!("```{}\n{}\n```", s(value, "language"), text);
                    spans.clear();
                }
                if text.is_empty() && !["column_list", "column", "table", "divider"].contains(&kind)
                {
                    unsupported.insert(kind.to_string());
                }
                if !text.is_empty() {
                    let indent = "  ".repeat(depth);
                    let marked = spans
                        .iter()
                        .map(|(a, b)| (indent.len() + a, indent.len() + b))
                        .collect();
                    blocks.push((format!("{indent}{text}"), marked));
                }
                if block["has_children"] == true {
                    work.push(Pending::Page(
                        s(&block, "id").to_string(),
                        depth + 1,
                        String::new(),
                    ));
                }
            }
        }
    }
    let (content, spans) = notion_text(&titled, &blocks);
    let mut document = json!({"id":page_id,"title":title,"content":content,"url":page["url"],"source_timestamp":null,"metadata":{"created_at":page["created_time"],"updated_at":page["last_edited_time"],"unsupported_block_types":unsupported,"provider_order":"page blocks with explicit tree indentation"}});
    if !borrowed && let Some(revision) = revision {
        document["metadata"]["revision"] = json!(revision);
    }
    if let Some(spans) = crate::doc_links::spans_json(&spans) {
        document["code_spans"] = spans;
    }
    Ok(Some(document))
}
/// Refuse an original of `size` bytes that would take the project past its
/// retained-originals limit `cap`. One the store already holds takes no room.
pub(crate) fn original_room(
    db: &Connection,
    repository: &str,
    source: &str,
    sha: &str,
    size: usize,
    cap: usize,
) -> Result<()> {
    if one(
        db,
        "SELECT sha256 FROM am_original_documents WHERE repository_id=? AND source_id=? AND sha256=?",
        params![repository, source, sha],
    )?
    .is_some()
    {
        return Ok(());
    }
    let used: i64 = db.query_row(
        "SELECT coalesce(sum(length(bytes)),0) FROM am_original_documents WHERE repository_id=?",
        [repository],
        |r| r.get(0),
    )?;
    if usize::try_from(used + size as i64).unwrap_or(usize::MAX) > cap {
        return Err(Error::bad(format!(
            "Original document storage exceeds {}; prune retained versions, or raise the limit with {}",
            crate::limits::size(cap),
            crate::limits::raise("retained_original_bytes")
        )));
    }
    Ok(())
}
/// Keep the original bytes of a connector document parsed by
/// `documents::extract` (`parsing`), for **Download original**, within the
/// repository's retained-originals limit (`retained_original_bytes`).
pub fn keep_original(
    remote: &Remote<'_>,
    document: &str,
    name: &str,
    parsing: &Value,
    bytes: &[u8],
) -> Result<()> {
    let source = format!("connector:{}:{document}", s(remote.connector, "id"));
    // No room is about this document; any other failure here is the store's.
    jobs::guarded(&remote.worker.store, remote.job, |db, _, _| {
        ensure_connector(db, remote.connector)?;
        // Forgotten while it was fetched: its file is not kept either.
        if crate::deletion::forgotten(db, s(remote.connector, "id"), document)? {
            return Ok(Ok(()));
        }
        let room = original_room(
            db,
            &remote.job.repository,
            &source,
            s(parsing, "original_sha256"),
            bytes.len(),
            crate::limits::current().retained_original_bytes,
        );
        if room.is_err() {
            return Ok(room);
        }
        db.execute(
            "INSERT INTO am_original_documents VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
            params![
                remote.job.repository,
                s(remote.connector, "id"),
                source,
                s(parsing, "original_sha256"),
                name,
                s(parsing, "parser"),
                s(parsing, "text_sha256"),
                bytes,
                now()
            ],
        )?;
        Ok(Ok(()))
    })
    .map_err(local)?
}
/// Why a Drive file of this type and name cannot be read as text, before it
/// is downloaded.
fn drive_unreadable(mime: &str, name: &str) -> Option<Error> {
    if mime.is_empty()
        || mime.starts_with("text/")
        || [
            "application/json",
            "application/xml",
            "application/vnd.google-apps.document",
            "application/vnd.google-apps.spreadsheet",
            "application/vnd.google-apps.presentation",
        ]
        .contains(&mime)
    {
        return None;
    }
    if mime.starts_with("application/vnd.google-apps.") || !crate::documents::supported(name) {
        return Some(Error::bad(format!(
            "Drive format {mime} is not supported by an installed document parser"
        )));
    }
    crate::documents::helper_missing(name)
}
async fn drive_document(
    remote: &mut Remote<'_>,
    item: &Value,
    stored: Option<&scan::Stored>,
) -> Result<Option<Value>> {
    let file_id = string(item, "id", 200)?;
    let forgotten = jobs::guarded_read(&remote.worker.store, remote.job, |db, _, _| {
        ensure_connector(db, remote.connector)?;
        crate::deletion::forgotten(db, s(remote.connector, "id"), file_id)
    })?;
    if forgotten {
        return Ok(None);
    }
    if let Some(error) = drive_unreadable(s(item, "mimeType"), s(item, "name")) {
        return Err(error);
    }
    let metadata = remote
        .get(
            &format!("files/{}", segment(file_id)),
            vec![
                pair(
                    "fields",
                    "id,name,mimeType,modifiedTime,webViewLink,trashed,size,version,md5Checksum,capabilities(canDownload)",
                ),
                pair("supportsAllDrives", "true"),
            ],
        )
        .await?;
    if metadata["trashed"] == true {
        return Ok(None);
    }
    if let Some(document) = stored.and_then(|stored| stored.unchanged(remote.connector, &metadata))
    {
        return Ok(Some(document));
    }
    let mime = s(&metadata, "mimeType");
    if let Some(error) = drive_unreadable(mime, s(&metadata, "name")) {
        return Err(error);
    }
    let mut parsing = Value::Null;
    let content = if mime == "application/vnd.google-apps.document" {
        remote
            .text(
                &format!("files/{}/export", segment(file_id)),
                vec![pair("mimeType", "text/plain")],
            )
            .await?
    } else if mime.starts_with("text/") || ["application/json", "application/xml"].contains(&mime) {
        remote
            .text(
                &format!("files/{}", segment(file_id)),
                vec![pair("alt", "media"), pair("supportsAllDrives", "true")],
            )
            .await?
    } else {
        let (name,bytes)=match mime {
            "application/vnd.google-apps.spreadsheet"=>(format!("{}.xlsx",s(&metadata,"name")),remote.binary(&format!("files/{}/export",segment(file_id)),vec![pair("mimeType","application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")],crate::documents::max_binary()).await?),
            "application/vnd.google-apps.presentation"=>(format!("{}.pptx",s(&metadata,"name")),remote.binary(&format!("files/{}/export",segment(file_id)),vec![pair("mimeType","application/vnd.openxmlformats-officedocument.presentationml.presentation")],crate::documents::max_binary()).await?),
            _ if crate::documents::supported(s(&metadata,"name"))=>(s(&metadata,"name").to_string(),remote.binary(&format!("files/{}",segment(file_id)),vec![pair("alt","media"),pair("supportsAllDrives","true")],crate::documents::max_binary()).await?),
            _=>return Err(Error::bad(format!("Drive format {mime} is not supported by an installed document parser")))
        };
        parsing = crate::documents::extract(&name, &bytes)?;
        keep_original(remote, file_id, &name, &parsing, &bytes)?;
        s(&parsing, "text").to_string()
    };
    let mut document = json!({"id":file_id,"title":metadata["name"],"content":content,"url":metadata["webViewLink"],"source_timestamp":null,"metadata":{"updated_at":metadata["modifiedTime"],"mime_type":mime,"original_sha256":parsing["original_sha256"],"parser":parsing["parser"],"revision":scan::revision("gdrive",&metadata)}});
    if parsing["unreadable_pages"].is_array() {
        document["metadata"]["unreadable_pages"] = parsing["unreadable_pages"].clone();
    }
    Ok(Some(document))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_header_names_the_next_page_or_none() {
        let next = "https://api.example.test/repositories/7/issues?labels=a,b&page=2&after=x%3D";
        for header in [
            format!("<{next}>; rel=\"next\""),
            format!("<https://api.example.test/first>; rel=\"prev\", <{next}>; rel=\"next\""),
            format!("<{next}>; title=\"more\"; rel=\"next last\", <https://x.test/>; rel=first"),
            format!("<{next}>;rel=next"),
        ] {
            assert_eq!(next_link(&header).as_deref(), Some(next), "{header}");
        }
        for header in [
            "",
            "<https://x.test/a>; rel=\"prev\"",
            "<https://x.test/next",
            "next",
        ] {
            assert_eq!(next_link(header), None, "{header}");
        }
    }

    /// Hosted mode checks an address that a workspace supplied, not one from
    /// the `connector_endpoints` of whoever runs the program.
    #[tokio::test]
    async fn hosted_mode_keeps_the_operators_own_connector_endpoint() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let own = "http://127.0.0.1:9/jira";
        let mut config = model::Config::default();
        config.connector_endpoints.insert("jira".into(), own.into());
        let worker = Worker::new(store, config).unwrap();
        model::with_hosted_mode(true, || {
            assert!(checked_base(&worker, "jira", own).is_ok());
            for supplied in ["http://127.0.0.1:9/wiki", "https://10.0.0.5/wiki"] {
                assert!(checked_base(&worker, "jira", supplied).is_err());
                assert!(checked_base(&worker, "confluence", own).is_err());
            }
        });
        model::with_hosted_mode(false, || {
            assert!(checked_base(&worker, "confluence", own).is_ok());
        });
    }

    /// Replies of HTTP 403 as the providers send them.
    #[test]
    fn a_403_is_a_denial_only_when_its_reason_is_access() {
        let google = |reason: &str| json!({"error":{"code":403,"errors":[{"domain":"usageLimits","reason":reason}]}});
        let limited = |kind: &str, body: Value| {
            no_denial(kind, &body).is_some_and(|e| e.status == StatusCode::TOO_MANY_REQUESTS)
        };
        for reason in [
            "userRateLimitExceeded",
            "rateLimitExceeded",
            "dailyLimitExceeded",
        ] {
            assert!(limited("gdrive", google(reason)), "{reason}");
        }
        assert!(limited(
            "gdrive",
            json!({"error":{"status":"RESOURCE_EXHAUSTED","details":[]}})
        ));
        assert!(limited(
            "gdrive",
            json!({"error":{"details":[{"reason":"RATE_LIMIT_EXCEEDED"}]}})
        ));
        for message in [
            "You have exceeded a secondary rate limit. Please wait a few minutes.",
            "You have triggered an abuse detection mechanism.",
        ] {
            assert!(limited("github", json!({"message":message})), "{message}");
        }
        // About this file, and not about access to it.
        for (kind, body) in [
            ("gdrive", google("exportSizeLimitExceeded")),
            ("gdrive", google("cannotDownloadAbusiveFile")),
            ("github", json!({"errors":[{"code":"too_large"}]})),
        ] {
            let error = no_denial(kind, &body).unwrap();
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
            assert!(provider_status(&error).is_none(), "{error}");
        }
        for (kind, body) in [
            ("gdrive", google("insufficientFilePermissions")),
            ("gdrive", google("accessNotConfigured")),
            (
                "github",
                json!({"message":"Must have admin rights to Repository."}),
            ),
            ("jira", json!({"message":"rateLimitExceeded"})),
            ("gdrive", Value::Null),
        ] {
            assert!(no_denial(kind, &body).is_none(), "{kind} {body}");
        }
    }

    #[test]
    fn a_wait_is_read_from_the_headers_that_mean_one() {
        let wait = |exhausted: bool, headers: &[(&'static str, String)]| {
            let mut map = reqwest::header::HeaderMap::new();
            for (name, value) in headers {
                map.insert(*name, value.parse().unwrap());
            }
            header_wait(&map, exhausted)
        };
        let later = chrono::Utc::now() + chrono::Duration::seconds(600);
        let reset = ("x-ratelimit-reset", later.timestamp().to_string());
        assert_eq!(wait(false, &[("retry-after", "30".into())]), Some(30));
        assert_eq!(
            wait(true, &[("retry-after", "30".into()), reset.clone()]),
            Some(30)
        );
        let date = wait(false, &[("retry-after", later.to_rfc2822())]).unwrap();
        assert!((590..=600).contains(&date), "{date}");
        let left = wait(true, std::slice::from_ref(&reset)).unwrap();
        assert!((590..=600).contains(&left), "{left}");
        // The hourly limit is not used up, so its reset is not the wait.
        assert_eq!(wait(false, &[reset]), None);
        assert_eq!(wait(true, &[("x-ratelimit-reset", "45".into())]), Some(45));
        assert_eq!(wait(true, &[]), None);
    }

    /// The bytes a re-sync brings back are already counted.
    #[test]
    fn an_original_the_store_holds_needs_no_room() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE am_original_documents (repository_id TEXT,source_id TEXT,sha256 TEXT,bytes BLOB)",
        )
        .unwrap();
        db.execute(
            "INSERT INTO am_original_documents VALUES('r','connector:c:plan','one',?)",
            [vec![0u8; 80]],
        )
        .unwrap();
        let room =
            |source: &str, sha: &str, size: usize| original_room(&db, "r", source, sha, size, 100);
        assert!(room("connector:c:plan", "one", 80).is_ok(), "held already");
        assert!(room("connector:c:plan", "two", 20).is_ok());
        let refused = room("connector:c:plan", "two", 21).unwrap_err();
        assert!(
            refused
                .message
                .contains("Original document storage exceeds")
        );
        assert!(
            room("connector:c:other", "one", 80).is_err(),
            "another document"
        );
    }
}
