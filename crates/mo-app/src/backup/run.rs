//! One backup run: the plan's files onto the backup drive, by your ticks, and how it went in words.
//!
//! With a zip per song, the songs go first (the whole-app review of 22 Dec, ZA#0: they went last, so on a drive that
//! filled up with samples no song was backed up at all), and the plain files after them. A file a song's zip held
//! before that goes as a plain file now stays in the zip until its plain copy is there; then the song is packed again
//! without it.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use chrono::{Local, NaiveDateTime};
use mo_backup::copy::{self, Outcome};
use mo_backup::index::Index;
use mo_backup::pack::{Packed, PackedSong, Packer, Plain, ZipList, lists, settle_names};
use mo_formats::case;
use mo_space::size::{FileEntry, size_text};

use super::{Choices, Format, LastRun, Prepared, Settings, SongFiles, listed, log_some, thousands};
use crate::songs::plural;

/// Where a run is, for the page's progress line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Looking,
    Copying { files: usize, bytes: u64 },
    Packing { done: usize, of: usize },
}

impl Progress {
    /// How far along, 0 to 1, when that's known.
    pub fn done(&self) -> f32 {
        match self {
            Progress::Packing { done, of } if *of > 0 => (*done as f64 / *of as f64) as f32,
            _ => 0.0,
        }
    }

    pub fn line(&self) -> String {
        match self {
            Progress::Looking => "Looking through your folders and songs…".to_owned(),
            Progress::Copying { files, bytes } => {
                format!(
                    "Backing up {} files ({}) · each new copy is read back from the drive · you can keep working",
                    thousands(*files),
                    size_text(*bytes)
                )
            }
            Progress::Packing { done, of } => format!("Packing songs: {} of {}", thousands(*done), thousands(*of)),
        }
    }
}

/// How a run went, and the songs whose newest save reached the drive in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub last: LastRun,
    /// Each song's id and the time of its newest save that went (or was already there and checked).
    pub went: Vec<(u64, NaiveDateTime)>,
    /// How many replaced files were kept in Older versions (the Older versions card is read again only when some were).
    pub kept_older: usize,
}

impl Ran {
    /// A run that couldn't work out what goes (the library couldn't be read, it was stopped while looking): nothing
    /// went.
    pub fn not_looked(when: NaiveDateTime, why: &str) -> Ran {
        let line = if why == "Stopped" { "Stopped before anything was copied".to_owned() } else { why.to_owned() };
        Ran { last: LastRun { when, ok: false, line }, went: Vec::new(), kept_older: 0 }
    }

    /// A run that broke part way, at `when`: nothing counts as gone, so the next run checks everything again.
    pub fn broke(when: NaiveDateTime) -> Ran {
        let line = "The backup stopped part way on something it didn't expect (the log says what). The next run checks it all again."
            .to_owned();
        Ran { last: LastRun { when, ok: false, line }, went: Vec::new(), kept_older: 0 }
    }
}

/// Copies the plan to the drive (or, for the zip format, packs each song and copies the rest), and says how it went.
/// On the app's copying pool ([`crate::background::on_copy_pool`]), never on the window's thread. A run that stops part
/// way still says which songs went before it stopped.
pub fn run(prepared: &Prepared, settings: &Settings, stop: &AtomicBool, progress: &dyn Fn(Progress)) -> Ran {
    let when = Local::now().naive_local();
    let Some(backup) = settings.drive.as_deref() else { return Ran::not_looked(when, "No backup drive picked") };
    let mut going = Going {
        prepared,
        settings,
        backup,
        choices: Choices::of(prepared, settings),
        // This run's older versions go in a folder named after the minute it began, as the Older versions card reads
        // them.
        options: copy::Options::new(mo_backup::older::stamp(when)),
        stop,
        progress,
        there: vec![false; prepared.plan.copy.len()],
        plain: prepared.plan.copy.iter().map(|_| AtomicU8::new(NOT_PLAIN)).collect(),
        songs_done: 0,
        songs_of: 0,
        plain_songs: 0,
        damaged: 0,
        kept_older: 0,
        new_or_changed: 0,
        checked: 0,
        problems: Vec::new(),
        doubtful: Vec::new(),
        record_note: None,
        from_memory: false,
    };
    let end = match settings.format {
        Format::Folders => {
            let all: Vec<usize> = going.choices.going().collect();
            going.copy(&all)
        }
        Format::Zips => going.zips(),
    };
    let last = match end {
        Ok(()) => going.finished(when),
        Err(end) => LastRun { when, ok: false, line: going.ended_early(end) },
    };
    going.note_in_log();
    let went = prepared
        .picks
        .iter()
        .filter(|p| p.newest_at.is_some_and(|i| going.there[i]))
        .filter_map(|p| Some((p.id, p.newest?)))
        .collect();
    Ran { last, went, kept_older: going.kept_older }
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
    progress: &'a dyn Fn(Progress),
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
    checked: usize,
    new_or_changed: usize,
    problems: Vec<String>,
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

    /// Copies files (by place in the plan) as plain ones and counts what happened.
    fn copy(&mut self, list: &[usize]) -> Result<(), End> {
        if list.is_empty() {
            return Ok(());
        }
        let files: Vec<&FileEntry> = list.iter().map(|&i| self.file(i)).collect();
        let bytes = files.iter().map(|f| f.size).fold(0, u64::saturating_add);
        (self.progress)(Progress::Copying { files: files.len(), bytes });
        let Ok(report) = copy::run(&files, self.backup, &self.options, self.stop) else { return Err(End::NotThere) };
        self.from_memory |= report.checked_from_memory;
        self.doubtful.extend(report.doubtful);
        for (&i, l) in list.iter().zip(&report.lines) {
            match &l.outcome {
                Outcome::New | Outcome::Updated { .. } => self.new_or_changed += 1,
                Outcome::UpToDate => {}
                Outcome::Failed(why) => {
                    self.problems.push(format!("{}: {why}", l.source.display()));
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
        // A song you unticked gets no zip; of a ticked one, only what goes.
        let mut songs: Vec<(&SongFiles, Vec<usize>)> = prepared
            .songs
            .iter()
            .filter(|s| self.settings.song_on(s.id))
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
        for (n, (song, files)) in songs.iter().enumerate() {
            (self.progress)(Progress::Packing { done: n, of: songs.len() });
            match self.pack(&packer, song, files, &names[n])? {
                Some(done) => {
                    if done.waiting > 0 {
                        waiting.push(n);
                    }
                    self.songs_done += 1;
                }
                None => unzipped.push(n),
            }
        }
        for &n in &unzipped {
            // As the plan has them; one renamed or deleted since the plan was made can't go, and says so.
            for &i in &songs[n].1 {
                if self.file(i).path.is_file() {
                    self.plain[i].store(GOES_PLAIN, Ordering::Relaxed);
                    plain.push(i);
                } else {
                    let why = "not there now (renamed or deleted since the plan)";
                    self.problems.push(format!("{}: {why}", self.file(i).path.display()));
                }
            }
        }
        self.plain_songs = unzipped.len();
        plain.sort_unstable();
        self.from_memory |= packer.checked_from_memory();
        self.copy(&plain)?;
        for n in waiting {
            let (song, files) = &songs[n];
            // Nothing's lost when it can't be done now: the zip stays as it is, and the next run asks again.
            self.pack(&packer, song, files, &names[n])?;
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
        let index = Index::new(copy.iter().map(|f| case::key(&f.path.to_string_lossy())));
        let packer = Packer::new(self.backup).map_err(|_| End::NotThere)?;
        Ok(packer
            // What a song's zip holds from a folder turned off stays in it.
            .keeping_off(listed(self.settings, Some(self.prepared)))
            .keeping_older(self.options.clone())
            .keeping_until_placed(move |p| {
                let key = case::key(&p.to_string_lossy());
                let at = index.find(&key, |i| case::key(&copy[i].path.to_string_lossy()) == key);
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
        let packed = packer.pack_telling(&paths, name, song.id, &|_, _| {}, self.stop);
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
                    self.there[i] = true;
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

    /// The line for a run that ended before everything went: why, and how far it got.
    fn ended_early(&self, end: End) -> String {
        let far = match self.songs_of {
            0 => format!("{} files checked", thousands(self.checked)),
            of => format!("{} of {} went", thousands(self.songs_done), plural(of, "song")),
        };
        match end {
            End::Stopped => format!("Stopped · {far}"),
            End::Full => format!("The backup drive is full · {far}"),
            End::Gone => format!("The backup drive went away part way · {far}"),
            End::NotThere => "The backup drive isn't there".to_owned(),
        }
    }

    /// The line for a run that got to its end.
    fn finished(&self, when: NaiveDateTime) -> LastRun {
        let prepared = self.prepared;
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
        if !prepared.missing.is_empty() {
            line.push_str(&format!(" · {} not plugged in", plural(prepared.missing.len(), "folder")));
        }
        if prepared.unread > 0 {
            line.push_str(&format!(" · {} couldn't be opened", plural(prepared.unread, "folder")));
        }
        if !prepared.in_backup.is_empty() {
            let verb = if prepared.in_backup.len() == 1 { "is" } else { "are" };
            line.push_str(&format!(
                " · {} {verb} inside the backup, so not backed up",
                plural(prepared.in_backup.len(), "folder")
            ));
        }
        if self.record_note.is_some() {
            // Everything was still copied and checked; the next run just reads every file again.
            line.push_str(" · the backup's own list couldn't be saved, so next time takes longer");
        }
        // A song that went as plain folders is safe, but not as you asked: the run isn't all right.
        let ok = self.problems.is_empty()
            && self.damaged == 0
            && self.plain_songs == 0
            && self.doubtful.is_empty()
            && prepared.missing.is_empty()
            && prepared.unread == 0
            && prepared.in_backup.is_empty();
        LastRun { when, ok, line }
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
        log_some(self.problems.iter().map(|why| format!("Couldn't go: {why}")));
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
