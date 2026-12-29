//! Source removal and local backups share the same persistence boundary.
//! Forgetting (connector.delete, source.forget) is implemented and verified in
//! [`crate::deletion`].
use crate::db::{Connection, params};
use crate::deletion::{self, Scope};
use crate::store::{self, Store, decode, one, repo, rows, s};
use crate::{Error, Result, integer, now, string};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

/// Rows still present for single-column keys `(repository_id, key)` in
/// `table`, summed in bounded chunks.
fn still_present_single(
    db: &Connection,
    table: &str,
    column: &str,
    repository: &str,
    keys: &[String],
) -> Result<i64> {
    if keys.is_empty() {
        return Ok(0);
    }
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let sql = if sqlite {
        format!(
            "SELECT count(*) FROM {table} WHERE repository_id=? AND {column} IN (SELECT value FROM json_each(?))"
        )
    } else {
        format!(
            "SELECT count(*) FROM {table} WHERE repository_id=? AND {column} = ANY(CAST(?::text AS text[]))"
        )
    };
    let mut stmt = db.prepare_cached(&sql)?;
    let mut total = 0i64;
    for chunk in keys.chunks(crate::db::Batch::ROWS) {
        let arg = if sqlite {
            json!(chunk).to_string()
        } else {
            crate::db::text_array(chunk)
        };
        total += stmt.query_row(params![repository, arg], |r| r.get::<_, i64>(0))?;
    }
    Ok(total)
}

fn delete_single_chunked(
    db: &Connection,
    table: &str,
    column: &str,
    repository: &str,
    keys: &[String],
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let sql = if sqlite {
        format!(
            "DELETE FROM {table} WHERE repository_id=? AND {column} IN (SELECT value FROM json_each(?))"
        )
    } else {
        format!(
            "DELETE FROM {table} WHERE repository_id=? AND {column} = ANY(CAST(?::text AS text[]))"
        )
    };
    let mut stmt = db.prepare_cached(&sql)?;
    for chunk in keys.chunks(crate::db::Batch::ROWS) {
        let arg = if sqlite {
            json!(chunk).to_string()
        } else {
            crate::db::text_array(chunk)
        };
        stmt.execute(params![repository, arg])?;
    }
    Ok(())
}

fn still_present_originals(
    db: &Connection,
    repository: &str,
    keys: &[(String, String)],
) -> Result<i64> {
    if keys.is_empty() {
        return Ok(0);
    }
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let mut total = 0i64;
    if sqlite {
        let mut stmt = db.prepare_cached(
            "SELECT count(*) FROM am_original_documents WHERE repository_id=?1 AND (source_id, sha256) IN (SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') FROM json_each(?2))",
        )?;
        for chunk in keys.chunks(crate::db::Batch::ROWS) {
            total += stmt.query_row(params![repository, json!(chunk).to_string()], |r| {
                r.get::<_, i64>(0)
            })?;
        }
    } else {
        let mut stmt = db.prepare_cached(
            "SELECT count(*) FROM am_original_documents WHERE repository_id=?1 AND (source_id, sha256) IN (SELECT u.source_id, u.sha256 FROM unnest(CAST(?2::text AS text[]), CAST(?3::text AS text[])) AS u(source_id, sha256))",
        )?;
        for chunk in keys.chunks(crate::db::Batch::ROWS) {
            let sources: Vec<&str> = chunk.iter().map(|(s, _)| s.as_str()).collect();
            let shas: Vec<&str> = chunk.iter().map(|(_, h)| h.as_str()).collect();
            total += stmt.query_row(
                params![
                    repository,
                    crate::db::text_array(&sources),
                    crate::db::text_array(&shas)
                ],
                |r| r.get::<_, i64>(0),
            )?;
        }
    }
    Ok(total)
}

fn delete_originals_chunked(
    db: &Connection,
    repository: &str,
    keys: &[(String, String)],
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    if sqlite {
        let mut stmt = db.prepare_cached(
            "DELETE FROM am_original_documents WHERE repository_id=?1 AND (source_id, sha256) IN (SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') FROM json_each(?2))",
        )?;
        for chunk in keys.chunks(crate::db::Batch::ROWS) {
            stmt.execute(params![repository, json!(chunk).to_string()])?;
        }
    } else {
        let mut stmt = db.prepare_cached(
            "DELETE FROM am_original_documents WHERE repository_id=?1 AND (source_id, sha256) IN (SELECT u.source_id, u.sha256 FROM unnest(CAST(?2::text AS text[]), CAST(?3::text AS text[])) AS u(source_id, sha256))",
        )?;
        for chunk in keys.chunks(crate::db::Batch::ROWS) {
            let sources: Vec<&str> = chunk.iter().map(|(s, _)| s.as_str()).collect();
            let shas: Vec<&str> = chunk.iter().map(|(_, h)| h.as_str()).collect();
            stmt.execute(params![
                repository,
                crate::db::text_array(&sources),
                crate::db::text_array(&shas)
            ])?;
        }
    }
    Ok(())
}

fn still_present_connector_rows(
    db: &Connection,
    table: &str,
    repository: &str,
    sources: &[String],
) -> Result<i64> {
    if sources.is_empty() {
        return Ok(0);
    }
    let sqlite = db.engine() == crate::db::Engine::Sqlite;
    let sql = if sqlite {
        format!(
            "SELECT count(*) FROM {table} x JOIN am_connectors c ON c.id=x.connector_id WHERE c.repository_id=?1 AND ('connector:'||x.connector_id||':'||x.id) IN (SELECT value FROM json_each(?2))"
        )
    } else {
        format!(
            "SELECT count(*) FROM {table} x JOIN am_connectors c ON c.id=x.connector_id WHERE c.repository_id=?1 AND ('connector:'||x.connector_id||':'||x.id) = ANY(CAST(?2::text AS text[]))"
        )
    };
    let mut stmt = db.prepare_cached(&sql)?;
    let mut total = 0i64;
    for chunk in sources.chunks(crate::db::Batch::ROWS) {
        let arg = if sqlite {
            json!(chunk).to_string()
        } else {
            crate::db::text_array(chunk)
        };
        total += stmt.query_row(params![repository, arg], |r| r.get::<_, i64>(0))?;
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
    pack_directory: Option<&Path>,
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
    if let Some(directory) = pack_directory {
        let packs = crate::muse_code::purge_packs(directory, identifier)?;
        if packs > 0 {
            removed["muse_code_packs"] = json!(packs);
        }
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
    pack_directory: Option<&Path>,
) -> Result<Value> {
    let copies = crate::folders::scratch_projects(db, identifier)?;
    let mut scratch = Vec::with_capacity(copies.len());
    for copy in &copies {
        scratch.push(delete_project(
            db,
            p,
            copy,
            json!({}),
            true,
            pack_directory,
        )?);
    }
    if !copies.is_empty() {
        removed["pr_scratch_projects"] = json!(copies);
    }
    let receipt = delete_project(db, p, identifier, removed, true, pack_directory)?;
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
        let mut pruned_repository: Option<String> = None;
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
                    delete_with_copies(db,p,identifier,json!({}),Some(&self.directory))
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
                            snapshots_removed.push(s(snapshot,"sha256").to_string());
                        }
                    }
                    delete_single_chunked(db, "repo_snapshots", "sha256", identifier, &snapshots_removed)?;
                    for revision in rows(db,"SELECT r.data FROM repo_memory_revisions r JOIN repo_memories m ON m.id=r.memory_id WHERE m.repository_id=?",[identifier])? {
                        let mut memory:Value=serde_json::from_str(s(&revision,"data"))?;decode(&mut memory,"data")?;
                        for sha in memory["data"]["dependencies"].as_object().into_iter().flat_map(|o|o.values()).filter_map(Value::as_str){objects.insert(sha.to_string());}
                    }
                    for pending in rows(db,"SELECT manifest FROM repo_syncs WHERE repository_id=? AND state IN ('pending','preparing')",[identifier])? {
                        if let Ok(manifest)=serde_json::from_str::<Value>(s(&pending,"manifest")) {
                            for value in manifest.as_object().into_iter().flat_map(|o|o.values()) {
                                if let Some(sha)=value["sha256"].as_str() {
                                    objects.insert(sha.to_string());
                                }
                            }
                        }
                    }
                    // Documents a provider deleted: hidden since, erased now.
                    let absent:Vec<String>=deletion::erase_absent(db,&p.workspace,identifier)?.into_iter().collect();
                    let mut freed=0;
                    for object in rows(db,"SELECT sha256,bytes FROM repo_objects WHERE repository_id=?",[identifier])? {
                        if !objects.contains(s(&object,"sha256")){freed+=object["bytes"].as_u64().unwrap_or(0);objects_removed.push(s(&object,"sha256").to_string());}
                    }
                    delete_single_chunked(db, "repo_objects", "sha256", identifier, &objects_removed)?;
                    let syncs_removed=db.execute("DELETE FROM repo_syncs WHERE repository_id=? AND state NOT IN ('pending','preparing')",[identifier])?;
                    let mut originals_freed=0;
                    for original in rows(db,"SELECT source_id,sha256,text_sha256,length(bytes) AS bytes FROM am_original_documents WHERE repository_id=?",[identifier])? {
                        // Keep originals referenced by any retained source object, including snapshots.
                        let current=one(db,"SELECT 1 AS yes FROM am_connector_docs WHERE connector_id IN (SELECT id FROM am_connectors WHERE repository_id=?) AND 'connector:'||connector_id||':'||id=? AND present=1 AND json_extract(metadata,'$.provider_metadata.original_sha256')=?",params![identifier,s(&original,"source_id"),s(&original,"sha256")])?.is_some();
                        if !current && !objects.contains(s(&original,"text_sha256")){
                            originals_freed+=original["bytes"].as_u64().unwrap_or(0);
                            originals_removed.push((s(&original,"source_id").to_string(),s(&original,"sha256").to_string()));
                        }
                    }
                    delete_originals_chunked(db, identifier, &originals_removed)?;
                    store::merge_search(db)?;
                    let mut result=json!({"bytes_reclaimed":freed+originals_freed,"original_bytes_reclaimed":originals_freed,"kept_snapshots":keep_snapshots.len(),"memory_revisions_preserved":true,"deleted_documents_erased":absent.len()});
                    if !(snapshots_removed.is_empty() && objects_removed.is_empty() && originals_removed.is_empty() && absent.is_empty()) {
                        // Re-count what was pruned, then sign: no silent deletion.
                        let remaining=json!({
                            "repo_snapshots":still_present_single(db,"repo_snapshots","sha256",identifier,&snapshots_removed)?,
                            "repo_objects":still_present_single(db,"repo_objects","sha256",identifier,&objects_removed)?,
                            "am_original_documents":still_present_originals(db,identifier,&originals_removed)?,
                            "am_connector_docs":still_present_connector_rows(db,"am_connector_docs",identifier,&absent)?,
                            "am_connector_versions":still_present_connector_rows(db,"am_connector_versions",identifier,&absent)?,
                        });
                        pruned.extend(snapshots_removed.iter().map(|k|format!("snapshot:{k}")));
                        pruned.extend(objects_removed.iter().map(|k|format!("object:{k}")));
                        pruned.extend(absent.iter().cloned());
                        pruned.extend(originals_removed.iter().map(|(a,b)|format!("original:{a}@{b}")));
                        let removed=json!({"repo_snapshots":snapshots_removed.len(),"repo_objects":objects_removed.len(),"repo_syncs":syncs_removed,"am_original_documents":originals_removed.len(),"am_connector_docs":absent.len(),"bytes":freed+originals_freed});
                        result["receipt"]=deletion::rows_receipt(db,p,identifier,"storage.prune","storage",json!({"keep_snapshots":keep}),removed,&pruned,remaining,false)?;
                    }
                    pruned_repository=Some(identifier.to_string());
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
        if let Some(identifier) = pruned_repository {
            // The passage index keeps the terms of files that changed or went
            // away until it is merged: merged outside the write transaction
            // so segment merging never holds the store write lock.
            // The prune is committed by now: its receipt is returned
            // whatever happens to the merge, which a later one does again.
            if let Err(error) = crate::passage_index::merge_store(self, &identifier) {
                result["passage_index"] = json!({"error": error.message});
            }
        }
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
            delete_with_copies(
                db,
                p,
                identifier,
                json!({"offboarding": offboarding}),
                Some(&self.directory),
            )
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
        if crate::db::read_only() {
            return Err(Error::bad(format!(
                "{}: PostgreSQL backup scrubs credentials in a temporary server-side schema and requires a writable database",
                crate::db::READ_ONLY_REFUSAL
            )));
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
