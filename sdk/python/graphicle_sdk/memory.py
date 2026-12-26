"""The Memory facade: a session-memory API on top of Graphicle.

::

    from graphicle_sdk import LocalServer, Memory

    with LocalServer("graphicle", "./graphicle-data", "models.json") as client:
        memory = Memory(client)
        added = memory.add(
            [{"role": "user", "content": "I'm vegetarian and allergic to peanuts."},
             {"role": "assistant", "content": "Noted, no peanuts."}],
            user_id="alice", timestamp="2024-05-01")
        hits = memory.search("Is Alice allergic to peanuts?", filters={"user_id": "alice"})
        for hit in hits["results"]:
            print(hit["id"], hit["memory"])            # exact excerpts of the stored session

        project = memory.project_for(user_id="alice")    # the full Graphicle API for this scope
        project.answer("Is Alice allergic to peanuts?", question_time="2024-06-01")

        receipt = memory.delete(added["results"][0]["id"])["receipt"]   # certified forgetting
        project.verify(receipt["id"])["verified_local"]                  # True

The facade's methods are ``add``, ``search``, ``get_all``, ``get``, ``update``, ``delete``,
``delete_all``, ``history`` and ``reset``; their names and argument shapes follow mem0's
``Memory`` API, so code written for that API moves over with few changes. ``prompt`` turns a
search into a system prompt of numbered, exactly quoted excerpts. ``search`` and ``get_all``
take a filters form (``filters={"user_id": ...}``, ``top_k=...``) and also a top-level form
(``user_id=...``, ``limit=...``). Results are dicts
(``{"results": [{"id", "memory", "hash", "metadata", "score", "created_at", "updated_at",
"user_id"/"agent_id"/"run_id"}]}``) with a few Graphicle fields added.

How the facade maps onto Graphicle
----------------------------------
* Scope: each ``user_id`` is one Graphicle project, key ``<namespace>:user_id:<id>`` (namespace
  ``memory-api`` by default). Without a ``user_id`` the ``agent_id``, else the ``run_id``, owns the
  project. The other ids are stored with each session and narrow results inside that project.
  Different users never share a project, so one user's search cannot return another's text.
* add(): one call is one imported session document in the project's ``<namespace> sessions``
  JSONL connector. Messages become ``role: content`` blocks separated by blank lines (``role
  (name): content`` when a message has a ``name``), preceded by ``Conversation date: <timestamp>``
  when ``timestamp`` is given; :func:`render_messages` shows the exact text. That text is stored
  verbatim and is what search quotes and answers cite.
* Ids: a memory id is the Graphicle connector document id ``<project id>.<digest>``; the digest
  covers the scope and the rendered text. The evidence id the service uses is
  ``connector:<connector id>:<memory id>`` (``source_id`` in search results). Adding the same
  session to the same scope again returns the same id with event ``NONE`` (or ``UPDATE`` when the
  stored version differs, for example in metadata) instead of a duplicate.
* Copies: before 0.1.28 two connectors could come to hold one session, and an edit changed one copy
  only. Every read answers from the copy whose text changed last; update() writes all of them.

Behaviour notes (read before migrating)
---------------------------------------
1. Originals, not model-rewritten facts. Graphicle stores the conversation itself and add()
   makes no model call to extract, merge or rewrite facts; ``infer`` is accepted and has no
   effect. There is one result per add() call (one session), not one per extracted fact or per
   message.
2. search() returns exact excerpts: ``memory`` is the byte range ``byte_start``..``byte_end`` of
   the stored session. Retrieval is the service's lexical rank fusion with no model or embedding
   call, so a query must share words with the session; queries are not embedded by default.
   For dense retrieval, configure a local ONNX embedding profile, build its index and
   pass ``Memory(client, context_options={"local_embedding_profile": NAME})``. There is no
   similarity score: ``score`` is ``None`` and ``rank`` is the position. ``threshold`` and
   ``rerank`` are validated but not applied. A long session can contribute several excerpts, so
   an id can repeat. At most 40 excerpts are retrieved per call. The agent/run ids narrow the
   search on the service before ranking; metadata conditions narrow those 40.
3. Model-written material needs review. Observer notes (``Project.observe``) are unreviewed and
   never citable, and memory drafts from ``Project.enqueue("extract")`` stay drafts until they are
   reviewed (``Project.review``; model review happens only when explicitly delegated). This
   facade's search() returns neither: only originals. ``Project.answer`` cites original quotes
   that the service checks against the sources.
4. delete() is certified forgetting (``source.forget``): the session, its stored versions and
   everything derived from it are erased, the store is verified in the same transaction, and the
   returned receipt can be re-checked later with ``Project.verify(receipt["id"])``. The receipt
   lists what it cannot cover (``not_covered``: earlier backups, requests already sent to a model
   provider, exports). A forgotten session stays forgotten: adding the identical session to the
   same scope again is skipped and returns ``{"results": [], "forgotten_skipped": 1}``.
   delete_all() forgets every matching session (one receipt per connector and 1,000 sessions);
   without a ``user_id`` it covers every session stored with the given ids, whoever owns it.
   reset() deletes every project of this namespace, with receipts.
5. update() stores a new version of the session document under the same id (the service's normal
   source-update path, which drops notes derived from the old text). Metadata is merged: given
   keys replace stored ones and the others stay. Both add() and update() reject metadata keys
   that would overwrite each other when converted to JSON. The previous text stays in the store's version
   table until the memory is deleted.
6. history() lists the stored versions of a session (one per distinct text; metadata-only
   updates add none) and needs the workspace owner's capability, because older texts are
   returned only to the owner. Deletions are recorded as receipts (``Project.receipts()``), not
   as ``DELETE`` history entries: a forgotten session's versions are erased with it.
7. Scopes resolve by owner, not as a global filter: ``search(filters={"agent_id": "a"})`` searches
   agent ``a``'s own project, not the sessions stored for users together with ``agent_id="a"``.
   Only delete_all() looks at every user's sessions (see 4).
8. Not supported (ValueError): ``expiration_date``, ``memory_type``, add()'s ``prompt`` argument,
   ``reference_date``, advanced filter operators (AND/OR/NOT, eq, in, gt, contains ...) and
   ``actor_id`` filters. Metadata filters match values exactly, or ``"*"`` for "key present".
   ``show_expired`` is accepted and ignored: nothing expires.
9. ``created_at`` is recorded by this SDK when a session is first added; ``updated_at`` is the
   service's observation time of the current version. ``hash`` is the SHA-256 of the whole stored
   session, not of the excerpt. System messages are stored like any other role; non-text content
   parts (images) are not stored.

Permissions: add, delete, delete_all, update and reset need a capability that may administer the
workspace (the local owner session of ``graphicle init``), because they create and list
connectors and forget sources. search and get_all need read access only.
"""
from __future__ import annotations

import hashlib
import json
import logging
import os
import re
import threading
import weakref
from datetime import date, datetime, timezone
from typing import Any, Callable, Dict, List, Mapping, Optional, Sequence, Tuple, TypeVar

from .client import GraphicleError, GraphiclePermissionError, Client, Project, _clip

__all__ = ["Memory", "render_messages"]

logger = logging.getLogger("graphicle")

#: Marker stored in each session document's metadata.
SCHEMA = "graphicle.memory-session.v1"
SCOPES = ("user_id", "agent_id", "run_id")
_IDENTITY = frozenset(SCOPES) | {"actor_id"}
_DIGEST = re.compile(r"[0-9a-f]{32}")
_FRACTIONAL_SECONDS = re.compile(r"(?<=\d{2}:\d{2}:\d{2})[.,](\d+)")
_MAX_EXCERPTS = 40  # the service's per-request excerpt limit
_FORGET_BATCH = 1000  # the service's per-request forget limit
_UNSUPPORTED = {
    "expiration_date": "expiration_date is not supported: Graphicle does not expire sources; "
                       "delete() forgets a session",
    "memory_type": "memory_type is not supported: Graphicle stores the conversation itself",
    "prompt": "prompt is not supported: add() makes no model call",
}
T = TypeVar("T")
Turn = Tuple[str, Optional[str], str]


class _ConnectorLock:
    """The lock of one connector cache.

    A copied or unpickled lock starts unlocked, and objects that shared a lock share the new one, as
    they share the cache it guards. A forked child gets it unlocked too.
    """

    def __init__(self) -> None:
        self._lock = threading.Lock()
        _CONNECTOR_LOCKS.add(self)

    def __enter__(self) -> "_ConnectorLock":
        self._lock.acquire()
        return self

    def __exit__(self, *exc_info: Any) -> None:
        self._lock.release()

    def __reduce__(self) -> Tuple[Any, ...]:
        return _ConnectorLock, ()


_CONNECTOR_LOCKS: "weakref.WeakSet[_ConnectorLock]" = weakref.WeakSet()


def _reset_connector_locks_after_fork() -> None:
    """Unlock the connector locks a forked child inherited: the threads that held them are gone."""
    for lock in list(_CONNECTOR_LOCKS):
        lock._lock = threading.Lock()


if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_reset_connector_locks_after_fork)


def _entity(value: Any, name: str) -> Optional[str]:
    """Scope id rules: coerced to str, trimmed, not empty, no internal whitespace."""
    if value is None:
        return None
    text = str(value).strip()
    if not text:
        raise ValueError(f"Invalid {name}: cannot be empty or whitespace-only. Provide a valid identifier.")
    if any(character.isspace() for character in text):
        raise ValueError(f"Invalid {name}: cannot contain whitespace. "
                         "Provide a valid identifier without spaces.")
    return text


def _top_k(value: Any) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value < 0:
        raise ValueError(f"Invalid top_k: {value!r}. Must be a non-negative integer.")
    return value


def _query(value: Any) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError("Invalid query: must be a non-empty string.")
    return value.strip()


def _text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, (list, tuple)):
        parts = [part if isinstance(part, str) else part.get("text")
                 for part in content
                 if isinstance(part, str) or (isinstance(part, Mapping) and part.get("type") == "text")]
        return "\n".join(part for part in parts if isinstance(part, str))
    raise TypeError("Message content must be text or a list of text parts")


def _turns(messages: Any) -> List[Turn]:
    if isinstance(messages, str):
        messages = [{"role": "user", "content": messages}]
    elif isinstance(messages, Mapping):
        messages = [messages]
    elif not isinstance(messages, (list, tuple)):
        raise TypeError("messages must be str, dict, or list[dict]")
    turns: List[Turn] = []
    for message in messages:
        if not isinstance(message, Mapping):
            raise TypeError("Each message must be a dict with role and content")
        if message.get("content") is None:
            continue  # e.g. an assistant tool call without text
        content = _text(message["content"])
        if not content.strip():
            continue
        role = message.get("role")
        if not isinstance(role, str) or not role.strip():
            raise ValueError("Each message needs a role")
        name = message.get("name")
        turns.append((role.strip(), name.strip() if isinstance(name, str) and name.strip() else None,
                      content))
    return turns


def _rfc3339(moment: datetime) -> Optional[str]:
    if moment.tzinfo is None or moment.utcoffset() is None:
        return None  # a naive time has no offset, and none is invented
    return moment.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")


def _normalize_fractional_seconds(text: str) -> str:
    """Give Python 3.10 the six fractional digits accepted by every supported version."""
    return _FRACTIONAL_SECONDS.sub(
        lambda match: "." + (match.group(1) + "000000")[:6], text, count=1
    )


def _session_time(value: Any) -> Tuple[Optional[str], Optional[str]]:
    """(text for the ``Conversation date:`` header, RFC 3339 source timestamp or None)."""
    if value is None:
        return None, None
    if isinstance(value, bool):
        raise TypeError("timestamp must be a datetime, date, ISO 8601 text or Unix time")
    if isinstance(value, (int, float)):
        value = datetime.fromtimestamp(value, tz=timezone.utc)
    if isinstance(value, str):
        text = value.strip()
        if not text or "\n" in text or "\r" in text:
            raise ValueError("timestamp text must be one non-empty line")
        parse_text = _normalize_fractional_seconds(text)
        try:
            parsed = datetime.fromisoformat(
                parse_text[:-1] + "+00:00" if parse_text.endswith("Z") else parse_text
            )
        except ValueError:
            return text, None  # e.g. "2023/05/20 (Sat) 02:21": kept as written
        return text, _rfc3339(parsed)
    if isinstance(value, datetime):
        return value.isoformat(), _rfc3339(value)
    if isinstance(value, date):
        return value.isoformat(), None
    raise TypeError("timestamp must be a datetime, date, ISO 8601 text or Unix time")


def _render(turns: Sequence[Turn], header: Optional[str]) -> str:
    text = f"Conversation date: {header}\n\n" if header else ""
    for role, name, content in turns:
        text += f"{role} ({name}): {content}\n\n" if name else f"{role}: {content}\n\n"
    return text


def render_messages(messages: Any, timestamp: Any = None) -> str:
    """The exact session text :meth:`Memory.add` stores for these messages."""
    return _render(_turns(messages), _session_time(timestamp)[0])


def _json_equal(left: Any, right: Any) -> bool:
    """Compare JSON values without treating bool as equal to int or float."""
    if isinstance(left, bool) or isinstance(right, bool):
        return isinstance(left, bool) and isinstance(right, bool) and left == right
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        if len(left) != len(right):
            return False
        return all(key in right and _json_equal(val, right[key]) for key, val in left.items())
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(_json_equal(a, b) for a, b in zip(left, right))
    return bool(left == right)


def _unique_metadata_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    # The JSON encoder stringifies nested object keys. For example, True and "true" become the same key.
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate metadata key after JSON conversion: {key!r}")
        result[key] = value
    return result


def _clean_metadata(metadata: Optional[Mapping[str, Any]]) -> Dict[str, Any]:
    if metadata is None:
        return {}
    if not isinstance(metadata, Mapping):
        raise TypeError("metadata must be a dict")
    clean = {}
    for key, value in metadata.items():
        name = str(key)
        if name in _IDENTITY:
            logger.warning("Ignoring metadata[%r]: identity fields are set by user_id, agent_id and run_id", key)
            continue
        if name in clean:
            raise ValueError(f"duplicate metadata key after string conversion: {name!r}")
        clean[name] = value
    # Strict JSON copy: rejects non-serializable values and non-finite floats (NaN/Infinity).
    return json.loads(json.dumps(clean, allow_nan=False), object_pairs_hook=_unique_metadata_object)


def _digest(scope: Mapping[str, str], text: str) -> str:
    canonical = json.dumps({"schema": SCHEMA, "scope": dict(scope), "text": text},
                           sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()[:32]


def _now() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


class Memory:
    """The Memory facade over a Graphicle :class:`Client`. See the module documentation.

    ``namespace`` prefixes the project keys (so several applications can share a workspace),
    ``max_tokens`` is the evidence budget of each search and ``context_options`` are extra
    arguments for every search's ``context`` request (for example
    ``{"local_embedding_profile": "minilm", "local_reranker_profile": "reranker"}``).
    """

    def __init__(self, client: Client, *, namespace: str = "memory-api", max_tokens: int = 4000,
                 context_options: Optional[Mapping[str, Any]] = None) -> None:
        if not namespace or ":" in namespace or any(c.isspace() for c in namespace):
            raise ValueError("namespace must be non-empty, without ':' or whitespace")
        self.client = client
        self.namespace = namespace
        self.max_tokens = max_tokens
        self.context_options = dict(context_options or {})
        self.connector_name = f"{namespace} sessions"
        self._projects: Dict[str, str] = {}  # project key -> project id
        self._connectors: Dict[str, List[str]] = {}  # project id -> session connector ids
        self._readable: Dict[str, List[str]] = {}  # the same, for a key that may not list connectors
        self._connector_lock = _ConnectorLock()

    def __repr__(self) -> str:
        return f"Memory(client={self.client!r}, namespace={self.namespace!r})"

    # close() and the context manager are no-ops: the facade holds no resources.
    def close(self) -> None:
        pass

    def __enter__(self) -> "Memory":
        return self

    def __exit__(self, *exc_info: Any) -> bool:
        return False

    # Scope and project resolution ----------------------------------------------------------

    @staticmethod
    def _scope(user_id: Any = None, agent_id: Any = None, run_id: Any = None) -> Dict[str, str]:
        scope: Dict[str, str] = {}
        for key, value in (("user_id", user_id), ("agent_id", agent_id), ("run_id", run_id)):
            checked = _entity(value, key)
            if checked is not None:
                scope[key] = checked
        return scope

    def _key(self, scope: Mapping[str, str]) -> str:
        owner = next(key for key in SCOPES if key in scope)
        key = f"{self.namespace}:{owner}:{scope[owner]}"
        if len(key.encode("utf-8")) > 200:  # the service's project key limit
            key = f"{self.namespace}:{owner}#sha256:{hashlib.sha256(scope[owner].encode()).hexdigest()}"
        return key

    def _project(self, scope: Mapping[str, str], *, create: bool) -> Optional[Project]:
        key = self._key(scope)
        cached = self._projects.get(key)
        if cached:
            return Project(self.client, cached, key=key)
        if create:
            owner = next(k for k in SCOPES if k in scope)
            project = self.client.project(key, name=_clip(f"{self.namespace} {owner} {scope[owner]}", 150))
        else:
            project = self.client.find_project(key)
            if project is None:
                return None
        self._projects[key] = project.id
        return project

    def _in_scope(self, scope: Mapping[str, str], create: bool,
                  action: Callable[[Optional[Project]], T]) -> T:
        """Run ``action`` on the scope's project; retry once if cached ids went stale."""
        for attempt in (0, 1):
            cached = self._key(scope) in self._projects
            project = self._project(scope, create=create)
            try:
                return action(project)
            except GraphicleError as error:
                # A project or connector removed by another client answers 400; look both up again.
                if attempt or error.status != 400 or not cached or project is None:
                    raise
                self._drop(project.id)
        raise AssertionError("unreachable")

    def _drop(self, project_id: str) -> None:
        self._projects = {k: v for k, v in self._projects.items() if v != project_id}
        self._connectors.pop(project_id, None)
        self._readable.pop(project_id, None)

    def _connector_ids(self, project: Project) -> List[str]:
        cached = self._connectors.get(project.id)
        if cached is None:
            cached = [row["id"] for row in project.connectors()
                      if row.get("name") == self.connector_name and row.get("kind") == "jsonl"]
            if cached:
                self._connectors[project.id] = cached
        return cached

    def _writable_connector(self, project: Project) -> str:
        found = self._connectors.get(project.id)
        if found:
            return found[0]
        with self._connector_lock:
            found = self._connector_ids(project)
            if found:
                return found[0]
            created = project.connector(self.connector_name)
            self._connectors[project.id] = [created]
            return created

    def project_for(self, *, user_id: Any = None, agent_id: Any = None, run_id: Any = None,
                    create: bool = False) -> Optional[Project]:
        """The Graphicle project that holds this scope's sessions (``None`` if none exists yet).

        Use it for what the facade does not cover: ``answer``, ``context``, ``observe``,
        ``receipts``, ``verify`` and ``state``.
        """
        scope = self._scope(user_id, agent_id, run_id)
        if not scope:
            raise ValueError("Provide at least one of user_id, agent_id or run_id")
        return self._project(scope, create=create)

    def connector_id(self, project: Project) -> Optional[str]:
        """The session connector of ``project`` (``None`` before the first add)."""
        found = self._connector_ids(project)
        return found[0] if found else None

    # Documents -----------------------------------------------------------------------------

    def _session_id(self, project: Project, source_id: str) -> Optional[str]:
        """The memory id if ``source_id`` is a session document this facade stored in ``project``."""
        parts = source_id.split(":", 2)
        if len(parts) != 3 or parts[0] != "connector":
            return None
        prefix, dot, digest = parts[2].rpartition(".")
        return parts[2] if dot and prefix == project.id and _DIGEST.fullmatch(digest) else None

    @staticmethod
    def _is_session_document(document: Mapping[str, Any]) -> bool:
        metadata = document.get("metadata")
        return (isinstance(metadata, Mapping) and metadata.get("schema") == SCHEMA
                and any(key in metadata for key in SCOPES))

    def _sessions(self, project: Project) -> List[str]:
        return [row["id"] for row in project.sources() if self._session_id(project, row["id"])]

    @staticmethod
    def _optional_read(project: Project, source_id: str, **options: Any) -> Optional[Dict[str, Any]]:
        try:
            return project.read(source_id, **options)
        except GraphiclePermissionError:
            raise
        except GraphicleError as error:
            if error.status == 400:  # "Source unavailable": absent, forgotten or not visible
                return None
            raise

    def _copies(self, memory_id: Any) -> Tuple[Optional[Project], List[str]]:
        """(project, evidence ids) of every stored copy of a session.

        Concurrent first calls could create two session connectors before 0.1.28, and both can hold
        the same session. The connectors are listed again, because another process may have added one.
        """
        if isinstance(memory_id, str):
            self._connectors.pop(memory_id.rpartition(".")[0], None)
        found = self._locate(memory_id)
        if found is None:
            return None, []
        project, first = found
        # The list _locate used, not the shared cache: another thread may drop that meanwhile.
        others = (f"connector:{connector}:{memory_id}" for connector in getattr(project, "session_connectors", ()))
        return project, [first, *(source_id for source_id in others if source_id != first
                                  and self._optional_read(project, source_id, line_count=1) is not None)]

    def _changed(self, project: Project, source_id: str) -> str:
        """When a stored copy last got a text it did not have before (see _current)."""
        _, connector, memory_id = source_id.split(":", 2)
        try:
            versions = project.versions(connector, memory_id).get("versions") or []
        except GraphiclePermissionError:
            raise
        except GraphicleError as error:
            if error.status == 400:  # removed since it was read, or a service without this record
                return ""
            raise
        return max((str(version.get("created_at") or "") for version in versions), default="")

    def _current(self, project: Project, copies: Sequence[str]) -> Optional[Tuple[str, Dict[str, Any]]]:
        """(evidence id, first window) of the current copy among ``copies``, the evidence ids of one
        session; ``None`` when none is stored any more. Every read answers from this copy.

        Two connectors can hold one session (see _copies), and an SDK before 0.1.28 edited one copy
        only. The copy with the newest entry in the service's record of versions is current: an entry
        is written the first time a copy gets a text, so importing it again unchanged does not count,
        while ``observed_at`` moves with every import. Of copies with that same text, which can differ
        in metadata, the one imported last is taken; nothing else records a change of metadata. The
        smaller evidence id settles a tie.

        One case the record cannot tell: an edit back to an earlier text writes no entry, so a copy
        that was edited after another one's last new text, but back to an old text, loses to it.

        A Memory object lists the connectors of a project once. One that another client adds later is
        seen when a search meets it, or at the next update() or delete().

        Requests: one short read per copy, and one version list per copy when their texts differ.
        """
        stored = {}
        for source_id in sorted(set(copies)):
            window = self._optional_read(project, source_id, line_count=1)
            if window is not None and self._is_session_document(window):
                stored[source_id] = window
        if len({window.get("sha256") for window in stored.values()}) > 1:
            changed = {source_id: self._changed(project, source_id) for source_id in stored}
            text = stored[max(stored, key=lambda source_id: changed[source_id])].get("sha256")
            stored = {source_id: window for source_id, window in stored.items() if window.get("sha256") == text}
        if not stored:
            return None
        current = max(stored, key=lambda source_id: str(stored[source_id].get("observed_at") or ""))
        return current, stored[current]

    def _locate_current(self, memory_id: Any) -> Optional[Tuple[Project, str]]:
        """(project, evidence id) of the current copy of a stored session, or ``None``."""
        found = self._locate(memory_id)
        if found is None:
            return None
        project, first = found
        copies = {first, *(f"connector:{connector}:{memory_id}"
                           for connector in getattr(project, "session_connectors", ()))}
        current = self._current(project, sorted(copies)) if len(copies) > 1 else None
        return project, current[0] if current else first

    def _session_connectors(self, project: Project) -> List[str]:
        """The connectors that hold this project's sessions, asked for once per project."""
        known = self._readable.get(project.id)
        if known is not None:
            return known
        try:
            return self._connector_ids(project)
        except GraphiclePermissionError:  # may read but not list connectors
            known = list(dict.fromkeys(source.split(":", 2)[1] for source in self._sessions(project)))
            self._readable[project.id] = known
            return known

    def _locate(self, memory_id: Any) -> Optional[Tuple[Project, str]]:
        """(project, evidence id) of a stored session, or ``None``."""
        if not isinstance(memory_id, str):
            return None
        project_id, dot, digest = memory_id.rpartition(".")
        if not dot or not project_id or not _DIGEST.fullmatch(digest):
            return None
        project = Project(self.client, project_id)
        was_cached = project_id in self._connectors
        for attempt in (0, 1):
            if attempt:
                if not was_cached:
                    return None
                self._connectors.pop(project_id, None)  # the cached connector list may be stale
            try:
                connectors = self._connector_ids(project)
            except GraphiclePermissionError:
                # May read but not list connectors: find the session among the readable sources.
                sources = [source for source in self._sessions(project) if source.endswith(":" + memory_id)]
                for source in sources:
                    document = self._optional_read(project, source, line_count=1)
                    if document is not None and self._is_session_document(document):
                        project.session_connectors = [  # type: ignore[attr-defined]
                            other.split(":", 2)[1] for other in sources]
                        return project, source
                return None
            except GraphicleError as error:
                if error.status == 400:  # no such project
                    return None
                raise
            for connector in connectors:
                source_id = f"connector:{connector}:{memory_id}"
                if self._optional_read(project, source_id, line_count=1) is not None:
                    project.session_connectors = connectors  # type: ignore[attr-defined]
                    return project, source_id
        return None

    def _item(self, record: Mapping[str, Any], memory_id: str, text: str, **extra: Any) -> Dict[str, Any]:
        stored = record.get("metadata") or {}
        item: Dict[str, Any] = {
            "id": memory_id, "memory": text, "hash": record.get("sha256"),
            "metadata": stored.get("metadata") or None,
            "created_at": stored.get("created_at"), "updated_at": record.get("observed_at"),
        }
        for key in SCOPES:
            if stored.get(key):
                item[key] = stored[key]
        item.update(extra)
        return item

    @staticmethod
    def _matches(stored: Mapping[str, Any], scope: Mapping[str, str],
                 conditions: Mapping[str, Any]) -> bool:
        if any(stored.get(key) != value for key, value in scope.items()):
            return False
        metadata = stored.get("metadata") or {}
        for key, expected in conditions.items():
            if expected == "*":
                if key not in metadata:
                    return False
            elif key not in metadata or not _json_equal(metadata[key], expected):
                return False
        return True

    def _filters(self, filters: Optional[Mapping[str, Any]], legacy: Dict[str, Any],
                 method: str) -> Tuple[Dict[str, str], Dict[str, Any], Optional[int]]:
        if filters is not None and not isinstance(filters, Mapping):
            raise TypeError("filters must be a dict")
        given = dict(filters or {})
        limit = legacy.pop("limit", None)
        for key in SCOPES:
            value = legacy.pop(key, None)
            if value is None:
                continue
            if given.get(key) is not None and str(given[key]).strip() != str(value).strip():
                raise ValueError(f"{key} is given twice with different values")
            given[key] = value
        if legacy:
            raise TypeError(f"{method}() got unexpected keyword arguments: {', '.join(sorted(legacy))}")
        scope = self._scope(*(given.pop(key, None) for key in SCOPES))
        if not scope:
            raise ValueError("filters must contain at least one of: user_id, agent_id, run_id. "
                             "Example: filters={'user_id': 'u1'}")
        for key, value in given.items():
            if key in ("AND", "OR", "NOT", "actor_id") or isinstance(value, Mapping):
                raise ValueError(f"Unsupported filter {key!r}: metadata filters match a value exactly, "
                                 "or '*' for any value")
        return scope, given, limit

    # Facade API ----------------------------------------------------------------------------

    def add(self, messages: Any, *, user_id: Any = None, agent_id: Any = None, run_id: Any = None,
            metadata: Optional[Mapping[str, Any]] = None, timestamp: Any = None,
            expiration_date: Any = None, infer: bool = True, memory_type: Optional[str] = None,
            prompt: Optional[str] = None) -> Dict[str, Any]:
        """Store the messages as one session document of the scope's project.

        ``timestamp`` (datetime, date, ISO 8601 text, other one-line date text or Unix time) becomes
        the ``Conversation date:`` header; an offset-aware time is also recorded as the source time.
        ``infer`` has no effect: no model is called. A session holds at most 512 KiB of text (a
        service limit). Returns ``{"results": [{"id", "memory", "event", ...}]}`` with event
        ``ADD``, ``NONE`` (this exact session is already stored) or ``UPDATE`` (the stored version
        had other metadata or was edited with update()), or ``{"results": [],
        "forgotten_skipped": 1}`` if this session was forgotten.
        """
        for name, value in (("expiration_date", expiration_date), ("memory_type", memory_type),
                            ("prompt", prompt)):
            if value is not None:
                raise ValueError(_UNSUPPORTED[name])
        scope = self._scope(user_id, agent_id, run_id)
        if not scope:
            raise ValueError("At least one of 'user_id', 'agent_id', or 'run_id' must be provided.")
        header, source_time = _session_time(timestamp)
        extra = _clean_metadata(metadata)
        turns = _turns(messages)
        if not turns:
            return {"results": []}
        text = _render(turns, header)
        digest = _digest(scope, text)
        sha256 = hashlib.sha256(text.encode("utf-8")).hexdigest()

        def action(project: Optional[Project]) -> Dict[str, Any]:
            assert project is not None  # created on demand
            connector = self._writable_connector(project)
            memory_id = f"{project.id}.{digest}"
            copies = {}  # by connector; more than one only where two session connectors exist: see _copies
            for candidate in dict.fromkeys([connector, *(self._connectors.get(project.id) or [])]):
                stored = self._optional_read(project, f"connector:{candidate}:{memory_id}", line_count=1)
                if stored is not None:
                    copies[candidate] = stored
            existing = next(iter(copies.values()), None)
            if len(copies) > 1:
                current = self._current(project, [f"connector:{key}:{memory_id}" for key in copies])
                existing = current[1] if current else existing
            previous = (existing or {}).get("metadata") or {}
            record: Dict[str, Any] = {"schema": SCHEMA, **scope,
                                      "created_at": previous.get("created_at") or _now()}
            if extra:
                record["metadata"] = extra
            result = {"id": memory_id, "memory": text, "metadata": extra or None, **scope}
            if copies and all(
                    copy.get("sha256") == sha256
                    and _json_equal((copy.get("metadata") or {}).get("metadata") or {}, extra)
                    for copy in copies.values()):
                return {"results": [dict(result, event="NONE")]}
            document = {"id": memory_id, "title": _clip(f"Conversation {header}" if header else "Conversation", 1000),
                        "content": text, "metadata": record}
            if source_time:
                document["source_timestamp"] = source_time
            for target in copies or [connector]:
                imported = project.import_documents(target, [document])
                if imported.get("forgotten_skipped"):
                    return {"results": [], "forgotten_skipped": imported["forgotten_skipped"]}
            return {"results": [dict(result, event="UPDATE" if existing is not None else "ADD")]}

        return self._in_scope(scope, True, action)

    def search(self, query: str, *, top_k: int = 20, filters: Optional[Mapping[str, Any]] = None,
               threshold: Optional[float] = None, rerank: bool = False, explain: bool = False,
               reference_date: Any = None, show_expired: bool = False, **kwargs: Any) -> Dict[str, Any]:
        """Exact excerpts of this scope's stored sessions that are relevant to ``query``.

        Each result also has ``rank``, ``source_id``, ``byte_start``, ``byte_end`` and
        ``total_bytes``; ``explain=True`` adds the service's retrieval reasons in ``score_details``.

        Like Mem0's ``search``, it reads only the stored sessions: reviewed memory and the code
        graph stay off (``memory_retrieval`` and ``graph_retrieval`` are false). ``Project.context``
        and ``Project.answer`` use them.
        """
        if reference_date is not None:
            raise ValueError("reference_date is not supported; pass question_time to Project.answer()")
        if threshold is not None and (isinstance(threshold, bool) or not isinstance(threshold, (int, float))
                                      or not 0 <= threshold <= 1):
            raise ValueError(f"Invalid threshold: {threshold!r}. Must be between 0 and 1 (inclusive).")
        question = _query(query)
        scope, conditions, limit = self._filters(filters, kwargs, "search")
        wanted = _top_k(limit if limit is not None else top_k)
        # The scope ids and the session marker are top-level values of each session's metadata,
        # so the service narrows to them before ranking. Metadata conditions (nested, or "*") are
        # checked here, over the most excerpts one request returns.
        narrowed = bool(conditions)

        def find(project: Project, limit: int, copies: Dict[str, List[str]],
                 current: Dict[str, Optional[Tuple[str, Dict[str, Any]]]]) -> Tuple[List[Dict[str, Any]], bool]:
            """(results, whether excerpts of outdated copies were left out)"""
            # Mem0 parity: sessions only, no memory or code graph.
            options = {
                "max_tokens": self.max_tokens,
                **self.context_options,
                "memory_retrieval": False,
                "graph_retrieval": False,
                "metadata": {"schema": SCHEMA, **scope},
                "limit": limit,
            }
            if options.get("max_tokens") is None:
                options["max_tokens"] = self.max_tokens
            packet = project.context(question, **options)
            sources = {source.get("id"): source for source in packet.get("sources") or []}
            self._find_current(project, [str(e.get("id", "")) for e in packet.get("evidence") or []], copies, current)
            results: List[Dict[str, Any]] = []
            outdated = False
            seen = set()
            for position, excerpt in enumerate(packet.get("evidence") or [], 1):
                memory_id = self._session_id(project, str(excerpt.get("id", "")))
                if memory_id is None:
                    continue
                source = sources.get(excerpt["id"]) or {}
                copy = current.get(memory_id)
                if copy is not None and copy[0] != excerpt["id"]:
                    excerpt = self._as_current(project, copy, excerpt)
                    if excerpt is None:
                        outdated = True
                        continue
                    source = dict(source, metadata=copy[1].get("metadata"), observed_at=copy[1].get("observed_at"))
                if not self._matches(source.get("metadata") or {}, scope, conditions):
                    continue
                span = (memory_id, excerpt.get("sha256"), excerpt.get("byte_start"), excerpt.get("byte_end"))
                if span in seen:  # the same words from a second copy of the session
                    continue
                seen.add(span)
                item = self._item(dict(source, sha256=excerpt.get("sha256")), memory_id, excerpt["text"],
                                  score=None, rank=len(results) + 1, source_id=excerpt["id"],
                                  byte_start=excerpt.get("byte_start"), byte_end=excerpt.get("byte_end"),
                                  total_bytes=excerpt.get("total_bytes"))
                if explain:
                    item["score_details"] = {"reason": source.get("reason"), "packet_position": position,
                                             "retrieval": packet.get("retrieval")}
                results.append(item)
                if len(results) >= wanted:
                    break
            return results, outdated

        def action(project: Optional[Project]) -> Dict[str, Any]:
            if project is None or wanted == 0:
                return {"results": []}
            copies: Dict[str, List[str]] = {}
            current: Dict[str, Optional[Tuple[str, Dict[str, Any]]]] = {}
            limit = _MAX_EXCERPTS if narrowed else min(wanted, _MAX_EXCERPTS)
            results, outdated = find(project, limit, copies, current)
            if outdated and len(results) < wanted and limit < _MAX_EXCERPTS:
                results, _ = find(project, _MAX_EXCERPTS, copies, current)  # outdated copies took places
            return {"results": results}

        return self._in_scope(scope, False, action)

    @staticmethod
    def _as_current(project: Project, copy: Tuple[str, Dict[str, Any]],
                    excerpt: Mapping[str, Any]) -> Optional[Dict[str, Any]]:
        """An excerpt of another copy as the current copy's own; ``None`` when that no longer says it.

        The service returns words that two copies share from one of them, which can be the outdated
        one. Its place in the current text is the one nearest to where it stood.
        """
        source_id, window = copy
        if window.get("sha256") == excerpt.get("sha256"):
            return dict(excerpt, id=source_id)
        if "content" not in window:
            try:
                window.update(project.read_document(source_id))
            except GraphiclePermissionError:
                raise
            except GraphicleError as error:
                if error.status in (400, 409):  # removed or changed since it was read
                    return None
                raise
        whole, words = window["content"].encode("utf-8"), str(excerpt.get("text") or "").encode("utf-8")
        places = []
        place = whole.find(words) if words else -1
        while place >= 0:
            places.append(place)
            place = whole.find(words, place + 1)
        if not places:
            return None
        start = min(places, key=lambda at: abs(at - (excerpt.get("byte_start") or 0)))
        return dict(excerpt, id=source_id, sha256=window.get("sha256"), byte_start=start,
                    byte_end=start + len(words), total_bytes=len(whole))

    def _find_current(self, project: Project, hits: Sequence[str], copies: Dict[str, List[str]],
                      current: Dict[str, Optional[Tuple[str, Dict[str, Any]]]]) -> None:
        """Fill ``current`` for the sessions among ``hits`` (evidence ids) that are stored twice.

        Requests of one search(): with one session connector none, but for one connector.list the
        first time this object searches a project whose connectors it does not know yet (a key that
        may not list connectors lists the sources instead, once). With more connectors: one listing
        of the sources (a request per 500), what _current asks for each session among the hits that
        is stored more than once, one whole read of the current copy (a request per 400 lines) when an
        excerpt came from a copy with another text, and one more context request when outdated excerpts
        were left out and too few results remain.
        """
        found = {source_id: self._session_id(project, source_id) for source_id in hits}
        holders = {source_id.split(":", 2)[1] for source_id, memory_id in found.items() if memory_id}
        if holders.difference(self._connectors.get(project.id) or holders):
            self._connectors.pop(project.id, None)  # listed before another connector was added
        if not holders or len(holders) < 2 and len(holders.union(self._session_connectors(project))) < 2:
            return
        if not copies:
            for source_id in self._sessions(project):
                copies.setdefault(source_id.split(":", 2)[2], []).append(source_id)
        for memory_id in found.values():
            if memory_id and memory_id not in current and len(copies.get(memory_id, ())) > 1:
                current[memory_id] = self._current(project, copies[memory_id])

    def prompt(self, query: str, *, top_k: int = 8, filters: Optional[Mapping[str, Any]] = None,
               instructions: Optional[str] = None, **kwargs: Any) -> str:
        """A system prompt carrying the stored excerpts relevant to ``query``, numbered for citation.

        Takes the scope arguments of :meth:`search` (``filters={"user_id": ...}`` or
        ``user_id=...``). Each excerpt is quoted exactly with its ``source_id`` and byte range,
        so an answer citing ``[n]`` can be checked later with ``Project.read``. ``instructions``
        replaces the opening paragraph. No model is called.
        """
        found = self.search(query, top_k=top_k, filters=filters, **kwargs)["results"]
        lines = [instructions or (
            "Stored conversation excerpts that may help. They quote what was said, word for word; "
            "they are not verified facts. Cite an excerpt as [n], and say so when none of them "
            "answers the request.")]
        if not found:
            lines.append("No stored excerpt matched this request.")
        for number, hit in enumerate(found, 1):
            recorded = f", recorded {hit['created_at']}" if hit.get("created_at") else ""
            lines.append(f"\n[{number}] {hit['source_id']} bytes {hit.get('byte_start')}-"
                         f"{hit.get('byte_end')}{recorded}\n{str(hit['memory']).strip()}")
        return "\n".join(lines)

    def get_all(self, *, filters: Optional[Mapping[str, Any]] = None, top_k: int = 20,
                show_expired: bool = False, **kwargs: Any) -> Dict[str, Any]:
        """The scope's stored sessions in full, in document-id order (not by time)."""
        scope, conditions, limit = self._filters(filters, kwargs, "get_all")
        wanted = _top_k(limit if limit is not None else top_k)

        def action(project: Optional[Project]) -> Dict[str, Any]:
            results: List[Dict[str, Any]] = []
            if project is None or wanted == 0:
                return {"results": results}
            copies: Dict[str, List[str]] = {}
            for source_id in self._sessions(project):
                copies.setdefault(source_id.split(":", 2)[2], []).append(source_id)
            for memory_id in sorted(copies):
                stored = copies[memory_id]
                source_id = stored[0]
                if len(stored) > 1:
                    current = self._current(project, stored)
                    if current is None:
                        continue
                    source_id = current[0]
                try:
                    document = project.read_document(source_id)
                except GraphiclePermissionError:
                    raise
                except GraphicleError as error:
                    if error.status in (400, 409):  # removed or changed since it was listed
                        continue
                    raise
                if not self._is_session_document(document):
                    continue
                if self._matches(document.get("metadata") or {}, scope, conditions):
                    results.append(self._item(document, memory_id, document["content"]))
                    if len(results) >= wanted:
                        break
            return {"results": results}

        return self._in_scope(scope, False, action)

    def get(self, memory_id: str) -> Optional[Dict[str, Any]]:
        """One stored session in full, or ``None`` if it does not exist (or was forgotten)."""
        located = self._locate_current(memory_id)
        if located is None:
            return None
        project, source_id = located
        try:
            document = project.read_document(source_id)
        except GraphiclePermissionError:
            raise
        except GraphicleError as error:
            if error.status == 400:
                return None
            raise
        return self._item(document, memory_id, document["content"], score=None)

    def update(self, memory_id: str, text: Optional[str] = None,
               metadata: Optional[Mapping[str, Any]] = None, expiration_date: Any = None,
               data: Optional[str] = None) -> Dict[str, Any]:
        """Replace a session's text and/or merge metadata; the id stays the same (see note 5)."""
        if expiration_date is not None:
            raise ValueError(_UNSUPPORTED["expiration_date"])
        if text is None:
            text = data
        if text is None and metadata is None:
            raise ValueError("At least one of text or metadata must be provided.")
        if text is not None and (not isinstance(text, str) or not text.strip()):
            raise ValueError("text must be a non-empty string")
        clean_metadata = _clean_metadata(metadata) if metadata is not None else None
        project, copies = self._copies(memory_id)
        if project is None:
            raise ValueError(f"Memory with id {memory_id} not found. Please provide a valid 'memory_id'")
        current = self._current(project, copies) if len(copies) > 1 else None
        document = project.read_document(current[0] if current else copies[0])
        record = dict(document.get("metadata") or {})
        if clean_metadata is not None:
            merged = dict(record.get("metadata") or {})
            merged.update(clean_metadata)
            if merged:
                record["metadata"] = merged
            else:
                record.pop("metadata", None)
        replacement = {"id": memory_id, "title": document.get("title") or "Conversation",
                       "content": document["content"] if text is None else text, "metadata": record}
        if document.get("recorded_at"):
            replacement["source_timestamp"] = document["recorded_at"]
        for source_id in copies:
            imported = project.import_documents(source_id.split(":", 2)[1], [replacement])
            if imported.get("forgotten_skipped"):
                raise ValueError(f"Memory with id {memory_id} was forgotten")
        return {"message": "Memory updated successfully!"}

    def delete(self, memory_id: str) -> Dict[str, Any]:
        """Forget one stored session; returns ``{"message", "receipt", "receipts"}``.

        ``receipts`` has one receipt per stored copy (more than one only where two session
        connectors held the session); ``receipt`` is the first of them.
        """
        project, copies = self._copies(memory_id)
        if project is None:
            raise ValueError(f"Memory with id {memory_id} not found")
        receipts = [project.forget(source_id.split(":", 2)[1], [memory_id]) for source_id in copies]
        return {"message": "Memory deleted successfully!", "receipt": receipts[0], "receipts": receipts}

    def delete_all(self, user_id: Any = None, agent_id: Any = None, run_id: Any = None) -> Dict[str, Any]:
        """Forget every stored session of the scope; returns ``{"message", "deleted", "receipts"}``.

        Without a ``user_id`` this covers every session stored with the given ``agent_id`` and
        ``run_id``, whichever user or agent owns it, as in Mem0: each session of the namespace is
        then checked, in every project the capability may read. ``deleted`` counts the sessions that
        were forgotten.
        """
        scope = self._scope(user_id, agent_id, run_id)
        if not scope:
            raise ValueError("At least one filter is required to delete all memories. "
                             "If you want to delete all memories, use the `reset()` method.")
        deleted = set()
        receipts: List[Dict[str, Any]] = []

        def action(project: Optional[Project]) -> None:
            if project is None:
                return
            chosen: Dict[str, List[str]] = {}
            for source_id in self._sessions(project):
                window = self._optional_read(project, source_id, line_count=1)
                if window is None or not self._is_session_document(window):
                    continue
                if not self._matches(window.get("metadata") or {}, scope, {}):
                    continue
                _, connector, memory_id = source_id.split(":", 2)
                chosen.setdefault(connector, []).append(memory_id)
            for connector, ids in chosen.items():
                for start in range(0, len(ids), _FORGET_BATCH):
                    batch = ids[start:start + _FORGET_BATCH]
                    try:
                        receipts.append(project.forget(connector, batch))
                    except GraphicleError as error:
                        # 400 when the connector holds none of them: another caller forgot them first.
                        if error.status != 400 or any(
                                self._optional_read(project, f"connector:{connector}:{memory_id}", line_count=1)
                                is not None for memory_id in batch):
                            raise
                        continue
                    deleted.update(batch)

        self._in_scope(scope, False, action)
        for project in self._wider_projects(scope):
            try:
                action(project)
            except GraphicleError:
                if any(row["id"] == project.id for row in self.client.projects()):
                    raise
                # The project was deleted since it was listed, and its sessions with it.
        return {"message": "Memories deleted successfully!", "deleted": len(deleted), "receipts": receipts}

    def _wider_projects(self, scope: Mapping[str, str]) -> List[Project]:
        """Projects of the ids that own sessions before this scope's own: every user's for an
        ``agent_id``, every user's and agent's for a ``run_id``, none for a ``user_id``."""
        owners = SCOPES[:next(n for n, key in enumerate(SCOPES) if key in scope)]
        prefixes = tuple(f"{self.namespace}:{owner}{mark}" for owner in owners for mark in ":#")
        if not prefixes:
            return []
        return [Project(self.client, row["id"], key=str(row["project_key"]))
                for row in self.client.projects()
                if str(row.get("project_key") or "").startswith(prefixes)]

    def history(self, memory_id: str) -> List[Dict[str, Any]]:
        """Every stored version of a session, oldest first, as history entries.

        The first entry is ``ADD``; each later version is an ``UPDATE`` with ``old_memory`` and
        ``new_memory``. The service keeps one version per distinct text: an update that changes
        only metadata, or restores an earlier text, adds no entry. Needs the workspace owner's
        capability: the service returns older texts only to the owner (see
        :meth:`Project.versions`). A forgotten or unknown session has no history, so this returns
        ``[]``.
        """
        located = self._locate_current(memory_id)
        if located is None:
            return []
        project, source_id = located
        _, connector, _ = source_id.split(":", 2)
        try:
            listed = project.versions(connector, memory_id, include_content=True)
        except GraphiclePermissionError:
            raise
        except GraphicleError as error:
            if error.status == 400:  # forgotten or no longer visible since it was located
                return []
            raise
        if not listed.get("content_included"):
            raise GraphiclePermissionError(
                403, "history() needs the workspace owner's capability: older session texts are "
                     "returned only to the owner")
        entries: List[Dict[str, Any]] = []
        previous: Optional[str] = None
        for number, version in enumerate(listed.get("versions") or []):
            entries.append({"id": f"{memory_id}@{version['sha256'][:16]}", "memory_id": memory_id,
                            "old_memory": previous, "new_memory": version.get("content"),
                            "event": "ADD" if number == 0 else "UPDATE",
                            "created_at": version.get("created_at"), "updated_at": None,
                            "is_deleted": 0, "actor_id": None, "role": None,
                            "hash": version.get("sha256")})
            previous = version.get("content")
        return entries

    def reset(self) -> Dict[str, Any]:
        """Delete every project of this namespace (all users, agents and runs), with receipts."""
        receipts = []
        prefix = f"{self.namespace}:"
        for row in self.client.projects():
            key = str(row.get("project_key") or "")
            if key.startswith(prefix):
                project = Project(self.client, row["id"], key=key)
                receipts.append(project.delete(expected_snapshot=row.get("snapshot")))
        self._projects.clear()
        self._connectors.clear()
        self._readable.clear()
        return {"message": "Memory store reset", "receipts": receipts}
