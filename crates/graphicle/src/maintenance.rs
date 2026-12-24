//! Source removal and local backups share the same persistence boundary.
//! Forgetting (connector.delete, source.forget) is implemented and verified in
//! [`crate::deletion`].
use crate::db::{Connection, params};
use crate::deletion::{self, Scope};
use crate::store::{self, Store, decode, one, repo, rows, s};
use crate::{Error, Result, integer, now, string};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

/// Rows of `sql` still present for each key (the repository binds first,
/// then the key's columns), summed.
fn still_present(
    db: &Connection,
    sql: &str,
    repository: &str,
    keys: impl Iterator<Item = Vec<String>>,
) -> Result<i64> {
    let mut total = 0;
    for key in keys {
        total += db.query_row(
            sql,
            crate::db::params_from_iter(std::iter::once(repository.to_string()).chain(key)),
            |r| r.get::<_, i64>(0),
        )?;
    }
    Ok(total)
}

/// Delete one project: queue the cleanup of its published projections,
/// forget its dependency-index entries, purge its graph cache (with
/// `graph_cache`), delete its rows (they cascade) and sign its receipt,
/// with `removed` added to the receipt's `removed`. Offboarding runs it on
/// its backups too ([`crate::offboard`]), without `graph_cache`: a backup
/// has no graph cache, and the `gf-cache` folder beside it, which may be a
/// link out of the data folder, is never followed.
pub(crate) fn delete_project(
    db: &Connection,
    p: &store::Principal,
    identifier: &str,
    mut removed: Value,
    graph_cache: bool,
) -> Result<Value> {
    let connectors: Vec<String> = rows(
        db,
        "SELECT id FROM am_connectors WHERE repository_id=? ORDER BY id",
        [identifier],
    )?
    .iter()
    .map(|c| s(c, "id").to_string())
    .collect();
    crate::projection::enqueue(db, identifier, "project_deleted")?;
    // A backup's own copy of the project shares the cache with the store, whose
    // deletion cleans it.
    if graph_cache
        && let Some(mut cached) = crate::cached_texts::Texts::when_cached()
        && let Some(project) = one(db, "SELECT * FROM repo_projects WHERE id=?", [identifier])?
    {
        cached.project(db, &project, &connectors)?;
        removed["embedding_cache"] = cached.remove()?;
    }
    removed["references"] =
        deletion::forget_project_references(db, &p.workspace, identifier, &connectors)?;
    if graph_cache && let Some(cache) = crate::graph_projection::cache_root(db, identifier) {
        crate::graph_materialize::purge(&cache)?;
    }
    crate::passage_index::clear(db, identifier)?;
    db.execute("DELETE FROM repo_projects WHERE id=?", [identifier])?;
    store::merge_search(db)?;
    graphicle_memory::cache::clear(identifier).map_err(Error::bad)?;
    deletion::project_receipt(db, p, identifier, &connectors, removed)
}

/// `project.delete` of a project whose snapshot was checked: the PR scratch
/// projects `graphicle pr` keeps for it hold copies of its code, so they go
/// first, each with its own receipt, and the project's receipt names them;
/// `removed` joins the project's receipt's `removed`.
fn delete_with_copies(
    db: &Connection,
    p: &store::Principal,
    identifier: &str,
    mut removed: Value,
) -> Result<Value> {
    let copies = crate::folders::scratch_projects(db, identifier)?;
    let mut scratch = Vec::with_capacity(copies.len());
    for copy in &copies {
        scratch.push(delete_project(db, p, copy, json!({}), true)?);
    }
    if !copies.is_empty() {
        removed["pr_scratch_projects"] = json!(copies);
    }
    let receipt = delete_project(db, p, identifier, removed, true)?;
    let mut result = json!({"deleted":true,"local_backups_are_separate":true,"receipt":receipt});
    if !scratch.is_empty() {
        result["pr_scratch_projects"] = json!(scratch);
    }
    Ok(result)
}

/// Which derived records a deletion covers besides those that cite the
/// documents.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Covers {
    /// Everything computed while the documents were visible: what someone who
    /// asks to forget them expects.
    Visible,
    /// Only what names the documents: for a clean-up nobody asked for, which
    /// must not take other work with it.
    Named,
}

/// Forget the documents in `scope` in the caller's transaction: capture what
/// is covered, forget what was derived from them, erase them, verify and
/// sign. `policy` is what chose them, when it was not the caller by id.
/// `None` when the store holds none of them.
pub(crate) fn forget_documents(
    db: &Connection,
    p: &store::Principal,
    repository: &Value,
    scope: &Scope,
    operation: &str,
    policy: Option<&Value>,
    covers: Covers,
) -> Result<Option<(Value, Value)>> {
    let identifier = s(repository, "id");
    let started = now();
    let mut plan = deletion::plan(db, &p.workspace, identifier, scope)?;
    if covers == Covers::Named {
        plan.by_name();
    }
    if operation != "connector.delete" && plan.sources() == 0 {
        return Ok(None);
    }
    crate::projection::enqueue(
        db,
        identifier,
        if operation == "connector.delete" {
            "connector_deleted"
        } else {
            "source_forgotten"
        },
    )?;
    let since = plan.since().map(str::to_string);
    let mut forgotten = deletion::forget(db, &p.workspace, identifier, scope, since.as_deref())?;
    if covers == Covers::Named {
        forgotten["naming_records"] = deletion::forget_naming(db, identifier, scope)?;
    }
    let erased = deletion::erase(db, identifier, scope)?;
    // In-process features and layouts of forgotten text go now, not at expiry.
    graphicle_memory::cache::clear(identifier).map_err(Error::bad)?;
    let derived = forgotten["memories"].clone();
    let mut event = json!({"derived_records_removed":derived});
    if operation == "retention.forget" {
        event["retention"] = json!(true);
    }
    store::event(db, identifier, "source_forgotten", event)?;
    let receipt = deletion::policy_receipt(
        db, p, repository, operation, plan, &started, forgotten, erased, policy,
    )?;
    Ok(Some((derived, receipt)))
}

/// `retention.apply` with `sources`: forget the documents the policy selects
/// through certified deletion (plan, forget, erase, verify), one receipt per
/// batch of up to 1,000 documents, each carrying the policy. The caller must
/// echo the `plan_hash` of `retention.preview`, so exactly the previewed
/// documents are forgotten.
fn apply_source_retention(
    db: &Connection,
    p: &store::Principal,
    repository: &Value,
    args: &Value,
) -> Result<Value> {
    let policy = crate::retention::SourcePolicy::from_args(args)?;
    let plan = crate::retention::source_plan(db, repository, &policy, chrono::Utc::now())?;
    if args["plan_hash"].as_str() != Some(plan.plan_hash.as_str()) {
        return Err(Error::conflict(
            "The retention plan changed or was not previewed; run retention.preview and pass its plan_hash",
        ));
    }
    let policy_value = json!(policy);
    let mut receipts = Vec::new();
    let mut forgotten_documents = 0usize;
    for (connector, documents) in &plan.documents {
        let listed: Vec<&String> = documents.iter().collect();
        for batch in listed.chunks(deletion::MAX_SCOPE_DOCUMENTS) {
            let scope =
                Scope::document_set(connector, batch.iter().map(|d| (*d).clone()).collect());
            if let Some((_, receipt)) = forget_documents(
                db,
                p,
                repository,
                &scope,
                "retention.forget",
                Some(&policy_value),
                Covers::Visible,
            )? {
                forgotten_documents += batch.len();
                receipts.push(receipt);
            }
        }
    }
    Ok(json!({
        "forgotten_documents": forgotten_documents,
        "plan_hash": plan.plan_hash,
        "cutoff": plan.cutoff,
        "receipts": receipts,
        "receipt": receipts.last().cloned().unwrap_or(Value::Null),
        "local_backups_are_separate": true,
    }))
}

impl Store {
    pub fn maintain(
        &self,
        workspace: &str,
        token: &str,
        operation: &str,
        args: &Value,
    ) -> Result<Value> {
        let mut result = self.authorized(workspace,token,"admin",|db,p| {
            let repository=repo(db,p,string(args,"repository_id",100)?)?;
            let identifier=s(&repository,"id");
            match operation {
                "connector.state" | "connector.delete" | "source.forget"=>{
                    let connector=string(args,"connector_id",100)?;
                    one(db,"SELECT id FROM am_connectors WHERE repository_id=? AND id=?",params![identifier,connector])?.ok_or_else(||Error::bad("Connector unavailable"))?;
                    if operation!="connector.state" {
                        let scope=if operation=="connector.delete" {Scope::connector(connector)} else {Scope::documents(connector,&args["document_ids"])?};
                        let (derived,receipt)=forget_documents(db,p,&repository,&scope,operation,None,Covers::Visible)?.ok_or_else(||Error::bad("None of these documents exist in this connector"))?;
                        return Ok(json!({"deleted":true,"derived_records_removed":derived,"local_backups_are_separate":true,"receipt":receipt}));
                    }
                    let state=string(args,"state",20)?;
                    if !["active","paused"].contains(&state){return Err(Error::bad("Activate or pause this connector"));}
                    db.execute("UPDATE am_connectors SET state=?,generation=generation+1,cursor=NULL,last_sync=NULL WHERE id=?",params![state,connector])?;
                    db.execute("DELETE FROM am_connector_stage WHERE connector_id=?",[connector])?;
                    db.execute("DELETE FROM am_model_cache WHERE repository_id=?",[identifier])?;
                    store::invalidate(db,identifier)?;
                    Ok(json!({"state":state,"remote_sources_withheld_until_sync":state=="active"}))
                },
                "project.delete"=>{
                    if args["expected_snapshot"]!=repository["snapshot"] {return Err(Error::conflict("Project snapshot changed; inspect it before deleting"));}
                    delete_with_copies(db,p,identifier,json!({}))
                },
                "storage.prune"=>{
                    let keep=integer(args,"keep_snapshots",20,1000)?.max(1);
                    let snapshots=rows(db,"SELECT sha256,manifest FROM repo_snapshots WHERE repository_id=? ORDER BY created_at DESC,sha256",[identifier])?;
                    let mut keep_snapshots:BTreeSet<String>=snapshots.iter().take(keep).map(|r|s(r,"sha256").to_string()).collect();
                    keep_snapshots.insert(s(&repository,"snapshot").to_string());
                    for run in rows(db,"SELECT start_snapshot,end_snapshot FROM repo_runs WHERE repository_id=?",[identifier])? {
                        for key in ["start_snapshot","end_snapshot"] {if let Some(v)=run[key].as_str(){keep_snapshots.insert(v.to_string());}}
                    }
                    let mut objects:BTreeSet<String>=store::heads(db,identifier)?.into_values().collect();
                    let mut pruned:Vec<String>=Vec::new();
                    let (mut snapshots_removed,mut objects_removed,mut originals_removed)=(Vec::new(),Vec::new(),Vec::new());
                    for snapshot in &snapshots {
                        if keep_snapshots.contains(s(snapshot,"sha256")) {
                            let manifest:Value=serde_json::from_str(s(snapshot,"manifest"))?;
                            for value in manifest.as_object().into_iter().flat_map(|o|o.values()) {if let Some(sha)=value["sha256"].as_str(){objects.insert(sha.to_string());}}
                        } else {
                            db.execute("DELETE FROM repo_snapshots WHERE repository_id=? AND sha256=?",params![identifier,s(snapshot,"sha256")])?;
                            snapshots_removed.push(s(snapshot,"sha256").to_string());
                        }
                    }
                    for revision in rows(db,"SELECT r.data FROM repo_memory_revisions r JOIN repo_memories m ON m.id=r.memory_id WHERE m.repository_id=?",[identifier])? {
                        let mut memory:Value=serde_json::from_str(s(&revision,"data"))?;decode(&mut memory,"data")?;
                        for sha in memory["data"]["dependencies"].as_object().into_iter().flat_map(|o|o.values()).filter_map(Value::as_str){objects.insert(sha.to_string());}
                    }
                    // Documents a provider deleted: hidden since, erased now.
                    let absent=deletion::erase_absent(db,&p.workspace,identifier)?;
                    let mut freed=0;
                    for object in rows(db,"SELECT sha256,bytes FROM repo_objects WHERE repository_id=?",[identifier])? {
                        if !objects.contains(s(&object,"sha256")){freed+=object["bytes"].as_u64().unwrap_or(0);db.execute("DELETE FROM repo_objects WHERE repository_id=? AND sha256=?",params![identifier,s(&object,"sha256")])?;objects_removed.push(s(&object,"sha256").to_string());}
                    }
                    let syncs_removed=db.execute("DELETE FROM repo_syncs WHERE repository_id=? AND state NOT IN ('pending','preparing')",[identifier])?;
                    let mut originals_freed=0;
                    for original in rows(db,"SELECT source_id,sha256,text_sha256,length(bytes) AS bytes FROM am_original_documents WHERE repository_id=?",[identifier])? {
                        // Keep originals referenced by any retained source object, including snapshots.
                        let current=one(db,"SELECT 1 AS yes FROM am_connector_docs WHERE connector_id IN (SELECT id FROM am_connectors WHERE repository_id=?) AND 'connector:'||connector_id||':'||id=? AND present=1 AND json_extract(metadata,'$.provider_metadata.original_sha256')=?",params![identifier,s(&original,"source_id"),s(&original,"sha256")])?.is_some();
                        if !current && !objects.contains(s(&original,"text_sha256")){
                            originals_freed+=original["bytes"].as_u64().unwrap_or(0);db.execute("DELETE FROM am_original_documents WHERE repository_id=? AND source_id=? AND sha256=?",params![identifier,s(&original,"source_id"),s(&original,"sha256")])?;
                            originals_removed.push((s(&original,"source_id").to_string(),s(&original,"sha256").to_string()));
                        }
                    }
                    // The indexes keep the terms of files that changed or went
                    // away until they are merged: merged here, so they go too.
                    crate::passage_index::merge_on(db,identifier)?;
                    store::merge_search(db)?;
                    let mut result=json!({"bytes_reclaimed":freed+originals_freed,"original_bytes_reclaimed":originals_freed,"kept_snapshots":keep_snapshots.len(),"memory_revisions_preserved":true,"deleted_documents_erased":absent.len()});
                    if !(snapshots_removed.is_empty() && objects_removed.is_empty() && originals_removed.is_empty() && absent.is_empty()) {
                        // Re-count what was pruned, then sign: no silent deletion.
                        let remaining=json!({
                            "repo_snapshots":still_present(db,"SELECT count(*) FROM repo_snapshots WHERE repository_id=? AND sha256=?",identifier,snapshots_removed.iter().map(|k|vec![k.clone()]))?,
                            "repo_objects":still_present(db,"SELECT count(*) FROM repo_objects WHERE repository_id=? AND sha256=?",identifier,objects_removed.iter().map(|k|vec![k.clone()]))?,
                            "am_original_documents":still_present(db,"SELECT count(*) FROM am_original_documents WHERE repository_id=? AND source_id=? AND sha256=?",identifier,originals_removed.iter().map(|(a,b)|vec![a.clone(),b.clone()]))?,
                            "am_connector_docs":still_present(db,"SELECT count(*) FROM am_connector_docs d JOIN am_connectors c ON c.id=d.connector_id WHERE c.repository_id=? AND 'connector:'||d.connector_id||':'||d.id=?",identifier,absent.iter().map(|k|vec![k.clone()]))?,
                            "am_connector_versions":still_present(db,"SELECT count(*) FROM am_connector_versions v JOIN am_connectors c ON c.id=v.connector_id WHERE c.repository_id=? AND 'connector:'||v.connector_id||':'||v.id=?",identifier,absent.iter().map(|k|vec![k.clone()]))?,
                        });
                        pruned.extend(snapshots_removed.iter().map(|k|format!("snapshot:{k}")));
                        pruned.extend(objects_removed.iter().map(|k|format!("object:{k}")));
                        pruned.extend(absent.iter().cloned());
                        pruned.extend(originals_removed.iter().map(|(a,b)|format!("original:{a}@{b}")));
                        let removed=json!({"repo_snapshots":snapshots_removed.len(),"repo_objects":objects_removed.len(),"repo_syncs":syncs_removed,"am_original_documents":originals_removed.len(),"am_connector_docs":absent.len(),"bytes":freed+originals_freed});
                        result["receipt"]=deletion::rows_receipt(db,p,identifier,"storage.prune","storage",json!({"keep_snapshots":keep}),removed,&pruned,remaining,false)?;
                    }
                    Ok(result)
                },
                "retention.apply"=>{
                    if args.get("sources").is_some_and(|v|!v.is_null()) {
                        return apply_source_retention(db,p,&repository,args);
                    }
                    let retention=crate::retention::Retention::from_args(args)?;
                    let mut result=crate::retention::apply(db,identifier,&retention)?;
                    let removed=result["deleted"].clone();
                    if removed.as_object().is_some_and(|counts|counts.values().any(|n|n.as_u64().unwrap_or(0)>0)) {
                        let remaining=crate::retention::remaining(db,identifier,&retention)?;
                        result["receipt"]=deletion::rows_receipt(db,p,identifier,"retention.graph","graph_by_products",json!(retention),removed,&[],remaining,false)?;
                    }
                    Ok(result)
                },
                _=>Err(Error::bad("Unknown maintenance operation"))
            }
        })?;
        if result.get("receipt").is_some() {
            // After commit, flush the deleted pages' old images out of the WAL.
            result["storage"] = deletion::checkpoint(self)?;
        }
        Ok(result)
    }
    /// Offboarding's deletion of a project ([`crate::offboard`]): what
    /// `project.delete` does, with `offboarding` (the files it removed and
    /// what it could not reach) in the project's receipt. Only the owner.
    pub fn offboard_project(
        &self,
        workspace: &str,
        token: &str,
        identifier: &str,
        expected_snapshot: &str,
        offboarding: Value,
    ) -> Result<Value> {
        let mut result = self.authorized(workspace, token, "admin", |db, p| {
            let repository = repo(db, p, identifier)?;
            if s(&repository, "snapshot") != expected_snapshot {
                return Err(Error::conflict(
                    "Project snapshot changed since the offboarding plan was shown; run graphicle offboard again",
                ));
            }
            delete_with_copies(db, p, identifier, json!({"offboarding": offboarding}))
        })?;
        result["storage"] = deletion::checkpoint(self)?;
        Ok(result)
    }
    /// Write a portable backup of the store to `path`, scrubbed of what must
    /// not leave this device, then checked: for a SQLite store a SQLite
    /// file (SQLite's online backup), for a PostgreSQL store an archive
    /// ([`crate::archive`]) of one snapshot of every table, taken while
    /// writers go on.
    pub fn backup(&self, path: &Path) -> Result<Value> {
        if self.engine() == crate::db::Engine::Sqlite {
            return self.backup_sqlite(path);
        }
        if path.exists() || path.is_symlink() {
            return Err(Error::bad(format!(
                "{} already exists; name a new backup file",
                path.display()
            )));
        }
        let scratch = crate::archive::Scratch::new()?;
        crate::archive::snapshot_into(&mut self.connect()?, &scratch)?;
        let backup = scratch.connect()?;
        // A portable source backup must not silently contain unusable encrypted
        // credentials or require copying the device's master key beside it.
        backup.execute_batch("BEGIN; UPDATE am_connectors SET state='paused',last_sync=NULL,cursor=NULL,generation=generation+1 WHERE credential_env LIKE 'secret:%' OR credential_env LIKE 'oauth:%'; UPDATE am_projection_cleanup SET state='paused',lease_token=NULL,lease_until=NULL WHERE state!='complete'; UPDATE am_jobs SET state='cancelled' WHERE state IN ('queued','retry','running'); DELETE FROM am_secrets; COMMIT;")?;
        // Sessions, provisioning tokens and paid entitlements are scrubbed
        // on any store that has the team and commerce tables, whichever
        // edition takes the backup; then installed extensions scrub their
        // own tables.
        crate::store_compat::scrub_backup(&backup)?;
        crate::extension::installed().scrub_backup(&backup)?;
        let written = crate::archive::write(&backup, path)?;
        // Read back the whole file: what restores is what was checked.
        crate::archive::read(path, |_, _| Ok(())).map_err(|_| {
            let _ = std::fs::remove_file(path);
            Error::bad("Backup integrity verification failed")
        })?;
        Ok(
            json!({"path":path,"created_at":now(),"integrity":"ok","format":crate::archive::FORMAT,"tables":written["tables"],"rows":written["rows"],"sha256":written["sha256"],"contains_private_sources":true,"provider_credentials_included":false,"reconnect_accounts_after_restore":true}),
        )
    }

    /// [`Store::backup`] of a SQLite store, as every SQLite release wrote it.
    fn backup_sqlite(&self, path: &Path) -> Result<Value> {
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(path)?;
        drop(file);
        let result = (|| {
            let source = self.connect()?;
            source
                .sqlite_connection()
                .ok_or_else(|| Error::bad("Not a SQLite store"))?
                .backup(
                    rusqlite::MAIN_DB,
                    path,
                    None::<fn(rusqlite::backup::Progress)>,
                )
                .map_err(crate::db::Error::from)?;
            // Opened as every SQLite release opened it: the data folder may
            // be reached through a link.
            let backup = crate::db::Connection::from_sqlite(
                rusqlite::Connection::open(path).map_err(crate::db::Error::from)?,
                path,
            );
            // A portable source backup must not silently contain unusable encrypted
            // credentials or require copying the device's master key beside it.
            backup.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; BEGIN IMMEDIATE; UPDATE am_connectors SET state='paused',last_sync=NULL,cursor=NULL,generation=generation+1 WHERE credential_env LIKE 'secret:%' OR credential_env LIKE 'oauth:%'; UPDATE am_projection_cleanup SET state='paused',lease_token=NULL,lease_until=NULL WHERE state!='complete'; UPDATE am_jobs SET state='cancelled' WHERE state IN ('queued','retry','running'); DELETE FROM am_secrets; COMMIT;")?;
            // Sessions, provisioning tokens and paid entitlements are scrubbed
            // on any store that has the team and commerce tables, whichever
            // edition takes the backup; then installed extensions scrub their
            // own tables, before the copy is compacted.
            crate::store_compat::scrub_backup(&backup)?;
            crate::extension::installed().scrub_backup(&backup)?;
            backup.execute_batch("VACUUM;")?;
            let check: String = backup.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            if check != "ok" {
                return Err(Error::bad("Backup integrity verification failed"));
            }
            Ok(
                json!({"path":path,"created_at":now(),"integrity":"ok","contains_private_sources":true,"provider_credentials_included":false,"reconnect_accounts_after_restore":true}),
            )
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result
    }
}
