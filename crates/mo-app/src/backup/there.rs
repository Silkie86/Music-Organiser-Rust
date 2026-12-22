//! Whether the backup you picked is there now, and what's said when it isn't. Its folder can be gone with its drive
//! there (renamed, deleted, or another drive has that letter now): nothing you plug in helps with that, so it's told
//! apart from a drive that isn't plugged in.

use std::path::Path;

use super::{drive_label, short_place};
use crate::plugins::folder_fixes::drive_there;

/// Where the backup's folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum There {
    Here,
    /// Its drive is there, the folder isn't.
    NoFolder,
    /// Its drive isn't plugged in, or a network place can't be reached.
    NoDrive,
}

impl There {
    /// Asks the drive: never on the window's thread.
    pub fn of(backup: &Path) -> There {
        if backup.is_dir() {
            There::Here
        } else if drive_there(backup) {
            There::NoFolder
        } else {
            There::NoDrive
        }
    }

    /// Why nothing can be done with the backup at `backup`: "J: isn't plugged in", "J:\Backup isn't there any more".
    /// `None` when it's there.
    pub fn line(self, backup: &Path) -> Option<String> {
        match self {
            There::Here => None,
            There::NoFolder => Some(format!("{} isn't there any more", short_place(backup))),
            There::NoDrive => Some(format!("{} isn't plugged in", drive_label(backup))),
        }
    }

    /// Why it couldn't be read just now, once that failed because something wasn't there. Asks the drive.
    pub(super) fn why_not(backup: &Path) -> String {
        // Back again since: it was the drive.
        let there = There::of(backup).line(backup);
        there.unwrap_or_else(|| There::NoDrive.line(backup).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_thats_gone_is_told_from_a_drive_thats_away() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!((There::of(here), There::Here.line(here)), (There::Here, None));
        let gone = here.join("no such backup");
        assert_eq!(There::of(&gone), There::NoFolder, "its drive is there");
        let away = Path::new(if cfg!(windows) { r"Q:\Backup" } else { "/mnt/mo-no-such-drive/Backup" });
        assert_eq!(There::of(away), There::NoDrive);
        let at = Path::new(r"J:\Backup");
        assert_eq!(There::NoFolder.line(at).unwrap_or_default(), r"J:\Backup isn't there any more");
        assert_eq!(There::NoDrive.line(at).unwrap_or_default(), "J: isn't plugged in");
    }
}
