//! Copying the backup list to the backup drive: each file goes in under a temporary name, is read back from the drive
//! itself (not from the system's memory of what it just wrote: [`FromDrive`]) and checked against what was read from
//! your folder, and only then takes its real name. Your music folders are only ever read.
//!
//! A file is left as it is when the backup's [record](crate::record) says both it and its copy are unchanged since it
//! was copied, or when the copy has the same size and time (within a drive's clock steps), or the same bytes. A new
//! file whose bytes are already on the backup shares them (a hard link: NTFS and most Mac and Linux drives) instead of
//! taking room again; on a drive that can't (exFAT, FAT32) it's copied as usual. When a
//! file has changed since the last backup, the copy it replaces is kept in `<backup>\Older versions\<stamp>\…` if it's
//! small (Solomon, 31 Oct 2026: big files don't pile up old copies), so a small file you overwrote by mistake can still
//! be found. A big one is kept too when what replaces it is empty or less than half its size (a save a crash cut
//! short), or looks spoilt (all zeros, or it no longer begins as its DAW writes it): it may be the only good copy there
//! is. An old copy that's byte for byte the new one (only its time changed) isn't kept twice. Older versions are
//! kept for ever (Solomon, 3 Nov 2026); nothing here removes one, only [`crate::older::remove`] when you choose to.
//!
//! The small file helpers here (the 2-second time window, keeping a time on a read-only file, replacing a read-only
//! file) follow mo-space's folder move, which keeps its own private; they behave the same.

use std::borrow::Borrow;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::broken;
use crate::from_drive::FromDrive;
use crate::parts::Parts;
use crate::plan::{DEFAULT_BIG_SAVE, place_on_backup};
use crate::record::{self, Entry, Record};
use crate::room::{Room, is_no_room};
use mo_space::size::{FileEntry, is_online_only};

/// The folder on the backup drive that keeps replaced copies of small files.
pub const OLDER_VERSIONS: &str = "Older versions";

/// What a file being copied is called until it has been checked.
pub const PART: &str = ".mo-part";

/// Times this close count as the same: FAT and exFAT drives (most USB drives) keep times in 2-second or 10 ms steps.
const SAME_TIME: Duration = Duration::from_secs(2);

/// A file's time this far (in nanoseconds) from the record's means it was saved again: 1 ms.
const SAVED_AGAIN: i128 = 1_000_000;

/// Files at least this big are copied one at a time: a USB drive copes far better with one big stream than several.
const BIG_COPY: u64 = 64 << 20;

/// Files smaller than this are copied even when the same bytes are on the backup: sharing them saves almost nothing.
const SHARE_FROM: u64 = 64 << 10;

/// The most read in one go.
pub(crate) const BUFFER: usize = 1 << 20;

/// How a copy runs (Settings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// Replaced copies smaller than this are kept in [`OLDER_VERSIONS`]; bigger ones are not.
    pub keep_older_below: u64,
    /// The folder name this run's older versions go under: [`crate::older::stamp`] of the time the run began
    /// ("2026-10-31 22.40"). Another name works too, but [`crate::older`] only lists and removes folders named so.
    pub stamp: String,
    /// How long a run goes on before it writes the record again, so a run cut off after hours (the drive pulled out, a
    /// power cut) doesn't lose what it learnt and read every file twice next time.
    pub save_record_every: Duration,
}

impl Options {
    pub fn new(stamp: impl Into<String>) -> Options {
        Options {
            keep_older_below: DEFAULT_BIG_SAVE,
            stamp: stamp.into(),
            save_record_every: Duration::from_secs(3 * 60),
        }
    }
}

/// What happened to one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Copied for the first time.
    New,
    /// Already on the backup (same size and time, or byte for byte the same): nothing copied.
    UpToDate,
    /// Changed since the last backup: copied again; the old copy was kept in [`OLDER_VERSIONS`] when it's small, or
    /// when what replaced it is empty or under half its size.
    Updated { kept_older: bool },
    /// Not reached, as the run was stopped first; or there was no room for it, or for one before it.
    NotReached,
    /// Couldn't be backed up this time (it stays as it was on the backup, if it was there).
    Failed(String),
}

/// One line of a run's report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub source: PathBuf,
    pub outcome: Outcome,
    /// Bytes written to the backup drive for it.
    pub written: u64,
    /// Its bytes were already on the backup (another file with the same contents), so it shares them instead of taking
    /// room again (NTFS and most Mac and Linux drives; on exFAT or FAT32 it's copied as usual).
    pub shared: bool,
}

/// What a run did. Every file in the list has a line, even when the run stopped part way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<Line>,
    /// Stopped by you before the end.
    pub stopped: bool,
    /// A file didn't fit on the backup drive: neither it nor the files after it went.
    pub full: bool,
    /// The backup drive went away part way (unplugged): the files after that weren't reached.
    pub gone: bool,
    /// The backup's record of what it holds couldn't be written (the next run reads the files again instead).
    pub record_not_saved: Option<String>,
    /// A new copy couldn't be read back from the drive itself (the drive or share wouldn't: see
    /// [`crate::from_drive`]), so it was checked against the system's memory of what was written, which a drive that
    /// spoils what it's sent can pass.
    pub checked_from_memory: bool,
    /// Saves that look spoilt now (all zeros, or not what their DAW writes), whose copy from before was kept in
    /// [`OLDER_VERSIONS`] whatever its size.
    pub doubtful: Vec<PathBuf>,
}

/// How a run gets on with one file, told as it goes ([`run_telling`]). A file already on the backup only gets `Done`.
#[derive(Clone, Copy, Debug)]
pub enum Step<'a> {
    /// The copy has begun.
    Started,
    /// This many more of its bytes are written to the drive.
    Wrote(u64),
    /// This many more of its bytes are read back and checked.
    Checked(u64),
    /// Finished with, however it went.
    Done(&'a Line),
}

/// Told each file's place in the list and its [`Step`], from the threads that copy: keep it quick.
pub type Tell<'a> = &'a (dyn Fn(usize, Step<'_>) + Sync);

/// Bigger than a FAT32 drive can hold in one file: a "drive full" for such a file doesn't mean the drive is full.
pub(crate) const FAT32_LARGEST: u64 = (4 << 30) - 1;

/// Why a run couldn't start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CantStart {
    /// The backup folder isn't there (the drive isn't plugged in, or not mounted): nothing is created in its place.
    NoBackupFolder(PathBuf),
}

/// One file's work: its place in the list, the file, and where it goes (or why it can't go).
type Work<'a> = (usize, &'a FileEntry, Result<PathBuf, &'static str>);

/// What goes first, and how full the drive may get.
#[derive(Clone, Copy, Default)]
pub struct Order<'a> {
    /// By place in the list, the stage each file goes in: all of a stage goes before any of the next, in the list's own
    /// order. `None`: your saves, then the rest.
    pub stages: Option<&'a [u8]>,
    /// The room a run may use. `None`: until the drive says it's full.
    pub room: Option<&'a Room<'a>>,
}

/// Copies every file in `files` (the plan's [`crate::plan::Plan::copy`]) into `backup`, which must already be there.
/// Your saves go first, then the rest ([`Order`]); of each, the small files several at a time on the current rayon pool,
/// then the big ones one at a time: call it inside the app's low-priority pool, never on the window's thread. A file
/// that fails doesn't stop the rest; `stop` does (files already copied stay, and a half-copied one is cleared away), and
/// so does a full drive.
pub fn run<F: Borrow<FileEntry>>(
    files: &[F],
    backup: &Path,
    options: &Options,
    stop: &AtomicBool,
) -> Result<Report, CantStart> {
    run_telling(files, backup, options, Order::default(), &|_, _| {}, stop)
}

/// As [`run`], in the order given, telling `tell` how each file gets on while it runs.
pub fn run_telling<F: Borrow<FileEntry>>(
    files: &[F],
    backup: &Path,
    options: &Options,
    order: Order<'_>,
    tell: Tell<'_>,
    stop: &AtomicBool,
) -> Result<Report, CantStart> {
    let Some(drive) = Drive::find(backup) else {
        return Err(CantStart::NoBackupFolder(backup.to_path_buf()));
    };
    // This run's half-done files, cleared by a later run if this one is cut off (made first: the drive tests below
    // make some too).
    let parts = Parts::start(backup);
    // Two files going to one place on the backup (names that differ only in letter case, on a drive that ignores
    // it) would be written over each other: the first goes, the rest say why not. Asked of the drive itself, not the
    // computer: an exFAT or NTFS drive on Linux ignores letter case too. The record keeps the computer's way, as
    // every other part of the backup reads it.
    let drive_ignores_case = ignores_case(backup, &parts);
    let ignores_case = cfg!(any(windows, target_os = "macos"));
    let mut places: HashSet<String> = HashSet::new();
    let work: Vec<Work<'_>> = files
        .iter()
        .map(Borrow::borrow)
        .enumerate()
        .map(|(i, f)| {
            let name = f.path.to_string_lossy();
            let part_like = if drive_ignores_case { name.to_lowercase().ends_with(PART) } else { name.ends_with(PART) };
            let place = if part_like {
                Err("Named like the backup's own half-done copies (.mo-part)")
            } else {
                place_on_backup(backup, &f.path).ok_or("This path can't be placed on the backup")
            };
            let place = place.and_then(|d| {
                let name = d.to_string_lossy();
                let name = if drive_ignores_case || ignores_case { name.to_lowercase() } else { name.into_owned() };
                if places.insert(name) { Ok(d) } else { Err("Another file goes to the same place on the backup") }
            });
            (i, f, place)
        })
        .collect();
    let full = AtomicBool::new(false);
    let gone = AtomicBool::new(false);
    // A record that can't be read is left alone: this run works without one and doesn't write over it.
    let (record, record_trusted) = match Record::load(backup, ignores_case) {
        Ok(r) => (r, true),
        Err(_) => (Record::default(), false),
    };
    // Kept free for the record, which is written whole beside the one before it: without it, the next run would have to
    // read everything on the backup again.
    let record_room = order.room.map_or(0, |_| {
        let lines = work.iter().filter_map(|(_, _, place)| record::rel_path(backup, place.as_ref().ok()?));
        let new = lines.filter(|rel| record.get(&record::fold(rel, ignores_case)).is_none());
        new.map(|rel| record::line_length(&rel)).fold(record.length(), u64::saturating_add)
    });
    let record = Mutex::new(record);
    let cant_share = AtomicBool::new(false);
    let can_link = OnceLock::new();
    let from_memory = AtomicBool::new(false);
    let doubtful = Mutex::new(Vec::new());
    let saved_at = Mutex::new(Instant::now());
    let ctx = Ctx {
        backup,
        options,
        stop,
        record: &record,
        record_trusted,
        ignores_case,
        cant_share: &cant_share,
        can_link: &can_link,
        parts: &parts,
        from_memory: &from_memory,
        doubtful: &doubtful,
        room: order.room,
        record_room,
        tell,
    };
    let do_one = |(i, f, place): &Work<'_>| -> (usize, Line) {
        let (outcome, written, shared) = if stop.load(Ordering::Relaxed)
            || full.load(Ordering::Relaxed)
            || gone.load(Ordering::Relaxed)
        {
            (Outcome::NotReached, 0, false)
        } else if !drive.still_there() {
            gone.store(true, Ordering::Relaxed);
            (Outcome::NotReached, 0, false)
        } else {
            match place {
                Err(why) => (Outcome::Failed((*why).to_owned()), 0, false),
                Ok(dest) => match one(*i, f, dest, &ctx) {
                    Ok(done) => (done.outcome, done.written, done.shared),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted && stop.load(Ordering::Relaxed) => {
                        (Outcome::NotReached, 0, false)
                    }
                    Err(e) if e.kind() == io::ErrorKind::StorageFull && f.size > FAT32_LARGEST && !is_no_room(&e) => {
                        let why = "Too big for this drive: a FAT32 drive holds files up to 4 GB";
                        (Outcome::Failed(why.into()), 0, false)
                    }
                    // Nothing's wrong with the file: there's no room for it.
                    Err(e) if e.kind() == io::ErrorKind::StorageFull => {
                        full.store(true, Ordering::Relaxed);
                        (Outcome::NotReached, 0, false)
                    }
                    Err(e) => (Outcome::Failed(e.to_string()), 0, false),
                },
            }
        };
        let line = Line { source: f.path.clone(), outcome, written, shared };
        tell(*i, Step::Done(&line));
        // Only one thread writes the record, and only when it's due; the others carry on.
        if record_trusted
            && let Ok(mut at) = saved_at.try_lock()
            && at.elapsed() >= options.save_record_every
            && drive.still_there()
        {
            // Only a help: the run's end says when the record can't be written.
            let _ = ctx.record().save(backup);
            *at = Instant::now();
        }
        (*i, line)
    };
    // What matters most before anything else: on a drive that fills up, or a run that's cut off, it's what went.
    let stage = |(i, f, _): &Work<'_>| match order.stages {
        Some(stages) => stages.get(*i).copied().unwrap_or(u8::MAX),
        None => u8::from(!broken::is_save(&f.path)),
    };
    let mut stages: BTreeMap<u8, (Vec<&Work<'_>>, Vec<&Work<'_>>)> = BTreeMap::new();
    for w in &work {
        let (small, big) = stages.entry(stage(w)).or_default();
        if w.1.size < BIG_COPY { small.push(w) } else { big.push(w) }
    }
    let mut lines: Vec<(usize, Line)> = Vec::with_capacity(work.len());
    for (small, big) in stages.values() {
        // Each thread takes the next file on the list, so they go in its order (rayon would start in several places).
        let next = AtomicUsize::new(0);
        let in_turn = (0..small.len()).into_par_iter().map(|_| do_one(small[next.fetch_add(1, Ordering::Relaxed)]));
        lines.extend(in_turn.collect::<Vec<_>>());
        lines.extend(big.iter().map(|w| do_one(w)));
    }
    lines.sort_by_key(|(i, _)| *i);
    let missed = lines.iter().any(|(_, l)| l.outcome == Outcome::NotReached);
    let full = full.load(Ordering::Relaxed);
    let gone = gone.load(Ordering::Relaxed);
    // A record written to a drive that went away would land on the system disk.
    let mut record = record.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    let record_not_saved = if gone || !drive.still_there() {
        Some("The backup drive went away".to_owned())
    } else if !record_trusted {
        Some("The backup's record couldn't be read, so it was left as it was".to_owned())
    } else {
        record.save(backup).err().map(|e| e.to_string())
    };
    Ok(Report {
        lines: lines.into_iter().map(|(_, l)| l).collect(),
        stopped: missed && !full && !gone && stop.load(Ordering::Relaxed),
        full,
        gone,
        record_not_saved,
        checked_from_memory: from_memory.load(Ordering::Relaxed),
        doubtful: doubtful.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner),
    })
}

/// The backup folder as it was when the run began, to notice it going away: a drive unplugged, or (on a Mac or Linux)
/// unmounted, which leaves an empty folder on the system disk where it was.
pub(crate) struct Drive<'a> {
    folder: &'a Path,
    #[cfg(unix)]
    device: u64,
}

impl<'a> Drive<'a> {
    pub(crate) fn find(folder: &'a Path) -> Option<Drive<'a>> {
        let meta = fs::metadata(folder).ok().filter(|m| m.is_dir())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Drive { folder, device: meta.dev() })
        }
        #[cfg(not(unix))]
        {
            let _ = meta;
            Some(Drive { folder })
        }
    }

    pub(crate) fn still_there(&self) -> bool {
        let Ok(meta) = fs::metadata(self.folder) else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            meta.is_dir() && meta.dev() == self.device
        }
        #[cfg(not(unix))]
        meta.is_dir()
    }
}

/// What every file of a run shares.
struct Ctx<'a> {
    backup: &'a Path,
    options: &'a Options,
    stop: &'a AtomicBool,
    record: &'a Mutex<Record>,
    /// The record was read (or there wasn't one yet), so what's learnt now is kept.
    record_trusted: bool,
    ignores_case: bool,
    /// The backup drive turned out not to share bytes between files (exFAT, FAT32): don't try again this run.
    cant_share: &'a AtomicBool,
    /// Whether two names for one file can be made on the backup at all, tried once a run when a link fails in a way
    /// that could be about the drive or about the one file.
    can_link: &'a OnceLock<bool>,
    /// This run's half-done files, cleared by a later run if this one is cut off.
    parts: &'a Parts,
    /// A new copy was checked against the system's memory: it wouldn't read it back from the drive itself.
    from_memory: &'a AtomicBool,
    /// Saves that look spoilt now ([`Report::doubtful`]).
    doubtful: &'a Mutex<Vec<PathBuf>>,
    /// The room the run may use, and what it keeps free for the backup's record.
    room: Option<&'a Room<'a>>,
    record_room: u64,
    tell: Tell<'a>,
}

impl Ctx<'_> {
    fn record(&self) -> std::sync::MutexGuard<'_, Record> {
        self.record.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records what's now at `dest`: the source as it was, the copy's own time, and its bytes' hash. Recording is a
    /// help, not part of the backup: a file that can't be recorded is still backed up, only read again next time.
    fn note(&self, place: Option<&Place>, source: &Source<'_>, dest: &Path, hash: [u8; 32]) {
        let Some(place) = place else { return };
        let Ok(copy_time) = fs::metadata(dest).and_then(|m| m.modified()) else { return };
        let entry = Entry {
            path: place.rel.clone(),
            size: source.size,
            time: record::nanos(source.time),
            copy_time: record::nanos(copy_time),
            hash,
        };
        self.record().set(place.key.clone(), entry);
    }
}

/// Where a file is on the backup, as the record names it.
struct Place {
    rel: String,
    key: String,
}

/// What happened to one file that didn't fail.
struct Done {
    outcome: Outcome,
    written: u64,
    shared: bool,
}

impl Done {
    fn up_to_date() -> Done {
        Done { outcome: Outcome::UpToDate, written: 0, shared: false }
    }
}

fn one(index: usize, f: &FileEntry, dest: &Path, ctx: &Ctx<'_>) -> io::Result<Done> {
    let source_meta = fs::metadata(&f.path)?;
    // Its bytes went to the cloud since the plan was made: reading it would fetch them all back.
    if is_online_only(&source_meta) {
        return Err(io::Error::other("Online only: its bytes aren't on this PC"));
    }
    let source = Source { index, path: &f.path, size: source_meta.len(), time: source_meta.modified()? };
    // A name the record can't hold (a backslash in a Mac or Linux name) is backed up without a record line.
    let place = record::rel_path(ctx.backup, dest).map(|rel| Place { key: record::fold(&rel, ctx.ignores_case), rel });
    let old = match fs::symlink_metadata(dest) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        // Anything else (a failing drive, no permission): leave the copy there as it is.
        Err(e) => return Err(e),
    };
    if let Some(old) = &old {
        if !old.is_file() {
            return Err(io::Error::other("Something that isn't a file is in its place on the backup"));
        }
        let old_time = record::nanos(old.modified()?);
        let recorded = place.as_ref().and_then(|p| ctx.record().get(&p.key).cloned());
        // Both the file and its copy are as the record says (a shared copy can't carry its own file's time).
        if let Some(e) = &recorded
            && e.size == source.size
            && e.time == record::nanos(source.time)
            && old.len() == source.size
            && e.copy_time == old_time
        {
            return Ok(Done::up_to_date());
        }
        // The record says the file was saved again after it was copied (its time moved, the copy's didn't): only
        // its bytes can tell, however close the times are.
        // (A millisecond apart at least: a drive remounted with other time steps doesn't count.)
        let saved_since = recorded.as_ref().is_some_and(|e| {
            e.copy_time == old_time && e.size == old.len() && (e.time - record::nanos(source.time)).abs() >= SAVED_AGAIN
        });
        if !saved_since && same_file(old, &source_meta) {
            // Up to date by its time; one not yet recorded (a lost record) is read once so it can be shared. Not when
            // the record can't be saved (it would be read again every run) or the file is too small to share.
            if ctx.record_trusted
                && place.is_some()
                && source.size >= SHARE_FROM
                && recorded.is_none_or(|e| e.size != source.size || e.copy_time != old_time)
            {
                let hash = hash_file(dest, ctx.stop)?;
                ctx.note(place.as_ref(), &source, dest, hash);
            }
            return Ok(Done::up_to_date());
        }
        // Same size, another time (a clock change shifts every time on a FAT drive; a sync tool touches files):
        // when the bytes are the same, the copy there is right. Reading both is cheaper than writing. Its time is
        // left alone (it may be shared with another file); the record says it's up to date.
        if old.len() == source.size {
            let there = hash_file(dest, ctx.stop)?;
            if there == hash_file(&f.path, ctx.stop)? {
                // A copy with a name of its own takes the new time, so the next run sees it by its time; a shared
                // one keeps its time (changing it would change the other file's), and the record says it's up to
                // date.
                // Only a help: a drive that won't take the time (FAT before 1980) still has the right copy, and the
                // record notes the time it has.
                if own_copy(old, ctx) {
                    let _ = keep_time(dest, source.time);
                }
                ctx.note(place.as_ref(), &source, dest, there);
                return Ok(Done::up_to_date());
            }
        }
    }
    let Some(folder) = dest.parent() else { return Err(io::Error::other("No folder on the backup")) };
    fs::create_dir_all(folder)?;
    let part = part_name(dest);
    match fs::symlink_metadata(&part) {
        Ok(m) if !m.is_file() => return Err(io::Error::other("Something that isn't a file is in the way of the copy")),
        // Left by a run that stopped.
        Ok(_) => remove_part(&part),
        Err(_) => {}
    }
    (ctx.tell)(index, Step::Started);
    ctx.parts.part(&part);
    let done = finish(&source, dest, &part, old.as_ref(), place.as_ref(), ctx);
    if done.is_err() {
        remove_part(&part);
    }
    ctx.parts.settled(&part);
    done
}

/// The file in your folder, as it was before the copy began.
struct Source<'a> {
    /// Its place in the run's list.
    index: usize,
    path: &'a Path,
    size: u64,
    time: SystemTime,
}

/// Everything after the temporary copy's name is free: share or copy, check, keep the older version, put in place.
/// The caller clears the temporary copy away if this fails.
fn finish(
    source: &Source<'_>,
    dest: &Path,
    part: &Path,
    old: Option<&Metadata>,
    place: Option<&Place>,
    ctx: &Ctx<'_>,
) -> io::Result<Done> {
    let shared = match place {
        Some(p) => share(source, part, &p.key, ctx)?,
        None => None,
    };
    let (written, hash, shared) = match shared {
        Some(hash) => (0, hash, true),
        None => {
            let (written, hash) = copy_checked(source, part, ctx)?;
            (written, hash, false)
        }
    };
    let Some(old) = old else {
        put_in_place(part, dest)?;
        ctx.note(place, source, dest, hash);
        return Ok(Done { outcome: Outcome::New, written, shared });
    };
    let mut kept: Option<PathBuf> = None;
    // Read from the copy just made and the one it replaces. One that can't be read: only the sizes tell.
    let spoilt = match (broken::head_of(part), broken::head_of(dest)) {
        (Ok(new), Ok(old)) => broken::looks_spoilt(dest, &new, &old),
        _ => false,
    };
    // A big copy is kept too when what replaces it is empty or less than half its size (a save a crash cut short), or
    // looks spoilt: it may be the only good copy there is.
    if old.len() < ctx.options.keep_older_below || source.size < old.len() / 2 || spoilt {
        kept = Some(move_to_older(ctx.backup, dest, old.len(), &ctx.options.stamp, ctx.parts)?);
    }
    if let Err(e) = put_in_place(part, dest) {
        // The old copy goes back where it was.
        if let Some(keep) = &kept {
            let _ = fs::rename(keep, dest);
        }
        return Err(e);
    }
    ctx.note(place, source, dest, hash);
    if spoilt {
        ctx.doubtful.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(source.path.to_path_buf());
    }
    Ok(Done { outcome: Outcome::Updated { kept_older: kept.is_some() }, written, shared })
}

/// Moves a file on the backup (`len` bytes) into `Older versions\<stamp>`, at the place it had, under a name nothing
/// there has. Gives where it went.
pub(crate) fn move_to_older(backup: &Path, from: &Path, len: u64, stamp: &str, parts: &Parts) -> io::Result<PathBuf> {
    let keep = older_place(backup, from.strip_prefix(backup).map_err(io::Error::other)?, len, stamp, parts)?;
    let moved = fs::rename(from, &keep);
    if moved.is_err() {
        // The empty placeholder just made.
        let _ = fs::remove_file(&keep);
    }
    parts.settled(&keep);
    moved.map(|()| keep)
}

/// Claims a place in `Older versions\<stamp>` for what was at `rel` on the backup (`len` bytes), with an empty file that
/// the kept version then replaces.
pub(crate) fn older_place(backup: &Path, rel: &Path, len: u64, stamp: &str, parts: &Parts) -> io::Result<PathBuf> {
    let keep = backup.join(OLDER_VERSIONS).join(stamp).join(rel);
    if let Some(p) = keep.parent() {
        fs::create_dir_all(p)?;
    }
    claim_free_name(&keep, len, parts)
}

/// The most places of the same size compared before giving up and copying.
const SHARE_TRIES: usize = 8;

/// When the backup already holds these bytes, makes `part` a second name for them instead of copying: no room taken.
/// The record only says where files of this size are; each is compared with the source byte for byte (stopping at the
/// first difference, so a different file costs little), and after sharing, `part` is checked to be the very file that
/// was compared. Gives the bytes' hash, or `None` when they have to be copied (nothing the same, or a drive that can't
/// share, like exFAT).
fn share(source: &Source<'_>, part: &Path, key: &str, ctx: &Ctx<'_>) -> io::Result<Option<[u8; 32]>> {
    // Tiny files aren't worth comparing.
    if source.size < SHARE_FROM || ctx.cant_share.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let candidates = ctx.record().same_size(source.size, key, SHARE_TRIES);
    for rel in candidates {
        let Some(there) = record::place(ctx.backup, &rel) else { continue };
        // A place that can't be read now (moved to Older versions by another file's update, a bad sector) is just
        // not used.
        let Ok(Some((hash, seen))) = same_bytes(source.path, &there, ctx.stop) else {
            if ctx.stop.load(Ordering::Relaxed) {
                return Err(crate::stopped());
            }
            continue;
        };
        if let Err(e) = fs::hard_link(&there, part) {
            if cant_link_here(&e) && !*ctx.can_link.get_or_init(|| links_work(ctx.backup, ctx.parts)) {
                // This drive can't share: copy as usual, and don't try again this run.
                ctx.cant_share.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            // Too many names already, or the file moved just now: try the next place.
            continue;
        }
        // `part` must be the very file that was compared (another file's update may have put a new one at `there`
        // in between): same size and time, and on a Mac or Linux the same file number. And the source mustn't have
        // changed while it was read.
        let after = fs::metadata(source.path)?;
        let linked = fs::metadata(part)?;
        if !seen.is(&linked) || after.len() != source.size || after.modified()? != source.time {
            remove_part(part);
            continue;
        }
        return Ok(Some(hash));
    }
    Ok(None)
}

/// A file as it was when it was read, to tell later whether a name still leads to it.
struct Seen {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    id: (u64, u64),
}

impl Seen {
    fn of(meta: &Metadata) -> Seen {
        Seen {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            id: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino())
            },
        }
    }

    fn is(&self, meta: &Metadata) -> bool {
        let other = Seen::of(meta);
        #[cfg(unix)]
        if self.id != other.id {
            return false;
        }
        self.len == other.len && self.modified.is_some() && self.modified == other.modified
    }
}

/// Whether linking failed in a way that may mean this drive can't share files at all (exFAT, FAT32, some network
/// drives), rather than because of the one file. Some of these (Windows' "access denied", say) can be either: the
/// caller asks [`links_work`] once to tell.
fn cant_link_here(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported || e.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    match e.raw_os_error() {
        // EPERM, EXDEV, ENOTSUP/EOPNOTSUPP (Linux 95, Mac 45 and 102).
        Some(code) if cfg!(unix) => matches!(code, 1 | 18 | 95 | 45 | 102),
        // ERROR_INVALID_FUNCTION, ERROR_ACCESS_DENIED (FAT), ERROR_NOT_SAME_DEVICE, ERROR_NOT_SUPPORTED.
        Some(code) if cfg!(windows) => matches!(code, 1 | 5 | 17 | 50),
        _ => false,
    }
}

/// Whether two names for one file can be made on the backup: tries it with a small file in the record's folder.
fn links_work(backup: &Path, parts: &Parts) -> bool {
    let a = test_file(backup, parts, "link-test");
    let b = test_file(backup, parts, "link-test");
    let works = File::create_new(&a).is_ok()
        && fs::hard_link(&a, &b).is_ok()
        && match (fs::metadata(&a), fs::metadata(&b)) {
            (Ok(x), Ok(y)) => Seen::of(&x).is(&y),
            _ => false,
        };
    let _ = fs::remove_file(&b);
    let _ = fs::remove_file(&a);
    parts.settled(&b);
    parts.settled(&a);
    works
}

/// Whether the backup drive ignores letter case in names: makes a small file in the record's folder and looks it up
/// in other letters. When it can't tell (a drive it can't write to), as the computer's own drives do.
fn ignores_case(backup: &Path, parts: &Parts) -> bool {
    let probe = test_file(backup, parts, "case-test");
    if File::create_new(&probe).is_err() {
        return cfg!(any(windows, target_os = "macos"));
    }
    let upper = probe.file_name().map(|n| probe.with_file_name(n.to_string_lossy().to_uppercase()));
    let ignores = upper.is_some_and(|u| fs::symlink_metadata(u).is_ok());
    let _ = fs::remove_file(&probe);
    parts.settled(&probe);
    ignores
}

/// A name for a drive test's file in the record's folder, noted in the run's list so a cut-off run's is cleared.
fn test_file(backup: &Path, parts: &Parts, what: &str) -> PathBuf {
    let folder = backup.join(record::FOLDER);
    let _ = fs::create_dir_all(&folder);
    let path = folder.join(format!("{}{PART}", crate::parts::run_name(what)));
    parts.part(&path);
    path
}

/// Whether a copy on the backup has a name of its own (changing its time changes no other file). Mac and Linux can
/// tell; on Windows only a drive that turned out not to share can be sure.
fn own_copy(meta: &Metadata, ctx: &Ctx<'_>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = ctx;
        meta.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        ctx.cant_share.load(Ordering::Relaxed)
    }
}

/// Compares two files byte for byte, stopping at the first difference. Gives the SHA-256 of their bytes when they're
/// the same (and how `b` looked when opened), `None` when they differ.
fn same_bytes(a: &Path, b: &Path, stop: &AtomicBool) -> io::Result<Option<([u8; 32], Seen)>> {
    let mut fa = File::open(a)?;
    let mut fb = File::open(b)?;
    let size = fa.metadata()?.len();
    let b_meta = fb.metadata()?;
    if b_meta.len() != size {
        return Ok(None);
    }
    let seen = Seen::of(&b_meta);
    let mut ba = vec![0u8; buffer_for(size)];
    let mut bb = vec![0u8; buffer_for(size)];
    let mut hash = Sha256::new();
    loop {
        let Some(n) = read_some(&mut fa, &mut ba, stop)? else {
            return Ok(read_some(&mut fb, &mut bb, stop)?.is_none().then(|| (hash.finalize().into(), seen)));
        };
        // Fill the same length from the other file.
        let mut got = 0;
        while got < n {
            match read_some(&mut fb, &mut bb[got..n], stop)? {
                Some(m) => got += m,
                None => return Ok(None),
            }
        }
        if ba[..n] != bb[..n] {
            return Ok(None);
        }
        hash.update(&ba[..n]);
    }
}

/// The longest name a file can have (Windows counts it in its own letters, the others in bytes).
const LONGEST_NAME: usize = 255;

/// How long a name is, as the system counts it.
fn name_length(name: &str) -> usize {
    if cfg!(windows) { name.encode_utf16().count() } else { name.len() }
}

/// `name` with `end` after it. One that would be too long for the system is cut short, with a few letters worked out
/// from the whole name so two long names never become one (a long name couldn't be backed up at all before: ZA#10).
pub(crate) fn name_with(name: &str, end: &str) -> String {
    let whole = format!("{name}{end}");
    if name_length(&whole) <= LONGEST_NAME {
        return whole;
    }
    let sum: [u8; 32] = Sha256::digest(name.as_bytes()).into();
    let mark = format!("~{:02x}{:02x}{:02x}{:02x}", sum[0], sum[1], sum[2], sum[3]);
    let room = LONGEST_NAME.saturating_sub(name_length(&mark) + name_length(end));
    let mut used = 0;
    let cut: String = name
        .chars()
        .take_while(|c| {
            used += if cfg!(windows) { c.len_utf16() } else { c.len_utf8() };
            used <= room
        })
        .collect();
    format!("{cut}{mark}{end}")
}

/// `<name>.mo-part` beside the file.
pub(crate) fn part_name(dest: &Path) -> PathBuf {
    let name = dest.file_name().unwrap_or_default();
    let text = name.to_string_lossy();
    if name_length(&text) + PART.len() > LONGEST_NAME {
        return dest.with_file_name(name_with(&text, PART));
    }
    let mut name = name.to_os_string();
    name.push(PART);
    dest.with_file_name(name)
}

/// "name (2).ext" beside `path`: the `n`th name to try for it, the first being its own.
pub(crate) fn numbered(path: &Path, n: u32) -> PathBuf {
    if n <= 1 {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    path.with_file_name(name_with(&stem, &format!(" ({n}){ext}")))
}

/// Claims the path, or "name (2).ext", "name (3).ext"… when something is there already, by making an empty file there
/// (only one thread or run can make it), which the kept version (`len` bytes) then replaces. So no kept version is
/// ever replaced. Each name is noted before it's tried, so a cut-off run's empty placeholder can be cleared.
fn claim_free_name(path: &Path, len: u64, parts: &Parts) -> io::Result<PathBuf> {
    for n in 1u32..10_000 {
        let candidate = numbered(path, n);
        parts.placeholder(&candidate, len);
        match File::create_new(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) => {
                parts.settled(&candidate);
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
    }
    Err(io::Error::other("Too many older versions of this file in one run"))
}

/// Copies the source to `to`, reading it once, flushes the copy to the drive, then reads it back from the drive itself
/// ([`FromDrive`]: not from the system's memory of what it just wrote, which would hide a drive that spoils what it's
/// sent) and checks both read the same. Also checks the source wasn't saved again while it was copied (its size and
/// time), and gives `to` the source's time, so the next backup sees it as up to date. Gives the bytes written and their
/// SHA-256.
fn copy_checked(source: &Source<'_>, to: &Path, ctx: &Ctx<'_>) -> io::Result<(u64, [u8; 32])> {
    let stop = ctx.stop;
    let mut src = File::open(source.path)?;
    // Never begun when it can't fit.
    let mut room = ctx.room.map(|r| r.promise(source.size, ctx.record_room)).transpose()?;
    // A new file only: should `to` still be there (a temporary copy that couldn't be cleared away, perhaps a second
    // name of another file on the backup), writing into it could change that file.
    let mut out = File::create_new(to)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; buffer_for(source.size)];
    let mut total: u64 = 0;
    while let Some(n) = read_some(&mut src, &mut buf, stop)? {
        hash.update(&buf[..n]);
        if let Some(room) = &mut room {
            room.writes(n as u64);
        }
        out.write_all(&buf[..n])?;
        total = total.saturating_add(n as u64);
        if let Some(room) = &mut room {
            room.wrote(n as u64);
        }
        (ctx.tell)(source.index, Step::Wrote(n as u64));
    }
    out.sync_all()?;
    drop(out);

    let after = fs::metadata(source.path)?;
    if after.len() != total || total != source.size || after.modified()? != source.time {
        return Err(io::Error::other("It changed while it was being copied (saved again?): it goes next time"));
    }
    let wrote: [u8; 32] = hash.finalize().into();
    let (read_back, past_memory) = hash_from_drive(to, &|n| (ctx.tell)(source.index, Step::Checked(n)), stop)?;
    if !past_memory {
        ctx.from_memory.store(true, Ordering::Relaxed);
    }
    if read_back != wrote {
        return Err(io::Error::other("The copy read back differently: the backup drive may be failing"));
    }
    // Only a help: a drive that won't take the time (FAT before 1980 or after 2107) still has a good copy. The record
    // notes the time the copy has, so the next run still sees it as up to date (a file the record can't hold is read
    // again next time instead).
    let _ = keep_time(to, source.time);
    Ok((total, wrote))
}

/// A file's SHA-256, read once.
pub(crate) fn hash_file(path: &Path, stop: &AtomicBool) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let size = file.metadata().map_or(BUFFER as u64, |m| m.len());
    let mut buf = vec![0u8; buffer_for(size)];
    let mut hash = Sha256::new();
    while let Some(n) = read_some(&mut file, &mut buf, stop)? {
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().into())
}

/// A copy's SHA-256, read back from the drive itself ([`FromDrive`]), and whether it was (the system may refuse).
/// `read` is told each piece's size.
pub(crate) fn hash_from_drive(path: &Path, read: &dyn Fn(u64), stop: &AtomicBool) -> io::Result<([u8; 32], bool)> {
    let mut file = FromDrive::open(path)?;
    let mut hash = Sha256::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(crate::stopped());
        }
        let piece = file.fill_buf()?;
        if piece.is_empty() {
            return Ok((hash.finalize().into(), file.past_memory()));
        }
        hash.update(piece);
        let n = piece.len();
        file.consume(n);
        read(n as u64);
    }
}

/// A buffer as big as the file, up to [`BUFFER`]: a small preset doesn't need a whole megabyte.
pub(crate) fn buffer_for(size: u64) -> usize {
    usize::try_from(size).unwrap_or(BUFFER).clamp(1, BUFFER)
}

/// Reads the next piece: `None` at the end. Tries again when the system interrupts a read; gives up with
/// `Interrupted` when you stop the run.
pub(crate) fn read_some(file: &mut File, buf: &mut [u8], stop: &AtomicBool) -> io::Result<Option<usize>> {
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(crate::stopped());
        }
        match file.read(buf) {
            Ok(0) => return Ok(None),
            Ok(n) => return Ok(Some(n)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Whether two files look the same: the same size, and times no further apart than a drive's clock steps.
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.len() == b.len()
        && match (a.modified(), b.modified()) {
            (Ok(x), Ok(y)) => x.duration_since(y).unwrap_or_else(|e| e.duration()) < SAME_TIME,
            _ => false,
        }
}

/// Puts a checked copy in place of the file there, a read-only one too (Windows won't replace those otherwise).
pub(crate) fn put_in_place(part: &Path, dest: &Path) -> io::Result<()> {
    let was_read_only = set_read_only(dest, false);
    fs::rename(part, dest).inspect_err(|_| {
        if was_read_only {
            set_read_only(dest, true);
        }
    })
}

/// Removes a temporary copy, a read-only one too.
pub(crate) fn remove_part(part: &Path) {
    set_read_only(part, false);
    let _ = fs::remove_file(part);
}

/// Windows only (elsewhere a read-only file can be replaced or removed anyway): makes a file read-only or not, and
/// says whether it changed.
pub(crate) fn set_read_only(path: &Path, read_only: bool) -> bool {
    #[cfg(windows)]
    {
        let Ok(meta) = fs::symlink_metadata(path) else { return false };
        if !meta.is_file() || meta.permissions().readonly() == read_only {
            return false;
        }
        let mut permissions = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(read_only);
        fs::set_permissions(path, permissions).is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = (path, read_only);
        false
    }
}

/// Gives a copied file the original's time. Opened only to change its times, so a read-only file (a library's own
/// samples often are) works too.
pub(crate) fn keep_time(copy: &Path, when: SystemTime) -> io::Result<()> {
    let mut options = File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        /// Windows' FILE_WRITE_ATTRIBUTES: enough to change a file's times, even a read-only one's.
        const WRITE_ATTRIBUTES: u32 = 0x100;
        options.access_mode(WRITE_ATTRIBUTES);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(copy)?.set_modified(when)
}
