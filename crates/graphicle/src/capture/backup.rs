//! The copy of the store made before stored turns are changed.
use crate::store::Store;
use crate::{Error, Result};
use std::path::{Path, PathBuf};

impl Store {
    /// The backup taken once per store before the turns earlier releases
    /// captured are changed: `graphicle-before-turn-upgrade` in the data
    /// folder's `backups`. Taken now when there is none; its path. The user is
    /// told of it: it holds the turns as they were, also what is masked,
    /// removed or forgotten in the store from then on.
    pub fn backup_before_upgrade(&self) -> Result<PathBuf> {
        if crate::db::read_only() {
            return Err(Error::bad(format!(
                "{}: taking the pre-upgrade backup requires a writable store",
                crate::db::READ_ONLY_REFUSAL
            )));
        }
        let folder = crate::offboard::backup_path(self)?;
        let suffix = folder
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("backup")
            .to_string();
        let folder = folder.parent().map(PathBuf::from).unwrap_or_default();
        match std::fs::symlink_metadata(&folder) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(Error::bad(format!(
                    "Refusing symlinked or non-directory backup folder {}",
                    folder.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let path = folder.join(format!("graphicle-before-turn-upgrade.{suffix}"));
        if let Some(existing) = existing_regular_backup(&path)? {
            return Ok(existing);
        }
        remove_stopped(&folder);
        // Under its own name until it is whole and checked: a stopped backup
        // is never taken for one.
        let partial = folder.join(format!("turn-upgrade-{}.partial", crate::id()));
        self.backup(&partial).map_err(|error| {
            Error::bad(format!(
                "Captured turns were not changed: the backup that goes first failed ({})",
                error.message
            ))
        })?;
        // The first one stays when two programs take it at once.
        if std::fs::hard_link(&partial, &path).is_ok() || existing_regular_backup(&path)?.is_some()
        {
            let _ = std::fs::remove_file(&partial);
        } else {
            std::fs::rename(&partial, &path)?;
        }
        eprintln!(
            "graphicle: a copy of the store as it was before its captured turns are changed is at {}. It keeps their text unchanged, also what you forget later: delete it when you no longer need it",
            path.display()
        );
        Ok(path)
    }
}

/// Return `Some(path)` only if `path` exists as a regular non-symlink file.
fn existing_regular_backup(path: &Path) -> Result<Option<PathBuf>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => Err(Error::bad(format!(
            "Refusing symlinked or non-regular backup {}",
            path.display()
        ))),
        Ok(_) => Ok(Some(path.to_path_buf())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Removes the copies of backups that were stopped: ours by name, and older
/// than any backup that may still run.
fn remove_stopped(folder: &Path) {
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|name| name.strip_prefix("turn-upgrade-"))
            .and_then(|rest| rest.strip_suffix(".partial"))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()));
        let old = std::fs::symlink_metadata(entry.path()).is_ok_and(|file| {
            file.is_file()
                && file
                    .modified()
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > day))
        });
        if ours && old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_backup_goes_with_the_next_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let kept = store.backup_before_upgrade().unwrap();
        let folder = kept.parent().unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 60 * 60);
        let place = |name: &str, aged: bool| {
            let path = folder.join(name);
            let file = std::fs::File::create(&path).unwrap();
            if aged {
                file.set_modified(old).unwrap();
            }
            path
        };
        let stopped = place(&format!("turn-upgrade-{}.partial", crate::id()), true);
        let running = place(&format!("turn-upgrade-{}.partial", crate::id()), false);
        let another = place("turn-upgrade-my notes.partial", true);
        // Nothing is taken again while the backup is there.
        assert_eq!(store.backup_before_upgrade().unwrap(), kept);
        assert!(stopped.exists());
        std::fs::rename(&kept, folder.join("elsewhere")).unwrap();
        assert_eq!(store.backup_before_upgrade().unwrap(), kept);
        assert!(kept.is_file() && !stopped.exists());
        assert!(running.exists() && another.exists());
    }
}
