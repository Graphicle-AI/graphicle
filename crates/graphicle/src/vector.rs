//! Optional Qdrant index. Only identities and vectors are projected; original text stays canonical.
use crate::db::params;
use crate::{
    Error, Result,
    jobs::{self, Job, Worker},
    model, query,
    store::{Store, decode, one, repo, rows, s},
    string,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
fn point(identity: &str) -> String {
    let h = graphicle_memory::text::sha256(identity.as_bytes());
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}
pub fn configure(store: &Store, workspace: &str, token: &str, args: &Value) -> Result<Value> {
    store.authorized_read(workspace, token, "admin", |db, p| {
        repo(db, p, string(args, "repository_id", 100)?)?;
        Ok(())
    })?;
    let endpoint = string(args, "endpoint", 2000)?;
    model::checked_url_for(endpoint, model::is_hosted())?;
    let reference = args["credential_ref"].as_str();
    if let Some(r) = reference {
        store.resolve_credential(workspace, r)?;
    }
    let collection = string(args, "collection", 100)?;
    if !collection
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(Error::bad("Use an alphanumeric collection name"));
    }
    let config = json!({"endpoint":endpoint,"collection":collection,"credential_ref":reference});
    store.authorized(workspace,token,"admin",|db,p|{let repository=repo(db,p,string(args,"repository_id",100)?)?;if let Ok(old)=self::config(db,s(&repository,"id"))&& old!=config{crate::projection::enqueue_config(db,workspace,s(&repository,"id"),"qdrant",&old,"backend_reconfigured")?;}db.execute("INSERT INTO am_backends VALUES(?,?,?) ON CONFLICT(repository_id,kind) DO UPDATE SET config=excluded.config",params![s(&repository,"id"),"qdrant",config.to_string()])?;Ok(json!({"configured":true,"stored_remotely":"vectors and opaque source identities; no original text"}))})
}
async fn request(
    store: &Store,
    client: &reqwest::Client,
    workspace: &str,
    config: &Value,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let target = format!(
        "{}/collections/{}{}",
        s(config, "endpoint").trim_end_matches('/'),
        s(config, "collection"),
        path
    );
    let client =
        model::client_for_hosted_or_default(&target, std::time::Duration::from_secs(180), client)?;
    let mut request = client.request(method, &target);
    if let Some(reference) = config["credential_ref"].as_str() {
        request = request.header("api-key", store.resolve_credential(workspace, reference)?);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request
        .send()
        .await
        .map_err(|_| Error::bad("Vector index request failed"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(json!({"missing":true}));
    }
    model::bounded_json(response).await
}
fn config(db: &crate::db::Connection, repository: &str) -> Result<Value> {
    let mut row = one(
        db,
        "SELECT config FROM am_backends WHERE repository_id=? AND kind='qdrant'",
        [repository],
    )?
    .ok_or_else(|| Error::bad("Configure a Qdrant collection first"))?;
    decode(&mut row, "config")?;
    Ok(row["config"].clone())
}
fn validate_collection(collection: &Value, size: u64) -> Result<()> {
    let vectors = &collection["result"]["config"]["params"]["vectors"];
    if vectors["size"].as_u64() != Some(size) {
        return Err(Error::bad(
            "Qdrant collection dimensions differ from the embedding model",
        ));
    }
    if vectors["distance"] != "Cosine" {
        return Err(Error::bad(
            "Qdrant collection distance must be Cosine for Graphicle vector ranking",
        ));
    }
    Ok(())
}
pub(crate) async fn clear_projection(
    store: &Store,
    client: &reqwest::Client,
    workspace: &str,
    config: &Value,
    scope: &str,
) -> Result<()> {
    request(
        store,
        client,
        workspace,
        config,
        reqwest::Method::POST,
        "/points/delete?wait=true",
        Some(json!({"filter":{"must":[{"key":"scope","match":{"value":scope}}]}})),
    )
    .await?;
    Ok(())
}
/// The part of a project's collection one point belongs to: `source` for a
/// source passage, which every credential reads, `memory` for shared memory,
/// and `memory:<namespace>` for a namespace's memory. A reader accepts only
/// the points of the parts it reads ([`readable`]), beside its own
/// candidates' identities and fingerprints.
fn partition(identity: &str, namespace: Option<&str>) -> String {
    match (identity.starts_with("memory:"), namespace) {
        (false, _) => "source".to_string(),
        (true, None) => "memory".to_string(),
        (true, Some(namespace)) => format!("memory:{namespace}"),
    }
}

/// The parts of the collection a scope reads (its [`MemoryScope::bind`]):
/// the sources and its own memory.
///
/// [`MemoryScope::bind`]: crate::memory_scope::MemoryScope::bind
fn readable(namespace: Option<&str>) -> [String; 2] {
    [partition("", None), partition("memory:", namespace)]
}

fn publish_state_marker(
    db: &crate::db::Connection,
    repository: &Value,
    p: &crate::store::Principal,
) -> Result<String> {
    let repo_docs = crate::memory::repository_documents(db, repository, false)?;
    let conn_docs = crate::memory::connector_documents(db, repository, p)?;
    let mems = rows(
        db,
        "SELECT id,revision,state FROM repo_memories WHERE repository_id=? AND memory_namespace IS NOT DISTINCT FROM ? ORDER BY id",
        params![s(repository, "id"), p.memory_scope().bind()],
    )?;
    let private_reviewed = rows(
        db,
        "SELECT id,memory_namespace,revision FROM repo_memories WHERE repository_id=? AND state='reviewed' AND memory_namespace IS NOT NULL ORDER BY memory_namespace,id",
        [s(repository, "id")],
    )?;
    let links = rows(
        db,
        "SELECT claim_id,subject_id,object_id FROM am_entity_links WHERE repository_id=? AND memory_namespace IS NOT DISTINCT FROM ? ORDER BY claim_id,subject_id,object_id",
        params![s(repository, "id"), p.memory_scope().bind()],
    )?;
    Ok(crate::digest(&json!({
        "repo_docs": crate::memory::state(&repo_docs),
        "conn_docs": crate::memory::state(&conn_docs),
        "memories": mems,
        "private_reviewed": private_reviewed,
        "links": links,
    })))
}

pub async fn publish(
    store: &Store,
    client: &reqwest::Client,
    workspace: &str,
    token: &str,
    args: &Value,
) -> Result<Value> {
    let (config, snapshot, vectors, revision, initial_marker) =
        store.authorized_read(workspace, token, "admin", |db, p| {
            let r = repo(db, p, string(args, "repository_id", 100)?)?;
            let snapshot = query::snapshot(db, &r, p)?;
            let initial_marker = publish_state_marker(db, &r, p)?;
            let (candidates, _) = query::candidates(&snapshot)?;
            let valid = candidates
                .iter()
                .map(|c| (s(c, "identity"), s(c, "source_sha")))
                .collect::<BTreeMap<_, _>>();
            let mut vectors = rows(
                db,
                "SELECT * FROM am_vectors WHERE repository_id=? AND model_key=? ORDER BY identity",
                params![s(&r, "id"), string(args, "model_key", 64)?],
            )?;
            let reviewed_private: std::collections::BTreeSet<(String, String)> = rows(
                db,
                "SELECT id, memory_namespace FROM repo_memories WHERE repository_id=? AND state='reviewed' AND memory_namespace IS NOT NULL",
                [s(&r, "id")],
            )?
            .into_iter()
            .filter_map(|row| {
                Some((
                    s(&row, "id").to_string(),
                    row["memory_namespace"].as_str()?.to_string(),
                ))
            })
            .collect();
            // The owner publishes for every scope: what its own view holds
            // current, and each namespace's reviewed memory passages, which
            // only that namespace's readers accept, and only while current for
            // them ([`ranking`]). Draft or retired private memory vectors are
            // never uploaded to the external backend.
            vectors.retain(|v| {
                valid.get(s(v, "identity")) == Some(&s(v, "source_sha"))
                    || s(v, "identity")
                        .strip_prefix("memory:")
                        .zip(v["memory_namespace"].as_str())
                        .is_some_and(|(id, ns)| {
                            reviewed_private.contains(&(id.to_string(), ns.to_string()))
                        })
            });
            for v in &mut vectors {
                decode(v, "vector")?;
            }
            let cfg = config(db, s(&r, "id"))?;
            crate::projection::ready(db, s(&r, "id"), "qdrant", &cfg)?;
            let revision = crate::projection::marker(db, s(&r, "id"), "qdrant", &cfg)?;
            Ok((cfg, snapshot, vectors, revision, initial_marker))
        })?;
    if vectors.is_empty() {
        return Err(Error::bad(
            "Embed this source snapshot before publishing its vector index",
        ));
    }
    let size = vectors[0]["dimensions"].as_u64().unwrap_or(0);
    if size == 0 || vectors.iter().any(|v| v["dimensions"] != size) {
        return Err(Error::bad("Vector dimensions do not match"));
    }
    let scope = s(&snapshot.repository, "id");
    let mut touched = false;
    let result=async {
    let exists = request(
        store,
        client,
        workspace,
        &config,
        reqwest::Method::GET,
        "",
        None,
    )
    .await?;
    if exists["missing"] == true {
        touched=true;
        request(
            store,
            client,
            workspace,
            &config,
            reqwest::Method::PUT,
            "",
            Some(json!({"vectors":{"size":size,"distance":"Cosine"}})),
        )
        .await?;
    } else {
        validate_collection(&exists, size)?;
    }
    let generation = crate::id();
    let model_key = string(args, "model_key", 64)?;
    for batch in vectors.chunks(64) {
        store.authorized_read(workspace, token, "admin", |db, p| {
            let r = repo(db, p, scope)?;
            if publish_state_marker(db, &r, p)? != initial_marker
                || crate::projection::marker(db, scope, "qdrant", &config)? != revision
            {
                return Err(Error::conflict("Sources changed during vector publication"));
            }
            Ok(())
        })?;
        let points=batch.iter().map(|v|json!({"id":point(&format!("{scope}:{model_key}:{}",s(v,"identity"))),"vector":v["vector"],"payload":{"scope":scope,"identity":v["identity"],"source_sha":v["source_sha"],"model_key":model_key,"generation":generation,"partition":partition(s(v,"identity"),v["memory_namespace"].as_str())}})).collect::<Vec<_>>();
        touched=true;
        request(
            store,
            client,
            workspace,
            &config,
            reqwest::Method::PUT,
            "/points?wait=true",
            Some(json!({"points":points})),
        )
        .await?;
    }
    let current = store.authorized_read(workspace, token, "admin", |db, p| {
        let r = repo(db, p, scope)?;
        Ok(publish_state_marker(db, &r, p)? == initial_marker
            && crate::projection::marker(db, scope, "qdrant", &config)? == revision)
    })?;
    if !current {
        return Err(Error::conflict(
            "Source snapshot changed; only current identities can be retrieved, and publication should be repeated",
        ));
    }
    request(store,client,workspace,&config,reqwest::Method::POST,"/points/delete?wait=true",Some(json!({"filter":{"must":[{"key":"scope","match":{"value":scope}},{"key":"model_key","match":{"value":model_key}}],"must_not":[{"key":"generation","match":{"value":generation}}]}}))).await?;
    Ok(
        json!({"published":vectors.len(),"dimensions":size,"model_key":model_key,"source_state":snapshot.state}),
    )
    }.await;
    if touched && result.is_err() {
        store.transaction(|db| {
            crate::projection::enqueue_config(
                db,
                workspace,
                scope,
                "qdrant",
                &config,
                "publication_incomplete",
            )
        })?;
    }
    result
}
pub async fn ranking(
    worker: &Worker,
    job: &Job,
    candidates: &[Value],
    vector: &[f64],
    model_key: &str,
) -> Result<Value> {
    if vector.is_empty() || vector.len() > 8192 || vector.iter().any(|n| !n.is_finite()) {
        return Err(Error::bad("Invalid search vector"));
    }
    let (config, memory_scope) = jobs::guarded_read(&worker.store, job, |db, p, _| {
        Ok((config(db, &job.repository)?, p.memory_scope().clone()))
    })?;
    let readable = readable(memory_scope.bind());
    let valid = candidates
        .iter()
        .map(|v| (s(v, "identity"), s(v, "source_sha")))
        .collect::<BTreeMap<_, _>>();
    // Filter by scope, model_key, and partition in Qdrant; verify canonical
    // authorized candidates on the bounded top-K result below.
    let result = request(
        &worker.store,
        &worker.client,
        &job.workspace,
        &config,
        reqwest::Method::POST,
        "/points/query",
        Some(json!({
            "query": vector,
            "limit": 200,
            "with_payload": true,
            "filter": {
                "must": [
                    {"key": "scope", "match": {"value": job.repository}},
                    {"key": "model_key", "match": {"value": model_key}}
                ],
                "should": [
                    {"key": "partition", "match": {"any": readable}},
                    {"is_empty": {"key": "partition"}}
                ]
            }
        })),
    )
    .await?;
    if result["missing"] == true {
        return Err(Error::bad(
            "Qdrant collection is unavailable; publish the index first",
        ));
    }
    jobs::guarded_read(&worker.store, job, |_, _, _| Ok(()))?;
    let ranked = result["result"]["points"]
        .as_array()
        .ok_or_else(|| Error::bad("Vector backend returned an invalid result"))?
        .iter()
        .filter(|p| {
            p["payload"]["scope"] == job.repository
                && p["payload"]["model_key"] == model_key
                && valid.get(s(&p["payload"], "identity")) == Some(&s(&p["payload"], "source_sha"))
                // A point of a release before partitions is shared.
                && p["payload"]["partition"]
                    .as_str()
                    .is_none_or(|part| readable.iter().any(|r| r == part))
        })
        .map(|p| p["payload"]["identity"].clone())
        .collect::<Vec<_>>();
    Ok(json!({"semantic":ranked}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_collection_must_match_dimensions_and_cosine_distance() {
        let collection = |size, distance| json!({"result":{"config":{"params":{"vectors":{"size":size,"distance":distance}}}}});

        assert!(validate_collection(&collection(3, "Cosine"), 3).is_ok());
        assert!(validate_collection(&collection(3, "Dot"), 3).is_err());
        assert!(validate_collection(&collection(3, "Euclid"), 3).is_err());
        assert!(validate_collection(&collection(4, "Cosine"), 3).is_err());
    }

    #[test]
    fn partitions_keep_each_namespace_apart() {
        assert_eq!(partition("file:a.md#0", None), "source");
        assert_eq!(partition("file:a.md#0", Some("dev-a")), "source");
        assert_eq!(partition("memory:m1", None), "memory");
        assert_eq!(partition("memory:m1", Some("dev-a")), "memory:dev-a");
        assert_eq!(readable(None), ["source", "memory"]);
        assert_eq!(readable(Some("dev-a")), ["source", "memory:dev-a"]);
    }
}
