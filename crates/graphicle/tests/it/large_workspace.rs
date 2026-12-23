//! Stores that hold many projects: removing one costs what it holds, and
//! linking a document costs what it names, however much the others hold.
//!
//! `measure_removal` and `measure_links` print timings of a synthetic store
//! as JSON lines and are run by hand (`--ignored --exact --nocapture`), with
//! an optimised build. They read their sizes from `GF_SCALE_*`.
use graphicle_runtime::{
    db::{Connection, Engine},
    jobs,
    store::{self, Store, s},
};
use serde_json::{Value, json};
use std::time::Instant;
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    store: Store,
    workspace: String,
    key: String,
}

impl Fixture {
    fn new() -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Large").unwrap();
        Self {
            dir,
            store,
            workspace: s(&ws, "id").to_string(),
            key: s(&ws, "capability").to_string(),
        }
    }
    fn project(&self, key: &str) -> String {
        let args = json!({"project_key":key,"name":key});
        s(
            &self
                .store
                .register(&self.workspace, &self.key, &args)
                .unwrap(),
            "id",
        )
        .to_string()
    }
    fn sync(&self, repo: &str, files: &[(String, String)]) {
        let (ws, key) = (&self.workspace, &self.key);
        let state = self
            .store
            .project_status(ws, key, &json!({"repository_id":repo}))
            .unwrap();
        let manifest: Vec<Value> = files
            .iter()
            .map(|(path, text)| json!({"path":path,"sha256":graphicle_memory::text::sha256(text.as_bytes()),"bytes":text.len()}))
            .collect();
        let begin = self
            .store
            .sync_prepare(
                ws,
                key,
                &json!({"repository_id":repo,"expected_snapshot":state["repository"]["snapshot"],"manifest":manifest}),
            )
            .unwrap();
        for part in files.chunks(200) {
            let upload: Vec<Value> = part
                .iter()
                .map(|(path, text)| json!({"path":path,"content":text}))
                .collect();
            self.store
                .sync_upload(
                    ws,
                    key,
                    &json!({"repository_id":repo,"sync_id":begin["sync_id"],"files":upload}),
                )
                .unwrap();
        }
        self.store
            .sync_commit(
                ws,
                key,
                &json!({"repository_id":repo,"sync_id":begin["sync_id"]}),
            )
            .unwrap();
    }
    fn rows(&self, sql: &str) -> Vec<Value> {
        self.store.read(|db| store::rows(db, sql, [])).unwrap()
    }
    fn write(&self, sql: &str) {
        self.store
            .transaction(|db| Ok(db.execute_batch(sql)?))
            .unwrap();
    }
    fn remove(&self, repo: &str) -> Value {
        self.store
            .maintain(
                &self.workspace,
                &self.key,
                "project.delete",
                &json!({"repository_id":repo,"expected_snapshot":""}),
            )
            .unwrap()
    }
}

/// Foreign keys left without an index of their own, and why that is enough.
const UNINDEXED: &[(&str, &str, &str)] = &[
    // Nothing removes a workspace or a row of `sources`.
    ("*", "*", "workspaces"),
    ("source_heads", "source_id", "sources"),
    // One row per sign-in being completed or connected account.
    ("am_oauth_pending", "verifier_secret", "am_secrets"),
    ("am_oauth_accounts", "token_secret", "am_secrets"),
    ("am_oauth_accounts", "refresh_secret", "am_secrets"),
    // One row per project `graphicle pr` made a scratch copy of.
    ("repo_pr_scratch", "project_id", "repo_projects"),
    // Tables of earlier releases that nothing writes any more.
    ("gf_served", "repository_id", "repo_projects"),
    ("gf_outcomes", "repository_id", "repo_projects"),
    ("gf_heldout", "repository_id", "repo_projects"),
    ("am_alias_proposals", "repository_id", "repo_projects"),
    ("am_alias_proposals", "source_id", "am_entities"),
    ("am_alias_proposals", "target_id", "am_entities"),
    ("am_communities", "repository_id", "repo_projects"),
    ("am_reports", "repository_id", "repo_projects"),
    ("am_reports", "community_id", "am_communities"),
];

/// `(child table, its columns in name order, parent table)` of every foreign
/// key that no index of all the child's rows starts with.
fn unindexed(db: &Connection) -> Vec<(String, String, String)> {
    let sql = if db.engine() == Engine::Sqlite {
        "WITH keys AS (SELECT m.name AS child, f.id, f.\"table\" AS parent, count(*) AS n
             FROM sqlite_master m, pragma_foreign_key_list(m.name) f WHERE m.type='table' GROUP BY m.name,f.id,f.\"table\"),
         columns AS (SELECT m.name AS child, f.id, f.\"from\" AS name
             FROM sqlite_master m, pragma_foreign_key_list(m.name) f WHERE m.type='table')
         SELECT k.child, k.parent,
             (SELECT group_concat(name,',') FROM (SELECT name FROM columns c WHERE c.child=k.child AND c.id=k.id ORDER BY name)) AS names
           FROM keys k WHERE NOT EXISTS (
             SELECT 1 FROM pragma_index_list(k.child) i
              WHERE i.partial=0
                AND (SELECT count(*) FROM pragma_index_info(i.name) p WHERE p.seqno<k.n
                      AND p.name IN (SELECT name FROM columns c WHERE c.child=k.child AND c.id=k.id))=k.n)"
    } else {
        "SELECT child.relname::text AS child, parent.relname::text AS parent,
             (SELECT string_agg(a.attname::text, ',' ORDER BY a.attname::text) FROM pg_attribute a
               WHERE a.attrelid=c.conrelid AND a.attnum=ANY(c.conkey)) AS names
           FROM pg_constraint c JOIN pg_class child ON child.oid=c.conrelid JOIN pg_class parent ON parent.oid=c.confrelid
          WHERE c.contype='f' AND child.relnamespace=current_schema()::regnamespace AND NOT EXISTS (
             SELECT 1 FROM pg_index i WHERE i.indrelid=c.conrelid
                AND i.indpred IS NULL
                AND (SELECT count(*) FROM generate_series(0,array_length(c.conkey,1)-1) at
                      WHERE i.indkey[at]=ANY(c.conkey))=array_length(c.conkey,1))"
    };
    let mut found: Vec<_> = store::rows(db, sql, [])
        .unwrap()
        .iter()
        .map(|row| {
            (
                s(row, "child").to_string(),
                s(row, "names").to_string(),
                s(row, "parent").to_string(),
            )
        })
        .collect();
    found.sort();
    found
}

/// Every foreign key of the store has an index that starts with it, so that
/// removing a row never reads the whole of a table that refers to it.
#[test]
fn a_removed_row_finds_the_rows_that_refer_to_it_by_an_index() {
    let f = Fixture::new();
    let missing: Vec<_> = f
        .store
        .read(|db| Ok(unindexed(db)))
        .unwrap()
        .into_iter()
        .filter(|(child, names, parent)| {
            !UNINDEXED.iter().any(|(c, n, p)| {
                p == parent && (*c == "*" || c == child) && (*n == "*" || n == names)
            })
        })
        .collect();
    assert_eq!(missing, []);
}

/// A store of an earlier release gets the indexes when it is opened, and
/// loses the two they replace.
#[test]
fn an_upgraded_store_gets_the_indexes() {
    let f = Fixture::new();
    let mut created: Vec<(String, String)> = Vec::new();
    let sqlite = f.store.engine() == Engine::Sqlite;
    for (name, table, columns, ..) in INDEXES {
        if sqlite && POSTGRES_ONLY.contains(name) {
            continue;
        }
        created.push((name.to_string(), format!("{table}({columns})")));
    }
    let drop: String = created
        .iter()
        .map(|(name, _)| format!("DROP INDEX IF EXISTS {name};"))
        .collect();
    f.write(&format!("{drop}{EARLIER}"));
    if f.store.engine() == Engine::Postgres {
        // What an opener of another version sees.
        f.write("UPDATE store_schema SET digest='earlier'");
    }
    let reopened = Store::open(f.dir.path()).unwrap();
    let sql = if reopened.engine() == Engine::Sqlite {
        "SELECT name FROM sqlite_master WHERE type='index'"
    } else {
        "SELECT indexname AS name FROM pg_indexes WHERE schemaname=current_schema()"
    };
    let names: Vec<String> = reopened
        .read(|db| store::rows(db, sql, []))
        .unwrap()
        .iter()
        .map(|row| s(row, "name").to_string())
        .collect();
    for (name, on) in &created {
        assert!(names.contains(name), "{name} on {on}");
    }
    for replaced in ["repo_chunks_lookup", "gf_doc_links_file"] {
        assert!(!names.iter().any(|name| name == replaced), "{replaced}");
    }
}

/// The entries of a removed project and of each of its connectors go, on
/// either side of a dependency, and those of ids that only look alike stay.
#[test]
fn a_removed_project_leaves_the_references_of_others() {
    let f = Fixture::new();
    let (repo, other) = (f.project("a"), f.project("b"));
    let own = [
        format!("{repo}:src/a.py"),
        "connector:one:doc:1".to_string(),
        "connector:two:é".to_string(),
    ];
    let others = [
        format!("{other}:src/a.py"),
        format!("{repo}x:src/a.py"),
        format!("wiki:{repo}:page"),
        repo.clone(),
        "connector:one".to_string(),
        "connector:three:doc".to_string(),
        "connector:onetwo:doc".to_string(),
    ];
    let counts = f
        .store
        .transaction(|db| {
            let mut dependency = db.prepare(
                "INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) VALUES(?,'chunk',?,'file',?,'t')",
            )?;
            let mut marker = db.prepare("INSERT INTO gf_stale(workspace,kind,id,reason,since) VALUES(?,'chunk',?,'r','t')")?;
            for id in own.iter().chain(&others) {
                dependency.execute([&f.workspace, id, "plain"])?;
                dependency.execute([&f.workspace, "plain", id])?;
                marker.execute([&f.workspace, id])?;
            }
            drop((dependency, marker));
            graphicle_runtime::deletion::forget_project_references(
                db,
                &f.workspace,
                &repo,
                &["one".to_string(), "two".to_string()],
            )
        })
        .unwrap();
    assert_eq!(counts["dependency_edges"], 6);
    assert_eq!(counts["stale_markers"], 3);
    let left: Vec<String> = f
        .rows("SELECT id FROM gf_stale")
        .iter()
        .map(|row| s(row, "id").to_string())
        .collect();
    assert_eq!(left.len(), others.len());
    assert!(others.iter().all(|id| left.contains(id)), "{left:?}");
}

/// The indexes of earlier releases that two of [`INDEXES`] replace.
const EARLIER: &str = "CREATE INDEX repo_chunks_lookup ON repo_chunks(repository_id,path,sha256);
    CREATE INDEX gf_doc_links_file ON gf_doc_links(target_repository_id,target_relpath) WHERE state='linked';";

/// Those of [`INDEXES`] that SQLite stores do not have: a table's index for
/// its memory namespaces starts with the same column there.
const POSTGRES_ONLY: &[&str] = &[
    "repo_events_project",
    "am_model_calls_project",
    "am_call_reservations_job",
    "am_claim_events_project",
    "am_entities_project",
];

/// `(index, table, columns, the referring columns, parent, parent columns)`.
const INDEXES: &[(&str, &str, &str, &str, &str, &str)] = &[
    (
        "gf_edge_sources_edge",
        "gf_edge_sources",
        "edge_row_id",
        "edge_row_id",
        "gf_edges",
        "id",
    ),
    (
        "repo_chunks_object",
        "repo_chunks",
        "repository_id,sha256",
        "repository_id,sha256",
        "repo_objects",
        "repository_id,sha256",
    ),
    (
        "repo_parses_object",
        "repo_parses",
        "repository_id,sha256",
        "repository_id,sha256",
        "repo_objects",
        "repository_id,sha256",
    ),
    (
        "repo_heads_object",
        "repo_heads",
        "repository_id,sha256",
        "repository_id,sha256",
        "repo_objects",
        "repository_id,sha256",
    ),
    (
        "repo_syncs_project",
        "repo_syncs",
        "repository_id",
        "repository_id",
        "repo_projects",
        "id",
    ),
    (
        "repo_events_project",
        "repo_events",
        "repository_id",
        "repository_id",
        "repo_projects",
        "id",
    ),
    (
        "gf_timeline_episode",
        "gf_timeline",
        "repository_id,episode",
        "repository_id,episode",
        "gf_episodes",
        "repository_id,episode",
    ),
    (
        "gf_symbol_pins_memory",
        "gf_symbol_pins",
        "memory_id",
        "memory_id",
        "repo_memories",
        "id",
    ),
    (
        "am_model_calls_project",
        "am_model_calls",
        "repository_id",
        "repository_id",
        "repo_projects",
        "id",
    ),
    (
        "am_model_calls_job",
        "am_model_calls",
        "job_id",
        "job_id",
        "am_jobs",
        "id",
    ),
    (
        "am_call_reservations_job",
        "am_call_reservations",
        "job_id",
        "job_id",
        "am_jobs",
        "id",
    ),
    (
        "am_claims_memory",
        "am_claims",
        "memory_id",
        "memory_id",
        "repo_memories",
        "id",
    ),
    (
        "am_claim_events_project",
        "am_claim_events",
        "repository_id",
        "repository_id",
        "repo_projects",
        "id",
    ),
    (
        "am_claim_events_claim",
        "am_claim_events",
        "claim_id",
        "claim_id",
        "am_claims",
        "id",
    ),
    (
        "am_entities_project",
        "am_entities",
        "repository_id",
        "repository_id",
        "repo_projects",
        "id",
    ),
    (
        "am_entity_links_claim",
        "am_entity_links",
        "claim_id",
        "claim_id",
        "am_claims",
        "id",
    ),
    (
        "am_entity_links_subject",
        "am_entity_links",
        "subject_id",
        "subject_id",
        "am_entities",
        "id",
    ),
    (
        "am_entity_links_object",
        "am_entity_links",
        "object_id",
        "object_id",
        "am_entities",
        "id",
    ),
    (
        "am_original_documents_connector",
        "am_original_documents",
        "connector_id",
        "connector_id",
        "am_connectors",
        "id",
    ),
    (
        "am_connectors_project",
        "am_connectors",
        "repository_id",
        "repository_id",
        "repo_projects",
        "id",
    ),
    (
        "gf_doc_links_target",
        "gf_doc_links",
        "target_repository_id,target_relpath",
        "target_repository_id",
        "repo_projects",
        "id",
    ),
];

fn size(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn ms(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1e4).round() / 10.0
}

/// Fill a store of `projects` projects with `edges` edges and rows of the
/// other tables in proportion, by SQL.
fn fill(f: &Fixture, projects: usize, edges: usize) {
    let insert = |table: &str, columns: &str, rows: usize, values: &str| {
        f.write(&format!(
            "INSERT INTO {table}({columns}) WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i+1<{rows}),
             p AS (SELECT id, row_number() OVER (ORDER BY id)-1 AS k FROM repo_projects)
             SELECT {values} FROM n JOIN p ON p.k=n.i%{projects}"
        ));
    };
    // A row belongs to project i % projects: keys that divide by it agree.
    let (small, tenth) = (edges / 20, edges / 10);
    insert(
        "gf_edges",
        "repository_id,source,target,relation,attributes,valid_from_episode,created_at,owner",
        edges,
        "p.id,'src/module_'||(n.i%997)||'.py::function_'||n.i,'src/module_'||(n.i%991)||'.py::other_'||n.i,'calls',\
         '{\"confidence\":\"EXTRACTED\",\"relation\":\"calls\",\"source_file\":\"src/module_'||(n.i%997)||'.py\",\"source_location\":\"L'||(n.i%500)||'\",\"weight\":1.0}','e0','2026-12-23T00:00:00Z','src/module_'||(n.i%997)||'.py'",
    );
    f.write("INSERT INTO gf_edge_sources(repository_id,edge_row_id,relpath,source_location,derivation) SELECT repository_id,id,owner,'L1','resolved' FROM gf_edges");
    insert(
        "repo_objects",
        "repository_id,sha256,content,bytes",
        tenth,
        "p.id,'0123456789abcdef0123456789abcdef0123456789abcdef'||(1000000000000000+n.i),'def function(): return '||n.i,30",
    );
    let object = |rows: &str| {
        format!(
            "(SELECT repository_id,sha256,row_number() OVER (ORDER BY sha256) AS i FROM repo_objects) o{rows}"
        )
    };
    f.write(&format!("INSERT INTO repo_heads(repository_id,path,sha256) SELECT repository_id,'src/module_'||i||'.py',sha256 FROM {}", object("")));
    f.write(&format!("INSERT INTO repo_parses(repository_id,path,sha256,revision,data) SELECT repository_id,'src/module_'||i||'.py',sha256,'r','{{}}' FROM {}", object("")));
    f.write(&format!("INSERT INTO repo_chunks(repository_id,path,sha256,line,end_line,index_text) SELECT repository_id,'src/module_'||i||'.py',sha256,l.line,l.line+39,'def function return '||i FROM {}", object(" CROSS JOIN (SELECT 1 AS line UNION ALL SELECT 41 UNION ALL SELECT 81 UNION ALL SELECT 121) l")));
    let at = "'2026-12-23T00:00:00Z'";
    insert(
        "repo_syncs",
        "id,repository_id,expected_snapshot,snapshot,manifest,metadata,state,created_at",
        small,
        &format!(
            "'sync'||n.i,p.id,'','','{}','{{}}','complete',{at}",
            "x".repeat(4000)
        ),
    );
    insert(
        "repo_events",
        "repository_id,kind,data,created_at",
        tenth,
        &format!("p.id,'synced','{}',{at}", "y".repeat(200)),
    );
    insert(
        "gf_episodes",
        "repository_id,episode,sequence,created_at,node_count,edge_count",
        small,
        &format!("p.id,'e'||n.i,n.i,{at},1,1"),
    );
    f.write("INSERT INTO gf_timeline(repository_id,branch,episode,valid_us,recorded_us,origin) SELECT repository_id,'main',episode,sequence,sequence,'sync' FROM gf_episodes");
    insert(
        "repo_memories",
        "id,repository_id,kind,revision,state,title,body,data,created_at,updated_at",
        small,
        &format!("'memory'||n.i,p.id,'finding',1,'verified','t','b','{{}}',{at},{at}"),
    );
    f.write(&format!("INSERT INTO gf_symbol_pins(repository_id,memory_id,relpath,sha256,byte_start,byte_end,state,created_at) SELECT repository_id,id,'a.py','s',0,1,'pinned',{at} FROM repo_memories"));
    insert(
        "am_jobs",
        "id,repository_id,kind,input_hash,payload,principal_hash,state,not_before,created_at,updated_at",
        small,
        &format!("'job'||n.i,p.id,'extract','h'||n.i,'{{}}','p','complete',{at},{at},{at}"),
    );
    f.write(&format!("INSERT INTO am_model_calls(id,repository_id,job_id,provider,model,request_hash,input_tokens,output_tokens,elapsed_ms,cached,created_at) SELECT id||'-'||l.n,repository_id,id,'p','m','h',1,1,1,0,{at} FROM am_jobs CROSS JOIN (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3) l"));
    f.write(&format!("INSERT INTO am_call_reservations(id,job_id,request_hash,state,input_reserved,output_reserved,created_at) SELECT id||'-r',id,'h','done',1,1,{at} FROM am_jobs"));
    f.write(&format!("INSERT INTO am_claims(id,repository_id,memory_id,state,data,source_state,created_at,updated_at) SELECT 'claim-'||id,repository_id,id,'accepted','{{}}','s',{at},{at} FROM repo_memories"));
    f.write(&format!("INSERT INTO am_claim_events(id,repository_id,claim_id,action,data,created_at) SELECT id||'-'||l.n,repository_id,id,'review','{{}}',{at} FROM am_claims CROSS JOIN (SELECT 1 AS n UNION ALL SELECT 2) l"));
    f.write(&format!("INSERT INTO am_entities(id,repository_id,name,kind,data,created_at) SELECT 'entity-'||l.n||id,repository_id,'n','k','{{}}',{at} FROM am_claims CROSS JOIN (SELECT 1 AS n UNION ALL SELECT 2) l"));
    f.write("INSERT INTO am_entity_links(repository_id,claim_id,subject_id,object_id) SELECT repository_id,id,'entity-1'||id,'entity-2'||id FROM am_claims");
    // Three connectors a project (`GF_SCALE_CONNECTORS`), each with five originals.
    insert(
        "am_connectors",
        "id,repository_id,name,kind,config,state,created_at",
        projects * size("GF_SCALE_CONNECTORS", 3),
        &format!("'connector'||n.i,p.id,'c','files','{{}}','active',{at}"),
    );
    f.write(&format!("INSERT INTO am_original_documents(repository_id,connector_id,source_id,sha256,name,parser,text_sha256,bytes,created_at) SELECT repository_id,id,id||l.n,'s','n','p','t',CAST('{}' AS BLOB),{at} FROM am_connectors CROSS JOIN (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5) l", "z".repeat(2000)).replace("AS BLOB", if f.store.engine() == Engine::Sqlite { "AS BLOB" } else { "AS BYTEA" }));
    insert(
        "gf_doc_links",
        "repository_id,document_id,document_sha256,source_kind,byte_start,byte_end,mention,mark,state,candidates,target_repository_id,target_relpath,rung,producer,created_at",
        edges / 2,
        &format!(
            "p.id,'file:docs/page_'||(n.i%500)||'.md','s','repository_file',n.i,n.i+1,'function_'||n.i,'code',CASE WHEN n.i%2=0 THEN 'linked' ELSE 'unresolved' END,1,CASE WHEN n.i%2=0 THEN p.id END,'src/module_'||(n.i%997)||'.py','mention','core',{at}"
        ),
    );
}

fn plan(db: &Connection, sql: &str) -> String {
    let sqlite = db.engine() == Engine::Sqlite;
    let explain = if sqlite {
        "EXPLAIN QUERY PLAN"
    } else {
        "EXPLAIN"
    };
    store::rows(db, &format!("{explain} {sql}"), [])
        .unwrap()
        .iter()
        .map(|row| {
            s(row, if sqlite { "detail" } else { "QUERY PLAN" })
                .trim()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Bytes in use by the store (`index`: by that index, on PostgreSQL).
fn bytes(db: &Connection, index: &str) -> i64 {
    let sql = if db.engine() == Engine::Sqlite {
        "SELECT (SELECT page_count FROM pragma_page_count())*(SELECT page_size FROM pragma_page_size())\
         -(SELECT freelist_count FROM pragma_freelist_count())*(SELECT page_size FROM pragma_page_size()) AS n"
            .to_string()
    } else {
        format!("SELECT coalesce(pg_relation_size(to_regclass('{index}')),0)::bigint AS n")
    };
    store::rows(db, &sql, []).unwrap()[0]["n"].as_i64().unwrap()
}

/// For each index: the plan and time of the lookup a removed parent makes,
/// without it and with it; its build time and size; and the time to write
/// the table again without it and with it. Then the removal of a whole
/// project with the earlier release's indexes and with these.
#[test]
#[ignore = "prints measurements"]
fn measure_removal() {
    let (projects, edges) = (
        size("GF_SCALE_PROJECTS", 45),
        size("GF_SCALE_EDGES", 100_000),
    );
    let only = std::env::var("GF_SCALE_ONLY").unwrap_or_default();
    let f = Fixture::new();
    let repos: Vec<String> = (0..projects).map(|i| f.project(&format!("p{i}"))).collect();
    let started = Instant::now();
    fill(&f, projects, edges);
    let engine = format!("{:?}", f.store.engine());
    println!(
        "{}",
        json!({"what":"filled","engine":engine,"projects":projects,"edges":edges,"ms":ms(started)})
    );
    let db = f.store.connect().unwrap();
    if f.store.engine() == Engine::Postgres {
        db.execute_batch("ANALYZE").unwrap();
    }
    for &(name, table, columns, from, parent, to) in INDEXES {
        if !only.is_empty() && only != "removal" && !only.split(',').any(|o| o == name) {
            continue;
        }
        if only == "removal" {
            break;
        }
        if f.store.engine() == Engine::Sqlite && POSTGRES_ONLY.contains(&name) {
            continue;
        }
        let keys = store::rows(
            &db,
            &format!("SELECT {to} FROM {parent} ORDER BY {to} LIMIT 40"),
            [],
        )
        .unwrap();
        let lookup = |key: &Value| {
            let filter: Vec<String> = from
                .split(',')
                .zip(to.split(','))
                .map(|(from, to)| match &key[to] {
                    Value::String(text) => format!("{from}='{text}'"),
                    other => format!("{from}={other}"),
                })
                .collect();
            filter.join(" AND ")
        };
        let time = || {
            let started = Instant::now();
            let mut n = 0;
            for key in &keys {
                n += store::rows(
                    &db,
                    &format!("SELECT rowid FROM {table} WHERE {}", lookup(key)),
                    [],
                )
                .unwrap()
                .len();
            }
            (started.elapsed().as_secs_f64() * 1e6 / keys.len() as f64, n)
        };
        let sql = format!("DELETE FROM {table} WHERE {}", lookup(&keys[0]));
        db.execute_batch(&format!("DROP INDEX {name}")).unwrap();
        let before = (plan(&db, &sql), time(), bytes(&db, name));
        let started = Instant::now();
        db.execute_batch(&format!("CREATE INDEX {name} ON {table}({columns})"))
            .unwrap();
        let build = ms(started);
        let after = (plan(&db, &sql), time(), bytes(&db, name));
        assert_eq!(before.1.1, after.1.1);
        // Writing the table again, for tables nothing refers to.
        let mut writes = Vec::new();
        let rows = store::rows(&db, &format!("SELECT count(*) AS n FROM {table}"), []).unwrap()[0]
            ["n"]
            .as_i64()
            .unwrap();
        if !["am_claims", "am_entities", "am_connectors"].contains(&table) {
            db.execute_batch(&format!(
                "CREATE TABLE copied AS SELECT * FROM {table} ORDER BY rowid"
            ))
            .unwrap();
            // Alternating, twice, so that neither has the warmer cache.
            for with in [false, true, false, true] {
                db.execute_batch("BEGIN").unwrap();
                if !with {
                    db.execute_batch(&format!("DROP INDEX {name}")).unwrap();
                }
                db.execute_batch(&format!("DELETE FROM {table}")).unwrap();
                let started = Instant::now();
                db.execute_batch(&format!("INSERT INTO {table} SELECT * FROM copied"))
                    .unwrap();
                writes.push(json!({"with":with,"us_per_row":(started.elapsed().as_secs_f64()*1e7/rows as f64).round()/10.0}));
                db.execute_batch("ROLLBACK").unwrap();
            }
            db.execute_batch("DROP TABLE copied").unwrap();
        }
        println!(
            "{}",
            json!({"what":"index","engine":engine,"index":name,"rows":rows,
            "lookup_us":[before.1.0.round(),after.1.0.round()],"build_ms":build,"bytes":after.2-before.2,
            "write":writes,"plan_before":before.0,"plan_after":after.0})
        );
    }
    // The entries keyed by workspace, which no foreign key reaches.
    f.write("INSERT INTO gf_dependencies(workspace,dependent_kind,dependent_id,source_kind,source_id,recorded_at) SELECT r.workspace_id,'chunk',e.repository_id||':'||e.source||':'||e.id,'file',e.repository_id||':'||e.owner,'2026-12-23T00:00:00Z' FROM gf_edges e JOIN repo_projects r ON r.id=e.repository_id");
    for connectors in [0, 10, 100] {
        let ids: Vec<String> = (0..connectors).map(|c| format!("absent{c}")).collect();
        let started = Instant::now();
        f.store
            .transaction(|db| {
                graphicle_runtime::deletion::forget_project_references(
                    db,
                    &f.workspace,
                    &repos[2],
                    &ids,
                )
            })
            .unwrap();
        println!(
            "{}",
            json!({"what":"references","engine":engine,"connectors":connectors,"rows":edges,"ms":ms(started)})
        );
    }
    // A project with the earlier indexes, then one with these.
    let names: Vec<&str> = INDEXES.iter().map(|i| i.0).collect();
    // 1: remove a project with the earlier indexes; 2: only upgrade from them.
    let before = size("GF_SCALE_BEFORE", 1);
    if before > 0 {
        db.execute_batch(
            &names
                .iter()
                .map(|n| format!("DROP INDEX IF EXISTS {n};"))
                .collect::<String>(),
        )
        .unwrap();
        db.execute_batch(EARLIER).unwrap();
        if before == 1 {
            let started = Instant::now();
            let removed = f.remove(&repos[0]);
            println!(
                "{}",
                json!({"what":"remove","engine":engine,"indexes":"earlier","ms":ms(started),"verified":removed["receipt"]["verified_local"]})
            );
        }
        if f.store.engine() == Engine::Postgres {
            f.write("UPDATE store_schema SET digest='earlier'");
        }
        let started = Instant::now();
        Store::open(f.dir.path()).unwrap();
        println!(
            "{}",
            json!({"what":"upgrade","engine":engine,"ms":ms(started)})
        );
    }
    let started = Instant::now();
    let removed = f.remove(&repos[1]);
    println!(
        "{}",
        json!({"what":"remove","engine":engine,"indexes":"now","ms":ms(started),"verified":removed["receipt"]["verified_local"]})
    );
}

/// This process's resident memory now and at its highest since the last
/// reset, in MB (Linux; 0 elsewhere).
fn memory(reset: bool) -> (u64, u64) {
    if reset {
        let _ = std::fs::write("/proc/self/clear_refs", "5");
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
            / 1024
    };
    (field("VmRSS:"), field("VmHWM:"))
}

/// Project `p`'s code: every project defines `shared_*`, one in seven
/// defines `some_*`, and `only_p_*` is its own.
fn code(p: usize, files: usize, definitions: usize) -> Vec<(String, String)> {
    (0..files)
        .map(|file| {
            let mut text = format!(
                "class Holder{file}:\n    def method_{p}_{file}(self):\n        return {p}\n\n\n"
            );
            for d in 0..definitions {
                let name = match d {
                    0 => format!("shared_{file}"),
                    1 if p.is_multiple_of(7) => format!("some_{file}"),
                    _ => format!("only_{p}_{file}_{d}"),
                };
                text.push_str(&format!("def {name}(value):\n    return value + {d}\n\n\n"));
            }
            (format!("src/module_{file}.py"), text)
        })
        .collect()
}

/// A page of project `own` that names its own code, other projects' unique
/// and shared definitions, qualified and cited ones, and names nobody has.
fn page(own: usize, number: usize, projects: usize, files: usize, mentions: usize) -> String {
    let mut text = format!("# Page {number}\n\n");
    for m in 0..mentions {
        let (at, file) = (
            (own + number * 31 + m * 17) % projects,
            (number + m) % files,
        );
        let name = match m % 8 {
            0 => format!("only_{own}_{file}_2"),
            1 | 2 => format!("only_{at}_{file}_3"),
            3 => format!("some_{file}"),
            4 => format!("Holder{file}.method_{at}_{file}"),
            5 => format!("src/module_{file}.py::only_{at}_{file}_4"),
            6 => format!("missing_{number}_{m}"),
            _ => format!("shared_{file}x"),
        };
        text.push_str(&format!("Uses `{name}` here.\n\n"));
    }
    text
}

/// Every link row and dependency of the store, projects by their keys.
fn links(f: &Fixture) -> Vec<String> {
    let mut found: Vec<String> = f
        .rows(
            "SELECT r.project_key AS project,l.document_id,l.document_sha256,l.byte_start,l.byte_end,l.mention,l.mark,l.state,l.scope,\
             l.candidates,t.project_key AS target_project,l.target_relpath,l.target_sha256,l.target_start,l.target_end,l.target,l.stale \
             FROM gf_doc_links l JOIN repo_projects r ON r.id=l.repository_id LEFT JOIN repo_projects t ON t.id=l.target_repository_id",
        )
        .iter()
        .chain(&f.rows(
            "SELECT r.project_key AS project,s.document_id,s.input,s.counts,\
             json_extract(s.dependencies,'$.names') AS names,json_extract(s.dependencies,'$.elsewhere') AS elsewhere \
             FROM gf_doc_link_sources s JOIN repo_projects r ON r.id=s.repository_id",
        ))
        .map(Value::to_string)
        .collect();
    found.sort();
    found
}

/// The time and highest memory of the syncs that link pages in a workspace
/// of many projects, and a digest of the links they leave.
#[test]
#[ignore = "prints measurements"]
fn measure_links() {
    let projects = size("GF_SCALE_PROJECTS", 45);
    let (files, definitions) = (size("GF_SCALE_FILES", 40), size("GF_SCALE_DEFINITIONS", 25));
    let (writers, pages, mentions) = (
        size("GF_SCALE_WRITERS", 5).min(projects),
        size("GF_SCALE_PAGES", 8),
        size("GF_SCALE_MENTIONS", 24),
    );
    let f = Fixture::new();
    let started = Instant::now();
    let repos: Vec<String> = (0..projects).map(|p| f.project(&format!("p{p}"))).collect();
    for (p, repo) in repos.iter().enumerate() {
        f.sync(repo, &code(p, files, definitions));
        jobs::drain_projection(&f.store, repo).unwrap();
    }
    let nodes = f.rows("SELECT count(*) AS n FROM gf_nodes")[0]["n"].clone();
    println!(
        "{}",
        json!({"what":"code","projects":projects,"nodes":nodes,"ms":ms(started)})
    );
    let write = |p: usize, edited: bool| {
        let mut all = code(p, files, definitions);
        for number in 0..pages {
            let mut text = page(p, number, projects, files, mentions);
            if edited && number == 0 {
                text.push_str(&format!("And `only_{}_1_5`.\n", (p + 1) % projects));
            }
            all.push((format!("docs/page_{number}.md"), text));
        }
        f.sync(&repos[p], &all);
        let (resident, _) = memory(true);
        let started = Instant::now();
        let ran = jobs::drain_projection(&f.store, &repos[p]).unwrap();
        assert!(ran.iter().all(|job| job["ok"] == true), "{ran:?}");
        (ms(started), resident, memory(false).1)
    };
    let first: Vec<_> = (0..writers).map(|p| write(p, false)).collect();
    println!(
        "{}",
        json!({"what":"first links","pages":writers*pages,"mentions":writers*pages*mentions,"ms_rss_peak":first})
    );
    let edit = write(0, true);
    println!("{}", json!({"what":"one page edited","ms_rss_peak":edit}));
    // Every page again, by the document step alone.
    let owner = s(
        &f.rows("SELECT capability_hash FROM workspaces")[0],
        "capability_hash",
    )
    .to_string();
    for _ in 0..2 {
        f.write("DELETE FROM gf_doc_link_sources");
        let (resident, _) = memory(true);
        let started = Instant::now();
        let summary =
            graphicle_runtime::doc_links::relink(&f.store, &f.workspace, &owner, |_| Ok(()))
                .unwrap();
        println!(
            "{}",
            json!({"what":"document step","relinked":summary["relinked"],"ms_rss_peak":(ms(started), resident, memory(false).1)})
        );
    }
    let kept = f.store.read(|db| {
        store::one(
            db,
            "SELECT sum(length(names)) AS n FROM gf_doc_link_checkpoints",
            [],
        )
    });
    println!(
        "{}",
        json!({"what":"stored names","bytes":kept.ok().flatten().map(|row| row["n"].clone())})
    );
    let found = links(&f);
    let count = |state: &str| {
        found
            .iter()
            .filter(|row| row.contains(&format!("\"state\":\"{state}\"")))
            .count()
    };
    println!(
        "{}",
        json!({"what":"links","rows":found.len(),"linked":count("linked"),"ambiguous":count("ambiguous"),"unresolved":count("unresolved"),
        "digest":graphicle_memory::text::sha256(found.join("\n").as_bytes())})
    );
    if let Ok(path) = std::env::var("GF_SCALE_OUT") {
        std::fs::write(path, found.join("\n")).unwrap();
    }
}

/// In a workspace of more projects than any job once kept the names of, a
/// page links the definition only one project has, records a name several
/// have as ambiguous with their number, and follows a project that moves.
#[test]
fn a_page_links_across_forty_projects_and_follows_one_that_moves() {
    let f = Fixture::new();
    let repos: Vec<String> = (0..40).map(|p| f.project(&format!("p{p}"))).collect();
    for (p, repo) in repos.iter().enumerate() {
        f.sync(repo, &code(p, 1, 3));
        jobs::drain_projection(&f.store, repo).unwrap();
    }
    let text = "# Page\n\n`only_37_0_2`, `some_0`, `Holder0.method_12_0`, `src/module_0.py::only_9_0_2`, `src/other.py::only_9_0_2` and `added_later`.\n";
    let mut all = code(1, 1, 3);
    all.push(("docs/page.md".to_string(), text.to_string()));
    f.sync(&repos[1], &all);
    jobs::drain_projection(&f.store, &repos[1]).unwrap();
    let states = || -> Vec<(String, String, i64, String)> {
        f.rows(
            "SELECT l.mention,l.state,l.candidates,coalesce(t.project_key,'') AS target FROM gf_doc_links l \
             LEFT JOIN repo_projects t ON t.id=l.target_repository_id ORDER BY l.byte_start",
        )
        .iter()
        .map(|row| (s(row, "mention").into(), s(row, "state").into(), row["candidates"].as_i64().unwrap(), s(row, "target").into()))
        .collect()
    };
    let row = |mention: &str, state: &str, n: i64, target: &str| {
        (
            mention.to_string(),
            state.to_string(),
            n,
            target.to_string(),
        )
    };
    let mut expected = vec![
        row("only_37_0_2", "linked", 1, "p37"),
        row("some_0", "ambiguous", 6, ""),
        row("Holder0.method_12_0", "linked", 1, "p12"),
        row("src/module_0.py::only_9_0_2", "linked", 1, "p9"),
        row("src/other.py::only_9_0_2", "unresolved", 0, ""),
        row("added_later", "unresolved", 0, ""),
    ];
    assert_eq!(states(), expected);
    // Project 30 gains the missing name; project 37 loses the one it had.
    let mut moved = code(30, 1, 3);
    moved[0].1.push_str("def added_later():\n    return 0\n");
    f.sync(&repos[30], &moved);
    jobs::drain_projection(&f.store, &repos[30]).unwrap();
    expected[5] = row("added_later", "linked", 1, "p30");
    assert_eq!(states(), expected);
    f.sync(&repos[37], &code(38, 1, 3));
    jobs::drain_projection(&f.store, &repos[37]).unwrap();
    expected[0] = row("only_37_0_2", "unresolved", 0, "");
    assert_eq!(states(), expected);
}
