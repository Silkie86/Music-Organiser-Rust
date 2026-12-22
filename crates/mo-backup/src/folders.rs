//! Backing up by folder (Solomon, 1 Nov 2026: "should be able to bulk back up by folder"): a list of folders you pick
//! (your FL Studio Data, Samples, Bitwig folders...), backed up together in one go. Each folder is either **whole**
//! (everything in it goes, whatever the level says), **slimmed** (the level's rules: big unused audio and extra big
//! saves stay out) or **off** (Solomon, 7 Dec 2026: kept on the list but not backed up, so it needn't be taken off and
//! added again; a folder inside it that's on still goes, and the samples a song elsewhere uses still go with the song).
//!
//! [`gather`] walks every folder in the list (several at a time) and gives the files [`crate::plan::plan`] needs; give
//! it the list as [`crate::plan::Listed`], so it knows which files are in a whole folder. A folder inside another one
//! in the list is walked once, as part of the outer one, and still keeps its own choice. A folder that isn't there (a
//! drive not plugged in, a link to nowhere) is listed as missing (unless it's off), and the rest go on. Folders are
//! only read.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::gone::is_drive_top;
use mo_formats::case;
use mo_space::size::{FileEntry, PassedOver, Stopped, Walked, walked_and_passed};
use rayon::prelude::*;

/// How a folder in the list is backed up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Everything in it goes.
    Whole,
    /// The level's rules decide.
    #[default]
    Slimmed,
    /// Not backed up for now; what the backup already holds of it stays there, and isn't called gone.
    Off,
}

/// One folder in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub mode: Mode,
}

/// The list as plain text, one folder a line ("whole", "slimmed" or "off", a tab, the path), to keep in the settings.
pub fn to_text(list: &[Folder]) -> String {
    list.iter()
        .map(|f| {
            let mode = match f.mode {
                Mode::Whole => "whole",
                Mode::Slimmed => "slimmed",
                Mode::Off => "off",
            };
            format!("{mode}\t{}\n", f.path.display())
        })
        .collect()
}

/// The list back from [`to_text`]. A line that doesn't make sense is skipped.
pub fn from_text(text: &str) -> Vec<Folder> {
    text.lines()
        .filter_map(|line| {
            let (mode, path) = line.split_once('\t')?;
            let mode = match mode {
                "whole" => Mode::Whole,
                "slimmed" => Mode::Slimmed,
                "off" => Mode::Off,
                _ => return None,
            };
            (!path.is_empty()).then(|| Folder { path: PathBuf::from(path), mode })
        })
        .collect()
}

/// What the walk found.
#[derive(Clone, Debug, Default)]
pub struct Gathered {
    /// Every file in the folders that takes room here, each once.
    pub files: Vec<FileEntry>,
    /// The OneDrive files in them that are only online, named as `files` are: they take no room here and aren't backed
    /// up, but they're there (a song's folder holding another song's save that's only online isn't the song's own).
    pub online_only: Vec<PathBuf>,
    /// Folders in the list that aren't there now.
    pub missing: Vec<PathBuf>,
    /// Folders in the list that are turned off ([`Mode::Off`]), as listed: nothing in them was gathered (unless it's in
    /// a folder inside them that's on).
    pub off: Vec<PathBuf>,
    /// Folders in the list, on, that lie inside the backup's own folder (the whole drive was picked as the backup's
    /// place, say): nothing of them is gathered, as the backup never copies what's in it.
    pub in_backup: Vec<PathBuf>,
    /// Folders in them that couldn't be opened, and files that couldn't be looked at (a failing drive, another Windows
    /// user's folder), named as `files` are: what's in one isn't known, so it isn't backed up (the whole-app review of
    /// 22 Dec, ZA#1: it was left out without a word).
    pub unread: Vec<PathBuf>,
    /// Links in them to places no folder in the list covers: what's behind one isn't backed up until its real place
    /// is on the list (the app itself leaves such a link where it moves a plugin's folder to another drive).
    pub links: Vec<Link>,
    /// The listed folders that name their files: each as listed, and where it really is.
    named: Vec<(PathBuf, PathBuf)>,
    /// Where the backup really is: nothing in it is kept.
    backup: Option<PathBuf>,
}

/// A link met in a listed folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Where the link is, named as the files beside it are.
    pub at: PathBuf,
    /// Where it leads; `None` when there's nothing there now (its drive isn't plugged in, say).
    pub to: Option<PathBuf>,
}

impl Gathered {
    /// The listed folders that were there: each as listed, and where it really is (one that's off too).
    pub fn named(&self) -> &[(PathBuf, PathBuf)] {
        &self.named
    }

    /// The files found, by the folder they're in ([`InFolders`]). Puts them in order once: call it inside the app's
    /// low-priority pool, never on the window's thread.
    pub fn in_folders(&self) -> InFolders<'_> {
        fn in_order(paths: &[&Path]) -> Vec<usize> {
            let mut order: Vec<usize> = (0..paths.len()).collect();
            order.par_sort_unstable_by(|&a, &b| bytes(paths[a]).cmp(bytes(paths[b])));
            order
        }
        let files: Vec<&Path> = self.files.iter().map(|f| f.path.as_path()).collect();
        let online_only: Vec<&Path> = self.online_only.iter().map(PathBuf::as_path).collect();
        InFolders { gathered: self, files: in_order(&files), online_only: in_order(&online_only) }
    }
}

/// The files [`gather`] found, by the folder they're in, so what's in a folder in the list is known without walking it
/// again: the backup's plan measures each song's folder from them (the whole-app review of 19 Nov, SB-3: it walked
/// every song's folder a second time).
pub struct InFolders<'a> {
    gathered: &'a Gathered,
    /// Where each of `gathered.files` is, in the order of their paths' bytes: the files in a folder are side by side.
    files: Vec<usize>,
    /// The same for `gathered.online_only`.
    online_only: Vec<usize>,
}

impl InFolders<'_> {
    /// What a walk of `folder` and its folders would find ([`walked`]), named as `folder` is, when the walk that
    /// gathered the files went through all of it the same way: it's in a folder in the list (by where each really is),
    /// no other folder in the list is inside it, where it really is or by its name (that one names its own files, and
    /// one reached through a link in it isn't in a walk of it), and the backup isn't in it, nor it in the backup.
    /// Nothing when that can't be told, nor when nothing was found in it: a walk of its own says for sure then, and
    /// costs little. What's given stops at the first file `ends` says ends it (given too), as a walk would: a song's
    /// folder that holds another song's save isn't the song's own, however much else is in it (FL Studio songs often
    /// share a folder). Its own files come first, then those in its folders, each in the order of their names: a walk
    /// goes through a folder's own files before its folders too, so in a folder songs share, another song's save is
    /// met before the sounds in its folders are gone through.
    pub fn walked(&self, folder: &str, ends: &dyn Fn(&Path) -> bool) -> Option<Walked> {
        let real = fs::canonicalize(folder).ok()?;
        let named = &self.gathered.named;
        let (listed, at) =
            named.iter().filter(|(_, r)| real.starts_with(r)).max_by_key(|(_, r)| r.components().count())?;
        if self.gathered.backup.as_ref().is_some_and(|b| b.starts_with(&real) || real.starts_with(b)) {
            return None;
        }
        // Named as the gathering walk named it: from the folder in the list it's in.
        let rest = real.strip_prefix(at).ok()?;
        let spelled = if rest.as_os_str().is_empty() { listed.clone() } else { listed.join(rest) };
        if named.iter().any(|(l, r)| r != at && (r.starts_with(&real) || l.starts_with(&spelled))) {
            return None;
        }
        // What's in it starts with its name and the separator a file's name would follow.
        let child = spelled.join("x");
        let prefix = bytes(&child).split_last().map_or(&[][..], |(_, before)| before);
        let named_as = |path: &Path| Some(Path::new(folder).join(path.strip_prefix(&spelled).ok()?));
        // A file of its own: no separator after the folder's name.
        let own = |path: &Path| {
            let rest = bytes(path).get(prefix.len()..).unwrap_or_default();
            !rest.iter().any(|&b| b == b'/' || (cfg!(windows) && b == b'\\'))
        };
        let mut met = Walked::default();
        for its_own in [true, false] {
            for &i in starting_with(&self.online_only, |i| &self.gathered.online_only[i], prefix) {
                let found = &self.gathered.online_only[i];
                if own(found) != its_own {
                    continue;
                }
                let path = named_as(found)?;
                let end = ends(&path);
                met.online_only.push(path);
                if end {
                    return Some(met);
                }
            }
            for &i in starting_with(&self.files, |i| &self.gathered.files[i].path, prefix) {
                let f = &self.gathered.files[i];
                if own(&f.path) != its_own {
                    continue;
                }
                let path = named_as(&f.path)?;
                let end = ends(&path);
                met.files.push(FileEntry { path, size: f.size, modified: f.modified });
                if end {
                    return Some(met);
                }
            }
        }
        (!met.files.is_empty() || !met.online_only.is_empty()).then_some(met)
    }
}

/// A path's bytes, as the system keeps them.
fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// The places in `order` (paths in the order of their bytes, by `path`) of the paths that start with `prefix`.
fn starting_with<'o, 'p>(order: &'o [usize], path: impl Fn(usize) -> &'p PathBuf, prefix: &[u8]) -> &'o [usize] {
    let from = order.partition_point(|&i| bytes(path(i)) < prefix);
    let to = from + order[from..].partition_point(|&i| bytes(path(i)).starts_with(prefix));
    &order[from..to]
}

/// Whether `inner` is `outer` or inside it, letter case aside on Windows and Mac.
pub fn within(inner: &Path, outer: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        let fold = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        fold(inner).starts_with(fold(outer))
    } else {
        inner.starts_with(outer)
    }
}

/// The system's own folders at the top of a drive, which nobody but the system can open: they hold nothing of yours, so
/// a drive listed whole isn't said, run after run, to have a folder that couldn't be opened.
const SYSTEM_FOLDERS: [&str; 6] =
    ["System Volume Information", "$RECYCLE.BIN", "Recovery", "lost+found", ".Trashes", ".Spotlight-V100"];

fn is_system_folder(path: &Path) -> bool {
    path.parent().is_some_and(is_drive_top)
        && path
            .file_name()
            .is_some_and(|n| SYSTEM_FOLDERS.iter().any(|s| case::eq_ignore_case(s, &n.to_string_lossy())))
}

/// Whether a link is one of Windows' own (Documents' "My Music" and the like, hidden links it keeps for old programs):
/// they lead back into your own folders, and nobody put them there to move anything.
fn is_system_link(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const SYSTEM: u32 = 0x4;
        fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & SYSTEM != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Walks every folder in the list, leaving out anything in the backup itself. Call it inside the app's low-priority
/// pool, never on the window's thread.
///
/// Folders are matched by where each really is, so links don't fool the walk (Space's folder move leaves a junction
/// where a folder was):
///
/// - A listed folder that is itself a link is walked where it really is. A link that leads nowhere, or whose real
///   place can't be told, is missing: it's never walked as empty.
/// - A listed folder inside another one is walked once, as part of the outer one, even when it's reached through a
///   link (the outer walk leaves links alone, so the inner one is walked on its own then).
/// - Each file takes the spelling of the nearest listed folder it's in (the first of two that are the same place), so
///   it matches your projects' paths and that folder keeps its own choice.
/// - A folder that's off isn't walked on its own, and a file whose nearest listed folder is off is left out (a folder
///   that's on inside it is walked, and its files gathered). One inside a folder that's on is still gone through by
///   that folder's walk, its files dropped.
pub fn gather(list: &[Folder], backup: &Path, stop: &AtomicBool) -> Result<Gathered, Stopped> {
    struct There<'a> {
        listed: &'a Path,
        real: PathBuf,
        off: bool,
    }
    let mut out = Gathered::default();
    let mut there: Vec<There<'_>> = Vec::new();
    let backup = fs::canonicalize(backup).ok();
    let in_backup = |real: &Path| backup.as_ref().is_some_and(|b| real.starts_with(b));
    for f in list {
        if f.mode == Mode::Off {
            out.off.push(f.path.clone());
        }
        let real = if f.path.is_dir() { fs::canonicalize(&f.path).ok() } else { None };
        let Some(real) = real else {
            // One that's off isn't missed.
            if f.mode != Mode::Off {
                out.missing.push(f.path.clone());
            }
            continue;
        };
        if f.mode != Mode::Off && in_backup(&real) {
            out.in_backup.push(f.path.clone());
        }
        // The first of two listed folders that are the same place names its files; one that's on beats one that's
        // off (a folder Space moved, listed off by its old place and on by its new one, still goes, named as on).
        let off = f.mode == Mode::Off;
        match there.iter_mut().find(|t| t.real == real) {
            None => there.push(There { listed: &f.path, real, off }),
            Some(t) if t.off && !off => {
                t.listed = &f.path;
                t.off = false;
            }
            Some(_) => {}
        }
    }
    // Deepest first, so the first one a file is in is the nearest.
    there.sort_by_key(|t| std::cmp::Reverse(t.real.components().count()));
    // Walked from each folder that's on and isn't inside another that's on (nor in the backup, all of which is left
    // out).
    let roots: Vec<&Path> = there
        .iter()
        .filter(|t| !t.off && !in_backup(&t.real))
        .filter(|t| !there.iter().any(|o| !o.off && o.real != t.real && t.real.starts_with(&o.real)))
        .map(|t| t.real.as_path())
        .collect();
    let found: Vec<(Walked, PassedOver)> = roots
        .par_iter()
        .map(|&root| {
            let inside: Vec<&There<'_>> = there.iter().filter(|t| t.real.starts_with(root)).collect();
            // Left out when it's in the backup, or the nearest listed folder it's in is off; else named from that
            // folder.
            let name = |path: &mut PathBuf| {
                if backup.as_ref().is_some_and(|b| path.starts_with(b)) {
                    return false;
                }
                if let Some((t, rest)) = inside.iter().find_map(|t| Some((t, path.strip_prefix(&t.real).ok()?))) {
                    if t.off {
                        return false;
                    }
                    // The listed folder itself, when it can't be opened: joined to nothing, it would end in a slash.
                    *path = if rest.as_os_str().is_empty() { t.listed.to_path_buf() } else { t.listed.join(rest) };
                }
                true
            };
            let (mut found, mut passed) = walked_and_passed(root, stop)?;
            found.files.retain_mut(|e| name(&mut e.path));
            found.online_only.retain_mut(name);
            passed.unread.retain_mut(|p| !is_system_folder(p) && name(p));
            passed.links.retain_mut(|p| !is_system_link(p) && name(p));
            Ok((found, passed))
        })
        .collect::<Result<_, _>>()?;
    for (f, passed) in found {
        out.files.extend(f.files);
        out.online_only.extend(f.online_only);
        out.unread.extend(passed.unread);
        // A link to a folder that's on the list too (or in one, or in the backup) leaves nothing out you don't know of.
        out.links.extend(passed.links.into_iter().filter_map(|at| {
            let real = fs::canonicalize(&at).ok();
            let known = real.is_some_and(|to| in_backup(&to) || there.iter().any(|t| to.starts_with(&t.real)));
            // Said without Windows' long-path prefix.
            let to = mo_space::real_path(&at.to_string_lossy()).map(PathBuf::from);
            (!known).then_some(Link { at, to })
        }));
    }
    // Folders that are off stay named: a song's folder in one, or holding one, is walked on its own when measured.
    out.named = there.into_iter().map(|t| (t.listed.to_path_buf(), t.real)).collect();
    out.backup = backup;
    Ok(out)
}
