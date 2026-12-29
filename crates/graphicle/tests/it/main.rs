//! The runtime's integration tests, compiled into one test binary (`it`)
//! instead of one statically linked executable per file. The files moved here
//! from `tests/` as modules of this crate (their `include_str!` paths now
//! start one folder further up), and every test keeps its name under its
//! module: `cargo test --test it workflows::` runs one file's tests.
//!
//! Two suites stay binaries of their own, because they change state the
//! whole process shares: `tests/extension.rs` installs a probe extension in
//! the process-wide registry, and `tests/embedding_cache.rs` sets
//! `GRAPHICLE_EMBEDDING_CACHE` for the process.

/// Installs the edition under test before a fixture is built: nothing in
/// Graphicle Core. An extension crate can compile these suites into its own
/// test binary, whose `edition_setup` installs its extensions; the suites
/// call `crate::edition_setup()` and `crate::fork_guard`.
pub fn edition_setup() {}

/// Child processes versus tests that rely on flock exclusivity.
mod fork_guard;

/// The fixture-home environment of the command-line suites' children.
mod child_env;

mod agent_context;
mod archived;
mod ask;
mod async_requests;
mod auto_observe;
mod backends;
mod busy_server;
mod cache_review;
mod capture;
mod capture_clients;
mod capture_turns;
mod code_relationships;
mod composition;
mod connector_reuse;
mod connector_sync;
mod conversations;
mod core_limits;
mod cross_repo;
mod data_dir;
mod deletion;
mod doc_links;
mod easy_flow;
mod easy_review;
mod easy_setup;
mod embedding_batch;
mod embedding_workflow;
#[cfg(not(windows))]
mod empty_home;
mod evidence_windows;
mod expansion;
mod fault_isolation;
mod fix_command;
mod forgetting;
mod freshness;
#[cfg(unix)]
mod git_start;
mod grammar_copies;
mod graph_always;
mod graph_command;
mod graph_history;
mod graph_projection;
mod grounded_v2;
mod grounded_v3;
mod hosted_worker;
mod import_links;
mod invalidation;
mod jobs_bounds;
mod large_workspace;
mod lean_replies;
mod local_access;
mod local_inference;
mod long_context_cache;
mod long_names;
mod many_projects;
mod memory_facts;
mod memory_handoffs;
mod memory_namespace;
mod memory_symbols;
mod metadata_where;
mod observer;
mod offboard;
mod one_server;
mod outgoing;
mod passage_index;
mod pdf_unicode;
mod permissions_refresh;
mod pixel;
mod postgres_store;
mod private_turns;
mod product_workspace;
mod project_identity;
mod provider_http_hosts;
mod query_code_graph_arm;
mod query_file;
mod query_graph_source;
mod query_variants;
mod read_only;
mod read_only_agents;
mod receipts;
mod redis_queue;
mod redis_worker;
mod release_0_4;
mod rerank_depth;
mod retention;
mod retrieval_defaults;
mod review_command;
mod revocation;
mod scale_bounds;
mod see;
mod selective_integration;
mod service_gaps;
mod session_forget;
mod source_lookup;
mod sqlite_wal;
mod stale_mentions;
mod store_compat;
mod structured_memory;
mod symbol_links;
mod temporal_graph;
mod terminal_text;
mod ux_terminal;
mod wiki;
mod workflows;
mod workspace_scope;
