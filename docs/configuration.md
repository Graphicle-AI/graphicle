# Configuration

Graphicle works without any configuration. You configure it only to choose
where the data lives, to add a model for answers and extraction, or to change
how retrieval ranks and packs evidence.

## The data folder

| System | Default |
|---|---|
| macOS | `~/Library/Application Support/Graphicle` |
| Linux | `$XDG_DATA_HOME/graphicle`, or `~/.local/share/graphicle` |

`--data-dir DIR` on any command, or the environment variable
`GRAPHICLE_DATA_DIR`, selects another folder.

| File | What it holds |
|---|---|
| `reviews.sqlite3` | The store: sources and their revisions, memory, jobs and the recorded graph history. With PostgreSQL (see [The store](#the-store)) the folder has `postgres.json` instead, which names the store's schema |
| `local-session.json` | The local workspace's ID, its owner access key and the current project. It is readable by you only; keep it private |
| `vault.key` | The key that encrypts provider credentials saved in the app |
| `models.json` | Optional model profiles (see below) |
| `agent-changes.json` | What `setup` and `connect` changed outside the data folder, for `graphicle disconnect` (with `agent-changes.lock`, which keeps two commands from changing it at once) |
| `server.json` | While `graphicle serve` (or `open`) runs: its port and a secret, so that `graphicle open` signs in only to this folder's server. It is readable by you only |
| `version.json` | The newest Graphicle version that used the folder |
| `gf-cache/` | Graph caches, and each project's saved code graph for questions (`query/`), which are rebuilt when needed |
| `backups/` | The backups `graphicle backup` writes when you give it no path; `graphicle offboard` removes a project from them |

`graphicle sync` creates the local workspace the first time it runs, so you do
not need `graphicle init`.

### A read-only data folder

`--read-only` on any command, or `GRAPHICLE_READ_ONLY=1`, opens the data
folder without changing it: reads such as `graphicle context`,
`graphicle call context` and `graphicle pack` are answered; the store, its
query files and freshness lock files, the count of tokens served and Muse
Code's session map are not written; a folder's changes are not synced before
an answer, which says so; and commands that write, such as `sync`, `login` and
`config set`, are refused with a message.
In read-only mode model calls are not written to the spend log or the pack
calibration, and a profile with `max_cost_per_day` is refused because its day
cap needs the log.
Use it to serve a store from read-only media, or to query the only copy of
one. A project whose saved query files were written by another version is
read from the store instead, more slowly.
`backup` in read-only mode needs a PATH outside the data folder.

- For SQLite, the folder must hold a store last used by this version of
  Graphicle (its `version.json`), and its write-ahead log
  (`reviews.sqlite3-wal`) must be empty: open it once without
  `--read-only` to update or close it.
- SQLite reads the file as it is, without locks, so no other program may
  write to the store while a read-only one reads it.
- For PostgreSQL, the folder must hold `postgres.json` and a matching
  `version.json` for a migrated store. Every session sets
  `default_transaction_read_only = on` and write transactions, migrations and
  `backup` (which uses a temporary server-side scratch schema) are refused,
  so a `SELECT`-only database role or read-only standby replica can serve
  read-only queries. `graphicle --read-only serve` automatically disables
  the background worker loop and skips writing `server.json`, and
  `graphicle --read-only mcp` skips background projection draining.

A store keeps the path each folder was synced from. Unpacked or moved to
another folder, a project is still named by its id: `--project <id>` (an
error that names a folder no project was synced from lists the ids).

To back up while the app is running, run `graphicle backup /safe/place/graphicle.sqlite3`,
or `graphicle backup` to write it to the data folder's `backups/` folder (a
backup there goes with the data folder, so keep a copy elsewhere too).
`graphicle offboard --project PROJECT` removes one project from the store and
from the backups in `backups/`, with a hash-chained receipt; without
`--apply PLAN_HASH` it only shows its plan.
`graphicle --data-dir NEW_FOLDER restore /safe/place/graphicle.sqlite3`
restores into a new folder and never overwrites existing data. A backup leaves
out provider secrets and the vault key, so reconnect providers after a restore.

## The store

By default the store is one SQLite file, `reviews.sqlite3` in the data
folder: no database server, nothing to set up. Unless you set
`GRAPHICLE_DATABASE_URL`, nothing under
[PostgreSQL](#postgresql-optional) applies to you.

A SQLite store runs in WAL mode. While writes go on, its write-ahead log
(`reviews.sqlite3-wal`) is checkpointed and cut back once it passes 64
MiB, waiting at most 2 seconds for readers to move to the latest
snapshot. Before 0.1.14 the log could grow without bound while readers
were always in flight (one service grew it to 8.3 GB). The bound holds
while reads are short, well under the 2 seconds a checkpoint waits: a
checkpoint also waits for the reads that start during its wait, so reads
that each take close to 2 seconds can keep it from finishing. A long
read, such as a backup or a long request, keeps every checkpoint from
cutting the log back while it runs, and the log grows by what is written
meanwhile. A
checkpoint holds the write lock while it waits, so a process runs one
of a store at a time (however many times it opened the store) and,
after one that found readers still on an older snapshot, waits 8
seconds before the next: other writers, such as an indexing job, wait
at most those 2 seconds for it. The checkpoint runs between write
transactions: one large write, such as storing the
code graph of a large project, still grows the log by what it writes
until it commits.

**Request counts on SQLite.** `graphicle serve` counts every
authenticated HTTP and MCP request against its workspace's monthly
request budget. On SQLite that count is a write, and the store has one
write lock, which a long writer such as an indexing job can hold for
seconds. When the lock is not free within 50 milliseconds, the server
checks the budget with a read (the stored count plus the counts it
holds), serves the request and holds its count in memory; the next
count it writes, the owner's usage report and a clean shutdown write
the held counts. Before 0.1.14 such a request waited 10 seconds for the
lock and then failed with "database is locked".

The bound: a budget is never exceeded by the requests one server
process admits. Processes serving one data folder at the same time do
not see each other's held counts, so a budget can then be exceeded by
at most the requests the other processes hold, or are counting, at that
moment. A process that is killed loses its held counts, and those
requests go uncounted. The usage report includes the answering
process's held counts and lists them as `unrecorded_requests`. A
PostgreSQL store counts with a row lock and holds nothing.

### PostgreSQL (optional)

Graphicle can keep its store in PostgreSQL 16 or newer instead, for a
service with many clients. It is used only when `GRAPHICLE_DATABASE_URL`
is set; then each new data folder owns one schema of the database: the
first command that needs a store creates the schema and writes its name
to the folder's `postgres.json`. Two data folders, such as two instances
on one server, never share tables, and moving a data folder keeps its
store. A data folder with `postgres.json` is always a PostgreSQL store.

| Setting | Default | What it does |
|---|---|---|
| `GRAPHICLE_DATABASE_URL` | unset (SQLite) | The server and database: a libpq connection string (`host=... port=... user=... dbname=...`) or a `postgresql://` URL |
| `GRAPHICLE_DATABASE_POOL` | `32` | Connections each Graphicle process keeps open to the server at most (2 to 1000). Connections are opened when needed and closed after a minute idle |
| `GRAPHICLE_DATABASE_STATEMENT_TIMEOUT` | `600` | Seconds one statement may run (`statement_timeout`); `0` for no limit. A session left idle inside a transaction for 10 minutes is ended |
| `GRAPHICLE_DATABASE_SSLROOTCERT` | system roots | A PEM file of the certificate authorities that sign the server's certificate (libpq's `PGSSLROOTCERT` is read too) |
| `GRAPHICLE_DATABASE_ALLOW_PLAINTEXT` | unset | `1` allows `sslmode=disable` to a server on another machine. It also lets `graphicle extract --postgres DSN` read the schema of such a server without TLS, which is refused otherwise |
| `GRAPHICLE_NO_WORKER` | unset | `1` or `true` disables the background workflow worker loop in `graphicle serve` and `graphicle open` (same as `graphicle serve --no-worker`; always off under `--read-only`) |
| `GRAPHICLE_NO_LINK_DRAIN` | unset | `1` or `true` skips draining workspace-wide `link` jobs locally during `graphicle sync` (same as `graphicle sync --no-link`), `build-graph` and `mcp`, leaving them queued for a dedicated `graphicle worker` |

**Connections.** A server that is not on this machine (any host other
than a Unix socket, `localhost` or a loopback address) is always reached
over TLS, with its certificate checked against the system's certificate
authorities (or `GRAPHICLE_DATABASE_SSLROOTCERT`) and against its host
name, as libpq's `sslmode=verify-full` does; `sslmode=verify-full`,
`verify-ca`, `require` and `prefer` all mean that. Graphicle refuses
`sslmode=disable` to such a server unless
`GRAPHICLE_DATABASE_ALLOW_PLAINTEXT=1` is set. A Unix socket or
localhost uses TLS only with `sslmode=require`.

**Credentials.** Keep the password out of `GRAPHICLE_DATABASE_URL`: use
peer authentication over the Unix socket, or a password file
(`~/.pgpass`, or the file `PGPASSFILE` names, readable only by you),
which Graphicle reads as libpq does when the address has no password.
Other libpq environment variables (`PGHOST`, `PGPASSWORD`) are not read.
Graphicle never writes the address or a password to a file, a log, an
error or `doctor` output; an error that would carry the password has it
replaced by `***`. The programs Graphicle starts that are not Graphicle
(Git, the graph engine, document helpers, the browser opener, the test
commands `fix` runs and the driver of `see`) get neither
`GRAPHICLE_DATABASE_URL` nor `PGPASSFILE`.

**The role.** Graphicle needs a role that may log in and create schemas
in its database, and nothing more: not a superuser, and no `CREATEDB` or
`CREATEROLE`.

```sql
CREATE ROLE graphicle LOGIN;
CREATE DATABASE graphicle OWNER graphicle
  TEMPLATE template0 ENCODING 'UTF8' LC_COLLATE 'C' LC_CTYPE 'C';
```

The owner of the database may create schemas in it. Every table,
function and trigger Graphicle creates is in the data folder's schema,
and every connection's `search_path` names only that schema.
`import-sqlite`, `backup`, `restore` and migrations need nothing more.
The `C` collation keeps paths and names sorting as they do in SQLite.

**Locks.** Writers take the store's write lock (a PostgreSQL advisory
lock) for the length of their transaction, so a store's writes run one
at a time; reads use a snapshot and never wait for writers. The
per-request usage counters are the exception: they lock only their own
row, so requests are not held up behind a long write such as indexing. A
writer that waits more than 10 seconds for the lock fails with "database
is locked", except `graphicle sync`, which names the process that holds the
lock and tries again for up to five minutes (`sync --quiet` does so without a
message). Linking the
imports of a workspace takes the lock once per project, not for the whole
link. A project's status (`graphicle status --json`, the
`repository_status` tool) reports, to a credential that may administer
the workspace, the answering process's use of the lock under
`write_lock`: holds and waits of 2 seconds or more in the
store's write transactions, with the code location (migrations, request
counts, metering, offboarding and backup loads take the lock on their
own and are not counted) (`GRAPHICLE_PHASE_TIMINGS=1` also logs each one). Each
connection's `application_name` is the command that opened it
(`graphicle serve`, `graphicle sync`), so `pg_stat_activity` shows which
process holds the lock.

**Updating a large store.** The first start of a new version changes the
tables and builds the new indexes in one transaction that holds the write lock
and has no statement timeout. On a large store this can take minutes, in which
other processes fail with "database is locked": stop them (`graphicle serve`,
`graphicle worker` and syncs) before you start the new version.

**Multi-node clusters.** When several hosts share one PostgreSQL schema
(for example, read/MCP servers on multiple nodes and remote indexing
runners), run `graphicle serve --no-worker` (or set `GRAPHICLE_NO_WORKER=1`)
on query-serving nodes, pass `graphicle sync --no-link` (or set
`GRAPHICLE_NO_LINK_DRAIN=1`) on remote runners, and run a single worker
co-located with the PostgreSQL primary (`graphicle worker`, or one
`graphicle serve` without `--no-worker`) so workspace-wide cross-repository
linking runs at loopback latency instead of over WAN links. Cross-repository
linking reads and resolves imports outside the write lock and commits only
changed repositories in short per-repository write transactions.

**Moving a SQLite store.** With `GRAPHICLE_DATABASE_URL` set, a data
folder that has only `reviews.sqlite3` is refused by every command until
it is copied in:
`graphicle --data-dir FOLDER import-sqlite` copies the folder's
`reviews.sqlite3` (or `import-sqlite PATH`, another file) into a new
store for the folder, from one snapshot of the file and in one
transaction, and leaves the SQLite file as it is. It refuses a SQLite
store that has a table or column this version does not know, or that
needs a newer Graphicle: import it with the version that wrote it.
Until the copy has committed, `postgres.json` marks the new store
unfinished (`"incomplete": "import"`) and every command refuses it, so
an import that fails or is stopped never leaves a store that opens
empty; run `graphicle --data-dir FOLDER import-sqlite` again and it
replaces the unfinished store (the SQLite file is untouched). While an
import is still copying, a second one on the folder is refused instead
of replacing its store. An empty `postgres.json`, left by a process
stopped while creating it, is refused too: remove only that file; the
SQLite store and the backups are untouched. Without
the setting, Graphicle keeps using the SQLite file and `import-sqlite`
refuses to run.

**Backups.** A PostgreSQL store's backup is one file
(`graphicle-<time>.backup`): every table of one snapshot of the store,
in PostgreSQL's COPY text format, with a SHA-256 of the whole file at
its end; `restore` checks the whole file before it changes anything, and
loads only into the new data folder's own schema. A table that the
backup has and this version does not create is created with plain
column types only (`bigint`, `integer`, `smallint`, `double precision`,
`real`, `numeric`, `boolean`, `text`, `varchar`, `bytea`, `json`,
`jsonb`, `uuid`, `date`, `timestamp` with or without time zone, their
short names such as `int8` or `timestamptz`, or an array of one of
them); a backup that gives any other type, or a clause
such as `CHECK` or `DEFAULT`, is refused before the data folder is
made. Until the load has committed, the new store is marked unfinished
as an import is (`"incomplete": "restore"`): a restore that is stopped
leaves a folder that every command refuses; run the same `restore`
again, with the same backup, and it replaces the unfinished store
(never one whose restore is still running). A backup is made in a
scratch schema of the same database, which is dropped when it is done.

**Deletion.** A SQLite store overwrites deleted rows (`secure_delete`)
and then truncates its write-ahead log, and deletion receipts say
`storage.secure_delete: true`. PostgreSQL cannot: a deleted row's bytes
stay in the table's free space until it is reused, in the server's
write-ahead log until it recycles the segment, and in any WAL archive or
base backup of it. Receipts of a PostgreSQL store say
`storage.secure_delete: false`, and after a deletion Graphicle vacuums
the store's tables. Keep the database on an encrypted volume, and expire
WAL archives and base backups, if deleted data must not be recoverable.
Provider secrets stay encrypted with the data folder's `vault.key` in
either store; the key never goes to the database.

When external vector cleanup is pending, `memory.delete` reports
`external_pending: true` in its receipt until the background vector delete
finishes. `memory.namespace.delete` also lists any external files outside the
store that its transaction cannot purge directly (such as
`GRAPHICLE_EMBEDDING_CACHE` entries or `.graphicle/wiki/namespaces/<ns>/`).
`graphicle uninstall --purge` removes the data folder and leaves a PostgreSQL
store's schema on its server: its report names the server and the schema and
gives the `DROP SCHEMA` statement that removes it. With `--drop-schema` as
well, it drops the schema too, after a confirmation of its own.

### Hosted server and distributed workers

When serving a team with `graphicle serve --public-origin URL` (see
[team.md](team.md)), Graphicle enforces additional operator boundaries:

- **Browser sessions and OAuth:** Browser sign-ins store a random session
  number in an `HttpOnly; SameSite=Lax` cookie (`__Host-graphicle_session`
  when `--public-origin` is set, otherwise `graphicle_session_` and the port)
  rather than browser `sessionStorage`. The number is not the workspace's key
  and is good on this server only, for 12 hours at most. Signing out ends it,
  and so does a restart of the server: sign in again after one, for example
  with `graphicle open`. Local `graphicle open` / `serve --open` launches hand
  off one-time sign-in tickets through a `0600` private HTML redirect file
  inside a `0700` folder in the data folder so tickets never appear on the
  browser command line. Browser OAuth flows bind `/oauth/callback` to an
  `HttpOnly` initiator cookie issued at `/oauth/start`.
- **Outbound SSRF and credential isolation:** All workspace configuration APIs
  (`model.configure`, `oauth.configure`, `connector.add`, `vector.configure`,
  `worker.configure`, `graph.neo4j.configure`) require `secret:` or `oauth:`
  vault references for credentials (never arbitrary bare host environment
  variable names; `model.configure` permits a bare environment variable name
  only when `operators_own` matches an entry with the same `key_env`,
  `base_url`, and `protocol` already declared in the operator's `models.json`).
  All HTTP endpoints require HTTPS (or HTTP on loopback only when not
  hosted), without URL credentials, query, or fragment; `worker.configure`
  requires `rediss://` (or loopback `redis://`). In `--public-origin` mode,
  `model.configure`, `oauth.configure`, `connector.add`, `vector.configure`,
  and `graph.neo4j.configure` enforce hosted public-URL validation (`HTTPS`
  only, blocking loopback/localhost, `.local`/`.internal`/metadata hostnames,
  private/reserved IPs, and DNS resolutions to private/reserved IPs), and
  outbound hosted model, OAuth, connector, Qdrant vector, and Neo4j HTTP
  requests pin those validated DNS addresses (`resolve_to_addrs`);
  `worker.configure` uses `distributed::validate` (`rediss://` or loopback
  `redis://`). The rule is for addresses that a workspace supplies, wherever
  the call is made: in a request or in a background job. The model profiles
  and `connector_endpoints` of the operator's own `models.json` keep the
  ordinary rule, so a model on loopback or on your private network works on a
  hosted server. So does a workspace's profile whose host is listed in
  `GRAPHICLE_PROVIDER_HTTP_HOSTS` or `GRAPHICLE_PROVIDER_HTTP_KEY_HOSTS`.
- **Separate worker processes:** `graphicle worker` cannot see that the server
  beside it runs with `--public-origin`. Start it with `GRAPHICLE_HOSTED=1`
  (or `true`), and it applies the same rule to the addresses that workspaces
  supplied. Without it the worker follows the ordinary rule. Any other value
  than `1`, `true`, `0` or `false` is refused.
- **Local ONNX models (`local-inference`):** In `--public-origin` mode,
  a workspace's `local_onnx` profiles require `GRAPHICLE_MODEL_DIR` to name the approved
  model root directory; Graphicle confines `file://` model directories inside
  it, and refuses a model directory, `MODEL.json` or model asset of such a
  profile that is a symbolic link: name the real directory, and copy the files
  out of a cache that links to them. Without `--public-origin` links are
  followed.
- **Operator-locked profiles:** Set `GRAPHICLE_IGNORE_DB_PROFILES=1` (or
  `true`) to ignore workspace-stored model profiles (`am_model_profiles`) so
  only the operator's `models.json` and environment settings apply (for
  example in CI runners). `Profile.tokenizer` cannot be set through HTTP
  `model.configure`.
- **Distributed Redis/Valkey queues:** On one Redis server and database,
  `queue.namespace` belongs to one workspace, whose projects may share it and
  its workers. Redis Streams are scoped by `model_key`, and request/reply envelopes carry
  HMAC-SHA256 authentication. Workers started with
  `graphicle redis-worker --queue-config FILE` read the queue config safely
  without following symbolic links and read the queue password from
  `GRAPHICLE_REDIS_PASSWORD` (distinct from provider API keys).
  - *One password or two:* the key that signs the envelopes comes from the
    queue password. If the coordinator and its workers use Redis users with
    different passwords, set `GRAPHICLE_REDIS_HMAC_KEY` to the same long random
    value on all of them, or every envelope is refused. With it, someone who
    knows only a Redis password cannot make a request or an answer.
  - *Redis permissions*, on the keys that start with the namespace: the
    coordinator needs `SET`, `GETDEL`, `DEL`, `XLEN`, `XADD`, `XINFO|GROUPS`,
    `MULTI` and `EXEC`; a worker needs `SET`, `SETEX`, `GET`, `EXISTS`, `DEL`,
    `EVAL`, `XGROUP|CREATE`, `XGROUP|DELCONSUMER`, `XREADGROUP`, `XAUTOCLAIM`,
    `XACK`, `XDEL`, `MULTI` and `EXEC`. A worker that may not store an answer
    stops when it starts, before it takes a request.
  - *Upgrades:* requests now wait in one stream for each model profile, so a
    coordinator and workers of 0.1.29 or earlier do not work with later ones.
    Let the queue run empty, then upgrade and restart them all together. A job
    whose model profile no worker serves fails after about ten seconds and
    says so; the two profiles must have the same settings.
- **Credentials per workspace:** a workspace stores at most 256 credentials,
  the tokens of its connected accounts included. Past that, a new one is
  refused until another is removed; renewing a connected account's tokens is
  not.
- **Requests at once and their time** (on a server of any kind):
  `GRAPHICLE_HTTP_MAX_CONCURRENT` (16 to 4096, default 256) is how many
  requests the server works on at once. A further one waits up to five
  seconds, then gets status 503; `/health` always answers.
  `GRAPHICLE_HTTP_TIMEOUT_SECS` (10 to 3600) is how long any request may take
  before it gets status 504. Without it the limit is five minutes, and one
  hour for MCP, project commands, graph projection and linking, memory
  export, import and deletion, and the routes of an extension. The work goes
  on after a 504, so look at its result before you send the request again.

## Models

These features need a model:

- `graphicle ask`;
- the app's **Ask** box;
- the `extract` and `refresh` jobs, which propose memory from sources;
- the `observer_notes` job;
- the dense retrieval arm of answers.

Syncing, `graphicle context`, both MCP servers and the code-only graph work
without one.

You can add a model in any of three ways:

- **With one command:** `graphicle config set model anthropic` uses the key
  in `ANTHROPIC_API_KEY`, `graphicle config set model openai` the key in
  `OPENAI_API_KEY`, and `graphicle config set model ollama` a local Ollama:
  the server `OLLAMA_HOST` names, as `ollama` itself uses it, else
  `http://127.0.0.1:11434` (it says whether Ollama answers and has the model,
  and otherwise to run `ollama serve` or `ollama pull MODEL`). `--model NAME`
  (or `ollama:NAME`) chooses the model and `--url URL` the address. The
  configuration records the name of the environment variable, never the key.
  `graphicle config show` prints the settings, and `graphicle config path`
  the file that holds them. `graphicle setup` offers this step when it finds
  one of these keys or a local Ollama.
- **In the app:** open **Connections → Answering models → Configure model**.
  The app saves the profile in the workspace, and it saves the API key in the
  encrypted vault. `ask`, `ask --pack`, `plan`, `fix` and `review` read the
  key from the vault.
- **In a file:** write `models.json` in the data folder, which Graphicle reads
  automatically, or pass `--config PATH`. `graphicle config example` prints a
  starting point:

```json
{
  "default_model": "local",
  "embedding_model": "embedding",
  "worker_concurrency": 1,
  "models": {
    "local": {
      "protocol": "ollama",
      "base_url": "http://127.0.0.1:11434",
      "model": "qwen3:4b",
      "input_limit": 16000,
      "output_limit": 2048
    },
    "embedding": {
      "protocol": "ollama",
      "base_url": "http://127.0.0.1:11434",
      "model": "nomic-embed-text",
      "input_limit": 16000,
      "output_limit": 2048
    },
    "api": {
      "protocol": "responses",
      "base_url": "https://api.openai.com/v1",
      "model": "YOUR_MODEL",
      "key_env": "OPENAI_API_KEY",
      "input_limit": 16000,
      "output_limit": 2048
    }
  }
}
```

| Field | Meaning |
|---|---|
| `default_model` | The profile used for answers and extraction |
| `embedding_model` | The profile that embeds passages for the dense arm of answers. `graphicle run embed --wait` builds the vectors. Each run makes at most `--max-calls` calls (default 4, at most 32), so a large project needs several runs |
| `worker_concurrency` | Jobs run at once, from 1 to 64 (default 1) |
| `models.NAME.protocol` | `ollama`; `chat` (Chat Completions, for OpenAI-compatible servers such as vLLM or llama.cpp); `responses`; `anthropic`; `gemini`; `azure_chat`; `azure_responses`. `local_onnx` needs a build with `local-inference` |
| `base_url` | HTTPS, or HTTP on loopback. A plain-HTTP host on your network must be listed in `GRAPHICLE_PROVIDER_HTTP_HOSTS` (exact host names or addresses, separated by commas). Such a profile cannot have a `key_env`, unless its host is listed in `GRAPHICLE_PROVIDER_HTTP_KEY_HOSTS` instead (the same format; it also counts as listed in the first). The key then crosses the network in clear text, so anyone who can watch that network can read it. This is off by default, and listing a host there is your choice; Graphicle then prints a one-line warning that names such a host |
| `model` | The provider's model name |
| `key_env` | The name of the environment variable that holds the API key. The key itself never goes in the file |
| `input_limit`, `output_limit` | Token limits: 512 to 1,048,576 (default 16,000) and 64 to 131,072 (default 2,048). A reasoning model counts its reasoning in the output |
| `temperature` | Optional, from 0 to 2 |
| `structured_output` | `true` by default. Set it to `false` for servers without schema-constrained output; replies are still validated. With `anthropic`, `true` offers the result as a tool the model is asked to call (Claude Opus 5.5, Claude Sonnet 5.5 and Claude Fable 5.1 refuse a forced tool call); `graphicle config set model anthropic` writes `false`, which asks for the JSON in the prompt |
| `extra_body` | `chat` and `azure_chat` only: up to 16 extra request fields, such as `chat_template_kwargs` or `reasoning_effort` |
| `price` | Optional: what the provider charges, in US dollars per million tokens: `{"input": N, "output": N, "cached_input": N}` (`cached_input` optional). `ask --pack` and `plan` show a call's cost from it; Graphicle has no prices built in |

An OpenAI-compatible server, such as vLLM, llama.cpp or LM Studio, takes a
`chat` profile. Two commands write one; the second makes it the answer model:

```sh
graphicle config set models.local '{"protocol":"chat","base_url":"http://127.0.0.1:8000/v1","model":"NAME"}'
graphicle config set default_model local
```

Add `"key_env":"VARIABLE"` when the server needs a key. A server that speaks
OpenAI's Responses API, such as vLLM, also works with `graphicle config set
model openai --url URL --model NAME`, which sends the key in `OPENAI_API_KEY`.

### Muse Spark

Muse Spark and Muse Wonder, Meta's models with a context window of
1,048,576 tokens, are served by the Meta Model API. One command writes the
profile and makes it the answer model; the key stays in `MODEL_API_KEY`:

```sh
export MODEL_API_KEY=...        # your Meta Model API key
graphicle config set model meta                    # Muse Spark 1.3
graphicle config set model meta:muse-wonder-1.0    # Muse Wonder
graphicle config set model meta:muse-spark-1.2     # another Muse Spark model
```

The profile it writes, as `models.meta` in `models.json`:

```json
{
  "protocol": "responses",
  "base_url": "https://api.meta.ai/v1",
  "model": "muse-spark-1.3",
  "key_env": "MODEL_API_KEY",
  "input_limit": 1016576,
  "output_limit": 32000,
  "reasoning_effort": "medium"
}
```

- The profile speaks the Responses API, the one where a 24-hour prompt cache
  retention can be asked for. Profiles written by earlier versions speak
  Chat Completions and keep working.
- The context window holds the input and the output together, so the input
  limit is 1,048,576 less the output limit.
- Muse Spark and Muse Wonder always reason, and the reasoning counts in the
  output. `reasoning_effort` takes `minimal`, `low`, `medium`, `high`,
  `xhigh` or `max`; the API refuses `none`, and so does Graphicle for this
  API. Graphicle sends it as `reasoning.effort` on the Responses API and as
  `reasoning_effort` on Chat Completions.
- `muse-spark-1.3` is the model Meta recommends for new work;
  `muse-spark-1.2` and `muse-spark-1.1` cost the same and stay available.
  `muse-wonder-1.0` is Meta's model for complex software engineering, the
  one to try first for `graphicle fix`.
- The `-contributor` models cost less because Meta may train on what you
  send. `config set model meta` refuses them; to choose one, write the model
  name in the configuration file yourself.
- `graphicle ask --pack`, `graphicle plan` and `graphicle fix` fill the input
  limit with a pack of the project's code ([packs](pack.md)).

**The prompt cache.** The Meta Model API caches the longest repeated start of
a prompt by itself and bills those input tokens at the cached price. For
calls to it, `ask --pack`, `plan` and `fix` send the same instructions first,
then the pack, then the question, and add:

- `prompt_cache_key`: `graphicle:<project>@<commit>:<prefix>`, from the
  project's name, the first 12 characters of its commit and of the pack's
  prefix hash, and nothing the question says;
- `prompt_cache_retention: "24h"` (Responses API only).

With the cache layout of a pack (`--layout cache`), the repository part of
the pack is the same for every question at a commit, so most of a follow-up
question's input can be billed at the cached price. The cache is the
provider's: Meta's documentation calls the retention a hint, not a
guarantee, and the usage line shows how many input tokens were cached.
Other providers get the key only when their profile sets `"prompt_cache":
true`; `"prompt_cache": false` turns it off for the Meta Model API.

**Exact counts.** Before a request whose estimate comes to 80% of the input
limit or more is sent, Graphicle counts it with the API's
`POST /responses/input_tokens`, which generates nothing, and packs again
smaller while it would not fit. Without a key, or if the count fails, the
estimate stands. `"count_tokens": false` turns this off; `"count_tokens":
true` turns it on for another Responses API server. For Muse Spark Open on
your own server, set `"tokenizer"` to its `tokenizer.json`: packs for
`ask --pack`, `plan` and `fix` are then counted with it exactly.

### Prices, the spend log and caps

Prices stay in your configuration, never in the program. A profile's `price`
is in US dollars per million tokens. Meta's list prices for Standard mode on
26 October 2026 (the Meta Model API's pricing page,
https://dev.meta.ai/docs/pricing-rate-limits):

| Model | Input | Cached input | Output |
|---|---|---|---|
| `muse-spark-1.3` (and 1.2, 1.1) | $1.25 | $0.15 | $4.25 |
| `muse-wonder-1.0` | $4.00 | $0.20 | $20.00 |

```sh
graphicle config set models.meta.price '{"input":1.25,"output":4.25,"cached_input":0.15}'
graphicle config set models.meta.price '{"input":4,"output":20,"cached_input":0.2}'   # for muse-wonder-1.0
```

Check the pricing page before you rely on these: prices change.

**The spend log.** Every model call of `ask --pack`, `plan` and `fix` adds
one line to `usage.jsonl` in Graphicle's data folder: the time, command,
profile, provider, model, project, commit, prompt cache key, the input,
cached, output and reasoning tokens from the provider's usage, the seconds,
the cost at the profile's price (`null` without one) and the status. It never
holds the prompt or the answer. After each answer, one line sums it up, for
example:

```text
1,012,345 tokens in (936,000 cached, 92%), 2,345 out; $0.25 at the configured price; 41.3 s.
```

`graphicle usage` adds the log up by day and model: calls, tokens, the cached
share and the cost, and lists the calls not logged yet (below) with their
profile, start time, process and worst case. `--since 2026-10-26` (or a time
such as `2026-10-26T12:00:00Z`) starts later, `--json` prints it for
programs (the calls not logged yet as `pending`), and `--clear-pending`
removes the reservations of calls not logged yet, for example after a crash.

**Caps.** Two optional profile settings, in US dollars at the profile's
price, refuse a call before it is sent:

- `max_cost_per_call`: a call whose worst case costs more. The worst case is
  the whole input at the uncached price plus the output limit at the output
  price. The input is the provider's exact count where there is one, else
  Graphicle's estimate times the profile's calibration (when the provider
  counts more than the estimate) plus 10%.
- `max_cost_per_day`: a call whose worst case, added to the day's cost of
  the profile so far (UTC days), would pass it. The day's cost counts every
  logged call at its cost, or at its worst case when the provider reported
  no usage, and every call not logged yet at its worst case: from before it
  is sent until it is logged, a call's worst case is held in
  `usage-pending.json`, so calls made at the same time count against each
  other. A held worst case counts whatever its day, so a call started before
  midnight (UTC) and still running counts against the new day. It stops
  counting when the call is logged, when its process is no longer running
  (where that can be told: Linux and macOS), or 40 minutes after it was
  made (the longest a model call may take, 30 minutes, and a margin);
  `graphicle usage --clear-pending` removes them all at once. In read-only
  mode a profile with this cap is refused, since the hold cannot be written.

```sh
graphicle config set models.meta.max_cost_per_call 2
graphicle config set models.meta.max_cost_per_day 10
```

A cap needs the profile's `price`. A refusal names the cap and its setting,
for example `models.meta.max_cost_per_call`. If the spend log cannot be
read, calls of a profile with a day cap are refused; a line of it that is not
a JSON object is skipped, and `graphicle usage` lists the lines it skipped.

The same kind of profile works for Muse Spark Open, or any model, on your
own vLLM or SGLang server, and for hosted OpenAI-compatible endpoints:

```sh
graphicle config set model compatible:MODEL --url http://127.0.0.1:8000/v1
graphicle config set models.compatible.input_limit 1000000
```

Add `--key-env VARIABLE` when the endpoint needs a key, and set
`input_limit` to the context length the server runs with, less the output
limit.

Graphicle sends `ollama` requests with thinking turned off (`think: false`),
so a thinking model such as `qwen3:4b` writes its answer within
`output_limit` instead of spending it on reasoning. When a provider refuses a
request, `ask` prints the provider's own reason, without the key.

Graphicle refuses unknown fields. The file can also set `max_cpu_jobs`,
`max_model_jobs` and `max_queued_bytes_per_repository` to bound background
work.

Every model call is bounded. `graphicle ask --max-calls N` (default 4) caps a
question's calls, and each job records the calls and tokens it used.
`graphicle jobs` lists them.

## Asking questions

`graphicle ask "question"` makes one model call. The call reads the retrieved
excerpts and answers with exact quotes (the default `basic` workflow). To let
the model search and read further before it answers, and check its answer, run
`graphicle ask "question" --workflow reflect`. With `--retain`, that answer is
saved as a memory draft for review.

An answer keeps at most 12 citations and 20 unanswered parts. When the
model's reply has more, its first ones are kept, and the job's result gives
under `trimmed_to_cap` how many the model returned and how many were kept.
With `--workflow reflect`, a source the model asks to read that the answer
does not have (a path it guessed, or a file that `sync` leaves out) is
skipped: the job's trace records the read with `"unavailable": true`, and
the next step is told.

## Retrieval

`graphicle context` and the memory server's `recall_project` rank the
project's sources with BM25 and add current reviewed memory. Answers rank the
original sources the same way. Three options are on by default in both:

- `stem: true`: BM25 over Porter stems.
- `speaker: "auto"`: a ranking over one speaker's turns in conversations. For
  example, the assistant's turns rank for "what did you recommend", and the
  user's turns rank for most other questions.
- `pack_focus: true`: each excerpt centres on the paragraphs that match the
  question.

Excerpts of test files come after the other excerpts unless the question
names a test file or a test identifier (`tests/...`, `test_x`, `x_test.py`,
`conftest.py`, `TestX`): `include_tests` is `"auto"` by default, `false`
always puts them after and `true` keeps 0.1.0's order. A test file is one in
a `test`, `tests` or `testing` folder, or a `test_*`, `*_test.py`,
`*_tests.py` or `conftest.py` file; other languages' test names
(`x_test.go`, `x.spec.ts`, `__tests__/`) are not moved. Only the order
changes: the budget goes to the excerpts in rank order first, so the packet
holds the same excerpts as with `true`. The packet's `test_files` says what
applied. Over MCP, the essentials set (what setup gives Claude Code) uses
this default; `--tools all`, `graph` and `memory` answer `recall_project` in
0.1.0's order.

A code question ranks the project's source files first (`code_first`,
`"auto"` by default). A question is a code question when it names code (a
backtick span, a `snake_case` or `camelCase` name with two lowercase letters
before its capital, `Type::member`, `call()` or a code file) or reads like an issue or bug report (a code block, a stack
trace or error line, or two words such as crash, error, fails, expected or
regression). Its documentation files (Markdown, reStructuredText, AsciiDoc,
plain text, `README`, `CHANGELOG`, `LICENSE`, files under `doc/`), test
files and vendored or generated code (`vendor/`, `third_party/`,
`node_modules/`, `x.min.js`, `x.pb.go`, lock files) count a quarter of
their fused score in the ranking, before the excerpts are chosen and the
budget is spent, and the code-graph arm leaves Markdown nodes out. A test
file is one under a `test`, `tests`, `testing`, `__tests__`, `spec`,
`testdata` or `fixtures` folder, a `Foo.Tests` or `FooTests` project, or one
named like a test in Rust (`tests.rs`, `x_test.rs`), Python (`test_x.py`,
`x_test.py`, `conftest.py`), Go (`x_test.go`), Java, Kotlin and Scala
(`FooTest.java`, `FooIT.java`, `TestFoo.java`), C# (`FooTests.cs`),
JavaScript and TypeScript (`x.test.ts`, `x.spec.js`), C and C++
(`test_x.c`, `x_test.cc`, `x_unittest.cpp`) or Ruby (`x_spec.rb`). These
keep the order they had:

- a question about documents, notes or decisions (it names a
  documentation file or uses words such as documentation, docs, readme,
  notes or decided) that does not read like a report;
- test files, when a question that does not read like a report names a
  test, or the call sets `include_tests: true`;
- a test or document that defines a code name the question names (one
  with an underscore or an inner capital, as the identifier arm finds it in
  the code graph) when no source file defines that name, such as a test
  helper or a fixture.

`code_first: false` keeps that order for every question, and `true` ranks
source files first for every question. The packet's `code_first` says what
applied, why, and how many files of each kind it lowered.

A code question is searched by its content, not its instructions
(`query_focus`, `"auto"` by default; `true` for every question, `false`
for none). When it marks its content, the query is the marked text, every
word kept, followed by the names of code in its prose outside the marks
(backtick spans, identifiers and file paths, leaving out fenced examples and
placeholders such as `ClassName.method_name` or `path/to/file.py`). A mark
is a tag of its own (`<issue>` ... `</issue>`, `<pr_description>` ...),
opening at the start of a line, with text after it or not, and closing
anywhere after it (HTML elements such as `<details>` do not count), or a pair
of delimiter lines (`--- BEGIN ISSUE ---` ... `--- END ISSUE ---`, drawn with
`-`, `=`, `#`, `*` or `~`). The marks are ignored when the text outside them
is longer than 2,000 characters and they hold less than 40% of the question.
A question without marks leaves out the general words of instructions, such
as find, locate, fix, resolve, change, edit, create, delete, implement,
list, explain, task, issue, problem, question, file, function, method, class
and please. Either way web addresses are left out, except a code host's link
to a file (`https://github.com/o/r/blob/<ref>/src/x.rs#L10`, GitLab's
`/-/blob/`), which becomes the file's path, and so are commit hashes.
Identifiers, calls, quoted words and paths always stay. BM25, the code-graph
arm, the files read past the passage bound, a local reranker and the
excerpts' focus read the query; the packet's `question` is the question, and
its `query_focus` says what was marked and left out.

The identifiers and file paths a code question names rank their files
(`identifier_arm`, `"auto"` by default; `true` for any question, `false`
for none). Its names are every identifier of three or more characters in
a code block or span that is not a common English word or keyword, and in
prose the `snake_case`, `SCREAMING_CASE`, camelCase and PascalCase words
with a capital inside, calls (`name(`) and qualified names (`a.b`, `a::b`,
`a->b`, `a#b`), whole and by their parts written as code; its paths are the
file names and paths with a known extension. Each name is matched as a
whole word, case-sensitively, in the project's passages, and found at its
definitions in the code graph (unless `graph_retrieval: false`). A file
scores, for each of the 40 most specific names it holds,
`ln(1 + files / files holding the name)`, twice that where it defines the
name, plus twice the weight of a name only it holds when the question names
its path. Files come in score order, each with its two best passages, as
the arm `identifiers` of the fusion (weight 1; `arm_weights` sets another).
The packet's `identifier_arm` lists the names and paths used and how many
files ranked. With the identifier route on, a question that asks more than
where its names are keeps the retrieval as before, and its `route` now
says `names_fused` when the arm ranked them.

`graphicle context` prints at most 8,400 characters by default, so a prompt
hook that adds the packet under a header stays below the 10,000 characters
Claude Code shows in full. `--max-chars` sets another size; with only
`--max-tokens`, the packet holds 4 characters per token, as before.

After its excerpts, a packet lists the paths of the files that rank next and
that no excerpt quotes, one per line under "Next ranked files"
(`more_files`: 0 to 40; left out, 10 for a code question and 0 for any
other). Their room is kept from the excerpts' share of the budget, at most
an eighth of it, so the packet still fits `max_chars` and `max_tokens`. The
packet's `more_files` lists the paths.

`code_first`, `query_focus`, `identifier_arm` (each `"auto"`, `true` or
`false`) and `more_files` (0 to 40) are also flags of `graphicle context`
(`--code-first false`, `--query-focus true`, `--identifier-arm auto`,
`--more-files 0`) and switches of `recall_project` over MCP, beside its
published arguments; `graphicle mcp --set code_first=false` (or
`more_files=0`, `query_focus=auto`) fixes one for a server, and every packet
echoes them in `mechanisms.switches`.

A question over 16,000 bytes is shortened, not refused: to the text it
marks with its own tags when that fits, else to its beginning, cut at a line
end, followed by the identifiers and file paths of the text cut (at most
3,000 bytes of them). The packet's `question_shortened` says so:
`{"bytes": ..., "tagged_content": ..., "kept_bytes": ..., "names_appended":
...}`.

`notes_first: true` turns on three changes for a call, which are off by
default (`graphicle context --notes-first`; over MCP, `recall_project` takes
it beside its published arguments, and `graphicle mcp --set
notes_first=true` turns it on for a server):

- A question that names no code (no backtick span, `snake_case` or
  `camelCase` name, `Type::member`, `call()` or code file) takes the first 50
  files of the fused ranking, one passage each. Code files keep their
  places; the notes (Markdown, text, PDF and other documents) among them are
  ordered again among the notes' places: a note whose name or folder matches
  the question's words, whose headings match, or that has a newer date (the
  latest ISO date, up to today, in its path or text) comes before the other
  notes. A question that names code keeps the code ranking.
- A packet quotes one window of a file, and one of files with identical
  bytes; the places freed go to the next files. `include_tests: true`, which
  `--tools all`, `graph` and `memory` send for `recall_project`, keeps 0.1.0's
  windows as ranked whatever `notes_first` says, and so does an explicit
  `origin_quota` (`false`: at most two windows per file).
- Each excerpt of a project file says when its file last changed, in its
  citation: `Source [repository_file]: notes/node.md:75 (changed 2026-10-15
  05:10 UTC)`. The date is that of the last commit that changed the file
  when Git tracks it and the working tree has not changed it, otherwise the
  file's modification time, read in the folder the project was last synced
  from. A note may follow the citation: `Note: may be stale: <file> (defines
  <name>) changed <date>`, when the excerpt names code (a document link, as
  `doc_links` records it, written as code: with `_`, `::`, `.`, `/` or `(`,
  or a capital inside it) whose file changed after the excerpt's file last
  did. The date is the file's; the change may not touch the named
  definition. Excerpts are not compared with one another, and the dates do
  not change their order. `source_age: true` or `false` turns the dates on
  or off by themselves; `--tools all`, `graph` and `memory` answer
  `recall_project` without them.

The packet's `notes_first` says what applied (`off` when the call did not
turn it on), and `source_age` what was dated and marked; each dated source
carries `changed`, `changed_at` and `changed_basis` (`git` or `mtime`).

`identifier_route` answers a question that is an identifier, or names
identifiers and only asks where they are defined or used, from the code
graph instead of the full retrieval: each name's definitions and the places
that refer to it, as `path:line` lines within the call's budget, and one
line with the titles of the reviewed memories linked to those definitions
(none when the call sets `memory_retrieval: false`). The packet has no
excerpts: its `evidence` and `sources` are empty. `graphicle context` and,
over MCP, `recall_project` in the essentials set (what setup gives Claude
Code) take the route unless told otherwise; the HTTP API, `graphicle call
context` and the SDKs take it only when a call sets `identifier_route:
true`, and so do `--tools all`, `graph` and `memory`.

A name is a backtick span that reads as an identifier, a `snake_case` or
`SCREAMING_CASE` word, a camelCase or PascalCase word with a capital inside
it (`parseConfig`, `ParseConfig`), a dotted or `::` path (`os.path.join`,
`Store::open`), or a call `name()`. A name alone takes the route. Other
words may only ask where the names are or what uses them, and one of them
must: `where is Store::open defined`, `who calls parse_config()`,
`references to ParseConfig`, `find the callers of run()`. These keep the
full retrieval:

- a question in plain words, a single plain word (`parser`) included;
- a question that asks for more than where a name is or what uses it, such
  as its content, its members, what it calls or where it is mentioned (`how
  does parse_config() handle a missing file?`, `what is MAX_NAMES?`, `list
  the fields of RecallArgs`, `callees of parse_config`), whose excerpts rank
  the named code already;
- a call with `needs` or `graph_retrieval: false`, a project without a code
  graph, and a question none of whose names the code graph defines in the
  files the call may read (`include`).

`graphicle context --no-identifier-route` keeps the retrieval for one call;
over MCP, `recall_project` takes `identifier_route` beside its published
arguments, and `graphicle mcp --set identifier_route=false` (or `true`)
fixes it for a server. The packet's `route` says which path ran:
`{"path": "identifier", "names": [...], "not_found": [...]}` with each
name's definitions and references under `symbols` and the linked memories
under `linked_memories`, or `{"path": "retrieval", "reason": ...}`, the
reason being `plain_words`, `asks_more`, `not_in_code_graph`,
`no_code_graph`, `needs`, `graph_retrieval_off`, `too_many_names`, `off` or,
for a workspace recall, which keeps the retrieval, `workspace`.

Each packet lists the defaults it applied in `retrieval_defaults`. To change an
option for one call, send the request through `graphicle call`. Setting an
option to `false` turns it off:

```sh
cat > question.json <<'EOF'
{"question": "How do we deploy?", "max_tokens": 6000, "stem": false, "pack_order": "chronological"}
EOF
graphicle call context --arguments question.json
```

Other options include the following:

- `pack_order: "chronological"` presents the excerpts in date order.
- `compact_citations: true` leaves hashes and IDs out of the rendered text.
- `origin_quota` caps the excerpts taken from each origin.
- `query_variants` adds rephrased queries.
- `reading_guidance: true` adds guidance on weighing what users said against
  what assistants suggested.
- `doc_links: true` follows the links between documents and the code they
  name (a Markdown code span, or a connector's inline code, that names one
  definition): an excerpt of a document brings in the definitions it names,
  and an excerpt of code brings in the passages that name its definitions.
  It is off by default. The links are still recorded: each packet counts
  those of its excerpts in `doc_links`, and `graphicle call graph.doc_links`
  lists them. `graphicle mcp --set doc_links=true` turns it on for every
  `recall_project` call of that server ([MCP](mcp.md)). `doc_links: false`
  also keeps documents out of the code-graph part of the ranking.
- `symbol_links: true` follows the links between reviewed memory and the code
  symbols it is anchored to, one step: an excerpt of code brings in the
  current reviewed memories linked to a symbol inside it, and a reviewed
  memory brings in the current code of the symbols it is linked to. It is off
  by default: each packet counts the links it did not follow in
  `symbol_links`. `graphicle mcp --set symbol_links=true` turns it on for
  every `recall_project` call of that server. `symbol_links: false` reads no
  such link.

These need a build with the `local-inference` feature:

- **Dense retrieval in `context`.** A local embedding profile
  (`--local-embedding-profile NAME`) adds a dense arm at weight 0.5.
- **Reranking.** A local cross-encoder (`--local-reranker-profile NAME`)
  reranks the results. It is off by default and not recommended for a project
  that holds one conversation's history. It failed its held-out check there
  and took about 20 s per question on a server CPU.

[crates/graphicle/LOCAL_INFERENCE.md](../crates/graphicle/LOCAL_INFERENCE.md)
describes both.

Answers use the `embedding_model` profile, when one is set, for their dense
arm.

## Limits

Graphicle Core runs on your machine, so its limits are generous and you can
change them. Whoever runs Graphicle sets them: the `limits` object of
`models.json` in the data folder (or of the `--config` file), or an
environment variable, which wins over the file. On a shared server the
operator's file and environment decide; a request through the API or MCP
cannot raise them.

| Limit | Default | Largest value | Setting | Environment variable | Past the limit |
|---|---|---|---|---|---|
| Text files per project | 100,000 | 10,000,000 | `limits.project_files` | `GRAPHICLE_MAX_PROJECT_FILES` | The sync is refused with a message that names the count, the limit, this setting and how to leave paths out |
| Text per project | 1 GiB | 1 TiB | `limits.project_bytes` | `GRAPHICLE_MAX_PROJECT_BYTES` | The same |
| Size of one text file | 8 MiB | 512 MiB | `limits.file_bytes` | `GRAPHICLE_MAX_FILE_BYTES` | The file is left out and listed under `skipped` |
| Structure analysis of one file | 4 MiB | 512 MiB | `limits.analysis_bytes` | `GRAPHICLE_MAX_ANALYSIS_BYTES` | Text only: no symbols, imports or calls. The text stays searchable. Listed under `limited` (`size`) |
| Calls collected from one file | 50,000 | 10,000,000 | `limits.file_calls` | `GRAPHICLE_MAX_FILE_CALLS` | The call list is cut at the limit. Listed under `limited` (`calls`) |
| Syntax nodes read in one file | 2,000,000 | 1,000,000,000 | `limits.file_nodes` | `GRAPHICLE_MAX_FILE_NODES` | The analysis stops at the limit. Listed under `limited` (`nodes`) |
| Declarations and links kept per file, and imports of Python, JavaScript, TypeScript, Rust and Markdown files | 16,000 each | 10,000,000 | `limits.file_symbols` | `GRAPHICLE_MAX_FILE_SYMBOLS` | The list is cut at the limit. Listed under `limited` (`symbols`) |
| One document file (PDF, Office, EPUB, image; HTML that is uploaded or that the Confluence connector brings in, and a folder's HTML file past the text-file size or not UTF-8) | 128 MiB | 4 GiB | `limits.document_bytes` | `GRAPHICLE_MAX_DOCUMENT_BYTES` | A folder sync lists it under `skipped`; an upload is refused |
| Text of one document: extracted from a file, or one connector or uploaded document | 8 MiB | 512 MiB | `limits.document_text_bytes` | `GRAPHICLE_MAX_DOCUMENT_TEXT_BYTES` | A folder sync lists it under `skipped`; a connector sync lists it under `skipped` and goes on; an import or upload is refused with the document's name |
| An Office or EPUB archive, expanded | 512 MiB | 16 GiB | `limits.archive_bytes` | `GRAPHICLE_MAX_ARCHIVE_BYTES` | The document is not converted |
| Entries of an Office or EPUB archive | 40,000 | 10,000,000 | `limits.archive_entries` | `GRAPHICLE_MAX_ARCHIVE_ENTRIES` | The same |
| The documents of one folder sync together | 2 GiB | 1 TiB | `limits.folder_document_bytes` | `GRAPHICLE_MAX_FOLDER_DOCUMENT_BYTES` | The sync is refused with a message that names the limit and this setting |
| Document originals a project keeps, earlier versions included | 2 GiB | 1 TiB | `limits.retained_original_bytes` | `GRAPHICLE_MAX_RETAINED_ORIGINAL_BYTES` | Refused; `storage.prune` removes earlier versions |
| One agent session transcript | 512 MiB | 16 GiB | `limits.transcript_bytes` | `GRAPHICLE_MAX_TRANSCRIPT_BYTES` | The import is refused; capture passes over the file |
| One connector's snapshot | 512 MiB | 64 GiB | `limits.connector_snapshot_bytes` | `GRAPHICLE_MAX_CONNECTOR_SNAPSHOT_BYTES` | The connector sync is refused |
| Documents one connector lists, folders one Drive source walks, comments of one Jira issue | 40,000 | 10,000,000 | `limits.connector_documents` | `GRAPHICLE_MAX_CONNECTOR_DOCUMENTS` | The listing is refused; a Jira issue with more comments is listed under `skipped` |
| Messages of one Slack thread, blocks of one Notion page | 16,000 | 10,000,000 | `limits.connector_items` | `GRAPHICLE_MAX_CONNECTOR_ITEMS` | The thread or page is listed under `skipped` and the connector sync goes on |
| Structure nodes of one Jira document | 400,000 | 100,000,000 | `limits.connector_nodes` | `GRAPHICLE_MAX_CONNECTOR_NODES` | The issue is listed under `skipped` and the connector sync goes on |

```json
{
  "limits": {
    "project_files": 250000,
    "project_bytes": "4GiB",
    "file_calls": 100000,
    "document_text_bytes": "32MiB"
  }
}
```

`graphicle config set limits.project_files 250000` sets one limit in that
file, and checks it first. `graphicle config get limits.project_files` prints
the limit in effect, set or not, and `graphicle config show` lists the main
limits and every one that is set.

A value is a whole number from 1 to the largest value in the table. A size is
a number of bytes, or a number with `KiB`, `MiB`, `GiB` or `TiB`, such as
`2GiB`. A value that is not valid, or an unknown key under `limits`, stops the
command with a message that names the setting and the values it takes.

The source text a project keeps, earlier versions included, is four times the
text per project limit, at least 2 GiB; `storage.prune` removes earlier
versions, and the stored text of documents their provider deleted.

**No single file stops a sync.** A file past a per-file limit is analysed as
far as the limit allows, and its text is still indexed and searchable. A text
file over the size of one text file is left out. A file whose analysis fails
for a reason of its own is skipped by the analysis, with the reason, and its
text is still searchable; a parse that did not finish is tried again by the
next sync. A file that cannot be read, and a document that cannot be
converted, are left out. The result of `sync` lists these files, each with its
path and the reason, under `limited` and `skipped`; the keys appear only when
there are such files. On a terminal, `graphicle sync` shows the first five of
each with the reasons and `graphicle setup` counts them in its summary; when
`graphicle sync` prints JSON, it also prints one line with their count on
standard error.
When you change an analysis limit, raised or lowered, the next sync analyses
again the files that were limited or skipped by analysis, and only those.
Files analysed in full are not analysed again, so a lowered limit applies to
them when they change.

A connector sync works the same way: a document that is past a size limit, or
that cannot be read as text, is listed under `skipped` in the sync's result,
with its reason, and the sync goes on with the next document. `stored_copy`
says what became of the copy from an earlier sync: `kept` (the document was
not readable this time, or the provider failed on it twice), `withheld` (the
provider refuses this document to the connected account) or `removed` (the
provider no longer has it).

**What one question reads.** A question to a project with a passage index
(see [The passage index](#the-passage-index)) ranks every passage of every
file. Without one, and for the options that take the full path, one question
searches and ranks at most 50,000 documents and 40,000 passages of up to 2,600
characters (about 100 MB of text) from a project. A project within these
bounds is searched whole. In a larger project, the question chooses: the
documents that match more of its words are searched first. Before it chooses,
a question still reads the text of every document into memory: a 60,000-file
project used about 1.1 GiB per question when this was measured.
The answer's `coverage` then says `selected_by_question`, and counts the
documents left out. A sync of such a project without a passage index says so
in its result (`question_limits`), and in its readable output or on standard
error. To choose what a question reads,
pass `include` with path prefixes. `graph.query` answers with no nodes and
says `degraded` when the project's property graph would have more than 50,000
nodes or 200,000 edges, as a project of more than 50,000 documents does.

**Uploads.** An upload through the API or MCP (`documents.import`) carries
the document in its request: at most 24 MiB over HTTP and 16 MiB as an MCP or
command-line argument, base64 included, whatever `limits.document_bytes`
says. A larger document can be synced from a folder. The document converter
runs with at most 1 GiB of memory and 30 seconds of processor time per
document. A document that needs more is not converted, and a sync lists it
under `skipped` with the reason.

**Spreadsheets.** A sheet is read when it spans at most 200,000 cells from its
first filled cell to its last, the empty cells between them included: 20,000
rows of 10 columns, for example. Cells that have only a format do not count. A
file may have at most 200 sheets, and the tables of an `.ods` file at most
5,000,000 cells together. These limits have no setting; a spreadsheet past one
of them is not converted.

`graphicle sync` sends a large project in batches. The size of one request (at
most 5,000 manifest entries and 64 MiB of text) is internal and is never a
project limit.

`graphicle sync` respects `.gitignore`, `.git/info/exclude` and `.ignore`
files. The first two cover the files Git does not track: a file Git tracks is
read even when one of them matches it, since Git versions it with the rest (a
repository that ignores its build output `app.js` and tracks `src/app.js`),
and the sync's output counts those files (`tracked_ignored`). A file an
`.ignore` file leaves out stays out, tracked or not. `graphicle config set
sync.tracked_ignored false` (`"sync": {"tracked_ignored": false}` in
`models.json`) leaves tracked files that a pattern matches out too, and the
environment variable `GRAPHICLE_SYNC_TRACKED_IGNORED` (`0` or `1`) overrides
the setting. It skips
`.git`, `node_modules`, `target`, build output, `.env` files, keys and
credential files, symbolic links and binary files other than documents. It
reads PDF, DOCX, PPTX, XLSX, ODF and EPUB documents as their extracted text,
and HTML and other UTF-8 text files as they are on disk, with their own line
numbers (an HTML file past `limits.file_bytes`, or one that is not UTF-8, such
as a Latin-1 or Shift-JIS page, is read as its extracted text, as earlier
versions read every HTML file; an HTML file read as it is counts its markup
toward `limits.project_bytes`). It
also skips Graphicle's own writes: the `<file>.graphicle-bak` backups, Claude
Code's personal `.claude/settings.local.json`, a `.mcp.json` or
`.vscode/mcp.json` holding only Graphicle's entries, and the Graphicle section
of `AGENTS.md` and `CLAUDE.md`, which reads as blank lines. The output of
`sync` counts what it excluded. To make a project smaller, set up a subfolder
(`graphicle setup path/to/subfolder`), or leave untracked paths out in
`.gitignore` or, for your machine only, in `.git/info/exclude` (with
`sync.tracked_ignored` set to `false`, tracked paths too), or any path in an
`.ignore` file.

The code graph has no such limits.

## The passage index

Each sync keeps a passage index of the project's files in the store: the
passages `graphicle context` ranks, with the words, conversation turns and
identifiers in each. A sync reads only the files that changed since the last
one, and drops what it held of files that changed or went away. After each
code graph build, Graphicle also saves the graph and its search index in the
data folder (`gf-cache/<project>/query/`), so a question reads them instead of
rebuilding them from the store, and beside them a query file, which a question
reads in place instead of decoding the whole graph: every node's text once,
to weigh the question's words, then the postings of its own words, the
scoring strings of the nodes those leave and the records of the code it
cites, or for a question that only asks where names are defined or used,
the symbols and references of those names. The query file has checksums
over its header and each page, and the saved graph and the file
relationships end with their length and a checksum. A sync checks the
headers and lengths, and a question checks what it reads: a file found
truncated, malformed or damaged is read around (from the saved graph or
the store, with the same packet), and the next sync writes it again. A
query file that cannot be written (for example on a full disk) is tried
again by syncs after a wait, 10 minutes at first and at most 6 hours, and
at once by `graphicle sync`; one the code graph cannot have (for example
with a node id that is not a string) is not tried again until the code
graph or the program changes. The files of the head set questions read,
and of the one synced before it, are kept.

`graphicle context`, the memory server's `recall_project` and the prompt hook
then look a question up in the index. The ranking is the one the full path
gives over every passage of the project. These read the project the full way
instead: a call with `include`, `metadata`, `where` or `compose`, `stem: false`, a `speaker` list,
`query_variants`, `key_expansion`, `note_keys`, `doc_links: true`,
`symbol_links: true`, `source_age: true`, `notes_first: true`,
`graph_retrieval: true` or a local model profile, and a project with reviewed
memory. So does a project whose index is missing (a store from an earlier
version builds it at its next sync) or lacks more than 2,000 of its current
files.

Words are runs of letters and digits with their accents and vowel signs, in
lower case; an accent counts the same written as one character or as two.
Chinese, Japanese, Thai, Lao, Khmer and Burmese are written without spaces
between words, so each stretch of them is indexed as its overlapping pairs of
characters, and a question is cut the same way. An index built before version
0.1.29 is brought up to date by itself, once, at the next sync or question:
Graphicle reads each file once and indexes again only those the new rules
read differently. Questions are answered meanwhile, by the full path.

`graphicle doctor` says, under Questions, whether the index, the saved graph
and the query file are ready, and `graphicle setup` says so when they are
not. The packet reports what it read in `passage_index`.
`GRAPHICLE_PASSAGE_INDEX=0` makes every question take the full path,
`GRAPHICLE_QUERY_FILE=0` makes it read the whole saved graph instead of the
query file, and `GRAPHICLE_SAVED_GRAPH=0` makes it read the code graph from
the store.

## Freshness

Before `ask`, `context`, `status` and each agent tool call, Graphicle checks
whether the project's folder changed since the last sync. When a few files
changed, it syncs them first; when many changed, it answers at once and says
how many files changed since the last sync. To turn the check off, run
`graphicle config set freshness off`; `graphicle config set freshness auto`
turns it back on (the default). The check applies to projects synced from a
folder. The environment variable `GRAPHICLE_FRESHNESS=auto|off` overrides
the setting for one command or shell.

In JSON output, a sync before the answer, or a stale project, is reported in
the `folder_freshness` field (the `freshness` field is the reviewed memory's).
The stdio server that `graphicle connect` writes checks before each tool
call, and so does the HTTP MCP endpoint of `graphicle serve`: there the sync
runs as the data folder's own session, for callers in its workspace who may
read the project. A sync of a folder whose files did not change converts no
document again: an unchanged PDF, Office file, page or image keeps the text
this version of Graphicle extracted from it.

`graphicle sync --quiet` returns at once when nothing changed. The Git hooks
that `graphicle setup` adds run it in the background after each commit, merge
and checkout. When several commits follow each other while the store is busy,
one of these syncs runs, one waits for it and syncs what all of them changed,
and the others end at once. A sync that is done with the files makes way for
the next one while it still builds the graph or links.

## Background jobs

`graphicle serve` runs the jobs that syncs, connectors and requests queue. To
run some of them in another process, start the server with `--jobs`, or set
`GRAPHICLE_SERVE_JOBS` (the option wins; an unknown value is refused):

| Value | The server runs | `graphicle worker` runs |
| --- | --- | --- |
| `all` (default) | Every job | Nothing is left for it; it may help |
| `no-graph` | Every job but `project` (build a project's code graph) and `link` (link the workspace's imports and documents) | Those two, and it may help with the others |
| `none` | No job, and no connector schedule | Every job and the schedules |

`graphicle worker` works on the same data folder and runs until it is stopped;
`graphicle worker --once` runs one job, and after a `link` job also the one
that came in meanwhile. Beside a server with `--public-origin`, start it with
`GRAPHICLE_HOSTED=1`
([Hosted server](#hosted-server-and-distributed-workers)). `graphicle sync` runs the graph jobs of the project it
syncs whatever the setting says. A `POST …/graph/link` request and the
`graph_link` tool link in the process that answers them.

A server that leaves jobs says so when it starts, and again on standard error
when such a job has been ready for a minute while no process runs one.
[team.md](team.md#many-projects) shows the setup for many projects.

A `link` job holds one project's code graph at a time while it links imports,
and stores each project's result when it has it. While it links documents, the
graphs of the projects whose functions other projects' documents name are open
together. While it runs, an answer can combine projects that are linked already
with projects that are not yet. It links a project again when the project's own
files changed, or when the names exported by a package it imports did.

One `link` job of a workspace runs at a time. A `graphicle sync` alone returns
with its links made. One that comes in while another process links builds its
project's graph and leaves its links to that process, which makes them next;
it returns as soon as that process has shown that it still runs. When the
process was killed, the sync waits 75 seconds for a sign of life and then makes
the links itself. `graphicle sync --wait` always returns
when the project's graph and the workspace's links are done. A `graph_link`
call does not wait for a running job: both link, and neither undoes what the
other linked. `graphicle status` has a line `Links` while the links are not
finished, which names the projects that are behind.

## Terminal output

On a terminal, commands print readable text; in a pipe, they print JSON for
scripts. `--json` asks for JSON on a terminal, and `GRAPHICLE_OUTPUT=text` or
`GRAPHICLE_OUTPUT=json` chooses for every command. `NO_COLOR=1` turns colour
off. `GRAPHICLE_NO_BROWSER=1` makes `graphicle open` print the app's address
instead of starting a browser.

When a newer release is out, a command you run in a terminal ends with a
three-line notice on standard error: the new version, the upgrade command and
the release page. Graphicle asks GitHub for the latest release at most once a
day; a check that has no answer by the time a command ends counts as that
day's check. After a check that fails, or that GitHub refuses or limits, the
next one waits a day, then two days after a second failure in a row, then
four. It prints the notice at most once a day.
`GRAPHICLE_NO_UPDATE_NOTIFIER=1` or `graphicle config set update_notifier false`
turns both off.

## Code graph

| Setting | Effect |
|---|---|
| `.graphicle/` | The graph's output folder in the project. `GRAPHICLE_OUT` sets another one |
| `.graphicleignore` | Paths the graph leaves out, in `.gitignore` syntax. `--no-gitignore` stops `extract` from reading `.gitignore` |
| `.graphicle/.graphicle_build_state.json` | What the last full `update` read when it found nothing to change: the engine build, the settings that change its output, the scanned files' sizes and times, the configuration files above the project, and the files extraction read outside the scan with their sizes and times or their absence (a header that a quoted C, C++ or Objective-C include resolves to in an ignored or pruned folder, a Sphinx `conf.py` above a `.txt` page, a module probed by name above the project, every file a result names as resolved). A full `update`, a `watch` rebuild or a Git hook's full rebuild (after a checkout, merge or rewrite) with none of it changed since stops early, says "No relevant changes", and leaves the outputs as they are. The check compares the scanned files' recorded sizes and times (on Unix also each file's status-change time and inode) and reads none of them. An update that writes a new graph, or in which a file changed while it ran or in the two seconds before it, leaves no record, as does one in which a file failed to extract in a way a retry may pass (a read error, for instance). A file that fails because of its content (a parse error, a size limit, an encoding the extractor refuses) fails the same way every time: it is recorded like the other files, and a change to it takes the full update. A cached extraction is replayed as the full `update` replays it: a header added where an include found none is seen by neither until the including file changes. `--force`, `--precise`, incremental rebuilds (the post-commit hook and `serve --watch`) and a JavaScript workspace in a folder above the project never stop early; an update that extracted a Pascal file anew (not from the cache) or looked up C# view models (both look over the whole project without the ignore rules) leaves no record, and the next one, which replays the cached results, records |
| `.graphicle/history.json` | Every version of every node and edge, written by `update --history` and `history ingest` and read by `graphicle graph history`. An update without `--history` leaves it alone |
| `~/.graphicle-graph/` | Engine settings: custom LLM providers (`providers.json`, managed with `graphicle graph provider add`), the global graph and grammar packs |
| `--backend NAME --model NAME` | The LLM that reads documents, papers and images in a full `extract` (code always goes through the parser). Without `--backend`, the engine takes the first key it finds: `GEMINI_API_KEY` or `GOOGLE_API_KEY`, `MOONSHOT_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `DEEPSEEK_API_KEY`, then Azure OpenAI (`AZURE_OPENAI_API_KEY` with `AZURE_OPENAI_ENDPOINT`) or an Ollama address (`OLLAMA_BASE_URL`). `--code-only` never calls an LLM, and `--dry-run` reports what a full extract would send |
| `--precise` or `GRAPHICLE_PRECISE=1` | Adds precise call resolution to `extract`, `update`, `watch` and `serve --watch` |
| `GRAPHICLE_SCIP` | SCIP index files whose calls `--precise` imports (default `<root>/index.scip`) |
| `--min-evidence LEVEL` or `GRAPHICLE_MIN_EVIDENCE` | Leaves out call edges below `name`, `binding`, `type`, `indexer` or `runtime` |
| `GRAPHICLE_QUERY_SNAPSHOT=0` | Turns off the saved query snapshots that speed up repeated queries |
| `GRAPHICLE_NO_AUTO_REFRESH=1` | Stops the engine from refreshing installed skills that an upgrade left behind |
| `GRAPHICLE_NOW=TIME` | The time `update --history` and `history ingest` record as "when the graph learned this", in ISO 8601, instead of the clock's. A value that is no time is ignored |
| `GRAPHICLE_PROFILE=1` | Prints time and memory per stage of `extract`, `update` and `watch` |
| `GRAPHICLE_PACK_DIGESTS` / `GRAPHICLE_GRAMMAR_UNVERIFIED=1` | In custom builds without static `grammars-extra`, dynamic grammar packs require matching SHA-256 digests compiled in via `GRAPHICLE_PACK_DIGESTS`; unsigned co-located `manifest.json` files are refused unless `GRAPHICLE_GRAMMAR_UNVERIFIED=1` is set |
