//! Getting a song back from the backup, as the page asks for it (BK-8): which of its saves the backup holds, newest
//! first ([`saves_on_backup`]), and one of them, with the samples it uses, into a new folder ([`get_back`]). The copying
//! and its checks are `mo_backup::get_back`'s; this knows the library: which saves are a song's, and what each uses. Of
//! a song the library doesn't have (any more), the backup's own files tell ([`Lost`]).
//!
//! Both ask the backup drive, so never on the window's thread; and not while a backup runs or older versions are being
//! removed: one job on the drive at a time.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use chrono::{DateTime, Local, NaiveDateTime};
use mo_backup::get_back::{self as engine, At, CantGetBack, GotBack, Saved, Wanted};
use mo_backup::gone::Holdings;
use mo_backup::older::{self, Kept};
use mo_backup::pack::ZipList;
use mo_formats::{ableton, bitwig, fl, studio_one};
use mo_library::Library;
use mo_library::scan::daw_of;
use mo_library::songs::{Song, group_songs, song_folder};
use mo_space::folder_move::Drives;
use mo_space::size::size_text;
use mo_space::song::CompactSettings;

use super::{There, Whose, drive_label, sample_file, when_text};
use crate::plugins::folder_fixes::{drive_root, drive_there};
use crate::song_panel::count_of;

/// A song only the backup has, for when the library doesn't have it any more: a library made anew, or a save it was
/// told to forget. From the song list ([`super::HeldSong`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lost {
    /// The library's key for it, by which its saves are told.
    pub key: String,
    pub title: String,
}

/// A song, and its saves on the backup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnBackup {
    pub song: u64,
    pub title: String,
    /// "Bitwig Studio · 42 samples": what made it, and what its newest save uses.
    pub line: String,
    /// Newest first.
    pub saves: Vec<Saved>,
    /// It's only known by what the backup has of it: the library doesn't have it.
    pub lost: Option<Lost>,
    /// The folders your songs are in, the likeliest for this one first: where it can go when its own isn't there.
    pub homes: Vec<PathBuf>,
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
    /// still there (the song's folder may be why you want it back). With no more than its drive left, or not even that
    /// (it died, or it isn't plugged in), a folder your songs are in: a drive with nothing of it on it may be another
    /// one with its letter. None when there's none of those either. Asks the drives.
    pub fn starts_in(&self, save: &Saved) -> Option<PathBuf> {
        let own = self.goes_in(save);
        // The drive first: with a network place that's off, each folder asked for could take its own while.
        let left = if drive_there(&own) { own.ancestors().find(|folder| folder.is_dir()) } else { None };
        // Away from Windows, a folder over its drive's (`/mnt`) is there without the drive.
        let some_of_it = |left: &Path| drive_root(&own).is_some_and(|top| left.starts_with(&top) && left != top);
        if let Some(left) = left.filter(|&left| left == own || some_of_it(left)) {
            return Some(left.to_path_buf());
        }
        self.homes.iter().map(PathBuf::as_path).find(|home| home.is_dir()).or(left).map(Path::to_path_buf)
    }
}

/// A song as the library has it, or as the backup does, and how to tell another save is its.
struct Known {
    whose: Whose,
    which: Which,
    /// The folders the library looks in, and how many saves of each DAW are in each.
    homes: Vec<(PathBuf, HashMap<String, usize>)>,
}

enum Which {
    /// The library's, and its place in `whose`.
    Song(usize, Box<Song>),
    Lost(Lost),
}

fn key(path: &Path) -> String {
    mo_space::key(&path.to_string_lossy())
}

impl Known {
    fn read(library: &Library, id: u64, lost: Option<&Lost>) -> Result<Known, String> {
        let saves = library.saves().map_err(|e| e.to_string())?;
        let choices = library.song_choices().map_err(|e| e.to_string())?;
        // Grouped as the plan groups them, so its ids are the same.
        let songs = group_songs(&saves, &choices, &CompactSettings::default().dates);
        let whose = Whose::new(&songs, choices);
        // One the library didn't have can have been read again since, under an id of its own; and a library made anew
        // since the list was made numbers its songs afresh, so the id alone could be another song's.
        let at = match lost {
            Some(l) => whose.with_key(&l.key).or_else(|| whose.at(id).filter(|&n| whose.name(n) == l.title)),
            None => whose.at(id),
        };
        let song = at.and_then(|n| Some(Which::Song(n, Box::new(songs.into_iter().nth(n)?))));
        let which = match (song, lost) {
            (Some(song), _) => song,
            (None, Some(lost)) => Which::Lost(lost.clone()),
            (None, None) => return Err("That song isn't in the library any more".to_owned()),
        };
        let roots = library.roots().map_err(|e| e.to_string())?;
        let mut homes: Vec<(PathBuf, HashMap<String, usize>)> =
            roots.into_iter().map(|root| (PathBuf::from(root), HashMap::new())).collect();
        for v in &saves {
            for (_, of) in homes.iter_mut().filter(|(root, _)| Path::new(&v.path).starts_with(root)) {
                *of.entry(v.daw.clone()).or_default() += 1;
            }
        }
        Ok(Known { whose, which, homes })
    }

    /// [`OnBackup::homes`] for a song made in this DAW: where most like it are first.
    fn homes(mut self, daw: &str, backup: &Path) -> Vec<PathBuf> {
        self.homes.retain(|(root, _)| !root.starts_with(backup));
        let like_it = |of: &HashMap<String, usize>| (of.get(daw).copied().unwrap_or(0), of.values().sum::<usize>());
        self.homes.sort_by_cached_key(|(_, of)| std::cmp::Reverse(like_it(of)));
        self.homes.into_iter().map(|(root, _)| root).collect()
    }

    /// Whether a save the backup has is this song's: as the library has it, or for one the library never met, by its
    /// folder and name, as the library would. `None` when the library has no song it could be of: then the zip it's in
    /// may tell.
    fn is_its(&self, path: &Path) -> Option<bool> {
        match &self.which {
            Which::Song(n, _) => self.whose.of(path).map(|of| of == *n),
            Which::Lost(lost) => {
                Some(self.whose.of(path).is_none() && self.whose.key(path).as_ref() == Some(&lost.key))
            }
        }
    }

    /// Whether a song zip on the backup is this song's.
    fn its_zip(&self, zip: &ZipList) -> bool {
        matches!(&self.which, Which::Song(n, _) if self.whose.of_zip(zip) == Some(*n))
    }

    /// The samples a save on the backup uses, by where they are in your folders; `None` when the save can't be read for
    /// them. For a save the library read just as the backup has it, its own; for one saved over or deleted since, what
    /// any of the song's saves use, as nobody has read it. One of a song the library doesn't have is read here.
    fn uses(&self, library: &Library, save: &Saved) -> Result<Option<Vec<PathBuf>>, String> {
        let song = match &self.which {
            Which::Song(_, song) => song,
            Which::Lost(_) => return Ok(samples_in(save)),
        };
        let all = || song.saves().chain(&song.copies);
        let same = |v: &&mo_library::Save| {
            // A FAT drive and a zip keep times in steps of two seconds.
            let secs = i64::try_from(save.time.div_euclid(1_000_000_000)).unwrap_or(i64::MAX);
            mo_space::key(&v.path) == key(&save.was)
                && u64::try_from(v.size) == Ok(save.size)
                && v.mtime.abs_diff(secs) <= 2
        };
        let from: Vec<&mo_library::Save> = match all().find(same) {
            Some(v) => vec![v],
            None => all().collect(),
        };
        let ids: Vec<i64> = from.iter().map(|v| v.id).collect();
        let named = library.sample_paths_of(&ids).map_err(|e| e.to_string())?;
        Ok(Some(once(
            from.iter().flat_map(|v| named.get(&v.id).into_iter().flatten().filter_map(|s| sample_file(s, &v.folder))),
        )))
    }
}

/// Each of these files once.
fn once(files: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    files.filter(|p| seen.insert(mo_space::key(&p.to_string_lossy()))).collect()
}

/// The samples a save on the backup names, read from the save itself there, as though it were where it was in your
/// folders. `None` for one that can't be read.
fn samples_in(save: &Saved) -> Option<Vec<PathBuf>> {
    let raw = engine::bytes_of(&save.at, save.size).ok()?;
    let was = save.was.as_path();
    // A damaged save must never stop the app: a reader that trips over it is caught here, as a scan does.
    let read = mo_catch::catch(AssertUnwindSafe(|| match daw_of(&was.to_string_lossy())? {
        "FL Studio" => raw.starts_with(b"FLhd").then(|| fl::read_from(&raw, was)),
        "Bitwig Studio" => bitwig::is_bitwig(&raw).then(|| bitwig::reader::read_from(&raw, was)),
        ableton::DAW => Some(ableton::LiveSet::open(&raw).ok()?.in_folder(was.parent()).info()),
        _ => Some(studio_one::Song::open(&raw).ok()?.info()),
    }));
    let info = read.ok()??.dedupe();
    let folder = was.parent()?.to_string_lossy();
    Some(once(info.samples.iter().filter_map(|s| sample_file(s, &folder))))
}

/// The song with this id ([`super::song_id`]) and every save of it the backup at `backup` holds: as plain files, in song
/// zips and in Older versions. `lost` is what the song list knows of one that's only on the backup, for when the library
/// doesn't have it. `holdings` is kept between asks, so only what changed is read again; `older` is what the Older
/// versions card read, when it has.
pub fn saves_on_backup(
    library: &Library,
    backup: &Path,
    song: u64,
    lost: Option<&Lost>,
    holdings: &mut Holdings,
    older: Option<&Kept>,
    stop: &AtomicBool,
) -> Result<OnBackup, String> {
    let known = Known::read(library, song, lost)?;
    let gone = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => There::why_not(backup),
        std::io::ErrorKind::Interrupted => "Stopped".to_owned(),
        _ => format!("Couldn't read the backup: {e}"),
    };
    if let Some(why) = There::of(backup).line(backup) {
        return Err(why);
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
    let saves = engine::saves_of(backup, &|p| known.is_its(p), &|z| known.its_zip(z), holdings, older);
    let (title, daw, samples, lost) = match &known.which {
        Which::Song(_, of) => {
            let samples = library.sample_paths_of(&[of.latest.id]).map_err(|e| e.to_string())?;
            let samples = samples.get(&of.latest.id).map_or(0, Vec::len);
            (of.name.clone(), of.latest.daw.clone(), samples, None)
        }
        Which::Lost(lost) => {
            let newest = saves.first();
            let daw = newest.and_then(|s| daw_of(&s.was.to_string_lossy())).unwrap_or_default();
            let samples = newest.and_then(samples_in).map_or(0, |s| s.len());
            (lost.title.clone(), daw.to_owned(), samples, Some(lost.clone()))
        }
    };
    let line = if samples == 0 { daw.clone() } else { format!("{daw} · {}", count_of(samples, "sample")) };
    let homes = known.homes(&daw, backup);
    Ok(OnBackup { song, title, line, saves, lost, homes })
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
    /// The save couldn't be read for the samples it uses, so none came with it.
    pub unread: bool,
}

impl Returned {
    /// "Night Drive_13 is back, with 42 samples", and what couldn't come.
    pub fn line(&self) -> String {
        let name = self.back.save.file_stem().unwrap_or_default().to_string_lossy();
        let mut line = match self.back.samples {
            0 => format!("{name} is back"),
            n => format!("{name} is back, with {}", count_of(n, "sample")),
        };
        if self.unread {
            line.push_str(" · couldn't read which samples it uses");
        }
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
    // Asked first: a song the library doesn't have is read from there.
    if let Some(why) = There::of(backup).line(backup) {
        return Err(why);
    }
    let known = Known::read(library, song.song, song.lost.as_ref())?;
    let uses = known.uses(library, save)?;
    let unread = uses.is_none();
    let uses = uses.unwrap_or_default();
    holdings.refresh(backup, stop).map_err(|e| cant_line(&CantGetBack::from(e), backup, to))?;
    let at = engine::find_files(backup, song.song, &uses, holdings);
    let not_held = at.iter().filter(|a| a.is_none()).count();
    let files: Vec<(PathBuf, At, u64, i128)> =
        uses.into_iter().zip(at).filter_map(|(was, at)| at.map(|(at, size, time)| (was, at, size, time))).collect();
    let wanted = Wanted { title: &song.title, save, files: &files, to };
    let ended = engine::get_back(wanted, backup, data, drives.free(to), tell, stop);
    match ended {
        Ok(back) => {
            let done = Returned { back, not_held, unread };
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

/// Why nothing came back, in a line. Can ask the drive.
fn cant_line(why: &CantGetBack, backup: &Path, to: &Path) -> String {
    match why {
        CantGetBack::NoFolder => "That folder isn't there".to_owned(),
        CantGetBack::InsideBackup => "Pick a folder outside the backup".to_owned(),
        CantGetBack::NoRoom { short } => {
            format!("Not enough room on {} · {} short", drive_label(to), size_text(*short))
        }
        CantGetBack::BackupGone => There::why_not(backup),
        CantGetBack::SaveDamaged => "That save is damaged on the backup. Try another".to_owned(),
        CantGetBack::Stopped => "Stopped".to_owned(),
        CantGetBack::Failed(e) => format!("Couldn't get it back: {e}"),
    }
}
