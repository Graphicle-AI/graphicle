//! `session.forget`: forget a captured agent session, in its own turns and
//! in every session forked from it.
//!
//! A client that forks a session writes a new transcript that begins with a
//! copy of the parent's turns, so the parent's text can be stored under the
//! fork's id too. Which turns are copies is known in two ways:
//! * recorded at capture: `inherited_from` names the parent, and the last part
//!   of the document id (`r…`) is the same in a session and all its forks;
//! * found by comparison, for turns earlier releases stored: they carry only
//!   the fork's session id, but a copy keeps the prompt and, with Claude Code,
//!   its time.
//!
//! Forgetting reaches the forks of a session, never the session it was itself
//! forked from. Two sessions that share turns do not show by their text which
//! was first, so for earlier releases' turns the order is proved from the
//! times ([`wrote_first`]). When it cannot be, the other session's turns are
//! left as they are and named in the reply (`same_turns_kept`), and
//! `include_unproven: true` forgets them as well.
//!
//! What was forgotten stays out: one-way blocks name the session and each of
//! its own turns, so a fork captured later is stored without them
//! ([`blocked`]).
use crate::capture::{Client, find_connector, session_marker, valid_session_id};
use crate::db::{Connection, params};
use crate::deletion::{self, Scope};
use crate::store::{Principal, Store, repo, rows, s};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Texts from this length on are taken for the same turn when they are
/// equal, whatever their times say (a Codex fork stamps its copies with its
/// own time). A shorter one (`ok`, `continue`) may be written twice: it
/// counts only in a session known to be a fork, at the same number, which a
/// copy of a history keeps.
const DISTINCT_TEXT_BYTES: i64 = 200;
/// A fork writes its copies at once; a person takes longer between prompts.
const COPIED_WITHIN_SECONDS: i64 = 2;

type Time = chrono::DateTime<chrono::Utc>;

fn time(text: &str) -> Option<Time> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.to_utc())
}

/// One stored turn of a session.
struct Turn {
    id: String,
    session: String,
    sha: String,
    bytes: i64,
    /// The first line: the prompt's first line after `user: `.
    opening: String,
    /// The client's time of the prompt, as stored.
    stamp: Option<String>,
    /// When its first version was stored.
    stored: Option<Time>,
    inherited_from: Option<String>,
}

/// The part of a turn's id that a session and its forks share, if it has
/// one: `r` and 20 hex digits. Earlier releases numbered turns instead.
fn tail(document: &str) -> Option<&str> {
    let (_, last) = document.rsplit_once(':')?;
    let digits = last.strip_prefix('r')?;
    (digits.len() == 20 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then_some(last)
}

/// The names a turn's block may have, beside its document id and its
/// session: by the shared part of its id; else by its time, and by its text
/// when that is long enough to be its own. Kept only as one-way hashes.
fn turn_names(
    client: &str,
    document: &str,
    stamp: Option<&str>,
    sha: &str,
    bytes: i64,
) -> Vec<String> {
    if let Some(tail) = tail(document) {
        return vec![format!("{client}:*:{tail}")];
    }
    let mut names = Vec::new();
    if let Some(stamp) = stamp {
        names.push(format!("{client}:*:at:{stamp}"));
    }
    if bytes >= DISTINCT_TEXT_BYTES {
        names.push(format!("{client}:*:text:{sha}"));
    }
    names
}

/// Whether an incoming document is a captured turn that a forgotten session
/// wrote, whichever session's transcript brings it now.
pub(crate) fn blocked(db: &Connection, connector: &str, document: &Value) -> Result<bool> {
    let id = s(document, "id");
    let client = id.split(':').next().unwrap_or("");
    if !Client::parse(client).is_ok_and(|known| known.as_str() == client) {
        return Ok(false);
    }
    let content = s(document, "content");
    let sha = graphicle_memory::text::sha256(content.as_bytes());
    let mut names = turn_names(
        client,
        id,
        document["source_timestamp"].as_str(),
        &sha,
        content.len() as i64,
    );
    // A turn stored before under a numbered id was blocked by time and text.
    if tail(id).is_some() {
        names.extend(turn_names(
            client,
            "",
            document["source_timestamp"].as_str(),
            &sha,
            content.len() as i64,
        ));
    }
    for name in names {
        if deletion::forgotten(db, connector, &name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The stored turns of one client, by session.
fn turns(db: &Connection, connector: &str, client: Client) -> Result<BTreeMap<String, Vec<Turn>>> {
    let prefix = format!("{}:", client.as_str());
    let mut stored: HashMap<String, Time> = HashMap::new();
    for row in rows(
        db,
        "SELECT id,min(created_at) AS first FROM am_connector_versions WHERE connector_id=? GROUP BY id",
        [connector],
    )? {
        if let Some(first) = time(s(&row, "first")) {
            stored.insert(s(&row, "id").to_string(), first);
        }
    }
    let mut out: BTreeMap<String, Vec<Turn>> = BTreeMap::new();
    for row in rows(
        db,
        "SELECT id,sha256,octet_length(content) AS bytes,substr(content,1,400) AS head,metadata FROM am_connector_docs WHERE connector_id=?1 AND substr(id,1,length(?2))=?2 ORDER BY id",
        params![connector, prefix],
    )? {
        let id = s(&row, "id").to_string();
        let Some((session, _)) = id[prefix.len()..].rsplit_once(':') else {
            continue;
        };
        let metadata: Value = serde_json::from_str(s(&row, "metadata")).unwrap_or(Value::Null);
        out.entry(session.to_string()).or_default().push(Turn {
            session: session.to_string(),
            sha: s(&row, "sha256").to_string(),
            bytes: row["bytes"].as_i64().unwrap_or(0),
            opening: s(&row, "head").lines().next().unwrap_or("").to_string(),
            stamp: metadata["source_timestamp"].as_str().map(str::to_string),
            stored: stored.get(&id).copied(),
            inherited_from: metadata["provider_metadata"]["inherited_from"]
                .as_str()
                .map(str::to_string),
            id,
        });
    }
    Ok(out)
}

/// The turns whose text is being forgotten, looked up as copies are found.
#[derive(Default)]
struct Forgotten<'a> {
    tails: HashMap<&'a str, &'a Turn>,
    times: HashMap<(&'a str, &'a str), &'a Turn>,
    texts: HashMap<&'a str, Vec<&'a Turn>>,
}

impl<'a> Forgotten<'a> {
    fn add(&mut self, turn: &'a Turn) {
        if let Some(tail) = tail(&turn.id) {
            self.tails.entry(tail).or_insert(turn);
        }
        if let Some(stamp) = turn.stamp.as_deref() {
            self.times
                .entry((stamp, turn.opening.as_str()))
                .or_insert(turn);
        }
        self.texts.entry(turn.sha.as_str()).or_default().push(turn);
    }

    /// The forgotten turn `turn` holds a copy of, if any. `fork`: its session
    /// is known to be a fork.
    fn copied(&self, turn: &Turn, fork: bool) -> Option<&'a Turn> {
        let shared = tail(&turn.id);
        if let Some(found) = shared.and_then(|tail| self.tails.get(tail)) {
            return Some(*found);
        }
        // Two turns that both have a shared part and differ in it are two
        // messages, whatever they say.
        let comparable = |found: &Turn| shared.is_none() || tail(&found.id).is_none();
        if let Some(stamp) = turn.stamp.as_deref()
            && let Some(found) = self.times.get(&(stamp, turn.opening.as_str()))
            && comparable(found)
        {
            return Some(*found);
        }
        self.texts
            .get(turn.sha.as_str())?
            .iter()
            .copied()
            .find(|found| {
                comparable(found)
                    && (turn.bytes >= DISTINCT_TEXT_BYTES
                        || (fork && number(&found.id) == number(&turn.id)))
            })
    }
}

/// The last part of a document id: a turn's number, or what it shares with
/// its copies.
fn number(document: &str) -> &str {
    document.rsplit(':').next().unwrap_or("")
}

/// Whether `first`'s session wrote the turns both sessions hold, and
/// `second`'s copied them. `pairs` are those turns, one of each session.
/// Any of these proves it:
/// * the ids say they are one turn, and only `second`'s is recorded as
///   inherited;
/// * a turn of `first` was stored before a later one was written, both with
///   the same times in `second`. Copies do not exist before the last of them
///   was written, so `first` was being captured while the conversation went
///   on;
/// * `second`'s times are all of one moment and `first`'s are not: the copies
///   were stamped when the fork was made.
fn wrote_first(pairs: &[(&Turn, &Turn)]) -> bool {
    if pairs.iter().any(|(a, b)| {
        tail(&a.id).is_some() && a.inherited_from.is_none() && b.inherited_from.is_some()
    }) {
        return true;
    }
    let written = |turn: &Turn| turn.stamp.as_deref().and_then(time);
    // The same text at another time may have been written twice: it proves
    // nothing about when a copy was made.
    let live: Vec<(Option<Time>, Time)> = pairs
        .iter()
        .filter(|(a, b)| a.stamp == b.stamp)
        .filter_map(|(a, _)| Some((a.stored, written(a)?)))
        .collect();
    if let Some(last) = live.iter().map(|(_, at)| *at).max()
        && live
            .iter()
            .any(|(stored, at)| *at < last && stored.is_some_and(|stored| stored < last))
    {
        return true;
    }
    let spread = |times: Vec<Time>| {
        let (low, high) = (times.iter().min().copied(), times.iter().max().copied());
        low.zip(high).map(|(low, high)| (high - low).num_seconds())
    };
    let own = spread(pairs.iter().filter_map(|(a, _)| written(a)).collect());
    let copies = spread(pairs.iter().filter_map(|(_, b)| written(b)).collect());
    pairs.len() > 1
        && own.is_some_and(|own| own > COPIED_WITHIN_SECONDS)
        && copies.is_some_and(|copies| copies <= COPIED_WITHIN_SECONDS)
}

/// What forgetting one session covers.
#[derive(Default)]
struct Reach<'a> {
    /// The session's own rows, copies of an earlier session's turns included.
    own: Vec<&'a Turn>,
    /// Copies in sessions forked from it.
    copies: Vec<&'a Turn>,
    /// Turns to block wherever they come from.
    blocks: Vec<&'a Turn>,
    /// Sessions that hold the same turns and are left alone: how many turns,
    /// and why.
    kept: BTreeMap<&'a str, (usize, &'static str)>,
}

/// Why another session's equal turns are kept.
const ORIGINAL: &str = "this session was forked from it";
const SHARED: &str = "both sessions took them from an earlier one";
const UNPROVEN: &str = "which session was first is not known";

/// Whether a stored turn says that session `child` was forked, directly or
/// through others, from `ancestor`.
fn recorded_fork(all: &BTreeMap<String, Vec<Turn>>, child: &str, ancestor: &str) -> bool {
    let mut seen = BTreeSet::from([child]);
    let mut queue = vec![child];
    while let Some(session) = queue.pop() {
        for parent in all
            .get(session)
            .into_iter()
            .flatten()
            .filter_map(|turn| turn.inherited_from.as_deref())
        {
            if parent == ancestor {
                return true;
            }
            if seen.insert(parent) {
                queue.push(parent);
            }
        }
    }
    false
}

fn reach<'a>(
    all: &'a BTreeMap<String, Vec<Turn>>,
    session: &str,
    include_unproven: bool,
) -> Reach<'a> {
    let mut out = Reach::default();
    let none: &[Turn] = &[];
    let own: &[Turn] = all.get(session).map_or(none, Vec::as_slice);
    out.own = own.iter().collect();
    let mut every = Forgotten::default();
    for turn in own {
        every.add(turn);
    }
    // First the sessions this one was forked from: what it shares with them is
    // theirs.
    let mut theirs: BTreeSet<&str> = own
        .iter()
        .filter(|turn| turn.inherited_from.is_some())
        .map(|turn| turn.id.as_str())
        .collect();
    let mut unproven: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut forks: BTreeSet<&str> = BTreeSet::new();
    for (other, held) in all.iter().filter(|(other, _)| *other != session) {
        let pairs: Vec<(&Turn, &Turn)> = held
            .iter()
            .filter_map(|turn| Some((every.copied(turn, false)?, turn)))
            .collect();
        if recorded_fork(all, other, session) {
            forks.insert(other);
            continue;
        }
        if pairs.is_empty() {
            continue;
        }
        let reversed: Vec<(&Turn, &Turn)> = pairs.iter().map(|(a, b)| (*b, *a)).collect();
        if recorded_fork(all, session, other) || wrote_first(&reversed) {
            theirs.extend(pairs.iter().map(|(mine, _)| mine.id.as_str()));
            out.kept.insert(other, (pairs.len(), ORIGINAL));
        } else if include_unproven || wrote_first(&pairs) {
            forks.insert(other);
        } else {
            unproven.insert(
                other,
                pairs.iter().map(|(mine, _)| mine.id.as_str()).collect(),
            );
        }
    }
    // A session that shares only what this one took from an earlier session is
    // that session's fork too, not this one's.
    unproven.retain(|other, ids| {
        let shared = ids.len();
        ids.retain(|id| !theirs.contains(id));
        if ids.is_empty() {
            out.kept.insert(other, (shared, SHARED));
        }
        !ids.is_empty()
    });
    let earlier: BTreeSet<&str> = theirs.iter().filter_map(|id| tail(id)).collect();
    // Then the copies of what is left, in its forks and in theirs.
    let mut forgotten = Forgotten::default();
    for turn in own {
        if !theirs.contains(turn.id.as_str()) {
            forgotten.add(turn);
            if !unproven.values().any(|ids| ids.contains(turn.id.as_str())) {
                out.blocks.push(turn);
            }
        }
    }
    let mut taken: BTreeSet<&str> = BTreeSet::new();
    loop {
        let before = taken.len();
        for (other, held) in all.iter().filter(|(other, _)| *other != session) {
            if out.kept.contains_key(other.as_str()) {
                continue;
            }
            if !forks.contains(other.as_str()) {
                // A fork of a fork.
                let recorded = forks.iter().any(|fork| recorded_fork(all, other, fork));
                let proven = forks.iter().any(|fork| {
                    let copies: Vec<(&Turn, &Turn)> = {
                        let mut index = Forgotten::default();
                        for turn in out.copies.iter().filter(|turn| turn.session == *fork) {
                            index.add(turn);
                        }
                        held.iter()
                            .filter_map(|turn| Some((index.copied(turn, false)?, turn)))
                            .collect()
                    };
                    wrote_first(&copies)
                });
                if !recorded && !proven {
                    continue;
                }
                forks.insert(other);
                unproven.remove(other.as_str());
            }
            for turn in held {
                let known = forgotten.copied(turn, true).is_some();
                if (known || turn.inherited_from.as_deref() == Some(session))
                    && taken.insert(&turn.id)
                {
                    // A turn the session itself does not hold: its other
                    // copies are found, and blocked, by this one. Not blocked
                    // when the session had it from an earlier one, whose turn
                    // it stays.
                    if !known && tail(&turn.id).is_none_or(|tail| !earlier.contains(tail)) {
                        out.blocks.push(turn);
                    }
                    forgotten.add(turn);
                    out.copies.push(turn);
                }
            }
        }
        if taken.len() == before {
            break;
        }
    }
    for (other, ids) in unproven {
        out.kept.insert(other, (ids.len(), UNPROVEN));
    }
    out
}

/// See the module documentation. The turns, their copies and the blocks go in
/// one transaction, with one receipt per 1,000 turns: each lists the hashes of
/// the documents it covers, copies included, which `deletion.verify` checks
/// again, and in `policy` how many were copies and how many stay elsewhere.
pub(crate) fn forget(store: &Store, workspace: &str, token: &str, args: &Value) -> Result<Value> {
    let repository = crate::string(args, "repository_id", 100)?;
    let client = Client::parse(crate::string(args, "client", 30)?)?;
    let session = crate::string(args, "session_id", 100)?;
    if !valid_session_id(session) {
        return Err(Error::bad("Invalid session id"));
    }
    let include_unproven = args["include_unproven"] == true;
    // The block needs a connector to hang on, also for a session that was
    // never captured.
    store.agent_connector(workspace, token, repository)?;
    let mut out = store.authorized(workspace, token, "admin", |db, p| {
        let repository = repo(db, p, repository)?;
        let connector = find_connector(db, s(&repository, "id"))?
            .ok_or_else(|| Error::bad("Connector unavailable"))?;
        forget_in(
            db,
            p,
            &repository,
            s(&connector, "id"),
            client,
            session,
            include_unproven,
        )
    })?;
    if !out["receipt"].is_null() {
        out["storage"] = deletion::checkpoint(store)?;
    }
    Ok(out)
}

fn forget_in(
    db: &Connection,
    p: &Principal,
    repository: &Value,
    connector: &str,
    client: Client,
    session: &str,
    include_unproven: bool,
) -> Result<Value> {
    // Imports check the blocks inside their write transaction, so a capture
    // prepared before this one commits stores nothing of it afterwards.
    deletion::block(db, connector, &session_marker(client, session))?;
    let all = turns(db, connector, client)?;
    let reach = reach(&all, session, include_unproven);
    for turn in &reach.blocks {
        for name in turn_names(
            client.as_str(),
            &turn.id,
            turn.stamp.as_deref(),
            &turn.sha,
            turn.bytes,
        ) {
            deletion::block(db, connector, &name)?;
        }
    }
    // Rows without a current document (a staged copy of an import that never
    // finished) belong to the session too.
    let mut ids: BTreeSet<String> = reach
        .own
        .iter()
        .chain(&reach.copies)
        .map(|turn| turn.id.clone())
        .collect();
    let prefix = format!("{}:{session}:", client.as_str());
    for sql in [
        "SELECT DISTINCT id FROM am_connector_versions WHERE connector_id=?1 AND substr(id,1,length(?2))=?2",
        "SELECT DISTINCT id FROM am_connector_stage WHERE connector_id=?1 AND substr(id,1,length(?2))=?2",
    ] {
        for row in rows(db, sql, params![connector, prefix])? {
            ids.insert(s(&row, "id").to_string());
        }
    }
    let forks: BTreeSet<&str> = reach
        .copies
        .iter()
        .map(|turn| turn.session.as_str())
        .collect();
    let policy = json!({
        "rule": "session_and_its_forks",
        "session_turns": reach.own.len(),
        "fork_turns": reach.copies.len(),
        "forks": forks.len(),
        "same_turns_kept": reach.kept.values().map(|(turns, _)| turns).sum::<usize>(),
    });
    let mut receipts = Vec::new();
    let listed: Vec<String> = ids.into_iter().collect();
    for batch in listed.chunks(deletion::MAX_SCOPE_DOCUMENTS) {
        let scope = Scope::document_set(connector, batch.iter().cloned().collect());
        if let Some((_, receipt)) = crate::maintenance::forget_documents(
            db,
            p,
            repository,
            &scope,
            "source.forget",
            Some(&policy),
            crate::maintenance::Covers::Visible,
        )? {
            receipts.push(receipt);
        }
    }
    let kept: Vec<Value> = reach
        .kept
        .iter()
        .map(|(other, (turns, why))| json!({"session_id":other,"turns":turns,"because":why}))
        .collect();
    let mut out = json!({
        "forgotten_turns": reach.own.len(),
        "forgotten_fork_turns": reach.copies.len(),
        "forks": forks.len(),
        "session_id": session,
        "client": client.as_str(),
        "later_turns_blocked": true,
        "receipt": receipts.last().cloned().unwrap_or(Value::Null),
        "receipts": receipts,
    });
    if !kept.is_empty() {
        out["same_turns_kept"] = json!(kept);
    }
    if reach.kept.values().any(|(_, why)| *why == UNPROVEN) {
        out["notice"] = json!(
            "Other sessions hold the same turns and nothing stored shows which session was first, so they were kept; pass include_unproven to session.forget to forget them too"
        );
    }
    Ok(out)
}
