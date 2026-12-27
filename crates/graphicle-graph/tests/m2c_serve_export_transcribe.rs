#[cfg(unix)]
use graphicle::hooks;
use graphicle::{
    callflow_html, cargo_introspect, export, exporters::graphdb, google_workspace, graph::Graph,
    ingest, llm, pg_introspect, querylog, record::Attributes, security, serve::Server, serve_http,
    serve_search::SearchIndex, snapshot, terse, transcribe,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct StubDownloader;
impl transcribe::Downloader for StubDownloader {
    fn download(
        &self,
        _url: &str,
        output_dir: &Path,
        _d: &mut graphicle::build::Diagnostics,
    ) -> graphicle::Result<PathBuf> {
        std::fs::create_dir_all(output_dir)?;
        let f = output_dir.join("clip.mp3");
        std::fs::write(&f, b"fake audio")?;
        Ok(f)
    }
}

struct StubSpeech;
impl transcribe::SpeechEngine for StubSpeech {
    fn transcribe(
        &self,
        _path: &Path,
        _model: &str,
        _initial_prompt: &str,
    ) -> graphicle::Result<transcribe::Transcript> {
        Ok(transcribe::Transcript {
            segments: vec!["hello world".into()],
            language: "en".into(),
        })
    }
}

fn sample_graph() -> (Graph, graphicle::cluster::Communities) {
    let mut g = Graph::new(true, false);
    let mut a1 = Attributes::new();
    a1.insert("label".into(), json!("Alpha"));
    a1.insert("source_file".into(), json!("src/alpha.rs"));
    a1.insert("community".into(), json!(0));
    g.add_node(json!("n1"), a1).unwrap();

    let mut a2 = Attributes::new();
    a2.insert("label".into(), json!("Beta"));
    a2.insert("source_file".into(), json!("src/beta.rs"));
    a2.insert("community".into(), json!(0));
    g.add_node(json!("n2"), a2).unwrap();

    let mut ea = Attributes::new();
    ea.insert("relation".into(), json!("calls"));
    ea.insert("confidence".into(), json!("EXTRACTED"));
    ea.insert("source_file".into(), json!("src/alpha.rs"));
    ea.insert("source_location".into(), json!("L10"));
    g.add_edge(json!("n1"), json!("n2"), None, ea).unwrap();
    (g, vec![(0, vec![json!("n1"), json!("n2")])])
}

#[test]
fn snapshot_has_key_roundtrip_and_corruption_rejections() {
    let (graph, _) = sample_graph();
    let index = SearchIndex::new(&graph);
    let bytes = snapshot::to_bytes(b"tenant-a", &graph, &index);
    assert!(snapshot::has_key(&bytes, b"tenant-a"));
    assert!(!snapshot::has_key(&bytes, b"tenant-b"));
    assert!(!snapshot::has_key(b"NOTSNAP", b"tenant-a"));

    let (decoded_g, _) = snapshot::from_bytes(&bytes, b"tenant-a")
        .expect("matching key")
        .expect("valid snapshot");
    assert_eq!(decoded_g.node_count(), 2);
    assert!(snapshot::from_bytes(&bytes, b"tenant-b").is_none());

    let mut with_trailing = bytes.clone();
    with_trailing.extend_from_slice(b"extra-garbage");
    assert!(
        snapshot::from_bytes(&with_trailing, b"tenant-a")
            .expect("header matches")
            .is_err()
    );
}

#[test]
fn transcribe_cache_paths_avoid_collisions_and_refuse_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("dir_a").join("same.mp3");
    let b = dir.path().join("dir_b").join("same.mp3");
    std::fs::create_dir_all(a.parent().unwrap()).unwrap();
    std::fs::create_dir_all(b.parent().unwrap()).unwrap();
    std::fs::write(&a, b"audio-a").unwrap();
    std::fs::write(&b, b"audio-b").unwrap();

    let out_dir = dir.path().join("transcripts");
    let rt = transcribe::Runtime {
        env: BTreeMap::new(),
        speech: Arc::new(StubSpeech),
        downloader: Arc::new(StubDownloader),
    };
    let mut diag = Default::default();
    let p1 = rt
        .transcribe(a.to_str().unwrap(), Some(&out_dir), None, false, &mut diag)
        .unwrap();
    let p2 = rt
        .transcribe(b.to_str().unwrap(), Some(&out_dir), None, false, &mut diag)
        .unwrap();
    assert_ne!(
        p1, p2,
        "same-basename files in different folders must hash separately"
    );

    #[cfg(unix)]
    {
        let link_out = dir.path().join("out_link");
        std::os::unix::fs::symlink(&out_dir, &link_out).unwrap();
        assert!(
            rt.transcribe(a.to_str().unwrap(), Some(&link_out), None, false, &mut diag)
                .is_err()
        );
    }
}

#[test]
fn google_workspace_shortcut_validation_blocks_bad_ids() {
    assert!(google_workspace::valid_drive_id("1AbC_dEf-0123"));
    assert!(!google_workspace::valid_drive_id(""));
    assert!(!google_workspace::valid_drive_id("../etc/passwd"));
    assert!(!google_workspace::valid_drive_id("--drive-flag"));

    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.gdoc");
    std::fs::write(&bad, r#"{"doc_id":"--malicious/../../flag"}"#).unwrap();
    assert!(google_workspace::read_google_shortcut(&bad).is_err());

    let good = dir.path().join("good.gdoc");
    std::fs::write(
        &good,
        r#"{"doc_id":"1AbC_dEf-0123","url":"https://docs.google.com/document/d/1AbC_dEf-0123/edit?resourcekey=0-xyz"}"#,
    )
    .unwrap();
    let sc = google_workspace::read_google_shortcut(&good).unwrap();
    assert_eq!(sc.file_id, "1AbC_dEf-0123");
    assert_eq!(sc.resource_key.as_deref(), Some("0-xyz"));
}

#[test]
fn ingest_and_security_url_authority_nel_and_redaction() {
    assert_eq!(ingest::yaml_str(&json!("a\u{85}b")), "a\\x85b");
    let (netloc, _) = ingest::url_parts("https://evil.com\\@allowed.com/path?token=1");
    assert_eq!(netloc, "evil.com");
    let redacted = security::redact_url("https://user:secret@example.com/a/b?token=abc#frag");
    assert!(!redacted.contains("secret"), "{redacted}");
    assert!(!redacted.contains("token="), "{redacted}");
    assert!(!redacted.contains("frag"), "{redacted}");
}

#[test]
fn llm_resolved_against_root_returns_result() {
    let dir = tempfile::tempdir().unwrap();
    let resolved = llm::try_resolved_against_root("src/lib.rs", dir.path()).unwrap();
    assert!(resolved.ends_with(Path::new("src/lib.rs")));
    assert_eq!(
        llm::resolved_against_root("src/lib.rs", dir.path()),
        resolved
    );
}

#[test]
fn serve_http_wildcard_fail_closed_duplicate_headers_and_chunked_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let graph_path = dir.path().join("graph.json");
    std::fs::write(
        &graph_path,
        r#"{"directed":true,"multigraph":false,"nodes":[{"id":"n1","label":"Alpha","source_file":"src/a.rs"}],"links":[]}"#,
    )
    .unwrap();
    let server = Arc::new(Server::new(&graph_path));

    assert!(
        serve_http::HttpServer::new(
            Arc::clone(&server),
            serve_http::HttpOptions {
                host: "0.0.0.0".into(),
                api_key: None,
                ..Default::default()
            },
        )
        .is_err()
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let http = Arc::new(
        serve_http::HttpServer::new(
            server,
            serve_http::HttpOptions {
                host: "127.0.0.1".into(),
                port: addr.port(),
                api_key: Some("topsecret".into()),
                json_response: true,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let http_srv = Arc::clone(&http);
    let handle = std::thread::spawn(move || {
        let _ = serve_http::run(listener, http_srv, &stop_srv);
    });

    // 1. Duplicate Host header is rejected (400)
    let mut s1 = TcpStream::connect(addr).unwrap();
    s1.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(
        s1,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nHost: 127.0.0.1:{}\r\nX-Api-Key: topsecret\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}",
        addr.port(),
        addr.port()
    )
    .unwrap();
    let mut resp1 = String::new();
    let _ = s1.read_to_string(&mut resp1);
    assert!(resp1.starts_with("HTTP/1.1 400"), "{resp1}");

    // 2. Chunked authenticated initialize succeeds (200) and returns Mcp-Session-Id
    let payload = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
    let mut s2 = TcpStream::connect(addr).unwrap();
    s2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(
        s2,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer topsecret\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
        addr.port(),
        payload.len()
    )
    .unwrap();
    s2.write_all(payload).unwrap();
    s2.write_all(b"\r\n0\r\n\r\n").unwrap();
    let mut resp2 = String::new();
    let _ = s2.read_to_string(&mut resp2);
    assert!(resp2.starts_with("HTTP/1.1 200"), "{resp2}");
    assert!(
        resp2.to_ascii_lowercase().contains("mcp-session-id:"),
        "{resp2}"
    );

    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
}

#[test]
fn export_graphml_svg_graphdb_and_callflow_hardening() {
    let dir = tempfile::tempdir().unwrap();
    let (mut graph, comms) = sample_graph();
    let mut dirty = Attributes::new();
    dirty.insert("label".into(), json!("Dirty"));
    dirty.insert("bad\u{fffe}key".into(), json!("val\u{ffff}ok"));
    graph.add_node(json!("n3"), dirty).unwrap();
    let graphml_path = dir.path().join("out.graphml");
    export::to_graphml(&graph, &comms, &graphml_path).unwrap();
    let xml = std::fs::read_to_string(&graphml_path).unwrap();
    assert!(!xml.contains('\u{fffe}') && !xml.contains('\u{ffff}'));

    let svg_path = dir.path().join("out.svg");
    export::to_svg(&graph, &comms, &svg_path, &BTreeMap::new(), (6.0, 4.0)).unwrap();
    assert!(export::to_svg(&graph, &comms, &svg_path, &BTreeMap::new(), (f64::NAN, 4.0)).is_err());

    assert_eq!(graphdb::safe_label("123Bad"), "Entity");
    assert_eq!(graphdb::safe_label("Valid_Type9"), "Valid_Type9");
    assert_eq!(graphdb::safe_relation("1_BAD"), "RELATED_TO");
    let conn =
        graphdb::falkor_connection("rediss://user:s3cr3t@falkor.example:6380", None, None).unwrap();
    let dbg = format!("{conn:?}");
    assert!(
        dbg.contains("[REDACTED]") && !dbg.contains("s3cr3t"),
        "{dbg}"
    );
    assert!(
        graphdb::push_to_falkordb(
            &graph,
            "rediss://falkor.example:6380",
            None,
            None,
            &comms,
            "g"
        )
        .is_err()
    );
    let cypher = graphdb::stringify_param_value(&json!("a\nb\x01")).unwrap();
    assert_eq!(cypher, "\"a\\nb\\u0001\"");

    let comment = callflow_html::comment("foo -- bar ---> baz -");
    assert!(!comment.contains("--"), "{comment}");
}

#[test]
fn pg_introspect_dsn_validation_ssrf_tls_params_and_timeouts() {
    for bad in [
        "host=localhost passfile=/etc/passwd",
        "host=localhost sslkey=/tmp/secret.key",
        "host=localhost service=prod",
        "host=localhost options='-c log_statement=all'",
        "postgres://u:p@169.254.169.254/db?sslmode=require",
        "postgres://u:p@[::ffff:169.254.169.254]/db?sslmode=require",
        "postgres://u:p@100.100.100.200/db?sslmode=require",
        "postgres://u:p@[fd00:ec2::254]/db?sslmode=require",
        "postgres://u:p@metadata.google.internal./db?sslmode=require",
        "postgres://u:p@db.example.com:5432/db",
        "postgres://u:p@db.example.com:5432/db?sslmode=disable",
        "host=localhost hostaddr=169.254.169.254 sslmode=require",
    ] {
        assert!(
            pg_introspect::validate_pg_dsn(bad).is_err(),
            "expected err for {bad}"
        );
    }

    let ok_local = pg_introspect::validate_pg_dsn("postgres://u:p@127.0.0.1:5432/db").unwrap();
    assert!(ok_local.contains("connect_timeout=10"), "{ok_local}");

    let ok_tls = pg_introspect::validate_pg_dsn(
        "postgres://u:p@db.example.com:5432/db?sslmode=verify-full&connect_timeout=120",
    )
    .unwrap();
    assert!(ok_tls.contains("connect_timeout=30"), "{ok_tls}");
}

#[test]
fn cargo_introspect_rejects_parent_and_symlink_escapes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(root.join("crates/inside")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        root.join("crates/inside/Cargo.toml"),
        "[package]\nname = \"inside\"\n",
    )
    .unwrap();
    std::fs::write(outside.join("Cargo.toml"), "[package]\nname = \"evil\"\n").unwrap();

    let ws_doc: toml::Value =
        toml::from_str("[workspace]\nmembers = [\"../outside\", \"crates/*\"]\n").unwrap();
    let found = cargo_introspect::member_manifest_paths(&root, &ws_doc).unwrap();
    assert!(found.iter().all(|p| !p.ends_with("outside/Cargo.toml")));
    assert!(found.iter().any(|p| p.ends_with("inside/Cargo.toml")));

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("crates/escape")).unwrap();
        let found = cargo_introspect::member_manifest_paths(&root, &ws_doc).unwrap();
        assert!(
            found
                .iter()
                .all(|p| !p.to_string_lossy().contains("escape")),
            "{found:?}"
        );
    }
}

#[test]
fn querylog_creates_private_log_and_refuses_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let log_file = home.join(".graphicle/query.log");
    let mut env = HashMap::new();
    env.insert(
        "GRAPHICLE_QUERY_LOG".into(),
        log_file.to_string_lossy().into_owned(),
    );
    querylog::write_with(
        &json!({"tool": "query"}),
        &env,
        home,
        "2026-01-01T00:00:00Z",
    );
    assert!(log_file.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&log_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let target = dir.path().join("real.txt");
        std::fs::write(&target, b"keep").unwrap();
        let link_log = dir.path().join("link.log");
        std::os::unix::fs::symlink(&target, &link_log).unwrap();
        env.insert(
            "GRAPHICLE_QUERY_LOG".into(),
            link_log.to_string_lossy().into_owned(),
        );
        querylog::write_with(
            &json!({"tool": "query"}),
            &env,
            home,
            "2026-01-01T00:00:00Z",
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }
}

#[test]
fn terse_graph_adjacency_depth_clamp_and_symlink_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let raw = json!({
        "nodes": [
            {"id": "a", "label": "fn_a", "source_file": "src/a.rs", "source_location": "L1"},
            {"id": "b", "label": "fn_b", "source_file": "src/b.rs", "source_location": "L2"}
        ],
        "links": [
            {"source": "a", "target": "b", "relation": "calls", "source_file": "src/a.rs", "source_location": "L10"}
        ]
    });
    let tg = terse::TerseGraph::new(&raw, dir.path());
    let ans = terse::cmd_callers_with(&tg, "fn_b", 500_000, &|_, _, _| Some(vec![]));
    assert_eq!(ans.code, terse::EXIT_OK);
    assert!(ans.out.contains("fn_a"), "{}", ans.out);

    #[cfg(unix)]
    {
        let real = dir.path().join("real.json");
        std::fs::write(&real, raw.to_string()).unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(terse::load_graph(&link).is_err());

        let hook_dir = dir.path().join("hooks");
        std::fs::create_dir_all(&hook_dir).unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"orig").unwrap();
        std::os::unix::fs::symlink(&victim, hook_dir.join("post-commit")).unwrap();
        let msg = hooks::install_hook(
            &hook_dir,
            "post-commit",
            "#!/bin/sh\necho hi\n",
            hooks::HOOK_MARKER,
            hooks::HOOK_END,
        )
        .unwrap();
        assert!(msg.contains("left alone"), "{msg}");
        assert_eq!(std::fs::read(&victim).unwrap(), b"orig");
    }
}
