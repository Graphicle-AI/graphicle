//! Git started in a project folder takes no program from the folder's own
//! configuration or hooks: `sync`, `review`, `fix`, the dates of excerpts and
//! `setup` run on repositories whose `.git` sets them, and the program, which
//! would leave a file, never ran. Ordinary repositories work as before: a
//! partial clone over the user's own ssh command, commits signed and files
//! filtered by the user's own configuration, a linked work tree, a submodule
//! and a checkout made by GitHub Actions.
use axum::{Json, Router, extract::State, response::IntoResponse, routing::post};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;

#[derive(Clone, Default)]
struct Mock {
    requests: Arc<Mutex<Vec<Value>>>,
    /// What the model answers when it is asked for edits.
    edits: Arc<Mutex<Value>>,
}

async fn responses(State(mock): State<Mock>, Json(request): Json<Value>) -> impl IntoResponse {
    let instructions = request["instructions"].as_str().unwrap_or("").to_string();
    mock.requests.lock().unwrap().push(request);
    let text = if instructions.starts_with("You fix") {
        mock.edits.lock().unwrap().clone()
    } else if instructions.starts_with("You review") {
        json!({"summary":"Answer returns 42.","comments":[]})
    } else {
        json!({"summary":"Return 42.","steps":["Change it"],
            "edits":[{"path":"src/answer.go","start_line":4,"end_line":6,"reason":"the value"}],
            "new_files":[],"tests":[],"risks":[]})
    };
    Json(json!({"status":"completed","model":"mock",
        "usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":0},
            "output_tokens":10,"output_tokens_details":{"reasoning_tokens":0}},
        "output":[{"type":"message","content":[{"type":"output_text","text":text.to_string()}]}]}))
}

/// A home folder, a data folder, a model and a repository with two commits.
struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    project: PathBuf,
    mock: Mock,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        let mock = Mock::default();
        *mock.edits.lock().unwrap() = json!({"explanation":"Answer returns 42.",
            "edits":[{"path":"src/answer.go","search":"\treturn 41\n","replace":"\treturn 42\n"}],
            "new_files":[],"tests":[]});
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/responses", post(responses))
            .with_state(mock.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(
            root.join("models.json"),
            json!({"default_model":"mock","models":{"mock":{"protocol":"responses",
                "base_url":format!("http://{address}/v1"),"model":"mock",
                "input_limit":60_000,"output_limit":4_000}}})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join(".gitconfig"),
            "[user]\n\tname = Fixture\n\temail = fixture@example.invalid\n[protocol \"file\"]\n\tallow = always\n",
        )
        .unwrap();
        let project = root.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        let fixture = Self {
            _dir: dir,
            root,
            project,
            mock,
            server,
        };
        let write = |path: &str, text: &str| {
            std::fs::write(fixture.project.join(path), text).unwrap();
        };
        write("README.md", "# Answer\n\nAnswer returns the answer.\n");
        write("notes.md", "Answer is not checked yet.\n");
        write(
            "src/answer.go",
            "package answer\n\n// Answer is the answer.\nfunc Answer() int {\n\treturn 40\n}\n",
        );
        fixture.git(&fixture.project, &["init", "-q"]);
        // `init -b` came with git 2.28.
        fixture.git(
            &fixture.project,
            &["symbolic-ref", "HEAD", "refs/heads/main"],
        );
        fixture.git(&fixture.project, &["add", "-A"]);
        fixture.git(&fixture.project, &["commit", "-q", "-m", "The answer"]);
        write(
            "src/answer.go",
            "package answer\n\n// Answer is the answer.\nfunc Answer() int {\n\treturn 41\n}\n",
        );
        fixture.git(
            &fixture.project,
            &["commit", "-q", "-a", "-m", "Make it 41"],
        );
        fixture
    }

    fn child(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        crate::child_env::home(&mut command, &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("GRAPHICLE_FRESHNESS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut command = self.child("git");
        command.arg("-C").arg(dir).args(args);
        let output = crate::fork_guard::spawn(&mut command)
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn set(&self, dir: &Path, settings: &[(&str, &str)]) {
        for (key, value) in settings {
            self.git(dir, &["config", key, value]);
        }
    }

    /// Adds to the user's own configuration.
    fn users(&self, text: &str) {
        let path = self.root.join(".gitconfig");
        let own = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, format!("{own}{text}")).unwrap();
    }

    /// A program of `script`, which leaves the file [`Fixture::ran`] of its
    /// name first.
    fn program(&self, name: &str, script: &str) -> String {
        let path = self.root.join(name);
        let ran = self.root.join(format!("{name}-ran"));
        std::fs::write(
            &path,
            format!("#!/bin/sh\n: > '{}'\n{script}\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn ran(&self, name: &str) -> bool {
        self.root.join(format!("{name}-ran")).exists()
    }

    async fn graphicle(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut command = self.child(env!("CARGO_BIN_EXE_graphicle"));
        command
            .current_dir(cwd)
            .arg("--data-dir")
            .arg(self.root.join("data"))
            .arg("--config")
            .arg(self.root.join("models.json"))
            .args(args);
        tokio::task::spawn_blocking(move || {
            crate::fork_guard::spawn(&mut command)
                .unwrap()
                .wait_with_output()
                .unwrap()
        })
        .await
        .unwrap()
    }

    /// Syncs `folder`, which must succeed.
    async fn sync(&self, folder: &Path) {
        let out = self
            .graphicle(folder, &["sync", folder.to_str().unwrap()])
            .await;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Whether the last sync of the only project read git's state.
    fn synced_with_git(&self) -> bool {
        graphicle_runtime::store::Store::open(self.root.join("data"))
            .unwrap()
            .read(|db| {
                let text: String =
                    db.query_row("SELECT freshness FROM repo_folders", [], |r| r.get(0))?;
                Ok(serde_json::from_str::<Value>(&text).unwrap()["git"].is_string())
            })
            .unwrap()
    }

    fn requests(&self) -> usize {
        self.mock.requests.lock().unwrap().len()
    }

    /// Moves the object that `name` names out of the repository.
    fn lose(&self, dir: &Path, name: &str) {
        let id = self.git(dir, &["rev-parse", name]);
        std::fs::rename(
            dir.join(".git/objects").join(&id[..2]).join(&id[2..]),
            self.root.join(format!("lost-{id}")),
        )
        .unwrap();
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn report(output: &Output) -> Value {
    assert!(output.status.success(), "{}", text(output));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_starts_no_program_of_the_repository() {
    let f = Fixture::new().await;
    let own = f.program("own", "exit 1");
    f.set(
        &f.project,
        &[
            ("core.fsmonitor", &own),
            ("core.sshCommand", &own),
            ("remote.origin.url", "ssh://graphicle-test.invalid/r"),
            ("remote.origin.promisor", "true"),
        ],
    );
    // `git status` needs the tree of HEAD.
    f.lose(&f.project, "HEAD^{tree}");
    f.sync(&f.project).await;
    assert!(!f.ran("own"), "sync ran the repository's program");
    let asked = f.graphicle(&f.project, &["context", "answer"]).await;
    assert!(asked.status.success(), "{}", text(&asked));
    assert!(!f.ran("own"), "context ran the repository's program");
    assert!(text(&asked).contains("Answer"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_starts_no_program_of_the_repository() {
    let f = Fixture::new().await;
    f.sync(&f.project).await;
    let own = f.program("own", "exit 1");
    f.set(
        &f.project,
        &[
            ("core.sshCommand", &own),
            ("remote.origin.url", "ssh://graphicle-test.invalid/r"),
            ("remote.origin.promisor", "true"),
        ],
    );
    f.lose(&f.project, "HEAD~1:src/answer.go");
    let args = ["review", "--base", "HEAD~1", "--format", "json"];
    let out = f.graphicle(&f.project, &args).await;
    assert!(!f.ran("own"), "review ran the repository's program");
    assert!(!out.status.success());
    let said = text(&out);
    assert!(
        said.contains("git is not run in") && said.contains("core.sshcommand"),
        "{said}"
    );
    assert_eq!(f.requests(), 0);
}

/// `diff.submodule = diff` makes the review's `git diff` start another one
/// inside the submodule, which has a configuration of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_does_not_compare_inside_submodules() {
    let f = Fixture::new().await;
    let source = f.project.to_str().unwrap().to_string();
    let top = f.root.join("top");
    std::fs::create_dir_all(&top).unwrap();
    f.git(&top, &["init", "-q"]);
    std::fs::write(
        top.join("top.go"),
        "package top\n\nfunc Top() int {\n\treturn 1\n}\n",
    )
    .unwrap();
    f.git(&top, &["submodule", "add", "-q", &source, "sub"]);
    f.git(&top, &["add", "-A"]);
    f.git(&top, &["commit", "-q", "-m", "one"]);
    f.git(&top.join("sub"), &["checkout", "-q", "HEAD~1"]);
    std::fs::write(
        top.join("top.go"),
        "package top\n\nfunc Top() int {\n\treturn 2\n}\n",
    )
    .unwrap();
    f.git(&top, &["commit", "-q", "-a", "-m", "two"]);
    f.sync(&top).await;
    assert!(f.synced_with_git());
    let own = f.program("own", "cat \"$1\"");
    f.set(&top, &[("diff.submodule", "diff")]);
    f.set(&top.join("sub"), &[("diff.x.textconv", &own)]);
    let info = top.join(".git/modules/sub/info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("attributes"), "*.go diff=x\n").unwrap();
    let args = ["review", "--base", "HEAD~1", "--format", "json"];
    let out = report(&f.graphicle(&top, &args).await);
    assert_eq!(out["result"], "reviewed", "{out}");
    assert!(!f.ran("own"), "review ran the submodule's program");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fix_starts_no_program_of_the_repository() {
    let f = Fixture::new().await;
    f.sync(&f.project).await;
    let own = f.program("own", "cat");
    // A monitor and hooks are turned off, and the fix is made.
    f.set(
        &f.project,
        &[
            ("core.fsmonitor", &own),
            ("gc.recentObjectsHook", &own),
            ("log.showSignature", "true"),
            ("hook.own.command", &own),
        ],
    );
    for event in ["post-checkout", "post-commit", "reference-transaction"] {
        f.git(&f.project, &["config", "--add", "hook.own.event", event]);
    }
    let out = report(
        &f.graphicle(&f.project, &["fix", "Make it 42", "--commit", "--json"])
            .await,
    );
    assert!(out["committed"].is_string(), "{out}");
    assert!(!f.ran("own"), "fix ran the repository's program");
    // A filter cannot be turned off, nor a program that signs the commit:
    // fix says so before it asks the model.
    let asked = f.requests();
    let refused = |out: Output, key: &str| {
        let said = text(&out);
        assert!(!f.ran("own"), "fix ran the repository's program");
        assert!(!out.status.success(), "{said}");
        assert!(
            said.contains("git is not run in") && said.contains(key),
            "{said}"
        );
        assert_eq!(f.requests(), asked, "the model was asked");
    };
    f.set(
        &f.project,
        &[("gpg.program", &own), ("commit.gpgSign", "true")],
    );
    refused(
        f.graphicle(&f.project, &["fix", "Again", "--commit", "--json"])
            .await,
        "gpg.program",
    );
    f.set(&f.project, &[("filter.x.clean", &own)]);
    let info = f.project.join(".git/info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("attributes"), "* filter=x\n").unwrap();
    std::fs::write(f.project.join("notes.md"), "Answer is not checked yes.\n").unwrap();
    refused(
        f.graphicle(&f.project, &["fix", "Again", "--json"]).await,
        "filter.x.clean",
    );
}

/// Git LFS, a filter of the user's own configuration, downloads what is
/// missing with the settings of the repository: with a program among them it
/// is told not to, and otherwise it works as always.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fix_lets_git_lfs_download_nothing_through_a_program_of_the_repository() {
    let f = Fixture::new().await;
    f.program(
        "git-lfs",
        "echo \"${GIT_LFS_SKIP_SMUDGE:-0}\" >> \"$0-skips\"\nexec cat",
    );
    f.users(&format!(
        "[filter \"lfs\"]\n\tclean = cat\n\tsmudge = '{}' smudge -- %f\n",
        f.root.join("git-lfs").display()
    ));
    std::fs::write(f.project.join(".gitattributes"), "*.md filter=lfs\n").unwrap();
    f.git(&f.project, &["add", "-A"]);
    f.git(&f.project, &["commit", "-q", "-m", "attributes"]);
    f.sync(&f.project).await;
    let skips = f.root.join("git-lfs-skips");
    let fixed = async |folder: &str| {
        if skips.exists() {
            std::fs::rename(&skips, f.root.join(folder)).unwrap();
        }
        report(
            &f.graphicle(&f.project, &["fix", "Make it 42", "--json"])
                .await,
        );
        let told = std::fs::read_to_string(&skips).unwrap();
        let mut told: Vec<String> = told.lines().map(str::to_string).collect();
        told.dedup();
        told
    };
    assert_eq!(fixed("before").await, ["0"]);
    let own = f.program("own", "exit 1");
    f.set(
        &f.project,
        &[
            ("core.sshCommand", &own),
            (
                "url.ssh://git@graphicle-test.invalid/.insteadOf",
                "https://graphicle-no-download.invalid",
            ),
        ],
    );
    assert_eq!(fixed("ordinary").await, ["1"]);
    assert!(!f.ran("own"), "fix ran the repository's program");
}

/// HEAD holds the project's folder as a link that leads out of the
/// repository; the working tree has a folder there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fix_does_not_follow_the_projects_folder_out_of_its_worktree() {
    let f = Fixture::new().await;
    let outside = f.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let app = f.project.join("app");
    std::os::unix::fs::symlink(&outside, &app).unwrap();
    f.git(&f.project, &["add", "-A"]);
    f.git(&f.project, &["commit", "-q", "-m", "a link"]);
    std::fs::rename(&app, f.root.join("the-link")).unwrap();
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("one.go"),
        "package app\n\nfunc One() int {\n\treturn 1\n}\n",
    )
    .unwrap();
    f.sync(&app).await;
    *f.mock.edits.lock().unwrap() = json!({"explanation":"A new file.","edits":[],
        "new_files":[{"path":"new.go","content":"package app\n"}],"tests":[]});
    let out = f.graphicle(&app, &["fix", "Add a file", "--json"]).await;
    assert!(
        !outside.join("new.go").exists(),
        "a file was written outside the worktree"
    );
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("commit it as a folder"),
        "{}",
        text(&out)
    );
}

/// The dates of a packet's files come from `git diff` and `git log`.
#[tokio::test]
async fn dating_files_starts_no_program_of_the_repository() {
    let f = Fixture::new().await;
    let own = f.program("own", "exit 1");
    let commit = f.git(&f.project, &["cat-file", "commit", "HEAD"]);
    let (head, message) = commit.split_once("\n\n").unwrap();
    let file = f.root.join("signed");
    std::fs::write(
        &file,
        format!("{head}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n eA==\n -----END PGP SIGNATURE-----\n\n{message}\n"),
    )
    .unwrap();
    let signed = f.git(
        &f.project,
        &["hash-object", "-t", "commit", "-w", file.to_str().unwrap()],
    );
    f.git(&f.project, &["update-ref", "HEAD", &signed]);
    f.set(
        &f.project,
        &[("log.showSignature", "true"), ("gpg.program", &own)],
    );
    let dates = || {
        let paths = ["README.md", "src/answer.go"].map(str::to_string).into();
        let dates =
            graphicle_runtime::source_age::file_dates(&f.project, &paths, Duration::from_secs(20));
        assert_eq!(dates.len(), 2, "{dates:?}");
        assert!(dates.values().all(|date| date.basis == "git"), "{dates:?}");
    };
    dates();
    assert!(!f.ran("own"), "the program that checks signatures ran");
    // git writes the index again after a file's time changed, and then runs
    // this hook.
    let hooks = f.project.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::copy(&own, hooks.join("post-index-change")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(f.project.join("README.md"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    f.set(&f.project, &[("log.showSignature", "false")]);
    dates();
    assert!(!f.ran("own"), "the repository's hook ran");
}

/// Two leading slashes name another machine on Windows, and the same folder
/// here: a setup that follows them writes into that repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_does_not_follow_git_files_to_another_machine() {
    let f = Fixture::new().await;
    std::fs::create_dir_all(f.root.join(".claude")).unwrap();
    let exclude = f.project.join(".git/info/exclude");
    std::fs::create_dir_all(f.project.join(".git/info")).unwrap();
    std::fs::write(&exclude, "# mine\n").unwrap();
    let folder = f.root.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.py"), "def a():\n    return 1\n").unwrap();
    std::fs::write(
        folder.join(".git"),
        format!("gitdir: /{}/.git\n", f.project.display()),
    )
    .unwrap();
    let out = f
        .graphicle(&folder, &["setup", "--yes", "--clients", "claude-code"])
        .await;
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(std::fs::read_to_string(&exclude).unwrap(), "# mine\n");
}

/// Setup writes `.claude/settings.local.json` and keeps it out of Git: git
/// started in `.claude` would first take that folder for a git folder, by
/// files that any clone can hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_does_not_start_git_in_a_folder_laid_out_as_a_git_folder() {
    let f = Fixture::new().await;
    std::fs::create_dir_all(f.root.join(".claude")).unwrap();
    let planted = f.project.join(".claude");
    std::fs::create_dir_all(&planted).unwrap();
    std::fs::write(planted.join("HEAD"), "ref: refs/heads/x\n").unwrap();
    std::fs::write(planted.join("commondir"), "//graphicle-test.invalid/s\n").unwrap();
    // A git that writes down its arguments, before the real one.
    let folders = std::env::var_os("PATH").unwrap();
    let real = std::env::split_paths(&folders)
        .map(|folder| folder.join("git"))
        .find(|path| path.is_file())
        .unwrap();
    let log = f.root.join("git-log");
    f.program(
        "git",
        &format!(
            "printf '%s ' \"$@\" >> '{0}'; echo >> '{0}'\nexec '{1}' \"$@\"",
            log.display(),
            real.display()
        ),
    );
    let bin = f.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::rename(f.root.join("git"), bin.join("git")).unwrap();
    let path =
        std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&folders)))
            .unwrap();
    let mut command = f.child(env!("CARGO_BIN_EXE_graphicle"));
    command
        .current_dir(&f.project)
        .env("PATH", path)
        .arg("--data-dir")
        .arg(f.root.join("data"))
        .args(["setup", "--yes", "--clients", "claude-code"]);
    let out = tokio::task::spawn_blocking(move || {
        crate::fork_guard::spawn(&mut command)
            .unwrap()
            .wait_with_output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(planted.join("settings.local.json").is_file());
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("rev-parse"), "{log}");
    let there = format!("-C {} ", planted.display());
    assert!(!log.contains(&there), "{log}");
}

/// `git clone --filter=blob:none` over ssh, with an ssh command of the
/// user's own configuration: what a review and a fix lack is fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_partial_clone_works() {
    let f = Fixture::new().await;
    // Runs what git asks the other machine to run.
    let ssh = f.program("ssh", "for last; do :; done\nexec sh -c \"$last\"");
    f.users(&format!(
        "[core]\n\tsshCommand = {ssh}\n[uploadpack]\n\tallowFilter = true\n\tallowAnySHA1InWant = true\n"
    ));
    let address = format!("ssh://localhost{}", f.project.display());
    let clone = f.root.join("clone");
    f.git(
        &f.root,
        &["clone", "-q", "--filter=blob:none", &address, "clone"],
    );
    assert_eq!(f.git(&clone, &["config", "remote.origin.promisor"]), "true");
    std::fs::rename(f.root.join("ssh-ran"), f.root.join("ssh-ran-before")).unwrap();
    f.sync(&clone).await;
    assert!(f.synced_with_git());
    assert!(!f.ran("ssh"), "a sync fetched");
    let review = ["review", "--base", "HEAD~1", "--format", "json"];
    let out = report(&f.graphicle(&clone, &review).await);
    assert_eq!(out["result"], "reviewed", "{out}");
    assert_eq!(out["files"][0]["path"], "src/answer.go");
    assert!(f.ran("ssh"), "the old contents came from somewhere else");
    let out = report(
        &f.graphicle(&clone, &["fix", "Make it 42", "--commit", "--json"])
            .await,
    );
    assert_eq!(out["files_changed"], json!(["src/answer.go"]), "{out}");
    assert!(out["committed"].is_string(), "{out}");
}

/// The user's own configuration signs the commit and filters the files, as
/// Git LFS does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_users_own_filters_and_signing_go_on_working() {
    let f = Fixture::new().await;
    let gpg = f.program(
        "gpg",
        "cat > /dev/null\nprintf '\\n[GNUPG:] SIG_CREATED D 1 8 00 1 x\\n' >&2\nprintf -- '-----BEGIN PGP SIGNATURE-----\\n\\neA==\\n-----END PGP SIGNATURE-----\\n'",
    );
    let clean = f.program("clean", "sed 's/^here: /stored: /'");
    let smudge = f.program("smudge", "sed 's/^stored: /here: /'");
    f.users(&format!(
        "[commit]\n\tgpgSign = true\n[gpg]\n\tprogram = {gpg}\n[filter \"kept\"]\n\tclean = {clean}\n\tsmudge = {smudge}\n\trequired = true\n"
    ));
    std::fs::write(f.project.join(".gitattributes"), "*.kept filter=kept\n").unwrap();
    std::fs::write(f.project.join("data.kept"), "here: data\n").unwrap();
    f.git(&f.project, &["add", "-A"]);
    f.git(&f.project, &["commit", "-q", "-m", "A filtered file"]);
    assert_eq!(
        f.git(&f.project, &["show", "HEAD:data.kept"]),
        "stored: data"
    );
    f.sync(&f.project).await;
    assert!(f.synced_with_git());
    let out = report(
        &f.graphicle(&f.project, &["fix", "Make it 42", "--commit", "--json"])
            .await,
    );
    assert_eq!(out["files_changed"], json!(["src/answer.go"]), "{out}");
    let worktree = Path::new(out["worktree"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(worktree.join("data.kept")).unwrap(),
        "here: data\n"
    );
    let commit = f.git(
        &f.project,
        &["cat-file", "commit", out["committed"].as_str().unwrap()],
    );
    assert!(commit.contains("gpgsig "), "{commit}");
}

/// A linked work tree, a submodule, and the settings that actions/checkout
/// writes for a partial clone, with its token in a file outside.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_trees_submodules_and_checkouts_of_github_actions_work() {
    let f = Fixture::new().await;
    let linked = f.root.join("linked");
    f.git(
        &f.project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            linked.to_str().unwrap(),
        ],
    );
    let source = f.root.join("source");
    f.git(
        &f.root,
        &["clone", "-q", f.project.to_str().unwrap(), "source"],
    );
    f.git(
        &linked,
        &["submodule", "add", "-q", source.to_str().unwrap(), "sub"],
    );
    f.git(&linked, &["commit", "-q", "-m", "A submodule"]);
    let credentials = f.root.join("git-credentials-1f2e.config");
    std::fs::write(
        &credentials,
        "[http \"https://github.com/\"]\n\textraheader = AUTHORIZATION: basic eA==\n",
    )
    .unwrap();
    let include = format!("includeIf.gitdir:{}/.git.path", f.project.display());
    f.set(
        &f.project,
        &[
            ("remote.origin.url", "https://github.com/o/r"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.partialclonefilter", "blob:none"),
            ("gc.auto", "0"),
            (&include, credentials.to_str().unwrap()),
        ],
    );
    f.sync(&linked).await;
    assert!(f.synced_with_git());
    let review = ["review", "--base", "main~1", "--format", "json"];
    let out = report(&f.graphicle(&linked, &review).await);
    assert_eq!(out["result"], "reviewed", "{out}");
    let out = report(&f.graphicle(&linked, &["fix", "Make it 42", "--json"]).await);
    assert_eq!(out["files_changed"], json!(["src/answer.go"]), "{out}");
}
