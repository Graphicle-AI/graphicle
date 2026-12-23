//! The copy of the store made before stored turns are changed.
use crate::store::Store;
use crate::{Error, Result};
use std::path::PathBuf;

impl Store {
    /// The backup taken once per store before the turns earlier releases
    /// captured are changed: `graphicle-before-turn-upgrade` in the data
    /// folder's `backups`. Taken now when there is none; its path.
    pub fn backup_before_upgrade(&self) -> Result<PathBuf> {
        let folder = crate::offboard::backup_path(self)?;
        let suffix = folder
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("backup")
            .to_string();
        let folder = folder.parent().map(PathBuf::from).unwrap_or_default();
        let path = folder.join(format!("graphicle-before-turn-upgrade.{suffix}"));
        if path.is_file() {
            return Ok(path);
        }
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
        if std::fs::hard_link(&partial, &path).is_ok() || path.is_file() {
            let _ = std::fs::remove_file(&partial);
        } else {
            std::fs::rename(&partial, &path)?;
        }
        Ok(path)
    }
}
