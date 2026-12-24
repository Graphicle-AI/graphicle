//! The one way this program starts git: the engine's check of the repository's
//! own configuration and its options ([`graphicle::path_guard::CheckedGit`]),
//! without the store's address in the environment and without the variables
//! that point git at another repository than the one checked.
use graphicle::path_guard::CheckedGit;
pub(crate) use graphicle::path_guard::GitUse;
use std::path::Path;
use std::process::Command;

/// The variables a Git hook sets, or that make git look elsewhere.
const REPOSITORY_ENV: [&str; 11] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_QUARANTINE_PATH",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];

/// A folder in which git may be started for one use.
pub(crate) struct Git(CheckedGit);

impl Git {
    /// The check, or why git is not started in `folder`, for the user.
    pub(crate) fn open(folder: &Path, uses: GitUse) -> Result<Self, String> {
        // Git refuses Windows' verbatim `\\?\` paths.
        let folder = crate::platform::simplified(folder.to_path_buf());
        CheckedGit::open(&folder, uses).map(Self)
    }

    /// git in the folder, for the caller to add the command to.
    pub(crate) fn command(&self) -> Command {
        let mut command = self.0.command(crate::platform::program("git"));
        for variable in REPOSITORY_ENV {
            command.env_remove(variable);
        }
        command
    }
}
