//! One backup run: the plan's files onto the backup drive, by your ticks, and how it went in words.
//!
//! With a zip per song, the songs go first (the whole-app review of 22 Dec, ZA#0: they went last, so on a drive that
//! filled up with samples no song was backed up at all), and the plain files after them. A file a song's zip held
//! before that goes as a plain file now stays in the zip until its plain copy is there; then the song is packed again
//! without it.
//!
//! Before anything is copied, a run looks at what's new ([`super::News`]). A drive that hasn't room for all of it is
//! never a reason not to run (Solomon, 22 Dec 2026: refused, not even the day's saves went): what matters most goes
//! first ([`ranks`]: the songs' saves, then what they use, then the rest), and the run ends before the drive is quite
//! full, saying what's on it and how much didn't fit. After everything went, copies in the format you don't use any more
//! go to Older versions (`mo_backup::switch`).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use chrono::{Local, NaiveDateTime};
use mo_backup::copy::{self, Order, Outcome, Step};
use mo_backup::gone::Holdings;
use mo_backup::index::Index;
use mo_backup::pack::{Packed, PackedSong, Packer, Plain, ZipList, lists, settle_names};
use mo_backup::room::Room;
use mo_backup::switch;
use mo_formats::case;
use mo_library::scan::daw_of;
use mo_space::folder_move::{Drives, SystemDrives};
use mo_space::size::{FileEntry, size_text};

use super::live::Meter;
use super::{
    Choices, Format, LastRun, Live, News, Prepared, Settings, SongFiles, StaysOut, Telling, There, bytes_of, listed,
    log_some, thousands,
};
use crate::songs::plural;

/// Where a run is, for the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Finding out what goes and what's new.
    Looking,
    /// What it found new, of the plan it was given: once, before it copies anything.
    Looked(Arc<News>),
    Going(Live),
}

impl Progress {
    /// How far along, 0 to 1, when that's known.
    pub fn done(&self) -> f32 {
        match self {
            Progress::Looking | Progress::Looked(_) => 0.0,
            Progress::Going(live) => live.done(),
        }
    }

    pub fn line(&self) -> String {
        match self {
            Progress::Looking | Progress::Looked(_) => "Looking for what's new…".to_owned(),
            Progress::Going(live) => {
                let mut line = format!(
                    "Backing up, {:.0}% · {} of {} new files · {}",
                    (self.done() * 100.0).floor(),
                    thousands(live.files_done),
                    thousands(live.files_of),
                    bytes_of(live.bytes_done, live.bytes_of)
                );
                if !live.left.is_empty() {
                    line.push_str(&format!(" · {}", live.left));
                }
                line
            }
        }
    }
}

/// How a run went, and the songs whose newest save reached the drive in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub last: LastRun,
    /// Each song's id and the time of its newest save that went (or was already there and checked).
    pub went: Vec<(u64, NaiveDateTime)>,
    /// How many files went to Older versions (the Older versions card is read again only when some did).
    pub kept_older: usize,
    /// It got to its end, whatever couldn't go. One that didn't (stopped, a full drive) is only a try
    /// ([`Settings::note_run`]).
    pub finished: bool,
    /// The backup drive filled up: how many bytes of what's new didn't fit (or weren't tried after that).
    pub didnt_fit: Option<u64>,
    /// There was nothing on the backup as it began: it's a new one, or was wiped, and what was noted of it before isn't
    /// about this one ([`Settings::note_run`]).
    pub was_empty: bool,
    /// What couldn't go, and why: the first [`MOST_PROBLEMS`] of `problems_of`.
    pub problems: Vec<Problem>,
    pub problems_of: usize,
}

/// A file that couldn't be backed up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub path: PathBuf,
    pub why: String,
}

/// The most problems a run keeps for the page's list: a drive that fails can refuse 200,000 files, all for one reason.
const MOST_PROBLEMS: usize = 500;

impl Ran {
    /// A run that ended with nothing backed up.
    fn nothing(last: LastRun) -> Ran {
        Ran {
            last,
            went: Vec::new(),
            kept_older: 0,
            finished: false,
            didnt_fit: None,
            was_empty: false,
            problems: Vec::new(),
            problems_of: 0,
        }
    }

    /// A run that couldn't work out what goes (the library couldn't be read, it was stopped while looking): nothing
    /// went.
    pub fn not_looked(when: NaiveDateTime, why: &str) -> Ran {
        let line = if why == "Stopped" { "Stopped before anything was copied".to_owned() } else { why.to_owned() };
        Ran::nothing(LastRun { when, ok: false, only_away: false, line })
    }

    /// A run that broke part way, at `when`: nothing counts as gone, so the next run checks everything again.
    pub fn broke(when: NaiveDateTime) -> Ran {
        let line = "The backup stopped part way on something it didn't expect (the log says what). The next run checks it all again."
            .to_owned();
        Ran::nothing(LastRun { when, ok: false, only_away: false, line })
    }
}

/// Why a run can't start with these settings, asked before the long look through your folders (ZA#9): no backup picked,
/// its drive isn't there, or its folder isn't. Asks the drive: never on the window's thread.
pub fn not_there(settings: &Settings) -> Option<String> {
    match settings.drive.as_deref() {
        None => Some("No backup drive picked".to_owned()),
        Some(backup) => There::of(backup).line(backup),
    }
}

/// Left free on the backup drive, beside room for the backup's own record: for its folders and small lists, and as a
/// drive filled to the last byte makes the system stumble.
const LEFT_FREE: u64 = 8 << 20;

/// Copies the plan to the drive (or, for the zip format, packs each song and copies the rest), and says how it went.
/// On the app's copying pool ([`crate::background::on_copy_pool`]), never on the window's thread; `progress` is told
/// from any of its threads, at most ten times a second. A run that stops part way still says which songs went before it
/// stopped.
pub fn run(prepared: &Prepared, settings: &Settings, stop: &AtomicBool, progress: Telling<'_>) -> Ran {
    run_on(prepared, settings, &SystemDrives, stop, progress)
}

/// [`run`], asking `drives` about the backup drive's room (tests stand in another drive).
pub fn run_on(
    prepared: &Prepared,
    settings: &Settings,
    drives: &dyn Drives,
    stop: &AtomicBool,
    progress: Telling<'_>,
) -> Ran {
    let when = Local::now().naive_local();
    if let Some(why) = not_there(settings) {
        return Ran::not_looked(when, &why);
    }
    let Some(backup) = settings.drive.as_deref() else { return Ran::not_looked(when, "No backup drive picked") };
    progress(Progress::Looking);
    let choices = Choices::of(prepared, settings);
    // Only for the look: a big backup's lists take tens of MB, which the copying doesn't need.
    let mut holdings = Holdings::default();
    let news = match super::look(prepared, settings, &mut holdings, drives, stop) {
        Ok(news) => news,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ran::not_looked(when, "Stopped"),
        Err(e) => {
            // The run asks each file itself; only the numbers aren't known.
            crate::log::warning(
                "Backup",
                &format!("Couldn't read what's on the backup, so every file is checked: {e}"),
            );
            News::default()
        }
    };
    let news = Arc::new(news);
    progress(Progress::Looked(Arc::clone(&news)));
    let before = Before::of(prepared, settings, &choices, backup, &holdings);
    drop(holdings);
    let room = Room::new(LEFT_FREE, || drives.free(backup));
    let mut going = Going {
        prepared,
        settings,
        backup,
        // This run's older versions go in a folder named after the minute it began, as the Older versions card reads
        // them.
        options: copy::Options::new(mo_backup::older::stamp(when)),
        stop,
        meter: Meter::new(prepared, &news, &choices, progress),
        news: &news,
        room: &room,
        ranks: ranks(prepared, &choices),
        stays_out: StaysOut::of(prepared, &choices),
        choices,
        failed: HashSet::new(),
        there: vec![false; prepared.plan.copy.len()],
        plain: prepared.plan.copy.iter().map(|_| AtomicU8::new(NOT_PLAIN)).collect(),
        songs_done: 0,
        songs_of: 0,
        plain_songs: 0,
        damaged: 0,
        kept_older: 0,
        switched: 0,
        new_or_changed: 0,
        checked: 0,
        problems: Vec::new(),
        doubtful: Vec::new(),
        record_note: None,
        from_memory: false,
    };
    going.meter.say();
    let end = match settings.format {
        Format::Folders => {
            let all: Vec<usize> = going.choices.going().collect();
            going.copy(all)
        }
        Format::Zips => going.zips(),
    }
    .and_then(|()| going.switch_format(&before));
    going.meter.say();
    let last = match end {
        Ok(()) => going.finished(when),
        Err(end) => LastRun { when, ok: false, only_away: false, line: going.ended_early(end) },
    };
    going.note_in_log();
    let went = prepared
        .picks
        .iter()
        .filter(|p| p.newest_at.is_some_and(|i| going.there[i]))
        .filter_map(|p| Some((p.id, p.newest?)))
        .collect();
    let didnt_fit = matches!(end, Err(End::Full)).then(|| going.not_there().1);
    let problems_of = going.problems.len();
    let mut problems = going.problems;
    problems.truncate(MOST_PROBLEMS);
    Ran {
        last,
        went,
        kept_older: going.kept_older + going.switched,
        finished: end.is_ok(),
        didnt_fit,
        was_empty: news.nothing_there(),
        problems,
        problems_of,
    }
}

/// When a file goes: its stage ([`SAVES`], [`USED`], [`REST`]), and in it, the song worked on last before one from
/// years ago.
type Rank = (u8, u32);

/// The saves of the songs that go, and every other save.
const SAVES: u8 = 0;
/// What those songs use.
const USED: u8 = 1;
/// Everything else.
const REST: u8 = 2;

/// Each file's rank, by place in the plan.
fn ranks(prepared: &Prepared, choices: &Choices) -> Vec<Rank> {
    let copy = &prepared.plan.copy;
    let mut ranks: Vec<Rank> = copy
        .iter()
        .map(|f| (if daw_of(&f.path.to_string_lossy()).is_some() { SAVES } else { REST }, u32::MAX))
        .collect();
    for (n, song) in (0u32..).zip(prepared.parts.iter().filter(|s| choices.song_goes(s.id))) {
        for (stage, files) in [(SAVES, &song.saves), (USED, &song.uses)] {
            for &i in files {
                if let Some(rank) = ranks.get_mut(i) {
                    *rank = (*rank).min((stage, n));
                }
            }
        }
    }
    ranks
}

/// What the backup had in the other format before a run.
struct Before {
    /// Files (by place in the plan) going into zips now that it also has as plain ones.
    also_plain: Vec<usize>,
    /// Songs going as plain files now that it has a zip of.
    zipped: HashSet<u64>,
}

impl Before {
    fn of(prepared: &Prepared, settings: &Settings, choices: &Choices, backup: &Path, holdings: &Holdings) -> Before {
        let songs = prepared.songs.iter().filter(|s| choices.song_goes(s.id));
        match settings.format {
            Format::Folders => {
                let has: HashSet<u64> = holdings.zips().iter().filter_map(|z| z.song).collect();
                Before { also_plain: Vec::new(), zipped: songs.map(|s| s.id).filter(|id| has.contains(id)).collect() }
            }
            Format::Zips => {
                let mut files: Vec<usize> =
                    songs.flat_map(|s| s.files.iter().copied()).filter(|&i| choices.goes(i)).collect();
                files.sort_unstable();
                files.dedup();
                let paths: Vec<&Path> = files.iter().map(|&i| prepared.plan.copy[i].path.as_path()).collect();
                let also_plain = switch::also_plain(backup, &paths, holdings).into_iter().map(|n| files[n]).collect();
                Before { also_plain, zipped: HashSet::new() }
            }
        }
    }
}

/// Why a run ended before everything went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Stopped,
    /// The backup drive filled up.
    Full,
    /// It went away part way.
    Gone,
    /// It wasn't there.
    NotThere,
}

impl End {
    /// Why, in words.
    fn line(self) -> String {
        match self {
            End::Stopped => "Stopped",
            End::Full => "The backup drive is full",
            End::Gone => "The backup drive went away part way",
            End::NotThere => "The backup drive isn't there",
        }
        .to_owned()
    }
}

/// How a file is going as a plain one: it isn't, it will in this run, it's there.
const NOT_PLAIN: u8 = 0;
const GOES_PLAIN: u8 = 1;
const THERE_PLAIN: u8 = 2;

/// A run on its way: what it has to do, and what it has done.
struct Going<'a> {
    prepared: &'a Prepared,
    settings: &'a Settings,
    backup: &'a Path,
    choices: Choices,
    options: copy::Options,
    stop: &'a AtomicBool,
    meter: Meter<'a>,
    /// What was new when it began.
    news: &'a News,
    room: &'a Room<'a>,
    ranks: Vec<Rank>,
    stays_out: StaysOut,
    /// By place in the plan: couldn't go, for a reason of its own.
    failed: HashSet<usize>,
    /// By place in the plan: safely on the backup now.
    there: Vec<bool>,
    /// By place in the plan: how it's going as a plain file ([`NOT_PLAIN`], [`GOES_PLAIN`], [`THERE_PLAIN`]). The
    /// packer asks it of files a song's zip held before.
    plain: Arc<[AtomicU8]>,
    songs_done: usize,
    songs_of: usize,
    /// Songs whose zip couldn't be made, so their files went as plain ones.
    plain_songs: usize,
    /// Files gone from your folders that are damaged in a song's zip.
    damaged: usize,
    /// Replaced files kept in Older versions.
    kept_older: usize,
    /// Copies in the format before that went there.
    switched: usize,
    checked: usize,
    new_or_changed: usize,
    problems: Vec<Problem>,
    /// Saves that look spoilt now, whose copy from before was kept.
    doubtful: Vec<PathBuf>,
    /// Why the backup's record couldn't be saved.
    record_note: Option<String>,
    /// A new copy or zip was checked against the computer's memory of it: the drive wouldn't be read past it.
    from_memory: bool,
}

impl<'a> Going<'a> {
    fn file(&self, i: usize) -> &'a FileEntry {
        &self.prepared.plan.copy[i]
    }

    /// Copies files (by place in the plan) as plain ones, what matters most first, and counts what happened.
    fn copy(&mut self, mut list: Vec<usize>) -> Result<(), End> {
        if list.is_empty() {
            return Ok(());
        }
        list.sort_by_key(|&i| (self.ranks[i], i));
        let stages: Vec<u8> = list.iter().map(|&i| self.ranks[i].0).collect();
        let order = Order { stages: Some(&stages), room: Some(self.room) };
        let files: Vec<&FileEntry> = list.iter().map(|&i| self.file(i)).collect();
        let meter = &self.meter;
        let tell = |n: usize, step: Step<'_>| meter.step(list[n], step);
        let Ok(report) = copy::run_telling(&files, self.backup, &self.options, order, &tell, self.stop) else {
            return Err(End::NotThere);
        };
        self.from_memory |= report.checked_from_memory;
        self.doubtful.extend(report.doubtful);
        for (&i, l) in list.iter().zip(&report.lines) {
            match &l.outcome {
                Outcome::New | Outcome::Updated { .. } => self.new_or_changed += 1,
                Outcome::UpToDate => {}
                Outcome::Failed(why) => {
                    self.failed.insert(i);
                    self.problems.push(Problem { path: l.source.clone(), why: why.clone() });
                    continue;
                }
                Outcome::NotReached => continue,
            }
            self.kept_older += usize::from(l.outcome == Outcome::Updated { kept_older: true });
            self.checked += 1;
            self.there[i] = true;
            self.plain[i].store(THERE_PLAIN, Ordering::Relaxed);
        }
        // The latest copy's word on the record is the one that counts: it holds everything before it too.
        self.record_note = report.record_not_saved;
        if report.stopped {
            Err(End::Stopped)
        } else if report.full {
            Err(End::Full)
        } else if report.gone {
            Err(End::Gone)
        } else {
            Ok(())
        }
    }

    /// Everything that isn't in a song's zip goes as plain files: whole folders, files no song owns (presets, MIDI
    /// packs), and sounds (samples, multisamples, wavetables: `plan::goes_plain`), stored once.
    fn zips(&mut self) -> Result<(), End> {
        let prepared = self.prepared;
        // A song that stays out gets no zip; one that goes, only what goes of it.
        let mut songs: Vec<(&SongFiles, Vec<usize>)> = prepared
            .songs
            .iter()
            .filter(|s| self.choices.song_goes(s.id))
            .map(|s| (s, s.files.iter().copied().filter(|&i| self.choices.goes(i)).collect::<Vec<usize>>()))
            .filter(|(_, files)| !files.is_empty())
            .collect();
        // The songs you worked on last go first: should the drive fill up, they're the ones that went.
        let newest: HashMap<u64, NaiveDateTime> =
            prepared.picks.iter().filter_map(|p| Some((p.id, p.newest?))).collect();
        songs.sort_by_key(|(s, _)| (std::cmp::Reverse(newest.get(&s.id).copied()), s.id));
        let mut zipped = vec![false; prepared.plan.copy.len()];
        for &i in songs.iter().flat_map(|(_, files)| files) {
            zipped[i] = true;
        }
        let mut plain: Vec<usize> = self.choices.going().filter(|&i| !zipped[i]).collect();
        self.songs_of = songs.len();

        for &i in &plain {
            self.plain[i].store(GOES_PLAIN, Ordering::Relaxed);
        }

        let found = self.zips_there()?;
        let titles: Vec<(&str, u64)> = songs.iter().map(|(s, _)| (s.title.as_str(), s.id)).collect();
        let names = settle_names(&titles, &found);
        drop(found);
        let packer = self.packer()?;

        // Songs whose zip couldn't be made: their files go as plain ones instead, so none is left out of the run.
        let mut unzipped: Vec<usize> = Vec::new();
        // Songs whose zip keeps something only until its plain copy is there.
        let mut waiting: Vec<usize> = Vec::new();
        // One whose zip doesn't fit (it's made whole beside the one before) doesn't keep the songs after it out: theirs
        // may well fit. Nothing else goes then.
        let mut full = false;
        for (n, (song, files)) in songs.iter().enumerate() {
            let packed = match self.pack(&packer, song, files, &names[n]) {
                Err(End::Full) => {
                    full = true;
                    continue;
                }
                packed => packed?,
            };
            match packed {
                Some(done) => {
                    if done.waiting > 0 {
                        waiting.push(n);
                    }
                    self.songs_done += 1;
                }
                None => unzipped.push(n),
            }
        }
        if full {
            self.from_memory |= packer.checked_from_memory();
            return Err(End::Full);
        }
        for &n in &unzipped {
            // As the plan has them; one renamed or deleted since the plan was made can't go, and says so.
            for &i in &songs[n].1 {
                if self.file(i).path.is_file() {
                    self.plain[i].store(GOES_PLAIN, Ordering::Relaxed);
                    plain.push(i);
                } else {
                    let why = "Not there now (renamed or deleted since the plan)".to_owned();
                    self.failed.insert(i);
                    self.problems.push(Problem { path: self.file(i).path.clone(), why });
                }
            }
        }
        self.plain_songs = unzipped.len();
        self.from_memory |= packer.checked_from_memory();
        self.copy(plain)?;
        for n in waiting {
            let (song, files) = &songs[n];
            // Nothing's lost when it can't be done now, for want of room say: everything's on the backup, the zip stays
            // as it is, and the next run asks again.
            match self.pack(&packer, song, files, &names[n]) {
                Ok(_) | Err(End::Full) => {}
                Err(end) => return Err(end),
            }
        }
        self.from_memory |= packer.checked_from_memory();
        Ok(())
    }

    /// The song zips already on the backup, so no song takes the name of another's (one gone from your folders, say).
    fn zips_there(&self) -> Result<Vec<ZipList>, End> {
        match lists(self.backup, self.stop) {
            Ok(found) => {
                for zip in found.iter().filter(|l| l.song.is_none()) {
                    crate::log::warning(
                        "Backup",
                        &format!(
                            "{} isn't one of the app's song zips, or is damaged: it's left as it is, and no song is \
                             packed in its place",
                            zip.zip.display()
                        ),
                    );
                }
                Ok(found)
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(End::Stopped),
            Err(e) => {
                // Each zip is still only packed over when it's the song's own.
                crate::log::warning("Backup", &format!("Couldn't read the song zips already on the backup: {e}"));
                Ok(Vec::new())
            }
        }
    }

    /// The one packer of the run.
    fn packer(&self) -> Result<Packer<'a>, End> {
        let copy = &self.prepared.plan.copy;
        let plain = Arc::clone(&self.plain);
        // Asked of each file an old zip held that its song no longer lists.
        let index = Index::new(copy.iter().map(|f| mo_space::key(&f.path.to_string_lossy())));
        let packer = Packer::new(self.backup).map_err(|_| End::NotThere)?;
        Ok(packer
            // What a song's zip holds from a folder turned off stays in it.
            .keeping_off(listed(self.settings, self.prepared))
            .keeping_older(self.options.clone())
            .within(self.room)
            .keeping_until_placed(move |p| {
                let key = mo_space::key(&p.to_string_lossy());
                let at = index.find(&key, |i| mo_space::key(&copy[i].path.to_string_lossy()) == key);
                match at.map(|i| plain[i].load(Ordering::Relaxed)) {
                    Some(THERE_PLAIN) => Plain::Placed,
                    Some(GOES_PLAIN) => Plain::Waiting,
                    _ => Plain::No,
                }
            }))
    }

    /// Packs one song. `None` when its zip couldn't be made (the log says why), so its files have to go as plain ones.
    fn pack(
        &mut self,
        packer: &Packer<'_>,
        song: &SongFiles,
        files: &[usize],
        name: &str,
    ) -> Result<Option<PackedSong>, End> {
        let paths: Vec<PathBuf> = files.iter().map(|&i| self.file(i).path.clone()).collect();
        let meter = &self.meter;
        let packed = packer.pack_telling(
            &paths,
            name,
            song.id,
            &|done, of| meter.packing(&song.title, files, done, of),
            self.stop,
        );
        match packed {
            Ok(done) => {
                if let Packed::Written { damaged, .. } = &done.packed {
                    self.new_or_changed += 1;
                    for d in damaged {
                        let what = match d.kept {
                            true => "is damaged in the song's zip: it's kept as it was, but may not open",
                            false => "was on the song's zip's list but isn't in the zip, so there's nothing to keep",
                        };
                        crate::log::warning(
                            "Backup",
                            &format!("{}: {}, gone from your folders, {what}", song.title, d.inside),
                        );
                    }
                    self.damaged += damaged.len();
                }
                self.checked += 1;
                self.kept_older += done.older;
                self.doubtful.extend(done.doubtful.iter().cloned());
                for &i in files {
                    if !std::mem::replace(&mut self.there[i], true) {
                        self.meter.done(i);
                    }
                }
                Ok(Some(done))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(End::Stopped),
            Err(e) if e.kind() == io::ErrorKind::StorageFull => Err(End::Full),
            Err(_) if !self.backup.is_dir() => Err(End::Gone),
            Err(e) => {
                crate::log::warning(
                    "Backup",
                    &format!("{}: its zip couldn't be made ({e}), so its files go as plain folders", song.title),
                );
                Ok(None)
            }
        }
    }

    /// After a change of format, the copies in the one before go to Older versions, now that everything is safely there
    /// in the new one (BK-7). What can't go now goes next time.
    fn switch_format(&mut self, before: &Before) -> Result<(), End> {
        let done = match self.settings.format {
            Format::Zips => {
                let files: Vec<&Path> = before
                    .also_plain
                    .iter()
                    .filter(|&&i| self.zipped(i))
                    .map(|&i| self.file(i).path.as_path())
                    .collect();
                switch::plain_to_older(self.backup, &files, &self.options, self.stop)
            }
            Format::Folders => {
                let songs: HashSet<u64> = self
                    .prepared
                    .songs
                    .iter()
                    .filter(|s| before.zipped.contains(&s.id) && s.files.iter().all(|&i| self.there[i]))
                    .map(|s| s.id)
                    .collect();
                if songs.is_empty() {
                    return Ok(());
                }
                switch::zips_to_older(self.backup, &songs, &self.options, Some(self.room), self.stop)
            }
        };
        match done {
            Ok(done) => {
                self.switched = done.moved;
                if done.moved > 0 || done.left > 0 {
                    let what = if self.settings.format == Format::Zips { "plain copy" } else { "song zip" };
                    let left = if done.left == 0 {
                        String::new()
                    } else {
                        format!(" ({} couldn't be moved yet: changed by hand, or something is in the way)", done.left)
                    };
                    crate::log::info(
                        "Backup",
                        &format!(
                            "The format changed: {} of the one before went to Older versions, {} ({}){left}",
                            crate::song_panel::count_of(done.moved, what),
                            self.options.stamp,
                            size_text(done.bytes)
                        ),
                    );
                }
                Ok(())
            }
            // Everything's backed up; the rest moves next time.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(()),
            Err(_) if !self.backup.is_dir() => Err(End::Gone),
            Err(e) => {
                crate::log::warning("Backup", &format!("Couldn't move the copies of the format before: {e}"));
                Ok(())
            }
        }
    }

    /// Whether a file is safely in a song's zip now (not as a plain file).
    fn zipped(&self, i: usize) -> bool {
        self.there[i] && self.plain[i].load(Ordering::Relaxed) == NOT_PLAIN
    }

    /// Whether the backup has this file as it is now: it went, or it wasn't new.
    fn on_backup(&self, i: usize) -> bool {
        self.there[i] || (self.news.known() && !self.news.is_new(i))
    }

    /// How many files that go aren't on the backup yet, and how many bytes they'd take; not those with a problem of their
    /// own.
    fn not_there(&self) -> (usize, u64) {
        let left = self.choices.going().filter(|&i| !self.on_backup(i) && !self.failed.contains(&i));
        left.fold((0, 0), |(files, bytes), i| {
            (files + 1, bytes.saturating_add(self.news.new_bytes(i, self.file(i).size)))
        })
    }

    /// What a drive that's too small holds of the songs that go: "all 12 songs are on it, with their samples". Empty when
    /// there are none.
    fn songs_on_it(&self) -> String {
        let goes = |list: &[usize]| list.iter().copied().filter(|&i| self.choices.goes(i)).collect::<Vec<usize>>();
        let all_on = |list: &[usize]| list.iter().all(|&i| self.on_backup(i));
        let (mut of, mut on, mut whole) = (0, 0, 0);
        for song in self.prepared.parts.iter().filter(|s| self.choices.song_goes(s.id)) {
            let saves = goes(&song.saves);
            if saves.is_empty() {
                continue;
            }
            of += 1;
            if all_on(&saves) {
                on += 1;
                whole += usize::from(all_on(&goes(&song.uses)));
            }
        }
        // Not while some of what they use stays out: that's not all of their samples.
        let whole =
            whole == of && self.stays_out.samples == 0 && self.stays_out.online == 0 && self.stays_out.away.is_empty();
        match of {
            0 => String::new(),
            1 if on == 1 && whole => "the 1 song is on it, with its samples".to_owned(),
            _ if on == of && whole => format!("all {} are on it, with their samples", plural(of, "song")),
            1 if on == 1 => "the 1 song's saves are on it".to_owned(),
            1 => "the 1 song's saves aren't all on it".to_owned(),
            _ if on == of => format!("all {} songs' saves are on it", thousands(of)),
            _ => format!("{} of {} songs' saves are on it", thousands(on), thousands(of)),
        }
    }

    /// The line for a run that ended before everything went: why, and how far it got.
    fn ended_early(&self, end: End) -> String {
        if end == End::Full {
            let mut line = end.line();
            let songs = self.songs_on_it();
            if !songs.is_empty() {
                line.push_str(&format!(" · {songs}"));
            }
            match self.not_there() {
                // Every file counts as new when the backup's lists couldn't be read: no number to give.
                _ if !self.news.known() => line.push_str(" · the rest didn't fit"),
                (files, 0) => line.push_str(&format!(" · {} didn't fit", plural(files, "file"))),
                (_, bytes) => line.push_str(&format!(" · {} didn't fit", size_text(bytes))),
            }
            if !self.problems.is_empty() {
                line.push_str(&format!(" · {} couldn't go", thousands(self.problems.len())));
            }
            return line;
        }
        let far = match self.songs_of {
            0 => format!("{} files checked", thousands(self.checked)),
            of => format!("{} of {} went", thousands(self.songs_done), plural(of, "song")),
        };
        match end {
            End::NotThere => end.line(),
            _ => format!("{} · {far}", end.line()),
        }
    }

    /// The line for a run that got to its end.
    fn finished(&self, when: NaiveDateTime) -> LastRun {
        let mut line =
            format!("{} checked · {} new or changed", thousands(self.checked), thousands(self.new_or_changed));
        if self.plain_songs > 0 {
            line.push_str(&format!(
                " · {} went as plain folders (their zips couldn't be made: see the log)",
                plural(self.plain_songs, "song")
            ));
        }
        if !self.problems.is_empty() {
            line.push_str(&format!(" · {} couldn't go", thousands(self.problems.len())));
        }
        if self.damaged > 0 {
            let verb = if self.damaged == 1 { "is" } else { "are" };
            line.push_str(&format!(
                " · {} gone from your folders {verb} damaged in a song zip",
                plural(self.damaged, "file")
            ));
        }
        if !self.doubtful.is_empty() {
            let (verb, copies) = if self.doubtful.len() == 1 { ("looks", "copy is") } else { ("look", "copies are") };
            line.push_str(&format!(
                " · {} {verb} broken (the log says which): the {copies} in Older versions",
                plural(self.doubtful.len(), "save")
            ));
        }
        for words in self.stays_out.words() {
            line.push_str(&format!(" · {words}"));
        }
        if self.switched > 0 {
            line.push_str(" · the copies in the format before are in Older versions");
        }
        if self.record_note.is_some() {
            // Everything was still copied and checked; the next run just reads every file again.
            line.push_str(" · the backup's own list couldn't be saved, so next time takes longer");
        }
        // A song that went as plain folders is safe, but not as you asked: the run isn't all right. Samples in a folder
        // that's off stay out by its tick: said, but nothing went wrong.
        let all_went =
            self.problems.is_empty() && self.damaged == 0 && self.plain_songs == 0 && self.doubtful.is_empty();
        let away = self.stays_out.any_away();
        LastRun { when, ok: all_went && !away, only_away: all_went && away, line }
    }

    /// What the line only counts, one by one in the app's log (a run that ended early too).
    fn note_in_log(&self) {
        if self.from_memory {
            // Still checked, but only against what the computer remembers writing (see mo_backup::from_drive).
            crate::log::warning(
                "Backup",
                &format!(
                    "{} wouldn't let new copies be read back from the drive itself, so they were checked against the \
                     computer's memory of what it wrote: a fault in the drive or its lead might not show",
                    self.backup.display()
                ),
            );
        }
        log_some(self.problems.iter().map(|p| format!("Couldn't go: {}: {}", p.path.display(), p.why)));
        let mut said = HashSet::new();
        let doubtful: Vec<&PathBuf> = self.doubtful.iter().filter(|p| said.insert(*p)).collect();
        log_some(doubtful.iter().map(|p| {
            format!(
                "{} looks broken (only zeros in it, or not a project any more), so its copy from before is kept in \
                 Older versions, {}",
                p.display(),
                self.options.stamp
            )
        }));
        if let Some(why) = &self.record_note {
            crate::log::warning("Backup", &format!("The backup's own list of what it holds wasn't saved: {why}"));
        }
    }
}
