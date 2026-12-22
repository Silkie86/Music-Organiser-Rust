//! The folders outside your list that your songs use samples from (the whole-app review of 19 Dec, BK-5: samples came
//! along from anywhere on the PC, and nothing said so). [`group`] puts those samples into a few folders, so the Backup
//! page can show each one with a tick of its own.
//!
//! A sample goes with the nearest folder it's in that you've made a choice about, or that is one of your sample folders;
//! else with the samples near it: those in the same folder at the top of their drive (or of your home folder) are one
//! row, named by the deepest folder that has them all. A drive's top is never a row for what's in its folders, only for
//! the samples straight in it, so turning it off never turns a whole drive off.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use mo_space::key;

use crate::gone::is_drive_top;
use crate::plan::folders_above;

/// Some of the samples given to [`group`]: the folder that has them, and where they are in the list given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub folder: PathBuf,
    pub files: Vec<usize>,
}

/// Your home folder: its folders (Downloads, Desktop, Documents) are told apart, as a drive's are.
fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Whether a choice about this folder is only about the files straight in it: the top of a drive, and your home folder.
pub fn only_straight_in(folder: &Path) -> bool {
    is_drive_top(folder) || home().is_some_and(|h| same_folder(&h, folder))
}

/// Folders samples are known to be in, for finding the one a sample goes with. The top of a drive and your home folder
/// only speak for what's straight in them.
pub struct Known<'a>(HashMap<String, (&'a Path, bool)>);

impl<'a> Known<'a> {
    pub fn new(folders: impl IntoIterator<Item = &'a Path>) -> Known<'a> {
        Known::with_home(folders, home().as_deref())
    }

    fn with_home(folders: impl IntoIterator<Item = &'a Path>, home: Option<&Path>) -> Known<'a> {
        let straight = |p: &Path| is_drive_top(p) || home.is_some_and(|h| same_folder(h, p));
        Known(folders.into_iter().map(|p| (key(&p.to_string_lossy()), (p, straight(p)))).collect())
    }

    /// The nearest of them the file is in, with its key.
    fn near(&self, file: &Path) -> Option<(&str, &'a Path)> {
        folders_above(&key(&file.to_string_lossy()))
            .enumerate()
            .find_map(|(up, f)| self.0.get_key_value(f).filter(|(_, (_, straight))| up == 0 || !straight))
            .map(|(k, &(folder, _))| (k.as_str(), folder))
    }

    /// The nearest of them the file is in.
    pub fn of(&self, file: &Path) -> Option<&'a Path> {
        self.near(file).map(|(_, folder)| folder)
    }
}

fn same_folder(a: &Path, b: &Path) -> bool {
    key(&a.to_string_lossy()) == key(&b.to_string_lossy())
}

/// Groups the samples at `files` (whole paths, none in a folder on the list) by folder: `known` is your sample folders
/// and the folders you've made a choice about. In order of the folders.
pub fn group(files: &[&Path], known: &[PathBuf]) -> Vec<Group> {
    group_with(files, known, home().as_deref())
}

fn group_with(files: &[&Path], known: &[PathBuf], home: Option<&Path>) -> Vec<Group> {
    let known = Known::with_home(known.iter().map(PathBuf::as_path), home);
    // The groups by the key of what makes them one: a known folder, or the folder at the top.
    let mut groups: HashMap<String, Group> = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        let Some(folder) = file.parent() else { continue };
        if let Some((k, root)) = known.near(file) {
            let new = || Group { folder: root.to_path_buf(), files: Vec::new() };
            groups.entry(k.to_owned()).or_insert_with(new).files.push(i);
            continue;
        }
        // The folder nearest the top of the drive (or of your home folder) that the file is in; a file straight in
        // the top has only that.
        let is_top = |f: &Path| is_drive_top(f) || home.is_some_and(|h| same_folder(h, f));
        let base = folder.ancestors().take_while(|f| !is_top(f)).last().unwrap_or(folder);
        let g = groups
            .entry(format!("at {}", key(&base.to_string_lossy())))
            .or_insert_with(|| Group { folder: folder.to_path_buf(), files: Vec::new() });
        g.folder = common(&g.folder, folder);
        g.files.push(i);
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    groups.sort_by_cached_key(|g| key(&g.folder.to_string_lossy()));
    groups
}

/// Which of some folders each path is in: the nearest, by its place in the list given (of one given twice, the first).
#[derive(Clone, Debug, Default)]
pub struct Nearest(HashMap<String, usize>);

impl Nearest {
    pub fn new<'a>(folders: impl IntoIterator<Item = &'a Path>) -> Nearest {
        let mut map = HashMap::new();
        for (i, f) in folders.into_iter().enumerate() {
            map.entry(key(&f.to_string_lossy())).or_insert(i);
        }
        Nearest(map)
    }

    /// The nearest of the folders that `path` is in (not `path` itself).
    pub fn of(&self, path: &Path) -> Option<usize> {
        folders_above(&key(&path.to_string_lossy())).find_map(|f| self.0.get(f)).copied()
    }
}

/// The deepest folder that has both, spelled as the first is.
fn common(a: &Path, b: &Path) -> PathBuf {
    let same = |a: &Component<'_>, b: &Component<'_>| {
        let text = |c: &Component<'_>| c.as_os_str().to_string_lossy().into_owned();
        a == b || (cfg!(any(windows, target_os = "macos")) && mo_formats::case::eq_ignore_case(&text(a), &text(b)))
    };
    a.components().zip(b.components()).take_while(|(a, b)| same(a, b)).map(|(a, _)| a).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(files: &[&str], known: &[&str]) -> Vec<(String, usize)> {
        let files: Vec<&Path> = files.iter().map(Path::new).collect();
        let known: Vec<PathBuf> = known.iter().map(PathBuf::from).collect();
        let home = if cfg!(windows) { r"C:\Users\sol" } else { "/home/sol" };
        group_with(&files, &known, Some(Path::new(home)))
            .into_iter()
            .map(|g| (g.folder.to_string_lossy().replace('\\', "/"), g.files.len()))
            .collect()
    }

    fn row(folder: &str, files: usize) -> (String, usize) {
        (folder.to_owned(), files)
    }

    #[cfg(windows)]
    #[test]
    fn samples_are_grouped_by_the_folder_that_has_them() {
        let found = rows(
            &[
                r"I:\Splice\Samples\Pack A\kick.wav",
                r"I:\Splice\samples\Pack B\Sub\snare.wav",
                r"I:\loose.wav",
                r"J:\samples\a\b.wav",
                r"C:\Users\sol\Downloads\x.wav",
                r"C:\Users\sol\Desktop\y\z.wav",
            ],
            &[r"J:\samples"],
        );
        assert_eq!(
            found,
            [
                row("C:/Users/sol/Desktop/y", 1),
                row("C:/Users/sol/Downloads", 1),
                row("I:/", 1),
                row("I:/Splice/Samples", 2),
                row("J:/samples", 1),
            ]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn samples_are_grouped_by_the_folder_that_has_them() {
        let found = rows(
            &[
                "/mnt/fast/Splice/Samples/Pack A/kick.wav",
                "/mnt/fast/Splice/Samples/Pack B/Sub/snare.wav",
                "/mnt/fast/loose.wav",
                "/mnt/big/samples/a/b.wav",
                "/mnt/big/samples/c.wav",
                "/home/sol/Downloads/x.wav",
                "/home/sol/Desktop/y/z.wav",
                "/home/sol/straight.wav",
            ],
            &["/mnt/big/samples"],
        );
        assert_eq!(
            found,
            [
                row("/home/sol", 1),
                row("/home/sol/Desktop/y", 1),
                row("/home/sol/Downloads", 1),
                row("/mnt/big/samples", 2),
                row("/mnt/fast", 1),
                row("/mnt/fast/Splice/Samples", 2),
            ]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn a_folder_you_chose_about_keeps_its_row() {
        // Chosen about once, a folder stays the row it was, whatever else is found near it since.
        let found = rows(
            &["/mnt/fast/Splice/Samples/kick.wav", "/mnt/fast/Splice/Other/snare.wav"],
            &["/mnt/fast/Splice/Samples"],
        );
        assert_eq!(found, [row("/mnt/fast/Splice/Other", 1), row("/mnt/fast/Splice/Samples", 1)]);
        // A choice about a drive's top is only about what's straight in it.
        let found = rows(&["/mnt/fast/a.wav", "/mnt/fast/Splice/b.wav"], &["/mnt/fast"]);
        assert_eq!(found, [row("/mnt/fast", 1), row("/mnt/fast/Splice", 1)]);
    }
}
