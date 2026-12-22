//! The songs the backup holds that aren't among those that go: deleted, on a drive that isn't there (or died), or in a
//! folder that's off or was taken off the list. They're on the song list too, with why, as the day one is gone from your
//! folders is the day you look for it here (the 22 Dec review's FIXES2#0: such a song had no line, so nothing led to
//! getting it back).
//!
//! Told from the backup's own lists, each save given to the song the library has for it ([`Whose`]). One the library
//! knows nothing of (it was made anew, or the PC is new) goes with those of the same name in the same folder, as the
//! library would group them.
//!
//! They stand on the list only because the backup has them: they have no tick, count as nothing that goes, and nothing
//! offers to remove them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{Local, NaiveDateTime, TimeZone};
use mo_backup::gone::{Holdings, Places, Whereabouts};
use mo_backup::outside::Nearest;
use mo_backup::pack::{Line, ZipList};
use mo_backup::plan::{from_backup, place_on_backup};
use mo_formats::case;
use mo_library::scan::daw_of;
use mo_library::songs::{Song, SongChoices, made_for_tests, split};
use rayon::prelude::*;

use super::{Prepared, song_id};
use crate::backup_gone::daw_made;
use crate::plugins::folder_fixes::drive_root;

/// Why a song on the backup isn't among those that go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotGoing {
    /// Its saves are gone from your folders.
    Gone,
    /// They're on a drive (or in a folder on the list) that isn't there now, so it can't be told.
    Away,
    /// They aren't where they were, as far as can be told: the folder there is a link, or can't be looked in.
    Unsure,
    /// They aren't where they were, but a save of the same name, as new or newer, is in another folder of yours: it was
    /// moved, and saved over since (LAST1#0 of the 22 Dec review: a song you still have was said to be gone, for good).
    Moved,
    /// They're where they were, in a folder that's off or not on the list.
    FolderOff,
}

impl NotGoing {
    /// What its line says in the place of a tick.
    pub fn words(self) -> &'static str {
        match self {
            NotGoing::Gone => "Only on backup",
            NotGoing::Away => "Not plugged in",
            NotGoing::Unsure => "Not found",
            NotGoing::Moved => "Moved since",
            NotGoing::FolderOff => "Folder off",
        }
    }

    /// What that means: a tooltip.
    pub fn tip(self) -> &'static str {
        match self {
            NotGoing::Gone => "It's gone from your folders, but the backup keeps it. Click to get it back",
            NotGoing::Away => "Its folder isn't plugged in, but the backup keeps it. Click to get it back",
            NotGoing::Unsure => {
                "It isn't where it was, or can't be looked at, but the backup keeps it. Click to get it back"
            }
            NotGoing::Moved => {
                "Its name is in another of your folders now. These are the saves from its old folder: click to see them"
            }
            NotGoing::FolderOff => {
                "Its folder is off or not on the list, but the backup keeps it. Click to see its saves"
            }
        }
    }
}

/// A song the backup holds that isn't among those that go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldSong {
    /// Its own ([`song_id`]), or for one the library doesn't have, one made from `key`, which no song of the library's
    /// can have.
    pub id: u64,
    pub title: String,
    /// The library's key for it, by which its saves are found when the library doesn't have it.
    pub key: String,
    /// When the newest of its saves on the backup was written.
    pub newest: Option<NaiveDateTime>,
    pub why: NotGoing,
}

/// Which of the library's songs a save is of, by where it is or was.
#[derive(Clone, Debug, Default)]
pub(crate) struct Whose {
    /// Each song's id, name and key.
    songs: Vec<(u64, String, String)>,
    /// A song by its id; by each of its saves' paths (as [`mo_space::key`] writes them, however the library and the
    /// backup do); and by the keys its saves go under.
    ids: HashMap<u64, usize>,
    paths: HashMap<String, usize>,
    keys: HashMap<String, usize>,
    /// The size and time (in seconds) of each of its saves.
    stamps: HashMap<(u64, i64), usize>,
    choices: SongChoices,
}

/// How far apart a file's time and that of its copy can be: a FAT drive and a zip keep times in steps of two seconds.
const STEP: i64 = 2;

impl Whose {
    /// From the library's songs, as the plan groups them.
    pub fn new(songs: &[Song], choices: SongChoices) -> Whose {
        let mut whose = Whose { choices, ..Whose::default() };
        for (n, song) in songs.iter().enumerate() {
            let id = song_id(song);
            whose.songs.push((id, song.name.clone(), song.key.clone()));
            whose.ids.insert(id, n);
            // A copy of a save taken out of its song goes with it, though its own name says the song it was in: the
            // song that bears a key has it.
            whose.keys.insert(song.key.clone(), n);
        }
        for (n, song) in songs.iter().enumerate() {
            for v in song.saves().chain(&song.copies) {
                whose.paths.insert(mo_space::key(&v.path), n);
                whose.keys.entry(whose.choices.key_of(&v.path, &v.folder, &v.daw, &v.name)).or_insert(n);
                if let Ok(size) = u64::try_from(v.size) {
                    whose.stamps.entry((size, v.mtime)).or_insert(n);
                }
            }
        }
        whose
    }

    /// The place of the song with this id.
    pub fn at(&self, id: u64) -> Option<usize> {
        self.ids.get(&id).copied()
    }

    /// The name of the song at this place.
    pub fn name(&self, n: usize) -> &str {
        self.songs.get(n).map_or("", |(_, name, _)| name)
    }

    /// The place of the song with this key.
    pub fn with_key(&self, key: &str) -> Option<usize> {
        self.keys.get(key).copied()
    }

    /// The key the library would give a save it never met, by its folder and name; `None` for a file that's no save.
    pub fn key(&self, was: &Path) -> Option<String> {
        let text = was.to_string_lossy();
        let (daw, folder, name) = (daw_of(&text)?, was.parent()?, was.file_stem()?);
        Some(self.choices.key_of(&text, &folder.to_string_lossy(), daw, &name.to_string_lossy()))
    }

    /// The song a save is of: as the library has it, or for one the library never met, by its folder and name.
    pub fn of(&self, was: &Path) -> Option<usize> {
        let known = self.paths.get(&mo_space::key(&was.to_string_lossy()));
        known.or_else(|| self.keys.get(&self.key(was)?)).copied()
    }

    /// The song a zip on the backup is of: the one it names, as long as one of the saves in it bears that out (by where
    /// it was, or for one renamed or moved since, by its size and time). A library made anew numbers its songs afresh,
    /// so a zip can name another song by accident.
    pub fn of_zip(&self, zip: &ZipList) -> Option<usize> {
        let named = self.at(zip.song?)?;
        let is_its = |(size, time, inside): &Line| {
            daw_of(inside).is_some()
                && (from_backup(inside).and_then(|was| self.of(&was)) == Some(named)
                    || near(*time).any(|t| self.stamps.get(&(*size, t)) == Some(&named)))
        };
        zip.files.iter().any(is_its).then_some(named)
    }
}

/// The seconds a file's time on the backup's lists (in nanoseconds) can be in your folders.
fn near(time: i128) -> impl Iterator<Item = i64> {
    let secs = i64::try_from(time.div_euclid(1_000_000_000)).unwrap_or(i64::MAX - STEP);
    secs - STEP..=secs + STEP
}

/// A time on the backup's lists as the clock here showed it.
pub(super) fn local(time: i128) -> Option<NaiveDateTime> {
    let secs = i64::try_from(time.div_euclid(1_000_000_000)).ok()?;
    Local.timestamp_opt(secs, 0).earliest().map(|t| t.naive_local())
}

/// A save's own name and its folder's, by one of which it's known again after a move or a rename.
fn names_of(save: &Path) -> impl Iterator<Item = String> {
    let folder = save.parent().map(|f| mo_space::key(&f.to_string_lossy()));
    std::iter::once(file_name(save)).chain(folder)
}

fn file_name(save: &Path) -> String {
    case::key(&save.file_name().unwrap_or_default().to_string_lossy())
}

/// The id of a song the library doesn't have: from its key, past any number the library gives.
fn lost_id(key: &str) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish() | 1 << 63
}

/// A song's saves on the backup, while they're brought together.
struct Group {
    title: Option<String>,
    key: String,
    saves: Vec<OneSave>,
}

/// One of them.
struct OneSave {
    time: i128,
    size: u64,
    was: PathBuf,
    zipped: bool,
}

/// The songs `holdings` has saves of that aren't among the plan's ([`Prepared::picks`]), A to Z. Not one that's only
/// there under another name or in another folder (every save of it is among your files still, by its size and time and
/// one of those), nor the autosaves your DAWs clear away themselves, nor one whose copies the backup at `backup` lists
/// but doesn't have any more. Asks the system where their saves are now, so never on the window's thread; on the current
/// rayon pool.
pub(super) fn held_songs(prepared: &Prepared, backup: &Path, holdings: &Holdings, stop: &AtomicBool) -> Vec<HeldSong> {
    let whose = &*prepared.whose;
    let picks: HashSet<u64> = prepared.picks.iter().map(|p| p.id).collect();
    let mut zips: HashMap<&Path, Option<usize>> = HashMap::new();
    let mut groups: BTreeMap<u64, Group> = BTreeMap::new();
    for save in holdings.saves() {
        let name = save.was.file_stem().unwrap_or_default().to_string_lossy();
        if daw_made(&save.was) || made_for_tests(&name) {
            continue;
        }
        let its = whose
            .of(&save.was)
            .or_else(|| save.zip.and_then(|z| *zips.entry(z.zip.as_path()).or_insert_with(|| whose.of_zip(z))));
        let (id, title, key) = match its {
            Some(n) => {
                let (id, title, key) = &whose.songs[n];
                (*id, Some(title), key.clone())
            }
            None => {
                let Some(key) = whose.key(&save.was) else { continue };
                (lost_id(&key), None, key)
            }
        };
        if picks.contains(&id) {
            continue;
        }
        let group = groups.entry(id).or_insert_with(|| Group { title: title.cloned(), key, saves: Vec::new() });
        group.saves.push(OneSave { time: save.time, size: save.size, was: save.was, zipped: save.zip.is_some() });
    }
    if groups.is_empty() || stop.load(Ordering::Relaxed) {
        return Vec::new();
    }

    // Every save in your folders now, whether it goes or not: by where it is, and by its size and time.
    let left_out = prepared.plan.left_out.iter().map(|s| &s.file);
    let mut here: HashSet<String> = HashSet::new();
    let mut stamps: HashSet<(u64, i64, String)> = HashSet::new();
    // And the newest of each file name.
    let mut names: HashMap<String, i64> = HashMap::new();
    for f in prepared.plan.copy.iter().chain(left_out) {
        let path = f.path.to_string_lossy();
        if daw_of(&path).is_some() {
            here.insert(mo_space::key(&path));
            if let Some(saved) = Local.from_local_datetime(&f.modified).earliest() {
                let saved = saved.timestamp();
                stamps.extend(names_of(&f.path).map(|name| (f.size, saved, name)));
                let newest = names.entry(file_name(&f.path)).or_insert(saved);
                *newest = saved.max(*newest);
            }
        }
    }
    // One that was moved or renamed, not both: of two songs saved in the same moment, as big as each other, neither may
    // hide that the other is gone.
    let moved = |s: &OneSave| near(s.time).any(|t| names_of(&s.was).any(|name| stamps.contains(&(s.size, t, name))));
    // Of a folder on the list that isn't there, nothing can be told while nothing else of yours is on its drive: another
    // drive may have its letter now.
    let off = prepared.off.iter().filter(|f| !f.is_dir());
    let missing: Vec<&Path> = prepared.missing.iter().chain(off).map(PathBuf::as_path).collect();
    let drive = |p: &Path| drive_root(p).map(|top| mo_space::key(&top.to_string_lossy()));
    let drives: HashSet<Option<String>> = match missing.is_empty() {
        true => HashSet::new(),
        false => prepared.plan.copy.iter().map(|f| drive(&f.path)).collect(),
    };
    let missing = Nearest::new(missing);
    let cant_tell = |was: &Path| missing.of(was).is_some() && !drives.contains(&drive(was));
    let places = Places::default();
    let groups: Vec<(u64, Group)> = groups.into_iter().collect();
    let mut held: Vec<HeldSong> = groups
        .into_par_iter()
        .filter_map(|(id, mut group)| {
            let is_here = |was: &Path| here.contains(&mo_space::key(&was.to_string_lossy()));
            if stop.load(Ordering::Relaxed)
                // In your folders, but the library hasn't read it yet.
                || group.saves.iter().any(|s| is_here(&s.was))
                || group.saves.iter().all(moved)
            {
                return None;
            }
            group.saves.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.was.cmp(&b.was)));
            // Never one that can't be got back: the backup's list is only its word for a plain file.
            let is_kept = |s: &&OneSave| s.zipped || place_on_backup(backup, &s.was).is_some_and(|at| at.is_file());
            let newest = group.saves.iter().find(is_kept)?;
            let mut why = NotGoing::Gone;
            for OneSave { was, .. } in &group.saves {
                let at = if cant_tell(was) { Whereabouts::Unsure } else { places.of(was) };
                match at {
                    Whereabouts::There => {
                        why = NotGoing::FolderOff;
                        break;
                    }
                    Whereabouts::Unsure if cant_tell(was) || !places.has_drive(was) => why = NotGoing::Away,
                    Whereabouts::Unsure if why == NotGoing::Gone => why = NotGoing::Unsure,
                    Whereabouts::Unsure | Whereabouts::Gone => {}
                }
            }
            let newer = |s: &OneSave| {
                names.get(&file_name(&s.was)).is_some_and(|&newest| near(s.time).next().is_some_and(|t| newest >= t))
            };
            if why != NotGoing::FolderOff && group.saves.iter().any(newer) {
                why = NotGoing::Moved;
            }
            let named = || split(&newest.was.file_stem().unwrap_or_default().to_string_lossy()).0;
            Some(HeldSong {
                id,
                title: group.title.unwrap_or_else(named),
                key: group.key,
                newest: local(newest.time),
                why,
            })
        })
        .collect();
    held.sort_by(|a, b| case::key(&a.title).cmp(&case::key(&b.title)).then(a.id.cmp(&b.id)));
    held
}
