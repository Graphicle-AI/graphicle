//! What a deletion removes from the shared embedding cache
//! ([`crate::embedding_cache`]). The cache names an entry by its model and
//! the SHA-256 of the embedded text, not by the source it came from, so the
//! texts are laid out again from what is stored, before it is deleted: the
//! passages of every stored version of a document, the observer notes about
//! it and the memories deleted with it.
//!
//! An entry is a vector another store may use too. Removing it costs that
//! store one embedding call; leaving it would keep a trace of forgotten text.
use crate::db::Connection;
use crate::deletion::Scope;
use crate::embedding_cache;
use crate::outgoing::{self, Secrets};
use crate::passage_index::{CHARACTERS, TOKENS};
use crate::store::{rows, s};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The texts to remove, by hash.
#[derive(Default)]
pub(crate) struct Texts(BTreeSet<String>);

impl Texts {
    /// Nothing collected yet, or `None` when this process was given no
    /// cache.
    pub(crate) fn when_cached() -> Option<Self> {
        embedding_cache::configured().then(Self::default)
    }

    /// One embedded text: a passage's title, a line break and its words, as
    /// a model is sent them, and as earlier releases sent them.
    fn passage(&mut self, title: &str, text: &str, secrets: &Secrets) {
        let whole = format!("{title}\n{text}");
        self.0.insert(embedding_cache::text_key(&whole));
        self.0.insert(embedding_cache::text_key(&outgoing::text(
            &secrets.mask(&whole),
        )));
    }

    /// The passages of one document version: as this program lays them out,
    /// and as `starts` (the byte offsets of its stored vectors, from an
    /// earlier program's layout perhaps) says they were.
    fn document(
        &mut self,
        title: &str,
        content: &str,
        starts: Option<&BTreeSet<usize>>,
    ) -> Result<()> {
        let mut secrets = Secrets::default();
        secrets.read(content);
        for span in
            graphicle_memory::ingest::spans_of(content, CHARACTERS, TOKENS).map_err(Error::bad)?
        {
            self.passage(title, &content[span.start..span.end], &secrets);
        }
        let mut ends = starts.into_iter().flatten().copied().skip(1);
        for &start in starts.into_iter().flatten() {
            let end = ends.next().unwrap_or(content.len());
            if let Some(text) = content.get(start..end) {
                self.passage(title, text, &secrets);
            }
        }
        Ok(())
    }

    /// The passages of one stored version whose text is about to change.
    pub(crate) fn version(&mut self, content: &str, metadata: &str) -> Result<()> {
        let metadata: Value = serde_json::from_str(metadata).unwrap_or(Value::Null);
        self.document(s(&metadata, "title"), content, None)
    }

    /// Everything embedded of the documents in `scope`.
    pub(crate) fn sources(
        &mut self,
        db: &Connection,
        repository: &str,
        scope: &Scope,
    ) -> Result<()> {
        let mut starts: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for row in rows(
            db,
            "SELECT identity FROM am_vectors WHERE repository_id=? AND identity NOT LIKE 'memory:%'",
            [repository],
        )? {
            let identity = s(&row, "identity");
            if scope.passage(identity)
                && let Some((source, start)) = identity.rsplit_once(':')
                && let Ok(start) = start.parse()
            {
                starts.entry(source.to_string()).or_default().insert(start);
            }
        }
        for table in [
            "am_connector_docs",
            "am_connector_versions",
            "am_connector_stage",
        ] {
            for row in rows(
                db,
                &format!("SELECT id,content,metadata FROM {table} WHERE connector_id=?"),
                [scope.connector_id()],
            )? {
                let id = s(&row, "id");
                if !scope.document(id) {
                    continue;
                }
                let metadata: Value =
                    serde_json::from_str(s(&row, "metadata")).unwrap_or(Value::Null);
                let source = crate::invalidation::connector_document_id(scope.connector_id(), id);
                self.document(
                    s(&metadata, "title"),
                    s(&row, "content"),
                    starts.get(&source),
                )?;
            }
        }
        for row in rows(
            db,
            "SELECT source_id,notes FROM am_observer_notes WHERE repository_id=?",
            [repository],
        )? {
            if !scope.source(s(&row, "source_id")) {
                continue;
            }
            let notes: Vec<Value> = serde_json::from_str(s(&row, "notes")).unwrap_or_default();
            for note in &notes {
                let text = crate::observer::keyed_text(note);
                self.0.insert(embedding_cache::text_key(&text));
                self.0
                    .insert(embedding_cache::text_key(&outgoing::text(&text)));
            }
        }
        Ok(())
    }

    /// Everything embedded of a project: its connectors' documents, its
    /// files as they are now, and its memories.
    pub(crate) fn project(
        &mut self,
        db: &Connection,
        repository: &Value,
        connectors: &[String],
    ) -> Result<()> {
        let identifier = s(repository, "id");
        for connector in connectors {
            self.sources(db, identifier, &Scope::connector(connector))?;
        }
        for file in crate::memory::repository_documents(db, repository, true)? {
            self.document(s(&file, "title"), s(&file, "content"), None)?;
        }
        for row in rows(
            db,
            "SELECT id FROM repo_memories WHERE repository_id=?",
            [identifier],
        )? {
            self.memory(db, s(&row, "id"))?;
        }
        Ok(())
    }

    /// Every revision of one memory.
    pub(crate) fn memory(&mut self, db: &Connection, memory: &str) -> Result<()> {
        for row in rows(
            db,
            "SELECT data FROM repo_memory_revisions WHERE memory_id=?",
            [memory],
        )? {
            let revision: Value = serde_json::from_str(s(&row, "data")).unwrap_or(Value::Null);
            self.passage(
                s(&revision, "title"),
                s(&revision, "body"),
                &Secrets::default(),
            );
        }
        Ok(())
    }

    /// Remove the texts from the cache this process names. The cache is its
    /// own file, outside the store's transaction: it is cleaned before the
    /// store commits, so a cache that cannot be cleaned stops the deletion
    /// instead of leaving a receipt that is not true.
    ///
    /// The receipt gives the number of texts, which are the caller's, not of
    /// the entries that went: other workspaces share the file, and the number
    /// would tell whether one of them had embedded the same text.
    pub(crate) fn remove(&self) -> Result<Value> {
        embedding_cache::forget_texts(&self.0)?;
        Ok(json!({"texts":self.0.len(),"cleaned":true}))
    }
}

/// What a receipt says of the cache: that it was cleaned of the texts, or
/// that this process was given none.
pub(crate) fn report(texts: Option<&Texts>) -> Result<Value> {
    texts.map_or_else(|| Ok(json!("not_configured")), Texts::remove)
}
