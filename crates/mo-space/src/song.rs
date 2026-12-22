//! A song's room on disk, and what could go to free some without losing any music: the C# app's `SongSpace` (the song
//! panel's Space tab, Compact and Thin older saves).
//!
//! Nothing here removes anything: [`measure`] only lists. What you pick from the list goes through
//! [`crate::clean`], which checks every line again and only ever sends things to the Recycle Bin.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use chrono::{NaiveDateTime, TimeDelta};
use mo_formats::case;
use mo_formats::dates::RealDates;
use mo_formats::paths::{extension, file_name, stem};
use mo_formats::textscan::is_audio_path;
use mo_library::scan::{daw_of, is_autosave_file, is_inside, is_project_file};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::key;
use crate::prints::Prints;
use crate::size::{self, FileEntry, Stopped, Walked, add, total};

/// What a song's space can be freed from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompactKind {
    /// A save that's byte for byte the same as another save in the same folder.
    SameSave,
    /// A DAW's own autosave copy, older than the newest few.
    Backup,
    /// Files the DAW makes again by itself when the song opens (Studio One's Cache folder).
    Cache,
    /// Audio in the song's folder that no save seems to use: never ticked for you; you listen and pick each one.
    UnusedAudio,
    /// A save from the middle of a sitting: one of a burst of saves made close together. Only picked by hand: the
    /// first save, your newest and the last save of each sitting always stay.
    ThinnedSave,
}

/// Something in a song's folder that could go: one file, or (for a cache) one folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactItem {
    pub kind: CompactKind,
    pub path: String,
    pub bytes: u64,
    /// When the save or autosave was written (local time).
    pub modified: Option<NaiveDateTime>,
    /// For a save that's a copy: the save that stays in its place.
    pub same_as: Option<String>,
}

impl CompactItem {
    /// Removable without losing anything. Unused audio might be music (an old bounce), so it's only ever picked by
    /// hand.
    pub fn can_remove(&self) -> bool {
        self.kind != CompactKind::UnusedAudio
    }

    /// Whether the list ticks it for you: copies, old autosaves and caches. Thinned saves and unused audio wait for you
    /// to pick them.
    pub fn ticked_at_first(&self) -> bool {
        matches!(self.kind, CompactKind::SameSave | CompactKind::Backup | CompactKind::Cache)
    }

    /// The line's note, as the C# app writes it.
    pub fn note(&self) -> String {
        match self.kind {
            CompactKind::SameSave => format!("Same as {}", file_name(self.same_as.as_deref().unwrap_or_default())),
            CompactKind::ThinnedSave => {
                format!("Saved {}", self.modified.map(|m| m.format("%-d %b %Y %H:%M").to_string()).unwrap_or_default())
            }
            CompactKind::Backup => {
                format!(
                    "Autosave from {}",
                    self.modified.map(|m| m.format("%-d %b %Y").to_string()).unwrap_or_default()
                )
            }
            CompactKind::Cache => "Studio One makes these again when the song opens".to_owned(),
            CompactKind::UnusedAudio => file_name(&self.path).to_owned(),
        }
    }
}

/// Where a song's space goes, and what could be freed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SongSpaceReport {
    /// Everything below added up.
    pub bytes: u64,
    /// Whether the song has its folder to itself (then everything in it counts as the song's).
    pub own_folder: bool,
    /// The folder of the newest save.
    pub folder: String,
    pub saves: u64,
    pub backups: u64,
    pub caches: u64,
    pub audio: u64,
    pub other: u64,
    pub items: Vec<CompactItem>,
}

impl SongSpaceReport {
    /// What Compact frees: copies, old autosaves and caches (thinning and unused audio are extra, picked by hand).
    pub fn freeable(&self) -> u64 {
        total(self.items.iter().filter(|i| i.can_remove() && i.kind != CompactKind::ThinnedSave).map(|i| i.bytes))
    }

    /// What thinning older saves could free on top, if you pick it.
    pub fn thinnable(&self) -> u64 {
        total(self.items.iter().filter(|i| i.kind == CompactKind::ThinnedSave).map(|i| i.bytes))
    }
}

/// One save of the song, as the library lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongSave {
    pub path: String,
    /// The size the library has; the file's own size is used when it's there.
    pub size: u64,
    /// When it was written (local time).
    pub modified: NaiveDateTime,
}

/// How many of the newest autosaves stay.
pub const DEFAULT_KEEP_BACKUPS: usize = 5;

/// How long without a save ends a sitting. Measured on Solomon's FL Studio saves (26 Oct 2026): half the gaps between a
/// song's saves are under 3 hours, then hardly any fall between 3 and 6 hours, so 3 hours parts one sitting from the
/// next.
pub const DEFAULT_SITTING_HOURS: u32 = 3;

/// Two of a song's saves written less than this many seconds apart are taken as written by a copy, not by you:
/// copying the song's folder writes every save at once and gives each the copy's time (as does fixing several saves at
/// once). Their times can't say which sitting they were saved in, so thinning leaves them be. Two saves you really made
/// that close together are only left be too, never offered wrongly.
pub const COPY_SECONDS: i64 = 60;

/// Your choices for Compact (Settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactSettings {
    /// How many of the newest autosaves stay.
    pub keep_backups: usize,
    /// How long without a save ends a sitting, for thinning older saves; 0 doesn't thin.
    pub sitting_hours: u32,
    /// Which dates are real, as of when the settings were made: one for every song a look measures, so they all agree
    /// (and Remove, measuring again with the look's settings, agrees with what the look offered).
    pub dates: RealDates,
}

impl Default for CompactSettings {
    fn default() -> CompactSettings {
        CompactSettings {
            keep_backups: DEFAULT_KEEP_BACKUPS,
            sitting_hours: DEFAULT_SITTING_HOURS,
            dates: RealDates::now(),
        }
    }
}

/// What the rest of the library says, so Compact never offers what another song needs.
pub struct Elsewhere<'a> {
    /// Your sample folders: audio in them is never offered.
    pub sample_folders: &'a [String],
    /// Which of these audio file names any project's samples have (by name, letter case aside), as [`key`]s.
    pub used_by_any: &'a (dyn Fn(&[String]) -> HashSet<String> + Sync),
    /// Names of the song's FL Studio saves that another song elsewhere has too ("Beat", "Untitled"), as [`key`]s: FL
    /// Studio's shared Backup folder doesn't say which song an autosave is of, so those autosaves are left alone.
    pub shared_names: &'a HashSet<String>,
    /// FL Studio's Backup folders as listed for the songs measured with this one: each is listed once for them all.
    pub backup_folders: &'a BackupFolders,
    /// How saves of the same size are compared to find the copies.
    pub compare: Compare<'a>,
    /// What's in a song's folder, when the caller has walked it already (the backup's plan walks every folder in the
    /// backup first: the whole-app review of 19 Nov, SB-3).
    pub walked: Option<WalkedAlready<'a>>,
}

/// What a walk of a song's folder (named as [`measure`] names it) made already found there, named as the folder is,
/// stopping at the first file the test it's given says ends it (given too), as a walk of the folder would. Nothing
/// when it can't say: the folder is walked then.
pub type WalkedAlready<'a> = &'a (dyn Fn(&str, &dyn Fn(&Path) -> bool) -> Option<Walked> + Sync);

/// How [`measure`] compares a song's saves of the same size in a folder, to find the ones that are copies of another.
#[derive(Clone, Copy, Default)]
pub enum Compare<'a> {
    /// Every one read whole, now: Remove's check just before anything goes.
    #[default]
    Afresh,
    /// With the fingerprints of saves read before, used again while each save's size and time are as they were, so an
    /// unchanged save isn't read again (the whole-app review of 6 Nov, E1-5): the Space page's look, where nothing goes
    /// on their word (Remove reads every save afresh first).
    Remembered(&'a Prints),
    /// As `Remembered`, but a save the kept fingerprints call a copy of another is read again before it's called one,
    /// unless it was read just now: the backup plan, which leaves a copy out of the backup on its word. A file can be
    /// written again keeping its size and time (a tool that puts the time back), and then only its bytes say it
    /// changed.
    Confirmed(&'a Prints),
}

/// FL Studio's Backup folders as listed for a measure of every song (the whole-app review of 6 Nov, X2-1). FL Studio
/// keeps every song's autosaves in one Backup folder, so it was listed again for each FL song: now the first song to
/// ask lists it, and the songs measured with it use that list. Each autosave's size and time are read when a song asks,
/// so they're as they are then (FL Studio writes its autosave again every few minutes), and one gone since isn't
/// counted; one made since waits for the next measure. Make one for each measure of every song.
#[derive(Default)]
pub struct BackupFolders {
    listed: Mutex<HashMap<String, Arc<OnceLock<Arc<FlAutosaves>>>>>,
}

/// One Backup folder's FL Studio autosaves (each one's path), by the name of the song each is of, as a [`case::key`].
type FlAutosaves = HashMap<String, Vec<PathBuf>>;

impl BackupFolders {
    /// The FL Studio autosaves in the Backup folder `dir`, listed now unless a song measured with this one has listed
    /// it already (one asking meanwhile waits for that list). The listing reads only the folder itself, never on
    /// other threads, so waiting for it can't hold up the threads it would need.
    fn autosaves(&self, dir: &Path) -> Arc<FlAutosaves> {
        let cell = {
            let mut listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(listed.entry(key(&dir.to_string_lossy())).or_default())
        };
        Arc::clone(cell.get_or_init(|| Arc::new(list_fl_autosaves(dir))))
    }
}

/// The FL Studio autosaves in a Backup folder: "Song (autosave).flp" and "Song (overwritten at 2213h05).flp", by the
/// name of the song ("Song"). Nothing for a folder that can't be read.
fn list_fl_autosaves(dir: &Path) -> FlAutosaves {
    let mut by_song = FlAutosaves::new();
    let Ok(entries) = fs::read_dir(dir) else { return by_song };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !case::eq_ignore_case(extension(&name), ".flp") || !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let song = case::key(stem(&name));
        let cut = song.find(" (AUTOSAVE)").or_else(|| song.find(" (OVERWRITTEN AT "));
        let Some(of) = cut.filter(|&c| c > 0).and_then(|c| song.get(..c)) else { continue };
        by_song.entry(of.to_owned()).or_default().push(e.path());
    }
    by_song
}

/// Measures a song: its saves, the DAW's autosaves of it, and (when the song has a folder to itself) everything in that
/// folder. Then lists what can go without losing any music: saves that are exact copies of another, autosaves beyond
/// the newest few, caches the DAW rebuilds, and (picked by hand only) saves from the middle of a sitting and audio no
/// project uses. Your newest save is never on the list, and neither is any sample in your sample folders.
///
/// A save or autosave dated still to come, or with no date at all (1970), says nothing of when it was written
/// (mo_formats::dates, as of `settings.dates`): your newest save is the newest with a real date, thinning goes by real
/// dates only, and an autosave with no real date stays whenever any stays, as it could be one of the newest.
///
/// `roots` are your project folders (a song never has one of these to itself). `used_audio` is every sample path the
/// song's saves use: projects store paths as they were on the PC that saved them, so a file counts as used when any
/// save names a file of that name. Reads every file of the song's folder: call it away from the window's thread.
pub fn measure(
    saves: &[SongSave],
    roots: &[String],
    used_audio: &[String],
    settings: CompactSettings,
    elsewhere: Option<&Elsewhere<'_>>,
    stop: &AtomicBool,
) -> Result<SongSpaceReport, Stopped> {
    let real = settings.dates;
    let Some(newest) = newest(saves, &real) else { return Ok(SongSpaceReport::default()) };
    let folder = parent(&newest.path);
    let save_keys: HashSet<String> = saves.iter().map(|s| key(&s.path)).collect();
    // One walk of the folder says both whether it's the song's own and what's in it (the whole-app review of 6 Nov,
    // X2-1: it was walked twice), or none when the caller walked it already.
    let walked = elsewhere.and_then(|e| e.walked);
    let own_files = own_folder_files(&folder, &save_keys, roots, walked, stop)?;
    let own = own_files.is_some();

    let mut report = SongSpaceReport { own_folder: own, folder: folder.clone(), ..SongSpaceReport::default() };
    let mut backups: Vec<(String, u64, NaiveDateTime)> = Vec::new();
    let mut unused_audio: Vec<(String, u64)> = Vec::new();
    let mut cache: Option<String> = None;
    let mut fixed_beside = false;
    let mut seen: HashSet<String> = HashSet::new();
    let used_full: HashSet<String> = used_audio.iter().map(|u| key(u)).collect();
    let used_names: HashSet<String> = used_audio.iter().map(|u| case::key(file_name(u))).collect();

    if let Some(files) = own_files {
        let dir = Path::new(&folder);
        let studio_one = has_studio_one_song(dir);
        for f in files {
            let path = f.path.to_string_lossy().into_owned();
            let path_key = key(&path);
            seen.insert(path_key.clone());
            let rel = relative_parts(dir, &f.path);
            let (folders, name) = match rel.split_last() {
                Some((name, folders)) => (folders, name.as_str()),
                None => (&[][..], ""),
            };
            if save_keys.contains(&path_key) {
                add(&mut report.saves, f.size);
            } else if daw_of(&path).is_some() && is_daws_autosave(folders, name) {
                // Only project files the DAW made are autosaves: audio or anything else kept in a "Backups" folder is
                // yours, and so are your own versions there ("Backups\MySong v3.flp").
                add(&mut report.backups, f.size);
                backups.push((path, f.size, f.modified));
            } else if is_lives_backup(folders, name) {
                // Counted with them, but never offered, nor left out of the backup: it's a save you made.
                add(&mut report.backups, f.size);
            } else if studio_one && folders.first().is_some_and(|d| case::eq_ignore_case(d, "Cache")) {
                add(&mut report.caches, f.size);
                cache = Some(dir.join(folders.first().map_or("Cache", |d| d.as_str())).to_string_lossy().into_owned());
            } else if is_audio_path(&path) {
                add(&mut report.audio, f.size);
                if !used_full.contains(&path_key)
                    && !used_names.contains(&case::key(name))
                    && !is_lives_frozen_audio(folders)
                {
                    unused_audio.push((path, f.size));
                }
            } else {
                // The only project file that's neither a save nor an autosave here is one Fix wrote ([`fixed_of`]).
                fixed_beside |= is_project_file(&path);
                add(&mut report.other, f.size);
            }
        }
    }
    // What a "(fixed)" project the library hasn't read uses isn't known, so no audio is called unused beside one.
    if fixed_beside {
        unused_audio.clear();
    }
    // Saves outside the folder (or all of them, when the song shares its folder) count on their own.
    for s in saves {
        if seen.insert(key(&s.path)) {
            add(&mut report.saves, fs::metadata(&s.path).map_or(s.size, |m| m.len()));
        }
    }

    // Audio in your sample folders, or that any other project uses by name, isn't the song's to offer.
    if let Some(elsewhere) = elsewhere
        && !unused_audio.is_empty()
    {
        unused_audio.retain(|(p, _)| !elsewhere.sample_folders.iter().any(|f| is_inside(p, f)));
        let mut names: Vec<String> = Vec::new();
        let mut name_keys: HashSet<String> = HashSet::new();
        for (p, _) in &unused_audio {
            if name_keys.insert(case::key(file_name(p))) {
                names.push(file_name(p).to_owned());
            }
        }
        let used = (elsewhere.used_by_any)(&names);
        unused_audio.retain(|(p, _)| !used.contains(&case::key(file_name(p))));
    }

    // FL Studio keeps its autosaves in one Backup folder for all songs (Projects\Backup), named after the song.
    let alone = BackupFolders::default();
    let backup_folders = elsewhere.map_or(&alone, |e| e.backup_folders);
    for b in fl_backups(saves, roots, elsewhere.map(|e| e.shared_names), backup_folders) {
        if seen.insert(key(&b.0)) {
            add(&mut report.backups, b.1);
            backups.push(b);
        }
    }

    if stop.load(Ordering::Relaxed) {
        return Err(Stopped);
    }
    let thinned = thin(saves, settings.sitting_hours, &real);
    let thinned_keys: HashSet<String> = thinned.iter().map(|s| key(&s.path)).collect();
    let compare = elsewhere.map_or(Compare::Afresh, |e| e.compare);
    let same = same_saves(saves, newest, &thinned_keys, &real, compare, stop)?;
    // Neither a copy nor the save it's a copy of is thinned: removing both would lose what they held (the last save
    // of a sitting, kept as a later identical save).
    let copies: HashSet<String> =
        same.iter().flat_map(|i| [key(&i.path), key(i.same_as.as_deref().unwrap_or_default())]).collect();
    report.items.extend(same);
    for s in thinned {
        if !copies.contains(&key(&s.path)) {
            report.items.push(CompactItem {
                kind: CompactKind::ThinnedSave,
                bytes: fs::metadata(&s.path).map_or(s.size, |m| m.len()),
                path: s.path.clone(),
                modified: Some(s.modified),
                same_as: None,
            });
        }
    }
    // The newest few autosaves stay: they're what you'd reach for after a crash. One with no real date stays too, as
    // it could be one of them; when none is to stay (the backup's Essentials), it goes with the rest.
    if settings.keep_backups > 0 {
        backups.retain(|b| real.local(b.2));
    }
    backups.sort_by_key(|b| std::cmp::Reverse(b.2));
    for (path, bytes, modified) in backups.into_iter().skip(settings.keep_backups) {
        report.items.push(CompactItem {
            kind: CompactKind::Backup,
            path,
            bytes,
            modified: Some(modified),
            same_as: None,
        });
    }
    if let Some(cache) = cache
        && report.caches > 0
    {
        report.items.push(CompactItem {
            kind: CompactKind::Cache,
            path: cache,
            bytes: report.caches,
            modified: None,
            same_as: None,
        });
    }
    // One line each: you listen to each and pick (never ticked for you).
    unused_audio.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (path, bytes) in unused_audio {
        report.items.push(CompactItem { kind: CompactKind::UnusedAudio, path, bytes, modified: None, same_as: None });
    }
    report.bytes = total([report.saves, report.backups, report.caches, report.audio, report.other]);
    Ok(report)
}

/// A song's newest save, the one [`measure`] never lists: the newest with a real date (`real`), or of all of them when
/// none has one; of two saved at the same moment, the first listed (as .NET's `MaxBy`). The backup picks it the same
/// way.
pub fn newest<'a>(saves: impl IntoIterator<Item = &'a SongSave>, real: &RealDates) -> Option<&'a SongSave> {
    let by = |s: &SongSave| (real.local(s.modified), s.modified);
    saves.into_iter().fold(None, |best: Option<&SongSave>, s| match best {
        Some(b) if by(b) >= by(s) => Some(b),
        _ => Some(s),
    })
}

/// Whether a folder holds a Studio One song (a `.song` file right in it).
pub(crate) fn has_studio_one_song(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && case::eq_ignore_case(extension(&e.file_name().to_string_lossy()), ".song")
        })
    })
}

/// The folder a path is in, or "" for none.
pub(crate) fn parent(path: &str) -> String {
    Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The names from `dir` down to `path`: its folders, then its own name.
fn relative_parts(dir: &Path, path: &Path) -> Vec<String> {
    path.strip_prefix(dir)
        .map(|rel| rel.iter().map(|p| p.to_string_lossy().into_owned()).collect())
        .unwrap_or_else(|_| vec![file_name(&path.to_string_lossy()).to_owned()])
}

/// The saves thinning would remove (Solomon's F12 note, 26 Oct: "thin the older saves so the first one and the most
/// important ones are kept, the ones after a flurry of saves"). Saves less than `sitting_hours` apart make one
/// sitting; the last save of each sitting stays, as do the very first save and the newest (the one [`measure`] keeps,
/// even when another was written at the same moment). Beyond the C# app, a save written by a copy (less than
/// [`COPY_SECONDS`] from another) stays, and so does the save before one: their times aren't when you saved them. So
/// does a save with no real date (`real`: dated still to come, or with none): the sittings are the other saves', and
/// the very first save is the first of those.
pub fn thin<'a>(saves: &'a [SongSave], sitting_hours: u32, real: &RealDates) -> Vec<&'a SongSave> {
    if sitting_hours == 0 || saves.len() < 3 {
        return Vec::new();
    }
    let newest = newest(saves, real).map(|n| key(&n.path)).unwrap_or_default();
    let mut ordered: Vec<&SongSave> = saves.iter().filter(|s| real.local(s.modified)).collect();
    // Stable, as .NET's OrderBy: saves written at the same moment keep their order.
    ordered.sort_by_key(|s| s.modified);
    let gap = TimeDelta::hours(i64::from(sitting_hours));
    let copy = TimeDelta::seconds(COPY_SECONDS);
    // Sorted, a save a copy wrote is less than COPY_SECONDS from the one before or after it.
    let close: Vec<bool> = ordered.windows(2).map(|w| matches!(w, [a, b] if b.modified - a.modified < copy)).collect();
    let copied =
        |i: usize| i.checked_sub(1).is_some_and(|j| close.get(j) == Some(&true)) || close.get(i) == Some(&true);
    ordered
        .windows(2)
        .enumerate()
        .skip(1)
        .filter_map(|(i, w)| match w {
            [a, b] if !copied(i) && !copied(i + 1) && b.modified - a.modified < gap && key(&a.path) != newest => {
                Some(*a)
            }
            _ => None,
        })
        .collect()
}

/// Whether the file at `path` is a "(fixed)" Bitwig project beside the save it was written from, one of the song's
/// (`save_keys`), as Space's Fix names it: the song's own, though its list leaves one out that's still as Fix wrote it.
fn fixed_of(path: &Path, save_keys: &HashSet<String>) -> bool {
    let p = path.to_string_lossy();
    case::eq_ignore_case(extension(&p), ".bwproject")
        && crate::bitwig::fixed_from(stem(&p)).is_some_and(|from| {
            save_keys.contains(&key(&path.with_file_name(format!("{from}.bwproject")).to_string_lossy()))
        })
}

/// What takes room in `folder` and the folders in it, when the folder is the song's own; `None` when it isn't. It's the
/// song's own when it's none of your project folders and every project file in it, or in a folder in it, is one of the
/// song's saves (`save_keys`), one Fix wrote beside one of them ([`fixed_of`]) or an autosave its DAW made, OneDrive's
/// online-only ones too (another song's save that's only online takes no room here, but it's still there). Bitwig and
/// Studio One give each song a folder; FL Studio songs often share one, and another song kept in a folder inside this
/// one has its own autosaves there. Only the DAW's own autosaves don't count: a project of yours in a "Backups" folder
/// (an old version, or another song) may use audio here that this song's saves don't. A link to another place isn't
/// walked (it can't be shown to hold only the song's saves), nor a folder that can't be read.
///
/// The walk stops at the first project file that isn't the song's, so a folder of many songs isn't walked to its end
/// for each of them, and what the walk meets after that file isn't kept. What `walked` gives for the folder (a walk
/// the caller made already, stopping at the same file) is used instead of a walk when it gives anything, by the same
/// rules.
fn own_folder_files(
    folder: &str,
    save_keys: &HashSet<String>,
    roots: &[String],
    walked: Option<WalkedAlready<'_>>,
    stop: &AtomicBool,
) -> Result<Option<Vec<FileEntry>>, Stopped> {
    let real_folder = fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    if folder.is_empty() || !real_folder || fs::read_dir(folder).is_err() {
        return Ok(None);
    }
    // A project folder, or one holding it.
    if roots.iter().any(|r| is_inside(r, folder)) {
        return Ok(None);
    }
    let dir = Path::new(folder);
    // A project file that isn't the song's: another song's save, or yours in a "Backups" folder.
    let anothers = |path: &Path| {
        let p = path.to_string_lossy();
        is_project_file(&p)
            && !save_keys.contains(&key(&p))
            && !fixed_of(path, save_keys)
            && !relative_parts(dir, path)
                .split_last()
                .is_some_and(|(name, folders)| is_daws_autosave(folders, name) || is_lives_backup(folders, name))
    };
    if let Some(walked) = walked.and_then(|w| w(folder, &anothers)) {
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        // Another song's save that's only online takes no room here, but it's still there.
        let mut met =
            walked.files.iter().map(|f| f.path.as_path()).chain(walked.online_only.iter().map(PathBuf::as_path));
        let shared = met.any(anothers);
        return Ok((!shared).then_some(walked.files));
    }
    // Ends the walk: set by the first project file that isn't the song's, or by `stop`.
    let enough = AtomicBool::new(false);
    let files = size::walk(dir, true, &enough, |path, meta| {
        // The walk looks at its stop between batches of files: the rest of a batch is let go.
        if stop.load(Ordering::Relaxed) || enough.load(Ordering::Relaxed) {
            enough.store(true, Ordering::Relaxed);
            return None;
        }
        if anothers(path) {
            enough.store(true, Ordering::Relaxed);
            return None;
        }
        // What takes room here: a OneDrive file that's only online takes none.
        (!size::is_online_only(meta)).then(|| FileEntry {
            path: path.to_path_buf(),
            size: meta.len(),
            modified: size::modified_of(meta),
        })
    });
    if stop.load(Ordering::Relaxed) {
        return Err(Stopped);
    }
    // Ended early (not by `stop`): another project file is in it.
    Ok(files.ok().filter(|_| !enough.load(Ordering::Relaxed)))
}

/// Whether a project file in the song's folder (in `folders` below it, called `name`) is one its DAW made by itself,
/// by the DAW's own way of naming them: FL Studio's "(autosave)" and "(overwritten at …)" copies, Bitwig's
/// auto-backups folder and Studio One's History folder. Any other project file is yours, even in a folder called
/// "Backup" (the C# app took every project file in a Backup(s), History or Autosave(s) folder for an autosave). The
/// sets Live keeps aren't among these: [`is_lives_backup`].
pub(crate) fn is_daws_autosave(folders: &[String], name: &str) -> bool {
    let in_folder = |want: &str| folders.iter().any(|d| case::eq_ignore_case(d, want));
    let ext = case::to_lower(extension(name));
    is_autosave_file(name)
        || (ext == ".bwproject" && in_folder("auto-backups"))
        || (ext == ".song" && in_folder("History"))
}

/// Whether a set in the song's folder (in `folders` below it, called `name`) is one Live keeps in its Backup folder,
/// with its time in the name ([`lives_backup_name`]). It's the song's, so it doesn't make the folder a shared one (the
/// whole-app review of 19 Dec, AB-3: with these taken for another song's, nearly no Ableton song had its folder to
/// itself). But it isn't an autosave: Live puts the save you made before there each time you save again, and for a
/// song saved over in one set these are the only older versions. So it's never offered for the Recycle Bin, and it goes
/// into the backup.
fn is_lives_backup(folders: &[String], name: &str) -> bool {
    case::eq_ignore_case(extension(name), ".als")
        && folders.last().is_some_and(|d| case::eq_ignore_case(d, "Backup"))
        && lives_backup_name(stem(name))
}

/// Whether a set's name (without its ending) ends as Live names the ones it keeps in its Backup folder each time you
/// save: "Song [2026-12-01 101500]". A set of yours you put in a folder called Backup has no such mark.
fn lives_backup_name(stem: &str) -> bool {
    let Some((song, mark)) = stem.rsplit_once(" [") else { return false };
    const MARK: &[u8] = b"0000-00-00 000000]";
    !song.is_empty()
        && mark.len() == MARK.len()
        && mark.bytes().zip(MARK).all(|(c, m)| if *m == b'0' { c.is_ascii_digit() } else { c == *m })
}

/// Whether audio in the song's folder (in `folders` below it) is what Live made of a frozen track: it keeps those in
/// `Samples/Processed/Freeze`. The set plays them, but the reader leaves them out of the samples it says a set uses
/// (mo_formats::ableton), so they're never offered as audio no save uses.
fn is_lives_frozen_audio(folders: &[String]) -> bool {
    matches!(folders, [.., processed, freeze]
        if case::eq_ignore_case(processed, "Processed") && case::eq_ignore_case(freeze, "Freeze"))
}

/// FL Studio's autosaves of the song: "Song (autosave).flp" and "Song (overwritten at 2213h05).flp" in a Backup folder
/// beside the song or in a folder above it, up to your project folder. Names another song has too (`shared`) are left
/// out: the autosaves could be that song's. Each Backup folder is listed once for the songs measured together
/// (`folders`).
fn fl_backups(
    saves: &[SongSave],
    roots: &[String],
    shared: Option<&HashSet<String>>,
    folders: &BackupFolders,
) -> Vec<(String, u64, NaiveDateTime)> {
    // In name order, so the autosaves come in the same order every time.
    let stems: std::collections::BTreeSet<String> = saves
        .iter()
        .filter(|s| case::eq_ignore_case(extension(file_name(&s.path)), ".flp"))
        .map(|s| case::key(stem(&s.path.replace('\\', "/"))))
        .filter(|n| shared.is_none_or(|shared| !shared.contains(n)))
        .collect();
    if stems.is_empty() {
        return Vec::new();
    }
    let mut starts: Vec<String> = Vec::new();
    let mut start_keys: HashSet<String> = HashSet::new();
    for s in saves {
        let dir = parent(&s.path);
        if start_keys.insert(key(&dir)) {
            starts.push(dir);
        }
    }
    let mut backup_dirs: Vec<PathBuf> = Vec::new();
    let mut backup_keys: HashSet<String> = HashSet::new();
    for start in starts {
        let mut dir = Some(PathBuf::from(start));
        while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
            let b = d.join("Backup");
            if b.is_dir() && backup_keys.insert(key(&b.to_string_lossy())) {
                backup_dirs.push(b);
            }
            let here = d.to_string_lossy();
            // Up to the project folder.
            if roots.iter().any(|r| is_inside(r, &here)) || backup_dirs.len() > 4 {
                break;
            }
            dir = d.parent().map(Path::to_path_buf);
        }
    }
    let mut found = Vec::new();
    for b in backup_dirs {
        let listed = folders.autosaves(&b);
        for path in stems.iter().flat_map(|s| listed.get(s).into_iter().flatten()) {
            // As it is now: the folder may have been listed a while ago, for another song.
            let Ok(meta) = fs::symlink_metadata(path) else { continue };
            if meta.is_file() {
                found.push((path.to_string_lossy().into_owned(), meta.len(), size::modified_of(&meta)));
            }
        }
    }
    found
}

/// Saves that are exact copies of another save in the same folder (a DAW saving with nothing changed). Of each set
/// the song's newest save stays when it's one of them, so the save you'd open is never on the list; otherwise the one
/// thinning would keep (`thinned` are the ones it wouldn't: the last save of a sitting, or the first), so a later
/// Compact can't thin the copy that's left (the newest of those, or of the set when thinning keeps none). The C# app
/// always kept the newest. Only files of the same size are read, to compare them, each once and at the same time, as
/// `compare` says ([`Compare`]). Newest goes by `real` dates, as for the song's newest save.
fn same_saves(
    saves: &[SongSave],
    newest_save: &SongSave,
    thinned: &HashSet<String>,
    real: &RealDates,
    compare: Compare<'_>,
    stop: &AtomicBool,
) -> Result<Vec<CompactItem>, Stopped> {
    // By folder and size, in the order the saves come. Links aren't compared (a link to the save beside it would be
    // "the same"), and nor are OneDrive files that are only online (reading one downloads it).
    let mut sets: Vec<((String, u64), Vec<&SongSave>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in saves {
        let Ok(meta) = fs::symlink_metadata(&s.path) else { continue };
        if !meta.is_file() || size::is_online_only(&meta) || !seen.insert(key(&s.path)) {
            continue;
        }
        let set_key = (key(&parent(&s.path)), meta.len());
        match sets.iter_mut().find(|(k, _)| *k == set_key) {
            Some((_, set)) => set.push(s),
            None => sets.push((set_key, vec![s])),
        }
    }
    let mut items = Vec::new();
    for ((_, bytes), set) in sets.into_iter().filter(|(_, set)| set.len() > 1) {
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        let hashes: Vec<Option<[u8; 32]>> = match compare {
            Compare::Afresh => set.par_iter().map(|s| size::file_hash(Path::new(&s.path), stop)).collect(),
            Compare::Remembered(prints) => fingerprints(&set, prints, stop).into_iter().map(|p| Some(p?.0)).collect(),
            Compare::Confirmed(prints) => confirmed(&set, prints, fingerprints(&set, prints, stop), stop),
        };
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        let mut groups: Vec<([u8; 32], Vec<&SongSave>)> = Vec::new();
        for (s, h) in set.iter().zip(hashes) {
            let Some(h) = h else { continue };
            match groups.iter_mut().find(|(g, _)| *g == h) {
                Some((_, group)) => group.push(s),
                None => groups.push((h, vec![s])),
            }
        }
        for (_, same) in groups.into_iter().filter(|(_, g)| g.len() > 1) {
            let keep = if same.iter().any(|s| key(&s.path) == key(&newest_save.path)) {
                newest_save
            } else {
                let kept: Vec<&SongSave> = same.iter().copied().filter(|s| !thinned.contains(&key(&s.path))).collect();
                let of = if kept.is_empty() { &same } else { &kept };
                match newest(of.iter().copied(), real) {
                    Some(k) => k,
                    None => continue,
                }
            };
            for s in same.iter().filter(|s| key(&s.path) != key(&keep.path)) {
                items.push(CompactItem {
                    kind: CompactKind::SameSave,
                    path: s.path.clone(),
                    bytes,
                    modified: Some(s.modified),
                    same_as: Some(keep.path.clone()),
                });
            }
        }
    }
    Ok(items)
}

/// The whole fingerprint of each save of `set` (all the same size) whose first and last bytes are the same as another's
/// there, and whether it was read just now rather than kept from before; `None` for the others, which can't be a copy
/// of any (and for one that can't be read). Both prints come from `prints` while a save's size and time are as they
/// were when it was read, so an unchanged save isn't read again: each look and each backup plan used to read every one
/// of them whole (the whole-app review of 6 Nov, E1-5). The ends come first because saves of the same size mostly
/// differ in them, and then neither is read whole; a copy's are read as well as its whole the first time it's
/// measured (at most 128 KB more), and not again while it's unchanged.
fn fingerprints(set: &[&SongSave], prints: &Prints, stop: &AtomicBool) -> Vec<Option<([u8; 32], bool)>> {
    let ends: Vec<Option<[u8; 32]>> = set.par_iter().map(|s| prints.ends(Path::new(&s.path), stop)).collect();
    let shared = more_than_one(ends.iter().flatten());
    set.par_iter()
        .zip(&ends)
        .map(|(s, end)| {
            let end = end.as_ref()?;
            if shared.contains(end) { prints.whole_and_if_read(Path::new(&s.path), stop) } else { None }
        })
        .collect()
}

/// `found` (one print for each save of `set`, from [`fingerprints`]) once every print that says a save is the same as
/// another was read just now ([`Compare::Confirmed`]): one kept from before is read again from the save, and `prints`
/// keeps what it reads. Again until none is left, as a print read again can be the same as another one kept from
/// before (that save changed too).
fn confirmed(
    set: &[&SongSave],
    prints: &Prints,
    mut found: Vec<Option<([u8; 32], bool)>>,
    stop: &AtomicBool,
) -> Vec<Option<[u8; 32]>> {
    // Each round reads at least one print that wasn't read just now, so it ends.
    while !stop.load(Ordering::Relaxed) {
        let shared = more_than_one(found.iter().flatten().map(|(print, _)| print));
        let again: Vec<usize> = (0..found.len())
            .filter(|&i| found[i].is_some_and(|(print, read_now)| !read_now && shared.contains(&print)))
            .collect();
        if again.is_empty() {
            break;
        }
        let read: Vec<Option<[u8; 32]>> =
            again.par_iter().map(|&i| prints.whole_afresh(Path::new(&set[i].path), stop)).collect();
        for (i, print) in again.into_iter().zip(read) {
            found[i] = print.map(|print| (print, true));
        }
    }
    found.into_iter().map(|p| Some(p?.0)).collect()
}

/// The prints that more than one of `prints` has.
fn more_than_one<'a>(prints: impl Iterator<Item = &'a [u8; 32]>) -> HashSet<[u8; 32]> {
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    prints.filter(|p| !seen.insert(**p)).copied().collect()
}
