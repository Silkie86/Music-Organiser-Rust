//! Adding folders to the list, by where each really is (BK-12): one place under two names (a link Space left when it
//! moved a folder, a mapped drive letter) was two lines, and turning one off did nothing while the other was on.

use std::path::{Path, PathBuf};

use mo_backup::folders::{Folder, Mode};

/// What of some folders is worth adding to the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToAdd {
    pub add: Vec<PathBuf>,
    /// Those on the list already, maybe by another name: each with the name it has there.
    pub already: Vec<(PathBuf, PathBuf)>,
    /// Those inside a folder you turned off, with that folder: adding one would back it up again.
    pub in_off: Vec<(PathBuf, PathBuf)>,
}

impl ToAdd {
    /// What wasn't added, in words; empty when everything was.
    pub fn line(&self) -> String {
        let one = |list: &[(PathBuf, PathBuf)]| match list {
            [(folder, on_list)] => Some((folder.display().to_string(), on_list.display().to_string())),
            _ => None,
        };
        if let (Some((folder, off)), true) = (one(&self.in_off), self.add.is_empty()) {
            return format!("{folder} is in {off}, which is off");
        }
        if !self.in_off.is_empty() {
            let n = crate::songs::plural(self.in_off.len(), "folder");
            return format!("{n} not added: in a folder that's off");
        }
        match one(&self.already).filter(|_| self.add.is_empty()) {
            Some((folder, same)) if folder == same => format!("{folder} is on the list already"),
            Some((folder, same)) => format!("{folder} is on the list already, as {same}"),
            None => String::new(),
        }
    }
}

/// Sorts out which of these folders to add to the list. `picked` when you picked them yourself: one inside a folder
/// that's off is added then (it's what you asked for), and only left out when the app found it. Asks the drives where
/// each folder really is, so never on the window's thread; one that isn't there is told apart by its name only.
pub fn to_add(list: &[Folder], found: Vec<PathBuf>, picked: bool) -> ToAdd {
    let real = |p: &Path| {
        let text = p.to_string_lossy();
        mo_space::key(&mo_space::real_path(&text).unwrap_or_else(|| text.into_owned()))
    };
    let mut known: Vec<(String, PathBuf, bool)> =
        list.iter().map(|f| (real(&f.path), f.path.clone(), f.mode == Mode::Off)).collect();
    let mut out = ToAdd::default();
    for path in found {
        let at = real(&path);
        if let Some((_, same, _)) = known.iter().find(|(k, ..)| *k == at) {
            let same = same.clone();
            out.already.push((path, same));
            continue;
        }
        // The nearest folder on the list it's in decides.
        let inside = |k: &str| at.strip_prefix(k).is_some_and(|rest| rest.starts_with('/') || k.ends_with('/'));
        let nearest = known.iter().filter(|(k, ..)| inside(k)).max_by_key(|(k, ..)| k.len());
        if let Some((_, off, true)) = nearest
            && !picked
        {
            let off = off.clone();
            out.in_off.push((path, off));
            continue;
        }
        known.push((at, path.clone(), false));
        out.add.push(path);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_known_by_where_it_really_is() {
        let root = std::env::temp_dir().join(format!("mo-backup-add-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (bitwig, projects, music) = (root.join("Bitwig"), root.join("Bitwig/Projects"), root.join("Music"));
        for d in [&projects, &music] {
            std::fs::create_dir_all(d).unwrap();
        }
        let list =
            [Folder { path: bitwig.clone(), mode: Mode::Off }, Folder { path: music.clone(), mode: Mode::Slimmed }];
        // Found by the app: not in a folder that's off. Picked by you: yes.
        let found = to_add(&list, vec![projects.clone(), music.clone(), root.join("Gone")], false);
        assert_eq!(found.add, [root.join("Gone")]);
        assert_eq!(found.already, [(music.clone(), music.clone())]);
        assert_eq!(found.in_off, [(projects.clone(), bitwig.clone())]);
        assert_eq!(found.line(), "1 folder not added: in a folder that's off");
        assert_eq!(to_add(&list, vec![projects.clone(), projects.clone()], true).add, [projects]);
        #[cfg(unix)]
        {
            // Another name for the same place.
            let link = root.join("Moved");
            std::os::unix::fs::symlink(&music, &link).unwrap();
            let again = to_add(&list, vec![link.clone()], true);
            assert!(again.add.is_empty());
            let line = format!("{} is on the list already, as {}", link.display(), music.display());
            assert_eq!(again.line(), line);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
