# Changelog

Notable changes to Graphicle: the graph engine (`graphicle-graph`), the memory
library (`graphicle-memory`) and the `graphicle` program.

## 0.1.31 - 2027-01-02

Every crate is at 0.1.31, and `graphicle --version` prints
`graphicle 0.1.31 (core)`. The Python and TypeScript SDKs are at 0.1.31 too.
The engine follows Graphify 0.9.137, as 0.1.30 did. The first sync after the
update extracts every file again once (AST cache schema 20), so it takes
longer than usual.

### Fixed

- Rust: a call of a function by a path gets its `calls` edge. `super::f()`,
  `self::f()` and `crate::f()` bind the function of the module they name,
  inline modules such as `mod tests` included. `other_crate::module::f()`, and
  `module::f()` after `use other_crate::module`, bind in the other crate when
  it is part of the same graph. A call that could mean two functions stays
  without an edge, and so do a name reached through `pub use`, a `use` inside
  a function body and a call inside a macro's arguments (#133, reported by
  @KDet).
- Rust: a method called on a trait object, such as `agent.ready()` with
  `agent: &dyn Agent`, gets a `calls` edge to the trait's method, from any
  file, and no longer to the method of the one `impl` in the same file. The
  type is read from a parameter, a `let` or a struct field of the same file,
  behind references, `Box`, `Rc` and `Arc`. Generic parameters, `impl Trait`,
  type aliases and the elements of a collection get no edge this way (#133,
  reported by @KDet).

### Added

- Rust: when calls that name a function by its path could not be linked, the
  answers that list its callers (`get_neighbors`, `explain`, `affected` and
  `callers`) say how many there are and where the first five are, so a short
  list is not taken for a complete one (#133, reported by @KDet).

## 0.1.30 - 2026-12-30

Every crate is at 0.1.30, and `graphicle --version` prints
`graphicle 0.1.30 (core)`. The Python and TypeScript SDKs are at 0.1.30 too.
The engine follows Graphify 0.9.137 (0.1.29 followed 0.9.133) and reports
it. The first sync after the update extracts every file again once (AST
cache schema 19), so it takes longer than usual.

This release hardens the server, the store and the engine. Most of that work,
in the first three parts below, was contributed by @andreimerlescu (#128).

### What you may notice after the update

- Sign in to the web app again after the update, for example with
  `graphicle open`. The browser's cookie now holds a random number in place
  of the workspace's key, and nothing is kept in the page's storage. Signing
  out, 12 hours or a restart of the server ends the session.
- Large PostgreSQL stores: the first start changes the tables and builds new
  indexes, which can take minutes. Stop the servers, workers and syncs of the
  older version before it.
- Redis queues: let the queue run empty, then update and restart the
  coordinator and all its workers together. Requests are signed now and wait
  in one stream for each model profile. A queue's name belongs to one
  workspace.
- A worker beside a server with a public address is started with
  `GRAPHICLE_HOSTED=1`. Both then refuse private and loopback addresses that
  a workspace supplied. The addresses in your own `models.json` keep working.
- `graphicle wiki check` drafts corrections of memories only with
  `--propose`.
- `graphicle extract --postgres` reads the schema of a server on another
  machine over TLS only, unless `GRAPHICLE_DATABASE_ALLOW_PLAINTEXT=1` is set.
- The graph's MCP server does not start on every address of the computer
  (`--host 0.0.0.0` or `::`) without an API key, unless
  `GRAPHICLE_ALLOW_UNAUTHENTICATED_WILDCARD=1` is set.
- `GRAPHICLE_CLAUDE_CLI_ARGS` takes no flag that changes what Claude Code may
  do, what it reads or the form of its answer. The engine's README lists them.
- Audio downloads use the proxy that `HTTPS_PROXY`, `HTTP_PROXY` or
  `ALL_PROXY` names, and no longer one that only the system's settings name.
- Over HTTP, only an owner's key or one that may collect refreshes a changed
  folder before an answer, and on a server with a public address no key does.
  Sync there.
- `--read-only` refuses every command that writes, `sync` and `worker`
  included, and a read-only server runs no background worker.
- A request ends with status 504 after five minutes, or after an hour for
  long work such as a sync, an export or MCP. The work itself goes on. At most
  256 requests run at once. Two variables change these limits.
- A workspace stores at most 256 credentials, and the global graph at most
  500,000 nodes.
- `graphicle graph clone` takes `https://` addresses, no longer `http://`. It
  creates no symbolic links and leaves Git LFS files as pointers.
- Files such as `prod.env` count as secrets and are not read.
- A background job is not tried again when the cost of one of its model calls
  is unknown, for example because its worker stopped in the middle of the
  call. This keeps an answer from being paid for twice; start such a job
  again yourself. After a short outage (a rate limit, a server error, a
  timeout or a lost connection) jobs are tried again as before.
- `graphicle see` names its pictures by step and action (`step-02-01.png`).
- `/v1/workspaces/{w}/repos/{r}/commands` refuses operations that belong to
  the whole workspace. Send those to the workspace's own route.
- Rust files are read once more, so that long grouped `use` declarations are
  complete.

### Added

- `--read-only` opens a PostgreSQL store too, also with a role that may only
  `SELECT` or on a standby server.
- `serve --no-worker` and `sync --no-link`, for several machines that share
  one PostgreSQL store.
- `GRAPHICLE_IGNORE_DB_PROFILES=1` uses the model profiles of the server's own
  configuration only.
- `graphicle uninstall --purge --drop-schema` also removes the store's schema
  from its PostgreSQL server. Without `--drop-schema` the schema stays, and the
  report names it. With `--yes`, neither asks again.
- Deletion receipts say `complete: false` while an outside index still has to
  remove its copy.

### Fixed

- Linking the projects of a workspace holds PostgreSQL's write lock only for
  short steps, so a sync no longer waits for the whole of it.
- The grammars for Erlang, HCL, Kotlin, PHP, Python, R and SQL no longer lose
  memory, read past their input or slow down without bound on damaged files.
- The memory that a long-running server keeps for the names it has read has a
  limit.

### Python and TypeScript SDKs

- A memory filter such as `{"user_id": "alice", "run_id": "*"}` finds the
  memories of any run, as the same condition inside `AND` did; it looked for
  a run named `*`. An id given as an argument stays exact (#130, by
  @leninworld).
- Python: a connector deleted through one `Project` object is looked up again
  by the others of the same client; they went on using the deleted id (#132,
  by @leninworld).

### The graph engine: Graphify 0.9.137

#### New

- Blood files (`.blood`) are read (Graphify 0.9.135 and 0.9.137): functions,
  structs, enums, traits, effects, handlers, modules and the methods of
  `impl` blocks are in the graph, with their calls and the types they name. A
  dotted call into another file is linked only when a single definition fits.
- `graphicle graph update --history` records the rebuilt graph in
  `.graphicle/history.json` (Graphify 0.9.136). `graphicle graph history`
  answers from that record: the graph at a commit or a time, when a node or a
  link came and went, the source lines behind a fact, and an export to
  SQLite. Nothing is recorded without `--history`.
- OCaml files (`.ml` and `.mli`) are read in a scan; earlier releases found
  them but took nothing from them. Modules, functors and the functions inside
  them are in the graph (Graphify 0.9.134), and a qualified call such as `M.f`
  links to the function it names, through `open`, module aliases and nested
  modules.

#### Changed links in the graph

- Python, JavaScript, TypeScript, PHP and Ruby: creating an object links to
  the class's constructor when it has one, and to the class when it has none
  (Graphify 0.9.137). An update keeps this right when a constructor is added
  or removed.
- Graphify 0.9.134's fixes for calls:
  - JavaScript and TypeScript: a bare call such as `fetch()` no longer links
    to a class method of the same name. A call in an unnamed function at the
    top of a file is linked from the file, also when the function comes from
    another file.
  - Ruby: `x.m()` links to the method of the class of `x`, no longer to any
    method of that name in the file. `self.class.m()` links to the class's
    own method.
  - Rust: chained method calls such as `a.b().c()` are linked by the return
    types that the methods declare.
  - Scala: a call on a field, parameter or local value links to the method of
    its type, inherited methods included.
  - Zig: a method call on a value whose type the file states links to that
    type's method.
- Dart: a local variable or a call inside a function body is no longer listed
  as a declaration of the file (Graphify 0.9.134). A typed local still links
  the file to its type.
- JavaScript and TypeScript: an import with a syntax error no longer links to a
  name that its module does not define, as in Graphify.
- PowerShell: `script:Foo` and `Foo` are one function, and `global:Foo` keeps
  a node of its own beside a script's `Foo` (Graphify 0.9.134).

#### Fixed in updates

- An update of one JavaScript or TypeScript file keeps its links into
  unchanged files that share a file name, and links that go through
  `export const A = B`.
- A file's label goes back to its plain name once the other file of that name
  is deleted.
- `cluster-only` and `label` keep external packages that have no link left.
- An update that waited for another one is no longer lost when the next
  update names its own files.

#### Dependencies

- New in the graph engine: `rusqlite`, with SQLite built in, for the export of
  a graph's history, and the Blood grammar for tree-sitter.

With thanks to the Graphify project, whose releases 0.9.134 to 0.9.137 these
changes port.

## 0.1.29 - 2026-12-27

Every crate is at 0.1.29, and `graphicle --version` prints
`graphicle 0.1.29 (core)`. The Python and TypeScript SDKs are at 0.1.29 too.
The engine follows Graphify 0.9.133 (0.1.28 followed 0.9.132) and reports
it. The first sync after the update extracts every file again once (AST
cache schema 18), so it takes longer than usual. Captured sessions of
earlier releases are moved to a new form once, after a backup.

### Security

- This release fixes security faults of every earlier version. Please update
  and restart every running Graphicle. The security notice on the release page
  says who should act first and what else to do.

### What you may notice after the update

- A key set up in the web app or through the API is one saved in Graphicle
  (Connections). The name of an environment variable is accepted in the
  server's own configuration file only, for the address and the variable
  written there. A connector, model, search backend or queue set up by a
  variable's name stops with a message until its key is saved.
- Creating a workspace on a local server takes the owner's key of a workspace
  there. The app sends it by itself; a script sends `owner_of` with the key.
- `graphicle renew-key` replaces a workspace's owner key and lists the other
  keys.
- `review`, `fix`, `sync` and `graph clone` do not start git in a repository
  whose own `.git/config` names programs, other hosts or other files that the
  command would act on. The message names the setting and says where to put it
  if it is yours. A setting that can be left out is left out: configured hooks
  do not run in `fix`, and Git LFS files stay pointers there when the
  repository names a program for downloads.
- Claude Code, OpenCode, Pi, Codex, Muse Code and Google's `gws` are started
  outside the project, so they take no settings from it. Put `gws` settings
  into your environment, not into a project's `.env`.
- Links are followed inside the project only: `sync` leaves out a file behind
  a linked folder, an answer opens a cited file only when it lies in the
  project, setup and the wiki do not write through a link that leads out, and
  an output folder that comes with a project is not used through a link.
- On Windows, a path that a project names on another computer is not opened.
  A project on your own network share works as before.
- Text from files, tools and providers is shown in the terminal without
  control characters.
- Fortran files are preprocessed by Graphicle itself; a C preprocessor is no
  longer started. `#include` lines are not followed.
- Files that nest thousands of levels deep, declare absurd sizes or unpack to
  gigabytes are left out and named, and the others are read. This holds for
  source files, for PDF, Excel and Word files and for project files such as
  `pom.xml` and `pyproject.toml`. Reading one source file takes at most two
  minutes, and one more for each MiB.
- `graphicle sync` names an ignore file it cannot use (a line of more than
  4,096 bytes or 50 `{`, or more than 16 MiB) and leaves its folder out. In the
  project's own folder such a file stops the sync until the line is taken out.
- Names in a question to the graph have a limit of 8,192 bytes; `query_graph`
  takes at most 100 context filters and `affected` at most 100 relations.
- Converting a document takes at most 1 GiB of memory on macOS and Windows
  too. A spreadsheet's sheet is read up to 200,000 cells from its first filled
  one to its last.
- The original file of a document that was forgotten is not stored again by a
  later sync or import. Files that an earlier release stored again are removed
  when this one first opens the store, with a deletion receipt.
- Captured sessions: more written forms of keys and passwords are masked
  (`os.environ["NAME"] = "..."`, `ENV NAME ...`, `mysql -p...`,
  `aws configure set`, SQL's `IDENTIFIED BY`), and ordinary options stay:
  `docker run --name mysql -p 3306:3306` keeps its ports. Tools' and
  assistants' lines are never taken for the user's instructions.
- A copy of the store is made before stored sessions are changed; the program
  says where it is. It keeps the old text, also what you forget later: delete
  it when you no longer need it.
- Requests to a model on your own computer go through no proxy.
- `graph.stats` counts only links to projects the key may read. A revoked
  key's waiting link job goes on under the owner's key.
- On a server with a public address, the folder of a local model is one that
  the server's configuration file names.
- The recipe for Caddy turns its administration port off. Restart Caddy after
  a change to its file.

### Added

- Python SDK: `Memory.context` returns one text ready for a model: the
  excerpts and, before them, the user's standing instructions,
  contradictions and an outline. `append` and `add(extend=True)` let a
  stored session grow, `expiration_date` lets one expire, and filters take
  operators (`eq`, `in`, `gt`, `contains`, `AND`, `OR`, `NOT` and more),
  applied before ranking.
- TypeScript SDK: a `Memory` class with the Python SDK's rules, results and
  ids, so both can share a store. The client runs on Node 18.
- `context` and answers take `where` (conditions on a document's metadata,
  applied before ranking), `compose` (standing instructions, contradicting
  statements and an outline inside the same budget) and `untrusted` (a cap
  on the share that untrusted sources may fill). All are off by default.
  `exclude` leaves up to 1,000 named sources out.
- `sessions import` reads Cursor and OpenCode, and compressed Codex
  sessions. `graphicle connect cursor --hooks` stores Cursor conversations
  after each answer. It is opt-in and follows Cursor's published hooks
  reference; it has not been tried in the Cursor app yet, so please report a
  conversation that is missing.
- `graphicle mcp --work-state` also offers `store_conversation` and
  `delete_conversation`. To-do items have an id, and `close_task_id` closes
  one.
- `session.commits` finds the captured session behind a commit, and
  `learning.relink` drafts the new link when a cited symbol was renamed.
- A reviewed memory whose file was deleted can be confirmed or refreshed.
- Opt-in: three `session_memory` settings that show reviewed decisions in
  prompts, after a compaction and before edits; `prompt_rules: "v2"`; and
  `question_dates` and `dates`, which read written days, weekdays, quarters,
  "since" and "before" in a question (English only).

### Changed

- Session capture stores only what a person typed, with its answer: no
  compaction summaries, interrupt notices, client command output or raw API
  rows. A forked session's copy of its parent is stored once, and turns have
  lasting ids. Turns of earlier releases move to them after a backup, with
  the memories that cite them. The backup keeps the old text until you
  delete it.
- Text sent to a model no longer carries credentials that can be recognised
  (tokens, keys, passwords in configuration, cookies). This is a best
  effort. An answer that quotes such a line is refused, and `fix` does not
  write the marker into a file.
- Captured sessions also mask bare tokens of more vendors, webhook URLs and
  cookies. Stored turns are cleaned once.
- `sessions forget` also forgets the session's turns in sessions forked from
  it, and removes vectors from a shared embedding cache.
- Slack documents name their authors and link to the message; joins and
  leaves make no document. Confluence links open the page.
- Reading one stored session no longer loads the whole project; adding and
  listing sessions are faster in large stores.
- Unchanged GitHub, Drive, Jira, Confluence and Notion items are not
  downloaded again.
- Graphify 0.9.133's resolver fixes:
  - Java: `new Outer.Inner()` binds the constructor of the type it names,
    and a call on a package-qualified enum constant (`pkg.Status.OK.log()`)
    binds the enum's method.
  - Kotlin: `super.method()` follows the base chain; a call on an object of
    the same file binds through that object; a call on a call's result no
    longer binds to an unrelated anonymous object; and a function parameter
    named like a method hides it where the call could mean the parameter.
  - Rust: methods called on a struct literal (`Foo {}.bar()`) and on a
    factory call (`Foo::new().bar()`, `make_foo().bar()`).
  - C#: calls in field, property and event initializers belong to the type,
    a lambda's parameter hides a field only inside the lambda, and `this.x`
    is always the field.
  - Python: `from pkg import mod` reaches the submodule; a parameter or
    local named like an imported module or class is no longer taken for it;
    an annotation naming a type of an external module no longer points at a
    project class of that name.
  - TypeScript and JavaScript: calls through `export * as ns`, base classes
    and interfaces written `ns.Base`, and capitalized `this` fields.
  - Objective-C: dot syntax links a getter only when the receiver is known
    to be of the class, and a property read and a message to one getter are
    two relations.
  - Pascal: the text fallback reads one-line, forward and class-reference
    declarations, nested types and types of the implementation section, and
    ignores what strings contain.
- Graphify 0.9.133's fixes for updates: Java and Kotlin supertypes, Python
  uses and TypeScript factory receivers resolve against unchanged files. An
  update reads again the callers and importers of an edited Java file, the
  importers of a Java file that was missing, the SQL files that reference a
  deleted table, and Kotlin callers whose callback type changes. A changed
  JS/TS configuration or lock file resolves again only the repository around
  it when nothing outside depends on it, and a data file that never parses no
  longer makes every extract resolve all JS/TS files again.
- In an update, a Java or Kotlin call inherited through an interface of an
  unchanged file, and a Rust associated or factory call into an unchanged
  file, resolve as in a full build.

### Fixed

- The `graphicle` program read 14 languages (among them Python, C++, C#,
  Kotlin, PHP and Swift) with another version of their grammar than the one
  the graph engine is tested with. It now reads all of them with the
  engine's own. A Python docstring has a node of its own again.
- One unreadable, missing or refused document no longer stops a connector's
  sync, and is not taken for deleted. Rate limits that Google Drive and
  GitHub send as 403 no longer withhold a source, GitHub issue lists of any
  length sync, and a failed scheduled sync goes on after the wait the
  provider reports.
- Questions in Chinese, Japanese, Thai, Lao, Khmer and Burmese find passages
  by their words and not only by whole clauses.
- A claim that supersedes another no longer ends it before it began or moves
  its end; `claim.history` reports intervals stored wrong earlier.
- An observer reply without a usable note is asked again instead of counting
  as an observation, and automatic observation goes on with the sessions
  that an import left over.
- Python SDK: a text update keeps the session's date and speaker, results
  carry the day of the conversation, a session keeps its own day in every
  time zone, and a memory prompt marks stored text as data.
- Python SDK: `wait`, `answer` and `observe` with `timeout=0` check the job
  once; they raised `TimeoutError` even for a finished job. An interrupted
  response raises `GraphicleError`. `sources` starts over once when the list
  changes between its pages. An import in several requests checks every id
  and number before it sends the first. Metadata keys that JSON would make
  equal are refused. Threads that share a `Client` create a connector once.
  A session time may have any number of decimal places on Python 3.10.
- TypeScript SDK: an error whose body breaks off keeps its status and retry
  delay.
- Git hooks are installed in a folder whose name ends in a space.
- PDF pages without readable characters are left out and listed. A new sync
  no longer fails on originals that are already stored.
- Stored answers to prompts that were private in full are removed once,
  after a backup, and `storage.prune` erases the text of documents deleted
  at their provider.
- A question about calls finds every call, also those into other projects.
- Python and TypeScript SDKs: when an older SDK edited only one of two stored
  copies of a session, `Memory.context` and writes also take the copy whose
  text changed last, as the other reads do since 0.1.28 (#113). A search over
  such sessions returns as many results as were asked for, and no passage
  twice.
- Python SDK: `Memory.get_all` gives sessions in the order of their ids also
  when a project has two session connectors, so `top_k` no longer leaves out a
  smaller id (#115, by @leninworld; #114, reported by @Pybsama).
- Linking a project with many files takes time in proportion to its code
  graph, not to files times symbols.
- A checkout made by GitHub Actions (actions/checkout v6 and later) keeps
  git: before, the token file it names in `.git/config` made Graphicle leave
  out the rules of `.git/info/exclude`, the freshness check and the commit.
- A file with thousands of calls of one function no longer takes much longer
  than its size explains.
- Status and answers no longer keep saying that something may not reflect the
  latest sources because of passages an edit moved or removed. The next sync
  that changes a project clears the markers left before.
- Web app: an error in a form is shown in the form, a server that is away is
  named as such, and somebody who may read no project is told whom to ask.
- macOS: the graph server over HTTP (`graphicle graph serve --transport http`)
  waits for a request that arrives in parts. Before, it could answer such a
  request with 400 and cut off a long answer.
- The server image (`deploy/Dockerfile`) can be built again.

### Workspaces with many projects

- Linking stores each project's links on its own, goes on where it stopped,
  and links again only the projects that import what changed. In a test with
  45 projects of 16,000 symbols whose documents name each other's functions,
  a link that had not finished after 40 minutes takes about two.
- Linking documents no longer reads every project's names for each name.
- `graphicle serve --jobs no-graph` leaves building and linking code graphs
  to `graphicle worker` or `graphicle sync`; `graphicle sync --wait` returns
  when the links are done; `graphicle status` says when they are not.
- `graphicle sync` waits up to five minutes while another process writes the
  store, instead of failing after 10 seconds, and several commits in a row
  leave one waiting sync, which syncs the last commit.
- A sync back to earlier files links the workspace again.
- One process links a workspace at a time. A sync that comes in meanwhile
  builds its project's graph and leaves its links to that process, instead of
  doing the whole linking a second time.
- Links between projects are no longer lost or left out of date when a
  project comes in, moves on or goes back to earlier files while linking runs,
  and unresolved imports are updated when only their reason, candidates or
  number changed.
- Removing a project from a large store no longer reads whole tables for each
  removed row; on PostgreSQL it could time out.
- Good to know: an existing store builds the new indexes once when it is
  opened. The first link after the update links every project and takes about
  a tenth longer than before. While a link runs, an answer can combine
  projects that are linked already with projects that are not yet. The memory
  of a link falls when documents name functions of their own project, and
  stays as before when they name functions of many others.

## 0.1.28 - 2026-12-24

Every crate is at 0.1.28, and `graphicle --version` prints
`graphicle 0.1.28 (core)`. The Python and TypeScript SDKs are at 0.1.28 too.
The engine follows Graphify 0.9.132 (0.1.27 followed 0.9.128) and reports
it. Each file is extracted again once: the extraction output changed (AST
cache schema 16).

### Added

- The HTML graph view can group communities whose labels share a first
  word under one heading with its own show/hide box, from Graphify.
- A file that lost symbols to a syntax error records it on its file node
  (`partial_extraction`), and `def` and `outline` say so when an answer
  touches it, from Graphify.
- A Markdown wikilink with a declared predicate (`is_a:: [[Note]]`) keeps
  it on the page's reference edge (`declared_predicates`), from Graphify.
- Arduino sketches (`.ino`) are extracted as C++, from Graphify.
- Markdown image embeds (`![alt](diagram.png)`) cite the image file and the
  nodes extracted from it, from Graphify.

### Changed

- The `openai` backend and pull request triage default to `gpt-6-luna`
  instead of `gpt-4.1-mini`, which OpenAI shuts down on 14 January 2027. The
  request turns the model's reasoning off on OpenAI's own host and for
  gateway names such as `openai/gpt-6-luna`; a model or setting you
  configured is kept (#107, by @leninworld).
- Python SDK: `import_documents` raises `ValueError` before it sends
  anything when one call holds a document id twice. Before, a duplicate in
  another batch replaced the first document, and one in the same batch came
  back as a `GraphicleError` with status 400 (#106, by @leninworld; #105,
  reported by @Pybsama).
- Python SDK: `Memory.delete_all` with an `agent_id` or `run_id` and no
  `user_id` forgets every session stored with that id, whoever owns it.
  Before, it looked only at sessions stored without a user and reported
  success with nothing deleted.
- Graphify 0.9.132's resolver fixes: Go calls on composite literals and on
  receivers a factory call returns, method values stored in handler
  tables, and an exported `Service` kept apart from an unexported
  `service`; Kotlin overloads each with their own node and calls picking
  the overload their arguments fit, calls on enum constants, calls from
  local functions, typealias references and files using explicit backing
  fields; PHP nullsafe `?->` calls, receivers typed by their own scope, no
  more same-file fallback for member calls, and `self::`, `static::`,
  `parent::` and `$this` inside closures; Python re-exports a later
  binding replaces, names a function binds itself, and `pkg.mod.f()` after
  `import pkg.mod`; Rust associated functions across files; TypeScript and
  JavaScript `super.m()`, inherited `this.m()` and `new X().m()`.
- `tests NAME` counts calls to a type's members, `god_nodes` leaves out
  document, paper and image nodes, and a query naming a compound
  identifier in words (`selection report`) seeds it, from Graphify.
- Graphify's resolver fixes for Python, TypeScript, Java, Kotlin, C#, Go,
  C, C++, Objective-C and SQL. Among them: Java method references,
  package-qualified static calls, calls on enum constants and calls in
  field initializers and initializer blocks; Kotlin function references,
  `!x.m()` receivers, bare superclasses and chains through a factory call;
  C# twin checkouts (a repository and its worktree) binding each type to
  the copy in the referrer's own checkout; Objective-C messages matched by
  receiver, selector and arity, and headers holding only Foundation enums;
  C++ namespace-qualified calls across files and calls in constructor
  initializer lists; Python package re-exports, constructor receivers and
  repeated call sites kept as one edge with every site.
- A mutual call between two functions keeps the dropped direction as
  evidence on the kept edge, and `callers`, `callees`, `chain` and paths
  read it, from Graphify.
- A class name given to a lookup by name resolves to the class, not also
  to its same-named Java or C# constructor, from Graphify.
- Lookup commands, from Graphify: `callers --depth` follows each caller
  once, `chain` closes a recursive start, `importers` and `outline` match
  module and file names more exactly.

### Fixed

- `fix` works in a repository whose folder ends in a space, or whose project
  folder starts with one (#104, by @leninworld).
- Python SDK: concurrent first calls to `Memory.add` create one session
  connector, so the same session is no longer stored twice, on one `Memory`
  object (#109, by @leninworld) and across objects and processes
  (`connector.add` takes `reuse`). `delete`, `update` and a repeated `add`
  reach every copy an earlier version stored, and every read of `Memory`
  shows such a session once (#108, reported by @Pybsama). When an older SDK
  edited only one of two copies, these reads answer from the copy whose text
  changed last, and `search` no longer returns the outdated text (#113,
  reported by @Pybsama).
- Graph engine: `update` and `watch` keep the node of a Go type that shares
  its name with its file (`data.go`, `Data`), and link Java annotations and
  C# enum members declared in unchanged files as a full build does.
- Graph engine: calls to Lombok getters of fields of every type, to the
  Swift method spelled exactly like the call, to explicit C# interface
  implementations and to a component declared in the same function (JSX)
  are linked.
- Graph engine: a long Python function with many calls is read in linear
  time, and a function under a second `@overload` group keeps its own line.
- Graph engine: a function that calls one method of another file thousands of
  times is linked in seconds.
- Security: one crafted request of a few kilobytes, without a credential,
  could stop a running service, because its JSON got past the parser's
  nesting limit and used up the stack (RUSTSEC-2026-0650). `serde_json` is
  updated from 1.0.151 to 1.0.157, which also fixes RUSTSEC-2026-0649 and
  RUSTSEC-2026-0659. Update any service that others can reach.
- Security, graph engine: a private key or token that the edge of an excerpt
  cuts in two is masked before the text goes to an LLM backend, a long
  document on one line is checked like any other, and the error of a failed
  download no longer repeats its URL.
- `update` and `watch` match a full build when a Go file adds or drops a
  declaration its package's other files use, and when a Python package's
  `__init__.py` changes what it exports, from Graphify.
- A Markdown heading inside an HTML comment is no heading, in the graph
  and for `section`, from Graphify.
- Security, from Graphify: text sent to an LLM backend has secrets redacted
  first; `clone` accepts only a GitHub repository URL and keeps the clone
  inside its folder; URL checks no longer repeat the URL or its
  credentials in an error, and a host with a trailing dot is normalised
  before it is checked.
- The MCP resource reader reports a missing graph instead of failing, and
  `query_graph`, `affected`, `god_nodes` and `get_pr_impact` reject
  malformed arguments with a clear error; on the command line, `affected`,
  `god-nodes` and `cycles` reject a missing flag value or a depth below 1,
  from Graphify.
- `exclude_hubs_percentile` outside 0 to 100 is an error, from Graphify.
- Removing a repository from a global graph also removes its nodes from
  the remaining hyperedges, and pruning excluded files does the same, from
  Graphify.
- The wiki tolerates nodes and communities without a label, and the report
  lists a bridge node's neighbouring communities in order, from Graphify.
- Call-flow diagrams accept up to 250,000 characters of Mermaid text, from
  Graphify.
- LLM-extracted edges are not marked as extracted from the syntax tree,
  and rationale stubs are dropped, from Graphify.

## 0.1.27 - 2026-12-19

Every crate is at 0.1.27, and `graphicle --version` prints
`graphicle 0.1.27 (core)`. The Python and TypeScript SDKs are at 0.1.27 too.
This release collects fixes from contributors.

### Fixed

- Memory: Rust imports resolve in more crate layouts: a crate below a
  top-level `src/` folder (as `src/tools/<crate>`) finds its build script's
  and integration tests' modules, a build script is the crate root only of
  the files its own `mod` items reach (no more edges from `tests/` or
  `examples/` helpers to `build.rs`, and in a crate with `lib.rs` and
  `build.rs` in one folder each file resolves against its own root), and a
  test, example or bench target reaches only modules it declares (#90, by
  @Pybsama).
- Python SDK: the numeric spellings of a loopback address, such as `127.1`,
  `0x7f.0.0.1`, `0177.0.0.1` or `2130706433`, are accepted as plain-http
  origins and skip the proxy, as `127.0.0.1` does; spellings that point
  elsewhere are still refused (#92, by @leninworld).
- Python SDK: `Tools.call` raises `TypeError` for `arguments` that are not a
  mapping, such as `[]`, `""`, `0` or a list of pairs; before, a falsy value
  ran the tool with no arguments and a list of pairs was turned into an
  object (#94, by @leninworld).
- `connect`, `setup` and `disconnect` refuse a JSON config with an unclosed
  `/*` comment and say where it starts, edit a file that begins with a byte
  order mark and keep the mark, and no longer drop comments when they add
  an entry to an empty object or remove Graphicle's entry; where removing
  the entry would take a comment with it, the file is left for editing by
  hand (#95, by @Pybsama).
- `install.sh` refuses a malformed `--version`, such as `1.2x.3` or
  `1.2.3/extra`, before it downloads anything; release and pre-release
  versions such as `0.1.26` and `0.1.0-rc.1` install as before (#97, by
  @leninworld).
- Python SDK: `Project.answer` checks `timeout` before it starts the answer
  job, so an invalid value no longer leaves a job running (#99, by
  @leninworld).
- Python SDK: `Project.observe` checks `timeout` before it starts its first
  `observer_notes` job too.
- `doctor` finds Graphicle's Git hooks when `core.hooksPath` starts or ends
  with a space; it looked in the folder without the space and reported no
  hooks (#101, by @leninworld).
- TypeScript SDK: `register(key)` without a name sends the key cut to 150
  UTF-8 bytes as the name, as the Python client does; a key longer than 150
  bytes was refused with HTTP 400, also for a project that exists (#102,
  reported by @Pybsama).

## 0.1.26 - 2026-12-16

Every crate is at 0.1.26, and `graphicle --version` prints
`graphicle 0.1.26 (core)`. The Python and TypeScript SDKs are at 0.1.26 too.
This release collects fixes from contributors. The memory library's analysis of
repository files changed, so each repository's files are analysed again once
(see After upgrading).

### Changed

- The deployment recipe's `compose.yaml` passes `GRAPHICLE_DATABASE_URL`
  and `GRAPHICLE_DATABASE_POOL` into the container (empty, the SQLite store
  stays), and `deploy/README.md` describes a managed PostgreSQL service as
  the store (#77, by @pdonohoe02).

### Fixed

- Python SDK: `LocalServer` checks `port`, `startup_timeout`, `stop_timeout`,
  `timeout` and `serve_args` when it is created and again before it starts,
  and a start that fails or is interrupted stops the server process;
  `stop()` clears `url` and `client`. `None` timeouts, which meant no
  limit, now raise `ValueError` (#76, by @Pybsama).
- Memory: in structured documents an inline span written with three
  backticks on its own line no longer opens a code fence, section IDs stay
  within 200 bytes for long headings, and a delta operation with an invalid
  `level`, `new_id` or heading is skipped on its own instead of being
  coerced or failing the whole batch (#78, by @Pybsama).
- A read-only `sync` or `sync --quiet` no longer creates a freshness lock
  file in the data folder before it is refused (#80, by @leninworld).
- `review` keeps the path of a binary or mode-only change whose quoted
  file name has an escaped quote (#82, by @leninworld).
- An invalid `--max-cost` says `--max-cost must be a positive number of US
  dollars` when the command line is read, as at run time (#84, by
  @leninworld).
- Memory: Rust imports resolve against the crate they belong to: workspace
  members, `self` and `super` paths (inside inline modules such as
  `mod tests` too), Rust 2018 submodule files, build scripts, and crates
  with both `lib.rs` and `main.rs`; a path starting with `::` stays
  external. `tsconfig.json` and `jsconfig.json` accept a byte order mark,
  `tsconfig.json` wins over a `jsconfig.json` in the same folder, `paths`
  targets are normalised, and an unterminated `/*` comment is refused
  (#83, by @Pybsama).
- `sessions import --limit` outside 1 to 100000 is refused when the command
  line is read; before, 0 was read as 1 and larger values as 100000 without
  a message (#86, by @leninworld).
- `fix` reports the files it changed by their real names; a name with
  non-ASCII characters, a tab, a newline or a quote was listed in git's
  quoted form (#88, by @leninworld).
- `connect codex` and `disconnect` read Codex's `config.toml` more exactly:
  a quoted server name holding `]` (as `connect` itself writes one), lines
  inside a multi-line string or array that look like `mcp_servers` or
  `command =`, dotted keys such as `command.extra`, and a multi-line string
  ending in one or two quotes no longer hide a server, change its command
  or arguments, or block `connect` (#89, by @Pybsama).

### After upgrading

- The next sync of each repository analyses its files again once: the
  memory library's analysis output changed (Rust imports, #83).

## 0.1.25 - 2026-12-11

Every crate is at 0.1.25, and `graphicle --version` prints
`graphicle 0.1.25 (core)`. The Python and TypeScript SDKs are at 0.1.25 too.
The engine follows Graphify 0.9.128 (0.1.24 followed 0.9.103, with parts of
0.9.104 to 0.9.120) and reports it. Each file is extracted again once: the
extraction output changed (AST cache schema 14).

### Added

- Lookup commands, from Graphify: `def`, `callers`, `callees`, `chain`,
  `importers`, `tests` and `outline` answer a structural question with
  one `file:line` per line, read from the graph. `callers` also scans
  the project's source files of the target's language family and lists
  call lines the graph has no edge for. The scan runs inside Graphicle
  (Graphify runs `rg`), stays inside the project folder, follows no
  link and skips ignored, hidden, sensitive, binary and very large
  files; printed source lines have secrets redacted.
- Shopify themes, from Graphify: `.liquid` files, theme JSON templates
  and section groups, and the theme's `.css` files are extracted inside
  a theme folder (one holding `layout/theme.liquid`). Snippets, sections,
  blocks, assets, locale keys, settings, metafields, custom elements and
  CSS classes are linked, so `affected` lists what uses a snippet or
  section. A target outside the theme folder, through a link included,
  gets no edge, and no file outside the theme folder is read. Graphify
  finds the theme folder above a subfolder being extracted; Graphicle
  does too inside a repository, up to the repository's root, and outside
  one stops at the folder being extracted. A folder above the repository
  is never taken for the theme folder, whether these folders are named
  through links or not. Two extractions running at the same time in one
  process each keep their own bound. When a folder and a repository
  inside it are scanned at once, files in the repository are bounded by
  the repository, and a file that cannot itself be resolved, such as a
  link loop, is bounded as any other file in its folder.
- A Canvas page for large graphs, from Graphify: when the node limit is
  raised (`export html --node-limit` or `GRAPHICLE_VIZ_NODE_LIMIT`) and a
  graph has more than 5,000 nodes, `graph.html` is drawn on a canvas with a
  layout computed ahead of time, instead of the browser-side simulation. The
  page loads nothing from the network. Every hyperedge it carries is drawn,
  one with two members as a band.
- `graph.html` has a Hulls checkbox, from Graphify. Hulls start hidden
  from 500 hyperedges on; `--no-hulls` on `export html`, `cluster-only`
  and `label`, or `viz_hulls` in `.graphiclerc`, starts them hidden.
- `section "<heading>"` and the MCP tool `get_section` print the text a
  Markdown heading opens, read from the current file inside the project
  root (from Graphify). A file over 10 MiB, a named pipe or a link at the
  file itself is not read.
- `cycles` and the MCP tool `import_cycles` list file-level import
  cycles, shortest first (from Graphify).
- `query --no-tests` and `query --exclude REGEX` leave out test files or
  matching paths before the search (from Graphify).
- Bash, from Graphify: `source "$ROOT/lib.sh"` resolves when a script
  that loads this one sets `ROOT`, loads are followed in the order they
  run, calls reach functions of sibling scripts loaded by the same
  entry script, and common script-folder idioms resolve. The `run`
  steps of GitHub Actions workflows and composite actions are read as
  Bash. Every path stays inside the scanned folder.
- Install: the MiniMax Code platform, from Graphify; the Claude section
  now goes to the file Claude Code reads (an existing `CLAUDE.md`, else
  an existing `AGENTS.md`, else a new `CLAUDE.md`).
- `GRAPHICLE_CLAUDE_CLI_ARGS` passes extra arguments to the Claude CLI
  for semantic extraction (from Graphify).
- Smarty `.tpl` files are documents (from Graphify).

### Changed

- A file whose syntax tree nests deeper than 800 levels (hundreds of
  nested brackets, closures or blocks, as generated or hostile input
  has) is skipped with a warning and listed as a failed source, instead
  of being walked by the extractors, which could exhaust the stack and
  end the run. The same
  limit applies to YAML files, XML project files and Maven POMs
  (counting the elements a POM's own entities expand to), and to the
  `--precise` JavaScript and TypeScript pass, which also leaves out a
  file that leaves that many brackets, tags or operators unfinished.
  Files nested less deeply are extracted in every kind of run,
  `serve --watch` included.
  Graphify skips such a file when it exceeds Python's recursion limit,
  which allows deeper files.
- The engine reports Graphify 0.9.128 (`graph.info`, and the version
  `graph.json` records).
- JavaScript and TypeScript lock files (`package-lock.json`,
  `pnpm-lock.yaml`, `yarn.lock`) are tracked, from Graphify: when one
  changes, the next incremental run re-extracts code with fresh
  resolution. They are not added to the graph.
- Nested types carry their enclosing type in their ids in every
  language but Ruby, so two nested types of the same name no longer
  share a node (from Graphify). Their ids differ from earlier releases.
- The SVG legend is ordered by the text of the community id, and a node
  without a label shows its id (from Graphify). The community sidebar of
  `graph.html` remembers the order it was sorted into.
- Cypher export sets each node's and edge's source file and location,
  and keeps parallel call sites as separate relationships
  (`graphicle_parallel_index`), from Graphify.
- MCP tools read a null argument as its default and answer a malformed
  number with a structured error; integer strings are accepted
  (from Graphify).
- Query, path and explain budget notices no longer suggest a call
  filter, which document graphs have no edges for (from Graphify).

### Fixed

- Language resolution, from Graphify: C++ member calls through typed
  chains, aliases, inherited members, templates, conditional
  initializers, forward declarations, `std::` and namespace-alias
  qualified types; C# extension methods, qualified receivers and nested
  type names; TypeScript typed and optional property paths, object
  alias methods, `.d.ts` imports, tagged templates, local callables and
  factory methods, scoped and local aliases, destructured methods,
  indexed-access properties and generic parameters; JavaScript
  `require()` outside a declaration; Python import-bound calls,
  enclosing-scope shadowing, PEP 695 parameters and `@overload`;
  Rust module-path imports and generic parameters; Go vendored packages,
  imported types and `func _()`; Java interface dispatch; VB.NET calls
  across files; Dart generic parameters; Swift switch cases; COBOL
  copybook `PERFORM`s; Markdown cited files; stylesheet imports kept
  apart from same-named code.
- Incremental runs (`extract` and `update`), from Graphify: importers of
  deleted, added, shadowing or changed barrel files are re-extracted,
  `import()` placeholders, salted ids and definitions are kept, C++
  include lines and Go embeds reach the resolver, and a frontmatter
  change to a Markdown file is no longer served from the cache.
- A run on a system that refuses to start more threads goes on with the
  threads it has, or on its own thread, instead of stopping with a
  panic; the program reports the error if it cannot start its own. A
  library caller on a smaller stack gets an error from extraction when
  no thread with the larger stack can be started, instead of the files
  being extracted on its own stack.
- `serve --watch`: a live update or background rebuild that fails with
  an internal error is reported and retried like any failed rebuild;
  live rebuilds no longer stop after one.
- Two extractions running at the same time in one process (library
  callers, a resident server) no longer serve each other file contents
  read before an edit. This is a Graphicle fix; Graphify has no such
  shared cache.
- Malformed graph data (null or non-string ids, labels, source files,
  scores and edge weights) no longer stops reports, exports, analysis,
  the SVG layout or the MCP tools (from Graphify).
- TypeScript SDK: the project helpers check `args` before sending the
  request; passing `null` as `args` now throws `TypeError` (`undefined`
  still works) (#70, by @Pybsama).
- Python SDK, `Memory`: metadata filters match exactly (a `None` filter
  matches only a stored null, and `True`/`1` and `False`/`0` no longer
  match each other), metadata is checked before any request is sent
  (`NaN` and `Infinity` are rejected), and `context_options` accepts
  `max_tokens` (#71, by @Pybsama).
- Python SDK: `Tools.resolve` reads a blank argument string as no
  arguments and rejects a falsy value that is not an object, instead of
  reading it as no arguments (#66, by @Pybsama).
- `--bytes-per-token` outside 1 to 16 and `--prefix-share` outside 0.1
  to 1 are refused, `NaN` and infinities included (#69, by
  @leninworld).
- Read-only mode: model calls no longer write the spend log or the pack
  calibration, and a profile with `max_cost_per_day` is refused before
  sending, since its day cap needs the log (#68, by @leninworld).
- Python SDK: `Client` checks `timeout` before any request is sent (a
  finite number above zero; `timeout=None`, which used to mean no limit,
  now raises `ValueError`), and a split `import_documents` checks
  `deleted_ids` first and sends them once, with the last batch (#72, by
  @Pybsama).
- `--max-cost` (`see`, `wiki build`, `wiki update`, `wiki check`,
  `wiki hook`) refuses `NaN`, infinities, zero and negative values when
  the command line is read, dry runs included (#73, by @leninworld).
- Memory: a question's time period no longer stops at the first match it
  rejects ("500 days ago", "past 0 days", an impossible date); the later
  phrases are still tried (#74, by @Pybsama).
- An empty `HOME` counts as unset on macOS and Linux, so user-level paths
  no longer resolve inside the current folder (#75, by @leninworld).
- Windows: the `callers` source scan applies `.gitignore`,
  `.git/info/exclude` and `.graphicleignore`; it listed call lines from
  ignored files.
- Windows, library callers: a C or C++ `#include "x.h"` (and an
  Objective-C `#import "x.h"`) resolves when the including file's path is
  written with `\` or as `\\?\C:\...`, so declarations and their
  out-of-line definitions are joined as with `/` paths. The `graphicle`
  program was not affected.
- Windows, library callers: `extract::assemble` accepts a root spelled
  as `std::fs::canonicalize` returns it (`\\?\C:\...`), so file ids stay
  relative to the root, and `detect::save_manifest` matches a file list
  spelled that way, so rows of scanned files are kept. The `graphicle`
  program was not affected.

### After upgrading

- The first run re-extracts every file once: the extraction output
  changed (AST cache schema 14).

## 0.1.24 - 2026-12-08

Every crate is at 0.1.24, and `graphicle --version` prints
`graphicle 0.1.24 (core)`. The Python and TypeScript SDKs are at 0.1.24 too.
This release adds private memory per key (memory namespaces, #45). The first
time 0.1.24 opens a data folder it upgrades the store to format 2, which
earlier releases refuse to open: take a backup first if you may need to go
back (see After upgrading).

### Added

- Private memory per key. The owner can give a key a `memory_namespace`
  (and `self_review`) when making it. Such a key reads the shared project as
  before, and reads and writes only its namespace's memory: memories and
  their revisions, work state, claims, entities, events, jobs, embeddings,
  cached query vectors and cached model results. It never sees shared memory
  or another namespace's, through any tool or cache, and another namespace's
  memory id gets the answer an unknown id gets. Everything else works as for
  any key: dense retrieval, cached query vectors, Qdrant, observer notes and
  the MCP tools and their descriptions, and its replies have the same fields
  as a key without a namespace, `freshness` included (it counts only the
  stale memory, answers and keys of the caller's scope). Keys without a
  namespace are unchanged. Only the owner makes a key with a memory
  namespace, and a role that grants `admin` cannot carry one (a namespaced
  key never holds `admin`, even through an extension's role). The owner API
  adds `stats`, `export`, `import` (archives up to 64 MiB, over HTTP too)
  and `delete` for a namespace
  (`/api/workspaces/W/memory-namespaces/N/…`). Deleting a namespace deletes,
  in every project, its rows and what names its memories elsewhere (served
  and outcome records, hints, the dependency index, its cached answers'
  and wiki articles' index entries), its embedding-cache entries (with
  `secure_delete` and a WAL checkpoint on a SQLite cache) and its vectors in
  the projects' vector backends, revokes its keys, and signs a receipt whose
  residue scan covers every table; `deletion.verify` checks it. Importing an
  archive checks that every row's parents (memory, claim, entity, job) are
  the namespace's own, and rebuilds the memories' dependency index and
  symbol pins. Deleting a project deletes its namespaced memory. An
  embedding job that writes a namespace's vectors to the embedding cache
  while the namespace is deleted removes them again, so the cache does not
  keep what the receipt says was removed. On PostgreSQL, calls and jobs of
  one namespace run side by side: they share a lock on the namespace that only its deletion and import wait for, and
  the times `stats` reports are recorded after each call commits (#45, by
  @andreimerlescu).
- `graphicle wiki build` and `wiki update` with a namespaced key write that
  key's own wiki in `.graphicle/wiki/namespaces/<namespace>/written/`, with
  its own manifest (`0700`/`0600` on Unix, and collision-free folder names
  for uppercase, trailing-dot and Windows reserved device names); the shared
  wiki never holds a namespace's memory. `wiki build`, `wiki update` and
  `wiki check` refuse `--out` for a namespaced key, so its wiki cannot be
  written into a shared folder.

### Behaviour changes

- `retention.preview` needs `admin`, as `retention.apply` does: the plan
  counts every namespace's memory. `skip_cited_by_reviewed` keeps a document
  that any namespace's reviewed memory cites.
- Qdrant points carry a `partition` (`source`, `memory` or
  `memory:<namespace>`), and a reader accepts only the sources' and its own
  memory's. An owner's publication includes every namespace's reviewed memory
  vectors. Points published by earlier releases have none and are read as
  before; publish again to partition them.
- The opt-in embedding cache (`GRAPHICLE_EMBEDDING_CACHE`) keeps each
  namespace's memory passages in their own key space, per workspace and
  namespace. Source passages and shared memory keep the shared one, so
  existing entries are still used.
- Cached query vectors are evicted per namespace (the newest 500 each), so
  one namespace's questions never evict another's.
- A memory namespace's name may not be only dots (`.`, `..`).
- `note` with a `memory_id` updates that memory; it no longer creates a new
  memory under an id the caller chose. An id that is not the caller's to
  read gets `Memory unavailable`, whoever holds it.
- `workflow.retry` retries a job only in the scope that queued it: the owner
  no longer re-runs a namespace's job (it would have run in shared memory).
- A memory change clears the cached query vectors, jobs and cached answers
  of its own scope only: saving or deleting memory in one scope, shared
  memory included, no longer clears another namespace's. Deleting memory
  detaches `am_model_calls` before removing jobs so token-usage metering
  records survive.
- Read-only mode refuses a data folder whose store lacks the namespace
  columns (one last used by 0.1.23, or a migration that stopped part way),
  instead of failing at the first query: open it once without
  `--read-only`.
- Deletion receipts list wiki files written to project folders on users'
  computers among what they do not cover.

### Fixed

- Python SDK: `LocalServer` finds the `graphicle` binary through the `env`
  it is given when that `env` names `PATH` or `GRAPHICLE_BIN`, and through
  the host's otherwise; an `env` with neither no longer falls back to the
  default search path (#60, by @Pybsama).
- `doctor --fix` is refused in read-only mode before any fix runs; before,
  it rewrote a broken agent entry and the data folder's record of agent
  changes. Plain `doctor` still reports (#64, by @leninworld).
- Python SDK: the async wrappers pass the objects they wrap to the methods
  they call (`await memory.connector_id(async_project)` works), wrapping an
  async wrapper again is a no-op, and `AsyncMemory` or `AsyncTools` given an
  existing `Memory` or `Tools` together with options now raises `TypeError`
  instead of ignoring the options (#65, by @Pybsama).

### After upgrading

- The store gains a nullable `memory_namespace` column on credentials and on
  the tables of agent-written memory and their caches, and an
  `am_memory_namespaces` table. Existing rows stay shared (NULL); nothing is
  rewritten. Code that inserts into these tables without naming its columns
  must name them now.
- The upgrade is one-way, on SQLite and PostgreSQL. Earlier releases insert
  into those tables without naming their columns, which SQLite refuses once
  a table has one more column, so a store this release opens records that it
  needs Graphicle 0.1.24 or newer (store format 2), with or without a
  namespace: 0.1.3 to 0.1.23 refuse to open it instead of failing at their
  first save (or, once it has a namespace, reading namespaced keys as
  ordinary keys and namespaced memory as shared). To go back, restore a
  backup taken before the upgrade.
- `graphicle import-sqlite` records store format 2 on the PostgreSQL store it
  makes, also from a SQLite store of an earlier release.
- The tables' namespace indexes are made on SQLite only: PostgreSQL cannot
  use an index for the namespace predicate (`IS NOT DISTINCT FROM`), so
  there they would only slow every insert.

## 0.1.23 - 2026-12-05

Every crate is at 0.1.23, and `graphicle --version` prints
`graphicle 0.1.23 (core)`. The Python and TypeScript SDKs are at 0.1.23 too.

### Security

- Spreadsheets are read with calamine 0.39.0 (RUSTSEC-2026-0628, high). In
  calamine 0.38, a crafted `.xls`, `.xlsb` or `.ods` file in a synced folder
  or an upload could crash the document conversion process or make it
  allocate without bound. calamine 0.39.0 checks the lengths, offsets and
  counts it reads, and now uses `cfb` 0.16 (MIT) for the compound file
  format. A malformed spreadsheet that 0.1.22 read may now be refused.

### Fixed

- `--read-only` now reaches the processes Graphicle starts itself on the
  same data folder: the session import a lifecycle hook starts, Muse Code's
  session pack, the prompt hook's `context` and the background graph build.
  Before, only `GRAPHICLE_READ_ONLY=1` reached them, so
  `graphicle --read-only hook claude-code stop` could write the session into
  the data folder (#59, by @leninworld).
- In read-only mode, Muse Code's session map is no longer built: the
  detached `hook muse pack` a session start runs created
  `muse-code-packs/`, its lock and the pack in the data folder. A pack
  already there is still read (#62, by @leninworld).
- `setup`, `connect` and `disconnect` are refused in read-only mode before
  they start, as `init` and `login` are. Before, `connect` and `disconnect`
  edited the agent's configuration and wrote the data folder's record of
  agent changes, and `setup` stopped part way with a storage error (#63,
  by @leninworld).

## 0.1.22 - 2026-12-03

Every crate is at 0.1.22, and `graphicle --version` prints
`graphicle 0.1.22 (core)`. The Python and TypeScript SDKs are at 0.1.22 too.
This release moves the default OpenAI model off `gpt-5-mini`, which OpenAI
shuts down on 11 December 2026.

### Changed

- `graphicle config set model openai`, and `setup` when `OPENAI_API_KEY` is
  set, now write `gpt-6.1-terra`, the model OpenAI names as the replacement
  for `gpt-5-mini`. A `models.json` that already names `gpt-5-mini` keeps it
  and will fail after 11 December: run `graphicle config set model openai`
  again, or edit the model in the file. A model given as `openai:MODEL` is
  unchanged. `gpt-6.1-terra` is priced higher than `gpt-5-mini` (#55, by
  @leninworld).

### Fixed

- In read-only mode (`--read-only` or `GRAPHICLE_READ_ONLY=1`),
  `graphicle backup` no longer writes into the data folder: without a PATH,
  or with a PATH inside the data folder (also through a link), it is
  refused before anything is written. A backup to a path outside the data
  folder still works (#56, by @leninworld).
- Python SDK: `Project.wait` returns a job that finished during its last
  status check instead of raising `TimeoutError`, and refuses `True` or
  `False` as `timeout` or `interval` (#57, by @Pybsama).
- TypeScript SDK: an error response whose body is not JSON, such as a
  proxy's plain-text or HTML 429 or 503, now raises `GraphicleError` with
  its status, `retryAfterSeconds` and text instead of a non-JSON error that
  dropped them; a `Retry-After` value that is neither whole seconds nor a
  date is ignored (#58, by @Pybsama).

## 0.1.21 - 2026-12-01

Every crate is at 0.1.21, and `graphicle --version` prints
`graphicle 0.1.21 (core)`. The Python and TypeScript SDKs are at 0.1.21 too.
This release fixes session capture storing some credential shapes as
written (GHSA-m4pq-gpjq-wh9c), closes the remaining routes of the
network-path advisory (GHSA-g6c9-j4vm-mwq4), and takes in more of
Graphify 0.9.104 to 0.9.120. The first time 0.1.21 opens a data folder,
it cleans the session turns stored by earlier builds (see Security).
The engine still reports Graphify 0.9.103, as the port is not complete.
Each file is extracted again once: the extraction output changed (AST
cache schema 13).

### Security: session capture (GHSA-m4pq-gpjq-wh9c)

- Session capture (`graphicle sessions import`, which the Claude Code,
  Codex and Muse Code hooks run) now masks many more credential shapes
  before a turn is stored: URL userinfo with or without a password
  (`https://user:pass@host`, `https://TOKEN@host`,
  `postgresql://user:pass@host`); presigned-URL parameters
  (`AWSAccessKeyId`, `Signature`, `X-Amz-Credential`, `X-Amz-Signature`,
  `X-Amz-Security-Token`, and Google's and Azure's equivalents, also
  inside a percent-encoded URL); base64
  runs of 80 or more characters, also wrapped over lines; values of keys
  ending in `_SECRET_ACCESS_KEY`, `_ACCESS_KEY`, `_SERVICE_KEY`,
  `_ANON_KEY`, `_PRIVATE_KEY`, `_PASSWD`, `_CREDENTIAL` or `_DSN` (as
  well as `token`, `password`, `secret` and `api_key`) in `KEY=value`,
  `key: value`, quoted and JSON-escaped forms; GitHub installation
  tokens followed by a JWT (`ghs_<id>_<jwt>`) and `ghr_` refresh tokens;
  JWTs with a tiny payload; and Voyage (`pa-`), Resend (`re_`) and
  Supabase (`sb_secret_`) keys. The code graph's credential rule now
  also runs on captured text. Earlier builds stored these shapes
  verbatim. (GHSA-m4pq-gpjq-wh9c)
- The `cwd`, `git_branch`, `files_touched` and `tools` metadata of a
  captured turn go through the same cleaning as its text.
- A captured turn's `capture_policy` no longer says `"credentials":
  "redacted"`; it says the masking is shape-based and best effort, not a
  guarantee, and records the version of the rules (`redaction_rules`).
- Turns captured by an earlier build are cleaned automatically: the
  first time 0.1.21 opens a data folder (any command, the server, or the
  next hook run), it re-applies the new rules to every stored session
  turn, its earlier versions and its metadata, and drops caches and
  notes derived from turns that changed. Other connectors' documents are
  not touched. To clean a store right away after upgrading, run any
  command against it, for example `graphicle status`. Copies made before
  the upgrade (backups, archives, exports) still hold the old text.

- Session capture: tool names are now masked in the stored turn text
  too, not only in its metadata.
- Session capture: a path named inside a `<private>` span is no longer
  recorded in `files_touched`; a `<private>` span now ends only at its
  own closing tag (nested spans included), and text such as
  `Result<PrivateKey>` or `<PrivateRoute>` is no longer taken for an
  unclosed private tag and cut off.
- Session capture (Muse Code): a run whose prompt is entirely private is
  skipped whole instead of being added to the turn before it. Claude
  Code: a system reminder next to a tool result no longer starts an
  empty turn.
- Credential redaction now also masks tokens that follow a JSON-escaped
  line break, keyed values with escaped quotes or JSON escaped twice,
  camelCase and kebab-case key names (`secretAccessKey`,
  `--secret-access-key`), `Bearer` and `Basic` credentials given as a
  keyed value or `Authorization: Basic`, and presigned-URL parameters
  after a JSON-escaped `&` (`&`).
- Credential redaction damages less ordinary text: a private-key header
  without key lines (code that names it) no longer hides the rest of the
  turn, a wrapped base64 block no longer takes the first word of the
  next line, and AWS key ids and Google API keys must end at a boundary.
- Turns stored by earlier builds whose metadata could not be read are
  now cleaned once instead of being retried on every store open.

- Session capture: text that names `<system-reminder` without closing it
  (in prose or code) no longer hides or exposes a `<private>` span after
  it; `"<private"` in code no longer hides the rest of a turn; hidden
  tags pair with their own closing tags, nested ones included.
- Session capture: Codex and Muse Code decide whether a message is a
  prompt without client-injected `<system-reminder>` blocks, as Claude
  Code already did.
- Session capture redaction: a quoted credential value keeps an escaped
  quote inside at any level of JSON escaping; a cut-off OpenPGP or
  indented private-key block hides its key lines; wrapped base64 is
  masked when its lines are grouped by width, without taking the first
  word of the next line; AWS and Google key formats followed by `_` or
  `-` are masked.
- Session capture redaction masks less ordinary text: `Basic` followed
  by a word (`## Basic Settings`), `Bearer $TOKEN` templates, and code
  that names both PEM header and footer lines.
- Read-only mode reports a missing data folder as missing instead of as
  one last used by an unknown version.

### Security: network paths (GHSA-g6c9-j4vm-mwq4)

- The check that decides whether git may run in a folder now walks the
  whole git directory and common directory (refs, packs and loose
  objects, `info/*`, `shallow`, `sharedindex.*`, logs, hooks, rebase and
  merge state), and every alternate object folder, and refuses any entry
  that is a link to another machine. The walk lists names only, follows
  local links to folders, skips submodule and linked-worktree git
  folders (checked when git uses them) and Git LFS object files, and is
  bounded (200,000 entries, 32 folders deep); a git folder past those
  bounds is treated as not local.
- The `info/alternates` file of the last alternate git reads (five
  levels down) is checked too.
- `core.worktree`, `core.excludesFile`, `core.attributesFile` and
  `core.hooksPath` values that reach another machine through a link in
  the repository are refused.
- A `gitdir:`, `commondir` or alternates value with `..` is checked both
  with links followed first and with `..` applied to the text (as
  Windows and git's alternates reading do).
- Freshness checks (`sync`, `status`, `ask`): before `git status` runs,
  every index entry name must be a plain relative name (no root, drive,
  `..`, and on Windows no `\` or `:`), and the untracked folders git
  looks into are checked for a nested `.git` that leads to another
  machine (ignored folders are checked themselves but not entered, as
  git does). The same applies inside checked-out submodules. Every
  gitlink now counts toward a bound (1,024) before it is checked.
- `.gitignore` and `.graphicleignore` files that are links to another
  machine are not read; the encoding-aware ignore reader refuses such
  links.
- Hook commands: a hook file, or a hooks folder, that leads to another
  machine through a link is left alone; a hooks folder that git names
  with `..` or through a link that leads nowhere is not used by
  `graphicle setup` or `wiki hook`. The hooks list that `status` reports
  no longer runs git in a repository whose git files point elsewhere.
- Linked-worktree detection and the `info/exclude` lookup read `gitdir:`
  and `commondir` exactly as git does (no trimming).
- Windows verbatim paths (`\\?\C:\...`) are resolved as their plain
  spelling names them: a `/` inside a part separates and `..` climbs, so
  a link reached that way is checked. A resolved verbatim path that
  would name another file without its prefix (a part ending in a dot or
  a space) keeps the prefix.
- Files read on a repository's behalf (`read_local`: Cargo manifests,
  git pointer files, SCIP documents) and `.graphiclerc` are opened
  without following a link at their name (`O_NOFOLLOW` on Unix,
  `FILE_FLAG_OPEN_REPARSE_POINT` on Windows) and read from that handle,
  so a link swapped in after the check is refused rather than followed.
- `serve --watch`: the in-memory patch runs as a scan of the served
  folder; a recorded `.graphicle_root` or stored source path on another
  machine is not probed; a changed path below a link to another machine
  counts as removed without the ignore rules reading its folders.
- `watch` and rebuilds: a watched folder that a pull turned into (or put
  below) a link to another machine stops the watch at the next poll and
  is not rebuilt. A share-hosted watch keeps its own files during a scan
  of another folder in the same process instead of treating them as
  deleted.
- An output folder shipped with a repository (`.graphicle/` as a link,
  or links inside it) is not used: rebuilds and `serve --watch` refuse
  it, the cache refuses linked cache folders and treats linked entries
  as misses, cached paths on another machine are blanked on a hit,
  stat-index keys on another machine are dropped, detection does not
  walk a linked `memory/` folder or write converted copies through a
  link, and backups, note adoption and the existing-graph check do not
  read through such links.
- `--cargo`: `**` in workspace members follows local links once per real
  folder with a cap on folders listed; member patterns with a root or
  drive (`/x`, and on Windows `\x` or `C:x`) are refused as
  non-relative, as pathlib's glob refuses them; a dangling `Cargo.toml`
  link is no longer taken as the discovered root manifest.

- A project folder that a pull turned into (or put below) a link to
  another machine is refused at each freshness check, before anything
  follows it: the check reports an error, answers get a stale note
  instead of a refresh, and `graphicle sync --quiet` (run by the Git
  hooks) refuses the folder. A folder on a network share the user chose
  stays allowed.

- The agent files a repository can ship in the project folder
  (`.mcp.json`, `.vscode/mcp.json`, `.claude/settings.local.json`,
  `AGENTS.md`, `CLAUDE.md`) are no longer read through a link to another
  machine, and the program and `--data-dir` their entries and hooks name
  are compared as text, never looked at, when they are on another
  machine than the folder's own share (`graphicle status`, `doctor`,
  `doctor --fix`). The same applies to the Git hooks `status` and
  `doctor` list (a hook on another share, and the folder a hook block
  names) and to a `.git` link at a repository's top.
- git tests each folder it climbs through as a bare repository before
  refusing one, reading its `HEAD` and `commondir` and looking at
  `objects/` and `refs/`; a folder of a checkout (a plain clone
  included) whose `commondir` names another machine, or whose parts link
  there, now turns git off for a project synced from below it.
- `core.worktree` is checked as git reads it (no `~` or `%(prefix)/`
  expansion), and config path values with their quoted spaces;
  `gitdir:`, `commondir` and alternates that are not valid UTF-8 are
  refused; an alternates line ending in a carriage return is read as git
  reads it; a folder inside an LFS object store that a link elsewhere in
  the git folder leads to is walked in full.
- The `info/exclude` lookup checks both readings (links first, and `..`
  applied to the text as Windows does) of an absolute `gitdir:` or
  `commondir` with `..` before looking at the file.
- Freshness checks: an index whose entries are out of git's sorted order
  is refused (git would take a tracked folder for an untracked one); an
  ignore, attributes or `.gitmodules` file that links to another
  machine, at the top, above a synced subfolder or in a folder git
  lists, makes the check scan before git runs. On Windows, an index name
  with a part ending in a dot or a space, or a gitlink path that is a
  junction, makes the check scan, and index names are matched to folders
  without regard to ASCII case as Git for Windows matches them.
- `graphicle setup`: a hooks folder named through a link that leads
  nowhere is refused also when it is written with a trailing `/` or
  `/.`.
- A link whose target names the same share only before its `..` parts
  are applied (`\\.\UNC\host\share\..\..\other\x`) is refused; `..` is
  accepted only where the host and share are part of the path's prefix
  (`\\host\share\...`, `\\?\UNC\host\share\...`).
- Windows verbatim paths spelled with `/` right after the drive
  (`\\?\C:/repo/link\f`) are resolved part by part, so a link on the way
  is checked.
- `graphicle extract` refuses an output folder that is, holds or lies
  below a link to another machine before creating or reading anything
  there; an existing `graph.json` shipped as such a link is no longer
  read to guard the overwrite (the write itself was already refused).
- `watch` checks the output folder at start and at each poll (and the
  watched folder as named as well as resolved); the build config and the
  previous manifest are read without following a link to another
  machine; the update flag is neither written nor checked through such a
  link; a rebuild re-checks both folders before each late pass.
- The cache does not list, clear or clean through a cache folder shipped
  as a link (clearing could remove `.json` files wherever the link
  pointed), does not look at cached target files or model-written source
  paths on another machine, and does not flush its index into a cache
  folder that has since become such a link.
- Detection does not walk a `memory` folder that leads outside the
  project (its files were all refused, after a walk of whatever the link
  named), and a link inside `memory` leading outside the project is not
  followed.
- Backups are not written through a backup folder or file shipped as a
  link (a link to `.git/config` could be overwritten).
- Reads that refuse links no longer wait on a named pipe placed where a
  file is expected (`.graphiclerc`, cache files) and no longer abort on
  a file whose size cannot be allocated.
- Extraction: the symbol-less file check reads through the shared
  checks, a linked `converted` folder is not followed, stub
  `origin_file` paths on another machine are blanked, and the
  single-file and listing API actions run as a scan of the folder they
  are given.
- Converted copies of Office documents and Google Workspace shortcuts
  are not written when the `converted` folder, or the copy's own name in
  it, is a symbolic link (a repository could ship one pointing at
  `.git/config` or a folder outside the project). Detection skips such a
  file and lists it with the reason (`converted copy not written: ...`);
  the conversion API actions return an error instead.
- `watch` and `update` write their marker files in the output folder
  (the `needs_update` flag, `.pending_changes`, `.pending_full`,
  `.pending_incremental`, `.pending.lock`, `.graphicle_root`, the
  stale-page marker) without following a symbolic link at their names:
  such a link is refused with an error, never written through, and a
  named pipe there is not waited on. `.graphicle_build.json` is not
  saved over a link at its name.
- `graphicle extract` writes `.graphicle_root` without following a
  symbolic link at its name.
- On Windows the rebuild lock (`.rebuild.lock`) is opened without
  following a link, and a junction at its name is removed like a file
  link.
- `cluster-only` and `label` refuse an output folder that is, holds or
  lies below a link to another machine before reading `graph.json` there
  or writing anything, as `extract` does; a `--graph` file is not read
  through such a link either.

- `hook install` / `uninstall` (and the library's `install_hook` /
  `uninstall_hook`) take only a plain hook file name, so a hook file is
  always inside the hooks folder and on its share; a path that a link on
  the way leads to another machine from has no repository for `hook
  install`, `uninstall` and `status`. The `.gitattributes` merge line is
  read and written without following a link at its last part on Windows
  too.
- `graphicle setup`: a work-tree top that git prints on another machine
  than the folder's own share is not taken; git is not run there.
- The `info/exclude` lookup also checks both readings of an absolute
  `gitdir:` before reading its `commondir`. A repository's own `~/...`
  path setting (`core.excludesFile`, `core.attributesFile`,
  `core.hooksPath`) that leads to another machine through a `..` or a
  link below the home turns git off for that repository; one that stays
  under the home keeps git.
- Freshness checks: index names with an empty, `.` or `..` part are
  refused; a synced subfolder's index entries are read from the whole
  index and its order checked; a gitlink that is also a tracked file or
  folder makes the check scan; an ignore, attributes or `.gitmodules`
  file is recognised in any ASCII case; on Windows and macOS a folder
  whose case differs from the index makes the check scan; the work-tree
  top git prints and a folder about to be synced are not made canonical
  through a link to another machine.
- `status` / `doctor` / `doctor --fix`: a recorded project folder (from
  the store or the agent-files record) that a link now leads to another
  machine is neither made canonical nor looked into; a program or
  `--data-dir` an agent file names with a `..` after a local link is
  checked as Windows reads it too.
- Files Graphicle writes in its output folder and its cache are no
  longer written through a symbolic link (or Windows junction) at their
  names. A repository that ships, for example,
  `.graphicle/GRAPH_REPORT.md -> ../.git/config` no longer gets
  `.git/config` overwritten by `extract`, `cluster-only`, `label`,
  `watch`, `update` or the exports. The new file is renamed over the
  name, so the link is replaced by a regular file and the file it
  pointed to is left unchanged. This covers `GRAPH_REPORT.md`,
  `manifest.json`, `.graphicle_labels.json` and its `.sig` and
  pending-labels files, `.graphicle_analysis.json`,
  `.graphicle_semantic_marker`, `cost.json`, `graph.html`, the
  `cluster-only` stale-page marker, the watch state files,
  `.graphicle_cached.json` and `.graphicle_uncached.txt`,
  `merged-graph.json`, `merge-chunks` output, the wiki and Obsidian
  notes (and the Obsidian manifest and canvas), the SVG and Cypher
  exports, the tree and call-flow pages, the lessons file and its
  learning sidecar, audio transcripts, and the hook guard's query stamp
  and nudge counters.
- The output folder itself may still be a link (for example to another
  disk), and files are written inside it as before.
- The installers are unchanged: agent settings files, hooks and
  instruction files kept as links (for example in a dotfiles folder) are
  still written through the link.
- `graph.json` written by `extract` and `cluster-only` is unchanged in
  this round: those commands still replace the file a local link at
  `graph.json` points to (rebuilds by `watch` and `update` already
  replace the link itself).
- The manifest, the hook guard's markers and graph hint, and serve's
  report and suggested-questions resources are read without following a
  link to another machine.
- `graphicle sync` and the freshness check no longer open a
  `.gitignore`, `.ignore` or `.git/info/exclude` that is a symbolic link
  to another machine (on Windows, opening one makes Windows connect to
  that host and offer the user's credentials). A folder inside the
  synced folder that holds such a link is left out of the sync, with
  everything under it. Such a link in the synced folder itself, or in a
  folder above it, stops the sync with an error that names the file.
  Ignore files that are links to local files are read as before, and a
  folder the user chose on a network share keeps working.
- `graphicle extract <path>` refuses a path that reaches another machine
  through a symbolic link on the way, before looking at it. A folder
  named directly on a network share is still extracted.
- `extract` no longer looks at the source paths stored in an existing
  `graph.json` when they name another machine (it compares them as
  written when deciding whether a failed source had saved records).
- A cached target file on another machine is no longer checked outside a
  scan.

### Changed

- `watch` now exits with an error when the watched folder starts to lead
  to another machine through a symbolic link; a rebuild or `serve
  --watch` start fails with an error naming the output folder when it
  leads to another machine.
- A workspace member pattern such as `\crates\*` on Windows is now an
  error ("Non-relative patterns are unsupported") instead of matching
  below the workspace.
- A git folder with more than 200,000 entries, or nested more than 32
  folders deep, is treated as not local: git is not run there, and
  freshness checks scan the folder instead.
- On Windows, an index entry name holding `:` or `\` makes freshness
  checks scan instead of using git.

### Fixed

- Repositories on a network share: git pointers and config values that
  stay on the same share as the chosen folder (for example the network
  path a linked worktree on a share uses for its git folder) no longer
  turn git off. The freshness check keeps its git fast path, `graphicle
  setup` finds the hooks folder, and the repository's `info/exclude` is
  read. A pointer to any other host or share is still refused.
- git's user-wide excludes file (`core.excludesFile` in the user's own
  git config, or the default `$XDG_CONFIG_HOME/git/ignore` /
  `~/.config/git/ignore`) is read again when it lies on a network share,
  such as a home folder on a share, during a scan of another folder. It
  was skipped, so files the user excluded were indexed. A value set in a
  repository's own config is still never looked at on another machine,
  and a link on the way from the user's file to another machine or share
  is refused.
- A git run that passes its time limit during a freshness check is now
  killed on Windows as well, and on every platform it is waited for only
  after the kill.
- `git config` checks no longer depend on `GIT_CEILING_DIRECTORIES` when
  the temporary folder's path contains `:` (Unix) or `;` (Windows).
- An empty environment variable now counts as unset where Graphicle
  reads a credential or a helper: a provider key in the model status
  (#51), the worker queue password and model key of `redis-worker` (#52)
  and `GRAPHICLE_DOCUMENT_HELPER` (#53).
- An existing vault key is read without writing to the data folder, so a
  store on read-only media opens (#54).
- MCP: callers racing on the first load of a graph share one build.
- `graphicle hook install`, `uninstall` and `status` keep working for a
  repository on a network share the user chose: its hooks folder and
  hook files on that share are used, while a hooks folder or hook file
  on another host or share, or behind a link that leads there, is
  refused.
- Windows: an Ollama installed on `PATH` (`ollama.exe`) is detected
  again by `setup`, `config show`, `doctor` and `ask`.
- A folder the user chose on a network share (output folder, watched
  folder) keeps working when it holds links to other places on the same
  share while another folder is being scanned in the same process.
- Cargo workspaces on a network share (or a mapped drive) keep their `{
  workspace = true }` dependency edges.
- Watching a subfolder of a repository on a share reads the project's
  recorded root and stored files again.
- `--cargo`: a workspace member pattern made of many `*` parts beside
  links to `.` stops at the folder limit instead of listing 2^parts
  folders; with `**`, a real folder's own path is kept even when a link
  to it sorts first.
- Live serving: a background rebuild that keeps failing is retried after
  a growing wait (1.2 s doubling up to 60 s) instead of at every 100 ms
  poll.
- A credential created with an expiry that is not a timestamp string is
  refused; before, such an expiry was dropped and the credential never
  expired.
- `doctor --fix` repairs capture and guard hooks that name no
  `--data-dir` (they belong to the default data folder) when `doctor`
  reports them, and leaves them alone for any other data folder;
  `doctor` lists them only for the default data folder.
- The daily backup of a protected graph is no longer skipped when the
  repository ships the backup folder as a link back to the output folder
  (or a backup file as a link to the live graph). Such a backup is not
  reused, a warning is printed, and the write goes ahead as before.
- Clearing the extraction cache no longer removes files where a cache
  folder that is a symbolic link points.
- Expanding a Cargo workspace `members` pattern with many wildcards next
  to links is much faster. Each real folder is read once per pattern,
  and a pattern that would exceed the folder limit fails before listing.
  The limit and its error message are unchanged.

### Extraction

- JavaScript and TypeScript: a member call through `import * as m`, a
  whole-module `require` or TS `import m = require(...)` binds to the
  function the module exports, never to an exported object.
- Java: calls through a class-qualified static field
  (`Service.INSTANCE.get()`); each overload is its own node with its
  arity and erased signature, and a call binds to the overload its
  argument count fits; a Lombok `@Getter` field gets its getter.
- Kotlin: a member call is resolved through the receiver's declared
  type, and interface methods dispatch to their implementers.
- C#: `Audio.Instance.Click()` resolves through the static member's
  type; a local named `partial`, `required`, `async`, `nint`, `nuint`
  or `with` no longer drops the rest of the file; an explicit interface
  implementation gets its own node and is no call target by name; a
  Windows-1252 file with a directive is decoded before parsing.
- Python: imports of a folder added to `sys.path`, parameterized bases
  (`Base[int]`), calls through parameters and lambda parameters, and
  calls shadowed by a function-local import are handled.
- Rust: a `use crate::` import stays in its own crate; impl members that
  differ only by `_` or case get their own nodes; a prelude trait's type
  argument is no longer read as the trait.
- C and C++: angle includes keep their spelling, standard headers never
  bind to a same-named project header, and a call through a struct
  field no longer binds to a free function.
- SQL: T-SQL procedure writes, Oracle package members, partly parsed
  PL/pgSQL bodies and misread T-SQL headers.
- Ruby, Lua, Scala, Elixir, Swift and Objective-C: `_name`/`name` twins
  keep their own nodes; Ruby `private def` and `class << self` mixins.
- PHP: `$this->m()`, inherited and trait methods, and every call site.
- Go, Swift, Kotlin, VB.NET, COBOL, Svelte and tsconfig fixes, including
  COBOL `GO TO` edges and tsconfig `extends` and `paths` targets.
- Pascal and Delphi: a unit with a leading escaped apostrophe in a
  string, or a directive before a routine's `begin`, keeps its later
  declarations; a base class declared in a unit not named after it
  resolves to its declaration; a call through a global object
  (`DM.Open`) reaches the method of the object's class; a form
  (`.dfm`, `.lfm`) links its class and event handlers to the unit that
  implements them.
- Python: a function-local import no longer resolves a same-named call
  in a sibling function.
- A source whose extraction fails keeps its last good records, and
  only arms the shrink guard when it had records to protect.
- The cross-language edge guard covers every extraction language.

### Graph, queries and outputs

- An AST edge keeps its pair against a semantic copy; a member's usage
  edge, not any edge, loses to its membership edge; a Markdown page's
  structure survives folding into its semantic twin.
- `query --no-doc-demotion` (and `demote_docs` in the MCP tool and the
  project settings file) keeps documents at full weight; images are
  demoted like documents.
- `affected` treats overloads of another shape as distinct.
- MCP: a new `affected` tool and `seeds` on `query_graph`; a `call`
  filter keeps cross-repository calls; a path endpoint that is a node
  id resolves directly.
- An update restores a missing GRAPH_REPORT.md and reacts to ignore
  file changes; an oversized JSON file is skipped, not failed.
- Excluding a symlink inside the corpus prunes only that entry, not
  the file it points at.
- MCP: reloading a changed graph no longer stalls requests for other
  graphs or callers already holding the previous one.
- The search hook softens its reminder when the graph may be stale.
- Semantic extraction: incomplete precomputed slices never save a file
  as complete, and a failing progress callback stops queued chunks.
- Wiki articles on a directed graph include and mark incoming edges and
  link other articles by id; exports
  honour the filesystem's filename limit, make their folders and take
  nodes without a label; community cohesion stays within 0 to 1.

## 0.1.20 - 2026-11-29

Every crate is at 0.1.20, and `graphicle --version` prints
`graphicle 0.1.20 (core)`. The Python and TypeScript SDKs are at 0.1.20 too.
This is a security release: indexing a repository no longer looks at a
network path the repository names, which on Windows could hand the
user's credentials to another machine. No migration of the store runs.
As after every release, each file is extracted again once (the
extraction cache is kept per version).

### Security

- Indexing a repository no longer looks at a path on another machine
  that the repository itself names (the class of Graphify's
  GHSA-g6c9-j4vm-mwq4, fixed there in 0.9.115 for shell scripts and `.git`
  files, reported to Graphify by Torch4084). On Windows, looking at a
  path such as `\\host\share\x` or `//host/share/x` makes Windows connect
  to that host and offer the user's credentials, so a hostile repository
  could collect them from anyone who synced it, with default settings.
  Such paths could come from a shell script's `source` line or script
  invocation, a Markdown link, a solution or project file's project
  reference, a `tsconfig.json`, a `.git` file or folder (`gitdir:`,
  `commondir`, alternates, config includes and values) or a symbolic
  link. Now:
  - every shared reader (file checks, path resolution, the source
    reader) refuses a path on another machine during a scan, unless the
    folder being indexed is itself on a network share and the path is
    inside it; a reference to such a path stays in the graph as text but
    is never opened;
  - a symbolic link to another machine is not followed, unless the path
    being resolved is itself on one;
  - a shell script's paths must also stay inside the folder being
    indexed, so a script's link to a file outside it is no longer made;
  - git is not run in a checkout whose git files (`.git` file or folder,
    `commondir`, alternates, config, submodules) lead it to another
    machine, include
    other config files or define a filter command (Git LFS's own filter
    is allowed), looking past a `.git` folder that is not a repository as
    git does; such a checkout is indexed without git,
    so its `info/exclude` and `core.excludesFile` rules are not applied.
  Two path separators of either kind at the start count as another
  machine, as do Windows device and `\??\` paths other than a local drive.
  A path is also refused when one of its folders below the folder being
  indexed (or anywhere in it, outside every indexed folder) is a link to
  another machine. Known limits, to be lifted in a later release: a
  repository on a network share whose git files point into the same share
  is indexed without git, and Cargo workspace links between crates on a
  share can be missing.
- url goes from 2.5.8 to 2.5.9 in every crate (with form_urlencoded
  1.2.3), for RUSTSEC-2026-0592: `Url::origin()` recursed once per nested
  `blob:` prefix, so one crafted URL, such as a next-page link from a
  connected server, could overflow the stack and stop the program.
- A project's status (`graphicle status --json`, the `repository_status`
  tool) reports `write_lock`, the process-wide report of slow
  write-lock holders with their code locations, only to a credential that
  may administer the workspace; reader and other keys get the rest of the
  status without it (reported by @andreimerlescu).

### Fixes

- An empty `GRAPHICLE_DATA_DIR` or `XDG_DATA_HOME` counts as unset: an
  empty `GRAPHICLE_DATA_DIR` made `graphicle init` fail with
  "not writable", and on Linux an empty `XDG_DATA_HOME` put the store in
  the folder the command ran from. The Python SDK already read them this
  way (#47, by @leninworld).
- An empty `CLAUDE_CONFIG_DIR` or `CODEX_HOME` counts as unset in
  `graphicle sessions import`, which failed with "Transcript path not
  found", and in `setup` and `connect codex --hooks`, which wrote Codex's
  `hooks.json` to the current folder (#48, by @leninworld).
- An empty `CARGO_HOME` counts as unset, as in Cargo: `graphicle update`
  and `graphicle uninstall` did not recognise a `cargo install` and gave
  the install script and `rm` commands instead of Cargo's (#49, by
  @leninworld).
- An empty `PGPASSFILE` or `HOME` counts as unset when reading the
  PostgreSQL password file, as in libpq: an empty `PGPASSFILE` looked for a
  file named "" instead of `~/.pgpass`, and an empty `HOME` read `.pgpass`
  from the current folder (#50, by @leninworld).

## 0.1.19 - 2026-11-21

Every crate is at 0.1.19, and `graphicle --version` prints
`graphicle 0.1.19 (core)`. The Python and TypeScript SDKs are at 0.1.19 too.
This release adds a read-only mode, fixes a vulnerable zlib dependency,
gates releases on known vulnerabilities and takes in part of Graphify
0.9.104 to 0.9.113. No migration of the store runs.

The engine takes in Graphify 0.9.104 to 0.9.113 in part (0.1.18 followed
0.9.103); it still reports Graphify 0.9.103 until the rest of that range,
and 0.9.114, are ported. As after every release, each file is extracted
again once (the extraction cache is kept per version). The AST cache
schema goes from 11 to 12, which is part of the code graph's format, so
each project's code graph is built again at its next sync.

### Security

- zlib: libz-sys goes from 1.1.31 to 1.1.33 in every crate, for
  RUSTSEC-2026-0544 (CVE-2026-85091), a heap buffer overflow in zlib's
  `gz_vacate()` reached through non-blocking `gzwrite()` and `gzprintf()`.

### Added

- Read-only mode: `--read-only` on any command, or `GRAPHICLE_READ_ONLY=1`,
  opens a SQLite data folder without changing its files. Reads such as
  `graphicle context`, `graphicle call context` and `graphicle pack`
  answer, also from a folder that cannot be written: the store, its query
  files and the count of tokens served are not written, and a folder's
  changes are not synced before an answer (the answer says so). Commands
  that write, such as `sync`, `login` and `config set`, are refused with a
  message. The folder must have been last used by this version, with an
  empty write-ahead log (`docs/configuration.md`, A read-only data
  folder).
- Releases check known vulnerabilities: a `vulnerabilities` workflow ranks
  RustSec advisories by severity on pull requests, on main, daily and
  before a release, and a release is not published while a high or
  critical one is neither fixed nor accepted with a reason in
  `.github/advisories.toml` (#46, by @andreimerlescu).

### Fixes

- A folder no project was synced from, given as `--project` (a store or a
  folder moved or unpacked elsewhere), is refused with a message that
  lists the projects by id and the folder each was synced from; before,
  `graphicle call` passed the path on and answered "Repository not found
  in this workspace".
- Cross-repository links of npm packages follow npm's prerelease rule: a
  prerelease is linked only by a range that names a prerelease of the same
  version (#44, by @dajiaohuang).
- OpenCode: setup gives up on `opencode --version` after 5 seconds instead
  of waiting for a program that does not answer.
- The docs point questions to GitHub Discussions.

### Code graph engine (from Graphify 0.9.104 to 0.9.113)

- Solidity: members, free functions and types whose names differ only by
  a leading `_` or by case get their own nodes; a call on a typed receiver
  (`IERC20 token; token.transfer()`, `IERC20(a).transfer()`) binds to the
  type's own declaration, and a call attached by `using A for T` binds to
  the library or free function it attaches (#5027, #5060, #5062).
- C#: constructors (instance, static, primary) are nodes of their own and
  own their calls; `new X(...)`, `: base(...)` and `: this(...)` link the
  overload their argument count fits. Calls in property and indexer
  accessors and in operators belong to that member (#5054, #5056).
- PHP, Java, Kotlin and Dart members, and module-level declarations in
  many languages, whose names differ only by a leading `_` or by case no
  longer collapse into one node (#2810).
- JavaScript and TypeScript: a destructured `require` of a barrel file
  reaches the declaring symbol (#5034); names captured from enclosing
  scopes, or a `this.x = function` member's parameters, no longer make
  false `indirect_call` edges (#5217, #5241).
- Python: aliased imported calls are linked from methods and decorated
  functions (#5214); a subscript annotation's value is no longer its own
  generic argument (#5113).
- Go: an internal `_test.go` file's methods fold into the package type
  (#5209), and a bare receiver type resolves in the caller's own package
  when two packages declare it (#5242). Variadic parameters reference their type in Go, Java, C#,
  Scala and PHP (#4638).
- SQL: comma joins and `@dblink` tables in routine bodies (#5169), Oracle
  `[NON]EDITIONABLE` routines (#5167), and no table node for an unparsed
  derived table's alias (#5147) or a non-ASCII table name (#5250).
- YAML: CloudFormation intrinsic tags (`!Ref`, `!Sub`) no longer fail the
  whole file (#5071). Maven POM namespaces in any spelling (#5124).
- Updates: a missing graph.json, or a changed `package.json`,
  `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `jsconfig.json` or
  `tsconfig*.json`, rebuilds the whole graph (#5016, #5017); hyperedges survive an incremental merge (#5081); a degraded
  semantic result is not replayed from the cache (#5083); the write guard
  no longer counts re-extracted or pruned semantic sources as lost
  (#5107); the report keeps the token cost from cost.json (#5154).
- Query, path and affected: a same-label seed that is a term's only match
  is kept (#5027); a label behind a schema or namespace qualifier matches
  its name (#5080); `--context inherits` and `implements` reach heritage
  edges (#5178); `path` refuses an endpoint of unknown words (#5079) and
  prefers a route away from import hubs (#5153); `affected <file>` reaches
  callers of nested members (#5094); `explain`, get_node and
  get_neighbors resolve an exact node id before ranking (#5343).
- Watch reloads the ignore rules when `.gitignore` or `.graphicleignore`
  changes (#5033). The wiki keeps both articles of labels that fold to one
  name (#5087). Malformed learning overlay and global manifest entries are
  skipped one by one (#5019, #5020).
- Analyze lists two-file import cycles before its enumeration cap fills
  (#5267). The fuzzy label merge keeps a prefixed word apart from its base
  (`synchronous`/`asynchronous`). The Kilo installer refuses to rewrite a
  config it cannot parse (#5265).
- LLM extraction: a provider's `extra_headers` are sent (#3680); a reply
  with several graph fragments is refused instead of cached as its first
  (#5192); a truncated or timed-out document slice is retried or marked
  for re-extraction (#5072, #5099).

## 0.1.18 - 2026-11-16

Every crate is at 0.1.18, and `graphicle --version` prints
`graphicle 0.1.18 (core)`. The Python and TypeScript SDKs are at 0.1.18 too.
This release adds OpenCode, makes updates of large graphs faster and reports
incomplete dependency invalidation. No migration runs, and graphs are not
rebuilt: an update writes the same graph and report as 0.1.17.

### Added

- OpenCode: `graphicle setup` finds OpenCode (its `~/.config/opencode`
  folder or the `opencode` program), and `graphicle connect opencode` and
  `graphicle disconnect opencode` add and remove the project's MCP server in
  OpenCode's global `opencode.json` (or `opencode.jsonc`, comments kept). The
  entry takes OpenCode 2's shape (`mcp.servers`) when the file already uses
  it or `opencode --version` reports 2 or later, else OpenCode 1.x's (`mcp`,
  which 2.x still reads); `disconnect` removes it from both. The graph
  engine's OpenCode skill and plugin stay a separate install:
  `graphicle graph install --platform opencode` (#43, requested by
  @rfrezino).
- `GRAPHICLE_PROFILE=1` also times an update's read of the stored graph,
  its manifest load and its split of changed files.

### Fixes

- Invalidation: a walk that reaches the 100,000-artifact limit used to stop
  without a sign, leaving the rest of the dependents fresh. The change still
  goes through, and the source now carries an `invalidation_incomplete`
  marker that `freshness` and every repository's freshness count, as they
  count an outdated answer. The marker stays until a walk from that source
  finishes, or until the document or project is removed, so a source with
  more than 100,000 dependents keeps it (#32, by @dajiaohuang).

### Performance

- Updates of large graphs: matching each new community to the previous
  run's, which keeps community ids stable, counts overlaps from each node's
  communities instead of comparing every pair of communities, with the same
  result. On Kubernetes v1.37.1 (437,234 nodes, about 22,000 communities,
  4 vCPUs) the clustering step of an update went from about 22 s to 10 s.
- An update no longer loads the whole graph to learn that its HTML view
  cannot render (more communities than the view's node limit); it decides
  from the counts it already holds, with the same message. On the same
  Kubernetes graph that step went from 6.4 s to 1.5 s.

### Documentation

- The README leads with what Graphicle does, a quick start, and Graphicle
  0.1.17 against Graphify 0.9.108 on Kubernetes; `docs/benchmarks.md` has
  the method and every measurement.

## 0.1.17 - 2026-11-13

Every crate is at 0.1.17, and `graphicle --version` prints
`graphicle 0.1.17 (core)`. The Python and TypeScript SDKs are at 0.1.17 too.
This release collects fixes from contributors. No migration runs; graphs
and the memory library's derived data are rebuilt where the label
deduplication fix or the new code key changes them.

### Behaviour changes

- Python SDK: `Tools` leaves out a tool that does not declare
  `readOnlyHint: true` unless `include_write=True`, as the service already
  treats such a tool as a write. Before, a tool with no annotations was
  offered as read-only (#31, by @dajiaohuang).
- An existing Qdrant collection must use cosine distance, the distance
  Graphicle ranks with; one with another distance is refused with a message
  instead of returning a wrong ranking (#39, by @dajiaohuang).

### Fixes

- Backup archives: `verify` and `restore` refuse an archive whose trailer
  row count differs from its rows, or that has bytes after the trailer
  (#30, by @dajiaohuang).
- An agent file's backup is written to a temporary file and published by a
  hard link, so a stopped write never leaves a partial backup under the
  backup's name (#35, by @dajiaohuang); on a filesystem without hard
  links it is published by rename. A temporary copy left by a stopped
  process ends in `.graphicle-bak`, so it is kept out of Git and of folder
  syncs like every backup.
- PostgreSQL: `sslmode=verify-full` and `verify-ca` are read as `require`
  without changing other connection settings, such as a password that
  contains the same text (#41, by @dajiaohuang).
- The workflow status of a job older than the 100 most recent is found by
  its id (#42, by @dajiaohuang).
- A standalone version such as `1.2:3` in an answer is not read as a
  file citation; `pkg/1.2:4` still is (#40, by @dajiaohuang).
- Label deduplication in the graph engine points every edge of a
  duplicate at the final surviving node when a node is replaced twice
  (#29, by @dajiaohuang), resolving each chain once after the pass.
  Graphify 0.9.103 keeps such edges on the removed node; the difference is
  recorded in the upstream review.
- Python SDK `Memory`: `get_all`, `delete_all` and lookups by id leave out
  documents without Memory's session schema, such as another connector's
  document with a session-shaped id (#34, by @dajiaohuang).
- The memory library's code key includes its enabled features, so builds
  with different features no longer share a key (#36, by @dajiaohuang).

### Documentation

- The Python SDK describes which `Tools` may reach other projects (#33) and
  that `AsyncClient` factories stay synchronous (#37); the size report's
  byte estimate is described as it is computed (#38), all by @dajiaohuang.

## 0.1.16 - 2026-11-11

Every crate is at 0.1.16, and `graphicle --version` prints
`graphicle 0.1.16 (core)`. The Python and TypeScript SDKs are at 0.1.16 too.
This release collects fixes from contributors and from the 0.1.15 release
checks; nothing in it changes stored data.

### Security

- The reference comparison environment of the graph engine
  (`crates/graphicle-graph/tools/reference-requirements.txt`) pins pypdf
  6.21.4 instead of 6.21.2, for its security advisories. pypdf is used only
  by that comparison environment, never by Graphicle itself.

### PostgreSQL

- PostgreSQL 17 and 18 can hold a store: since 17, `JSON` (a keyword since
  16) can no longer name a function or a parameter unquoted, so the store's
  `json()` function and `json_each`'s `json` column are now quoted where
  they are created (#22, by @andreimerlescu).
- A connection the server ended (a server restart, `pg_terminate_backend`)
  no longer panics with "Cannot start a runtime from within a runtime" when
  `graphicle serve` or another async caller drops it; the store goes on
  with a new connection.

### Fixes

- `graphicle-graph extract --no-cluster` with a new `--exclude` writes the
  graph without the excluded files instead of leaving the outputs untouched
  (#26, by @dajiaohuang).
- The MCP config extractor reads VS Code's `.vscode/mcp.json`, whose
  servers are under a root `servers` map (#25, by @dajiaohuang).
- `chunks` counts a document of which only some passages were kept as left
  out in its coverage report (#24, by @dajiaohuang). With `prefer: newest`,
  a document the passage bound cuts is both kept and left out, so
  `omitted_documents_are` is then `earliest_listed`, where it was `oldest`.
- `sync.abort` reports `"aborted": false` when the sync was not pending or
  preparing, or does not exist (#27, by @dajiaohuang).
- The global graph hashes its input files in 64 KiB chunks instead of
  reading each whole file into memory (#28, by @dajiaohuang).
- The store-load benchmark writes valid JSON (`null`) for the percentiles
  of a phase with no samples (#23, by @dajiaohuang).
- A graph build reuses its source cache when the cache lock is held only
  for a moment (a child process that copied the lock file's descriptor
  holds it until it starts its program): it tries again for up to 250 ms
  before building an isolated temporary tree.

### Known issues

- On macOS, the test of the SQLite write-ahead-log limit
  (`sqlite_wal::the_write_ahead_log_stays_bounded_under_constant_reads`)
  can fail: the first checkpoint finds readers, and the log grows past the
  test's margin during the 8-second pause that follows. Its message now
  says how many checkpoints found readers.

## 0.1.15 - 2026-11-10

Every crate is at 0.1.15, and `graphicle --version` prints
`graphicle 0.1.15 (core)`. The Python and TypeScript SDKs are at 0.1.15 too.

The code-graph engine takes in the changes of Graphify 0.9.96 to 0.9.103
(16218bfc); 0.1.14 followed 0.9.95. The port ledger is pinned to 0.9.103,
and its module-by-module comparison against that release has not been run
yet: `migration/FILES.json` lists the 97 application modules as pending.
No speed or graph-size figures are claimed for this release; the published
comparison is still the one of 0.1.11 against Graphify 0.9.100.

### Security

- The bundled SQLite is now 3.54.1 (rusqlite 0.41.1, libsqlite3-sys
  0.39.1), for CVE-2026-119375 (RUSTSEC-2026-0459): SQLite before 3.54.0
  can return stale bytes from the process's memory when it opens a
  database file together with a `-wal` file of a different page size.
  Graphicle is exposed only when it opens a SQLite store and `-wal` file
  that a less trusted party could have written; its own data folder is
  private to your user. 0.1.14 and earlier bundle an affected SQLite.

### After upgrading

- The AST cache schema goes from 10 to 11 for the new extraction rules,
  and cache keys now keep the case of a path on every platform. The first
  `update` after upgrading extracts every file again; later ones use the
  cache as before.
- To get the new Claude Code hook that restores the nudge budget after a
  compaction (below), run `graphicle graph install --platform claude`
  again.

### Updates: only the files that changed

- `update` re-extracts only the files whose content differs from the
  manifest, plus those that left the disk (Graphify 0.9.102, #4740). An
  explicit path list wins; `--force`, or a missing or empty manifest, keep
  the full rebuild.
- An incremental update needs a baseline: a rebuild that stamps the
  manifest also records the engine build, the settings and the
  configuration above the root in `.graphicle_update_base.json`. Another
  engine build, other settings or a manifest another command wrote take
  the full rebuild.
- The early stop of 0.1.13 runs first and is unchanged. An update whose
  manifest shows no changed file takes the full update, which records the
  early stop; an incremental update that finds nothing to change records
  it too when a record vouched for the graph it started from.
- A contended incremental request leaves `.pending_incremental` for the
  next holder instead of being dropped or turned into a full rebuild.
- The resolution context handed to re-extracted files keeps the newer
  resolver markers of unchanged files, so a member call on a method's
  result, a Go struct field or a C++ qualified name in a changed file
  still resolves through an unchanged one.
- A code-only graph (`extract --code-only`) stays code-only through hook,
  `update` and `watch` rebuilds (#4923).

### Extraction

- **Python:** member calls bind the method they spell (#4734); a local
  bound to a method's result is typed from its return annotation (#4726);
  imports resolve across namespace packages under `src/` (#4933); a
  dispatch table of `module.func` values links each function as an
  `indirect_call` (#1566); a call on a module-level instance resolves
  through its class; a builtin-named call (such as `NotImplementedError`)
  binds a project symbol only when the file imports it (#4989); a call
  inside `_main` is credited to `_main`, not `main` (#4994).
- **JavaScript and TypeScript:** nested functions stay scoped; CommonJS
  `require` and `module.exports` forms are imports and exports, so
  `class A extends X` reaches a required class (#4688); a member call
  through a default-imported object binds the object's method (#4963);
  relative imports with `?query` or `#fragment` resolve (#4860); an
  `import(...)` in a type position is no runtime dependency (#4992); a
  temporary parse repairs typed tagged templates and import-qualified
  generics the grammar fails on.
- **Go:** calls in package-level `var` initialisers belong to the file
  (#2360); method values passed as arguments and reached through
  receiver fields are `indirect_call` edges (#1566); struct fields
  declared in a sibling file type `s.field.M()` (#3368); receiver
  bindings are lexical, a `pkg.T` receiver binds only to the `T` at the
  imported path, and calls through an interface method reach the types
  that satisfy it (#4962).
- **Rust:** a `use` is scoped to the crate it names (#4699, #4712); a
  module-qualified call binds only to a free function of the caller's
  crate at the path the qualifier names; calls inside macro arguments
  bind.
- **C++:** member-call receivers are typed from parameters and fields as
  well as locals, and names typed two ways are dropped as ambiguous
  (#3215); qualified out-of-line definitions bind only to the class the
  file includes.
- **C#:** methods are labelled `Owner.Name()` in the graph (#4883);
  preprocessor directives are blanked before parsing and derailing
  `#if` branches are dropped, so later members keep their owner.
- **Solidity:** `emit`, `revert` and `require(c, Err(..))` link to the
  event or error, and `Lib.f()` calls bind through the library, contract
  or interface the file declares or imports.
- **Java and Kotlin** share one package and type index, so imports,
  inheritance and calls cross the two languages (#4874); Kotlin
  overloads are one target and `init` blocks belong to their class
  (#4935).
- **PHP:** `Scope::MEMBER` in initialisers and defaults references the
  class it names (#4648); Markdown code spans recognise
  `App\Services\Mailer` and `Mailer::send()` (#4610).
- **YAML** keys keep their written spelling (`on:` stays `on`, #4784),
  and in a `<<: [*a, *b]` merge the earlier map wins, as the YAML merge
  spec says.
- Smaller fixes for Zig, Dart, Robot, VB.NET, Razor, COBOL, Blade,
  Pascal, SystemVerilog, CommonMark, Fortran, OCaml, PowerShell, Common
  Lisp, Scala 3, R, Elixir, Terraform and pnpm workspaces.
- A declaration whose id would equal its file's id gets a unique one, and
  a reference never resolves to the file's own id (#4854).
- `detect` warns when at least 20 files, and at least a fifth of those
  seen, have no extractor (#2942).

### Graph build and queries

- When two edges with one relation collapse, the weaker copy is kept in
  the winner's `also_seen` list (#4881); a two-file import cycle is
  stamped so `find_import_cycles` still sees it (#4839).
- `path` ends with the path's confidence, the tier of its weakest hop,
  and reports the weakest of equally short routes, so the confidence
  never overstates the connection (#4881, #4885). A `Type.Member` query
  resolves to the member (#4884).
- `query` weighs tests, documents and configuration files lower unless
  the question asks about them, answers file by file, and takes
  `--depth N` (1 to 6); `.graphiclerc` can set `query_budget` and
  `query_depth`.
- `affected` and `query --seed` resolve `path::Symbol` and dotted Python
  names as `explain` does, and `affected` exits 3 for an ambiguous name
  and 4 for no match (#4792).
- A semantic node with evidence of its own (rationale, source URL,
  author) keeps its id when a fresh AST node collides with it, and the
  write guard refuses a graph that empties such a node's provenance
  (#4896, #4927). Folds into AST twins are no longer counted as losses
  (#4778, #4940, #4955).
- A file split into slices is checkpointed only once every slice has
  returned (#4943); a linked worktree whose main checkout is inside the
  scan root is excluded, and its old records are evicted (#4683, #4912).
- The tree view caps every directory's children while keeping full
  totals (#4766); `extract` reports what the ignore rules skipped;
  `explain` and the wiki list every parallel relation.
- Credential redaction covers more shapes: tokens glued to identifiers,
  whole PEM private-key blocks, Slack refresh tokens, short JWTs and URL
  user info.

### Hooks, installs and models

- A Claude Code install also registers a `SessionStart` hook for
  compactions that restores the per-session nudge budget, since the model
  loses the earlier nudges while the session id stays.
- Bash file reads (`cat`, `head`, `sed -n` and the like) of a graphed code
  file get the read nudge; they are never denied.
- Hooks keep working under an exported `CDPATH` (#4977); a file whose
  content still matches its manifest row is not flagged stale by its
  modification time; strict mode also covers the first `Grep` of a
  session.
- A global OpenCode install writes its plugin to `~/.config/opencode`
  (#3398); a project install for Pi writes `.pi/skills` (#5011); a
  user-scope Gemini install writes `~/.gemini/skills` on every system
  (#2800); a global uninstall removes the skill registration it added to
  `CLAUDE.md` or `CODEBUDDY.md`, never a hand-written section.
- The Claude extraction backend marks its system prompt cacheable
  (`GRAPHICLE_CLAUDE_PROMPT_CACHE=0` turns it off; #4835); cached tokens
  still count in `cost.json`.
- Before a protected graph is overwritten, the daily backup is reused
  only when it holds every artifact beside the graph (#3769).

### Repository

- A root `Dockerfile` builds the MCP server image that registries such as
  Glama run: it installs the latest released Linux build, prepares an
  empty data folder and starts `graphicle mcp` over stdio. Since 0.1.14,
  `graphicle mcp` refuses to start without a data folder, so such a build
  could not list the server's tools.
- The README no longer mentions the hackathon or shows the excalidraw
  flow picture; [docs/flow.md](docs/flow.md) still describes the flow.

## 0.1.14 - 2026-11-08

Every crate is at 0.1.14, and `graphicle --version` prints
`graphicle 0.1.14 (core)`. The Python and TypeScript SDKs are at 0.1.14 too.

### After upgrading

- Nothing to do if you do not set `GRAPHICLE_DATABASE_URL`: the store
  stays one SQLite file, `reviews.sqlite3`, with the same tables as
  0.1.13, and no database server is needed.
- To move a data folder to PostgreSQL, set `GRAPHICLE_DATABASE_URL` and
  run `graphicle --data-dir FOLDER import-sqlite` once. See
  [docs/configuration.md](docs/configuration.md#the-store).

### Storage: PostgreSQL as an optional store

With `GRAPHICLE_DATABASE_URL` set, Graphicle keeps new stores in
PostgreSQL 16 or newer, one schema per data folder, named in the
folder's `postgres.json`. Andrei Merlescu wrote the PostgreSQL store,
its connection layer, `import-sqlite`, the backup archive and the load
harness (#19).

- A server on another machine is reached only over TLS, with its
  certificate and host name checked; `sslmode=disable` to such a server
  is refused unless `GRAPHICLE_DATABASE_ALLOW_PLAINTEXT=1` is set. A
  Unix socket or localhost needs no TLS.
- The address and password never appear in errors, logs or files
  Graphicle writes. Test commands that `fix` runs do not inherit the
  address, and the other programs Graphicle starts (Git, the graph
  engine, the document worker and helpers, the browser opener) inherit
  neither it nor `PGPASSFILE`. Graphicle reads a password file (`~/.pgpass` or `PGPASSFILE`)
  as libpq does, so the password can stay out of the address.
- Graphicle needs a role that may create schemas in its database and
  nothing more: no superuser. Every connection's `search_path` names
  only the data folder's schema, and restore loads only into it. A table
  that a backup has and this version does not create is created with
  plain column types only (such as `bigint`, `text`, `double precision`,
  `bytea`, `boolean`, `jsonb`, or arrays of them); a backup that gives
  anything else, such as a `CHECK` or `DEFAULT` clause, is refused
  before the data folder is made, so a backup file cannot run database
  functions while it loads.
- Sessions get a statement timeout (600 seconds by default,
  `GRAPHICLE_DATABASE_STATEMENT_TIMEOUT`) and are ended when idle in a
  transaction for 10 minutes.
- `graphicle import-sqlite` copies a data folder's SQLite store into
  PostgreSQL once, from one snapshot of the file; the SQLite file is
  left as it is. It runs only with `GRAPHICLE_DATABASE_URL` set. It
  refuses a SQLite store that has a table or column this version does
  not know, or that needs a newer Graphicle. Until the copy has
  committed, the folder's `postgres.json` marks the new store
  unfinished and every command refuses it, so a copy that fails or is
  stopped (Ctrl-C, a kill, a reboot) never leaves a store that opens
  empty. The refusal says which command left it and how to replace
  it: `import-sqlite` again for an import (the SQLite file is
  untouched), the same `restore` again for a restore. `restore` loads
  into a store marked the same way. A second import or restore on the
  folder is refused while the first is still copying.
- With `GRAPHICLE_DATABASE_URL` set, a data folder that has only
  `reviews.sqlite3` is refused by every command, read-only ones too,
  until it is imported.
- Deletion receipts say `storage.secure_delete: true` on SQLite, which
  overwrites deleted rows and then truncates its write-ahead log, and
  `false` on PostgreSQL, which cannot: a deleted row's bytes stay in the
  table's free space until reused, in the server's write-ahead log until
  it recycles the segment, and in any WAL archive or base backup.
  Graphicle vacuums the store's tables after a deletion; keep the
  database on an encrypted volume and expire archives if deleted data
  must not be recoverable.

### Storage: SQLite under constant reads

- The write-ahead log no longer grows without bound while readers are
  always in flight, as long as reads are short, well under the 2
  seconds a checkpoint waits.
  SQLite's own checkpoint could copy pages back but
  never restart the log, so it grew by everything written (8.3 GB on one
  service). The store now checkpoints and truncates the log once it
  passes 64 MiB, waiting at most 2 seconds for readers; a process runs
  one such checkpoint of a store at a time, however many times it opened
  the store, and pauses 8 seconds after one that found readers, so
  other writers wait at most 2 seconds for it. A checkpoint also waits
  for reads that start during its wait, so reads that each take close
  to 2 seconds can keep it from finishing, and a long read, such as a
  backup or a long request, keeps every checkpoint from cutting the log
  back while it runs; the log then grows by what is written meanwhile. This bounds the log between write
  transactions, not within one: a single large write, such as storing
  the code graph of a large project, still grows the log by what it
  writes until it commits.
- A request no longer waits for the write lock to be counted against
  its workspace's request budget. When the lock is not free within 50
  milliseconds, the server checks the budget with a read, serves the
  request and holds the count in memory until its next write. A budget
  is never exceeded by the requests one server process admits; two
  processes serving one data folder at once can exceed it by the counts
  the other holds. A killed process loses its held counts. The usage
  report lists unwritten counts as `unrecorded_requests`.
- An MCP message no longer takes the write lock to check that its
  project exists, and neither do the `graph_as_of`, episode and
  cross-project edge tools: they read a snapshot.
- `write_lock` in a project's status also counts waits of 2 s or more
  for the lock in the store's write transactions (`slow_waits`,
  `longest_wait_seconds`, `longest_wait_at`). Migrations, request
  counts, metering, offboarding and backup loads take the lock on their
  own, and their waits are not counted.
- Measured with `bench/store-load` on one Databricks serverless machine
  (AMD EPYC 9V84), Graphicle under `taskset` on 6 CPUs while a second
  process indexed 25,543 files, one run per case. With no readers,
  indexing finished and the code graph was ready in 134.2 seconds
  before the SQLite changes above and in 136.3 seconds with them. With
  33 MCP clients each reading as fast as it could, the server answered
  25.4 reads a second and 9 of 30,099 reads failed, none of them
  "database is locked"; before the changes, the indexer itself failed
  with "database is locked" after 297 seconds. The graph is built by
  one thread that shares the 6 CPUs with the threads serving reads, so
  the graph build alone took 573 seconds under that load, against 108
  seconds with no readers and 199 seconds with reads held to 15 a
  second. That last case was run with a load harness option that is
  not shipped in `bench/store-load`: a rate cap added for this
  measurement. Graphicle has no setting that limits reads; if the graph
  must be ready sooner while clients read, have fewer clients reading at
  once or give the server more CPUs.

### Fixes

- Reads during indexing on SQLite no longer fail with "database is
  locked" because their request count waited for the write lock (see
  above).
- A code graph build that runs while the store is busy keeps its job.
  Its lease renewal waited at most a second for the write lock and was
  skipped otherwise, so under constant reads the 240 second lease could
  run out and a second process built the same graph again from the
  start. A renewal now waits up to 5 seconds and retries 5 seconds
  later.
- `restore` of a PostgreSQL backup no longer creates a table with the
  column types the file gives whatever they are: a type that carried a
  `CHECK`, `DEFAULT` or `GENERATED` clause ran functions of the file's
  choosing in the database as the rows loaded. Only plain type names
  are accepted, checked before the data folder is made.
- An `import-sqlite` or `restore` that was stopped during its copy no
  longer leaves a data folder whose PostgreSQL store opens empty beside
  the SQLite file, and the same command can be run again to replace the
  unfinished store, never one whose copy is still running (see above).
  An empty `postgres.json`, left by a process stopped while creating it,
  is refused instead of being filled by whichever process opens it
  next; the refusal says to remove only that file.
- `import-sqlite` no longer drops, without a word, the data of a column
  that this version does not know, and no longer copies a store that
  needs a newer Graphicle.
- A PostgreSQL store whose creation failed part way, for example in a
  migration, no longer leaves its schema behind in the database.
- Git, the graph engine, document helpers and the other programs
  Graphicle starts no longer inherit `GRAPHICLE_DATABASE_URL`, which may
  hold the database password, or `PGPASSFILE`.
- Read-only commands, such as `graphicle graph`, no longer use a data
  folder's SQLite store when `GRAPHICLE_DATABASE_URL` is set; they
  refuse it until it is imported, as the other commands do.
- Two stores of one SQLite data folder opened in one process share one
  write-ahead log checkpoint and its pause, instead of each running its
  own.
- The Python SDK's `Client.from_session()` finds the session on Windows,
  in `%LOCALAPPDATA%\Graphicle` as the program keeps it, instead of
  looking under `~/.local/share` (Wu Shuwen, #20).

### Docs

- docs/configuration.md describes the store choice, the PostgreSQL role,
  connections, credentials, locks, backups and deletion, and the bound
  on request budgets on SQLite.

### Packaging

- `server.json` at the repository's root is the MCP Registry entry of
  0.1.13, the latest listed release (it named 0.1.12).
- New direct dependencies of the program, for the PostgreSQL store:
  `postgres` 0.19, `r2d2` 0.8, `bytes` 1, and for its TLS `rustls` 0.23
  (ring), `rustls-native-certs` 0.8 and `tokio-rustls` 0.26. The licence
  pages list them.

### Added

- `bench/store-load/`: a load harness that indexes a large repository
  into a store while 10 to 33 clients read from it over MCP. It records
  read latency and failures, memory, WAL size and fsyncs.

## 0.1.13 - 2026-11-05

Every crate is at 0.1.13, and `graphicle --version` prints
`graphicle 0.1.13 (core)`. The Python and TypeScript SDKs are at 0.1.13 too.

### After upgrading

- Run `graphicle sync` once in each project, as after 0.1.12: the saved
  graph and the query file are keyed to the program's build, so the first
  sync writes both again.
- The first `graphicle-graph update` after upgrading is a full one: the
  extraction cache's schema moved on, and the early stop below needs a
  record that only a full update writes.

### Faster updates

- `graphicle-graph update` stops early when nothing has changed since a full
  update that itself changed nothing. That update records, in
  `.graphicle_build_state.json` in the output folder, the size, modification
  time and (on Unix) status-change time and inode of every file it scanned,
  of the configuration files around the project, and of every file the
  extractors read outside the scan, such as a C header in an ignored folder
  or a Sphinx `conf.py` above the project. The next `update` scans the
  project, compares, and if nothing differs prints "No relevant changes" and
  keeps the graph. Anything it cannot prove the same takes the full update:
  a file edited while an update runs, a JavaScript workspace above the
  project, `--precise`, or an extractor that walks the tree without the
  ignore rules (Pascal and C# project files). See `docs/configuration.md`.
- Measured on one cloud machine with 8 CPUs and 8 workers, an update with
  nothing to change took, as the median of 5 runs, 15.7 s on kubernetes
  v1.37.1, 1.02 s on react v19.3.0 and 0.25 s on redis 8.10.2, against
  164.8 s, 22.6 s and 3.40 s for 0.1.12's full update (median of 3), with
  the same outputs.
- A file whose content always fails to extract (a JSON or YAML file over the
  size limit, a YAML file the parser refuses, a binary Delphi form) no
  longer keeps the early stop away; a read error, a timeout or an extractor
  that stopped still does.

### Project wiki

- `graphicle wiki build` has a model write one article per area of the code,
  with an index of one-line summaries, in `.graphicle/wiki/written/`. Each
  paragraph cites files and lines, and a citation must fall on lines the
  model was shown, or the paragraph is dropped and counted.
  `graphicle wiki update` rewrites only the articles whose code, docs or
  reviewed memories changed. Calls are capped by `--max-cost` (1 USD by
  default) and the profile's caps, logged in `graphicle usage`, and priced
  first with `--dry-run`. Captured sessions are never sent.
  `graphicle wiki hook on` adds an optional post-commit update with its own
  cap. See `docs/wiki.md`.
- `graphicle wiki check` lists, with no model, doc passages whose named code
  changed since they were written, stale memories, wiki citations that no
  longer hold and areas of the code with no doc or article. With a model it
  proposes corrections: a doc's as a patch file, a memory's in the approval
  queue. It never edits your files.
- The wiki was tested against local stand-in models; no live model run is
  part of this release.

### Fixes

- Doc links flag a passage whose named function changed after the passage
  was written, in `graph.doc_links` and as a note on recall excerpts.
- An output folder given by a relative path that leads outside the project
  (`GRAPHICLE_OUT=../out`) now gives one graph, as an absolute one has since
  0.1.12.
- A deleted Office document takes its nodes with it, wherever the output
  folder is.
- `extract` after `update` no longer warns that it kept nodes "fail-closed"
  for a converted Office document the scan lists.

### Docs

- The README's benchmarks gain a chart of an update with nothing to change,
  0.1.13 against 0.1.12, with the numbers above.

### Packaging

- `server.json` at the repository's root is the MCP Registry entry of
  0.1.12, the latest listed release (it named 0.1.11).
- `deny.toml` in graphicle-graph and graphicle-memory ignores
  RUSTSEC-2026-0441: pin-utils, which the AWS SDK of the bedrock feature
  brings in, is unmaintained, with no known vulnerability.

## 0.1.12 - 2026-11-03

Every crate is at 0.1.12, and `graphicle --version` prints
`graphicle 0.1.12 (core)`. The Python and TypeScript SDKs are at 0.1.12 too.

Everything new in 0.1.12 was written during Meta's Global AI Developer
Hackathon.
[HACKATHON.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.12/HACKATHON.md)
lists it with when it was written.

### After upgrading

- Run `graphicle sync` once in each project, as after 0.1.11: the saved
  graph and the query file are keyed to the program's build, so the first
  sync writes both again.
- On Windows, if you set `GRAPHICLE_MAX_WORKERS=1` to get past the crash
  below, remove it: extract and update use all their workers again.

### Fixes

- On Windows, `graphicle-graph extract` and `update` no longer exit with
  0xC0000005 (an access violation) once they split their work across worker
  threads, which a file with a few tens of symbols was enough to start. The
  crash came from mimalloc 3.3.2, most likely microsoft/mimalloc#1306, so
  the Windows programs now use the system allocator, as the macOS programs
  have since 0.1.1. Linux keeps mimalloc. Reported by Michael George in #18,
  with the cases that reproduced it.
- `graphicle fix`: a second run on the same issue that starts within the
  same second as the first takes the next free worktree folder (`-2`, `-3`
  and so on), as the branch name already did. Before, it stopped with git's
  "already exists".
- `graphicle fix` applies the model's edits to files whose lines end in
  CRLF, as Git for Windows checks them out, and those files keep CRLF.
  Before, every edit whose search text spans a line break was refused there
  with "the search text is not in the file as it is now". An edit takes the
  file's line breaks when all of them are CRLF or all are LF; a file with
  both, or with none, takes an edit as it is written (`docs/fix.md`, step
  4).
- With the output folder outside the project, given by an absolute path in
  `GRAPHICLE_OUT`, the nodes of Office documents no longer depend on where
  that folder is. Each `.docx` and `.xlsx` file is converted to a Markdown
  file in the output folder, and the ids of its nodes were taken from that
  file's path, so two output folders gave two graphs with the same counts;
  the 0.1.11 benchmarks found three graphs of pandas this way. The ids now
  come from the converted file's name, which is hashed from the document's
  path in the project, so they change once, at the first
  `graphicle-graph update`, or `watch` or hook rebuild, after upgrading.
  Graphs without Office documents or Google Workspace shortcuts, and graphs
  in the default output folder (`.graphicle` in the project), are unchanged.
  An output folder given by a relative path that leads outside the project
  (`../out`) still names them by that path.
- `graphicle-graph watch` of a subfolder (`watch src`) keeps the nodes of
  Office documents in its incremental rebuilds. Before, with an output
  folder more than three folders up, it dropped them until the next full
  update.

### Dependencies

- zip 9.2.2 and calamine 0.38.0, for RUSTSEC-2026-0367, -0368, -0369 and
  -0429 and GitHub's zip advisories of 28 and 29 October, one of them
  critical (GHSA-m665-v7pm-7grj, fixed in zip 9.0.5, the lowest zip the
  crates now accept). `deny.toml` no longer makes exceptions for them, and
  the third-party licence pages list the new versions.
- calamine 0.38 reads two kinds of legacy `.xls` file more correctly: the
  rows of an embedded chart no longer appear in its sheet, and BIFF5
  rich-text strings keep symbols such as `•` and `’`.

### Hosted demo

- `demo/modal_app.py` runs the hosted demo on Modal: an image with the
  v0.1.10 release's binary and the checkouts, a Volume with the data folder,
  and `server.py` scaling to zero, live with the Meta key's secret or,
  without it, showing the recorded answers (`demo/README.md`, "Modal").

### Docs

- The README opens with "Graphify, ported to Rust. Plus memory." and the
  live flow from a bug on the screen to a tested fix, and gives the
  13-codebase results as bar charts of time and peak memory.
- `docs/benchmarks.md` gives Graphicle 0.1.11 against Graphify 0.9.100 on
  one Linux machine: updates after 30 recent commits in three repositories,
  and the time and peak memory of three operations on 13 codebases. Its note
  on pandas' three graphs now gives their cause, fixed above.
- HACKATHON.md calls the pack, `ask --pack` and `plan` written before the
  kickoff first drafts, and says that every change to them after it is event
  work.
- `docs/fix.md` and `graphicle fix --help` say that the test command runs
  with `cmd /C` on Windows, not `sh -c`, so a test command written for sh
  does not run there as it is written; `docs/flow.md` and
  `graphicle see --help` say the same of its driver.

### Packaging

- `server.json` at the repository's root is the MCP Registry entry of
  0.1.11, the latest listed release (it named 0.1.10).
- `graphicle-graph`'s NOTICE says that the program uses mimalloc as its Rust
  allocator on Linux only.

## 0.1.11 - 2026-11-02

Every crate is at 0.1.11, and `graphicle --version` prints
`graphicle 0.1.11 (core)`. The Python and TypeScript SDKs are at 0.1.11
too.

Everything new in 0.1.11 was written during Meta's Global AI Developer
Hackathon.
[HACKATHON.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.11/HACKATHON.md)
lists it with when it was written.

### After upgrading

- Run `graphicle sync` once in each project, as after 0.1.10: the saved
  graph and the query file are keyed to the program's build, so the first
  sync writes both again.

### `graphicle fix`

- A long test output keeps the lines that report failures. When a round's
  test output is longer than the 6,000 bytes that go back to the model, the
  round keeps the lines that report failures from the part that is cut
  (lines with `FAIL`, `×`, `AssertionError`, `Error:`, `panicked`,
  `Traceback`, `error[E0425]:`, `expected` or `received`, and the like),
  each once and at most 2,400 bytes of them, then a `[...]` line and the
  output's end. Before, only the end was kept, so a runner that prints its
  failures before a long dump, as vitest does before the DOM it compared,
  sent the model the dump without the assertion. While the test runs, each
  output stream holds up to 128 KiB, then drops whole lines from its start
  down to about its last 64 KiB; the lines that report failures are read in
  all that it holds and in what it drops, so an output of 64 to 128 KiB
  keeps an assertion it printed first. Terminal colour codes are removed
  from the output; the values of the model keys are still hidden in it.
- The next round reads the files that the failure and the model name. After
  a failed round, the next round's request adds, after the diff, the files
  that the test output (or the reasons the edits were refused) names, that
  the model's explanation and edits name by path, and that define a code
  name the explanation gives (found in the project's code graph), when the
  pack does not hold them whole: at most 6 files and 24,000 tokens a round,
  counted as the pack counts, read from the worktree, and only files the
  project's last sync holds, inside the project. Without `--budget`, the
  files take only the room the round's request has left after the pack, so
  the round is sent with the same pack and its start can stay in the
  provider's prompt cache. The instructions tell the model that a file it
  names this way is added to the next round. Each round's JSON report
  lists what its request added and why under `context`, with what was left
  out; the readable report lists the added files under each round. A round
  whose request does not fit the model's input limit with its files goes
  without them: the readable report lists them as not added, and the next
  round adds them only when the failure or the model names them again.
  Before, a file the pack did not hold stayed out of every round. See
  `docs/fix.md`.

### Fixes

- `graphicle ask` answers when the model cites more passages than an answer
  keeps. An answer keeps at most 12 citations and 20 unanswered parts (and,
  with the `grounded-v3` contract, its limit of reading notes). A reply
  with more, which a broad question can draw, failed the job with "Model
  output does not match the workflow contract". The reply now keeps its
  first 12 citations and first 20 unanswered parts, and the job's result
  gives, under `trimmed_to_cap`, how many the model returned and how many
  were kept. An answer's text never refers to a citation by its number, so
  nothing in it points at a citation that was cut. `--workflow reflect`
  keeps its final reply the same way. (reported in #17)
- `graphicle ask --workflow reflect` goes on when the model asks to read a
  source the answer does not have, such as a path it guessed from the code
  or a file that `sync` leaves out. The read is skipped, the job's trace
  records it with `"unavailable": true`, the next step reads that note, and
  the answer comes from the sources that could be read. Before, the job
  failed with "Reflection requested an unavailable source". (reported in
  #17)
- `graphicle ask --pack`, `plan`, `fix` and `review` use a model key saved
  in the app (`graphicle open`, then Connections), as `ask` and `doctor`
  do, for the call and for the provider's token count. Before, they read
  the key only from an environment variable and failed with "Provider
  credential unavailable; workspace credentials require the service
  worker". A key in an environment variable is read as before. `fix` hides
  a key saved in the app in the test output that goes back to the model
  and into its report, as it hides the keys in variables. (reported in #17)

### The flow and its docs

- `demo/flow/flow.py` uses Muse Spark for computer use by default
  (`--see-model spark`). On 30 October 2026 Muse Wonder answered the
  computer tool with HTTP 400 "Unsupported tool type" on the key we tested,
  and Muse Spark 1.3 ran it. `docs/flow.md` and `demo/README.md` describe
  the live runs. The Muse Code docs describe the plugin's first live
  session (Muse Code 1.4.14, 30 October 2026, with 0.1.10's plugin): Muse
  Code ran four of its six hooks and called its `pack` tool, but stopped its
  session-start hook, whose output passed the 16,384 bytes Muse Code takes
  from a hook, so the session started without Graphicle's session-start
  context (fixed below, under Muse Code plugin).
- The flow's check keeps its budget when the fix runs on another profile.
  With computer use on Muse Spark and the fix on Muse Wonder, the check took
  the computer-use profile's cap less everything the run had spent, so a fix
  that cost more than that cap left the check a cent and the binary refused
  its call. The check's budget is now its profile's cap less that profile's
  own calls.

### Muse Code plugin

- The session start stays within Muse Code's limit on a hook's output. Muse
  Code takes at most 16,384 bytes of what a hook prints and reads none of a
  longer output: in the plugin's first live session (Muse Code 1.4.14, 30
  October 2026), the session start printed more than that, Muse Code
  stopped it, and the session started without Graphicle's session-start
  context. The session start now prints at most 14,000 bytes for Muse Code.
  When the map and the memories do not fit together, it leaves out parts of
  the map first, in the order a pack over its budget drops them (its least
  connected files first, then its documentation, folder map and
  architecture summary), then the whole map, then the memory's last lines
  (recent turns before memories), never the line on when to use Graphicle,
  and ends with a line that says what was left out and which tool returns
  it. Claude Code and Codex get the same output as before. This is tested
  against the stand-in `muse` program, not yet in a live session.
- Muse Code's session map is 2,500 tokens by default and at most 3,500
  tokens (8,000 and 100,000 before), and it lists the most connected files
  first.
  Measured on 31 October 2026, a map of 2,500 tokens took 8,464 bytes for
  Graphicle's own Rust code and 10,580 bytes for its Python tools, which
  leaves room for the memories; at 8,000 tokens the same maps took 27,551
  and 33,570 bytes, more than Muse Code's limit on their own.

### Benchmark kits

- The whole-repository benchmark's model runs, which 0.1.10's kit was
  written for, were made on 30 October 2026. Their results are not in
  this release.
- `bench/whole-repo/run.py` gains a `fireworks` profile for Muse Spark Open
  on Fireworks' serverless API (chat completions, key from
  `FIREWORKS_API_KEY` or `--key-file`). The run's session id goes in the
  `x-session-affinity` header and the `user` field, the two hints Fireworks
  documents for its prompt cache, and the cached tokens come from the usage
  or, when it has none, from the `fireworks-cached-prompt-tokens` header.
  `prices.json` has the model's Fireworks prices.
- `bench/muse-code/` reads the events of Muse Code 1.4.14: an event's name
  is in `payload_type`, the model calls and tokens come from the one
  `run.usage` event at the end of a run, and the answer from
  `run.terminal.completed`. Before, the kit counted no calls and no cost
  for a 1.4.14 session. With 1.4.14 the kit's cost caps (`--run-cap`,
  `--day-cap`) can act only after a run, since the usage arrives at its
  end.

### Packaging

- libz-sys 1.1.31 (from 1.1.29, through flate2). RUSTSEC-2026-0418, a build
  script that prints the whole build environment when built with cc 1.6.0
  or later, no longer applies, and `cargo deny` checks every crate without
  an exception for it. The locks keep cc 1.4.7.

## 0.1.10 - 2026-10-30

Every crate is at 0.1.10, and `graphicle --version` prints
`graphicle 0.1.10 (core)`. The Python and TypeScript SDKs are at 0.1.10
too.

Everything new in 0.1.10 was written during Meta's Global AI Developer
Hackathon.
[HACKATHON.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.10/HACKATHON.md)
lists it with when it was written.

### After upgrading

- Run `graphicle sync` once in each project, as after 0.1.9. The saved
  graph and the query file are keyed to the program's build, so the first
  sync writes both again. Until then a question reads the code graph from
  the store, and on a project of 2,000 files or more the prompt hook gives
  only the files that define the code names a prompt gives.
- The first check of a folder that an earlier version synced finds its
  HTML files changed, though nothing on disk changed, so the next command
  that reads the project (such as `graphicle pack`, `ask`, `context` or
  `status`, or an MCP tool call) syncs them again as they are (see the
  first bullet of Fixes). A folder with more than 200 such files, or one
  whose sync is slow, gets a note to run `graphicle sync` instead; with
  `freshness` set to `off`, run `graphicle sync` yourself.
- A reviewed project memory that cites a folder's HTML file goes stale
  after that sync, because the page's stored text changes from its words
  to its markup. Review those memories in the app (`graphicle open`,
  under **Memory**).
- In the GitHub Action of `graphicle review`, set `graphicle-version` to
  0.1.10, and `graphicle-sha256` to the SHA-256 of 0.1.10's archive for
  the runner (in the release's `SHA256SUMS`): the escaping under Fixes
  comes from the program the Action installs.

### Whole-repository packs

- Packs in the standard layout hold their top-ranked files whole more
  often. In a pack of 32,768 tokens or less, the first ranked file goes in
  whole when its estimated size fits in half the budget; in a pack of
  131,072 tokens or more, the first two go in whole when each one's
  estimated size fits in a quarter of it. The estimate comes from a file's
  size in bytes, not from the tokenizer. This changes `graphicle pack`, the
  MCP server's `pack` tool (32,000 tokens by default), and the packs of
  `ask --pack`, `plan` and `fix`, which use the standard layout by default.
  The default budget of `graphicle pack`, 128,000 tokens, stays below the
  second tier, and so do the packs for a model with a 128K window, unless
  a calibration from earlier calls raises their budget past 131,071
  tokens. A pack with pinned passages (`fix --focus`, `review`) keeps the
  per-file caps for every file, so each pinned passage keeps its room.
  This rule leaves packs of 32,769 to 131,071 tokens, and the cache
  layout, as they were.
- Measured without a model, as the share of questions (tasks, on
  SWE-bench Pro) whose pack holds every line that the reference fix
  changes, with tokens counted by the Muse Spark Open tokenizer: 0.1.9
  against a candidate build of 0.1.10 with both changes (whole top files,
  and a folder's HTML files kept as they are, under Fixes), made before
  this release's last fixes, at budgets of 16K to 1M tokens (16,384 to
  1,015,808; the 128K budget is 131,072 tokens, in the second tier). A
  build with those fixes, run again on the development questions, matched
  the candidate except for one question at 256K, whose pack left out one
  file the fix changed.
  - On the 90 held-out questions of the whole-repository benchmark
    (pytorch, vscode and elasticsearch, never tuned on): 26.7% to 34.4% at
    32K, 41.1% to 48.9% at 128K, 47.8% to 52.2% at 256K, 53.3% to 58.9% at
    512K and 58.9% to 64.4% at 1M; unchanged at 16K (21.1%) and 64K
    (33.3%). The mean share of the fix's files inside the pack (whole, or
    as excerpts or outlines) moved by +1.7 points at 16K, -0.3 at 128K and
    -1.1 at 512K, and not at the other budgets.
  - On 633 tasks of SWE-bench Pro's public set (at 1M, the 505 whose files
    hold more than 1M tokens): 10.3% to 15.0% at 16K, 16.7% to 20.4% at
    32K, 29.1% to 29.2% at 64K, 40.8% to 42.3% at 128K, 51.5% to 52.8% at
    256K and 66.5% to 68.3% at 1M, where file-level BM25 holds every
    changed line in 14.2%, 19.0%, 25.9%, 32.7%, 41.5% and 58.0% of tasks.
    The share of tasks with every file the fix changes inside the pack (any
    of its text) moved by -0.8 points at 16K and at 128K, -0.3 at 32K and
    -0.2 at 1M, and not at 64K and 256K. Counting only the files the pack
    holds as text, not as an outline, it fell by 2.1 points at 16K (95%
    interval -3.5 to -0.6) and by 0.3 points or less at the other budgets.
    A diagnosis of 0.1.9 on these tasks chose the directions of this
    change, though not its settings, so they are not an untouched test.
  - On the 200 development questions it was tuned on (kubernetes,
    home-assistant, angular, keycloak and godot): 32.0% to 36.0% at 16K,
    48.0% to 51.0% at 32K, 70.0% to 72.0% at 128K, 76.0% to 77.5% at 256K,
    79.5% to 81.0% at 512K and 81.0% to 82.5% at 1M; unchanged at 64K
    (57.5%). The mean share of the fix's files inside moved by -1.0 point
    at 32K and -0.5 at 1M, and by 0.2 points or less at the other budgets.

  The tables are in
  [bench/whole-repo/results-lines.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.10/bench/whole-repo/results-lines.md)
  and
  [bench/swe-bench-pro/results-e1l.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.10/bench/swe-bench-pro/results-e1l.md).

### Fixes

- A project folder's `.html` and `.htm` files are kept as they are on
  disk. Earlier versions stored the text that html2text extracted from
  them, so `graphicle pack` quoted that text under its own line numbers,
  not the file's, and a `graphicle fix` edit copied from that text could
  fail to match the file. Search and project memory read the same stored
  text, so they now see a page's markup as well as its words, and a hit or
  a quote points at the file's own line.
  - Office files, spreadsheets, PDF, EPUB and images are converted as
    before, and so is HTML that is uploaded or that the Confluence
    connector brings in. The GitHub and Google Drive connectors already
    kept `.html` files as they are.
  - A folder's HTML file that is not UTF-8, such as a Latin-1 or Shift-JIS
    page, or that is larger than `limits.file_bytes` (8 MiB by default), is
    still read as its extracted text, as before, up to
    `limits.document_bytes` (128 MiB by default).
  - An HTML file read as it is counts its whole markup, not just its words,
    toward `limits.project_bytes` (1 GiB by default), so a folder with many
    large pages comes closer to that limit; raise the limit if a sync is
    refused.
  - The notes-first ranking, which is off by default, no longer counts
    `.html` and `.htm` files as notes.
- `graphicle review --format github` and the GitHub Action escape `&`, `<`
  and `>` in the review's text outside code spans and code blocks, so
  markup in a model's comment (an `<img>` tag, or a `<!--` that would hide
  the rest of the review) shows as text in the posted review and in the job
  summary.
- `graphicle pack --format xml`: a file whose lines hold `</file` or
  `</section` (an HTML page's own `</section>`, for example) goes inside a
  CDATA section, so it no longer closes the pack's `<file>` or `<section>`
  element. Other files are unchanged, and the element names stay the same.

### Graph commands

- A `graphicle graph` command that reads the graph file, such as `query` or
  `affected`, now says how to build the file when it does not exist yet
  (reported by Thomas Thomsen,
  [#15](https://github.com/Graphicle-AI/graphicle/issues/15)). Before, it
  stopped with `graph file not found: <folder>/.graphicle/graph.json` and
  nothing more. Now, for the default graph file, the next line gives the
  command to run in that folder, `graphicle-graph extract . --code-only`
  (the same as `graphicle graph extract . --code-only`). The code graph
  that `graphicle setup` builds is in Graphicle's data folder, for the MCP
  server and `graphicle context`; `graphicle graph` reads its own file.

### Model profiles

- A model profile with an API key (`key_env`) can now use plain HTTP to a
  model server on your own network, such as a vLLM host without TLS, when
  you list that server's exact host in the new environment variable
  `GRAPHICLE_PROVIDER_HTTP_KEY_HOSTS` (the same format as
  `GRAPHICLE_PROVIDER_HTTP_HOSTS`; a host listed there also counts as
  listed in the older variable). The key then crosses the network in clear
  text. The variable is unset by default, so such a profile is still
  refused until you list its host; Graphicle prints a one-line warning
  that names such a host when it accepts one, and connectors and sign-in
  still need HTTPS or loopback (asked in discussion #16).

### Benchmark kits

- `bench/swe-bench-pro/` measures, without a model, how often a context
  holds every file and every line that a fix changes, on 633 tasks of
  SWE-bench Pro's public set: the pack, file-level BM25 and the repository
  cut to the same budget (`e1.py`, `e1l.py`, their reports and
  comparisons). It also holds the scripts of the model runs (`e2.py`,
  answers on a sample of the tasks; `c4c.py`, a billed prompt-cache meter;
  `live.sh`), whose results are not in this release. Results:
  [results-e1.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.10/bench/swe-bench-pro/results-e1.md)
  (files, 0.1.9) and
  [results-e1l.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.10/bench/swe-bench-pro/results-e1l.md)
  (lines, 0.1.9 and the 0.1.10 candidate build).
- `bench/whole-repo/lines.py` counts the changed lines that each context
  holds for the whole-repository questions, from each question's pull
  request diff placed on its snapshot, and compares two builds question by
  question:
  [results-lines.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.10/bench/whole-repo/results-lines.md).
- `bench/whole-repo/` gains two arms for its model runs (file-level BM25,
  and the agent with a pack in its first message) and two settings for
  the agent (a cap on the input tokens of all its turns, and Meta's
  hosted tool search), and `score.py` reports the cost per correct answer
  and McNemar's test on hit@1. The model runs have not been made yet.

### Packaging

- `server.json` at the repository's root is the MCP Registry entry of
  0.1.9, the latest listed release (it named 0.1.8). A release's entry is
  committed after its listing, as
  [packaging/mcpb/README.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.10/packaging/mcpb/README.md#steps-at-release-time)
  describes.

## 0.1.9 - 2026-10-28

Every crate is at 0.1.9, and `graphicle --version` prints
`graphicle 0.1.9 (core)`. The Python and TypeScript SDKs are at 0.1.9 too.

Most of what is new was written for Meta's Global AI Developer Hackathon.
[HACKATHON.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/HACKATHON.md)
says what was written before the event and what during it.

### How the new model features were tested

- The new commands that call a model (`ask --pack`, `plan`, `fix`,
  `review`, `pixel` and `see`) were tested only against stand-ins: local
  test servers that answer as the Meta Model API and OpenAI-compatible
  servers do, and `demo/mock_meta.py`. That covers the prompt cache
  requests, the exact counts of `POST /responses/input_tokens`, SAM 3.1 and
  computer use. None of them has called the live Meta Model API yet.
- The Muse Code plugin was tested with a stand-in for the `muse` program,
  not with Muse Code itself.
- The GitHub Action of `graphicle review` was tested with stand-ins for
  `curl`, `graphicle` and `gh`, not on GitHub's runners.
- The hosted demo in `demo/` was tested against `demo/mock_meta.py`. It is
  not deployed.

### After upgrading

- Run `graphicle sync` once in each project, as after 0.1.8. The saved
  graph and the query file are keyed to the program's build, so the first
  sync writes both again. Until then a question reads the code graph from
  the store, and on a project of 2,000 files or more the prompt hook gives
  only the files that define the code names a prompt gives.

### Whole-repository packs

- `graphicle pack [QUESTION]` gathers a project's code for one question into
  one block of text within a token budget (`--budget`, default 128,000, up
  to 2,000,000): a header, a manifest of what is in and the top files left
  out, an architecture summary, the ranked files (small ones whole, large
  ones as symbol excerpts with merged line ranges), callers and callees two
  steps along call edges, tests, docs and more of the repository. It reads
  `graphicle context`'s own ranking and the saved code graph. Formats:
  Markdown, XML, or JSON (`graphicle.pack.v1`, whose chunks' text joined in
  order is the pack). Without a question, an overview. See
  [docs/pack.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/pack.md).
- A pack's ranking is `context`'s, read deeper (3,000 fused passages), with
  two additions: the files of a small folder the question names (by a word,
  a path or module segment, or words joined by `_`) right after the top
  files, and the files that define what the top files use (Go identifiers
  through their imports, Python modules of the same folder). Up to 256,000
  tokens, the ranks past 15 go in as compact excerpts (their passages and
  the first lines of the symbols around them) instead of more of the
  repository by centrality, and no file takes more than a tenth of the
  budget. The manifest lists up to 100 top-ranked files left out.
- A pack's ranking reads an issue without its environment sections (a
  heading below the title that labels the system information, tested
  versions, a `<name> version`, the environment or the operating system, or
  an issue form's question for them) and its `<name> version: <value>`
  lines; a title or a heading that merely names a version stays.
- The first pack after an upgrade writes the project's query file for the
  new build once, and says so; later packs read it.
- The budget is never exceeded: tokens are counted exactly with
  `--tokenizer tokenizer.json` (any Hugging Face tokenizer; the released
  program includes the pure-Rust `tokenizers` library for it), else
  estimated from bytes per token by language, calibrated on Muse Spark
  Open's counts (7% above them in 22 packs of 128,000 tokens), with a
  margin. The same inputs give the same bytes.
- `graphicle pack --layout cache` splits a pack for a provider's prompt
  cache. Its repository part comes first and is the same bytes for every
  question about a commit at the same budget and settings: a header without
  the question, the architecture summary, a map of the folders (files,
  tokens and most connected symbols of each), the files with the most
  connections in the code graph (whole, or the first line of each symbol) and
  the top documentation. The question part follows (a manifest, focus, call
  paths and tests) and never repeats lines the repository part holds: it
  lists the ranked files already there as `in the prefix: path lines a-b`,
  and gives full excerpts to one ranked file per 8,000 tokens of its room
  (each up to two fifths of the room divided among them, or 2,000 tokens
  when that is more) and compact excerpts to the ranks after them.
  `--prefix-share F` (default 0.9) is the repository part's share of the
  budget at most; 1.0 makes a stable pack, where only the question after it
  changes. See
  [docs/pack.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/pack.md#layouts-and-the-prompt-cache).
- The pack JSON records the `layout`, `prefix_share` (cache layout only),
  `prefix_tokens`, `prefix_sha256` and a `part` (`prefix` or `suffix`) on
  every section; the prefix sections' text is the start of the pack's text.
- The MCP server publishes a `pack` tool (default 32,000 tokens, at most
  200,000) after the tools of 0.1.0's server. Claude Code's essential set
  stays five tools; `graphicle connect claude-code --tools all` adds `pack`.

### Ranking for TypeScript, Java and C++

- The pack's ranking was tuned on TypeScript, Java and C++ repositories
  (angular, keycloak and godot) as well as on Go and Python ones
  (kubernetes and home-assistant):
  - it reads an issue without its environment sections, as above, whose
    words (graphics drivers, display servers, package versions) pulled
    unrelated files up;
  - files the question names by a code name (`TextEdit` names
    `text_edit.cpp` and `text_edit.h`, `FormControl` names
    `form_control.ts`, `UserModel` names `UserModel.java`), or by two or
    three of its words in the languages that name files after their classes
    (Java, TypeScript and JavaScript, C and C++), come right after the top
    five files: at most 4 files per name, 4 names and 8 files;
  - TypeScript and JavaScript imports lead to the files that define what the
    top files use: relative paths (an ES module's `./x.js` is `x.ts`), index
    files and `tsconfig` path aliases.
- Measured without a model, as the mean share of the files a fix changed
  that are inside the pack, whole or as excerpts or outlines of their
  symbols (standard layout, tokens counted with the Muse Spark Open
  tokenizer), over the 90 questions of three repositories held
  out from tuning (pytorch, vscode and elasticsearch, 30 each): 58.1%,
  64.3%, 64.6%, 70.9% and 77.9% at budgets of 64K, 128K, 256K, 512K and 1M
  tokens, against 55.8%, 63.6%, 61.4%, 68.0% and 76.8% for the pack as it
  stood before the hackathon. pytorch gained 2.3 to 10.6 points; vscode
  lost 6.6 points at 64K, 0.9 at 256K and 3.3 at 512K. These numbers were
  measured before a later change to how a pack reads an issue's
  environment sections (the rule above). That change leaves the results of
  all 200 development questions unchanged; the held-out questions were not
  measured again. The method is that of
  [docs/benchmarks/whole-repo.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/benchmarks/whole-repo.md#context-recall-without-a-model),
  whose table is of the earlier pack.

### Answers, plans and fixes with Meta's models

- `graphicle config set model meta` writes a Muse Spark profile for the
  Meta Model API (`https://api.meta.ai/v1`, its Responses API, key in
  `MODEL_API_KEY`, model `muse-spark-1.3`, `reasoning_effort` medium, sent
  as `reasoning.effort`) and makes it the answer model;
  `meta:muse-wonder-1.0` chooses Muse Wonder. It refuses the `-contributor`
  models, which let Meta train on the data, and a `reasoning_effort` of
  `none`, which the Meta Model API refuses. `graphicle config set model
  compatible:MODEL --url URL` does the same for any OpenAI-compatible
  server, such as Muse Spark Open on vLLM or SGLang. The docs give Meta's
  list prices for Muse Spark 1.3 and Muse Wonder (26 October 2026) as
  configuration examples; prices stay out of the program.
- Model profiles take input limits up to 1,048,576 tokens and output limits
  up to 131,072, and an optional `price` (US dollars per million input,
  output and cached input tokens). `ask --pack` and `plan` show the tokens
  in and out from the provider's usage, and a cost only from that price.
- `graphicle ask --pack` answers in one model call from a pack that fills
  the model's input limit, streams the answer from chat models, checks every
  cited `path:line` against the working tree and lists the ones that do not
  hold. After each call it keeps the provider's prompt tokens over its own
  estimate per model profile, and sizes the next pack to fill the input
  limit by the provider's count. The `basic` and `reflect` workflows are
  unchanged.
- `graphicle plan "change request"` asks for a plan as JSON (steps, files to
  edit with line ranges, new files, tests, risks), checks it against the
  working tree and prints it as Markdown or JSON. It changes no files.
- `graphicle ask --pack`, `graphicle plan` and `graphicle fix` use the
  standard layout by default; `--layout cache` and `--prefix-share` choose
  the cache layout, which pays off when you ask several questions about
  the same commit. A cache-layout request sends the same instructions
  first, then the pack, then the question. Without `--budget`, the
  repository part is sized from the model's input limit, not the
  calibrated budget, so it stays the same bytes from one question to the
  next; when the provider counts more than the estimate, it steps down to
  0.8, 0.64, ... of that size, the first whose share fits, and holds within
  each step. For the Meta Model API the request carries a
  `prompt_cache_key` built from the project, its commit and the pack's
  prefix hash (never from the question) and, on the Responses API, a
  24-hour `prompt_cache_retention`; other profiles opt in with
  `"prompt_cache": true`.
- Every request is fitted to the input limit: its estimate, times the
  profile's calibration, must fit, and a request near the limit is counted
  exactly with `POST /responses/input_tokens` for the Meta Model API; the
  pack is made again smaller while it would not fit. A profile's `tokenizer`
  (a `tokenizer.json`, such as Muse Spark Open's) makes these packs count
  exactly without the API.
- `graphicle fix "issue"` (or `--issue-file`) makes a pack and a plan. The
  pack is in the standard layout by default, since one run asks about one
  issue and a shared repository part would only take room from the files
  the issue needs; `--layout cache` or `--prefix-share` keeps the cache
  layout. It asks for the edits as search-and-replace blocks and new files,
  checks each round's edits as a whole (paths, search texts, and new files
  against each other and the folders on disk) and applies them all or none,
  putting back every file of the round if a write fails, on a new branch in
  a new git worktree from HEAD, made once the plan has come back. It runs
  `--test CMD` (or the configuration's `fix.test`) there with a timeout
  (`--timeout`, 1 to 86,400 seconds), and sends a failure's output and the
  diff back for at most `--rounds` rounds (default 3), each request fitted to
  the input limit. It reports the branch, worktree, files changed, each
  round's result, tokens and cost, and the cited lines; `--commit` commits
  on the new branch. `--focus PATH[:LINE|:START-END]` (up to 50) puts
  passages first in the pack's ranking, whatever the issue's words rank:
  PATH alone is the whole file, PATH:LINE the 40 lines on each side. Edits
  outside the repository (absolute paths, `..`, any spelling of `.git`,
  symlinks leading out or into `.git`) are refused; git runs with hooks off
  and without variables that point it elsewhere or add configuration (your
  configuration files, and so your commit identity, are kept); the test
  command never comes from the model and runs without the model key
  variables of every profile, those stored in the workspace too, whose
  values are hidden in its output; on Linux, Graphicle makes itself not
  dumpable before the test starts, so the test cannot read Graphicle's
  environment through `/proc`. The test still runs as you and can read what
  you can: use a container or virtual machine for repositories you do not
  trust. Nothing is pushed. See
  [docs/fix.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/fix.md).
- The spend log: every model call of `ask --pack`, `plan`, `fix`, `review`,
  `pixel` and `see` adds one line to `usage.jsonl` in the data folder
  (tokens in, cached, out and reasoning, seconds, the cost at the profile's
  configured price, status; never the prompt or the answer). `graphicle
  usage` adds it up by day and model, with the cached share; `--since` and
  `--json`. After each answer, one line gives the tokens in (cached, with
  their share), out, and the cost.
- Cost caps in a profile, in US dollars at its configured price:
  `max_cost_per_call` refuses a call whose worst case (the whole input
  uncached, by the provider's count or the calibrated estimate plus 10%, and
  the output limit) costs more, and `max_cost_per_day` refuses a call whose
  worst case would take the day's cost of the profile past it. Calls not
  logged yet count at their worst case (held in `usage-pending.json`), so
  calls at the same time count against each other; calls without reported
  usage count at their worst case; a spend log that cannot be read refuses
  capped calls. Each refusal names the setting. A held worst case counts
  whatever its day (a call running past midnight UTC counts in the new
  day) and ends when its call is logged, its process ends, or after 40
  minutes. `graphicle usage` lists the calls not logged yet and the log
  lines it skipped; `--clear-pending` removes the held worst cases.

### Review a change: `graphicle review` and its GitHub Action

- `graphicle review` asks a long-context model (Muse Spark by default, with
  the `meta` profile) to review what a branch adds since its merge base with
  the base branch, as a pull request shows it. One model call gets a
  cache-layout pack whose ranking puts the changed hunks first, so it holds
  the changed code, the callers and callees of the changed symbols and
  their tests, then the architecture lines of the modules the change
  touches, the changed hunks and the diff. The model returns comments with
  a severity and `path:line` evidence. A comment is kept only on a changed
  line of the head with at least one citation that holds in the working
  tree; it is flagged when no citation holds, and dropped when it is on
  another file, outside the changed hunks, empty, a repeat or past
  `--max-comments` (20 by default). Formats: `markdown`, `json`, and
  `github`, the body of GitHub's create-a-review call, always a `COMMENT`
  that never approves or requests changes. It changes no files and posts
  nothing. See
  [docs/review.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/review.md).
- A composite GitHub Action in `packaging/github-action/` runs `graphicle
  review --format github` on a pull request and posts one review. It
  installs a Graphicle release pinned by version and SHA-256, runs on the
  `pull_request` event only (it skips pull requests from forks, which get no
  secrets, and refuses `pull_request_target`), gives the model key only to
  the review step and the GitHub token only to the posting step, and refuses
  a call whose worst case costs more than `max-cost-usd` (0.50 US dollars by
  default, at Muse Spark 1.3's list price of 26 October 2026). 0.1.9 is the
  first release it can install. See
  [the GitHub Action](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/review.md#the-github-action).

### From the screen to the code: `see`, `pixel` and the flow

- `graphicle pixel SCREENSHOT --at X,Y` finds the code that draws the
  element at a point of a screenshot. SAM 3.1 (`sam-3.1` on the Meta Model
  API) finds the element's box, a vision model (Muse Spark by default) reads
  its strings, and Graphicle searches the project for them as string
  literals (exact, then with mnemonics, ellipses and case set aside, then
  with placeholders), follows the keys of `package.nls.json` and of English
  JSON locale files to where they are used, adds the code graph's
  symbols named like the element, and ranks the candidates as `path:line`.
  `--text` gives the strings and makes no model call; `--explain` asks the
  model to rank the top candidates again from a small pack and explain
  them. SAM's calls are priced per image (`price.per_image`).
- `graphicle see` lets a model drive a web app in a browser you run, with
  computer use on the Meta Model API (Muse Wonder or Muse Spark 1.3), until
  the bug an issue describes shows (or, with `--look-for expected`, the
  expected behaviour). A driver command of yours runs the model's clicks and
  keys and returns screenshots; `demo/browser_driver.py` is one, headless
  Chromium that loads only the app's origin, blocks service workers and
  closes WebSockets to other origins. Each request replays the run so far,
  the model's encrypted reasoning included. It keeps every screenshot and a
  step log, and ends with a point on the last screenshot for `graphicle
  pixel`. A run takes at most 29 model calls (`--steps`, 25 by default). A
  pending safety check stops the run unless `--acknowledge-safety-checks`
  is given, and each acknowledgement is logged; the driver gets no model
  key; each call is checked against the profile's caps and the run's
  `--max-cost` (3 US dollars by default), and a profile without a price is
  refused. See
  [docs/flow.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/flow.md).
- `demo/flow/flow.py` takes one bug from the screen to a tested fix as one
  command: `see` reproduces it, `pixel` finds the code, `fix --focus`
  patches it on a new branch and runs the app's tests, and `see --look-for
  expected` checks the patched app. It writes a receipt with the steps,
  citations, diff, the end of the test log, the screenshots before and
  after, and each call's tokens and cost. One budget holds for the whole
  run (`--max-run-cost`, 3 US dollars by default). It has run end to end
  only against `demo/mock_meta.py`, on a small app of ours and on
  excalidraw issue 12053, not yet against Meta's live API.
- `demo/` also holds a small web app for trying Graphicle with Meta's models
  on kubernetes, pytorch and vscode: a question answered from a cache-aware
  pack, and a click on a VS Code screenshot answered by `graphicle pixel`.
  It runs the `graphicle` program with fixed arguments and never exposes
  Graphicle's own local server. See
  [demo/README.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/demo/README.md).

### Muse Code

- `graphicle setup` connects Muse Code: it finds it by its settings folder,
  `~/.config/muse`, or the `muse` program, and adds Graphicle's MCP server
  to the `mcp_servers` of `~/.config/muse/settings.json`, with
  `"mode": "optional"`. `graphicle disconnect muse` removes it. See
  [docs/muse-code.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/muse-code.md).
- A Muse Code plugin, as a preview: the MCP server, a skill and hooks in one
  package. With the `muse` program on your `PATH` (or in `~/.local/bin`),
  `graphicle connect muse --hooks` writes it into Graphicle's data folder,
  installs it with `muse plugins install --scope user` (or updates it) and
  removes the settings entry it replaces; approve it once with `muse
  plugins approve graphicle`. Setup does not install it: the plugin was
  tested against a stand-in `muse` program only, and stays opt-in until a
  check with Muse Code itself has passed. Run `graphicle disconnect muse`
  before you uninstall Graphicle or delete its data folder: it is not
  confirmed that Muse Code skips a plugin's server that fails to start.
- The plugin's hooks are built to add context without a tool call: at the
  start of a session, the project's map (the repository part of a
  cache-layout pack) and its reviewed memories; for a code question, the
  cited excerpts `graphicle context` finds (at most 8,400 characters);
  after a batch of tool calls that searched the files, one sentence on
  Graphicle's graph tools (at most five times a session). They keep the
  start of each request the same bytes through a session, so that the
  prompt cache can keep serving it; which hook events reach the model in
  Muse Code itself is not yet observed. The hooks never block Muse Code:
  each exits 0, and the session start waits at most 2.5 seconds for its
  context.
- Session memory with the plugin: the `Stop`, `PreCompact` and `SessionEnd`
  hooks hand Muse Code's session log to `graphicle sessions import`, so
  finished turns become sources of the project, and a decision one session
  records with `propose_memory` reaches the next session's start once a
  person approves it.
- `graphicle mcp --or-workspace`, the plugin's server, starts in any folder:
  it serves the project of that folder, else every project of the
  workspace.

### Fixes

- `graphicle setup` no longer stops when it cannot write a Git hook, as in
  Claude Code's sandbox, which does not let it write `.git/hooks`,
  `.mcp.json` or `.claude/settings.local.json` (reported by Thomas Thomsen,
  [#15](https://github.com/Graphicle-AI/graphicle/issues/15)). Before, it
  stopped with "Local I/O failed: Operation not permitted (os error 1)"
  without naming the file, and printed no summary, so the line to add to
  `.mcp.json` by hand was lost too. Now each hook it cannot write is listed
  with the reason, the summary gives the line to add to the hooks by hand,
  and setup goes on with its other steps. `AGENTS.md`, `CLAUDE.md` and the
  Graphify entries that setup removes are handled the same way, and an
  agent's settings file that cannot be backed up still gets the entry to
  paste into it. A hooks file that setup cannot write, Claude Code's
  `.claude/settings.local.json` or Codex's `~/.codex/hooks.json`, no longer
  fails the agent's connection. The agent stays connected, `.mcp.json` is
  listed with the files setup changed, and the hooks are listed as skipped
  with the file and the reason. The summary gives the `graphicle connect`
  command that adds them later from a normal terminal. Run by hand,
  `graphicle connect --hooks` still stops on such a file, and now names it.
  In a repository whose whole `.git` folder is read-only, as in Codex's
  default sandbox, setup also finishes: it leaves `.git/info/exclude` as it
  is, and the summary gives the lines to add to it to keep setup's backups
  and the settings file it created out of `git status`. When Codex's
  `config.toml` or Graphicle's data folder cannot be written, the error
  names it.
- An issue whose title names a version (a level-1 heading such as "...
  Version Check Preferences") lost every section under its title to the
  environment-section rule, so the question came out empty and `graphicle
  pack` refused it. A title or a heading that merely names a version now
  stays, and a question that still comes out empty is ranked as written.
  This was found before the release, in 18 of 633 issues of a public
  software engineering benchmark.
- Dependencies: zstd 0.14.3, zstd-safe 8.2.0 and zstd-sys 2.1.2, for
  RUSTSEC-2026-0391, -0398, -0403 and -0410. zstd 0.13.3 and zstd-safe 7.3.0
  stay: only jieba-rs 0.11.0 brings them in, through include-flate 0.3.4, to
  unpack its built-in dictionaries, a path that does not reach the affected
  functions, and each `deny.toml` says so for those three advisories.
- `graphicle config set model ollama` reads `OLLAMA_HOST` when its scheme
  is not lowercase (`HTTP://gpu.lan:11434`); it saved
  `http://127.0.0.1:11434` instead (#12, by @rudycelekli).
- `graphicle serve --port 80` accepts the `Host` header that browsers and
  curl send without the default port (`127.0.0.1` or `localhost`); it
  refused every such request as an unexpected host (#13, by @rudycelekli).
- A memory library test failed now and then on macOS when tests ran in
  parallel: two tests could make scratch folders of the same name, since
  macOS clocks tick in microseconds. A per-process counter keeps them apart.

### Docs

- New pages:
  [Packs](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/pack.md),
  [Fix](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/fix.md),
  [Review](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/review.md),
  [See it, find it, fix it, check it](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/flow.md),
  [Muse Code](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/muse-code.md),
  and
  [the whole-repository benchmark](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/docs/benchmarks/whole-repo.md):
  its questions, arms and scorer, fixed before any model run; the context
  recall of the pack without a model (a file counts when the pack holds any
  of its text); and the cost of a question with the
  prompt cache, computed at list prices and not billed. Its model runs have
  not been made yet.
- `docs/configuration.md` covers Muse Spark, prices, the spend log and the
  caps; `docs/agents.md` covers Muse Code, and Claude Code and Codex on
  Meta's models; `docs/mcp.md` covers the `pack` tool.
- The README gives "Agent memory, compared" near the top, a still of
  0.1.8's `graphicle setup` as its hero, the 0.1.8 chart of time per
  question on kubernetes, and the new commands, and `docs/benchmarks.md`
  gives the early pre-release memory runs on GPT models.
- The benchmark kits are in the repository: `bench/whole-repo` (the
  whole-repository benchmark), `bench/pixel` (pixel to code) and
  `bench/muse-code` (Muse Code with and without the plugin, and the
  two-session memory demo).

### Packaging

- `server.json` at the repository's root is the MCP Registry entry of
  0.1.8, the latest listed release (it named 0.1.7). A release's entry is
  committed after its listing, as
  [packaging/mcpb/README.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.9/packaging/mcpb/README.md#steps-at-release-time)
  describes.
- `packaging/muse-code-plugin/` holds the Muse Code plugin as `graphicle
  connect muse --hooks` writes it, and `packaging/github-action/` the
  GitHub Action of `graphicle review`, whose scripts CI tests with
  stand-ins.

## 0.1.8 - 2026-10-26

Every crate is at 0.1.8, and `graphicle --version` prints
`graphicle 0.1.8 (core)`. The Python and TypeScript SDKs are at 0.1.8 too.

### After upgrading

- Run `graphicle sync` once in each project. Until that sync, a question
  reads the code graph from the store, which on a shallow clone of
  kubernetes took a median of 22.5 seconds per question (16 cores of a
  Linux server, the 22 questions of #8), and on a project of 2,000 files
  or more the prompt hook gives only the files that define the code names
  a prompt gives.

### Questions on large projects

- A question no longer decodes the whole saved code graph (#8). After each
  code graph build, a sync also saves a query file beside the saved graph
  (`gf-cache/<project>/query/<episode>.query`). `graphicle context`, the
  prompt hook and the memory server's `recall_project` read it in place
  (mapped into memory on macOS and Linux, read whole on Windows) and decode
  only what the question needs: every node's text once, to weigh the
  question's words, then the postings of its own words, the scoring
  strings of the nodes those leave and the records of the code it cites.
  A lookup ("Where is X defined?", a bare name, "who calls X") reads the
  symbols and references of its names. Packets and the prompt hook's
  output are unchanged, byte for byte.
  - Measured on a shallow clone of kubernetes at `ca8a2a9e4` (30,315
    files) on a Linux server, against 0.1.7 on the same cores, each call a
    new process as the hook runs it. Over the 22 questions of #8 the
    median `graphicle context` call took 1.34 seconds on 16 cores, against
    2.99 seconds with 0.1.7 (90th percentile 1.87 against 3.37 seconds),
    and 1.38 seconds on 4 cores, against 3.89 seconds (90th percentile
    1.87 against 4.56 seconds). On the 20 of them the prompt hook answers,
    it took a median of 1.53 seconds on 16 cores and 1.59 seconds on 4,
    against 3.11 and 3.96 seconds.
  - Over 8 lookups the median `graphicle context` call took 0.96 seconds
    on 16 cores and 0.99 seconds on 4, against 2.52 and 3.44 seconds.
  - With the data folder and the program dropped from the operating
    system's file cache before each call, the median over the 22 questions
    was 1.84 seconds on 16 cores and 1.90 seconds on 4, against 3.68 and
    4.55 seconds.
  - The peak memory of a `graphicle context` call fell from 3.5 GB to 0.6
    GB (the median over the 22 questions on 16 cores).
  - A question read about a third of the query file (a median of 35% of
    its pages over the 22 questions, at most 46%); a lookup read a median
    of 0.3%.
  - The query file takes 206 MB of the data folder for that clone, beside
    the saved graph's 270 MB (6.45 GB in all, against 6.24 GB).
  - The main figures of this run, with their labels, are in a table in
    [docs/benchmarks.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.8/docs/benchmarks.md#our-own-run-on-kubernetes-017-and-018).
- A sync that builds the code graph also writes the query file: on that
  clone a sync after a one-file change took a median of 117.7 seconds,
  against 109.5 seconds with 0.1.7, of which saving the graph and the
  query file took 28.0 seconds, against 21.0 seconds for the graph alone.
  A sync with nothing to do took 2.4 seconds, against 2.5.
- Going back to the head set synced just before (a branch switched back
  to) finds that head set's saved files: on that clone such a sync took a
  median of 17.2 seconds, against 28.6 seconds with 0.1.7, and a question
  then took a median of 1.38 seconds over the 22 questions. 0.1.7 kept the
  saved graph of the latest episode only, so after such a switch its
  questions read the code graph from the store, a median of 22.3 seconds
  each, until the next code graph build.
- The keys of the saved graph and of the query file now cover the
  program's sources and its locked dependencies, not only the engine's, so
  a file another build wrote is never read. The first sync after upgrading
  writes both again (26.9 seconds on that clone). Until then a question
  reads the code graph from the store (a median of 22.5 seconds on 16
  cores over the 22 questions), on a project of 2,000 files or more the
  prompt hook gives the files that define the code names a prompt gives,
  and `graphicle doctor` says so.
- A query file that cannot be written for a reason that can pass, such as
  a full disk, is tried again by later syncs after a wait (10 minutes,
  doubled after each failure in a row, at most 6 hours) and at once by
  `graphicle sync`, `graphicle setup` and `graphicle doctor --fix`. A code
  graph the file cannot hold (a node id that is not a string, a value
  nested more than 64 levels deep, a section past 4 GiB) is not tried
  again until the code graph or the program changes. `graphicle doctor`
  says which, under Questions, and what to do.
- A query file, saved graph or file relationships file that is truncated,
  malformed or damaged is read around, with the same packet, and written
  again. The query file has checksums over its header and each page, and
  the saved graph and the file relationships now end with their length
  and a checksum: a sync checks the query file's header and the other
  files' lengths, and the read that finds damage removes the file, so the
  next sync writes it. A file relationships file whose pairs name files
  outside its table no longer makes `graphicle context` fail, as it did
  in 0.1.7. `GRAPHICLE_QUERY_FILE=0` makes every question read the saved
  graph.

### Packaging

- `server.json` at the repository's root is the MCP Registry entry of
  0.1.7, the latest listed release (it named 0.1.6). A release's entry is
  committed after its listing, as
  [packaging/mcpb/README.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.8/packaging/mcpb/README.md#steps-at-release-time)
  describes.

## 0.1.7 - 2026-10-25

Every crate is at 0.1.7, and `graphicle --version` prints
`graphicle 0.1.7 (core)`. The Python and TypeScript SDKs, at 0.1.0 until
now, are at 0.1.7 too.

### Code graph

- The engine follows Graphify 0.9.95 (0.1.6 followed 0.9.91): the four
  releases 0.9.92 to 0.9.95 are ported. Against 0.9.95 every comparison check
  passes on Linux, and the file ledger marks all 96 application modules
  verified
  ([docs/benchmarks.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.7/docs/benchmarks.md#parity-with-graphify)).
  What changes in the graph:
  - YAML: `.yaml` and `.yml` files are code, read structurally: a node per
    key under its file, with `contains` edges, keys nested at most seven
    levels deep and 500 keys a file. YAML that holds data rather than
    configuration is declined by design and listed as skipped, and unsafe
    tags are refused.
  - C#: each overload of a method is a node of its own (the first keeps its
    id, the others get ids salted by their signature), and calls bind by
    argument count. A `delegate` is a type.
  - Type aliases and declarations: Python `TypeAlias`, `type X =` and
    `NewType`; Go `type A = B`; Rust `type` aliases and `union` items; C++
    namespace-scope `using A = B;` and `typedef`; Kotlin `typealias`; Dart
    `typedef`; Swift `macro` declarations and `#macro(...)` calls.
  - Names that differ only by `_`, `$`, `#` or case keep separate nodes:
    JavaScript and TypeScript members, Python module-level classes beside a
    function or class of the same id, Go and Rust declarations.
  - Calls: TypeScript `this.field` is typed from an assignment in any method;
    a JavaScript call on an untyped receiver waits for receiver-typed
    resolution; a CommonJS `require` binding no longer shadows the export it
    requires; a pytest fixture parameter is typed from the fixture's return;
    Python `module.func()` binds the child named exactly `func`; a bare call
    resolved only through a module import stays `INFERRED`; Solidity
    inherited calls, `super` calls and modifiers resolve through C3
    linearization; a Rust `use` rooted at a sibling `mod` reaches its
    declaration; an Objective-C member call resolves across a header and an
    implementation in different folders; a cross-repository call edge points
    at the call site.
  - SQL: T-SQL names are unbracketed (`dbo.Alpha`, not `[dbo].[Alpha]`),
    procedures record `reads_from` and `writes_to`, `GO` ends a statement, a
    table referenced before its `CREATE TABLE` folds onto it, and a
    `CREATE TABLE` the grammar cannot parse is recovered.
  - Each `package.json` dependency entry declares the node its importers
    resolve to, labelled `name@range`. Markdown vault-relative wikilinks
    resolve, and a bare method link needs its class cited. Objective-C
    `NS_CLOSED_ENUM` is an enum, and category ids are relative to the
    repository. Metal and CUDA qualifiers no longer create nodes without a
    source, and a `.h` with `extern "C"` goes to the C++ extractor.
  - Graph building: string confidences that drifted from the enum are
    folded onto it, on nodes as on edges; a node with a source file wins
    over a namesake without one; a build without clustering resolves imports
    through the old-stem alias index. An incremental build no longer queues
    again a file declined by design.
- The AST cache format changed, so the first sync after upgrading re-extracts
  every file once.
- graph.json keeps parallel edges between two nodes (`multigraph: true`).
  Every reader of a saved graph.json, not only the MCP server (`export` and
  `merge-driver` among them), reads a file written before (parallel links
  under `multigraph: false`) the same way, so a result does not depend on
  which release wrote the file.
- A dependency entry of a JSON manifest such as `package.json`, which the
  engine now labels `name@range` and joins to the package it declares, keeps
  the stable id of its name (its label up to the first `@` after the first
  character), so a reviewed memory linked to it survives the new label and
  later version bumps. Other keys that hold `@`, such as pnpm overrides or a
  jest `moduleNameMapper` pattern, keep their whole label.
- A code graph episode is named by the engine's graph format as well as the
  project's files, so the first sync after upgrading builds the graph again
  even when no file changed: C# overloads become nodes of their own and the
  nodes the new engine no longer makes are closed. Before, an unchanged
  project kept the older engine's graph until one of its files changed.
- `graphicle graph update` works on a project whose graph is over 512 MiB,
  such as kubernetes: before, even its first update failed, reading back its
  own temporary graph under the size cap. The engine reads a graph.json over
  the cap that it wrote itself (`update`, `watch`, `serve`, `query`,
  `explain`, `path`, `merge-graphs`, `cluster-only`, `label`); a larger
  graph.json from elsewhere is still refused, and `GRAPHICLE_MAX_GRAPH_BYTES`,
  when set, applies to every file. A graph.json over the cap that an earlier
  release wrote has no record of being the engine's own, so updates and hook
  rebuilds refuse it until it is rebuilt once, as the error says: run
  `GRAPHICLE_MAX_GRAPH_BYTES=<N>GB graphicle graph extract --force <project>`,
  with N above the file's size (add `--code-only` when no LLM backend is set
  up).
- The engine extracts YAML structurally (above), so graph.json and the
  `graphicle graph` commands have its keys, but Graphicle Core does not yet
  use those keys for its answers: its code graph leaves out the YAML files
  the engine reads as keys (the `apm.yml` package manifests stay in, as
  before), and a YAML path quoted in a memory is taken for data, as a JSON
  path is, not for a code file.

### Commands, hooks and the language model

- `GRAPHICLE_BACKEND` chooses the LLM provider (`none` turns LLM work off);
  an auto-detected provider is named before anything is sent.
- The semantic extraction prompt now pins each node to the file it came
  from; cached semantic results are extracted again once, which costs one
  round of LLM calls.
- Git hooks: a rebase, `pull --rebase`, cherry-pick or revert rebuilds the
  graph once; a merge commit rebuilds; a new branch at the same commit does
  not; hooks run from the repository's top level. Run
  `graphicle-graph hook install` to add the post-rewrite hook and update the
  others.
- `--version` and `--help` no longer refresh installed skills, and `--help`
  lists every `--platform` value.
- `query` refuses a name shared by several nodes (exit 3) and an unknown
  `--seed` exits 4; `explain`, `get_node` and `get_neighbors` report a
  substring near miss instead of answering with it.
- Merged graphs: `explain` and `path` keep same-path files of two repos
  apart and name the repo; the tree export draws one root per repo.
- `prs` reads CI state from legacy status contexts and keeps a default
  branch such as `release/2.x` whole; a Maven pom contributes only its own
  dependencies; `serve` over streamable-http on an IPv6 address accepts its
  `[::1]:port` Host header.
- Detection: only a valid `.git` marks a repository root; versioned shebangs
  such as `python3.12` are recognised; an unreadable PDF warns once; images,
  audio and video count no words; a `.graphiclerc` saved with a byte order
  mark keeps its first setting.

### Connections

- The `graphicle` program allows plain `http://` to every loopback address
  for the services it calls (models, connectors, OAuth, vector and graph
  endpoints): the rest of 127.0.0.0/8, such as `127.0.0.2`, and IPv4-mapped
  loopback, such as `[::ffff:127.0.0.1]`, as well as `localhost`,
  `127.0.0.1` and `[::1]`. Before, a local model or connector on another
  loopback address was refused (#11, by @rudycelekli).

### SDKs

- The Python SDK keeps the service's `Retry-After` on an error:
  `GraphicleError.retry_after` is the delay in seconds (from a number of
  seconds or an HTTP date), and the error's text names it, so a caller whose
  monthly request budget is spent knows when to try again, as the
  TypeScript SDK's `retryAfterSeconds` already says (#10, by @rudycelekli).
  A `Retry-After` that is neither leaves `retry_after` as `None`, and the
  error is still a `GraphicleError`.

### Security

- URLs with credentials, a bad or zero port, or no host are refused;
  multicast addresses are blocked; Obsidian tags and Google Workspace
  sidecars escape hostile values.
- Installing or refreshing a skill (`graphicle graph install`) no longer
  writes through a symbolic link. A link at the skill's `SKILL.md`, or at
  the version stamp beside it, is replaced by the new file, and the file it
  pointed to is left alone; before, that file was overwritten.
  `references/` is staged in a new private folder with a random name
  instead of `references.tmp`, so a link put there in advance cannot
  redirect the copy, and the backups (`SKILL.md.bak` and the
  `.graphicle-bak` copies of agent settings) never follow a link.
- A symbolic link that a repository commits at `.graphicle/.rebuild.lock`,
  at the rebuild's temporary graph or at `.gitattributes` is no longer
  followed: before, `graphicle graph update`, a hook rebuild or
  `graphicle graph hook install` could truncate, overwrite or add a line to
  the file it names. `update --no-cluster` and the GraphML export replace a
  link at their output instead of writing through it.
- Credential-shaped text in docstrings and comments is redacted before it
  becomes a rationale label.

### Dependencies and packaging

- yoke-derive 0.8.4 replaces 0.8.3, which its authors yanked and
  `cargo deny` warned about. Only the lock files and the third-party
  licence pages change.
- `server.json` at the repository's root is again the MCP Registry entry of
  the latest listed release (0.1.6; it still named 0.1.2). An entry lists
  the SHA-256 of each bundle the `mcp-registry` workflow builds from the
  release, so a release's entry is committed after its listing, as
  [packaging/mcpb/README.md](https://github.com/Graphicle-AI/graphicle/blob/v0.1.7/packaging/mcpb/README.md#steps-at-release-time)
  describes.

## 0.1.6 - 2026-10-24

Every crate is at 0.1.6, and `graphicle --version` prints
`graphicle 0.1.6 (core)`.

### SDKs

- The Python and TypeScript SDKs allow plain `http://` to every loopback
  address: the rest of 127.0.0.0/8, such as `127.0.0.2`, and IPv4-mapped
  loopback, such as `[::ffff:127.0.0.1]`, as well as `127.0.0.1`, `[::1]`
  and `localhost`. Before, a local service on another loopback address
  needed `insecure_http=True` (Python) or `insecureHttp: true`
  (TypeScript) (#9, by @rudycelekli). The Python SDK reads an IPv4-mapped
  address by its IPv4 address on every Python version, and its requests
  to all of these addresses ignore proxy settings, as they did for
  `127.0.0.1`.

### Security

- tokio 1.53.3 and ctutils 0.4.4, for RUSTSEC-2026-0386 (the safe
  constructors of tokio's `AsyncFd` break I/O safety; Graphicle does not
  call them) and RUSTSEC-2026-0385 (ctutils made masks and `u128`
  comparisons that were not constant-time). Only the lock files and the
  third-party licence pages change.
- The Python environment of the engine's comparison suite pins pypdf
  6.21.2, which fixes security advisories.

### Documentation

- `docs/benchmarks.md` has a section of
  [independent measurements](https://github.com/Graphicle-AI/graphicle/blob/v0.1.6/docs/benchmarks.md#independent-measurements).
  Its first entry is the rerun by @selimaytac, who reported #8, of their
  22 questions about kubernetes on an Apple M3 Pro, with no answer model:
  `graphicle context` took a median of 153.5 s per question on 0.1.3 and
  9.5 s on 0.1.5, and the prompt hook returned a packet for 18 of 22.

## 0.1.5 - 2026-10-22

Every crate is at 0.1.5, and `graphicle --version` prints
`graphicle 0.1.5 (core)`.

### Questions on large projects

- Each sync keeps a passage index of the project's files in the store, and
  `graphicle context`, the memory server's `recall_project` and the prompt
  hook look a question up in it instead of reading and scoring every file of
  the project (#8, reported by @selimaytac). A sync reads only the files
  that changed since the last one. After each code graph build, Graphicle
  also saves the graph and its search index in the data folder
  (`gf-cache/<project>/query/`), so a question reads them instead of
  rebuilding them from the store.
  - Over the 22 kubernetes questions of #8, on a shallow clone of
    kubernetes (30,315 files) on 16 cores of a Linux server, a question to
    `graphicle context` took a median of 3.1 seconds, against 27.9 seconds
    with 0.1.4. On duckdb (14,309 files) the median over 10 questions was
    2.6 seconds, against 20.9 seconds.
  - A question ranks every passage of the project, as the full path does
    within its bounds. A project past those bounds (50,000 documents or
    40,000 passages) was ranked on the documents that matched the question
    best, and is now ranked whole.
  - The index takes room in the store and time at a first sync: on that
    kubernetes clone the data folder held 6.22 GB after a first sync,
    against 5.80 GB with 0.1.4, and the sync took 239.5 seconds, against
    235.4 seconds. On duckdb a first sync took 125.9 seconds, against 112.4
    seconds. Later syncs read only the files that changed; a sync merges
    the index when the files that changed since it was built hold more than
    30% of its passages, and `storage.prune` merges it too, so the entries
    of files that went away go.
  - A store from an earlier version builds its index at its next sync, and
    its questions take the full path until then. Calls with options the
    index does not serve, such as `include`, and projects with reviewed
    memory also take the full path; `docs/configuration.md` lists them. The
    packet says what it read in `passage_index`.
    `GRAPHICLE_PASSAGE_INDEX=0` makes every question take the full path,
    and `GRAPHICLE_SAVED_GRAPH=0` makes it read the code graph from the
    store.

### Prompt hook

- The hook's time budget is a setting: `graphicle config set
  prompt_context.seconds N` (1 to 25 seconds, 10 by default) or the
  `GRAPHICLE_PROMPT_CONTEXT_SECONDS` variable. The hook's own timeout is 30
  seconds.
- While the passage index of a project of 2,000 files or more is not
  ready, the hook gives the files that define the code names a prompt
  gives, from the code graph, without reading the project's other files. A
  smaller project, and a project with reviewed memory (whose memories only
  the full read gives), are asked in full, as before.
- When the hook gives up for time, or answers that way, Claude Code shows
  one note a session that says so and what to run. For a project with
  reviewed memory, the note says that a sync does not make it faster.
- Graphicle 0.1.4 and earlier refuse a configuration that sets
  `prompt_context`, a field they do not know. After setting it, do not run
  an older Graphicle on the same data folder, such as an MCP server started
  before the upgrade.
- A prompt that asks where code is in plain words, such as "Which file and
  functions compute this?" or "Where is that latency recorded?", is read as
  a code question.
- Over the same 22 kubernetes questions, the hook gave a packet within its
  10-second budget for 20 of them, and read the other 2 as questions in
  plain words. With 0.1.4 it gave none: it ran out of time on 11 and did
  not read the other 11 as code questions.

### Setup and doctor

- `graphicle doctor` has a Questions check: whether the project's passage
  index is built and current and its code graph saved, or what makes its
  questions slow (a missing or stale index, reviewed memory), with the
  command that fixes it. `graphicle setup` says the same in its `questions`
  field and line. A project of fewer than 2,000 files is only described.

### Packets

- A packet tells its reader to read on with what the reader has:
  `read_project_source` over MCP, and from `graphicle context` and the
  prompt hook, the line of the file to continue at. It no longer names
  `read_repository_file` or `read_project_evidence`, which no tool set has.

### Sync

- On a file system that ignores case (the default on macOS and Windows), a
  tracked file that an ignore pattern matches only in another case, such as
  `src/Foo.js` against `foo.js`, was read twice, and its bytes counted
  twice. It is read once. Two hard links to one file are still read as two
  files.

### Extension interface

- When an installed extension sets the most tokens a read's result may
  hold, a `context` result over it is packed again with a smaller budget
  until it fits (at most 4 rounds, down to 256 tokens, reported in
  `response_sized`), instead of refused with 413. Other reads are still
  refused.

### Windows

- `graphicle.exe` and `graphicle-graph.exe` are signed through SignPath with
  a test certificate, which Windows does not trust, so Windows still treats
  them as unsigned programs. When the signing fails, the release ships them
  unsigned; the release notes say which.
- `graphicle.exe` and `graphicle-graph.exe` carry version information
  (product name, company, description and version), which Windows shows in
  each file's properties.

### Other changes

- The install scripts and the Homebrew formula say that Graphicle checks for
  a newer release at most once a day by default, and how to turn that off.
- The code signing policy, `docs/code-signing.md`, lists every case in which
  Graphicle contacts the network, what each one sends and how to turn it off
  or avoid it.
- The release workflow's signing and Homebrew tap jobs run in GitHub
  environments that only version tags reach and a maintainer approves, and
  only those jobs can read their tokens.

## 0.1.4 - 2026-10-21

Every crate is at 0.1.4, and `graphicle --version` prints
`graphicle 0.1.4 (core)`.

### Connections

- HTTPS connections trust the certificate authorities of the operating
  system as well as the roots bundled with Graphicle: the Windows
  certificate store, the macOS keychains and the system bundle on Linux. A
  model provider whose certificate comes from a company's own certificate
  authority is now reached once that authority is in the system trust
  store, as curl and browsers reach it. Before, only the bundled roots were
  trusted, so such a provider could not be reached (#7, reported by
  @Mohammed-Tabiza). When `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, its
  certificates are read instead of the system's. If the system's
  certificates cannot be used, Graphicle still connects with the bundled
  roots.
- A failed connection to a model provider now gives its cause, for example
  `invalid peer certificate: UnknownIssuer`. When the server's certificate
  is refused, the error also says what to do: install the certificate
  authority in the system trust store, or set `SSL_CERT_FILE` to a PEM file
  that holds it. `graphicle ask` reports that the provider's certificate is
  not trusted, instead of suggesting a network or proxy problem. The graph
  engine's model, pull request triage and URL fetch requests give the same
  causes and hint.

### Other changes

- The Python environments of the engine's comparison suite pin Pillow
  13.0.0 and certifi 2026.10.19, which fix security advisories.

## 0.1.3 - 2026-10-21

Every crate is at 0.1.3, and `graphicle --version` prints
`graphicle 0.1.3 (core)`.

### Code graph

- Markdown front matter that opens a bracketed list or mapping on a key's
  line (`key: [` or `key: {`) and continues it on lines indented no further
  than the key, such as a closing `]` at the start of a line, is now read as
  YAML. Graphify's YAML parser (PyYAML) ignores indentation inside brackets,
  but Graphicle's rejected such lines, so the page's stored front matter fell
  back to plain text: its fields became strings and the list's entries were
  lost. An `apm.yml` manifest written this way, which the same parser reads,
  gave a manifest parse error and is now read too. This was the cause of the
  known difference in the graph after `graphicle graph update` on
  gohugoio/hugo.
- Linking imports across a workspace's projects is incremental. After a sync,
  a project's imports are linked again only when the project changed, when a
  project it can import from changed what it exports, or when the set of
  linked projects changed. The other projects keep their links, and their
  graphs are not loaded again: each project's export index is kept with the
  links. The links recorded are the same as those of a full pass. The
  `graph_link` result lists the projects linked again (`relinked`) and those
  whose links were kept (`reused`).

### MCP Registry

- Each MCP bundle holds the Graphicle icon, which Claude Desktop shows beside
  the extension, and the registry entry links to the same icon
  (`packaging/mcpb/icon.png`). The workflow builds a release's bundles with
  the scripts on main, so the bundles of 0.1.2 have the icon too.

### Agents

- Agents are told when Graphicle helps and when grep is enough, in the same
  words wherever they read it: use `recall_project` or `query_graph` for
  where or how something works, for questions across files or history, and
  before changing unfamiliar code; for an exact identifier you already know,
  grep is enough. Answers cite file and lines.
  - Claude Code's and Codex's session-start hook prints this as one line at
    the start of every session in a project (Claude Code still skips a
    resumed conversation), before the reviewed memory, open work and stale
    memory it printed already. A project with nothing reviewed, open or
    stale used to get no session-start text.
  - The server's instructions start with it, in the essentials set and in
    the whole server.
  - The descriptions of `recall_project`, `query_graph`, `get_node`,
    `get_neighbors` and `shortest_path` end with one sentence on when to use
    the tool instead of grep. Apart from these sentences, the whole server's
    instructions and tools (`--tools all`, which the other agents get) are
    0.1.0's.
  - The Graphicle section that setup writes in `AGENTS.md` and `CLAUDE.md`
    says it. Running setup again brings an existing section up to date, and
    `graphicle disconnect` removes it as before. `setup --tools all` still
    writes 0.1.0's section.
  - The opt-in guard hook's reminder before a search says it too.
- `graphicle setup --prompt-context` (off by default) adds a Claude Code
  UserPromptSubmit hook: before each prompt that is a code question (the
  classifier `context` uses), it runs `graphicle context` and gives the
  packet's Markdown, at most 8,400 characters, as the prompt's additional
  context. Short prompts, questions in plain words, folders of no project,
  failures and answers slower than 10 seconds add nothing; the prompt is
  never refused, and the hook waits up to about 10 seconds. The prompt
  reaches `graphicle context` on its standard input (`graphicle context -`
  reads the question there). `graphicle disconnect` removes the hook.

### Context and recall

- `graphicle context` prints at most 8,400 characters by default (new
  `--max-chars`; it was 4 characters per `--max-tokens` token, 12,000 by
  default), so a prompt hook that prints the packet under a header stays
  below the 10,000 characters Claude Code shows in full. With only
  `--max-tokens`, the packet still holds 4 characters per token.
- A `notes_first` option, off by default: `notes_first: true` in `context`,
  `graphicle call context`, the SDKs and answers, `graphicle context
  --notes-first`, or over MCP beside `recall_project`'s arguments (and
  `graphicle mcp --set notes_first=true` for a server). Every packet's
  `notes_first` says what applied. It turns on three changes:
  - A question that names no code (no backtick span, `snake_case` or
    `camelCase` name, `Type::member`, `call()` or code file) takes the first
    50 files of the fused ranking, one passage each. Code files keep their
    places; the notes and documents among them are ordered again among the
    notes' places: a note whose name or folder matches the question's words
    (Porter stems, so close variants match), whose headings match, or with a
    newer date (the latest ISO date, up to today, in its path or text) comes
    first. A question that names code keeps the code ranking.
  - A packet quotes one window per file, and one of files with identical
    bytes; the next files take the freed places (`notes_first.one_per_file`
    counts what was dropped). `include_tests: true`, which `--tools all`,
    `graph` and `memory` send for `recall_project`, and an explicit
    `origin_quota` keep the windows as ranked.
  - Excerpts say how old they are. Each excerpt of a project file cites the
    date its file last changed (`(changed 2026-10-15 05:10 UTC)`: the last
    commit when Git tracks the file unchanged, else its modification time).
    An excerpt that names code (a code-shaped document link) whose file
    changed later says `may be stale: <file> (defines <name>) changed
    <date>`. Excerpts are not compared with one another, and dates do not
    reorder them. Imported notes and documents carry no review state, so the
    stale flags of reviewed memory never applied to them. `source_age: true`
    or `false` sets the dates alone.
- An identifier route for `context`: a question that is an identifier, or
  names identifiers and only asks where they are defined or used
  (`` `parse_config` ``, `where is Store::open defined`, `who calls
  ParseConfig`), gets each name's definitions and references from the code
  graph as `path:line` lines within the call's budget, and one line with the
  titles of the reviewed memories linked to them, instead of the full
  retrieval's excerpts (the packet's `evidence` is empty). `recall_project`
  in the essentials set and `graphicle context` take it unless told
  otherwise (`identifier_route: false`, `graphicle context
  --no-identifier-route`, `graphicle mcp --set identifier_route=false`); the
  HTTP API, `graphicle call context`, the SDKs, the app and `--tools all`,
  `graph` and `memory` take it only when a call sets `identifier_route:
  true`. A name is a backtick span, a `snake_case` word, a camelCase or
  PascalCase word with a capital inside it, a dotted or `::` path, or a
  call `name()`. A name alone takes the route; other words may only ask
  where the names are or what uses them, and one of them must. A question
  in plain words, one that asks for more (what a name is, its code or
  members, what it calls, where it is mentioned), a call with `needs`, and
  a name the code graph does not define keep the retrieval. Every project
  packet's `route` says which path ran, and why the retrieval did.
- Code questions rank source files first (`code_first`, `"auto"` by
  default). A question that names code (an identifier or a code file) or
  reads like an issue or bug report (a code block, a stack trace or error
  line, or two report words such as crash, error, fails, expected) counts
  the passages of documentation, test and vendored or generated files at a
  quarter of their fused score, in the ranking itself, so the excerpts and
  the budget go to source files first; the code-graph arm leaves Markdown
  nodes out for such a question. Tests are recognised by folder and name in
  Rust, Python, Go, Java, Kotlin, C#, JavaScript, TypeScript, C, C++ and
  Ruby. A question about documents, notes or decisions that is not a report
  keeps 0.1.2's order, and test files keep their weight when a question
  that is not a report names a test or the call sets `include_tests: true`.
  A test or document that defines a code name the question names (with an
  underscore or an inner capital, such as a test helper or a fixture) keeps
  its weight when no source file defines that name.
  A camelCase name needs two lowercase letters before its capital, digits
  between allowed (`getChoices`, `utf8Decoder`; not `iPhone` or `eBay`);
  a PascalCase name counts when it has a capital inside it, as for the
  identifier route (`IsNull`, `ParseConfig`).
  `code_first: false` keeps 0.1.2's order for any question, `true` ranks
  source first for any question. The packet's `code_first` says what
  applied and how many files of each kind it lowered.
- A code question's query is its content, not its instructions
  (`query_focus`, `"auto"` by default): when the question marks its content
  (tags of its own such as `<issue>` or `<pr_description>`, opening at the
  start of a line, or `--- BEGIN ISSUE ---` / `--- END ISSUE ---` lines),
  the marked text with every word, followed by the names of code in the
  prose outside (placeholders such as `ClassName.method_name` and fenced
  examples left out); without marks, the question without general words of
  instructions (find, fix, change, list, file, function, please, ...).
  Either way a code host's links to files (`.../blob/<ref>/src/x.rs#L10`)
  become the files' paths, and other web addresses and commit hashes are
  left out. BM25, the code-graph arm, the choice of files past the passage
  bound, a local reranker and the excerpts' focus read it; the packet keeps
  the question, and its `query_focus` says what was marked and left out. A
  prompt that wraps an issue in instructions used to rank by the
  instructions' words as much as the issue's. `query_focus: false` reads the
  whole question.
- The identifiers and file paths a code question names rank their files
  (`identifier_arm`, `"auto"` by default). The identifier route kept the
  retrieval for a question that asks more than where names are, and dropped
  the names it had found; now a code question's identifiers (from code
  blocks and spans: every identifier; from prose: `snake_case`, camelCase,
  calls, qualified names) are matched as whole words, case-sensitively, in
  the project's passages, and found at their definitions in the code graph.
  Each file scores the weights of the names it holds (rarer names weigh
  more, a definition counts twice) plus a bonus when the question names its
  path, and its two best passages join the fusion as the arm `identifiers`
  (`arm_weights` key `identifiers`). The packet's `identifier_arm` lists the
  names and paths used; the route's report says `names_fused`.
  `identifier_arm: false` leaves the arm out.
- After its excerpts, a code question's packet lists the paths of the next
  10 ranked files that no excerpt quotes, one line each (`more_files`, 0 to
  40; left out, 10 for a code question and 0 for any other). The room is
  kept from the excerpts' share, at most an eighth of the budget, so the
  packet stays within `max_chars` and `max_tokens`; at `graphicle
  context`'s 8,400 characters the excerpts quote three or four files, and
  the files after them used to be cut. The packet's `more_files` lists
  them, and `graphicle context` prints them under "Next ranked files".
- `code_first`, `query_focus`, `identifier_arm` and `more_files` are flags
  of `graphicle context` (`--code-first`, `--query-focus`,
  `--identifier-arm`: auto, true or false; `--more-files N`) and switches
  of `recall_project` over MCP that `graphicle mcp --set` can fix; packets
  echo them in `mechanisms.switches`.
- A `context` question over 16,000 bytes is shortened instead of refused:
  to its tagged content when that fits, else to its beginning, cut at a
  line end, followed by the identifiers and file paths of the part cut
  (within 3,000 bytes). The packet's `question_shortened` gives the
  question's size, what was kept and how many names were added. A long
  issue pasted into a prompt hook used to get no packet.
- Past the per-question bounds (50,000 documents or 40,000 passages), the
  files a question reads are chosen by a BM25 score of its words in each
  file (rarer words weigh more, a word's count is divided by the file's
  length, a word in the path counts twice more), among at most 64 words,
  those written as code first. The count of the first 24 words a file
  holds chose them before, so large files filled the bound.

### Memory, recall and answers

- `get_node` lists, for its symbol, the current reviewed memories anchored to
  it and the documents the reader may read that name it (`linked` in its
  structured answer, and a line in its citations text). Stale, draft and
  retired memories are never listed. A connection to one project lists that
  project's only, also when `repo` reads another project's code graph.
- Recall and answers take a `symbol_links` switch for the links between
  reviewed memory and code symbols. Left out, a packet counts the links of
  its excerpts and memories (`symbol_links`, status `counted`) and follows
  none. `symbol_links: true` follows them one step each way: an excerpt of
  code brings in the current reviewed memories linked to a symbol inside it,
  and a reviewed memory brings in the current code of the symbols it is
  linked to. `symbol_links: false` reads none. `graphicle mcp --set
  symbol_links=true` (or `false`) fixes it for a server.
- The packet's `mechanisms` now fill `symbol_links_enabled`, and
  `links_used.memory` counts the memory links an answer used.
- `memory.template` exports a project's reviewed procedures and decisions as
  an engagement template. Each memory keeps only its kind, title, body and
  state: quotes, links, ids, dates and authors are left out, and the
  project's names, the files and symbols it cites, e-mail addresses, links,
  credentials and terms you list are replaced by placeholders.
- `memory.import_pack` imports reviewed memories, from an export or a
  template, into another project as drafts to review. Symbol links are
  matched to that project's code by path, qualified name, kind and ordinal,
  and follow a symbol that moved to another file. Quotes are kept only where
  that project's own sources hold them. Whatever cannot be matched is
  dropped and counted.

### MCP

- `workspace_map`, a tool of workspace connections (the `graph.map`
  operation over HTTP, the SDKs and `graphicle call`), maps the projects an
  access key can read, 8 at a time: for each project, its files, documents,
  code symbols, memories and links (imports from and into the other
  projects, document mentions linked to its code, code symbols its memories
  are anchored to), and the recorded imports between the projects, by pair.
  Each project is counted as the key's own reads of it count it, and a
  project the key may not read is left off the map.
- `recall_project` takes a `cross_repo` switch for the step of a workspace
  recall that follows imports between projects: `false` turns that step
  alone off, and `true` turns it on even with `graph_retrieval: false`. Left
  out, it follows `graph_retrieval`.
- Every recall packet echoes the switches in force under
  `mechanisms.switches`. `graphicle mcp --set` (and `serve --mcp-set`) also
  fixes `cross_repo` and `scope` (`project` or `workspace`), and refuses a
  switch it does not know.
- `graphicle mcp --manifest` prints what the server would serve, as JSON,
  and exits: the program's version, edition and sha256, the tools and
  instructions with their sha256, the switches it fixes, and the schema and
  format versions.

### Sync

- A folder sync reads the files Git tracks even when a `.gitignore`
  pattern (or `.git/info/exclude`, or the global excludes) matches them
  (`git ls-files --cached --ignored --exclude-standard`): Git versions them
  with the rest, so they are the project's sources, as in a repository that
  ignores its build output `jsonata.js` and tracks `src/jsonata.js`. Files
  Git does not track are left out by those patterns as before, and
  `node_modules`, `target`, credentials and the other skipped names stay
  out, and so does a file an `.ignore` file leaves out. The freshness check
  reads the same files, and the sync's output counts them
  (`tracked_ignored`). `graphicle config set sync.tracked_ignored false`
  leaves tracked files that a pattern matches out, as 0.1.2 did; the
  environment variable `GRAPHICLE_SYNC_TRACKED_IGNORED` overrides the
  setting. The refusals of a project or folder too large say that
  `.gitignore` and `.git/info/exclude` cover untracked files only.

### Data

- `graphicle offboard --project PROJECT` removes one project's data from the
  data folder: its sources, memory, code graph and history in the store, its
  graph cache, and its copies in the backups kept in the data folder's
  `backups/` folder. Other projects stay, in those backups too. It shows the
  plan first and changes nothing until it runs again with
  `--apply PLAN_HASH`, which carries out exactly that plan. It writes a
  hash-chained deletion receipt that lists what it removed, touches nothing
  outside the data folder, and names what it does not cover, such as backups
  written elsewhere. A path it refuses (a link, or a backup with another
  name) is never changed and may still hold the project, so the offboarding
  is then reported as not fully verified.
- Offboarding never follows a link in `backups/`, such as a `gf-cache` link.
- `graphicle backup` without a path writes the backup to the data folder's
  `backups/` folder.
- On Windows, `graphicle offboard` leaves every backup in `backups/` as it is
  and lists it as refused: Windows does not tell Graphicle whether a backup
  file has another name outside the data folder.

### Usage report

- The owner's usage report (`GET /v1/workspaces/WORKSPACE_ID/usage`) and the
  Usage view of the app now show what Graphicle served this month (`served`):
  - the tokens of every MCP tool result and MCP resource read;
  - over HTTP and through `graphicle call` and `graphicle context`, of every
    operation an MCP tool runs and of the other reads of a project's
    sources, memory, evidence or graph (such as `memory.export` and
    `document.original`);
  - of the session-start context that capture hooks give a coding agent.

  Tokens are counted with cl100k_base on the text served, by credential,
  agent session, channel, tool or operation, project and UTC day. A result
  that names no project but serves several, such as a recall over every
  project of a workspace, is counted on those projects: its tokens split by
  the bytes served from each, and the call once, on the largest share.
  Operations that return only settings, counts or listings, such as
  `list_projects`, are not counted. These are the tokens Graphicle returned,
  not your agents' bill: Graphicle does not see your agents' own model calls.
- These counts never leave your machine. Graphicle keeps counters only, in a
  new `am_served_usage` table of the local store: no question, result,
  source id or client session id.
  - Counting adds no write to a call; counts are written in batches a few
    seconds later and when the program ends.
  - Rows go with their project and are kept 25 months, and an agent
    session's rows are folded into rows without a session after 90 days. One
    access key keeps at most 200 agent sessions a UTC day; the calls of
    further sessions that day are counted under one shared session,
    `other-sessions`.
  - `deletion.state` lists the table as history.
  - The table is created the first time the new version opens an existing
    store.
- Beside them, the report lists Graphicle's own recorded model tokens by
  credential and by model (`model_usage_by_credential`,
  `model_usage_by_model`). `cost` stays null.
- The MCP endpoints over HTTP (`/mcp/WORKSPACE_ID` and
  `/mcp/WORKSPACE_ID/PROJECT_ID`) send an `Mcp-Session-Id` header with their
  answer to `initialize`.
  - The server signs the id, and the usage report uses it only to group a
    client's calls into one agent session. An id the server did not sign is
    counted under one shared session, `mcp:unverified`.
  - A client that does not send the id back is served as before.
  - Each `graphicle mcp` connection over stdio is one agent session. A
    capture hook labels its start context with a digest of the coding
    agent's session id, never the id itself.

### Store

- A store can record the oldest Graphicle that may open it, as a store format
  (a new `store_readers` table, created when the new version first opens an
  existing store). From this version on, Graphicle checks it before it
  changes anything in a store, and refuses a store that needs a newer
  program, naming the version it needs. Versions before 0.1.3 do not check.
- A store can name credentials that a program must refuse unless it
  enforces their restrictions itself: a table or view
  `credential_requirements` (`credential_id`, `capability`). Graphicle
  refuses each credential it names with a capability that `build.info` does
  not list, instead of granting the credential its role's full access, also
  in a restored portable backup. Graphicle Core lists none of these
  capabilities. Graphicle 0.1.2 and older do not read the view and grant
  such credentials their role's full access, so do not open a store that
  names credentials there with them.

### Extension interface

- `Extension::authorize` lets an installed extension refuse or narrow a
  request of a credential other than the owner capability wherever Graphicle
  authorizes one (`Access`): a permission, a repository, a route that names
  a workspace, an operation, an MCP tool. It may narrow an operation's
  arguments and set the most tokens a read's result may hold: a larger read
  result is refused with 413, and a write's result is never refused once it
  is saved. `Extension::role_permits` lets it define roles beside
  Graphicle's, and `Extension::grant_role` may refuse a new credential on a
  role it defines. The caller of a request is resolved by authentication
  alone, so these hooks see every credential, whatever its role grants; an
  error other than a refusal while resolving it fails the request.
- `Extension::served_allowed` lets an installed extension refuse a metered
  MCP tool call, MCP resource read or HTTP operation of a credential other
  than the owner capability, once `authorize` allowed it, for example for a
  quota. `Extension::metered_operations` meters an extension's own reads of
  project text.
  - A refusal with status 429 carries `Retry-After` until the next UTC month.
  - Core installs no extension, so it refuses and caps nothing, and the
    command line and capture hooks are never refused for a quota.
  - A commercial edition for teams is in private preview.
- `Extension::sources` adds connector kinds beside Graphicle's (the `Source`
  trait): their connectors are added, scheduled, synced and enforced on read
  as Graphicle's own.
- `Extension::vault_key` lets an extension hold the key that seals the
  store's vault, for example a key held by an external key service; the
  vault then never falls back to the device key file.
- `Extension::cross_site_post` names a POST route that an extension
  authenticates by itself, such as a sign-in callback that another site's
  page posts to. Such a request skips the origin and browser-mutation
  checks; the host check stays.
- `JobKind::cpu_bound()` marks an extension's job kind as CPU-bound, so a
  worker leases it only with a CPU permit, as it does Core's projections.
- Routes under `/v1/workspaces/WORKSPACE_ID/usage/` are outside the monthly
  request budget, like the usage report.

### Other changes

- rustls-webpki 0.103.16, webpki-roots 1.0.10 and webpki-root-certs 1.0.10:
  certificate paths through the distrusted emSign intermediates are refused
  (RUSTSEC-2026-0382 and RUSTSEC-2026-0381).

## 0.1.2 - 2026-10-18

Every crate is at 0.1.2, and `graphicle --version` prints
`graphicle 0.1.2 (core)`.

### Dashboard

- A light theme for the app that `graphicle open` shows, and for its product
  and documentation pages (#2). The app follows the operating system's light
  or dark setting; Settings > Appearance picks System, Light or Dark, and the
  browser remembers the choice. The theme is set before the page is first
  drawn, so the page never flashes in the other theme. In the light theme,
  text has a contrast of at least 4.5:1 with its background, and control
  borders and focus rings at least 3:1. The dark theme looks as before.

### MCP Registry

- From this release on, the `mcp-registry` workflow adds one MCP bundle
  (`.mcpb`) for each release target to the GitHub release and lists the
  release in the official MCP Registry as `io.github.Graphicle-AI/graphicle`.
  Each bundle's manifest follows the MCP bundle format (checked against its
  0.3 schema) and runs `graphicle mcp` on a project folder that
  `graphicle sync` has set up. `packaging/mcpb/README.md` describes the
  bundles and the steps at release time.

### Other changes

- The new-release check is no longer made again with the next command when
  a command ends before it does. 0.1.1 already counted a failed check as the
  day's check, but a check still running when a command ended was dropped
  and made again with the next command. Each check is now recorded before its
  request goes out, so such a check counts as the day's check, though not as
  a failure. Repeated real failures now back off: after a check that fails,
  or that GitHub refuses or limits, the next one waits a day, then two days
  after a second failure in a row, then four. The request is still one GET
  with no code or data in it, and the notice is still printed at most once a
  day.
- A test of `.graphiclerc` handling could fail when tests ran in parallel:
  another test could clear the record of folders already warned about
  between its two calls. The tests that change that process-wide state now
  run one at a time.
- Agent setup and detection read a Codex configuration whose multi-line
  strings hold non-ASCII text instead of crashing (#3, thanks
  @rudycelekli).
- Session capture cuts a conversation opening longer than 300 bytes on a
  character boundary, so a multi-byte character at the cut no longer
  crashes it (#4, thanks @rudycelekli).
- The graph engine's MCP server answers `initialize` with a protocol
  version it speaks: the client's when it knows it, otherwise 2025-06-18,
  instead of echoing whatever the client sent (#5, thanks @rudycelekli).
- The app's MCP endpoint over HTTP answers a method it does not serve with
  JSON-RPC's "Method not found" (-32601) instead of "Invalid params"
  (-32602); a refused call of a method it serves keeps -32602 (#6, thanks
  @rudycelekli).
- The engine's file ledger (`crates/graphicle-graph/migration/FILES.json`)
  marks each application module that has a passing comparison receipt against
  Graphify 0.9.91 as verified, with the Rust files that port it. The modules
  whose checks stop on the Linux host stay pending until the full run on
  macOS. The ledger's summaries beside it, `STATUS.md`, `AUDIT.json` and
  `PROGRESS.json`, now describe the 0.9.91 port instead of the 0.9.88 one.
- cargo-deny ignores RUSTSEC-2026-0367, RUSTSEC-2026-0368 and
  RUSTSEC-2026-0369 (zip 8.6.0, published after 0.1.1), with the reason: they
  affect only zip's extract-to-disk APIs, and Graphicle never extracts
  archives to disk; it reads archive members in memory. The ignores go once
  calamine, which still requires zip 8, moves to zip 9.

## 0.1.1 - 2026-10-15

Every crate is at 0.1.1, and `graphicle --version` prints
`graphicle 0.1.1 (core)`.

### Code graph

- The engine follows Graphify 0.9.91 (0.1.0 followed 0.9.88): the three
  releases 0.9.89 to 0.9.91 are ported. Against 0.9.91 the comparison checks
  have run on Linux, where the only checks that do not pass stop for reasons
  of that host; the full run on macOS is still to be made
  (`docs/benchmarks.md`). What changes in the graph:
  - Go: a package type whose methods span several files is one node, and
    the methods of a generic receiver (`func (b *Box[T])`) attach to `Box`.
    Member calls on a typed receiver are bound; when the receiver's type is
    declared in another repository (Go, PHP, TypeScript and JavaScript,
    Kotlin, Objective-C), the call is bound by `merge-graphs` and
    `global add`.
  - C#: `foreach` loop variables are typed; member calls bind only through a
    typed receiver; names that differ only by `_` or by case keep separate
    nodes; partial classes merge after colliding ids are separated; `new X()`
    no longer binds to a method named `X`.
  - Generic and template type parameters of Kotlin, Scala, C++ and Swift no
    longer create stub nodes. Objective-C `NS_ENUM` and `NS_OPTIONS` give an
    enum type with its members. An interface member links to every
    implementer.
  - JavaScript and TypeScript: a `.js` import resolves to a `.tsx` source
    when no `.js` file exists; a file-scope callback's parameters shadow
    same-named functions; a class field's type is scoped to its class.
    Python module calls (`mod.func()`) resolve inside methods and nested
    functions. A Rust `use crate::…::Name` edge lands on the declaration it
    imports. A symbol whose id spells another file's id keeps its own node.
  - Jinja templates (`.j2`, `.jinja`, `.jinja2`) are documents. An
    incremental build keeps an edge between two kept nodes even when its
    source file was not re-extracted, and sweeps orphaned placeholder nodes.
    Dedup keeps a document beside a same-named top-level file. A community
    keeps its curated or LLM label when its members mostly stay, and
    fallback labels go to `.graphicle_labels.pending.json`.
  - `hook install` also installs a `post-merge` hook; a read or search nudge
    names the graph nodes behind it; `pi guard install` adds a Pi guard
    extension; Ollama requests go to `/api/chat` (with a fallback for
    servers without it); colliding downloaded captures get numbered names.
  - The AST cache schema moves to 9, so the first build after upgrading
    re-extracts. The writer stamp in `graph.json` names 0.9.91.
- Go call binding reads each `go.mod` once per pass instead of once for
  every candidate of every Go call.

### How the engine holds its data

- During assembly, the per-file results, their raw calls and the edges are
  compact records, each value stored once in a table they share, instead of
  one JSON object each. The resolvers, the build, `graph.json`'s writer and
  the update path read them in place; the Java type passes borrow them
  instead of copying them.
- Community detection runs on the graph itself instead of on two copies of
  it; call binding and the member-call resolvers keep compact pair tables;
  the graph's indices and adjacency rows are compact; an update keeps its
  stored graph out of memory once it has read it; the per-file records are
  freed after the last pass that reads them, and freed pages go back to the
  system at stage boundaries.
- None of this changes the graph: on the repositories checked, `graph.json`
  is byte-identical with and without these changes. The graph changes under
  Code graph come from following Graphify 0.9.91.

### Agents and setup

Less fixed text in every agent request. In a pre-registered test of 0.1.0
(100 SWE-bench Verified tasks, Claude Code), the agents never called
Graphicle's tools, and setup's text was in every request. 0.1.1 makes no
token or accuracy claim; it trims that text.

- `graphicle setup` gives Claude Code five tools instead of 25:
  `query_graph`, `get_node`, `get_neighbors`, `recall_project` and
  `read_project_source` (`graphicle mcp --tools essentials`). Claude Code
  shows the names of a server's tools and its instructions in every request,
  and loads a tool only when the agent searches for it. The five come with
  one sentence of instructions on when to call them; their descriptions
  start with what an agent looks for and say how answers cite code.
  `setup --tools all` gives Claude Code every tool, as 0.1.0 did; the other
  clients keep every tool.
- The guard hooks that point Claude Code's searches to the graph tools are
  off unless asked for: `setup --guards` (or `connect --guards`). Running
  setup again without it removes the guard hooks an earlier setup installed.
- The Graphicle section of `AGENTS.md` and `CLAUDE.md` is two lines. Setup
  adds none when Claude Code is the only agent connected; a section an
  earlier setup wrote is kept and brought up to date. `setup --tools all`
  writes 0.1.0's section, whichever agents are connected.
- `graphicle graph benchmark` calls its figure what it is: the size of the
  whole corpus over the size of one graph answer, a size ratio, not what an
  agent saves. Its JSON keeps Graphify's field names.
- Claude Code's session-start hook prints nothing when the project has no
  reviewed memory, no open work and no stale memory.
- `graphicle connect claude-code` without `--tools` keeps an existing entry
  of the same store and project whatever its tool set, such as 0.1.0's
  setup's or `setup --tools all`'s, instead of refusing it. `doctor --fix`
  brings back an entry that names no `--tools`, or is gone, as the whole
  server.
- `setup --tools all --guards` restores 0.1.0's setup for Claude Code (every
  tool, 0.1.0's instructions and replies, the guard hooks, 0.1.0's
  `AGENTS.md` section) except for two things: the session-start hook still
  prints nothing when there is nothing reviewed, open or stale (0.1.0
  printed the last captured turns), and `graphicle context` in a terminal
  still puts test files last by default (`include_tests: true` through
  `graphicle call context` gives 0.1.0's order). A call that passes
  `structured` to recall or a graph tool, which 0.1.0 refused, is
  accepted and changes nothing.

### Context and recall

- `context`, and `recall_project` in the essentials set, present excerpts
  of test files after the other excerpts unless the question names a test
  file or a test identifier (`tests/...`, `test_x`, `x_test.py`,
  `conftest.py`, `TestX`). A test file is one in a `test`, `tests` or
  `testing` folder, or a `test_*`, `*_test.py`, `*_tests.py` or
  `conftest.py` file; other languages' test names (`x_test.go`,
  `x.spec.ts`) are not moved. Only the order changes: the budget goes to
  the excerpts in rank order first, so a packet holds the same excerpts as
  0.1.0's. The new `include_tests` argument of `context` (`graphicle call
  context --arguments`, the HTTP API) sets this per call: `"auto"` (the
  default), `false` (always after) or `true` (0.1.0's order), and the
  packet's `test_files` says what applied.
- With `--tools essentials`, `recall_project` answers with the packet's
  Markdown only, at most 12,000 characters (room is kept for the line that
  lists the `needs` the excerpts do not cover), and the graph tools with
  their text and citations, without a `structuredContent` copy.
  `structured: true` returns 0.1.0's reply; the Python SDK asks for it.
  Every other set (`--tools all`, which the other clients and `graphicle
  serve` get by default, `graph` and `memory`) answers exactly as 0.1.0
  did: the same reply, recall at the budget asked for and in 0.1.0's
  order.

### Security

- rustls 0.23.46, which fixes RUSTSEC-2026-0346, RUSTSEC-2026-0347,
  RUSTSEC-2026-0348 and RUSTSEC-2026-0349 (TLS, published on 14 October
  2026). Only the lock files change.

### Windows (preview)

- Release archives for Windows on x86-64,
  `graphicle-<version>-x86_64-pc-windows-msvc.zip`, with `graphicle.exe` and
  `graphicle-graph.exe`. The programs link the C runtime statically, so they
  run without the Visual C++ runtime; the release build checks that they
  import Windows system libraries only.
- `install.ps1` installs both programs from PowerShell (Windows PowerShell 5.1
  or PowerShell 7) into `%LOCALAPPDATA%\Programs\Graphicle\bin`, checks the
  archive's SHA-256 first, adds the folder to the user `PATH` and needs no
  administrator rights. Run again, it replaces programs that are running.
- Continuous integration builds and lints each crate on Windows and runs its
  tests.
- `docs/install.md` covers installing and building on Windows, what the
  preview leaves out, and troubleshooting. Without Python 3.14 or the
  `zstd` program, `prepare_parser_sources.py` on Windows suggests
  `py -m pip install zstandard`.
- The engine and the `graphicle` program on Windows: one path spelling with
  `/` in the paths the engine reports, path comparisons that ignore case and
  `\\?\` prefixes, network-share (UNC) roots, Graphify's Windows lock for
  rebuilds started by Git hooks, Ctrl+C and Ctrl+Break handling, and colour
  only where the console supports it.
- On Windows, `graphicle` keeps its data in `%LOCALAPPDATA%\Graphicle`, finds
  the settings of Claude Desktop (including its Microsoft Store build) and
  VS Code in their Windows folders, finds programs with the extensions in
  `PATHEXT`, and starts background work without a console window.
- On Windows, the memory library reads a source named in a graph only when
  its path stays inside the project folder: no drive, network-share, rooted
  or `..` paths.
- The Windows programs are not code-signed yet. `docs/code-signing.md` is the
  code signing policy for the planned signing through the SignPath
  Foundation; the release workflow's signing job stays off until then.

### Other changes

- On macOS, `graphicle-graph` and `graphicle` use the system memory
  allocator, because mimalloc 3.3.2 can crash on Apple silicon when memory
  is freed after worker threads exit (microsoft/mimalloc#1306). Linux and
  Windows keep mimalloc.
- A new-release notice, like the GitHub CLI's. Once a day, when you run a
  command in a terminal, `graphicle` asks GitHub's releases API for the
  latest release. That is one GET request, with no code or data in it; when
  GitHub has not answered by the time the command ends, the request is made
  again with the next command. When the release is newer, `graphicle` prints the version, the upgrade
  command for your install and the release page on standard error. It never
  checks from the MCP server, `serve`, hooks, session capture, `update`,
  CI, or JSON or piped output. `GRAPHICLE_NO_UPDATE_NOTIFIER=1` or
  `graphicle config set update_notifier false` turns it off.
- The repository's `.gitattributes` checks text files out with LF line
  endings on every system.

## 0.1.0 - 2026-10-14

The first public release. Every crate is at 0.1.0, and
`graphicle --version` prints `graphicle 0.1.0 (core)`.

### Code graph

- A Rust graph engine compatible with Graphify 0.9.88. Comparison checks run
  Graphify's own tests against the engine and compare its results with those
  of Graphify 0.9.88; `docs/benchmarks.md` gives the checks, their results
  and their limits. Where an upstream test fails against the engine,
  `docs/evidence/upstream-tests-known-differences.md` records it with the
  reason, and `docs/evidence/upstream-tests-not-run.md` lists the test files
  the checks do not run.
- `graphicle graph <command>` runs the engine (`graphicle graph update .`),
  and the engine also ships as its own program, `graphicle-graph`.
- Opt-in additions beyond Graphify: `--precise`, `extract --docs`,
  `extract --routes`, `retrieve` and `serve --watch`.

### Memory, recall and answers

- `graphicle sync` keeps a project's code, documents and captured agent
  sessions in one local store that keeps the original sources, and builds the
  project's code graph.
- `graphicle context` recalls cited excerpts for a question from the sources,
  the code graph and reviewed memory, within a token budget.
- `graphicle ask` answers with numbered citations, using a model you
  configure (`graphicle config set model anthropic`, `openai` or `ollama`;
  for Ollama it uses the server `OLLAMA_HOST` names, as `ollama` does, and
  says whether Ollama answers and has the model). Without a model it prints
  the cited sources and how to add one.
- Ollama requests turn thinking off (`think: false`), so a thinking model
  such as the default `qwen3:4b` writes its answer within its output limit.
- A citation whose quote differs from its source only in spaces, tabs or
  line breaks (a model that joins blank lines, re-indents code or writes a
  line break as `\n`) is kept as the source's exact text, in `ask`,
  `--workflow reflect` and its review; an answer that abstains drops the
  citations it cannot support. Quotes that differ in anything else still
  fail the answer.
- When a provider refuses a request, the error gives the provider's own
  reason (never the key), and `ask` says what to change. `--workflow reflect`
  says when its review call failed and the answer was not reviewed, and
  shows the file and lines of each citation.
- With `structured_output`, the Anthropic transport offers its result tool
  without forcing it, and the OpenAI-style protocols leave `minLength` and
  `maxLength` out of the schema they send; every reply is still checked
  against the whole schema.
- Agents can propose memories, which wait as drafts until a person reviews
  them.
- A memory whose quote lies inside one function, class or method is anchored
  to that code symbol, by its `stable_id` and revision. Reviewed memories,
  retained answers and member notes then go stale when the symbol changes or
  is removed (`symbol_changed`, `symbol_missing`): an edit to the symbol's
  lines, from its start up to the next definition (or the end of the file),
  withholds the memory, and other edits to the file do not. A file moved
  with its content unchanged is followed, and while a sync waits for its
  code graph a memory on a changed file is held back (`projection_pending`).
  `propose_memory` and `note` also take `symbols` (a `stable_id`, or a path
  and qualified name) and whole-file `files`, and the app's memory form has a
  symbol picker.
- Recall across the projects of a workspace: `graphicle context
  --workspace`, `scope: "workspace"` over HTTP and the SDK, and a workspace
  MCP connection search every project the access key may read (at most 8 by
  default, `max_projects` up to 32). Each project is read and authorized as a
  search of that project alone would be, the results are interleaved within
  one token budget, every excerpt names its project, and the imports between
  the projects that `sync` recorded are followed one step each way. Answers
  (`ask`) still read one project.
- Documents are linked to the code they name: a Markdown code span, a
  reStructuredText role or literal, and the inline code of Jira, Notion,
  Confluence, GitHub and Slack text link to a code symbol when they name
  exactly one definition, in the document's own project first, then in the
  other projects of its workspace; plain words and ambiguous names never
  link. `graphicle call graph.doc_links` lists the links, counting only what
  the caller may read. Recall counts the links of the excerpts it returns
  without following them; `doc_links: true` (or `graphicle mcp --set
  doc_links=true`) follows them one step each way, and `doc_links: false`
  reads none and keeps documents out of the code-graph part of the ranking.

### Setup and agents

- `graphicle setup` sets up a repository in one command: it syncs the folder,
  builds the code graph, connects the coding agents it finds (Claude Code,
  Codex, Cursor, VS Code and Claude Desktop), turns on session capture, adds
  a marked section to `AGENTS.md` and marked lines to the Git hooks. It lists
  and backs up every file it changes (the backups, and a
  `.claude/settings.local.json` it creates, stay out of Git), and is safe to
  run again.
- `graphicle connect`, `graphicle disconnect`, `graphicle uninstall` and
  `graphicle doctor` (with `--fix`) connect agents, undo what Graphicle added,
  and check and repair the setup. `graphicle uninstall` says how to remove the
  program the way it was installed (Homebrew, Docker, Cargo, the install
  script or a source build).
- In an agent's settings file with comments (VS Code's JSONC), Graphicle's
  entry goes on lines of its own, every comment stays where it was, and
  `graphicle disconnect` keeps comments you changed while the agent was
  connected.
- Each agent that `graphicle setup` (or `graphicle connect` without an
  agent) connects gets one MCP server with the code-graph, recall and memory
  tools, `graphicle mcp --allow-learning`: the agent may propose memory
  drafts, which a person approves before recall uses them. Claude Code also
  gets two guard hooks that point its searches and file reads in a project
  with code to the graph tools. `connect <agent> --graph` sets up one agent
  the same way, and `disconnect` removes the hooks too.
- The guard hooks nudge each agent at most five times a session, the first
  time always; `GRAPHICLE_HOOK_NUDGE_CAP` sets another limit, and `0` lifts it.

### MCP

- `graphicle mcp` is one MCP server for any MCP client: `recall_project`
  returns original source evidence and current reviewed memory,
  `--allow-learning` adds the tools that propose memory, and the graph
  engine's tools answer under Graphify's names (`query_graph`, `get_node`,
  `get_neighbors`, `get_community`, `god_nodes`, `graph_stats` and
  `shortest_path`), with its resources, from the code graph that
  `graphicle sync` records. Each graph answer is the engine's text, then a
  citations block that names up to 20 of its nodes by file, line range and
  `stable_id` (the one `recall_project` cites for that code);
  `structuredContent` cites up to 100, with the checked byte range of each
  node whose file has not changed since. `as_of` reads an earlier graph.
  `--tools graph|memory` serves one half of the tools, `--set` fixes a
  `recall_project` switch for the session, and `--pull-requests` adds the
  engine's pull-request tools, which run the GitHub CLI, over stdio in the
  project's folder. While `graphicle serve` runs, the same tools answer over
  HTTP (`serve --mcp-tools` and `--mcp-set` work as `--tools` and `--set`).
- A connection to one project keeps recall, source reads and memory on that
  project. Its graph tools and graph-history tools read another project's
  code graph when `repo` names one the access key can read (over stdio, also
  a synced folder), and `graphicle mcp` runs with the key saved in the data
  folder, normally the owner's, which reads every project. To keep an agent
  to one project, connect it over HTTP with its own key and revoke that
  key's access to the other projects with `graph.access` (`docs/mcp.md`). A
  workspace connection (`graphicle mcp --workspace`, or
  `POST /mcp/WORKSPACE_ID`) serves every project the key can read, with
  `list_projects`.

### Freshness

- Before `ask`, `context`, `status` and each agent tool call (through
  `graphicle mcp` or the HTTP MCP endpoint of `graphicle serve`), Graphicle
  checks whether files changed since the last sync. It syncs a few changed
  files first, and otherwise says how many changed and suggests
  `graphicle sync`. The Git hooks sync in the background after commits,
  merges and checkouts. `graphicle config set freshness off` turns the check
  off.
- A sync of a folder whose files did not change converts no document again,
  so the check stays quick on large folders.

### Web app and SDKs

- `graphicle open` opens the web app (ask, sources, memory and the code
  graph); `graphicle serve` runs it with the HTTP API, also as a shared
  server for a team that manages its own keys (`docs/team.md`).
- A Python SDK (`graphicle-sdk`, imported as `graphicle_sdk`) and a
  TypeScript SDK talk to a running server. Neither is on a package registry
  yet; install them from `sdk/`.

### Limits

- A project takes up to 100,000 text files and 1 GiB of text, and a text
  file up to 8 MiB. Whoever runs Graphicle can raise each limit with
  `limits.<name>` (`graphicle config set limits.project_files 250000`) or a
  `GRAPHICLE_MAX_<NAME>` environment variable; a request through the API or
  MCP cannot. A project over a limit is refused with a message that names
  the limit and its setting, and one file never stops a sync: files past the
  analysis limits are analysed as far as the limits allow, and files that
  cannot be read are listed with the reason. `graphicle config show` lists
  the limits in effect, and `graphicle config get limits.<name>` prints one.
  The "Limits" section of `docs/configuration.md` lists every limit.

### Privacy

- Local first: the store is one SQLite file in your data folder, and the app
  and its HTTP and MCP endpoints listen on 127.0.0.1 by default.
- No telemetry and no account. Graphicle connects to the network only when
  you ask it to, for example for a model you configure or a connector you
  add; the README's privacy section lists every case.
- Sync respects `.gitignore` and skips symlinks, `.env` files, keys and
  credential files; session capture redacts credentials before anything is
  stored.

### Install

- macOS and Linux (glibc), on arm64 and x86_64: the Homebrew tap
  (`brew install graphicle-ai/tap/graphicle`), the install script, which
  checks each archive's SHA-256, or the release archives. There is no
  native Windows build yet.
