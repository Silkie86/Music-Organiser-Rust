//! The Backup page (Solomon liked the mock-up, 1 Nov 2026; a page of its own in the rail): the backup drive and its
//! last run, How much (Full, Slim, Essentials), the format (plain folders or one zip per song), the list of folders
//! (each whole or slimmed), and what goes and what's left out, and why.
//!
//! Three parts, none of them touching a window:
//! - [`Settings`]: your choices, kept in `backup.txt` in the app's folder (a file of its own, so the C# app's
//!   databases stay read-only).
//! - [`prepare`]: walks the folders, reads which songs and samples are in them from the library, and makes the plan.
//!   Slow: run it on the app's low-priority pool.
//! - [`run`]: copies the plan (or packs each song).
//!
//! [`overview`] turns it all into the words the page shows, [`song_list`] its songs, [`FilesCard`] the files behind a
//! count, and [`saves_on_backup`] a song's saves on the backup, to get one back.
//!
//! Your music folders are only ever read; the backup drive is only written to by `mo-backup`, with its checks.

mod add;
mod choices;
mod files_card;
mod get_back;
mod held;
mod live;
mod news;
mod run;
mod status;
mod stays_out;
mod there;
mod turn;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use chrono::{Datelike, Local, NaiveDateTime};
use mo_backup::folders::{self, Folder, Mode};
use mo_backup::outside::{Known, Nearest};
use mo_backup::plan::{self, Folders, LeftOut, Level, Plan, Rules, Skipped, SongInfo, Used};
use mo_formats::case;
use mo_library::Library;
use mo_library::songs::{Song, file_ids, group_songs, marked};
use mo_space::folder_move::{Drives, SystemDrives};
use mo_space::prints::Prints;
use mo_space::size::{FileEntry, is_online_only, size_text};
use mo_space::song::{CompactSettings, Compare, DEFAULT_KEEP_BACKUPS, SongSave, SongSpaceReport};
use rayon::prelude::*;

use crate::plugins::folder_fixes::{drive_root, drive_there};
use crate::song_room::{Others, keep_prints, song_saves};
pub use add::{ToAdd, to_add};
pub use choices::{Choices, listed, song_goes};
pub use files_card::{FileRow, FilesCard, MOST_FILES};
pub use get_back::{Lost, OnBackup, Returned, SaveLine, get_back, new_folder, saves_on_backup};
use held::Whose;
pub use held::{HeldSong, NotGoing};
pub use live::{Live, RowDone, RowState, Telling};
pub use news::{Count, News, Numbers, SongState, look};
pub use run::{Problem, Progress, Ran, not_there, run, run_on};
pub use status::{
    Bar, Facts, Figure, FileLine, Lamp, LeftOutWords, Overview, Row, RowMark, State, Status, Tone, left_out_files,
    new_files, overview,
};
pub use stays_out::StaysOut;
pub use there::There;
pub use turn::turn_to_work_out;

/// The settings file's name, in the app's folder.
pub const SETTINGS_FILE: &str = "backup.txt";

/// The ending of a settings file's temporary name, renamed once it's whole, so a crash part way leaves the old one
/// whole. [`crate::app_settings::write_checked`] uses `<name>.mo-part`; [`write_whole`] uses one of each save's own,
/// `<name>.<process>-<count>.mo-part` ([`is_whole_part_of`]), which the next save of the same file clears. The start-up
/// sweep (rule 28) clears what a crash leaves of each file on [`WRITTEN_WHOLE`] and
/// [`crate::app_settings::WRITTEN_CHECKED`], by the name its writer gives it, since some (a data move's) may never be
/// saved again.
pub const PART_ENDING: &str = ".mo-part";

/// Every file written through [`write_whole`] in the data folder: the Backup page's two, a data folder move's notes in
/// the folder it moved to ([`crate::data_move`]), the Plugins page's moves under way
/// ([`crate::plugins::moves_under_way`]) the Space page's note of what Fix wrote ([`crate::space_fix_note`]) and what its last look for Bitwig copies
/// found ([`crate::space_bitwig_kept`]), and the CLAP plugin's widths ([`crate::widths::PLUGIN_FILE`], which two DAWs
/// can write at once). A
/// new caller adds its file's name here (or to [`WRITTEN_WHOLE_BESIDE_FIRST`]), so the start-up sweep clears what a
/// crash leaves of it.
pub const WRITTEN_WHOLE: [&str; 8] = [
    SETTINGS_FILE,
    SONGS_FILE,
    crate::paths::MOVED_IN_FILE,
    crate::data_move::MOVING_IN_FILE,
    crate::plugins::moves_under_way::FILE_NAME,
    crate::space_fix_note::FILE_NAME,
    crate::space_bitwig_kept::FILE_NAME,
    crate::widths::PLUGIN_FILE,
];

/// Every file written through [`write_whole`] beside the first data folder (`%LOCALAPPDATA%`): a data folder move's
/// pointer and its "ready to switch" file.
pub const WRITTEN_WHOLE_BESIDE_FIRST: [&str; 2] = [crate::paths::POINTER_FILE, crate::data_move::PENDING_FILE];

/// The two formats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    /// Plain folders you can open without the app; only what changed is copied.
    #[default]
    Folders,
    /// One zip per song, holding its saves and other files. Sounds (samples, multisamples, wavetables: see
    /// [`plan::goes_plain`]), whole folders, and files that are no song's (presets, MIDI) still go as plain folders.
    Zips,
}

/// How the last run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastRun {
    pub when: NaiveDateTime,
    /// Everything that goes went and was checked.
    pub ok: bool,
    /// It isn't, but only because something wasn't plugged in then: what isn't now is said by itself ([`StaysOut`]), so
    /// the page doesn't go on naming a drive that's back.
    pub only_away: bool,
    /// One line on what happened.
    pub line: String,
}

/// Your choices on the backup screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub drive: Option<PathBuf>,
    pub level: Level,
    pub format: Format,
    pub folders: Vec<Folder>,
    pub last_run: Option<LastRun>,
    /// The songs you unticked on the song list, by id ([`song_id`]): every other song goes, so a new song goes too
    /// (Solomon, 8 Dec 2026: pick which songs are backed up). One that isn't in the folders now stays on it, so it's
    /// still unticked when its folder is on again.
    pub skip_songs: BTreeSet<u64>,
    /// The folders outside the list your songs use samples from that you ticked or unticked. One you haven't goes,
    /// unless it's on the backup's own drive ([`Settings::outside_on`]).
    pub outside: BTreeMap<PathBuf, bool>,
    /// The folders outside the list the last plan met ([`Prepared::outside_seen`]): with the drive of one unplugged,
    /// its samples are still known to be yours, not lost for good.
    pub outside_seen: BTreeSet<PathBuf>,
    /// Those you said are gone for good ([`Settings::forget_outside`]): what's used from them isn't missed any more. One
    /// that's there again after all is known again ([`Prepared::forgotten`]).
    pub forgotten: BTreeSet<PathBuf>,
    /// The folders on the list that are off and were Whole before: Whole again when they're ticked
    /// ([`Settings::set_on`]).
    pub whole_when_on: BTreeSet<PathBuf>,
    /// The last run that didn't get to its end (stopped, a full drive, one pulled out), when it's later than
    /// [`Settings::last_run`]: said apart, so a try that failed never hides when your music was last backed up (BK-16).
    pub last_try: Option<LastRun>,
    /// The backup [`Settings::last_run`], [`Settings::last_try`] and [`Settings::on_backup`] are about. `None`: there's
    /// none of those yet.
    pub last_on: Option<PathBuf>,
    /// How much was on that backup when it was last looked at, for when it isn't plugged in.
    pub on_backup: Option<u64>,
}

/// How long a file kept in the app's folder is tried again for when a program (a virus checker, a sync tool) holds it.
const READ_TRIES: u32 = 5;

/// Reads one of the backup's own small files. None there: `None`. One that's there but can't be read, after a few
/// tries: `None` too, but it's set aside before anything is written in its place ([`set_unread_aside`]), so your
/// choices in it aren't lost to the defaults (ZA#2).
fn read_own(path: &Path) -> Option<String> {
    let mut why = None;
    for n in 0..READ_TRIES {
        if n > 0 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        match fs::read(path) {
            // A name that isn't proper text (or a damaged letter) spoils its own line only.
            Ok(bytes) => return Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(e) => why = Some(e),
        }
    }
    let why = why.map(|e| e.to_string()).unwrap_or_default();
    crate::log::warning("Backup", &format!("{} couldn't be read: {why}", path.display()));
    let mut unread = UNREAD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !unread.iter().any(|p| p == path) {
        unread.push(path.to_path_buf());
    }
    None
}

/// The files [`read_own`] couldn't read since the app started.
static UNREAD: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Keeps a file that couldn't be read under another name (one, so they never pile up) before it's written anew. While
/// it can't be set aside, it isn't written over: that's an error.
fn set_unread_aside(path: &Path) -> io::Result<()> {
    let mut unread = UNREAD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(at) = unread.iter().position(|p| p == path) else { return Ok(()) };
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(UNREAD_ENDING);
    let aside = path.with_file_name(name);
    match fs::rename(path, &aside) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    unread.remove(at);
    crate::log::warning(
        "Backup",
        &format!("{} couldn't be read, so it's kept as {} and starts afresh", path.display(), aside.display()),
    );
    Ok(())
}

/// The ending of a settings file that couldn't be read and was set aside.
pub const UNREAD_ENDING: &str = ".unread";

/// Whether a run's line is of one that didn't get to its end, for a `backup.txt` from before those were kept apart.
fn was_cut_off(line: &str) -> bool {
    ["Stopped", "The backup drive", "The backup stopped", "No backup drive"].iter().any(|s| line.starts_with(s))
}

impl Settings {
    /// Reads `backup.txt`; none yet (or one that can't be read, which is set aside) gives the defaults. A line that
    /// doesn't make sense is skipped.
    pub fn load(path: &Path) -> Settings {
        let Some(text) = read_own(path) else { return Settings::default() };
        let mut s = Settings::default();
        let mut folder_lines = String::new();
        for line in text.lines() {
            let mut parts = line.splitn(2, '\t');
            let (Some(key), Some(value)) = (parts.next(), parts.next()) else { continue };
            match key {
                "drive" if !value.is_empty() => s.drive = Some(PathBuf::from(value)),
                "level" => {
                    s.level = match value {
                        "full" => Level::Full,
                        "essentials" => Level::Essentials,
                        _ => Level::Slim,
                    }
                }
                "format" => s.format = if value == "zips" { Format::Zips } else { Format::Folders },
                "folder" => {
                    folder_lines.push_str(value);
                    folder_lines.push('\n');
                }
                "skip" => {
                    if let Ok(id) = value.trim().parse() {
                        s.skip_songs.insert(id);
                    }
                }
                "last" | "tried" => {
                    let mut p = value.splitn(3, '\t');
                    if let (Some(when), Some(ok), Some(line)) = (p.next(), p.next(), p.next())
                        && let Ok(when) = NaiveDateTime::parse_from_str(when, "%Y-%m-%d %H:%M:%S")
                    {
                        let run = LastRun { when, ok: ok == "1", only_away: ok == "away", line: line.to_owned() };
                        if key == "tried" || (!run.ok && was_cut_off(line)) {
                            s.last_try = Some(run);
                        } else {
                            s.last_run = Some(run);
                        }
                    }
                }
                "last-on" if !value.is_empty() => s.last_on = Some(PathBuf::from(value)),
                "whole-when-on" if !value.is_empty() => {
                    s.whole_when_on.insert(PathBuf::from(value));
                }
                "holds" => s.on_backup = value.trim().parse().ok(),
                "outside" => {
                    if let Some((on, folder)) = value.split_once('\t')
                        && !folder.is_empty()
                    {
                        s.outside.insert(PathBuf::from(folder), on != "off");
                    }
                }
                "outside-seen" if !value.is_empty() => {
                    s.outside_seen.insert(PathBuf::from(value));
                }
                "forgotten" if !value.is_empty() => {
                    s.forgotten.insert(PathBuf::from(value));
                }
                _ => {}
            }
        }
        s.folders = folders::from_text(&folder_lines);
        // From before it was kept: that run was on the drive picked then. Said now, before another one is picked, or its
        // last backup would be taken for that one's.
        if s.last_on.is_none() && (s.last_run.is_some() || s.last_try.is_some()) {
            s.last_on = s.drive.clone();
        }
        s
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if let Some(d) = &self.drive {
            out.push_str(&format!("drive\t{}\n", d.display()));
        }
        let level = match self.level {
            Level::Full => "full",
            Level::Slim => "slim",
            Level::Essentials => "essentials",
        };
        out.push_str(&format!("level\t{level}\n"));
        out.push_str(if self.format == Format::Zips { "format\tzips\n" } else { "format\tfolders\n" });
        for line in folders::to_text(&self.folders).lines() {
            out.push_str(&format!("folder\t{line}\n"));
        }
        for id in &self.skip_songs {
            out.push_str(&format!("skip\t{id}\n"));
        }
        for (folder, on) in &self.outside {
            let folder = folder.to_string_lossy();
            // A name with a line break in it can't be kept on a line: it stays as it is when nothing's chosen.
            if !folder.contains(['\n', '\r']) {
                out.push_str(&format!("outside\t{}\t{folder}\n", if *on { "on" } else { "off" }));
            }
        }
        for (key, folders) in [
            ("outside-seen", &self.outside_seen),
            ("forgotten", &self.forgotten),
            ("whole-when-on", &self.whole_when_on),
        ] {
            for folder in folders {
                let folder = folder.to_string_lossy();
                if !folder.contains(['\n', '\r']) {
                    out.push_str(&format!("{key}\t{folder}\n"));
                }
            }
        }
        for (key, run) in [("last", &self.last_run), ("tried", &self.last_try)] {
            let Some(r) = run else { continue };
            let line = r.line.replace(['\t', '\n', '\r'], " ");
            let ok = match (r.ok, r.only_away) {
                (true, _) => "1",
                (false, true) => "away",
                (false, false) => "0",
            };
            out.push_str(&format!("{key}\t{}\t{ok}\t{line}\n", r.when.format("%Y-%m-%d %H:%M:%S")));
        }
        if let Some(d) = &self.last_on {
            out.push_str(&format!("last-on\t{}\n", d.display()));
        }
        if let Some(bytes) = self.on_backup {
            out.push_str(&format!("holds\t{bytes}\n"));
        }
        out
    }

    /// Notes how a run on the backup picked now ended: one that got to its end takes the place of any try before it,
    /// one that didn't is kept apart.
    pub fn note_run(&mut self, drive: &Path, ran: &Ran) {
        // Another backup, or the same place with nothing on it any more: what's kept isn't about this one.
        if ran.was_empty || !self.last_is_here(Some(drive)) {
            self.last_run = None;
            self.last_try = None;
            self.on_backup = None;
        }
        self.last_on = Some(drive.to_path_buf());
        if ran.finished {
            self.last_run = Some(ran.last.clone());
            self.last_try = None;
        } else {
            self.last_try = Some(ran.last.clone());
        }
    }

    /// Notes how much is on this backup now, as just looked at. Whether that's news to keep.
    pub fn note_held(&mut self, drive: &Path, bytes: u64) -> bool {
        // What's kept is about another backup: how that one ended stays known till this one has a run of its own.
        if self.last_on.is_none() && self.last_run.is_none() && self.last_try.is_none() {
            self.last_on = Some(drive.to_path_buf());
        }
        let new = self.last_is_here(Some(drive)) && self.on_backup != Some(bytes);
        if new {
            self.on_backup = Some(bytes);
        }
        new
    }

    /// The backup at `drive` was looked at whole, and there's nothing on it: it was wiped, or its folder made again. The
    /// last backup kept as being there isn't any more, so nothing may go on saying it is. Whether there was one.
    pub fn note_empty(&mut self, drive: &Path) -> bool {
        // With only a try, there's nothing said of what's there: that goes on saying how it went.
        let had = self.last_run.is_some() && self.last_is_here(Some(drive));
        if had {
            self.last_run = None;
            self.last_try = None;
            self.on_backup = None;
        }
        had
    }

    /// Whether what's kept of the last run is about this backup, not one picked before.
    fn last_is_here(&self, drive: Option<&Path>) -> bool {
        let k = |p: &Path| case::key(&p.to_string_lossy());
        match (&self.last_on, drive) {
            (Some(on), Some(drive)) => k(on) == k(drive),
            (None, _) => true,
            (Some(_), None) => false,
        }
    }

    /// The last run that got to its end on the backup picked now.
    pub fn last_here(&self) -> Option<&LastRun> {
        self.last_run.as_ref().filter(|_| self.last_is_here(self.drive.as_deref()))
    }

    /// The last run on it that didn't, when it's later than that.
    pub fn tried_here(&self) -> Option<&LastRun> {
        self.last_try.as_ref().filter(|_| self.last_is_here(self.drive.as_deref()))
    }

    /// How much was on it when it was last looked at.
    pub fn held_here(&self) -> Option<u64> {
        self.on_backup.filter(|_| self.last_is_here(self.drive.as_deref()))
    }

    /// Whether what your songs use from this folder outside the list goes: as you ticked it, or when you haven't,
    /// unless it's on the backup's own drive (a copy there wouldn't protect it).
    pub fn outside_on(&self, folder: &OutsideFolder) -> bool {
        self.outside_choice(&folder.path).unwrap_or(!folder.on_backup_drive)
    }

    fn outside_choice(&self, folder: &Path) -> Option<bool> {
        let k = case::key(&folder.to_string_lossy());
        self.outside.iter().find(|(p, _)| case::key(&p.to_string_lossy()) == k).map(|(_, on)| *on)
    }

    /// Ticks or unticks a folder outside the list.
    pub fn set_outside(&mut self, folder: &Path, on: bool) {
        let k = case::key(&folder.to_string_lossy());
        self.outside.retain(|p, _| case::key(&p.to_string_lossy()) != k);
        self.outside.insert(folder.to_path_buf(), on);
    }

    /// A folder outside the list that isn't plugged in is gone for good (its drive died, was sold, or has another letter
    /// now): it's forgotten, so the page doesn't go on missing it (FIXES2#2). Nothing changes on the backup, nor in your
    /// tick for it, should it come back.
    pub fn forget_outside(&mut self, folder: &Path) {
        let k = case::key(&folder.to_string_lossy());
        self.outside_seen.retain(|p| case::key(&p.to_string_lossy()) != k);
        self.forgotten.insert(folder.to_path_buf());
    }

    /// Whether you said this folder outside the list is gone for good, and it still isn't there: it has no line, and
    /// nothing in it is missed, from the click on (the plan is made without it a little later).
    pub fn is_forgotten(&self, folder: &OutsideFolder) -> bool {
        let k = |p: &Path| case::key(&p.to_string_lossy());
        !folder.away.is_empty() && self.forgotten.iter().any(|f| k(f) == k(&folder.path))
    }

    /// Writes `backup.txt` the safe way ([`write_whole`]), so a crash or power cut part way leaves the old one whole.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_whole(path, &self.to_text())
    }

    /// Adds a folder (slimmed at first). One already on the list by that name isn't added twice; ask [`to_add`] first,
    /// which knows the same place by another name.
    pub fn add_folder(&mut self, path: PathBuf) {
        let k = case::key(&path.to_string_lossy());
        if !self.folders.iter().any(|f| case::key(&f.path.to_string_lossy()) == k) {
            self.folders.push(Folder { path, mode: Mode::Slimmed });
        }
    }

    /// Takes a folder off the list (nothing is deleted anywhere).
    pub fn remove_folder(&mut self, index: usize) {
        if index < self.folders.len() {
            let gone = self.folders.remove(index);
            self.whole_when_on.remove(&gone.path);
        }
    }

    /// Whether any folder on the list is on (Whole or Slimmed): with none, there's nothing to back up.
    pub fn any_on(&self) -> bool {
        self.folders.iter().any(|f| f.mode != Mode::Off)
    }

    /// Whether the song with this id ([`song_id`]) is ticked. What goes is asked of [`Choices::song_goes`]: one in a
    /// Whole folder goes unticked too.
    pub fn song_on(&self, id: u64) -> bool {
        !self.skip_songs.contains(&id)
    }

    /// Ticks or unticks songs on the song list.
    pub fn set_songs(&mut self, ids: impl IntoIterator<Item = u64>, on: bool) {
        for id in ids {
            if on {
                self.skip_songs.remove(&id);
            } else {
                self.skip_songs.insert(id);
            }
        }
    }

    /// The ticks to change ([`Settings::set_songs`]) so that each save goes as it did, once you've said that other saves
    /// are one song (joined two, or split one off): `before` and `after` are the songs as they were and as they are now.
    /// A song's id is its first save's, so without this one you'd ticked would stop being backed up as it was joined
    /// to one you'd unticked. A song goes when any of its saves did.
    pub fn ticks_after<'a>(
        &self,
        before: impl IntoIterator<Item = &'a Song>,
        after: impl IntoIterator<Item = &'a Song>,
    ) -> Vec<(u64, bool)> {
        if self.skip_songs.is_empty() {
            return Vec::new();
        }
        let ids = |song: &'a Song| song.saves().chain(&song.copies).map(|v| v.id);
        let mut went: HashMap<i64, bool> = HashMap::new();
        for song in before {
            let on = self.song_on(song_id(song));
            went.extend(ids(song).map(|id| (id, on)));
        }
        let ticks = after.into_iter().filter_map(|song| {
            // One with only new saves is as any new song: it goes.
            let on = ids(song).filter_map(|id| went.get(&id)).copied().reduce(|a, b| a || b)?;
            let id = song_id(song);
            (on != self.song_on(id)).then_some((id, on))
        });
        ticks.collect()
    }

    pub fn set_mode(&mut self, index: usize, mode: Mode) {
        if let Some(f) = self.folders.get_mut(index) {
            if mode == Mode::Off && f.mode == Mode::Whole {
                self.whole_when_on.insert(f.path.clone());
            } else if mode != Mode::Off {
                self.whole_when_on.remove(&f.path);
            }
            f.mode = mode;
        }
    }

    /// Ticks or unticks a folder on the list: off, or as it was before it was turned off.
    pub fn set_on(&mut self, index: usize, on: bool) {
        let Some(f) = self.folders.get(index) else { return };
        match (on, f.mode) {
            (true, Mode::Off) if self.whole_when_on.contains(&f.path) => self.set_mode(index, Mode::Whole),
            (true, Mode::Off) => self.set_mode(index, Mode::Slimmed),
            (false, Mode::Whole | Mode::Slimmed) => self.set_mode(index, Mode::Off),
            _ => {}
        }
    }
}

/// Where a backup goes when you pick `picked` for it: that folder, or for a whole drive, a folder of the app's own on it
/// (BK-17: the backup never copies what's inside itself, so with a drive's top as its place, a sample folder on that
/// drive was quietly left out). A drive that already holds a backup at its top keeps it.
pub fn place_for(picked: &Path) -> PathBuf {
    if mo_backup::gone::is_drive_top(picked) && !picked.join(mo_backup::record::FOLDER).is_dir() {
        picked.join(format!("{} backup", crate::product::NAME))
    } else {
        picked.to_path_buf()
    }
}

/// [`place_for`], making the app's own folder when it isn't there. Asks the drive: never on the window's thread.
pub fn make_place(picked: &Path) -> io::Result<PathBuf> {
    let place = place_for(picked);
    if place != picked {
        fs::create_dir_all(&place)?;
    }
    Ok(place)
}

/// Writes a file whole or not at all: the text goes to a temporary name of this save's own beside it (two copies of
/// the app saving at once never share one), is flushed to the disk, then renamed over the old file. A crash or power
/// cut part way leaves the old file whole, and the temporary one never stays behind on an error.
///
/// Temporary files of the same file that a crash left (ten minutes old or more: a save takes far less, even on a busy
/// disk, so another copy of the app's live one is left alone) are cleared first,
/// so they never pile up.
///
/// Its file's name must be on [`WRITTEN_WHOLE`] or [`WRITTEN_WHOLE_BESIDE_FIRST`] (rule 28).
pub fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SAVES: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    clear_left_parts(path, &name);
    set_unread_aside(path)?;
    let mut tries = 0;
    let (mut f, part) = loop {
        tries += 1;
        let n = SAVES.fetch_add(1, Ordering::Relaxed);
        let part = path.with_file_name(part_name(&name, std::process::id(), n));
        match fs::File::create_new(&part) {
            Ok(f) => break (f, part),
            // Left by an earlier app with the same process number: the next name.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 100 => {}
            Err(e) => return Err(e),
        }
    };
    let written = (|| {
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&part, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// The temporary name [`write_whole`] gives the file named `name` in the app with process id `process`, for its
/// save number `count`: `<name>.<process>-<count>.mo-part`.
fn part_name(name: &str, process: u32, count: u64) -> String {
    format!("{name}.{process}-{count}{PART_ENDING}")
}

/// Whether `name` is a temporary name [`write_whole`] gives the file named `file`: `<file>.<process>-<count>.mo-part`,
/// the process id and the count both digits only ([`part_name`]). Nothing else: not `<file>.mo-part`, nor
/// `<file>.1-2.mo-part.bak`, nor `<file>.old.mo-part`.
pub(crate) fn is_whole_part_of(name: &str, file: &str) -> bool {
    name.strip_prefix(file)
        .and_then(|rest| rest.strip_suffix(PART_ENDING))
        .and_then(|middle| middle.strip_prefix('.'))
        .and_then(|middle| middle.split_once('-'))
        .is_some_and(|(process, count)| crate::tidy::is_number(process) && crate::tidy::is_number(count))
}

/// Removes temporary files of `path` ([`is_whole_part_of`], or `<name>.mo-part`, as older versions wrote these) ten
/// minutes old or more.
fn clear_left_parts(path: &Path, name: &str) {
    let Some(folder) = path.parent() else { return };
    let Ok(dir) = fs::read_dir(folder) else { return };
    for entry in dir.flatten() {
        let other = entry.file_name().to_string_lossy().into_owned();
        if !(is_whole_part_of(&other, name) || other.strip_prefix(name) == Some(PART_ENDING)) {
            continue;
        }
        let old = entry.metadata().ok().filter(fs::Metadata::is_file).and_then(|m| m.modified().ok());
        if old.and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= std::time::Duration::from_secs(10 * 60)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// A song's id on the backup: its first save's id, which stays the same as new saves come. Its zip is known by it,
/// and so is its line in [`BackedUp`].
pub fn song_id(song: &Song) -> u64 {
    let id = song.saves().chain(&song.copies).map(|v| v.id).min().unwrap_or(0);
    u64::try_from(id).unwrap_or(0)
}

/// The file that says when each song last reached the backup drive, in the app's folder.
pub const SONGS_FILE: &str = "backup-songs.txt";

/// When each song's newest save last reached the backup drive, for the song panel's "Backed up" line. Kept by the
/// app (not read from the drive), so the line shows while the drive is unplugged. A new drive starts it again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackedUp {
    /// The drive the songs went to.
    pub drive: Option<PathBuf>,
    /// By song id: the time of the newest save that went, and when it went.
    pub songs: HashMap<u64, (NaiveDateTime, NaiveDateTime)>,
}

const TIME: &str = "%Y-%m-%d %H:%M:%S%.f";

impl BackedUp {
    /// Reads `backup-songs.txt`; none yet (or one that can't be read, which is set aside) is empty. A line that doesn't
    /// make sense is skipped.
    pub fn load(path: &Path) -> BackedUp {
        let Some(text) = read_own(path) else { return BackedUp::default() };
        let mut b = BackedUp::default();
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            match (parts.next(), parts.next(), parts.next()) {
                (Some("drive"), Some(d), None) if !d.is_empty() => b.drive = Some(PathBuf::from(d)),
                (Some(id), Some(save), Some(when)) => {
                    if let (Ok(id), Ok(save), Ok(when)) = (
                        id.parse(),
                        NaiveDateTime::parse_from_str(save, TIME),
                        NaiveDateTime::parse_from_str(when, TIME),
                    ) {
                        b.songs.insert(id, (save, when));
                    }
                }
                _ => {}
            }
        }
        b
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if let Some(d) = &self.drive {
            out.push_str(&format!("drive\t{}\n", d.display()));
        }
        let mut ids: Vec<&u64> = self.songs.keys().collect();
        ids.sort();
        for id in ids {
            let (save, when) = self.songs[id];
            out.push_str(&format!("{id}\t{}\t{}\n", save.format(TIME), when.format(TIME)));
        }
        out
    }

    /// Writes `backup-songs.txt` the safe way ([`write_whole`]).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_whole(path, &self.to_text())
    }

    /// Notes the songs a run on `drive` took. Songs it didn't reach keep their old lines; a different drive starts
    /// the list again, since what went to the old one isn't on the new one.
    pub fn add(&mut self, drive: &Path, went: &[(u64, NaiveDateTime)], when: NaiveDateTime) {
        if !self.on(Some(drive)) {
            self.songs.clear();
            self.drive = Some(drive.to_path_buf());
        }
        for (id, save) in went {
            self.songs.insert(*id, (*save, when));
        }
    }

    /// Nothing is on that drive's backup any more ([`Settings::note_empty`]). Whether any song was said to be.
    pub fn forget(&mut self, drive: &Path) -> bool {
        let had = self.on(Some(drive)) && !self.songs.is_empty();
        if had {
            self.songs.clear();
        }
        had
    }

    /// Whether the list is for this drive.
    fn on(&self, drive: Option<&Path>) -> bool {
        match (&self.drive, drive) {
            (Some(a), Some(b)) => case::key(&a.to_string_lossy()) == case::key(&b.to_string_lossy()),
            _ => false,
        }
    }

    /// The song panel's line: "Backed up today 23:40", "Newest save not backed up yet · last backed up 12 Oct
    /// 23:40" or "Not backed up yet". Empty when no backup drive is picked, so the panel stays quiet until you set
    /// one up. `id` is the song's ([`song_id`]) and `newest` the time of its newest save.
    pub fn song_line(&self, drive: Option<&Path>, id: u64, newest: NaiveDateTime, now: NaiveDateTime) -> String {
        if drive.is_none() {
            return String::new();
        }
        match self.songs.get(&id).filter(|_| self.on(drive)) {
            None => "Not backed up yet".to_owned(),
            Some((save, when)) if *save >= newest => format!("Backed up {}", when_text(*when, now)),
            Some((_, when)) => format!("Newest save not backed up yet · last backed up {}", when_text(*when, now)),
        }
    }
}

/// One song's files, for a zip of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongFiles {
    pub title: String,
    pub id: u64,
    /// Where they are in the plan's [`Plan::copy`].
    pub files: Vec<usize>,
}

/// What [`prepare`] found.
#[derive(Clone, Debug, Default)]
pub struct Prepared {
    pub plan: Plan,
    /// The songs in the folders, with the files of each that go (for the zip format).
    pub songs: Vec<SongFiles>,
    /// Folders on the list that aren't there now.
    pub missing: Vec<PathBuf>,
    /// Folders on the list that are turned off: not walked, and nothing of them the backup keeps is called gone.
    pub off: Vec<PathBuf>,
    /// Folders on the list that lie inside the backup's own place, so nothing of them is backed up
    /// ([`folders::Gathered::in_backup`]).
    pub in_backup: Vec<PathBuf>,
    /// How many folders (or files) in them couldn't be opened: they're among [`Plan::left_out`], as
    /// [`LeftOut::Unread`].
    pub unread: usize,
    /// Everything in the folders (and the samples outside them the songs use), before anything is left out.
    pub all_bytes: u64,
    /// Each folder on the list's size, in the list's order; `None` for one that isn't there.
    pub folder_bytes: Vec<Option<u64>>,
    /// The folder list and level it was made for: a plan for other choices isn't shown.
    pub made_for: (Vec<Folder>, Level),
    /// How many songs' folders were measured from the walk of the folders on the list, not walked again (the whole-app
    /// review of 19 Nov, SB-3).
    pub from_walk: usize,
    /// Every song in the folders, for the song list, A to Z.
    pub picks: Vec<SongPick>,
    /// The files that go that are songs' own (their saves, what's in a folder of their own, and samples outside your
    /// folders that only songs use), by the songs that have them. A file stays out only when every song that has it
    /// does ([`Choices`]), so a sample two songs use goes while either does.
    pub owned: Vec<Owned>,
    /// The folders outside the list your songs use samples from, in order. All of what's used from them is in the plan,
    /// whatever your ticks ([`Choices`] has those), but for one that isn't plugged in ([`OutsideFolder::away`]).
    pub outside: Vec<OutsideFolder>,
    /// Those folders, and the ones met before that can't be looked in now: [`Settings::outside_seen`] from now on.
    pub outside_seen: BTreeSet<PathBuf>,
    /// Of the folders you said are gone for good, those that still are: [`Settings::forgotten`] from now on.
    pub forgotten: BTreeSet<PathBuf>,
    /// The line each file of the plan is on, by its place in [`Plan::copy`]: a folder on the list by its place there,
    /// or (from the list's length on) one of `outside`. [`NO_ROW`]: neither.
    pub row: Vec<u16>,
    /// Of each folder on the list, the nearest other one it's in: what's in it counts for that one too.
    pub above: Vec<Option<u16>>,
    /// Each song's part of the plan, the songs worked on last first: the order a run goes in, should the drive be too
    /// small for all of it.
    pub parts: Vec<SongParts>,
    /// Whose each save is, for the songs the backup holds that aren't in the folders ([`HeldSong`]).
    pub(crate) whose: Arc<Whose>,
}

/// Where a song's files that go are in the plan's [`Plan::copy`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongParts {
    pub id: u64,
    pub saves: Vec<usize>,
    /// The samples it uses, and the rest of what's in a folder of its own.
    pub uses: Vec<usize>,
}

/// Said of a file that's on no line ([`Prepared::row`]).
pub const NO_ROW: u16 = u16::MAX;

impl Prepared {
    /// The lines the file at this place in the plan counts for: its folder's, and those it's in.
    pub fn rows_of(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let first = self.row.get(i).copied().filter(|&r| r != NO_ROW).map(usize::from);
        // No further than there are folders, should two ever name each other.
        std::iter::successors(first, |&r| self.above.get(r).copied().flatten().map(usize::from))
            .take(self.above.len() + 1)
    }

    /// The folders that weren't plugged in as it was made: those on the list, and those with samples your songs use.
    pub fn not_plugged_in(&self) -> Vec<PathBuf> {
        let outside = self.outside.iter().filter(|f| !f.away.is_empty()).map(|f| &f.path);
        self.missing.iter().chain(outside).cloned().collect()
    }

    /// The folder outside the list that the file at this place is in: its place in [`Prepared::outside`].
    pub fn outside_of(&self, i: usize) -> Option<usize> {
        usize::from(*self.row.get(i)?).checked_sub(self.above.len()).filter(|&n| n < self.outside.len())
    }
}

/// A folder outside the list that your songs use samples from: a sample folder of yours, or the nearest folder that has
/// them all ([`mo_backup::outside`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideFolder {
    pub path: PathBuf,
    /// How many samples of it your songs use, and how big they are (0 for one that isn't plugged in: not known).
    pub files: usize,
    pub bytes: u64,
    /// Of a folder on a drive that isn't plugged in: the songs ([`song_id`]) each of those samples is used by. None of
    /// them is in the plan. Empty for a folder that's there.
    pub away: Vec<Vec<u64>>,
    /// It's on the backup's own drive, where a copy wouldn't protect it: it starts off.
    pub on_backup_drive: bool,
}

/// The samples your songs use that are on a drive that isn't plugged in: a backup can't take them, and that has to be
/// said. Only those in a folder known to be yours: old projects name many samples that are gone for good, often on
/// drives long gone.
struct Away<'a> {
    known: Known<'a>,
    /// Those you said are gone for good, by their keys: nothing in them is missed.
    forgotten: HashSet<String>,
    /// Whether each of those folders is away, asked once.
    asked: HashMap<&'a Path, bool>,
    /// Whether each drive that a sample wasn't found on is there, asked once: of one that isn't, no other sample is
    /// waited for (a network place that's off can take seconds each time it's asked).
    drives: HashMap<PathBuf, bool>,
    /// By the sample's key: its folder, and the songs that use it.
    samples: HashMap<String, (&'a Path, Vec<u64>)>,
}

impl<'a> Away<'a> {
    /// `folders` are those known to be yours, `forgotten` the ones of them that are gone for good.
    fn new(folders: impl IntoIterator<Item = &'a Path>, forgotten: &'a BTreeSet<PathBuf>) -> Away<'a> {
        let known = Known::new(folders.into_iter().chain(forgotten.iter().map(PathBuf::as_path)));
        let forgotten = forgotten.iter().map(|f| case::key(&f.to_string_lossy())).collect();
        Away { known, forgotten, asked: HashMap::new(), drives: HashMap::new(), samples: HashMap::new() }
    }

    /// Whether a sample is on a drive that didn't answer before, so it needn't be asked for.
    fn is_dead(&self, file: &Path) -> bool {
        !self.drives.is_empty() && drive_root(file).is_some_and(|d| self.drives.get(&d) == Some(&false))
    }

    /// A sample wasn't there: is its drive?
    fn note_missing(&mut self, file: &Path) {
        if let Some(drive) = drive_root(file) {
            self.drives.entry(drive).or_insert_with(|| drive_there(file));
        }
    }

    /// Whether a folder isn't there because its drive isn't.
    fn is_away(&mut self, folder: &'a Path) -> bool {
        *self.asked.entry(folder).or_insert_with(|| !folder.is_dir() && !drive_there(folder))
    }

    /// The folder of yours a sample that isn't there is in (`listed`: the nearest one on the list), when that's on a
    /// drive that isn't plugged in.
    fn folder(&mut self, file: &Path, listed: Option<&'a Path>) -> Option<&'a Path> {
        let folder = listed
            .or_else(|| self.known.of(file).filter(|f| !self.forgotten.contains(&case::key(&f.to_string_lossy()))))?;
        self.is_away(folder).then_some(folder)
    }

    fn add(&mut self, key: String, folder: &'a Path, song: u64) {
        self.samples.entry(key).or_insert((folder, Vec::new())).1.push(song);
    }

    /// Another song uses it too.
    fn also(&mut self, key: &str, song: u64) {
        if let Some((_, songs)) = self.samples.get_mut(key) {
            songs.push(song);
        }
    }

    /// Each folder, with the songs of each of its samples.
    fn folders(self) -> BTreeMap<&'a Path, Vec<Vec<u64>>> {
        let mut out: BTreeMap<&Path, Vec<Vec<u64>>> = BTreeMap::new();
        for (folder, mut songs) in self.samples.into_values() {
            songs.sort_unstable();
            out.entry(folder).or_default().push(songs);
        }
        // The same each time, whatever order the map had them in.
        out.values_mut().for_each(|samples| samples.sort());
        out
    }
}

/// A song on the Backup page's song list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongPick {
    pub id: u64,
    pub title: String,
    /// When its newest save was written.
    pub newest: Option<NaiveDateTime>,
    /// Where its newest save is in the plan's [`Plan::copy`], when it goes.
    pub newest_at: Option<usize>,
    /// The room unticking it saves: the files only it has.
    pub bytes: u64,
    /// Every save of it that goes lies in a Whole folder, all of which always goes: its tick changes nothing, so the
    /// list shows it as going whatever the tick says (BK-15).
    pub always: bool,
}

impl SongPick {
    /// Whether it goes: ticked, or in a Whole folder.
    pub fn goes(&self, settings: &Settings) -> bool {
        self.always || settings.song_on(self.id)
    }
}

/// Files that go only because of some songs: they stay out once all those songs do ([`Choices::song_goes`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owned {
    /// The songs that have them ([`song_id`]), smallest first.
    pub songs: Vec<u64>,
    /// Where they are in the plan's [`Plan::copy`].
    pub files: Vec<usize>,
    pub bytes: u64,
}

/// A sample path as a project stores it, made whole: a full path as it is, a relative one from the save's folder.
/// Just a file name can't be placed: `None`.
fn sample_file(sample: &str, save_folder: &str) -> Option<PathBuf> {
    let p = Path::new(sample);
    if p.is_absolute() || sample.get(1..3) == Some(":\\") || sample.starts_with("\\\\") {
        Some(p.to_path_buf())
    } else if sample.contains(['/', '\\']) {
        Some(Path::new(save_folder).join(sample))
    } else {
        None
    }
}

/// The save `song` opens, among the saves measured (`picked`, the ones the walk found): its own (`own`), or when only
/// copies of its saves are in the folders, the copy of that save. None when that save wasn't found (in a folder that's
/// off, say), or the library can't tell which copy it is.
fn opens_of<'a>(song: &'a Song, own: bool, picked: &[&'a mo_library::Save]) -> Option<&'a str> {
    if own {
        let latest = case::key(&song.latest.path);
        return picked.iter().any(|v| case::key(&v.path) == latest).then_some(song.latest.path.as_str());
    }
    let all: Vec<&mo_library::Save> = std::iter::once(&song.latest).chain(picked.iter().copied()).collect();
    let ids = file_ids(&all);
    let (latest, copies) = ids.split_first()?;
    let same = copies.iter().position(|c| c.is_some() && c == latest)?;
    picked.get(same).map(|c| c.path.as_str())
}

/// What the library knows of each save's size, for finding big changes. A save the reader couldn't read says
/// nothing (its counts would read as everything taken away). Bars are counted as four beats.
fn shapes(saves: &[&mo_library::Save]) -> Vec<plan::SaveShape> {
    saves
        .iter()
        .filter(|v| v.error.is_none())
        .map(|v| plan::SaveShape {
            path: v.path.clone(),
            modified: v.modified,
            tracks: u32::try_from(v.track_count).ok(),
            plugins: v.plugin_count,
            samples: v.sample_count,
            length_beats: (v.length_bars > 0).then(|| f64::from(v.length_bars) * 4.0),
        })
        .collect()
}

/// Walks the folders on the list, finds the songs saved in them and the samples they use (wherever those are), and
/// makes the plan. `prints` are the fingerprints of saves the last plans read (see [`crate::song_room`]): a save
/// unchanged since isn't read again to find its copies, but one they call a copy is read again before the plan leaves
/// it out ([`Compare::Confirmed`]). Reads only. Slow: on the app's low-priority pool, never the window's thread.
pub fn prepare(
    library: &Library,
    settings: &Settings,
    prints: Option<&Prints>,
    stop: &AtomicBool,
) -> Result<Prepared, String> {
    prepare_on(library, settings, prints, &SystemDrives, stop)
}

/// [`prepare`], asking `drives` which folders share a drive with the backup (tests stand in a second drive).
pub fn prepare_on(
    library: &Library,
    settings: &Settings,
    prints: Option<&Prints>,
    drives: &dyn Drives,
    stop: &AtomicBool,
) -> Result<Prepared, String> {
    let when = Local::now().naive_local();
    let backup = settings.drive.clone().ok_or("Pick a backup drive first")?;
    let gathered = folders::gather(&settings.folders, &backup, stop).map_err(|_| "Stopped".to_owned())?;
    let saves = library.saves().map_err(|e| e.to_string())?;
    let choices = library.song_choices().map_err(|e| e.to_string())?;
    let samples = library.sample_paths().map_err(|e| e.to_string())?;
    let roots = library.roots().map_err(|e| e.to_string())?;
    let sample_folders = library.list_setting("sample_folders").map_err(|e| e.to_string())?;

    // Each folder's size, in one pass over the files, matching folders as the walk did: a file counts for the nearest
    // folder it's in, and that one's for those it's in.
    let nearest = Nearest::new(settings.folders.iter().map(|f| f.path.as_path()));
    let above: Vec<Option<u16>> =
        settings.folders.iter().map(|f| nearest.of(&f.path).and_then(|r| u16::try_from(r).ok())).collect();
    let mut folder_bytes: Vec<Option<u64>> =
        settings.folders.iter().map(|f| (!gathered.missing.contains(&f.path)).then_some(0)).collect();
    for e in &gathered.files {
        let mut row = nearest.of(&e.path);
        for _ in 0..=above.len() {
            let Some(r) = row else { break };
            if let Some(b) = &mut folder_bytes[r] {
                *b = b.saturating_add(e.size);
            }
            row = above[r].map(usize::from);
        }
    }
    let have: HashSet<String> = gathered.files.iter().map(|f| case::key(&f.path.to_string_lossy())).collect();
    let compact = CompactSettings {
        // Essentials leaves every autosave out: all of them go on the Compact list.
        keep_backups: if settings.level == Level::Essentials { 0 } else { DEFAULT_KEEP_BACKUPS },
        ..CompactSettings::default()
    };
    // Each song's newest save by the same real dates the songs are measured and planned with.
    let all_songs = group_songs(&saves, &choices, &compact.dates);
    // Each a line of its own when it's outside the list, and so is each folder you've made a choice about.
    let known: Vec<PathBuf> =
        sample_folders.iter().map(PathBuf::from).chain(settings.outside.keys().cloned()).collect();
    let others = Others::new(&all_songs, &samples, sample_folders);
    let whose = Arc::new(Whose::new(&all_songs, choices));
    let compare = compare_for(settings.level, prints);
    // Only songs with a save in the folders are this backup's (a song there only as a copy, too).
    let songs: Vec<_> = all_songs
        .into_iter()
        .filter(|s| s.saves().chain(&s.copies).any(|v| have.contains(&case::key(&v.path))))
        .collect();

    // What's in each song's folder, from the walk just made: it was walked again for each song (the whole-app review
    // of 19 Nov, SB-3). A folder that walk can't speak for is walked as before.
    let in_folders = gathered.in_folders();
    let from_walk = AtomicUsize::new(0);
    let in_folder = |folder: &str, ends: &dyn Fn(&Path) -> bool| {
        let given = in_folders.walked(folder, ends);
        if given.is_some() {
            from_walk.fetch_add(1, Ordering::Relaxed);
        }
        given
    };

    struct Measured {
        saves: Vec<SongSave>,
        report: SongSpaceReport,
        milestones: Vec<String>,
        used: Vec<PathBuf>,
        id: u64,
    }
    let measured: Result<Vec<Measured>, ()> = songs
        .par_iter()
        .map(|song| {
            // The song's own saves, or (when only copies of them are in the folders) the copies: only those the walk
            // found. A save in a folder that's off, or not on the list (Bitwig's numbered project folders, a copied
            // project folder), adds nothing: not its samples, and it can't be the newest that decides the milestones
            // (Solomon, 19 Dec 2026: turning a folder off didn't stop it going).
            let walked = |v: &&mo_library::Save| have.contains(&case::key(&v.path));
            let own = song.saves().any(|v| walked(&v));
            let picked: Vec<&mo_library::Save> =
                if own { song.saves().filter(walked).collect() } else { song.copies.iter().filter(walked).collect() };
            let saves = song_saves(picked.iter().copied());
            let opens = opens_of(song, own, &picked);
            let mut used: Vec<PathBuf> = Vec::new();
            let mut used_text: Vec<String> = Vec::new();
            for v in song.saves().chain(&song.copies).filter(walked) {
                for s in samples.get(&v.id).into_iter().flatten() {
                    used_text.push(s.clone());
                    if let Some(p) = sample_file(s, &v.folder) {
                        used.push(p);
                    }
                }
            }
            let report = others
                .measure(&saves, opens, &roots, &used_text, compact, compare, Some(&in_folder), stop)
                .map_err(|_| ())?;
            // Saves you mark as milestones by their name always go, and so do saves where the song changed a lot, and
            // the save the song opens (its highest-numbered one: the newest by time, which always goes, can be another).
            let mut milestones: Vec<String> =
                picked.iter().filter(|v| marked(&v.name)).map(|v| v.path.clone()).collect();
            milestones.extend(plan::big_changes(&shapes(&picked)));
            milestones.extend(opens.map(str::to_owned));
            Ok(Measured { saves, report, milestones, used, id: song_id(song) })
        })
        .collect::<Result<_, ()>>();
    keep_prints(prints, measured.is_ok(), "Backup");
    let mut measured: Vec<Measured> = measured.map_err(|()| "Stopped".to_owned())?;
    let named = gathered.named().to_vec();
    let mut files = gathered.files;

    // The samples the songs use, wherever they are: one outside the folders is added, so a song's backup is whole.
    // Each is looked up once (a sample on a drive that isn't there is asked about once, not once per save that names
    // it). One reached through a link (a folder Space moved, a project still naming its old place) that is already
    // in the folders where it really is goes once, from there: the song's list names that place instead.
    // Keyed as mo-space keys paths, so a real place (with no `\\?\` in front on Windows) matches the walk's spelling.
    let mut by_key: HashMap<String, usize> =
        files.iter().enumerate().map(|(i, f)| (mo_space::key(&f.path.to_string_lossy()), i)).collect();
    let mut not_there: HashSet<String> = HashSet::new();
    // A listed folder that is a link (walked under its listed spelling): where it really is, so a project naming
    // that real place finds the walked file.
    let linked: Vec<(String, String)> = settings
        .folders
        .iter()
        .filter_map(|f| {
            let listed = mo_space::key(&f.path.to_string_lossy());
            let real = mo_space::key(&mo_space::real_path(&f.path.to_string_lossy())?);
            (real != listed).then_some((real, listed))
        })
        .collect();
    let through_listed = |k: &str| {
        linked.iter().find_map(|(real, listed)| {
            let rest = k.strip_prefix(real.as_str())?;
            rest.starts_with('/').then(|| format!("{listed}{rest}"))
        })
    };
    // A file follows the nearest folder on the list it's in (a Slimmed one inside a Whole one keeps its choice).
    let listed = plan::Listed::new(&settings.folders);
    // Every listed folder by where it really is, deepest first, so a sample named by another spelling (a link, a
    // folder Space moved) is still known to be in a folder that's off.
    let mut real_listed: Vec<(String, String)> = named
        .iter()
        .map(|(listed, real)| (mo_space::key(&real.to_string_lossy()), mo_space::key(&listed.to_string_lossy())))
        .collect();
    real_listed.sort_by_key(|(real, _)| std::cmp::Reverse(real.len()));
    let as_listed = |real: &str| {
        real_listed.iter().find_map(|(r, listed)| {
            let rest = real.strip_prefix(r.as_str())?;
            (rest.is_empty() || rest.starts_with('/')).then(|| format!("{listed}{rest}"))
        })
    };
    // A sample in a folder you turned off stays out, though a song in a folder that's on uses it: Off means off
    // (Solomon, 19 Dec 2026). Asked by its own spelling, through a listed link, and by where it really is.
    let is_off = |k: &str, real: Option<&str>| {
        listed.off(Path::new(k))
            || through_listed(k).is_some_and(|l| listed.off(Path::new(&l)))
            || real.and_then(as_listed).is_some_and(|l| listed.off(Path::new(&l)))
    };
    let mut off_samples: HashSet<String> = HashSet::new();
    let mut away = Away::new(known.iter().chain(&settings.outside_seen).map(PathBuf::as_path), &settings.forgotten);
    // What isn't in the plan but has to be seen as left out: samples in folders that are off or only online, and what
    // the walk couldn't open or follow.
    let mut also_out: Vec<Skipped> = Vec::new();
    let nothing_of = |path: PathBuf, why| Skipped { file: FileEntry { path, size: 0, modified: when }, why };
    also_out.extend(gathered.unread.iter().map(|p| nothing_of(p.clone(), LeftOut::Unread)));
    also_out.extend(gathered.links.iter().map(|l| nothing_of(l.at.clone(), LeftOut::Link)));
    also_out.extend(gathered.online_only.iter().map(|p| {
        let size = fs::symlink_metadata(p).map_or(0, |m| m.len());
        let modified = when;
        Skipped { file: FileEntry { path: p.clone(), size, modified }, why: LeftOut::OnlineOnly }
    }));
    log_passed(&gathered.unread, &gathered.links);
    let mut online: HashSet<String> =
        gathered.online_only.iter().map(|p| mo_space::key(&p.to_string_lossy())).collect();
    for m in &mut measured {
        let mut seen: HashSet<String> = HashSet::new();
        m.used.retain(|p| seen.insert(mo_space::key(&p.to_string_lossy())));
        for p in &mut m.used {
            // Heard at each sample: one on a drive that's slow to answer can take seconds.
            if stop.load(Ordering::Relaxed) {
                return Err("Stopped".to_owned());
            }
            let k = mo_space::key(&p.to_string_lossy());
            // Named as the plan names it, so the song's own list finds it (whatever slashes the project used).
            if let Some(&i) = by_key.get(&k).or_else(|| through_listed(&k).and_then(|l| by_key.get(&l))) {
                *p = files[i].path.clone();
                continue;
            }
            if not_there.contains(&k) || off_samples.contains(&k) || online.contains(&k) {
                away.also(&k, m.id);
                continue;
            }
            let meta = if away.is_dead(p) { None } else { fs::metadata(&*p).ok().filter(fs::Metadata::is_file) };
            let Some(meta) = meta else {
                away.note_missing(p);
                let on_list = nearest.of(p).map(|r| settings.folders[r].path.as_path());
                match away.folder(p, on_list) {
                    // Off, wherever it is: it stays out by your choice.
                    Some(_) if is_off(&k, None) => {
                        also_out.push(nothing_of(p.clone(), LeftOut::FolderOff));
                        off_samples.insert(k);
                    }
                    // One in a folder on the list is said by that folder itself ([`Prepared::missing`]).
                    Some(folder) if on_list.is_none() => {
                        away.add(k.clone(), folder, m.id);
                        not_there.insert(k);
                    }
                    _ => {
                        not_there.insert(k);
                    }
                }
                continue;
            };
            let entry = |path: &Path| FileEntry {
                path: path.to_path_buf(),
                size: meta.len(),
                modified: meta.modified().map(|t| chrono::DateTime::<Local>::from(t).naive_local()).unwrap_or_default(),
            };
            let real = mo_space::real_path(&p.to_string_lossy()).map(|r| mo_space::key(&r));
            // Where it really is, or that place as a listed folder names it (the one that's on, of two links to one
            // place): a file the walk found goes from there.
            let walked = real
                .as_ref()
                .and_then(|r| by_key.get(r).or_else(|| as_listed(r).and_then(|l| by_key.get(&l))))
                .copied();
            if let Some(i) = walked {
                *p = files[i].path.clone();
                continue;
            }
            // Shown as left out, so you can see it stayed out (nothing hidden); once, by whatever spelling.
            if is_off(&k, real.as_deref()) {
                if real.as_ref().is_none_or(|r| off_samples.insert(r.clone())) {
                    also_out.push(Skipped { file: entry(p), why: LeftOut::FolderOff });
                }
                off_samples.insert(k);
                continue;
            }
            // Copying it would download it (RA#1).
            if is_online_only(&meta) {
                if real.as_ref().is_none_or(|r| online.insert(r.clone())) {
                    also_out.push(Skipped { file: entry(p), why: LeftOut::OnlineOnly });
                }
                online.insert(k);
                continue;
            }
            // Known by where it really is too, so another save naming that place finds this one.
            if let Some(real) = real {
                by_key.insert(real, files.len());
            }
            by_key.insert(k, files.len());
            files.push(entry(p));
        }
    }
    let all_bytes = files.iter().map(|f| f.size).fold(0, u64::saturating_add);
    let used = Used::new(samples.values().flatten().map(String::as_str));
    let infos: Vec<SongInfo<'_>> =
        measured.iter().map(|m| SongInfo { report: &m.report, saves: &m.saves, milestones: &m.milestones }).collect();
    // The plan reads dates as the songs were measured: a save is real, or not, the same in both.
    let rules = Rules { level: settings.level, dates: compact.dates, ..Rules::default() };
    let mut plan = plan::plan(files, &infos, &used, Folders { backup: &backup, listed: &listed }, rules);
    if !also_out.is_empty() {
        plan.left_out.extend(also_out);
        plan.left_out.sort_by(|a, b| b.file.size.cmp(&a.file.size).then_with(|| a.file.path.cmp(&b.file.path)));
    }

    // Each song's files that go: its saves, the samples it uses, and (when it has a folder to itself) the rest of it.
    // Files in whole folders, and sounds (stored once, shared by every song), stay out of the zips: they go as plain
    // folders.
    // The files in each song's own folder, found in one pass over the plan: each file's folders, looked up.
    let own_folders: HashMap<String, usize> = measured
        .iter()
        .enumerate()
        .filter(|(_, m)| m.report.own_folder)
        .map(|(i, m)| (case::key(m.report.folder.trim_end_matches(['\\', '/'])), i))
        .collect();
    let mut in_own: Vec<Vec<&Path>> = vec![Vec::new(); measured.len()];
    if !own_folders.is_empty() {
        for f in &plan.copy {
            if let Some(i) = f.path.ancestors().skip(1).find_map(|a| own_folders.get(&case::key(&a.to_string_lossy())))
            {
                in_own[*i].push(&f.path);
            }
        }
    }
    // Whose each file that goes is, for the song list. A song has its saves, what's in a folder of its own, and the
    // samples it uses. Only some are a song's own, to leave out when it's unticked: its saves, the sounds and DAW files
    // in its own folder (bounces, stems, recordings, multisamples, wavetables, its DAW's own files; not a pack's
    // presets or MIDI beside a demo song), and the samples outside your folders (added for the songs). A sample in your
    // folders goes as the rest of the folder does, and everything in a Whole folder always goes, whichever songs are
    // ticked.
    let at: HashMap<String, usize> =
        plan.copy.iter().enumerate().map(|(i, f)| (case::key(&f.path.to_string_lossy()), i)).collect();
    // The songs that name a sample of each file name: a project keeps paths as they were on the PC that saved it (a
    // drive letter since changed, say), so a file in one song's folder that another song names by its name is
    // theirs too, as the Space page and the plan count a sample as used.
    let mut by_name: HashMap<String, Vec<u64>> = HashMap::new();
    for m in &measured {
        for p in &m.used {
            if let Some(name) = p.file_name() {
                by_name.entry(case::key(&name.to_string_lossy())).or_default().push(m.id);
            }
        }
    }
    let mut claims: HashMap<usize, (Vec<u64>, bool)> = HashMap::new();
    // Files in a song's own folder that songs name by their name: theirs too, once every song's claims are in.
    let mut named: Vec<(usize, &Vec<u64>)> = Vec::new();
    for (m, own) in measured.iter().zip(&in_own) {
        let mut claim = |p: &Path, owns: bool| {
            let k = case::key(&p.to_string_lossy());
            if let Some(&i) = at.get(&k) {
                let c = claims.entry(i).or_default();
                c.0.push(m.id);
                c.1 |= owns && !listed.whole(p);
            }
        };
        for s in &m.saves {
            claim(Path::new(&s.path), true);
        }
        for p in own {
            let text = p.to_string_lossy();
            claim(p, plan::goes_plain(p) || mo_library::scan::daw_of(&text).is_some());
            // Every song that names it by its name has it too.
            if let (Some(&i), Some(name)) = (at.get(&case::key(&text)), p.file_name())
                && let Some(ids) = by_name.get(&case::key(&name.to_string_lossy()))
            {
                named.push((i, ids));
            }
        }
        for p in &m.used {
            claim(p, !have.contains(&case::key(&p.to_string_lossy())));
        }
    }
    for (i, ids) in named {
        claims.entry(i).or_default().0.extend(ids);
    }
    let mut parts: HashMap<u64, SongParts> = measured
        .iter()
        .map(|m| {
            let saves = m.saves.iter().filter_map(|s| at.get(&case::key(&s.path)).copied()).collect();
            (m.id, SongParts { id: m.id, saves, uses: Vec::new() })
        })
        .collect();
    for (&i, (ids, _)) in &claims {
        for (n, id) in ids.iter().enumerate() {
            // One it claimed twice (a sample it uses, in its own folder) is listed once.
            if let Some(p) = parts.get_mut(id)
                && !ids[..n].contains(id)
                && !p.saves.contains(&i)
            {
                p.uses.push(i);
            }
        }
    }
    let mut groups: HashMap<Vec<u64>, Owned> = HashMap::new();
    for (i, (mut ids, owns)) in claims {
        if !owns {
            continue;
        }
        ids.sort_unstable();
        ids.dedup();
        let g = groups.entry(ids).or_insert_with_key(|ids| Owned { songs: ids.clone(), files: Vec::new(), bytes: 0 });
        g.files.push(i);
        g.bytes = g.bytes.saturating_add(plan.copy[i].size);
    }
    let mut owned: Vec<Owned> = groups.into_values().collect();
    for g in &mut owned {
        g.files.sort_unstable();
    }
    owned.sort_by(|a, b| a.songs.cmp(&b.songs));
    let alone: HashMap<u64, u64> = owned
        .iter()
        .filter_map(|g| match g.songs.as_slice() {
            [id] => Some((*id, g.bytes)),
            _ => None,
        })
        .collect();
    let place = |p: &Path| at.get(&case::key(&p.to_string_lossy())).copied();
    let mut picks: Vec<SongPick> = songs
        .iter()
        .zip(&measured)
        .map(|(song, m)| {
            // Picked as the plan picks it (by real dates, the first of two saved at the same moment), so the song's
            // line follows the plan.
            let newest = plan::newest_save(&m.saves, &rules.dates);
            let mut going = m.saves.iter().map(|s| Path::new(&s.path)).filter(|p| place(p).is_some()).peekable();
            SongPick {
                id: m.id,
                title: song.name.clone(),
                newest: newest.map(|s| s.modified),
                newest_at: newest.and_then(|s| place(Path::new(&s.path))),
                bytes: alone.get(&m.id).copied().unwrap_or(0),
                always: going.peek().is_some() && going.all(|p| listed.whole(p)),
            }
        })
        .collect();
    // The songs worked on last first.
    let mut by_date: Vec<&SongPick> = picks.iter().collect();
    by_date.sort_by_key(|p| (std::cmp::Reverse(p.newest), p.id));
    let parts: Vec<SongParts> = by_date
        .iter()
        .filter_map(|p| parts.remove(&p.id))
        .filter(|p| !p.saves.is_empty() || !p.uses.is_empty())
        .map(|mut p| {
            p.uses.sort_unstable();
            p
        })
        .collect();
    picks.sort_by(|a, b| case::key(&a.title).cmp(&case::key(&b.title)).then(a.id.cmp(&b.id)));
    let song_files = songs
        .iter()
        .zip(&measured)
        .zip(&in_own)
        .map(|((song, m), own)| {
            let mut list: Vec<usize> = Vec::new();
            let mut seen: HashSet<usize> = HashSet::new();
            // A save always goes in the zip; a sound the song uses or keeps in its folder goes plain.
            let mut take = |p: &Path, save: bool| {
                if let Some(i) = place(p)
                    && seen.insert(i)
                    && !listed.whole(&plan.copy[i].path)
                    && (save || !plan::goes_plain(&plan.copy[i].path))
                {
                    list.push(i);
                }
            };
            for s in &m.saves {
                take(Path::new(&s.path), true);
            }
            for p in &m.used {
                take(p, false);
            }
            for p in own {
                take(p, false);
            }
            SongFiles { title: song.name.clone(), id: m.id, files: list }
        })
        .filter(|s| !s.files.is_empty())
        .collect();
    let mut row: Vec<u16> =
        plan.copy.iter().map(|f| nearest.of(&f.path).and_then(|r| u16::try_from(r).ok()).unwrap_or(NO_ROW)).collect();
    // The samples from outside the list, by folder. One in a folder on the list that the walk didn't meet (just made)
    // is that folder's.
    let elsewhere: Vec<usize> = (0..plan.copy.len())
        .filter(|&i| {
            let path = &plan.copy[i].path;
            !listed.has(path) && !have.contains(&case::key(&path.to_string_lossy()))
        })
        .collect();
    let paths: Vec<&Path> = elsewhere.iter().map(|&i| plan.copy[i].path.as_path()).collect();
    // One you said was gone for good is there after all, when a sample was found in it.
    let forgotten = settings.forgotten.iter().filter(|f| {
        let only = Nearest::new([f.as_path()]);
        !paths.iter().any(|p| only.of(p).is_some())
    });
    let forgotten: BTreeSet<PathBuf> = forgotten.cloned().collect();
    // One met before that nothing is used from now is forgotten too, unless that can't be told: a folder wasn't read
    // (or none is on), it's on a drive that isn't there, or on one where nothing of yours is now (another drive may have
    // its letter).
    let all_read = gathered.missing.is_empty() && gathered.unread.is_empty() && settings.any_on();
    let mut outside_seen: BTreeSet<PathBuf> = BTreeSet::new();
    for f in &settings.outside_seen {
        let same_drive = || {
            let drive = drive_root(f);
            plan.copy.iter().any(|c| drive_root(&c.path) == drive)
        };
        if !all_read || away.is_away(f) || !(f.is_dir() || same_drive()) {
            outside_seen.insert(f.clone());
        }
    }
    // Those that are there, and those that aren't plugged in, in order of the folders.
    let there = mo_backup::outside::group(&paths, &known).into_iter().map(|g| (g.folder, g.files, Vec::new()));
    let gone = away.folders().into_iter().map(|(folder, songs)| (folder.to_path_buf(), Vec::new(), songs));
    let mut met: Vec<(PathBuf, Vec<usize>, Vec<Vec<u64>>)> = there.chain(gone).collect();
    met.sort_by_cached_key(|(folder, ..)| mo_space::key(&folder.to_string_lossy()));
    let mut outside: Vec<OutsideFolder> = Vec::new();
    for (path, files, away) in met {
        let Ok(line) = u16::try_from(settings.folders.len() + outside.len()) else { break };
        let mut bytes = 0u64;
        for &n in &files {
            row[elsewhere[n]] = line;
            bytes = bytes.saturating_add(plan.copy[elsewhere[n]].size);
        }
        let on_backup_drive = same_drive(drives, &path, &backup);
        outside.push(OutsideFolder { path, files: files.len() + away.len(), bytes, away, on_backup_drive });
    }
    outside_seen.extend(outside.iter().map(|f| f.path.clone()));
    Ok(Prepared {
        plan,
        outside,
        outside_seen,
        forgotten,
        row,
        above,
        songs: song_files,
        missing: gathered.missing,
        off: gathered.off,
        in_backup: gathered.in_backup,
        unread: gathered.unread.len(),
        all_bytes,
        folder_bytes,
        made_for: (settings.folders.clone(), settings.level),
        from_walk: from_walk.into_inner(),
        picks,
        owned,
        parts,
        whose,
    })
}

/// Whether a folder is on the backup's drive. While that isn't plugged in the system can't say, so by the letter (off
/// Windows, there's nothing to go by).
fn same_drive(drives: &dyn Drives, folder: &Path, backup: &Path) -> bool {
    if backup.is_dir() && folder.is_dir() {
        return drives.same(folder, backup);
    }
    cfg!(windows)
        && match (folder.components().next(), backup.components().next()) {
            (Some(a), Some(b)) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
            _ => false,
        }
}

/// The most of a walk's findings, or a run's problems, the log names one by one.
const LOGGED: usize = 50;

/// Writes up to [`LOGGED`] lines to the log, and how many more there were.
fn log_some(lines: impl ExactSizeIterator<Item = String>) {
    let of = lines.len();
    for line in lines.take(LOGGED) {
        crate::log::warning("Backup", &line);
    }
    if of > LOGGED {
        crate::log::warning("Backup", &format!("…and {} more", of - LOGGED));
    }
}

/// Says in the log what the walk couldn't open or follow (the page shows how much there is of it).
fn log_passed(unread: &[PathBuf], links: &[folders::Link]) {
    log_some(unread.iter().map(|p| format!("Couldn't be opened, so what's in it isn't backed up: {}", p.display())));
    log_some(links.iter().map(|l| match &l.to {
        Some(to) => format!(
            "{} is a link to {}, which isn't on the folder list, so what's there isn't backed up",
            l.at.display(),
            to.display()
        ),
        None => format!("{} is a link that leads nowhere now", l.at.display()),
    }));
}

/// Your DAWs' project folders (the library's roots) and your sample folders, for "Add my DAW and sample folders".
pub fn library_folders(library: &Library) -> Result<Vec<PathBuf>, mo_library::LibraryError> {
    let mut out: Vec<PathBuf> = library.roots()?.into_iter().map(PathBuf::from).collect();
    out.extend(library.list_setting("sample_folders")?.into_iter().map(PathBuf::from));
    Ok(out)
}

/// Where working out what goes has got to.
#[derive(Clone, Copy, Debug)]
pub enum PlanState<'a> {
    /// Nothing to work out (no drive or no folders yet).
    Waiting,
    Working,
    Ready(&'a Prepared),
    /// It's worked out again after a change: what it was before that, shown until the new one is there (BK-13).
    Old(&'a Prepared),
    Failed(&'a str),
}

impl<'a> PlanState<'a> {
    /// The plan to show: the one that's right now, or the one before it.
    pub fn plan(self) -> Option<&'a Prepared> {
        match self {
            PlanState::Ready(p) | PlanState::Old(p) => Some(p),
            PlanState::Waiting | PlanState::Working | PlanState::Failed(_) => None,
        }
    }

    /// [`PlanState::plan`], but one called ready that was made for other choices than these isn't shown as theirs.
    fn plan_for(self, settings: &Settings) -> Option<&'a Prepared> {
        let other = |p: &Prepared| p.made_for.0 != settings.folders || p.made_for.1 != settings.level;
        self.plan().filter(|p| !matches!(self, PlanState::Ready(_)) || !other(p))
    }
}

/// The backup drive's room, as the drive card shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveRoom {
    pub free: u64,
    pub total: u64,
}

/// What a folder's line says when it lies inside the backup's own place, instead of its size.
pub const IN_BACKUP: &str = "Inside the backup: not backed up";

/// The words a left-out reason is shown with on the card.
pub fn left_out_title(why: LeftOut) -> &'static str {
    match why {
        LeftOut::SameSave => "Same save twice",
        LeftOut::OldAutosave => "Old autosaves",
        LeftOut::Cache => "Caches",
        LeftOut::MidSittingSave => "Mid-sitting saves",
        LeftOut::OlderBigSave => "Older big saves",
        LeftOut::UnusedSound => "Big unused sounds",
        LeftOut::NotMilestone => "Not a milestone",
        LeftOut::SongOff => "Songs you unticked",
        LeftOut::FolderOff => "Samples in folders that are off",
        LeftOut::OnlineOnly => "Only online",
        LeftOut::Unread => "Couldn't be opened",
        LeftOut::Link => "Links to other folders",
    }
}

/// "3 files", in the words that fit why they're left out.
fn left_out_count(why: LeftOut, files: usize) -> String {
    let what = match why {
        LeftOut::Unread => "folder",
        LeftOut::Link => "link",
        _ => "file",
    };
    crate::song_panel::count_of(files, what)
}

/// How the song list is put in order: by the column clicked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SongOrder {
    /// A to Z.
    #[default]
    Title,
    /// Newest save first.
    Saved,
    /// Biggest first.
    Size,
    /// Those with a save that isn't on the backup yet first, then those that are, then those left out.
    BackedUp,
}

impl SongOrder {
    /// The order a column's heading picks ("Song", "Saved", "Size", "Backed up").
    pub fn of(column: &str) -> SongOrder {
        match column {
            "Saved" => SongOrder::Saved,
            "Size" => SongOrder::Size,
            "Backed up" => SongOrder::BackedUp,
            _ => SongOrder::Title,
        }
    }

    pub fn column(self) -> &'static str {
        match self {
            SongOrder::Title => "Song",
            SongOrder::Saved => "Saved",
            SongOrder::Size => "Size",
            SongOrder::BackedUp => "Backed up",
        }
    }
}

/// What the song list shows: which songs, how they're ordered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SongView {
    /// Words a song's name must hold, each of them, in any order and any case.
    pub search: String,
    /// Only the songs you unticked.
    pub only_off: bool,
    /// Only the songs with a save that isn't on the backup yet.
    pub only_new: bool,
    /// Only the songs that are on the backup and nowhere else that can be seen ([`SongList::gone`]).
    pub only_gone: bool,
    pub order: SongOrder,
    /// The other way round.
    pub reversed: bool,
}

/// One line of the song list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongRow {
    pub id: u64,
    pub title: String,
    /// When its newest save was written: "today 02:14", "3 Aug" this year, "3 Aug 2019" before.
    pub saved: String,
    /// The room it takes on its own ("" for none).
    pub size: String,
    /// It goes: ticked, or in a Whole folder.
    pub on: bool,
    /// It lies in a Whole folder, so it always goes: there's nothing to tick.
    pub always: bool,
    /// Whether its newest save is on the backup ("New save", or a tick).
    pub state: SongState,
    /// It's only on the list because the backup has it ([`HeldSong`]), and why: there's nothing to tick.
    pub held: Option<NotGoing>,
}

/// The song list, as shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SongList {
    pub rows: Vec<SongRow>,
    /// "212 of 230 songs go", or why there's no list yet.
    pub line: String,
    /// Every song shown is ticked; some are.
    pub all_on: bool,
    pub some_on: bool,
    /// Every song in the folders, whatever the list shows; those with a save that isn't on the backup yet; and those
    /// left out: for "Search 214 songs", "New save 5" and "Left out 2".
    pub of: usize,
    pub new_saves: usize,
    pub left_out: usize,
    /// The songs on the backup that are nowhere else that can be seen: deleted, or on a drive that isn't there. For
    /// "Only on backup 3".
    pub gone: usize,
    /// The backup has been looked at for songs that aren't in the folders: without that, one that isn't found here may
    /// be on it.
    pub looked: bool,
    /// A folder on the list isn't there, so its songs aren't among those that go.
    pub missing: bool,
}

impl SongList {
    /// The song each line's tick is about, by its place in `rows`: `None` for one in a Whole folder, whose tick can't be
    /// taken off. Unticking it showed nothing, but was kept, and left it out once its folder wasn't Whole any more. Nor
    /// is there one for a song that's only here because the backup has it.
    pub fn ticks(&self) -> Vec<Option<u64>> {
        self.rows.iter().map(|r| (!r.always && r.held.is_none()).then_some(r.id)).collect()
    }
}

/// The song list from the plan, the songs you unticked, what of it is new (`news`: none until it has been looked at),
/// the songs the backup holds that aren't in it (`held`, the same), and what the list shows.
pub fn song_list(
    settings: &Settings,
    plan: PlanState<'_>,
    news: Option<&News>,
    held: Option<&[HeldSong]>,
    view: &SongView,
    now: NaiveDateTime,
) -> SongList {
    let Some(ready) = plan.plan_for(settings) else { return SongList::default() };
    let state = |p: &SongPick| match news {
        Some(news) => news.song(p, settings),
        None if !p.goes(settings) => SongState::Off,
        None => SongState::Unknown,
    };
    // One that has come back since the backup was looked at is one of the plan's.
    let in_plan: HashSet<u64> = match held {
        Some(_) => ready.picks.iter().map(|p| p.id).collect(),
        None => HashSet::new(),
    };
    let held_now: Vec<&HeldSong> = held.unwrap_or_default().iter().filter(|h| !in_plan.contains(&h.id)).collect();
    // Not one that's still in your folders, off or by another place.
    let is_gone = |h: &HeldSong| !matches!(h.why, NotGoing::FolderOff | NotGoing::Moved);
    let words: Vec<String> = view.search.split_whitespace().map(case::key).collect();
    let fits = |title: &str| {
        let title = case::key(title);
        words.iter().all(|w| title.contains(w.as_str()))
    };
    let mut lines: Vec<Line<'_>> = ready
        .picks
        .iter()
        .filter(|p| !view.only_off || !p.goes(settings))
        .filter(|p| !view.only_new || state(p) == SongState::NewSave)
        .filter(|p| !view.only_gone && fits(&p.title))
        .map(Line::Goes)
        .collect();
    lines.extend(
        held_now
            .iter()
            .filter(|h| !view.only_off && !view.only_new && (!view.only_gone || is_gone(h)) && fits(&h.title))
            .map(|h| Line::Held(h)),
    );
    // The plan's picks are A to Z already; the others keep that order among equals.
    if !held_now.is_empty() {
        lines.sort_by_cached_key(|l| case::key(l.title()));
    }
    match view.order {
        SongOrder::Title => {}
        SongOrder::Saved => lines.sort_by_key(|l| std::cmp::Reverse(l.newest())),
        SongOrder::Size => lines.sort_by_key(|l| std::cmp::Reverse(if let Line::Goes(p) = l { p.bytes } else { 0 })),
        SongOrder::BackedUp => lines.sort_by_cached_key(|l| match l {
            Line::Goes(p) => match state(p) {
                SongState::NewSave => 0,
                SongState::Unknown => 3,
                SongState::BackedUp => 4,
                SongState::Off => 5,
            },
            Line::Held(h) => match h.why {
                NotGoing::Gone | NotGoing::Unsure => 1,
                NotGoing::Away => 2,
                NotGoing::Moved | NotGoing::FolderOff => 6,
            },
        }),
    }
    if view.reversed {
        lines.reverse();
    }
    let date = |d: NaiveDateTime| match (now.date() - d.date()).num_days() {
        0 | 1 => when_text(d, now),
        _ if d.year() == now.year() => d.format("%-d %b").to_string(),
        _ => d.format("%-d %b %Y").to_string(),
    };
    let rows: Vec<SongRow> = lines
        .iter()
        .map(|l| {
            let (id, title, saved) = (l.id(), l.title().to_owned(), l.newest().map(date).unwrap_or_default());
            match l {
                Line::Goes(p) => SongRow {
                    id,
                    title,
                    saved,
                    size: if p.bytes == 0 { String::new() } else { size_text(p.bytes) },
                    on: p.goes(settings),
                    always: p.always,
                    state: state(p),
                    held: None,
                },
                Line::Held(h) => SongRow {
                    id,
                    title,
                    saved,
                    size: String::new(),
                    on: false,
                    always: false,
                    state: SongState::Off,
                    held: Some(h.why),
                },
            }
        })
        .collect();
    let on = ready.picks.iter().filter(|p| p.goes(settings)).count();
    let line = match ready.picks.len() {
        0 => "No songs in these folders".to_owned(),
        1 if on == 1 => "The 1 song goes".to_owned(),
        n if on == n => format!("All {} go", crate::songs::plural(n, "song")),
        n => format!("{} of {} left out", thousands(n - on), crate::songs::plural(n, "song")),
    };
    SongList {
        // The tick over them all is about those that have one.
        all_on: rows.iter().any(|r| r.on) && rows.iter().all(|r| r.on || r.held.is_some()),
        some_on: rows.iter().any(|r| r.on),
        rows,
        line,
        of: ready.picks.len() + held_now.len(),
        new_saves: ready.picks.iter().filter(|p| state(p) == SongState::NewSave).count(),
        left_out: ready.picks.len() - on,
        gone: held_now.iter().filter(|h| is_gone(h)).count(),
        looked: held.is_some(),
        missing: !ready.missing.is_empty(),
    }
}

/// A song of the list, before it's put in words.
enum Line<'a> {
    Goes(&'a SongPick),
    Held(&'a HeldSong),
}

impl Line<'_> {
    fn id(&self) -> u64 {
        match self {
            Line::Goes(p) => p.id,
            Line::Held(h) => h.id,
        }
    }

    fn title(&self) -> &str {
        match self {
            Line::Goes(p) => &p.title,
            Line::Held(h) => &h.title,
        }
    }

    fn newest(&self) -> Option<NaiveDateTime> {
        match self {
            Line::Goes(p) => p.newest,
            Line::Held(h) => h.newest,
        }
    }
}

/// The song panel's "Backed up" line for a song you unticked on the Backup page.
pub const SONG_OFF_LINE: &str = "Left out of backups (unticked on the Backup page)";

/// The level at a place on the How much switch.
pub fn level_at(i: usize) -> Level {
    match i {
        0 => Level::Full,
        2 => Level::Essentials,
        _ => Level::Slim,
    }
}

/// One line of "Left out, and why".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOutLine {
    pub why: LeftOut,
    pub files: usize,
    pub bytes: u64,
}

/// The plan's left-out files by reason, with those your ticks leave out, biggest first.
pub fn left_out_lines(plan: &Plan, choices: &Choices) -> Vec<LeftOutLine> {
    let mut by: Vec<LeftOutLine> = Vec::new();
    let ticked = choices.left_out().map(|(i, why)| (why, plan.copy[i].size));
    for (why, size) in plan.left_out.iter().map(|s| (s.why, s.file.size)).chain(ticked) {
        match by.iter_mut().find(|l| l.why == why) {
            Some(l) => {
                l.files += 1;
                l.bytes = l.bytes.saturating_add(size);
            }
            None => by.push(LeftOutLine { why, files: 1, bytes: size }),
        }
    }
    by.sort_by_key(|l| std::cmp::Reverse(l.bytes));
    by
}

/// "1,204".
pub fn thousands(n: usize) -> String {
    crate::songs::thousands(n)
}

/// Where a level is on the How much switch ([`level_at`]).
pub fn level_index(level: Level) -> usize {
    match level {
        Level::Full => 0,
        Level::Slim => 1,
        Level::Essentials => 2,
    }
}

/// What How much means: its tooltip.
pub const HOW_MUCH: &str = "Full: every save and sound in your folders. The biggest backup.\n\
    Slim: leaves out big audio no song uses, and big saves from the middle of a sitting. Every small save goes.\n\
    Essentials: each song's last save of a day, big changes and the saves you mark, with the samples they use.\n\
    The newest save of each song always goes.";

/// What Format means: its tooltip.
pub const FORMATS: &str = "Plain folders: open it in Explorer without the app. A small file that's replaced is kept \
    as an older version.\n\
    Zip per song: one zip per song, with its saves. The samples songs use go beside them as plain files, each stored \
    once.\n\
    Changing it copies your songs again. The copies in the format before go to Older versions.";

/// What stands in the song list's place when it shows no songs, or "" when it does.
pub fn no_songs(list: &SongList, state: State) -> &'static str {
    match state {
        _ if !list.rows.is_empty() => "",
        State::NoDrive => "Pick a backup drive first",
        // A song you deleted may be on the backup, which hasn't been looked at (yet).
        State::NotThere if !list.looked => "Not in your folders. Plug the backup in to look there too",
        State::Looking | State::Running if list.of > 0 && !list.looked => "Not in your folders. Looking on the backup…",
        State::CantLook if list.of > 0 && !list.looked => "Not in your folders, and the backup couldn't be read",
        _ if list.of > 0 => "No songs match",
        State::NoFolders => "Turn on a folder with songs in it",
        State::Looking | State::Running => "Looking for your songs…",
        State::CantLook => "Couldn't look for your songs",
        _ if list.missing => "The folder your songs are in isn't plugged in",
        _ => "No songs in these folders",
    }
}

/// "1.4 of 2.2 GB", or "820 MB of 2.2 GB" when the two aren't in the same unit.
pub fn bytes_of(done: u64, of: u64) -> String {
    let (done, of) = (size_text(done), size_text(of));
    match (done.split_once(' '), of.split_once(' ')) {
        (Some((n, unit)), Some((_, same))) if unit == same => format!("{n} of {of}"),
        _ => format!("{done} of {of}"),
    }
}

/// A backup's drive as its problems name it: "J:" for a drive with a letter, else the folder's own name.
pub fn drive_label(backup: &Path) -> String {
    let text = backup.display().to_string();
    match text.get(..2) {
        Some(letter) if letter.ends_with(':') => letter.to_owned(),
        _ => backup.file_name().map_or(text.clone(), |n| n.to_string_lossy().into_owned()),
    }
}

/// The longest a backup's folder is written on its button.
const SHORT_PLACE: usize = 26;

/// A backup's folder as its button names it: whole when it's short, else its drive and its own name
/// ("E:\\…\\Music Backup"), cut when even that's too long.
pub fn short_place(backup: &Path) -> String {
    let text = backup.display().to_string();
    if text.chars().count() <= SHORT_PLACE {
        return text;
    }
    let slash = if text.contains('\\') { '\\' } else { '/' };
    let mut parts = text.split(slash).filter(|p| !p.is_empty());
    let (first, last) = (parts.next().unwrap_or_default(), parts.next_back().unwrap_or_default());
    let room = SHORT_PLACE.saturating_sub(first.chars().count() + 3).max(8);
    let name = match last.chars().count() {
        n if n <= room => last.to_owned(),
        _ => format!("{}…", last.chars().take(room - 1).collect::<String>()),
    };
    let start = if text.starts_with(slash) { slash.to_string() } else { String::new() };
    format!("{start}{first}{slash}…{slash}{name}")
}

/// "today 23:40", "yesterday 09:05", "Saturday 23:40", "12 Oct 23:40", and "12 Oct 2019" for another year.
pub fn when_text(when: NaiveDateTime, now: NaiveDateTime) -> String {
    let days = (now.date() - when.date()).num_days();
    let time = when.format("%H:%M");
    match days {
        0 => format!("today {time}"),
        1 => format!("yesterday {time}"),
        2..=6 => format!("{} {time}", when.format("%A")),
        _ if when.year() != now.year() => when.format("%-d %b %Y").to_string(),
        _ => format!("{} {time}", when.format("%-d %b")),
    }
}

/// How the plan finds the saves that are copies of another: only Slim leaves a copy out of the backup, so only Slim
/// reads again each save the kept prints call a copy before leaving it out. Full keeps every save, and Essentials leaves
/// out every save that isn't a milestone whatever it copies, so they go by the kept prints and read nothing again (the
/// prints are still kept up to date for Slim).
fn compare_for(level: Level, prints: Option<&Prints>) -> Compare<'_> {
    match prints {
        Some(prints) if level == Level::Slim => Compare::Confirmed(prints),
        Some(prints) => Compare::Remembered(prints),
        None => Compare::Afresh,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slim_reads_a_copy_again_before_leaving_it_out() {
        let prints = Prints::default();
        assert!(matches!(compare_for(Level::Slim, Some(&prints)), Compare::Confirmed(_)));
        assert!(matches!(compare_for(Level::Full, Some(&prints)), Compare::Remembered(_)));
        assert!(matches!(compare_for(Level::Essentials, Some(&prints)), Compare::Remembered(_)));
        assert!(matches!(compare_for(Level::Slim, None), Compare::Afresh));
    }

    #[test]
    fn only_the_temporary_names_write_whole_gives_are_its_parts() {
        assert!(is_whole_part_of(&part_name(SETTINGS_FILE, 4120, 0), SETTINGS_FILE));
        assert!(is_whole_part_of(&part_name(SONGS_FILE, u32::MAX, u64::MAX), SONGS_FILE));
        assert!(is_whole_part_of("backup.txt.1-22.mo-part", SETTINGS_FILE));
        for not in [
            "backup.txt",
            "backup.txt.mo-part",
            "backup.txt.mo-part.bak",
            "backup.txt.1-2.mo-part.bak",
            "backup.txt.old.mo-part",
            "backup.txt.4120.mo-part",
            "backup.txt.4120-.mo-part",
            "backup.txt.-0.mo-part",
            "backup.txt.41a-0.mo-part",
            "backup.txt.1-2-3.mo-part",
            "backup.txt.+1-2.mo-part",
            "backup.txt4120-0.mo-part",
            "my backup.txt.1-2.mo-part",
            "backup-songs.txt.1-2.mo-part",
            "backup.txt.1-2.mo-part-3",
        ] {
            assert!(!is_whole_part_of(not, SETTINGS_FILE), "{not}");
        }
    }

    #[test]
    fn settings_keep_through_their_file() {
        let s = Settings {
            drive: Some(PathBuf::from(r"E:\Music Backup")),
            level: Level::Essentials,
            format: Format::Zips,
            folders: vec![
                Folder { path: PathBuf::from(r"I:\Samples"), mode: Mode::Slimmed },
                Folder { path: PathBuf::from(r"K:\Bitwig Studio\Library"), mode: Mode::Whole },
            ],
            last_run: Some(LastRun {
                when: NaiveDateTime::parse_from_str("2026-11-01 03:40:00", "%Y-%m-%d %H:%M:%S").unwrap_or_default(),
                ok: false,
                only_away: true,
                line: "3,881 checked\t· 12 new".to_owned(),
            }),
            skip_songs: [7, 42].into_iter().collect(),
            forgotten: [PathBuf::from(r"N:\Splice")].into_iter().collect(),
            ..Settings::default()
        };
        let dir = std::env::temp_dir().join(format!("mo-backup-settings-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_default();
        let path = dir.join(SETTINGS_FILE);
        s.save(&path).unwrap_or_default();
        let back = Settings::load(&path);
        assert_eq!(back.drive, s.drive);
        assert_eq!(back.level, Level::Essentials);
        assert_eq!(back.format, Format::Zips);
        assert_eq!(back.folders, s.folders);
        assert_eq!(back.skip_songs, s.skip_songs, "the songs you unticked stay unticked");
        assert_eq!(back.forgotten, s.forgotten);
        let run = back.last_run.unwrap();
        assert_eq!((run.ok, run.only_away, run.line.as_str()), (false, true, "3,881 checked · 12 new"));
        assert_eq!(Settings::load(&dir.join("none.txt")), Settings::default());
    }

    /// Joining a song to one you unticked, or splitting it, leaves each save going as it did.
    #[test]
    fn a_song_joined_to_one_that_doesn_t_go_still_goes() {
        let song = |ids: &[i64]| {
            let saves: Vec<mo_library::Save> = ids
                .iter()
                .map(|&id| mo_library::Save { id, name: format!("Beat_{id}"), ..mo_library::Save::default() })
                .collect();
            mo_library::songs::group_songs(
                &saves,
                &mo_library::SongChoices::default(),
                &mo_formats::dates::RealDates::now(),
            )
            .remove(0)
        };
        let mut s = Settings::default();
        let (apart, joined) = ([song(&[2, 3]), song(&[5, 6]), song(&[9])], [song(&[2, 3, 5, 6]), song(&[9])]);
        assert!(s.ticks_after(&apart, &joined).is_empty(), "every song goes: nothing to change");
        s.set_songs([2, 9], false);
        assert_eq!(s.ticks_after(&apart, &joined), [(2, true)], "5 and 6 went, so the song they're in goes");
        s.set_songs([5], false);
        assert!(s.ticks_after(&apart, &joined).is_empty(), "neither went");

        // One that doesn't go, split: neither part does, whichever has its first save; a save new since changes nothing.
        let mut s = Settings::default();
        s.set_songs([2], false);
        assert_eq!(s.ticks_after(&joined, &[song(&[2]), song(&[3, 5, 6, 7]), song(&[9])]), [(3, false)]);
        assert!(s.ticks_after(&joined, &[song(&[2, 3, 5, 6, 7]), song(&[8]), song(&[9])]).is_empty());
    }

    #[test]
    fn folders_are_added_once_and_removed_by_place() {
        let mut s = Settings::default();
        s.add_folder(PathBuf::from("/music"));
        s.add_folder(PathBuf::from("/music"));
        s.add_folder(PathBuf::from("/samples"));
        assert_eq!(s.folders.len(), 2);
        s.set_mode(1, Mode::Whole);
        assert_eq!(s.folders[1].mode, Mode::Whole);
        // Off and on again, through its file too: as it was.
        s.set_on(1, false);
        s.set_on(0, false);
        assert!(!s.any_on());
        let dir = std::env::temp_dir().join(format!("mo-backup-on-again-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        s.save(&dir.join(SETTINGS_FILE)).unwrap();
        s = Settings::load(&dir.join(SETTINGS_FILE));
        fs::remove_dir_all(&dir).unwrap();
        s.set_on(0, true);
        s.set_on(1, true);
        assert_eq!((s.folders[0].mode, s.folders[1].mode), (Mode::Slimmed, Mode::Whole));
        assert!(s.whole_when_on.is_empty());
        s.remove_folder(0);
        s.remove_folder(9);
        assert_eq!(s.folders.len(), 1);
    }

    #[test]
    fn sample_paths_are_made_whole_where_they_can_be() {
        assert_eq!(sample_file(r"I:\Samples\Kick.wav", r"I:\Song"), Some(PathBuf::from(r"I:\Samples\Kick.wav")));
        assert_eq!(sample_file("/s/Kick.wav", "/song"), Some(PathBuf::from("/s/Kick.wav")));
        assert_eq!(sample_file("Samples/Kick.wav", "/song"), Some(Path::new("/song").join("Samples/Kick.wav")));
        assert_eq!(sample_file("Kick.wav", "/song"), None);
    }

    #[test]
    fn a_long_place_keeps_its_drive_and_its_own_name() {
        let short = |p: &str| short_place(Path::new(p));
        assert_eq!(short(r"J:\Backup"), r"J:\Backup");
        assert_eq!(short(r"E:\Things of mine\Studio\Music Backup"), r"E:\…\Music Backup");
        assert_eq!(short("/media/someone/Big Drive/Music Backup"), "/media/…/Music Backup");
        let cut = short(r"E:\Studio\A very long name for a backup folder");
        assert_eq!((cut.as_str(), cut.chars().count()), (r"E:\…\A very long name for…", SHORT_PLACE));
    }

    #[test]
    fn a_song_list_without_songs_says_why() {
        let mut list = SongList::default();
        assert_eq!(no_songs(&list, State::NoDrive), "Pick a backup drive first");
        assert_eq!(no_songs(&list, State::Looking), "Looking for your songs…");
        assert_eq!(no_songs(&list, State::New), "No songs in these folders");
        list.of = 214;
        assert_eq!(no_songs(&list, State::New), "No songs match");
        assert!((0..3).all(|i| level_index(level_at(i)) == i));
    }

    #[test]
    fn the_save_a_song_opens_is_its_own_or_the_copy_of_it() {
        // Named as the library names them on Windows, whatever the slashes mean here.
        let save = |folder: &str, name: &str, size: i64| mo_library::Save {
            path: format!(r"{folder}\{name}.flp"),
            name: name.to_owned(),
            daw: "FL Studio".to_owned(),
            size,
            note_count: 10,
            length_bars: 8,
            track_count: 3,
            ..mo_library::Save::default()
        };
        let song = Song {
            name: "Night Drive".to_owned(),
            latest: save(r"D:\Songs", "Night Drive_3", 300),
            older: vec![save(r"D:\Songs", "Night Drive_2", 200)],
            key: "night drive".to_owned(),
            joined: Box::default(),
            copies: vec![save(r"E:\Copy", "Night Drive_2", 200), save(r"E:\Copy", "Night Drive_3", 300)],
        };
        let own: Vec<&mo_library::Save> = song.saves().collect();
        let copies: Vec<&mo_library::Save> = song.copies.iter().collect();
        assert_eq!(opens_of(&song, true, &own), Some(r"D:\Songs\Night Drive_3.flp"));
        assert_eq!(opens_of(&song, false, &copies), Some(r"E:\Copy\Night Drive_3.flp"));
        // Only a save the walk found (one in a folder that's off isn't).
        assert_eq!(opens_of(&song, true, &own[1..]), None);
        assert_eq!(opens_of(&song, false, &copies[..1]), None);
        // A save the library can't tell apart from others has no copy it can name.
        let unknown = Song { latest: mo_library::Save { note_count: -1, ..song.latest.clone() }, ..song.clone() };
        assert_eq!(opens_of(&unknown, false, &copies), None);
    }

    #[test]
    fn big_changes_come_from_what_the_library_knows() {
        let t = |h: u32| chrono::NaiveDate::from_ymd_opt(2026, 3, 14).unwrap().and_hms_opt(h, 0, 0).unwrap();
        let save = |n: u32, tracks: i32, bars: i32| mo_library::Save {
            path: format!("/s/{n}.flp"),
            modified: t(n),
            track_count: tracks,
            length_bars: bars,
            plugin_count: 4,
            sample_count: 10,
            ..mo_library::Save::default()
        };
        let a = save(1, 4, 16);
        let b = save(2, 9, 16); // five tracks more: big
        let c = save(3, -1, 40); // tracks unknown; 24 bars longer: big
        let mut broken = save(4, 0, -1);
        broken.plugin_count = 0;
        broken.error = Some("damaged".into()); // couldn't be read: says nothing
        let found = plan::big_changes(&shapes(&[&a, &b, &c, &broken]));
        assert_eq!(found, ["/s/2.flp", "/s/3.flp"]);
    }

    #[test]
    fn each_song_says_when_it_last_went() {
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").unwrap();
        let now = t("2026-11-01 12:00:00");
        let drive = Path::new("E:\\Backup");
        let mut b = BackedUp::default();
        b.add(drive, &[(7, t("2026-10-31 22:15:03.250")), (9, t("2026-10-20 10:00:00"))], t("2026-11-01 09:30:00"));
        let file = std::env::temp_dir().join(format!("mo-backup-songs-{}.txt", std::process::id()));
        b.save(&file).unwrap();
        let back = BackedUp::load(&file);
        let _ = fs::remove_file(&file);
        assert_eq!(back, b, "the list keeps through its file, to the part of a second");

        let d = Some(drive);
        assert_eq!(b.song_line(d, 7, t("2026-10-31 22:15:03.250"), now), "Backed up today 09:30");
        assert_eq!(
            b.song_line(d, 7, t("2026-11-01 11:00:00"), now),
            "Newest save not backed up yet · last backed up today 09:30"
        );
        assert_eq!(b.song_line(d, 8, now, now), "Not backed up yet");
        assert_eq!(b.song_line(None, 7, now, now), "", "quiet until a backup drive is picked");
        assert_eq!(b.song_line(Some(Path::new("F:\\Other")), 7, now, now), "Not backed up yet");

        // A later run that didn't reach song 9 keeps its line; a new drive starts again.
        b.add(drive, &[(7, t("2026-11-01 11:00:00"))], t("2026-11-01 11:30:00"));
        assert_eq!(b.songs.len(), 2);
        b.add(Path::new("F:\\Other"), &[(9, t("2026-10-20 10:00:00"))], t("2026-11-01 11:45:00"));
        assert_eq!(b.songs.len(), 1);
    }

    #[test]
    fn times_read_as_people_say_them() {
        let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap_or_default();
        let now = at("2026-11-01 10:00:00");
        assert_eq!(when_text(at("2026-11-01 08:05:00"), now), "today 08:05");
        assert_eq!(when_text(at("2026-10-31 23:40:00"), now), "yesterday 23:40");
        assert_eq!(when_text(at("2026-10-28 23:40:00"), now), "Wednesday 23:40");
        assert_eq!(when_text(at("2026-10-12 23:40:00"), now), "12 Oct 23:40");
    }
}
