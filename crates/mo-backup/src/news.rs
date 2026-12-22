//! What a run would really copy: which files of a plan are new, or changed since they were backed up. Told from the
//! backup's own lists (its [record](crate::record) and the list inside each song zip) without reading a file on either
//! side, so it takes a moment even for 200,000 files. The run itself still checks each file its own way: this is only
//! what it's expected to do, for the page's numbers and the room it needs.
//!
//! The lists are taken at their word as long as the folders they name are there: a file missing from one of them, or a
//! folder deeper down removed by hand, is only found (and copied again) by the run.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{Local, MappedLocalTime, NaiveDateTime, TimeZone};
use mo_formats::case;
use mo_space::size::FileEntry;
use rayon::prelude::*;

use crate::gone::Holdings;
use crate::index::Index;
use crate::plan::place_on_backup;
use crate::record;
use crate::stopped;

/// How a file goes to the backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// As a plain file at its own place.
    Plain,
    /// In the zip of the song with this id.
    Zip(u64),
}

/// How the backup has a file of the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// As it is now: nothing to copy.
    There,
    /// Not there, or changed since: it's copied.
    New,
    /// Not there, but its bytes are, under another name: it goes, and takes no room (Bitwig keeps a copy of each sample
    /// in every project).
    Shared,
}

/// How the backup has every file of a plan, by place in the plan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct News {
    states: Vec<State>,
    /// Those that are on the backup as they are now, but in the other format: a plain file that goes in a zip now, or
    /// the other way round. A run copies them, but they aren't news.
    other_way: Vec<bool>,
}

impl News {
    /// How the backup has the file at this place; a place the plan doesn't have counts as there.
    pub fn state(&self, i: usize) -> State {
        self.states.get(i).copied().unwrap_or(State::There)
    }

    /// Whether the backup has the file at this place as it is now, in the format it goes in or in the other one.
    pub fn has(&self, i: usize) -> bool {
        !self.is_new(i) || self.other_way.get(i).copied().unwrap_or(false)
    }

    /// Whether the file at this place goes in the next run.
    pub fn is_new(&self, i: usize) -> bool {
        self.state(i) != State::There
    }

    /// The bytes the next run copies for the file at this place, which is `size` big.
    pub fn bytes(&self, i: usize, size: u64) -> u64 {
        if self.state(i) == State::New { size } else { 0 }
    }
}

/// Files this small are copied even when their bytes are there already ([`crate::copy`]).
const SHARE_FROM: u64 = 64 << 10;

/// Times this far apart (nanoseconds) aren't the same: 1 ms, as the copy tells them apart.
const SAVED_AGAIN: i128 = 1_000_000;

/// How many folders deep a place's folders are looked for on the backup.
const FOLDERS_LOOKED_FOR: usize = 3;

/// Looks up every file of a plan (`files`) in what the backup at `backup` holds (`holdings`, brought up to date first:
/// [`Holdings::refresh`]). `way` says how each goes. `shares`: the drive can share bytes between files (NTFS, not
/// exFAT). On the current rayon pool, never on the window's thread.
pub fn look(
    backup: &Path,
    files: &[FileEntry],
    way: &(dyn Fn(usize) -> Way + Sync),
    holdings: &Holdings,
    shares: bool,
    stop: &AtomicBool,
) -> io::Result<News> {
    let ignores_case = cfg!(any(windows, target_os = "macos"));
    let key_of = |rel: &str| record::fold(rel, ignores_case);
    let plain = holdings.plain();
    let plain_index = Index::new(plain.iter().map(|(_, _, rel)| key_of(rel)));
    // Every line of every song zip, by the zip and the line in it.
    let zipped: Vec<(usize, usize)> = holdings
        .zips()
        .iter()
        .enumerate()
        .filter(|(_, z)| z.song.is_some())
        .flat_map(|(z, list)| (0..list.files.len()).map(move |l| (z, l)))
        .collect();
    let zip_index = Index::new(zipped.iter().map(|&(z, l)| key_of(&holdings.zips()[z].files[l].2)));
    let folders = Folders::new(backup);

    // Whether it's in a zip as it is now: in this song's, or any.
    let in_zip = |key: &str, f: &FileEntry, song: Option<u64>| {
        let found = zip_index.find(key, |n| {
            let (z, l) = zipped[n];
            let list = &holdings.zips()[z];
            let (size, time, inside) = &list.files[l];
            (song.is_none() || list.song == song)
                && *size == f.size
                && same_time(*time, f.modified)
                && key_of(inside) == key
        });
        found.is_some()
    };
    // Whether it's there as a plain file, as it is now.
    let is_plain = |key: &str, rel: &str, dest: &Path, f: &FileEntry| {
        match plain_index.find(key, |n| key_of(&plain[n].2) == key) {
            Some(n) => plain[n].0 == f.size && same_time(plain[n].1, f.modified) && folders.has_folders_of(rel),
            // Not in the record (a lost one): the file itself, from its folder's list.
            None => folders.as_listed(dest, f),
        }
    };
    let found: Vec<(State, bool)> = files
        .par_iter()
        .enumerate()
        .map(|(i, f)| {
            if stop.load(Ordering::Relaxed) {
                return (State::There, false);
            }
            let Some(dest) = place_on_backup(backup, &f.path) else { return (State::New, false) };
            let Some(rel) = record::rel_path(backup, &dest) else {
                let there = folders.as_listed(&dest, f);
                return (if there { State::There } else { State::New }, false);
            };
            let key = key_of(&rel);
            let (there, other) = match way(i) {
                Way::Zip(song) if in_zip(&key, f, Some(song)) => (true, false),
                // Asked of the record only: a folder's list is read for a file that should be there, not for each of
                // thousands that were never backed up.
                Way::Zip(_) => (
                    false,
                    plain_index.find(&key, |n| key_of(&plain[n].2) == key).is_some() && is_plain(&key, &rel, &dest, f),
                ),
                Way::Plain if is_plain(&key, &rel, &dest, f) => (true, false),
                Way::Plain => (false, in_zip(&key, f, None)),
            };
            (if there { State::There } else { State::New }, other)
        })
        .collect();
    let (mut states, other_way): (Vec<State>, Vec<bool>) = found.into_iter().unzip();
    if stop.load(Ordering::Relaxed) {
        return Err(stopped());
    }
    if shares {
        // Told by size and name: the bytes aren't read here, and a copy of a sample keeps its name.
        let like = |size: u64, name: &str| {
            let mut h = DefaultHasher::new();
            (size, case::key(name)).hash(&mut h);
            h.finish()
        };
        let sharing =
            |i: usize, state: State| state == State::New && files[i].size >= SHARE_FROM && way(i) == Way::Plain;
        if states.iter().enumerate().any(|(i, &s)| sharing(i, s)) {
            let mut seen: HashSet<u64> = plain
                .iter()
                .filter(|(size, _, _)| *size >= SHARE_FROM)
                .map(|(size, _, rel)| like(*size, rel.rsplit('/').next().unwrap_or(rel)))
                .collect();
            for (i, state) in states.iter_mut().enumerate() {
                if sharing(i, *state) {
                    let name = files[i].path.file_name().unwrap_or_default().to_string_lossy();
                    if !seen.insert(like(files[i].size, &name)) {
                        *state = State::Shared;
                    }
                }
            }
        }
    }
    Ok(News { states, other_way })
}

/// The bytes the backup keeps of each of these folders (a folder that's off, or on a drive that isn't plugged in): its
/// plain files, and those only its song zips have.
pub fn kept_of(backup: &Path, folders: &[&Path], holdings: &Holdings) -> Vec<u64> {
    let ignores_case = cfg!(any(windows, target_os = "macos"));
    let starts: Vec<Option<String>> = folders
        .iter()
        .map(|f| {
            let rel = record::rel_path(backup, &place_on_backup(backup, f)?)?;
            Some(format!("{}/", record::fold(&rel, ignores_case)))
        })
        .collect();
    let mut kept = vec![0u64; folders.len()];
    let mut add = |key: &str, size: u64| {
        let mut any = false;
        for (start, kept) in starts.iter().zip(&mut kept) {
            if start.as_ref().is_some_and(|s| key.starts_with(s.as_str())) {
                *kept = kept.saturating_add(size);
                any = true;
            }
        }
        any
    };
    let mut plain: HashSet<String> = HashSet::new();
    for (size, _, rel) in holdings.plain() {
        let key = record::fold(rel, ignores_case);
        if add(&key, *size) {
            plain.insert(key);
        }
    }
    for (size, _, inside) in holdings.zips().iter().flat_map(|z| &z.files) {
        let key = record::fold(inside, ignores_case);
        // Counted once, however many zips or folders have it.
        if !plain.contains(&key) && add(&key, *size) {
            plain.insert(key);
        }
    }
    kept
}

/// Whether a time on the backup's lists is this file's: the plan has it as the clock showed it, which an hour each
/// autumn is two times.
fn same_time(listed: i128, now: NaiveDateTime) -> bool {
    let close = |t: chrono::DateTime<Local>| {
        let nanos = i128::from(t.timestamp()) * 1_000_000_000 + i128::from(t.timestamp_subsec_nanos());
        (nanos - listed).abs() < SAVED_AGAIN
    };
    match Local.from_local_datetime(&now) {
        MappedLocalTime::Single(t) => close(t),
        MappedLocalTime::Ambiguous(a, b) => close(a) || close(b),
        MappedLocalTime::None => false,
    }
}

/// What's in some folders on the backup, each looked at once.
struct Folders<'a> {
    backup: &'a Path,
    /// Whether a folder (as a place on the backup) is there.
    there: Mutex<HashMap<String, bool>>,
    /// A folder's files by name (in small letters where that doesn't count): size and time.
    listed: Mutex<HashMap<PathBuf, Listing>>,
}

type Listing = std::sync::Arc<HashMap<String, (u64, NaiveDateTime)>>;

impl<'a> Folders<'a> {
    fn new(backup: &'a Path) -> Folders<'a> {
        Folders { backup, there: Mutex::default(), listed: Mutex::default() }
    }

    /// Whether the first folders of a place on the backup are there: someone who moves or deletes part of a backup by
    /// hand does it by its big folders.
    fn has_folders_of(&self, rel: &str) -> bool {
        let deep = rel.match_indices('/').map(|(at, _)| at).take(FOLDERS_LOOKED_FOR).last();
        let Some(folder) = deep.map(|at| &rel[..at]) else { return true };
        let known = lock(&self.there).get(folder).copied();
        known.unwrap_or_else(|| {
            let is = record::place(self.backup, folder).is_some_and(|p| p.is_dir());
            lock(&self.there).insert(folder.to_owned(), is);
            is
        })
    }

    /// Whether a file is there by its folder's list on the backup, as the copy tells it: the same size and time.
    fn as_listed(&self, dest: &Path, file: &FileEntry) -> bool {
        let (Some(folder), Some(name)) = (dest.parent(), dest.file_name()) else { return false };
        let known = lock(&self.listed).get(folder).cloned();
        let listing = known.unwrap_or_else(|| {
            let listing = Listing::new(list(folder));
            lock(&self.listed).insert(folder.to_path_buf(), listing.clone());
            listing
        });
        // Within a drive's clock steps.
        listing.get(&case::key(&name.to_string_lossy())).is_some_and(|(size, time)| {
            *size == file.size && (*time - file.modified).abs().to_std().is_ok_and(|d| d < Duration::from_secs(2))
        })
    }
}

fn list(folder: &Path) -> HashMap<String, (u64, NaiveDateTime)> {
    let Ok(entries) = fs::read_dir(folder) else { return HashMap::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(fs::Metadata::is_file)?;
            let time = chrono::DateTime::<Local>::from(meta.modified().ok()?).naive_local();
            Some((case::key(&e.file_name().to_string_lossy()), (meta.len(), time)))
        })
        .collect()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
