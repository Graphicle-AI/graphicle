use super::*;
use std::fs;

const USES: [GitUse; 7] = [
    GitUse::Query,
    GitUse::WorkTrees,
    GitUse::Read,
    GitUse::Contents,
    GitUse::Write,
    GitUse::Commit,
    GitUse::Update,
];

/// A git folder with nothing in it but `config`.
fn folder_with(root: &Path, config: &str) -> PathBuf {
    let repo = root.join("repo");
    let git = repo.join(".git");
    fs::create_dir_all(git.join("objects/info")).unwrap();
    fs::create_dir_all(git.join("refs/heads")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(git.join("config"), config).unwrap();
    repo
}

/// The first use that `config` stops; every later one must be stopped too.
fn stopped_from(config: &str) -> Option<GitUse> {
    let dir = tempfile::tempdir().unwrap();
    let repo = folder_with(&fsutil::resolve_missing(dir.path()).unwrap(), config);
    let open: Vec<bool> = USES
        .iter()
        .map(|uses| CheckedGit::open(&repo, *uses).is_ok())
        .collect();
    let first = open.iter().position(|open| !open);
    if let Some(first) = first {
        assert!(open[first..].iter().all(|open| !open), "{config}: {open:?}");
    }
    first.map(|at| USES[at])
}

const PARTIAL: &str = "[remote \"origin\"]\n\turl = https://example.com/o/r\n\tpromisor = true\n\tpartialclonefilter = blob:none\n";

#[test]
fn settings_that_name_programs_stop_the_commands_that_would_start_them() {
    for (config, first) in [
        // Started when files are compared.
        ("[filter \"x\"]\n\tclean = ./x\n", GitUse::Query),
        ("[filter \"x\"]\n\tsmudge = ./x\n", GitUse::Query),
        ("[filter \"x\"]\n\tprocess = ./x\n", GitUse::Query),
        ("[lfs \"extension.x\"]\n\tclean = ./x\n", GitUse::Query),
        ("[LFS \"Extension.X\"]\n\tSmudge = ./x\n", GitUse::Query),
        ("[core]\n\tvirtualFilesystem = ./x\n", GitUse::Query),
        ("[include]\n\tpath = x\n", GitUse::Query),
        // Another place for the repository's parts.
        (
            "[extensions]\n\trefStorage = reftable:////h/s\n",
            GitUse::Query,
        ),
        (
            "[extensions]\n\trefStorage = files://other\n",
            GitUse::Query,
        ),
        ("[extensions]\n\tlater = a/b\n", GitUse::Query),
        // Started to download a file or to sign.
        ("[lfs \"customtransfer.x\"]\n\tpath = ./x\n", GitUse::Write),
        ("[gpg]\n\tprogram = ./x\n", GitUse::Commit),
        ("[gpg \"ssh\"]\n\tprogram = ./x\n", GitUse::Commit),
        ("[gpg \"x509\"]\n\tprogram = ./x\n", GitUse::Commit),
        ("[gpg \"ssh\"]\n\tdefaultKeyCommand = ./x\n", GitUse::Commit),
        // Started by a fetch or a merge.
        ("[core]\n\tsshCommand = ./x\n", GitUse::Update),
        ("[merge \"x\"]\n\tdriver = ./x\n", GitUse::Update),
        ("[submodule \"x\"]\n\tupdate = !./x\n", GitUse::Update),
        ("[remote \"o\"]\n\turl = ext::./x\n", GitUse::Update),
        ("[http]\n\tproxy = http://example.com\n", GitUse::Update),
        ("[credential]\n\ttrace = ./x\n", GitUse::Update),
        (
            "[credential \"https://example.com\"]\n\tplaintextStorePath = ./x\n",
            GitUse::Update,
        ),
        // The name cannot be given to `-c`.
        ("[hook \"a=b\"]\n\tcommand = ./x\n", GitUse::Read),
    ] {
        assert_eq!(stopped_from(config), Some(first), "{config}");
    }
}

#[test]
fn a_partial_clone_with_its_own_fetch_program_stops_every_command_that_reads_objects() {
    for more in [
        "[core]\n\tsshCommand = ./x\n",
        "[core]\n\tgitProxy = ./x\n",
        "[core]\n\taskPass = ./x\n",
        "[core]\n\talternateRefsCommand = ./x\n",
        "[credential]\n\thelper = ./x\n",
        "[credential]\n\thelper = !x\n",
        "[credential \"https://example.com\"]\n\thelper = store --file=x\n",
        "[remote \"origin\"]\n\tuploadpack = ./x\n",
        "[remote \"origin\"]\n\tvcs = x\n",
        "[remote \"origin\"]\n\turl = ext::./x\n",
        "[remote \"other\"]\n\turl = x::y\n",
        "[remote \"origin\"]\n\turl =\n",
        "[remotes]\n\torigin = other\n",
        "[url \"ext::./x \"]\n\tinsteadOf = https://\n",
        "[url \"e\"]\n\tinsteadOf = h\n",
        // A promisor whose name git would take as the address.
        "[extensions]\n\tpartialClone = ext::./x\n",
        "[remote \"x\"]\n\tpromisor = true\n",
        "[remote \"Origin\"]\n\tpromisor = true\n",
        "[remote \"x\"]\n\tpartialclonefilter = blob:none\n",
    ] {
        let config = format!("{PARTIAL}{more}");
        assert_eq!(stopped_from(&config), Some(GitUse::Read), "{more}");
    }
    // What decides where the objects come from stops only a command that
    // may fetch them.
    for more in [
        "[http]\n\tproxy = http://example.com\n",
        "[http]\n\tsslVerify = false\n",
        "[http \"https://example.com\"]\n\tsslCAInfo = x\n",
        "[http]\n\tcookieFile = x\n\tsaveCookies = true\n",
        "[remote \"origin\"]\n\tproxy = http://example.com\n",
        "[fetch]\n\tbundleURI = https://example.com\n",
    ] {
        let config = format!("{PARTIAL}{more}");
        assert_eq!(stopped_from(&config), Some(GitUse::Contents), "{more}");
    }
}

#[test]
fn remotes_kept_in_files_stop_a_partial_clone_only() {
    let dir = tempfile::tempdir().unwrap();
    let repo = folder_with(&fsutil::resolve_missing(dir.path()).unwrap(), PARTIAL);
    // git's old template makes the empty folder.
    fs::create_dir_all(repo.join(".git/branches")).unwrap();
    assert!(CheckedGit::open(&repo, GitUse::Read).is_ok());
    fs::create_dir_all(repo.join(".git/remotes")).unwrap();
    fs::write(repo.join(".git/remotes/origin"), "URL: x\n").unwrap();
    assert!(CheckedGit::open(&repo, GitUse::Query).is_ok());
    let refused = CheckedGit::open(&repo, GitUse::Read).unwrap_err();
    assert!(refused.contains(".git/remotes"), "{refused}");
    fs::write(repo.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
    assert!(CheckedGit::open(&repo, GitUse::Commit).is_ok());
}

#[test]
fn ordinary_repositories_keep_git_for_everything() {
    for config in [
        "[core]\n\tbare = false\n",
        PARTIAL,
        "[remote \"origin\"]\n\turl = git@example.com:o/r.git\n\tpromisor = true\n[extensions]\n\tpartialClone = origin\n",
        "[remote \"origin\"]\n\turl = ssh://git@example.com/o/r.git\n\tpromisor = true\n[credential]\n\thelper = store\n",
        // actions/checkout: in a submodule, and with its token.
        "[remote \"origin\"]\n\turl = https://github.com/o/r\n\tpromisor = true\n[url \"https://github.com/\"]\n\tinsteadOf = git@github.com:\n[http \"https://github.com/\"]\n\textraheader = AUTHORIZATION: basic x\n",
        "[remote \"origin\"]\n\turl = x::y\n\tpromisor = false\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[remote \"origin\"]\n\turl = https://github.com/o/r\n[core]\n\tfsmonitor = true\n",
        "[commit]\n\tgpgSign = true\n[gpg]\n\tformat = ssh\n[user]\n\tsigningKey = x\n[log]\n\tshowSignature = true\n",
        "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\tsmudge = git-lfs smudge -- %f\n\tprocess = git-lfs filter-process\n\trequired = true\n[lfs]\n\trepositoryformatversion = 0\n",
        "[submodule \"x\"]\n\turl = https://example.com/x\n\tactive = true\n\tupdate = rebase\n",
        "[extensions]\n\tobjectFormat = sha256\n\trefStorage = reftable\n\tworktreeConfig = true\n",
        "[alias]\n\tst = !./x\n[diff \"x\"]\n\ttextconv = ./x\n[http]\n\tsslVerify = true\n",
    ] {
        let stopped = stopped_from(config);
        // A remote with a helper's address is left to the user's own git.
        assert!(
            stopped.is_none() || (config.contains("x::y") && stopped == Some(GitUse::Update)),
            "{config}: {stopped:?}"
        );
    }
    // The key a checkout action or a user with several accounts sets.
    for config in [
        "[core]\n\tsshCommand = ssh -i ~/.ssh/work\n[remote \"origin\"]\n\turl = git@github.com:o/r\n",
        "[credential]\n\thelper = !gh auth git-credential\n",
    ] {
        assert_eq!(stopped_from(config), Some(GitUse::Update), "{config}");
    }
    let dir = tempfile::tempdir().unwrap();
    assert!(CheckedGit::open(dir.path(), GitUse::Update).is_ok());
}

/// The driver `hook install` registers does not stop an update; git gets the
/// command this program would register.
#[test]
fn the_registered_merge_driver_is_given_anew() {
    let dir = tempfile::tempdir().unwrap();
    let repo = folder_with(
        &fsutil::resolve_missing(dir.path()).unwrap(),
        "[merge \"graphicle\"]\n\tname = x\n\tdriver = ./x merge-driver %O %A %B\n",
    );
    let git = CheckedGit::open(&repo, GitUse::Update).unwrap();
    let expected = format!(
        "merge.graphicle.driver={}",
        crate::hooks::merge_driver(None)
    );
    assert!(git.options.contains(&expected), "{:?}", git.options);
}

#[test]
fn settings_that_can_be_turned_off_are() {
    let dir = tempfile::tempdir().unwrap();
    let repo = folder_with(
        &fsutil::resolve_missing(dir.path()).unwrap(),
        "[hook \"My Hook\"]\n\tcommand = ./x\n\tevent = post-checkout\n[core]\n\tsshCommand = ssh -i key\n",
    );
    let options = |uses| CheckedGit::open(&repo, uses).unwrap().options;
    let hook = "hook.My Hook.enabled=false".to_string();
    assert!(options(GitUse::Query).is_empty());
    assert_eq!(options(GitUse::Read), std::slice::from_ref(&hook));
    let lfs = format!("lfs.url={NO_LFS_SERVER}");
    assert_eq!(options(GitUse::Write), [hook, lfs]);

    let text = |uses| {
        let command = CheckedGit::open(&repo, uses)
            .unwrap()
            .command(Command::new("git"));
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let env: Vec<String> = command
            .get_envs()
            .filter_map(|(name, value)| Some(format!("{}={}", name.to_str()?, value?.to_str()?)))
            .collect();
        (args.join(" "), env)
    };
    for uses in &USES[..6] {
        let (args, env) = text(*uses);
        for wanted in [
            "core.fsmonitor=false",
            "log.showSignature=false",
            "gc.auto=0",
            "core.unsetenvvars=PERL5LIB",
            "core.useGvfsHelper=false",
        ] {
            assert!(args.contains(wanted), "{uses:?}: {args}");
        }
        assert!(env.iter().any(|set| set == "COMMAND_HOOK_LOCK=true"));
        assert_eq!(
            env.iter().any(|set| set == "GIT_LFS_SKIP_SMUDGE=1"),
            matches!(uses, GitUse::Write | GitUse::Commit),
            "{uses:?}"
        );
        let query = *uses <= GitUse::WorkTrees;
        assert_eq!(args.contains("core.hooksPath="), !query, "{uses:?}: {args}");
        let reads = *uses <= GitUse::Read;
        for wanted in ["GIT_NO_LAZY_FETCH=1", "GIT_ALLOW_PROTOCOL=none"] {
            assert_eq!(env.iter().any(|set| set == wanted), reads, "{uses:?}");
        }
        assert!(env.iter().any(|set| set == "GIT_TERMINAL_PROMPT=0"));
    }
}

#[test]
fn addresses_are_read_as_git_reads_them() {
    for host in [
        "https://example.com/o/r",
        "http://example.com/o/r",
        "ssh://git@example.com:22/o/r",
        "git://example.com/o/r",
        "git@example.com:o/r",
        "example.com:o/r",
        "work:o/r",
        "[::1]:o/r",
    ] {
        assert_eq!(address(host.as_bytes()), Address::Host, "{host}");
    }
    for local in ["/srv/r.git", "../r", "./a:b", "r"] {
        assert_eq!(address(local.as_bytes()), Address::Local(local), "{local}");
    }
    assert_eq!(address(b"file:///srv/r"), Address::Local("/srv/r"));
    for other in [
        "ext::sh -c x",
        "fd::7",
        "x::y",
        "a.b+c-d::y",
        "::y",
        "x://example.com/r",
        "ext://x",
        "EXT::x",
        "-x",
        "",
        "a\nb",
    ] {
        assert_eq!(address(other.as_bytes()), Address::Other, "{other:?}");
    }
    assert_eq!(address(b"\xff"), Address::Other);
    for base in ["https://github.com/", "ssh://git@h/", "git@github.com:"] {
        assert!(rewrites_to_a_host(base), "{base}");
    }
    for base in [
        "",
        "e",
        "ext:",
        "ext::x ",
        "https:/",
        "work:",
        "/srv/",
        "file:///srv/",
    ] {
        assert!(!rewrites_to_a_host(base), "{base}");
    }
}

/// A partial clone of a repository on this machine: git reads that one's
/// configuration when it fetches from it.
#[test]
fn a_source_on_this_machine_is_checked_before_a_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = fsutil::resolve_missing(dir.path()).unwrap();
    let source = folder_with(&tmp.join("source"), "[core]\n\tbare = false\n");
    let text = source.to_string_lossy().replace('\\', "/");
    let address = if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    };
    let config = format!("[remote \"origin\"]\n\turl = {address}\n\tpromisor = true\n");
    let clone = folder_with(&tmp.join("clone"), &config);
    assert!(CheckedGit::open(&clone, GitUse::Commit).is_ok());
    fs::write(
        source.join(".git/config"),
        format!("{PARTIAL}[core]\n\tsshCommand = ./x\n"),
    )
    .unwrap();
    assert!(CheckedGit::open(&clone, GitUse::Read).is_ok());
    assert!(CheckedGit::open(&clone, GitUse::Contents).is_err());
    // Two that name each other come to an end.
    fs::write(
        source.join(".git/config"),
        format!(
            "[remote \"origin\"]\n\turl = {}\n\tpromisor = true\n",
            clone.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    assert!(CheckedGit::open(&clone, GitUse::Contents).is_err());
}

/// A subfolder laid out as a git folder: git before 2.38 works in it.
#[test]
fn a_folder_laid_out_as_a_git_folder_is_checked_too() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = fsutil::resolve_missing(dir.path()).unwrap();
    let repo = folder_with(&tmp, "[core]\n\tbare = false\n");
    let sub = repo.join("sub");
    fs::create_dir_all(sub.join("objects")).unwrap();
    fs::create_dir_all(sub.join("refs")).unwrap();
    fs::write(sub.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(sub.join("config"), "[core]\n\tbare = false\n").unwrap();
    assert!(CheckedGit::open(&sub, GitUse::Read).is_ok());
    fs::write(sub.join("config"), "[filter \"x\"]\n\tclean = ./x\n").unwrap();
    assert!(CheckedGit::open(&sub, GitUse::Read).is_err());
    assert!(CheckedGit::open(&repo, GitUse::Read).is_ok());
}

/// `git worktree list` and `add` look at the folder that each linked work
/// tree's `gitdir` file names; the other commands do not.
#[test]
fn a_linked_work_tree_on_another_machine_is_not_looked_at() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = fsutil::resolve_missing(dir.path()).unwrap();
    let repo = folder_with(&tmp, "[core]\n\tbare = false\n");
    let linked = repo.join(".git/worktrees/w");
    fs::create_dir_all(&linked).unwrap();
    for (pointer, open) in [
        (format!("{}\n", tmp.join("w/.git").display()), true),
        ("../../../../w/.git\n".to_string(), true),
        ("//graphicle-test.invalid/s/w/.git\n".to_string(), false),
    ] {
        fs::write(linked.join("gitdir"), &pointer).unwrap();
        for uses in USES {
            let looks = uses == GitUse::WorkTrees || uses >= GitUse::Write;
            let opened = CheckedGit::open(&repo, uses).is_ok();
            assert_eq!(opened, open || !looks, "{uses:?}: {pointer}");
        }
    }
}

/// Any value that names a file is read through a link of the repository; a
/// link to another machine (`//x` is `/x` here) is not.
#[cfg(unix)]
#[test]
fn no_value_leads_to_another_machine_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = fsutil::resolve_missing(dir.path()).unwrap();
    let repo = folder_with(&tmp, "");
    fs::create_dir_all(tmp.join("away")).unwrap();
    std::os::unix::fs::symlink(
        format!("/{}", tmp.join("away").display()),
        repo.join("link"),
    )
    .unwrap();
    let open = |config: &str| {
        fs::write(repo.join(".git/config"), config).unwrap();
        CheckedGit::open(&repo, GitUse::Query).is_ok()
    };
    for key in [
        "[mailmap]\n\tfile",
        "[blame]\n\tignoreRevsFile",
        "[diff]\n\torderFile",
        "[commit]\n\ttemplate",
        "[gpg \"ssh\"]\n\tallowedSignersFile",
        "[submodule \"x\"]\n\tgitdir",
        "[later]\n\tname",
    ] {
        assert!(!open(&format!("{key} = link/x\n")), "{key}");
        assert!(open(&format!("{key} = other/x\n")), "{key}");
    }
    assert!(!open("[later]\n\tname = link\n"));
    assert!(!open("[later]\n\tname = ../link\n"));
    assert!(open("[branch \"link\"]\n\tmerge = refs/heads/link\n"));
}

#[test]
fn a_refusal_names_the_setting_and_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let repo = folder_with(
        &fsutil::resolve_missing(dir.path()).unwrap(),
        "[filter \"a\u{1b}]52;c;eA==\u{7}b\"]\n\tclean = ./x\n",
    );
    let refused = CheckedGit::open(&repo, GitUse::Write).unwrap_err();
    assert!(refused.starts_with(NOT_RUN), "{refused}");
    assert!(refused.contains("filter.a?]52;c;eA==?b.clean"), "{refused}");
    assert!(refused.contains("~/.gitconfig"), "{refused}");
    assert!(!refused.chars().any(char::is_control), "{refused:?}");
}
