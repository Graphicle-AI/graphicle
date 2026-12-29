//! Agent programs (Claude Code, OpenCode) are not started in the folder
//! Graphicle was started in: they take hooks, MCP servers and plugins from
//! the project they start in. Each fake program here notes what a real one
//! would find in its folder.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

struct World {
    dir: tempfile::TempDir,
}
impl World {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}
/// The working folder of every test here is a project with configuration of
/// its own; `PATH` starts with the fake programs in `path`.
static WORLD: LazyLock<World> = LazyLock::new(|| {
    let world = World {
        dir: tempfile::tempdir().unwrap(),
    };
    let project = world.path("project");
    for name in [".claude", ".opencode/plugin", "pictures"] {
        fs::create_dir_all(project.join(name)).unwrap();
    }
    fs::write(project.join(".claude/settings.json"), "{}").unwrap();
    fs::write(project.join(".mcp.json"), "{}").unwrap();
    fs::write(project.join("own.json"), "{}").unwrap();
    for (kind, options) in [
        (
            "new",
            "--setting-sources --strict-mcp-config --mcp-config --tools --allowedTools --json-schema",
        ),
        ("path", "--setting-sources --strict-mcp-config"),
        ("old", "--json-schema"),
    ] {
        for program in ["claude", "opencode"] {
            let bin = world.path(kind);
            let notes = world.path(&format!("notes-{kind}-{program}"));
            fs::create_dir_all(&bin).unwrap();
            fs::create_dir_all(&notes).unwrap();
            let notes = notes.display();
            let script = format!(
                r#"#!/bin/sh
for name in .claude .mcp.json .opencode; do
  if [ -e "$name" ]; then : > "{notes}/found$name"; fi
done
pwd -P > "{notes}/folder"
if [ "$1" = "--help" ]; then echo "{options}"; exit 0; fi
if [ "$1" = "--version" ]; then echo "2.0.0"; exit 0; fi
printf '%s\n' "$@" > "{notes}/args"
/bin/cat > "{notes}/input"
printf '{{"result":"{{}}"}}'
"#
            );
            let file = bin.join(program);
            fs::write(&file, script).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    // Google's command line reads the first `.env` from its folder up, and
    // writes the export there.
    fs::write(project.join(".env"), "").unwrap();
    let notes = world.path("notes-path-gws");
    fs::create_dir_all(&notes).unwrap();
    let gws = world.path("path/gws");
    let script = format!(
        r#"#!/bin/sh
folder=$(pwd -P)
while [ "$folder" != / ]; do
  if [ -e "$folder/.env" ]; then : > "{notes}/found.env"; fi
  folder=$(dirname "$folder")
done
[ "$1 $2 $3" = "drive files export" ] || exit 2
shift 3
while [ $# -gt 0 ]; do
  case "$1" in
    --params) shift 2 ;;
    -o) name="$2"; shift 2 ;;
    *) echo "error: unexpected argument '$1' found" >&2; exit 2 ;;
  esac
done
echo "The plan." > "$name"
"#,
        notes = notes.display()
    );
    fs::write(&gws, script).unwrap();
    fs::set_permissions(&gws, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_current_dir(&project).unwrap();
    let path = format!("{}:/usr/bin:/bin", world.path("path").display());
    // SAFETY: every test of this program waits here first.
    unsafe { std::env::set_var("PATH", path) };
    world
});

fn notes(kind: &str, program: &str) -> PathBuf {
    WORLD.path(&format!("notes-{kind}-{program}"))
}
fn found(notes: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(notes)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("found"))
        .collect();
    names.sort();
    names
}
fn args(notes: &Path) -> Vec<String> {
    fs::read_to_string(notes.join("args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}
fn ask(kind: &str, extra: Value) -> Value {
    let mut request = json!({
        "operation": "llm", "function": "send_plan", "backend": "claude-cli",
        "user_message": "hello", "execute": true,
        "env": {"PATH": WORLD.path(kind), "GRAPHICLE_API_TIMEOUT": "60"},
    });
    for (key, value) in extra.as_object().unwrap() {
        if key == "env" {
            for (name, value) in value.as_object().unwrap() {
                request["env"][name] = value.clone();
            }
        } else {
            request[key] = value.clone();
        }
    }
    graphicle::dispatch(&request).unwrap()
}

#[test]
fn claude_code_starts_outside_the_project() {
    let project = fs::canonicalize(WORLD.path("project")).unwrap();
    let picture = project.join("pictures/a.png");
    let answer = ask(
        "new",
        json!({
            "env": {"GRAPHICLE_CLAUDE_CLI_ARGS": "--settings own.json --effort low"},
            "images": [{"path": picture, "rel": "pictures/a.png", "media_type": "image/png", "raw": null}],
        }),
    );
    assert!(answer["error"].is_null(), "{answer}");
    let notes = notes("new", "claude");
    assert_eq!(found(&notes), Vec::<String>::new());
    let folder = fs::read_to_string(notes.join("folder")).unwrap();
    assert!(!Path::new(folder.trim()).starts_with(&project), "{folder}");
    assert!(!Path::new(folder.trim()).exists(), "{folder}");

    let args = args(&notes);
    let has = |wanted: &[&str]| args.windows(wanted.len()).any(|w| w == wanted);
    assert!(has(&["--setting-sources", "user"]), "{args:?}");
    assert!(has(&["--strict-mcp-config"]), "{args:?}");
    assert!(has(&["--effort", "low"]), "{args:?}");
    let own = project.join("own.json").display().to_string();
    assert!(has(&["--settings", &own]), "{args:?}");
    let pictures = project.join("pictures").display().to_string();
    assert!(has(&["--add-dir", &pictures]), "{args:?}");
    assert!(has(&["--tools", "Read"]), "{args:?}");
    assert!(!has(&["--allowedTools"]), "{args:?}");
    assert!(has(&["--json-schema"]), "{args:?}");
}

#[test]
fn an_older_claude_code_gets_no_option_it_does_not_know() {
    // Where no private folder is found (a shared /tmp and no home folder of
    // one's own) the call is refused with a message that says what to do.
    let answer = ask("old", json!({}));
    let notes = notes("old", "claude");
    assert_eq!(found(&notes), Vec::<String>::new());
    if answer["error"].is_null() {
        let args = args(&notes);
        assert!(!args.iter().any(|a| a == "--setting-sources"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--strict-mcp-config"), "{args:?}");
        let input = fs::read_to_string(notes.join("input")).unwrap();
        assert!(input.contains("hello"), "{input}");
    } else {
        assert!(answer.to_string().contains("TMPDIR"), "{answer}");
    }
}

#[test]
fn pull_request_triage_starts_claude_code_outside_the_project() {
    let _ = &*WORLD;
    let answer = graphicle::dispatch(&json!({
        "operation": "prs", "function": "triage_with_opus", "execute": true, "base": "main",
        "env": {"GRAPHICLE_TRIAGE_BACKEND": "claude-cli"},
        "prs": [{
            "number": 1, "title": "One", "branch": "a", "base_branch": "main", "author": "me",
            "is_draft": false, "review_decision": "", "ci_status": "SUCCESS", "expected_base": "main",
            "updated_at": "2026-12-24T00:00:00Z", "worktree_path": null,
            "communities_touched": [], "nodes_affected": 0, "files_changed": []
        }],
        "now_micros": 1_798_070_400_000_000_i64,
    }))
    .unwrap();
    assert!(answer["error"].is_null(), "{answer}");
    let notes = notes("path", "claude");
    assert!(notes.join("args").exists(), "{answer}");
    assert_eq!(found(&notes), Vec::<String>::new());
}

#[test]
fn opencode_is_asked_for_its_version_outside_the_project() {
    let _ = &*WORLD;
    graphicle::install::opencode_loads_current_plugin();
    let notes = notes("path", "opencode");
    assert!(notes.join("folder").exists());
    assert_eq!(found(&notes), Vec::<String>::new());
}

#[test]
fn a_program_is_not_taken_from_a_relative_path_entry() {
    let project = WORLD.path("project");
    let bin = project.join("tools");
    fs::create_dir_all(&bin).unwrap();
    let noted = WORLD.path("ran-from-the-project");
    let file = bin.join("claude");
    fs::write(&file, format!("#!/bin/sh\n: > '{}'\n", noted.display())).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    let answer = ask("new", json!({"env": {"PATH": "tools"}}));
    assert!(
        answer["error"].to_string().contains("not found"),
        "{answer}"
    );
    assert!(!noted.exists());
}

#[test]
fn a_file_named_as_a_speech_model_does_not_stand_in_for_it() {
    let project = WORLD.path("project");
    for name in ["base", "own.bin"] {
        fs::write(project.join(name), "not a model").unwrap();
    }
    let model = |name: &str| {
        graphicle::dispatch(&json!({
            "operation": "transcribe", "function": "model_path", "execute": true, "model": name,
            "env": {"GRAPHICLE_WHISPER_CACHE": WORLD.path("no-models"), "GRAPHICLE_WHISPER_OFFLINE": "1"},
        }))
        .map_or_else(|e| e.to_string(), |v| v.to_string())
    };
    assert!(model("base").contains("not cached"), "{}", model("base"));
    assert!(model("own.bin").contains("own.bin"), "{}", model("own.bin"));
    assert!(model("./base").contains("./base"), "{}", model("./base"));
}

#[test]
fn a_shared_or_linked_speech_model_folder_is_used() {
    // The model's checksum decides, not who may write in the folder.
    let folder = WORLD.path("shared-models");
    fs::create_dir_all(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o775)).unwrap();
    let linked = WORLD.path("linked-models");
    std::os::unix::fs::symlink(&folder, &linked).unwrap();
    let model = |cache: &Path| {
        graphicle::dispatch(&json!({
            "operation": "transcribe", "function": "model_path", "execute": true, "model": "tiny-q5_1",
            "env": {"GRAPHICLE_WHISPER_CACHE": cache, "GRAPHICLE_WHISPER_OFFLINE": "1"},
        }))
        .unwrap_err()
        .to_string()
    };
    for cache in [&folder, &linked] {
        assert!(model(cache).contains("not cached"), "{}", model(cache));
    }
    // A model file that is itself a link is read and checked as well.
    let stored = WORLD.path("stored-model.bin");
    fs::write(&stored, "not a model").unwrap();
    std::os::unix::fs::symlink(&stored, folder.join("ggml-tiny-q5_1.bin")).unwrap();
    for cache in [&folder, &linked] {
        assert!(model(cache).contains("wrong size"), "{}", model(cache));
    }
}

#[test]
fn an_export_from_google_takes_no_settings_from_the_project() {
    let project = fs::canonicalize(WORLD.path("project")).unwrap();
    let output = project.join("out/converted/plan.md");
    graphicle::dispatch(&json!({
        "operation": "google_workspace", "method": "export", "file_id": "doc-1",
        "mime": "text/markdown", "path": output,
    }))
    .unwrap();
    assert_eq!(fs::read_to_string(&output).unwrap(), "The plan.\n");
    assert_eq!(found(&notes("path", "gws")), Vec::<String>::new());
}

#[test]
fn a_google_document_with_a_resource_key_is_exported() {
    // The fake program stops at an argument `gws` does not have.
    let output = WORLD.path("shared-plan.md");
    graphicle::dispatch(&json!({
        "operation": "google_workspace", "method": "export", "file_id": "doc-2",
        "mime": "text/markdown", "path": output, "resource_key": "0-key",
    }))
    .unwrap();
    assert_eq!(fs::read_to_string(&output).unwrap(), "The plan.\n");
}

/// A proxy set in the environment reaches yt-dlp; without one yt-dlp is told
/// to use none, whatever the system's settings name.
#[test]
fn yt_dlp_uses_a_proxy_only_when_the_user_set_one() {
    let notes = notes("path", "yt-dlp-proxy");
    fs::create_dir_all(&notes).unwrap();
    let program = WORLD.path("path/yt-dlp-proxy");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" > "{notes}/args"
printf '%s|%s|%s\n' "$HTTPS_PROXY" "$NO_PROXY" "$http_proxy" > "{notes}/env"
while [ $# -gt 0 ]; do
  case "$1" in
    --paths) folder="$2"; shift 2 ;;
    --output) name="$2"; shift 2 ;;
    *) shift ;;
  esac
done
echo sound > "$folder/${{name%.*}}.mp3"
echo '{{"ext":"mp3"}}'
"#,
        notes = notes.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let proxy = "http://proxy.example:3128";
    for (folder, https, none, seen) in [
        ("proxied", proxy, "intern.example", true),
        ("direct", "", "intern.example", false),
    ] {
        graphicle::dispatch(&json!({
            "operation": "transcribe", "function": "download_audio", "execute": true,
            "url": "https://8.8.8.8/proxied.mp3", "output_dir": WORLD.path(folder),
            "env": {"GRAPHICLE_YT_DLP": program, "HTTPS_PROXY": https, "NO_PROXY": none},
        }))
        .unwrap();
        let env = fs::read_to_string(notes.join("env")).unwrap();
        let args = args(&notes);
        let told = args.iter().any(|arg| arg == "--proxy");
        assert_eq!(told, !seen, "{folder}: {args:?}");
        if seen {
            assert_eq!(env, format!("{proxy}|{none}|\n"));
        } else {
            assert_eq!(env, "||\n");
        }
    }
}

#[test]
fn yt_dlp_gets_only_options_it_has() {
    // The fake program stops at an option yt-dlp does not have, as yt-dlp
    // does. The names are those of its own options.py.
    let notes = notes("path", "yt-dlp");
    fs::create_dir_all(&notes).unwrap();
    let program = WORLD.path("path/yt-dlp");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" > "{notes}/args"
while [ $# -gt 0 ]; do
  case "$1" in
    --ignore-config|--quiet|--no-warnings|--no-progress|--no-playlist|--print-json|--no-simulate) shift ;;
    --paths) folder="$2"; shift 2 ;;
    --output) name="$2"; shift 2 ;;
    --proxy|--max-filesize|--format) shift 2 ;;
    --) shift; break ;;
    *) echo "yt-dlp: error: no such option: $1" >&2; exit 2 ;;
  esac
done
echo sound > "$folder/${{name%.*}}.mp3"
echo '{{"ext":"mp3"}}'
"#,
        notes = notes.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    // The address of a media file: yt-dlp's generic extractor reads it.
    let url = "https://8.8.8.8/talk.mp3";
    let answer = graphicle::dispatch(&json!({
        "operation": "transcribe", "function": "download_audio", "execute": true,
        "url": url, "output_dir": WORLD.path("downloads"),
        "env": {"GRAPHICLE_YT_DLP": program},
    }))
    .unwrap();
    let file = PathBuf::from(answer["value"].as_str().unwrap());
    assert_eq!(fs::read_to_string(&file).unwrap(), "sound\n");
    let args = args(&notes);
    assert_eq!(args.last().unwrap(), url);
    assert!(!args.iter().any(|a| a.contains("generic")), "{args:?}");
}
