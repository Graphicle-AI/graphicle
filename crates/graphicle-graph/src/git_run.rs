//! The one way both programs start git in a folder.
//!
//! A folder can come with its own `.git` (an archive, a copied or shared
//! folder), and git takes settings from it that name programs to start or
//! hosts to reach. [`CheckedGit::open`] reads the repository's own
//! configuration first ([`crate::detect_ignore::git_check`], which also
//! checks that git's files stay on this machine) and refuses, with a sentence
//! for the user, a setting that the commands asked for ([`GitUse`]) could act
//! on; [`CheckedGit::command`] then turns off what options and variables can
//! turn off. The refusal comes first, as older git releases do not know every
//! variable (`GIT_NO_LAZY_FETCH` came with 2.45). The user's own
//! configuration (`~/.gitconfig`, the system's, `-c`, variables) is theirs
//! and is not judged: its filters, signing and credential helpers go on
//! working.
use crate::{detect_ignore, fsutil};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// What git is started for, from the least to the most it may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GitUse {
    /// Asks about the repository itself (`rev-parse`, `config`,
    /// `symbolic-ref`): reads no file contents, and `core.hooksPath` stays as
    /// it is set.
    Query,
    /// [`GitUse::Query`] for `worktree list`, which looks at the folder of
    /// every linked work tree.
    WorkTrees,
    /// Compares or lists files (`status`, `ls-files`, `log`, `diff
    /// --name-only`): never reaches another machine; an object a partial
    /// clone lacks stays missing.
    Read,
    /// Reads the contents of any commit (`diff` between commits): a partial
    /// clone may fetch them from its remote.
    Contents,
    /// Also writes files (`worktree add`, `add`).
    Write,
    /// Also makes a commit, which git may sign.
    Commit,
    /// Fetches and merges (`pull`).
    Update,
}

/// What a setting of a repository's own configuration can make git do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Starts a program as soon as git compares or writes a file.
    Filter,
    /// Reads another configuration file.
    Include,
    /// Says where the repository's parts are.
    Location,
    /// Names a program that a fetch starts, or a group of remotes.
    Fetch,
    /// Changes the way a fetch takes, what it trusts there, or a file it
    /// writes.
    Route,
    /// Makes the repository a partial clone: git fetches a missing object
    /// when it needs one.
    Partial,
    /// A remote's address.
    Address,
    /// Replaces the start of an address.
    Rewrite,
    /// Names a program that Git LFS starts to download a file.
    Lfs,
    /// A hook set in the configuration (git 2.54).
    Hook,
    /// Names a program that signs or checks signatures.
    Sign,
    /// Names a program that a merge starts.
    Merge,
}

/// One setting that [`Kind::of`] knows: its name as git prints it (the
/// middle part in its own case), its value, and whether it stands in the
/// configuration that all work trees share.
#[derive(Clone, Debug)]
pub(crate) struct Setting {
    pub name: String,
    pub kind: Kind,
    pub value: Vec<u8>,
    pub shared: bool,
}

/// Whether `value` is one of git's words for false.
fn is_false(value: &[u8]) -> bool {
    ["false", "no", "off", "0"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word.as_bytes()))
}

impl Kind {
    /// The kind of the setting `key` (lowercased) with `value`; `None` when
    /// no command either program runs acts on it. Not named here, because
    /// nothing we start reads them: `alias.*` (cannot replace git's own
    /// commands), `core.pager` and `pager.*` (output is never a terminal),
    /// `diff.external`, `diff.*.command` and `diff.*.textconv` (turned off by
    /// options), `core.fsmonitor`, `core.hooksPath`, `log.showSignature` and
    /// `gc.recentObjectsHook` (turned off for every command), `trailer.*`,
    /// `difftool.*`, `mergetool.*`, `sendemail.*`, `tar.*`.
    pub(crate) fn of(key: &str, value: &[u8]) -> Option<Kind> {
        let within = |start: &str, end: &str| {
            key.strip_prefix(start)
                .and_then(|rest| rest.strip_suffix(end))
                .is_some()
        };
        let ends = |ends: &[&str]| ends.iter().any(|end| key.ends_with(end));
        if key.starts_with("include.") || key.starts_with("includeif.") {
            return Some(Kind::Include);
        }
        // What git reads first: the formats are plain words, and the refs'
        // may add a folder (`reftable://<path>`, git 2.54). A name git adds
        // later is held to the same.
        if key.starts_with("extensions.") && key != "extensions.partialclone" {
            let word = value
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
            return (!word).then_some(Kind::Location);
        }
        if let Some(rest) = key.strip_prefix("filter.") {
            // Git LFS's own lines, as `git lfs install` writes them.
            let lfs = match rest {
                "lfs.clean" => &b"git-lfs clean -- %f"[..],
                "lfs.smudge" => b"git-lfs smudge -- %f",
                "lfs.process" => b"git-lfs filter-process",
                _ => b"",
            };
            let command = ends(&[".clean", ".smudge", ".process"]);
            return (command && value != lfs).then_some(Kind::Filter);
        }
        // A command that Microsoft's git starts to list the files.
        if key == "core.virtualfilesystem" {
            return Some(Kind::Filter);
        }
        // Git LFS starts an extension's programs inside its own filter.
        if key.starts_with("lfs.extension.") {
            return ends(&[".clean", ".smudge"]).then_some(Kind::Filter);
        }
        if within("lfs.customtransfer.", ".path") {
            return Some(Kind::Lfs);
        }
        if key == "credential.helper" || within("credential.", ".helper") {
            // A plain word is a helper installed with git or beside it
            // (`store`, `osxkeychain`); an empty value clears the list.
            let installed = value
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_');
            return (!installed).then_some(Kind::Fetch);
        }
        if within("remote.", ".promisor") {
            return (!is_false(value)).then_some(Kind::Partial);
        }
        if key == "extensions.partialclone" || within("remote.", ".partialclonefilter") {
            return Some(Kind::Partial);
        }
        if matches!(
            key,
            "core.sshcommand" | "core.gitproxy" | "core.askpass" | "core.alternaterefscommand"
        ) || within("remote.", ".uploadpack")
            || within("remote.", ".vcs")
            || key.starts_with("remotes.")
        {
            return Some(Kind::Fetch);
        }
        if within("remote.", ".url") {
            return Some(Kind::Address);
        }
        if within("url.", ".insteadof") {
            return Some(Kind::Rewrite);
        }
        if key.starts_with("http.") && key.ends_with(".sslverify") && !is_false(value) {
            return None;
        }
        // Git Credential Manager takes from the rest of these where it keeps
        // passwords and writes its log.
        let credential = key.starts_with("credential.")
            && !ends(&[".username", ".usehttppath", ".provider", ".interactive"]);
        let route = credential
            || key == "fetch.bundleuri"
            || within("remote.", ".proxy")
            || (key.starts_with("http.")
                && ends(&[
                    ".proxy",
                    ".proxysslcainfo",
                    ".sslverify",
                    ".sslcainfo",
                    ".sslcapath",
                    ".curloptresolve",
                    ".delegation",
                    ".savecookies",
                    ".cookiefile",
                ]));
        if route {
            return Some(Kind::Route);
        }
        if within("hook.", ".command") {
            return Some(Kind::Hook);
        }
        if matches!(key, "gpg.program" | "gpg.ssh.defaultkeycommand") || within("gpg.", ".program")
        {
            return Some(Kind::Sign);
        }
        if within("merge.", ".driver")
            || matches!(key, "core.editor" | "sequence.editor")
            || (within("submodule.", ".update") && value.starts_with(b"!"))
        {
            return Some(Kind::Merge);
        }
        None
    }

    /// Whether git is not started at all with such a setting.
    pub(crate) fn stops_every_use(self) -> bool {
        matches!(self, Kind::Filter | Kind::Include | Kind::Location)
    }

    /// The rest of the refusal's first sentence.
    fn reason(self) -> &'static str {
        match self {
            Kind::Include => "which reads another configuration file",
            Kind::Location => "which keeps parts of the repository in another place",
            Kind::Filter => "which names a program that git starts when it compares files",
            Kind::Partial | Kind::Address | Kind::Rewrite => {
                "which names a remote that git may reach only through a program"
            }
            Kind::Fetch => "which names a program that git starts when it fetches",
            Kind::Route => "which changes the way a fetch takes and what it trusts",
            Kind::Lfs => "which names a program that Git LFS starts",
            Kind::Hook => "which names a hook that cannot be turned off",
            Kind::Sign => "which names a program that git starts to sign",
            Kind::Merge => "which names a program that git starts to merge",
        }
    }
}

/// Where a remote's address leads.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Address<'a> {
    /// Another machine, over git's own transports.
    Host,
    /// A repository on this machine.
    Local(&'a str),
    /// A remote helper (`ext::...`), an unknown scheme or no address.
    Other,
}

/// How git reads the address `value` of a remote.
pub(crate) fn address(value: &[u8]) -> Address<'_> {
    let Ok(text) = std::str::from_utf8(value) else {
        return Address::Other;
    };
    if text.is_empty() || text.starts_with('-') || text.contains(['\n', '\r', '\0']) {
        return Address::Other;
    }
    // `<helper>::<address>` starts `git-remote-<helper>`.
    let scheme = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .unwrap_or(text.len());
    if text[scheme..].starts_with("::") {
        return Address::Other;
    }
    if let Some((scheme, rest)) = text.split_once("://") {
        return match scheme {
            "http" | "https" | "ssh" | "git" | "git+ssh" | "ssh+git" | "ftp" | "ftps" => {
                Address::Host
            }
            "file" => Address::Local(rest),
            _ => Address::Other,
        };
    }
    let bytes = text.as_bytes();
    let drive =
        cfg!(windows) && bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    // `host:path`, unless a slash comes before the colon.
    match text.split_once(':') {
        Some((host, _)) if !drive && !host.contains('/') && !host.is_empty() => Address::Host,
        _ => Address::Local(text),
    }
}

/// Whether the new start `base` of an address (`url.<base>.insteadOf`) can
/// only make an address on another machine, whatever follows it.
fn rewrites_to_a_host(base: &str) -> bool {
    let whole = base.contains("://")
        || base
            .split_once(':')
            .is_some_and(|(host, _)| host.contains('@') && !host.contains('/'));
    whole && address(base.as_bytes()) == Address::Host
}

/// Why git is not started.
#[derive(Clone, Debug)]
pub(crate) enum Refusal {
    /// A setting of the repository's own configuration.
    Setting(String, Kind),
    /// Remotes kept in files under `.git/remotes` or `.git/branches`.
    RemoteFiles,
    /// More entries than the check walks.
    TooLarge,
}

/// One check of a repository: what git is started for, and what was found.
pub(crate) struct Check {
    pub uses: GitUse,
    pub refusal: Option<Refusal>,
    /// Settings for git's `-c`, each turning off one that was found.
    pub options: Vec<String>,
    /// How many remotes on this machine led here.
    pub depth: usize,
}

impl Check {
    pub(crate) fn new(uses: GitUse) -> Self {
        Self {
            uses,
            refusal: None,
            options: Vec::new(),
            depth: 0,
        }
    }

    /// Notes the first reason; always false.
    pub(crate) fn refuse(&mut self, refusal: Refusal) -> bool {
        self.refusal.get_or_insert(refusal);
        false
    }

    fn turn_off(&mut self, option: String) {
        if !self.options.contains(&option) {
            self.options.push(option);
        }
    }

    /// Whether git may be started in the repository whose own configuration
    /// holds `settings`, given that none is among them that stops
    /// every use ([`Kind::stops_every_use`]). `common`: its folders that hold the
    /// shared configuration; `source_is_safe` checks a remote's repository
    /// on this machine.
    pub(crate) fn allows(
        &mut self,
        settings: &[Setting],
        common: &[PathBuf],
        source_is_safe: &mut dyn FnMut(&mut Check, &str) -> bool,
    ) -> bool {
        let refused = |check: &mut Check, setting: &Setting| {
            check.refuse(Refusal::Setting(setting.name.clone(), setting.kind))
        };
        let first = |kind: Kind| settings.iter().find(|setting| setting.kind == kind);
        if self.uses <= GitUse::WorkTrees {
            return true;
        }
        let partial = first(Kind::Partial).is_some();
        let fetches = self.uses == GitUse::Update || (partial && self.uses >= GitUse::Contents);
        if partial || self.uses == GitUse::Update {
            if let Some(setting) = first(Kind::Fetch) {
                return refused(self, setting);
            }
            for setting in settings {
                let safe = match setting.kind {
                    Kind::Address => match address(&setting.value) {
                        Address::Host => true,
                        Address::Other => false,
                        // Git starts its own `git-upload-pack` there, which
                        // reads that repository's configuration.
                        Address::Local(source) => !fetches || source_is_safe(self, source),
                    },
                    Kind::Rewrite => {
                        let name = &setting.name;
                        rewrites_to_a_host(&name["url.".len()..name.len() - ".insteadof".len()])
                    }
                    _ => true,
                };
                if !safe {
                    return refused(self, setting);
                }
            }
        }
        if partial {
            // Without an address in the configuration, git takes a partial
            // clone's remote from these files, or its name as the address.
            let holds_any = |folder: PathBuf| {
                std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some())
            };
            if common
                .iter()
                .any(|dir| holds_any(dir.join("remotes")) || holds_any(dir.join("branches")))
            {
                return self.refuse(Refusal::RemoteFiles);
            }
            for setting in settings.iter().filter(|s| s.kind == Kind::Partial) {
                let remote = match setting
                    .name
                    .strip_prefix("remote.")
                    .and_then(|rest| rest.rsplit_once('.'))
                {
                    Some((remote, _)) => remote.as_bytes(),
                    None => &setting.value,
                };
                let addressed = settings.iter().any(|s| {
                    s.kind == Kind::Address
                        && s.shared
                        && s.name.as_bytes()["remote.".len()..s.name.len() - ".url".len()]
                            == *remote
                });
                if !addressed {
                    return refused(self, setting);
                }
            }
        }
        if fetches && let Some(setting) = first(Kind::Route) {
            return refused(self, setting);
        }
        if self.uses >= GitUse::Write
            && let Some(setting) = first(Kind::Lfs)
        {
            return refused(self, setting);
        }
        // `git diff` writes a refreshed index, and then runs a hook, even with
        // GIT_OPTIONAL_LOCKS=0.
        for setting in settings.iter().filter(|s| s.kind == Kind::Hook) {
            let name = &setting.name["hook.".len()..setting.name.len() - ".command".len()];
            // `-c` ends the name of a setting at the first `=`.
            if name.is_empty() || name.contains('=') {
                return refused(self, setting);
            }
            self.turn_off(format!("hook.{name}.enabled=false"));
        }
        // Git LFS downloads a file that is missing from its own store with
        // the same settings: it then gets no address to download from, and
        // is told not to download ([`CheckedGit::command`]).
        if matches!(self.uses, GitUse::Write | GitUse::Commit)
            && (first(Kind::Fetch).is_some() || first(Kind::Route).is_some())
        {
            self.turn_off(format!("lfs.url={NO_LFS_SERVER}"));
        }
        if self.uses >= GitUse::Commit
            && let Some(setting) = first(Kind::Sign)
        {
            return refused(self, setting);
        }
        if self.uses == GitUse::Update {
            for setting in settings.iter().filter(|s| s.kind == Kind::Merge) {
                // The driver `hook install` registers: git is given the one
                // it would write now, whatever stands there.
                if setting.name == "merge.graphicle.driver" {
                    self.turn_off(format!(
                        "{}={}",
                        setting.name,
                        crate::hooks::merge_driver(None)
                    ));
                } else {
                    return refused(self, setting);
                }
            }
        }
        true
    }

    /// The refusal of `folder` as a sentence for the user.
    pub(crate) fn sentence(&self, folder: &Path) -> String {
        let start = format!("{NOT_RUN}{}", folder.display());
        match &self.refusal {
            Some(Refusal::Setting(name, kind)) => {
                // The name comes from the repository: nothing in it may
                // reach the terminal as a control sequence.
                let name: String = name
                    .chars()
                    .take(120)
                    .map(|c| if c.is_control() { '?' } else { c })
                    .collect();
                format!(
                    "{start}: the repository's own configuration (.git/config) sets {name}, {}. If the setting is yours, move it to your own git configuration (~/.gitconfig) and take it out of the repository's",
                    kind.reason()
                )
            }
            Some(Refusal::RemoteFiles) => format!(
                "{start}: it is a partial clone with remotes in .git/remotes or .git/branches. Add them with `git remote add` and move those files away"
            ),
            Some(Refusal::TooLarge) => format!(
                "{start}: its git folder holds too many files to check. Run `git gc` there, which packs them"
            ),
            None => format!(
                "{start}: its git files point to another machine or cannot be read. Clone the repository again, or copy it without its .git"
            ),
        }
    }
}

/// How every refusal starts.
pub(crate) const NOT_RUN: &str = "git is not run in ";

/// An address that no machine has (RFC 6761).
const NO_LFS_SERVER: &str = "https://graphicle-no-download.invalid";

/// Settings given to every git command after [`fsutil::GIT_SAFE_ARGS`]:
/// none starts a program for a signature, a submodule's diff or
/// maintenance, and none uses the two transports that run a command. git
/// starts itself again for a submodule or a new work tree and hands these
/// settings on in variables: `core.unsetenvvars`, which takes variables away
/// on Windows, has git's own value. Microsoft's git asks no server of its own
/// for a missing object.
const SETTINGS: [&str; 9] = [
    "log.showSignature=false",
    "diff.submodule=short",
    "submodule.recurse=false",
    "gc.auto=0",
    "maintenance.auto=false",
    "protocol.ext.allow=never",
    "protocol.fd.allow=never",
    "core.unsetenvvars=PERL5LIB",
    "core.useGvfsHelper=false",
];

fn with_settings(git: &mut Command) {
    git.args(fsutil::GIT_SAFE_ARGS).arg("--no-pager");
    for setting in SETTINGS {
        git.args(["-c", setting]);
    }
}

/// A folder in which git may be started, and how.
#[derive(Clone, Debug)]
pub struct CheckedGit {
    folder: PathBuf,
    uses: GitUse,
    options: Vec<String>,
    /// An empty folder of this process for `core.hooksPath`.
    no_hooks: Option<PathBuf>,
}

impl CheckedGit {
    /// Checks the repository that git would find from `folder`, or says for
    /// the user why git is not started there. A folder without one passes.
    pub fn open(folder: &Path, uses: GitUse) -> std::result::Result<Self, String> {
        let options = detect_ignore::git_check(folder, uses)?;
        let no_hooks = match uses {
            GitUse::Query | GitUse::WorkTrees => None,
            _ => Some(detect_ignore::git_probe_folder().ok_or_else(|| {
                format!(
                    "{NOT_RUN}{}: no temporary folder could be made for it",
                    folder.display()
                )
            })?),
        };
        Ok(Self {
            folder: folder.to_path_buf(),
            uses,
            options,
            no_hooks,
        })
    }

    /// `git`, a command that starts git and has no arguments yet, with the
    /// options, the folder (`-C`) and the variables; the caller adds the
    /// command and its arguments.
    pub fn command(&self, mut git: Command) -> Command {
        with_settings(&mut git);
        if let Some(folder) = &self.no_hooks {
            let mut setting = std::ffi::OsString::from("core.hooksPath=");
            setting.push(folder);
            git.arg("-c").arg(setting);
        }
        for option in &self.options {
            git.arg("-c").arg(option);
        }
        git.arg("-C").arg(&self.folder);
        // Microsoft's git runs a hook of the repository before and after
        // every command, unless one is said to run already.
        git.env("COMMAND_HOOK_LOCK", "true");
        if self
            .options
            .iter()
            .any(|option| option.starts_with("lfs.url="))
        {
            // The address alone can be replaced by the repository's own
            // settings. Git LFS then leaves its pointers as they are.
            git.env("GIT_LFS_SKIP_SMUDGE", "1");
        }
        if self.uses <= GitUse::Contents {
            // Nothing is written, not even a refreshed index.
            git.env("GIT_OPTIONAL_LOCKS", "0");
        }
        if self.uses <= GitUse::Read {
            // The second also stops a git that does not know the first.
            git.env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_ALLOW_PROTOCOL", "none");
        }
        if self.uses < GitUse::Update {
            git.env("GIT_TERMINAL_PROMPT", "0");
        }
        git
    }
}

/// git in `root` from git's own hook, which git started after it read the
/// same configuration: the options without the check, and a partial clone may
/// fetch.
pub(crate) fn in_own_hook(root: &Path) -> Command {
    let mut git = Command::new("git");
    with_settings(&mut git);
    git.arg("-C").arg(root);
    git
}

/// git for a clone into a new folder, which has no configuration yet.
pub(crate) fn for_a_clone() -> Command {
    let mut git = Command::new("git");
    with_settings(&mut git);
    git
}

#[cfg(test)]
#[path = "git_run_tests.rs"]
mod tests;
