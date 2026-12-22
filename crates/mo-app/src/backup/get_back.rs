//! Getting a song back from the backup, as the page asks for it (BK-8): which of its saves the backup holds, newest
//! first ([`saves_on_backup`]), and one of them, with the samples it uses, into a new folder ([`get_back`]). The copying
//! and its checks are `mo_backup::get_back`'s; this knows the library: which saves are a song's, and what each uses.
//!
//! Both ask the backup drive, so never on the window's thread; and not while a backup runs or older versions are being
//! removed: one job on the drive at a time.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use chrono::{DateTime, Local, NaiveDateTime};
use mo_backup::get_back::{self as engine, At, CantGetBack, GotBack, Saved, Wanted};
use mo_backup::gone::Holdings;
use mo_backup::older::{self, Kept};
use mo_formats::case;
use mo_library::Library;
use mo_library::scan::daw_of;
use mo_library::songs::{Song, SongChoices, group_songs, song_folder};
use mo_space::folder_move::Drives;
use mo_space::size::size_text;
use mo_space::song::CompactSettings;

use super::{drive_label, sample_file, song_id, when_text};
use crate::song_panel::count_of;

/// A song, and its saves on the backup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnBackup {
    pub song: u64,
    pub title: String,
    /// "Bitwig Studio · 42 samples": what made it, and what its newest save uses.
    pub line: String,
    /// Newest first.
    pub saves: Vec<Saved>,
}

/// One line of the list of saves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveLine {
    /// "Night Drive_13".
    pub name: String,
    /// "today 02:14".
    pub when: String,
    pub size: String,
    /// It's from Older versions (the clock icon).
    pub older: bool,
    /// Where it was in your folders, and the file it's in on the backup: for a tooltip.
    pub was: String,
    pub on_backup: String,
}

impl OnBackup {
    pub fn lines(&self, now: NaiveDateTime) -> Vec<SaveLine> {
        self.saves
            .iter()
            .map(|s| SaveLine {
                name: s.was.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                when: when_text(DateTime::<Local>::from(mo_backup::record::time_of(s.time)).naive_local(), now),
                size: size_text(s.size),
                older: s.older,
                was: s.was.display().to_string(),
                on_backup: s.at.file().display().to_string(),
            })
            .collect()
    }

    /// The folder a save's new folder goes in when you haven't picked one: where the song's folder is (Bitwig keeps
    /// each project in a folder of its own, so beside that one). It may not be there any more.
    pub fn goes_in(&self, save: &Saved) -> PathBuf {
        let folder = save.was.parent().unwrap_or(Path::new("")).to_string_lossy();
        let name = save.was.file_stem().unwrap_or_default().to_string_lossy();
        let into = song_folder(&folder, &name);
        // A drive's top reads "K:" there, which on Windows is wherever that drive was last.
        PathBuf::from(if into.ends_with(':') { format!("{into}\\") } else { into })
    }

    /// Where a save goes when you haven't picked a folder: [`OnBackup::goes_in`], or the nearest folder over it that's
    /// still there (the song's folder may be why you want it back). None when not even its drive is there. Asks the
    /// drive.
    pub fn starts_in(&self, save: &Saved) -> Option<PathBuf> {
        self.goes_in(save).ancestors().find(|folder| folder.is_dir()).map(Path::to_path_buf)
    }
}

/// A song as the library has it: its saves, and how to tell another save is its.
struct Known {
    song: Song,
    /// Every save the library knows, by its path's key: whether it's this song's.
    saves: HashMap<String, bool>,
    /// The keys its saves go under.
    keys: HashSet<String>,
    choices: SongChoices,
}

fn key(path: &Path) -> String {
    case::key(&path.to_string_lossy())
}

impl Known {
    fn read(library: &Library, id: u64) -> Result<Known, String> {
        let saves = library.saves().map_err(|e| e.to_string())?;
        let choices = library.song_choices().map_err(|e| e.to_string())?;
        // Grouped as the plan groups them, so its ids are the same.
        let songs = group_songs(&saves, &choices, &CompactSettings::default().dates);
        let song = songs.into_iter().find(|s| song_id(s) == id).ok_or("That song isn't in the library any more")?;
        let mut known: HashMap<String, bool> = saves.iter().map(|v| (case::key(&v.path), false)).collect();
        let mut keys = HashSet::new();
        for v in song.saves().chain(&song.copies) {
            known.insert(case::key(&v.path), true);
            keys.insert(choices.key_of(&v.path, &v.folder, &v.daw, &v.name));
        }
        Ok(Known { song, saves: known, keys, choices })
    }

    /// Whether a save the backup has is this song's: as the library has it, or for one the library never met, by its
    /// folder and name, as the library would.
    fn is_its(&self, path: &Path) -> bool {
        if let Some(its) = self.saves.get(&key(path)) {
            return *its;
        }
        let text = path.to_string_lossy();
        let (Some(daw), Some(folder), Some(name)) = (daw_of(&text), path.parent(), path.file_stem()) else {
            return false;
        };
        self.keys.contains(&self.choices.key_of(&text, &folder.to_string_lossy(), daw, &name.to_string_lossy()))
    }

    /// The samples a save on the backup uses, by where they are in your folders. For a save the library read just as
    /// the backup has it, its own; for one saved over or deleted since, what any of the song's saves use, as nobody has
    /// read it.
    fn uses(&self, library: &Library, save: &Saved) -> Result<Vec<PathBuf>, String> {
        let all = || self.song.saves().chain(&self.song.copies);
        let same = |v: &&mo_library::Save| {
            // A FAT drive and a zip keep times in steps of two seconds.
            let secs = i64::try_from(save.time.div_euclid(1_000_000_000)).unwrap_or(i64::MAX);
            case::key(&v.path) == key(&save.was)
                && u64::try_from(v.size) == Ok(save.size)
                && v.mtime.abs_diff(secs) <= 2
        };
        let from: Vec<&mo_library::Save> = match all().find(same) {
            Some(v) => vec![v],
            None => all().collect(),
        };
        let ids: Vec<i64> = from.iter().map(|v| v.id).collect();
        let named = library.sample_paths_of(&ids).map_err(|e| e.to_string())?;
        let mut seen = HashSet::new();
        Ok(from
            .iter()
            .flat_map(|v| named.get(&v.id).into_iter().flatten().filter_map(|s| sample_file(s, &v.folder)))
            .filter(|p| seen.insert(mo_space::key(&p.to_string_lossy())))
            .collect())
    }
}

/// The song with this id ([`song_id`]) and every save of it the backup at `backup` holds: as plain files, in song zips
/// and in Older versions. `holdings` is kept between asks, so only what changed is read again; `older` is what the Older
/// versions card read, when it has.
pub fn saves_on_backup(
    library: &Library,
    backup: &Path,
    song: u64,
    holdings: &mut Holdings,
    older: Option<&Kept>,
    stop: &AtomicBool,
) -> Result<OnBackup, String> {
    let known = Known::read(library, song)?;
    let gone = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => not_plugged_in(backup),
        std::io::ErrorKind::Interrupted => "Stopped".to_owned(),
        _ => format!("Couldn't read the backup: {e}"),
    };
    if !backup.is_dir() {
        return Err(not_plugged_in(backup));
    }
    holdings.refresh(backup, stop).map_err(gone)?;
    let read;
    let older = match older {
        Some(k) => k,
        None => {
            read = older::read(backup, stop).map_err(gone)?;
            &read
        }
    };
    let saves = engine::saves_of(backup, song, &|p| known.is_its(p), holdings, older);
    let latest = &known.song.latest;
    let samples = library.sample_paths_of(&[latest.id]).map_err(|e| e.to_string())?;
    let samples = samples.get(&latest.id).map_or(0, Vec::len);
    let line =
        if samples == 0 { latest.daw.clone() } else { format!("{} · {}", latest.daw, count_of(samples, "sample")) };
    Ok(OnBackup { song, title: known.song.name.clone(), line, saves })
}

/// "J: isn't plugged in".
pub(super) fn not_plugged_in(backup: &Path) -> String {
    format!("{} isn't plugged in", drive_label(backup))
}

/// The new folder a song got back into `to` would be given now ("Night Drive (from backup)", numbered when that's
/// taken): for "GOES TO". Asks the drive.
pub fn new_folder(to: &Path, title: &str) -> PathBuf {
    engine::new_folder(to, title)
}

/// A save got back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Returned {
    pub back: GotBack,
    /// How many of the samples it uses the backup doesn't have.
    pub not_held: usize,
}

impl Returned {
    /// "Night Drive_13 is back, with 42 samples", and what couldn't come.
    pub fn line(&self) -> String {
        let name = self.back.save.file_stem().unwrap_or_default().to_string_lossy();
        let mut line = match self.back.samples {
            0 => format!("{name} is back"),
            n => format!("{name} is back, with {}", count_of(n, "sample")),
        };
        if self.not_held > 0 {
            line.push_str(&format!(" · {} not on the backup", count_of(self.not_held, "sample")));
        }
        if !self.back.lost.is_empty() {
            line.push_str(&format!(" · {} damaged on the backup", count_of(self.back.lost.len(), "sample")));
        }
        match self.back.unsure.len() {
            0 => {}
            1 => line.push_str(" · 1 file isn't as it was backed up: check it"),
            n => line.push_str(&format!(" · {} aren't as they were backed up: check them", count_of(n, "file"))),
        }
        line
    }
}

/// Copies one save of a song ([`saves_on_backup`]), with the samples it uses that the backup holds, into a new folder
/// in `to`. Never over anything: see [`mo_backup::get_back::get_back`]. `data` is the app's own folder, `tell` hears
/// the bytes done and to do. An error is a line for the page.
#[allow(clippy::too_many_arguments)]
pub fn get_back(
    library: &Library,
    backup: &Path,
    song: &OnBackup,
    save: &Saved,
    to: &Path,
    data: &Path,
    holdings: &mut Holdings,
    drives: &dyn Drives,
    tell: &dyn Fn(u64, u64),
    stop: &AtomicBool,
) -> Result<Returned, String> {
    let known = Known::read(library, song.song)?;
    let uses = known.uses(library, save)?;
    if !backup.is_dir() {
        return Err(not_plugged_in(backup));
    }
    holdings.refresh(backup, stop).map_err(|e| cant_line(&CantGetBack::from(e), backup, to))?;
    let at = engine::find_files(backup, song.song, &uses, holdings);
    let not_held = at.iter().filter(|a| a.is_none()).count();
    let files: Vec<(PathBuf, At, u64, i128)> =
        uses.into_iter().zip(at).filter_map(|(was, at)| at.map(|(at, size, time)| (was, at, size, time))).collect();
    let wanted = Wanted { title: &song.title, save, files: &files, to };
    let ended = engine::get_back(wanted, backup, data, drives.free(to), tell, stop);
    match ended {
        Ok(back) => {
            let done = Returned { back, not_held };
            crate::log::info("Backup", &format!("{} ({})", done.line(), done.back.folder.display()));
            for lost in done.back.lost.iter().take(super::LOGGED) {
                crate::log::warning("Backup", &format!("Damaged on the backup: {}", lost.display()));
            }
            for file in done.back.unsure.iter().take(super::LOGGED) {
                let line = format!("Got back, but it isn't as the backup's list has it: {}", file.display());
                crate::log::warning("Backup", &line);
            }
            Ok(done)
        }
        Err(e) => {
            let line = cant_line(&e, backup, to);
            if !matches!(e, CantGetBack::Stopped) {
                crate::log::warning("Backup", &format!("{} didn't come back: {line}", song.title));
            }
            Err(line)
        }
    }
}

/// Why nothing came back, in a line.
fn cant_line(why: &CantGetBack, backup: &Path, to: &Path) -> String {
    match why {
        CantGetBack::NoFolder => "That folder isn't there".to_owned(),
        CantGetBack::InsideBackup => "Pick a folder outside the backup".to_owned(),
        CantGetBack::NoRoom { short } => {
            format!("Not enough room on {} · {} short", drive_label(to), size_text(*short))
        }
        CantGetBack::BackupGone => not_plugged_in(backup),
        CantGetBack::SaveDamaged => "That save is damaged on the backup. Try another".to_owned(),
        CantGetBack::Stopped => "Stopped".to_owned(),
        CantGetBack::Failed(e) => format!("Couldn't get it back: {e}"),
    }
}
