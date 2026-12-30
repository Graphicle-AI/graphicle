//! Milestone M3c regression tests: CLI, hooks, agent files, wiki, wiki_check,
//! long_context, pixel, spend, computer, graph_command, codex_config, muse_code.

use graphicle_runtime::{
    agent_detect, agent_instructions, codex_config, computer, fix, long_context, model, muse_code,
    project_wiki, session_memory, spend, wiki_check,
};
#[cfg(unix)]
use graphicle_runtime::{graph_command, local, store::Store};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

#[test]
fn fix_scrub_includes_pgpassfile_and_printable_stream_strips_split_ansi() {
    let config = model::Config::default();
    let scrub = fix::Scrub::of(&config);
    assert!(
        scrub.remove.iter().any(|k| k == "PGPASSFILE"),
        "{:?}",
        scrub.remove
    );
    assert!(
        scrub
            .remove
            .iter()
            .any(|k| k == graphicle_runtime::db::URL_ENV),
        "{:?}",
        scrub.remove
    );

    let mut out = String::new();
    let mut stream = fix::PrintableStream::default();
    stream.push("hi\u{1b}", &mut out);
    stream.push("[31m!", &mut out);
    stream.push("\u{1b}]0;owned\u{7}ok", &mut out);
    assert_eq!(out, "hi!ok");
    assert_eq!(fix::printable("ok\u{1b}[2Jx"), "okx");
}

#[test]
fn agent_instructions_and_graphify_section_ignore_commonmark_fences() {
    let doc = concat!(
        "# Guide\n\n",
        "````markdown\n",
        "<!-- graphicle:start -->\n",
        "example\n",
        "<!-- graphicle:end -->\n",
        "## graphify\n",
        "````\n",
    );
    assert!(!agent_instructions::present(doc));
    assert!(agent_detect::graphify_section(doc).is_none());

    let real = concat!(
        "## graphify\n",
        "```sh\n",
        "# Heading inside fence\n",
        "```\n",
        "Still inside graphify.\n",
        "## Next Section\n",
        "Keep this.\n",
    );
    let (start, end) = agent_detect::graphify_section(real).unwrap();
    assert_eq!(start, 0);
    assert_eq!(end, 5);
}

#[test]
fn codex_config_reinsert_respects_table_boundaries_and_crlf() {
    let config = concat!(
        "model = \"o4\"\r\n\r\n",
        "[mcp_servers.docs]\r\n",
        "command = \"npx\"\r\n",
        "args = [\r\n",
        "  \"-y\",\r\n",
        "  \"docs-mcp\",\r\n",
        "]\r\n\r\n",
        "[mcp_servers.docs.env]\r\n",
        "TOKEN = \"1\"\r\n\r\n",
        "[profiles.fast]\r\n",
        "model = \"o4-mini\"\r\n",
    );
    let removed = "[mcp_servers.graphify]\r\ncommand = \"npx\"\r\nargs = [\"graphify\"]";
    // Line 5 falls inside the multi-line args array AND before `[mcp_servers.docs.env]`.
    let reinserted = codex_config::reinsert(config, removed, 5);
    assert!(reinserted.contains("\r\n"), "{reinserted}");
    // It must advance past `[mcp_servers.docs.env]` and not corrupt `[mcp_servers.docs]`.
    let docs_pos = reinserted.find("[mcp_servers.docs]").unwrap();
    let env_pos = reinserted.find("[mcp_servers.docs.env]").unwrap();
    let graphify_pos = reinserted.find("[mcp_servers.graphify]").unwrap();
    let profiles_pos = reinserted.find("[profiles.fast]").unwrap();
    assert!(
        graphify_pos > env_pos && graphify_pos < profiles_pos,
        "{reinserted}"
    );
    assert!(docs_pos < env_pos);
    let found = codex_config::tables(&reinserted.replace("\r\n", "\n"));
    assert_eq!(found.len(), 2);
}

#[test]
fn muse_code_purge_packs_isolates_projects_by_sha256_and_legacy_names() {
    assert!(muse_code::is_project_pack_file(
        &format!("{}-2500.md", graphicle_memory::text::sha256(b"org/app")),
        "org/app"
    ));
    assert!(!muse_code::is_project_pack_file(
        &format!("{}-2500.md", graphicle_memory::text::sha256(b"org_app")),
        "org/app"
    ));
    assert!(muse_code::is_project_pack_file("foo-2500.md", "foo"));
    assert!(!muse_code::is_project_pack_file("foo_bar-2500.md", "foo"));

    let dir = TempDir::new().unwrap();
    let packs = dir.path().join(muse_code::PACK_FOLDER);
    std::fs::create_dir_all(&packs).unwrap();
    let p1_hash = graphicle_memory::text::sha256(b"org/app");
    let p2_hash = graphicle_memory::text::sha256(b"org_app");
    std::fs::write(packs.join(format!("{p1_hash}-2500.md")), "pack1").unwrap();
    std::fs::write(packs.join(format!("{p1_hash}-2500.lock")), "").unwrap();
    std::fs::write(packs.join(format!("{p2_hash}-2500.md")), "pack2").unwrap();
    std::fs::write(packs.join("org_app-2500.md"), "legacy2").unwrap();

    let removed = muse_code::purge_packs(dir.path(), "org/app").unwrap();
    // Wait: both "org/app" and "org_app" share legacy_safe "org_app"; ensure SHA-256 pack1 + lock removed
    // and SHA-256 pack2 is preserved.
    assert!(removed >= 2);
    assert!(!packs.join(format!("{p1_hash}-2500.md")).exists());
    assert!(!packs.join(format!("{p1_hash}-2500.lock")).exists());
    assert!(packs.join(format!("{p2_hash}-2500.md")).exists());
}

#[test]
fn project_wiki_escapes_backtick_runs_yaml_frontmatter_and_hook_worktree_guard() {
    // CommonMark double-backtick span keeps inner single backtick verbatim,
    // while links outside the span are escaped.
    assert_eq!(
        project_wiki::escape_markdown("``a ` [b]`` [x](y)"),
        "``a ` [b]`` \\[x\\]\\(y\\)"
    );
    let record = json!({
        "digest": "sha1\n---\nfake: true",
        "model": "m:evil\n---\narea: pwn",
        "profile": "default",
        "written_at": "2026-12-26T00:00:00Z",
        "commit": "abcdef123456",
        "files": ["src/`bad`.rs"],
        "docs": ["docs/a.md:1"],
        "memories": [{"id": "m1", "title": "Bad `title`\n# Injected"}],
        "reply": {
            "title": "Area\n# Injected",
            "summary": "Summary",
            "purpose": [{"text": "Purpose", "citations": ["src/`bad`.rs:1"]}],
            "key_parts": [],
            "connections": [],
            "docs_and_memories": [],
            "open_questions": ["Question?"]
        }
    });
    let rendered = project_wiki::render("area", &record, &[]);
    assert!(project_wiki::is_article(&rendered));
    let fm_end = rendered[4..].find("\n---\n").unwrap() + 4;
    let fm = &rendered[4..fm_end];
    assert!(!fm.contains("fake: true\n"), "{fm}");
    assert!(!fm.contains("\narea: pwn"), "{fm}");
    assert!(rendered.contains("``src/`bad`.rs``"), "{rendered}");
    assert!(rendered.contains("# Area # Injected\n"), "{rendered}");

    let block = project_wiki::hook_block(
        Path::new("/tmp/repo"),
        Path::new("/usr/local/bin/graphicle"),
        None,
        0.5,
        None,
    )
    .unwrap();
    assert!(block.contains("[ \"$t\" = "), "{block}");
    assert!(block.contains("GIT_OBJECT_DIRECTORY"), "{block}");
}

#[test]
fn long_context_budget_tree_and_citations_enforce_bounds_and_dedup() {
    let small: model::Profile = serde_json::from_value(json!({
        "protocol": "chat",
        "base_url": "https://api.example.com/v1",
        "model": "m",
        "input_limit": 4_500
    }))
    .unwrap();
    assert!(long_context::budget_with(&small, None, Some(0.5)).is_err());

    let cites = long_context::citations("see src/a.rs:10 and src/b.rs:20 and src/a.rs:10 again");
    assert_eq!(cites.len(), 2);

    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("ok.rs"), "line1\nline2\n").unwrap();
    let mut tree = long_context::Tree::new(Some(dir.path().to_path_buf()));
    assert_eq!(tree.lines("ok.rs"), Some(2));
    assert_eq!(tree.lines("../etc/passwd"), None);
    assert_eq!(tree.lines("..\\etc\\passwd"), None);

    #[cfg(unix)]
    {
        let link = dir.path().join("link.rs");
        std::os::unix::fs::symlink(dir.path().join("ok.rs"), &link).unwrap();
        assert_eq!(tree.lines("link.rs"), Some(2));

        let fifo = dir.path().join("pipe.rs");
        let c_fifo = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(tree.lines("pipe.rs"), None);
    }
}

#[test]
fn wiki_check_files_and_patch_enforce_confinement_and_bounds() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn f() {}\n").unwrap();
    let mut heads = BTreeMap::new();
    heads.insert(
        "a.rs".to_string(),
        graphicle_memory::text::sha256(b"fn f() {}\n"),
    );
    let files = wiki_check::Files {
        folder: Some(dir.path()),
        heads: heads.clone(),
    };
    assert!(files.read("..\\a.rs").is_none());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("a.rs"), dir.path().join("sym.rs")).unwrap();
        let mut sym_heads = heads;
        sym_heads.insert(
            "sym.rs".to_string(),
            graphicle_memory::text::sha256(b"fn f() {}\n"),
        );
        let sym_files = wiki_check::Files {
            folder: Some(dir.path()),
            heads: sym_heads,
        };
        assert!(sym_files.read("sym.rs").is_none());
    }
    assert_eq!(wiki_check::patch("a.rs", "one\n", 0, 1, "two"), "");
    assert_eq!(wiki_check::patch("a.rs", "one\n", 1, 5, "two"), "");
}

#[test]
fn spend_and_computer_account_for_images_overflow_and_ansi_controls() {
    let dir = TempDir::new().unwrap();
    let profile: model::Profile = serde_json::from_value(json!({
        "protocol": "responses",
        "base_url": "https://api.example.com/v1",
        "model": "sam-3.1",
        "output_limit": 100,
        "max_cost_per_call": 0.01,
        "price": {"input": 0.0, "output": 0.0, "per_image": 0.02}
    }))
    .unwrap();
    let err = spend::reserve_with_images(dir.path(), "sam", &profile, 0, 1, chrono::Utc::now())
        .unwrap_err();
    assert!(err.to_string().contains("max_cost_per_call"), "{err}");

    // Huge dimension PNG header in data URL must not overflow image_tokens().
    use base64::Engine as _;
    let mut huge = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    huge.extend_from_slice(&u32::MAX.to_be_bytes());
    huge.extend_from_slice(&u32::MAX.to_be_bytes());
    huge.extend_from_slice(&[8, 6, 0, 0, 0]);
    let data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&huge)
    );
    assert!(computer::image_tokens(&data_url) >= 1);

    let described = computer::describe(&json!({
        "type": "keypress",
        "keys": ["CTRL", "\u{1b}[31mALT\u{1b}[0m"]
    }));
    assert!(!described.contains('\u{1b}'), "{described}");
    assert_eq!(described, "keys CTRL+ALT");
}

#[cfg(unix)]
#[test]
fn graph_command_locate_rejects_symlinks_and_world_writable_binaries() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("graphicle");
    let engine = bin.join(graph_command::ENGINE);

    // Symlinked engine binary must be refused.
    let target = dir.path().join("real-engine");
    std::fs::write(&target, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&target, &engine).unwrap();
    assert_eq!(graph_command::locate(Some(&program), None), None);
    std::fs::remove_file(&engine).unwrap();

    // World-writable engine binary (0777) must be refused.
    std::fs::write(&engine, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(graph_command::locate(Some(&program), None), None);

    // Owner-only or group/other read+exec (0755) is accepted.
    std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(graph_command::locate(Some(&program), None), Some(engine));
}

#[test]
fn cli_redis_worker_validates_queue_before_env_and_blocks_secret_env_exfil() {
    let dir = TempDir::new().unwrap();
    let models = dir.path().join("models.json");
    std::fs::write(
        &models,
        json!({
            "default_model": "m",
            "models": {
                "m": {
                    "protocol": "anthropic",
                    "base_url": "https://api.anthropic.com/v1",
                    "model": "fixture",
                    "key_env": "GRAPHICLE_TEST_MODEL_KEY"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Non-loopback plaintext redis:// must fail validation BEFORE env lookup.
    let bad_queue = dir.path().join("bad-queue.json");
    std::fs::write(
        &bad_queue,
        json!({
            "endpoint": "redis://redis.example.com:6379",
            "namespace": "fixture",
            "credential_ref": "GRAPHICLE_TEST_MISSING_ENV"
        })
        .to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_graphicle"))
        .arg("--config")
        .arg(&models)
        .args(["redis-worker", "--queue-config"])
        .arg(&bad_queue)
        .arg("--once")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("Worker queue credential environment variable is unavailable"),
        "env lookup happened before queue validation: {stderr}"
    );

    // Exfiltrating a provider/store secret env via credential_ref must be refused.
    let exfil_queue = dir.path().join("exfil-queue.json");
    std::fs::write(
        &exfil_queue,
        json!({
            "endpoint": "redis://127.0.0.1:1",
            "namespace": "fixture",
            "credential_ref": "GRAPHICLE_TEST_MODEL_KEY"
        })
        .to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_graphicle"))
        .arg("--config")
        .arg(&models)
        .args(["redis-worker", "--queue-config"])
        .arg(&exfil_queue)
        .arg("--once")
        .env("GRAPHICLE_TEST_MODEL_KEY", "secret-model-key")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("GRAPHICLE_REDIS_PASSWORD"),
        "expected dedicated queue password refusal: {stderr}"
    );

    // Symlinked queue config must be refused.
    #[cfg(unix)]
    {
        let sym_queue = dir.path().join("sym-queue.json");
        std::os::unix::fs::symlink(&exfil_queue, &sym_queue).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_graphicle"))
            .arg("--config")
            .arg(&models)
            .args(["redis-worker", "--queue-config"])
            .arg(&sym_queue)
            .arg("--once")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
}

#[test]
fn session_memory_compaction_note_confines_root_and_refuses_symlinks() {
    let dir = TempDir::new().unwrap();
    let claude_config = dir.path().join("claude-config");
    let projects = claude_config.join("projects");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let record = json!({
        "type": "user",
        "sessionId": "s-compaction",
        "message": {"role": "user", "content": "CONFIDENTIAL COMPACTION PROMPT"}
    });
    let outside_jsonl = outside.join("secret.jsonl");
    std::fs::write(&outside_jsonl, format!("{record}\n")).unwrap();
    let inside_jsonl = projects.join("inside.jsonl");
    std::fs::write(&inside_jsonl, format!("{record}\n")).unwrap();

    // Library helper must accept regular in-root transcripts and reject out-of-root and symlinked ones.
    let inside_payload = json!({
        "source": "compact",
        "session_id": "s-compaction",
        "transcript_path": inside_jsonl,
    });
    let note = session_memory::compaction_note_in(&projects, &inside_payload).unwrap();
    assert!(note.contains("CONFIDENTIAL COMPACTION PROMPT"), "{note}");

    let outside_payload = json!({
        "source": "compact",
        "session_id": "s-compaction",
        "transcript_path": outside_jsonl,
    });
    assert!(session_memory::compaction_note_in(&projects, &outside_payload).is_none());

    #[cfg(unix)]
    {
        use std::io::Write;
        let link_inside = projects.join("link.jsonl");
        std::os::unix::fs::symlink(&outside_jsonl, &link_inside).unwrap();
        let link_payload = json!({
            "source": "compact",
            "session_id": "s-compaction",
            "transcript_path": link_inside,
        });
        assert!(session_memory::compaction_note_in(&projects, &link_payload).is_none());

        // End-to-end hook (`session-start`, source = compact, after_compaction = true) must not quote
        // out-of-root or symlinked transcripts.
        let data = dir.path().join("data");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.md"), "Hello.\n").unwrap();
        let store = Store::open(&data).unwrap();
        let mut session = local::session(&store, true).unwrap();
        local::sync(&store, &mut session, &repo, None).unwrap();
        std::fs::write(
            data.join("models.json"),
            json!({"session_memory": {"after_compaction": true}}).to_string(),
        )
        .unwrap();

        for (label, path) in [
            ("outside", outside_jsonl.as_path()),
            ("symlink", link_inside.as_path()),
        ] {
            let input = json!({
                "source": "compact",
                "session_id": "s-compaction",
                "cwd": repo,
                "transcript_path": path,
            });
            let mut child = Command::new(env!("CARGO_BIN_EXE_graphicle"))
                .arg("--data-dir")
                .arg(&data)
                .args(["hook", "claude-code", "session-start"])
                .env("CLAUDE_CONFIG_DIR", &claude_config)
                .current_dir(&repo)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.to_string().as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{label}");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                !stdout.contains("CONFIDENTIAL COMPACTION PROMPT"),
                "{label}: {stdout}"
            );
        }
    }
}
