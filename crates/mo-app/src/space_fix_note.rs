//! The app's note of the "(fixed)" Bitwig projects Fix wrote: each one's place, size and modified time as Fix left it
//! (the whole-app review of 14 Nov, FX-5). "Send every fixed Bitwig project to the Recycle Bin"
//! (`mo_space::bitwig::remove_fixed_projects`) sends only a "(fixed)" project still as Fix left it. One you've saved in
//! Bitwig since is your work (rule 3), so it stays, and the card names it (Solomon, 15 Nov 2026: "Skip ones I've saved
//! in"). Before, it went too.
//!
//! The note began when the app first ran with it ([`Note::since`]). A "(fixed)" project Fix wrote before then isn't on
//! it, so it goes only while Windows can tell it hasn't changed since it was made: it last changed within a minute of
//! being made ([`WRITING_TAKES`]), and before the note began. Saving in Bitwig doesn't change when a file was made on
//! Windows; on a Mac or Linux it may (a save can make a new file), so there one written before the note stays, as does
//! one whose drive doesn't say, or one copied from elsewhere (made after it last changed). One that isn't on the note
//! but changed after it began stays too. A file's entry stays when it goes to the Recycle Bin, so one put back (by the
//! app or by hand) is still as Fix left it; Fix writing the same name again takes its place. A damaged note begins
//! again as if it had always been kept ([`Note::since`] 0), so nothing it held goes until Fix writes it again. The note
//! keeps at most [`KEEP_AT_MOST`] (rule 28): past that, the ones Fix wrote longest ago go first (and stay on disk).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The file, in the data folder. Written whole ([`crate::backup::write_whole`]), so it's on that list.
pub const FILE_NAME: &str = "bitwig-fixed-projects.json";

/// How many "(fixed)" projects the note keeps at most (rule 28). A few hundred projects, fixed again and again under the
/// same names, keep it far below that. Each one Fix writes saves the whole note (a crash part way through Fix loses
/// none): at most half a megabyte, against the project Fix has just read, changed, written and read back.
pub const KEEP_AT_MOST: usize = 5_000;

/// How long Fix may take to write a "(fixed)" project, from making the file to its last byte: one written before the
/// note began and changed later than this after it was made has been saved in since. Opening a project in Bitwig and
/// saving it takes longer.
pub const WRITING_TAKES: Duration = Duration::from_secs(60);

/// How far a file's modified time may read from the time noted and still be the same: FAT keeps it to 2 seconds, and
/// a network drive may round it. Saving in Bitwig comes later than this, and the size must match too.
pub const SAME_TIME: Duration = Duration::from_secs(2);

/// Why a "(fixed)" project stays out of the Recycle Bin, from the note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stays {
    /// It has changed since Fix wrote it: you've saved in it, most likely. The card names it.
    Changed,
    /// The app has no note of Fix writing it as it is (written before the note began, or Fix's note of it was lost),
    /// so whether you've saved in it can't be told. The card names it, and says you can delete it yourself.
    NotNoted,
    /// When it last changed can't be read.
    NoTime,
    /// Free the space sent away the copies its save used: it's the one that plays now, so it's never binned here.
    Freed,
}

impl Stays {
    /// Why it stays, in plain words, as the log says it.
    pub fn why(self) -> &'static str {
        match self {
            Stays::Changed => "It has changed since Fix wrote it, so it's yours now: it stays.",
            Stays::NotNoted => {
                "The app has no record of Fix writing it as it is now, so whether you've saved in it can't be told: it \
                 stays."
            }
            Stays::NoTime => {
                "When it last changed can't be read, so whether you've saved in it can't be told: it stays."
            }
            Stays::Freed => {
                if cfg!(windows) {
                    "Its song's copies went to the Recycle Bin, so it's the one that plays now: it stays."
                } else {
                    "Its song's copies went to the Trash, so it's the one that plays now: it stays."
                }
            }
        }
    }
}

/// What the app has noted of what Fix wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// When the note began (Unix seconds): from then on, each "(fixed)" project Fix writes is on it. 0 for one begun
    /// again after it was damaged.
    pub since: i64,
    /// What Fix wrote, the newest last.
    #[serde(default)]
    pub written: Vec<Written>,
}

/// A "(fixed)" project as Fix left it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    pub path: String,
    pub bytes: u64,
    /// When it last changed, in nanoseconds from 1970.
    pub modified: u64,
    /// Free the space sent away the copies its save used (Solomon, 17 Nov 2026): it stays out of the Recycle Bin
    /// whatever else is true of it.
    #[serde(default)]
    pub freed: bool,
    /// Put on the note by Free the space, not by Fix (one Fix wrote before the note began, or whose note was lost): it
    /// comes off the note again once all its copies are back, so it's judged as one the note doesn't have, as before
    /// (the whole-app review of 19 Nov, FS-7).
    #[serde(default)]
    pub by_free: bool,
    /// Each Free the space that marked it, by the time the app's list of what it put in the Recycle Bin keeps it under:
    /// the mark comes off only once each of them has been put back (the whole-app review of 19 Nov, FS-1). Empty on a
    /// mark from before then, which stays.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub freed_by: Vec<i64>,
}

/// The file in the app's data folder.
pub fn file() -> PathBuf {
    crate::paths::data_dir().join(FILE_NAME)
}

/// What waits to be put on a note that couldn't be saved (its drive full, say), by the note's file: kept while the app
/// runs, put on with the next change, and counted by the bin button meanwhile.
struct Waiting {
    /// When each note begun in this run began, so one that couldn't be saved keeps its time.
    begun: Vec<(PathBuf, i64)>,
    /// What Fix wrote.
    written: Vec<(PathBuf, Written)>,
}

/// Notes that the Free the space that ran at `when` (the time the app's list of what it put in the Recycle Bin keeps
/// it under) sends away copies the save of the "(fixed)" project `fixed` used, in `file`: the button for every fixed
/// project leaves it while any Free that marked it hasn't been put back. One that isn't on the note yet is put on as
/// it is now. A note that can't be saved keeps the mark while the app runs, as Fix's own do (said in the log). Err when
/// the note or the fixed project can't be read, and nothing is marked then: nothing should go.
pub fn freed(file: &Path, fixed: &Path, when: i64) -> Result<(), String> {
    change(file, &[fixed.to_path_buf()], |w| {
        if !w.freed_by.contains(&when) {
            w.freed_by.push(when);
        }
        w.freed = true;
    })
}

/// How many times Free the space was done with its marks on fixed projects while the app runs ([`marks_changed`]).
static MARKS: AtomicU64 = AtomicU64::new(0);

/// Free the space is done with a project, its marks as they stay: on each fixed project whose song's copies went
/// ([`freed`]), off again where none did ([`unfreed`]). Only now, not as each is marked before the first copy goes: a
/// save the Songs list takes in stays on it, though the mark comes off a moment later.
pub fn marks_changed() {
    MARKS.fetch_add(1, Ordering::AcqRel);
}

/// A count that goes up each time Free the space has marked fixed projects ([`marks_changed`]): the Songs list takes
/// those in then, as they're the ones that play from now on (`crate::live`), though their files haven't changed.
pub fn marks_made() -> u64 {
    MARKS.load(Ordering::Acquire)
}

/// Whether Free the space's mark is on the fixed project `fixed` in `file` now, without changing the note. Err when
/// the note can't be read.
pub fn is_freed(file: &Path, fixed: &Path) -> Result<bool, String> {
    let waiting = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let text = fixed.to_string_lossy();
    let waits = waiting.written.iter().rev().find(|(f, w)| f == file && same(&w.path, &text)).map(|(_, w)| w.freed);
    if let Some(freed) = waits {
        return Ok(freed);
    }
    Ok(match load(file)? {
        Loaded::Note(note) => note.written.iter().any(|w| w.freed && same(&w.path, &text)),
        Loaded::Missing | Loaded::Damaged => false,
    })
}

/// Every fixed project with Free the space's mark on it in `file`, by its path as Space compares paths
/// (`mo_space::key`). Err when the note can't be read.
pub fn all_freed(file: &Path) -> Result<HashSet<String>, String> {
    Ok(read(file)?.freed)
}

/// Takes the mark of the Free the space that ran at `when` off these fixed projects again: nothing of theirs went
/// after all (Free marks them before the first copy goes, so a crash, a power cut or a kill part way through leaves
/// the mark on: the whole-app review of 19 Nov, FS-23), or all its copies came back. Once no Free's mark is left, the
/// fixed project is like any other again, and one only Free put on the note comes off it (FS-7). A mark from before
/// the app kept which Free set it stays. What can't be noted keeps the mark (said in the log).
pub fn unfreed(file: &Path, fixed: &[PathBuf], when: i64) {
    if let Err(why) = unmark(file, |w| fixed.iter().any(|f| same(&w.path, &f.to_string_lossy())), when) {
        crate::log::warning("Space", &why);
    }
}

/// Takes the mark of the Free the space that ran at `when` off the fixed projects in the folders whose copies all came
/// back with its Put back (`copies`, their paths in the project's `multi-samples` or `samples` folder; `missed`, those
/// that couldn't be put back, or have gone from the Recycle Bin). Another Free's mark stays until that one is put
/// back too (the whole-app review of 19 Nov, FS-1). What can't be noted is said in the log, and keeps the mark.
pub fn put_back(file: &Path, when: i64, copies: &[&str], missed: &[&str]) {
    let folder_of = |c: &str| Path::new(c).parent().and_then(Path::parent).map(|f| mo_space::key(&f.to_string_lossy()));
    let lost: HashSet<String> = missed.iter().filter_map(|c| folder_of(c)).collect();
    let back: HashSet<String> = copies.iter().filter_map(|c| folder_of(c)).filter(|f| !lost.contains(f)).collect();
    if back.is_empty() {
        return;
    }
    let in_back =
        |w: &Written| Path::new(&w.path).parent().is_some_and(|f| back.contains(&mo_space::key(&f.to_string_lossy())));
    if let Err(why) = unmark(file, in_back, when) {
        crate::log::warning("Space", &why);
    }
}

/// Puts the marks of the Free the space that ran at `from` under `to` instead: the time the app's list of what it put
/// in the Recycle Bin keeps it under, when that isn't the time it began with (another kept at the same second).
pub fn moved(file: &Path, from: i64, to: i64) {
    if from == to {
        return;
    }
    let mut waiting = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(note) = load_or_begin(file, &mut waiting) else { return };
    for mut w in note.written.into_iter().filter(|w| w.freed_by.contains(&from)) {
        for t in &mut w.freed_by {
            if *t == from {
                *t = to;
            }
        }
        waiting.written.retain(|(f, n)| !(f == file && same(&n.path, &w.path)));
        waiting.written.push((file.to_owned(), w));
    }
    if let Err(why) = load_or_begin(file, &mut waiting) {
        crate::log::warning("Space", &why);
    }
}

/// Takes the mark of the Free that ran at `when` off the fixed projects `which` picks: one with no Free's mark left
/// isn't freed any more, and one only Free put on the note comes off it. The note is saved straight away; when it
/// can't be, nothing changes (the marks stay: the safe side) and why is returned.
fn unmark(file: &Path, which: impl Fn(&Written) -> bool, when: i64) -> Result<(), String> {
    let mut waiting = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut note = load_or_begin(file, &mut waiting)?;
    let before = note.clone();
    for w in note.written.iter_mut().filter(|w| which(w) && w.freed_by.contains(&when)) {
        w.freed_by.retain(|&t| t != when);
        w.freed = !w.freed_by.is_empty();
    }
    note.written.retain(|w| w.freed || !w.by_free);
    if note == before {
        return Ok(());
    }
    serde_json::to_string(&note)
        .map_err(std::io::Error::other)
        .and_then(|text| crate::backup::write_whole(file, &text))
        .map_err(|e| format!("Couldn't take Free the space's mark off in {} ({e}), so it stays", file.display()))?;
    // The note saved holds what waited for it too.
    waiting.written.retain(|(f, _)| f != file);
    Ok(())
}

/// Changes these fixed projects' entries with `how`, through what waits to be put on the note: one that isn't on it
/// yet is put on as it is now (marked as put on by Free). Err when the note or a fixed project can't be read; a note
/// that can't be saved keeps the change while the app runs (said in the log).
fn change(file: &Path, fixed: &[PathBuf], how: impl Fn(&mut Written)) -> Result<(), String> {
    let mut waiting = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let note = load_or_begin(file, &mut waiting)?;
    let mut changed = Vec::new();
    for one in fixed {
        let text = one.to_string_lossy();
        let waits = waiting.written.iter().find(|(f, w)| f == file && same(&w.path, &text)).map(|(_, w)| w.clone());
        let mut written = match waits.or_else(|| note.written.iter().find(|w| same(&w.path, &text)).cloned()) {
            Some(w) => w,
            None => {
                let meta = fs::symlink_metadata(one)
                    .map_err(|e| format!("Couldn't note that {}'s copies go ({e})", one.display()))?;
                let modified = meta.modified().ok().and_then(nanos).unwrap_or(0);
                Written {
                    path: text.into_owned(),
                    bytes: meta.len(),
                    modified,
                    freed: false,
                    by_free: true,
                    freed_by: Vec::new(),
                }
            }
        };
        how(&mut written);
        changed.push(written);
    }
    for written in changed {
        waiting.written.retain(|(f, w)| !(f == file && same(&w.path, &written.path)));
        waiting.written.push((file.to_owned(), written));
    }
    load_or_begin(file, &mut waiting)?;
    if waiting.written.iter().any(|(f, _)| f == file) {
        crate::log::warning(
            "Space",
            &format!(
                "The note of what Free the space did couldn't be saved in {}: kept while the app runs",
                file.display()
            ),
        );
    }
    Ok(())
}

/// One change at a time to a note, from any thread, with what waits to be put on it.
static CHANGING: Mutex<Waiting> = Mutex::new(Waiting { begun: Vec::new(), written: Vec::new() });

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A time in nanoseconds from 1970; None before then, or past what 64 bits hold (the year 2554).
fn nanos(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().and_then(|d| u64::try_from(d.as_nanos()).ok())
}

/// Whether two times in nanoseconds are no further apart than `within`.
fn near(a: u64, b: u64, within: Duration) -> bool {
    u128::from(a.abs_diff(b)) <= within.as_nanos()
}

fn same(a: &str, b: &str) -> bool {
    mo_space::key(a) == mo_space::key(b)
}

/// What [`load`] found.
enum Loaded {
    Note(Note),
    Missing,
    /// Not a note (said in the log).
    Damaged,
}

/// The note in `file`. Err when it can't be read now.
fn load(file: &Path) -> Result<Loaded, String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(match serde_json::from_str(&text) {
            Ok(note) => Loaded::Note(note),
            Err(e) => {
                crate::log::warning(
                    "Space",
                    &format!(
                        "The note of what Fix wrote, {}, is damaged ({e}), so a new one begins: the \"(fixed)\" \
                         projects Fix wrote before now stay out of the Recycle Bin",
                        file.display()
                    ),
                );
                Loaded::Damaged
            }
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Loaded::Missing),
        Err(e) => Err(format!("The app's note of what Fix wrote can't be read now ({e}), so it stays.")),
    }
}

/// The note in `file`, begun if it isn't there (when this run first began it, for one that couldn't be saved), with
/// what waits to be put on it. Saved when that changed it; what still can't be saved waits on (said in the log). Call
/// it holding [`CHANGING`].
fn load_or_begin(file: &Path, waiting: &mut Waiting) -> Result<Note, String> {
    let (mut note, mut changed) = match load(file)? {
        Loaded::Note(note) => (note, false),
        Loaded::Missing => {
            let since = match waiting.begun.iter().find(|(f, _)| f == file) {
                Some(&(_, since)) => since,
                None => {
                    let since = now();
                    waiting.begun.push((file.to_owned(), since));
                    since
                }
            };
            (Note { since, written: Vec::new() }, true)
        }
        // Whatever it held is lost, so it's as if it had always been kept: one that isn't on it now stays.
        Loaded::Damaged => (Note { since: 0, written: Vec::new() }, true),
    };
    for (_, w) in waiting.written.iter().filter(|(f, _)| f == file) {
        note.written.retain(|n| !same(&n.path, &w.path));
        note.written.push(w.clone());
        changed = true;
    }
    if note.written.len() > KEEP_AT_MOST {
        note.written.drain(..note.written.len() - KEEP_AT_MOST);
    }
    if changed {
        let saved = serde_json::to_string(&note)
            .map_err(std::io::Error::other)
            .and_then(|text| crate::backup::write_whole(file, &text));
        match saved {
            Ok(()) => waiting.written.retain(|(f, _)| f != file),
            Err(e) => crate::log::warning(
                "Space",
                &format!(
                    "The note of what Fix wrote couldn't be saved in {} ({e}): kept while the app runs",
                    file.display()
                ),
            ),
        }
    }
    Ok(note)
}

/// Begins the note in `file` if it isn't there yet. As the app starts ([`begin_soon`]): a "(fixed)" project changed
/// after that and not on the note stays.
pub fn begin(file: &Path) {
    let mut waiting = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Err(why) = load_or_begin(file, &mut waiting) {
        crate::log::warning("Space", &why);
    }
}

/// [`begin`] in the data folder, away from the window's thread.
pub fn begin_soon() {
    if let Err(e) = crate::background::spawn("Fix note", || begin(&file())) {
        crate::log::warning("Space", &format!("Couldn't begin the note of what Fix writes: {e}"));
    }
}

/// Notes the "(fixed)" project Fix has just written, `fixed`, as it is now (in place of one noted before under that
/// name), in `file`. What can't be noted is said in the log (it then stays out of the Recycle Bin, as one the app has
/// no record of); one that can't be saved is kept while the app runs.
pub fn wrote(file: &Path, fixed: &Path) {
    let written = fs::symlink_metadata(fixed)
        .map_err(|e| e.to_string())
        .and_then(|m| Ok((m.len(), m.modified().map_err(|e| e.to_string())?)))
        .and_then(|(bytes, modified)| {
            let modified = nanos(modified).ok_or("its modified time is out of range")?;
            Ok(Written {
                path: fixed.to_string_lossy().into_owned(),
                bytes,
                modified,
                freed: false,
                by_free: false,
                freed_by: Vec::new(),
            })
        });
    let written = match written {
        Ok(written) => written,
        Err(e) => {
            crate::log::warning("Space", &format!("Couldn't note what Fix wrote, {} ({e})", fixed.display()));
            return;
        }
    };
    let mut waiting = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    waiting.written.retain(|(f, w)| !(f == file && same(&w.path, &written.path)));
    waiting.written.push((file.to_owned(), written));
    if let Err(why) = load_or_begin(file, &mut waiting) {
        crate::log::warning("Space", &format!("Couldn't note what Fix wrote, {}: {why}", fixed.display()));
    }
}

/// Whether the "(fixed)" project `fixed` is on the note in `file` and still as Fix wrote it (its size and when it last
/// changed): nobody has saved in it since. False when the note or the file can't be read, or it's a link; and for one
/// only Free the space put on the note ([`Written::by_free`]), as you may have saved in it before then (the whole-app
/// review of 19 Dec, ZC-6). Reads the disk: call it away from the window's thread.
pub fn as_noted(file: &Path, fixed: &Path) -> bool {
    let Ok(noted) = read(file) else { return false };
    let Ok(meta) = fs::symlink_metadata(fixed) else { return false };
    let Some(modified) = meta.modified().ok().and_then(nanos).filter(|_| meta.is_file()) else { return false };
    let key = mo_space::key(&fixed.to_string_lossy());
    noted
        .by_path
        .get(&key)
        .filter(|_| !noted.by_free.contains(&key))
        .is_some_and(|&(bytes, was)| bytes == meta.len() && near(modified, was, SAME_TIME))
}

/// The note as it was when the bin button was pressed.
#[derive(Clone, Debug)]
pub struct Noted {
    /// When it began, in nanoseconds from 1970.
    since: u64,
    /// Size and modified time, by the path as Space compares paths (`mo_space::key`).
    by_path: HashMap<String, (u64, u64)>,
    /// The ones Free the space sent the copies of, by the path as Space compares paths.
    freed: HashSet<String>,
    /// The ones Free the space put on the note, not Fix, by the same.
    by_free: HashSet<String>,
}

/// The note in `file`, for the bin button: begun now if it isn't there yet, with what Fix wrote this run that couldn't
/// be saved on it. Err when it can't be read now, and why every "(fixed)" project stays then.
fn read(file: &Path) -> Result<Noted, String> {
    let note = {
        let mut waiting = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
        load_or_begin(file, &mut waiting)?
    };
    Ok(Noted::from(&note))
}

impl From<&Note> for Noted {
    fn from(note: &Note) -> Self {
        Noted {
            since: u64::try_from(note.since).unwrap_or(0).saturating_mul(1_000_000_000),
            by_path: note.written.iter().map(|w| (mo_space::key(&w.path), (w.bytes, w.modified))).collect(),
            freed: note.written.iter().filter(|w| w.freed).map(|w| mo_space::key(&w.path)).collect(),
            by_free: note.written.iter().filter(|w| w.by_free).map(|w| mo_space::key(&w.path)).collect(),
        }
    }
}

impl Noted {
    /// Whether the "(fixed)" project at `path` is still as Fix left it, from its size, when it last changed and when it
    /// was made (None where that can't be trusted: [`Check`] gives it on Windows only). Err says why it stays.
    pub fn judge(
        &self,
        path: &Path,
        bytes: u64,
        modified: Option<SystemTime>,
        made: Option<SystemTime>,
    ) -> Result<(), Stays> {
        if self.freed.contains(&mo_space::key(&path.to_string_lossy())) {
            return Err(Stays::Freed);
        }
        let modified = modified.and_then(nanos).ok_or(Stays::NoTime)?;
        if let Some(&(was_bytes, was_modified)) = self.by_path.get(&mo_space::key(&path.to_string_lossy())) {
            return if bytes == was_bytes && near(modified, was_modified, SAME_TIME) {
                Ok(())
            } else {
                Err(Stays::Changed)
            };
        }
        // Not on the note: one written before it began may go, while it last changed before then and as it was made.
        if modified >= self.since {
            return Err(Stays::NotNoted);
        }
        match made.and_then(nanos) {
            Some(made) if near(modified, made, WRITING_TAKES) => Ok(()),
            Some(made) if modified > made => Err(Stays::Changed),
            // Copied from elsewhere (made after it last changed), or when it was made isn't known.
            _ => Err(Stays::NotNoted),
        }
    }
}

/// The bin button's check of each "(fixed)" project against the note (as `mo_space::bitwig::AsFixLeft` asks), keeping
/// why each one that stays does, for the card.
pub struct Check {
    noted: Result<Noted, String>,
    stayed: Mutex<HashMap<String, Stays>>,
}

impl Check {
    /// Reads the note in `file` (begun now if it isn't there yet), once for the whole bin press: Fix can't write
    /// meanwhile. Reads the disk: call it away from the window's thread.
    pub fn new(file: &Path) -> Self {
        Check { noted: read(file), stayed: Mutex::new(HashMap::new()) }
    }

    /// Whether the "(fixed)" project at `path`, with this metadata, is still as Fix left it. Err says why it stays.
    pub fn as_fix_left(&self, path: &Path, meta: &fs::Metadata) -> Result<(), String> {
        let noted = self.noted.as_ref().map_err(Clone::clone)?;
        let made = if cfg!(windows) { meta.created().ok() } else { None };
        noted.judge(path, meta.len(), meta.modified().ok(), made).map_err(|stays| {
            let mut stayed = self.stayed.lock().unwrap_or_else(PoisonError::into_inner);
            stayed.insert(mo_space::key(&path.to_string_lossy()), stays);
            stays.why().to_owned()
        })
    }

    /// Whether the "(fixed)" project last seen at `path` with this size and modified time (Unix seconds), which has gone
    /// since, was as Fix wrote it, with no Free the space's mark on it. No when the note can't be read, or only Free put
    /// it on ([`as_noted`]).
    pub fn was_as_fix_wrote(&self, path: &Path, bytes: i64, modified: i64) -> bool {
        let Ok(noted) = &self.noted else { return false };
        let key = mo_space::key(&path.to_string_lossy());
        let (Ok(bytes), Ok(modified)) = (u64::try_from(bytes), u64::try_from(modified)) else { return false };
        !noted.freed.contains(&key)
            && !noted.by_free.contains(&key)
            && noted
                .by_path
                .get(&key)
                .is_some_and(|&(was, at)| was == bytes && near(modified.saturating_mul(1_000_000_000), at, SAME_TIME))
    }

    /// Why each one that stayed did, by its path as Space compares paths (`mo_space::key`).
    pub fn stayed(&self) -> HashMap<String, Stays> {
        self.stayed.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mo-app-fix-note-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn at(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn at_ms(ms: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_millis(ms))
    }

    const BEGAN: u64 = 1_763_200_000;

    fn noted(since: u64, written: &[(&str, u64, u64)]) -> Noted {
        let written = written
            .iter()
            .map(|&(path, bytes, secs)| Written {
                path: path.to_owned(),
                bytes,
                modified: secs * 1_000_000_000,
                freed: false,
                by_free: false,
                freed_by: Vec::new(),
            })
            .collect();
        Noted::from(&Note { since: since as i64, written })
    }

    fn loaded(file: &Path) -> Note {
        match load(file).unwrap() {
            Loaded::Note(note) => note,
            _ => panic!("no note in {}", file.display()),
        }
    }

    #[test]
    fn one_on_the_note_goes_only_while_its_as_fix_left_it() {
        let noted = noted(BEGAN, &[("K:/Projects/Garage/Garage 2 (fixed).bwproject", 900, BEGAN + 60)]);
        let garage = Path::new(r"k:\projects\garage\Garage 2 (fixed).bwproject");
        // As Fix left it (the path as Space compares paths): it goes, whenever it was made.
        assert_eq!(noted.judge(garage, 900, at(BEGAN + 60), None), Ok(()));
        assert_eq!(noted.judge(garage, 900, at(BEGAN + 60), at(BEGAN - 3600)), Ok(()));
        // Its time read rounded (FAT keeps 2 seconds) is still the same.
        assert_eq!(noted.judge(garage, 900, at_ms((BEGAN + 62) * 1000), None), Ok(()));
        assert_eq!(noted.judge(garage, 900, at_ms((BEGAN + 58) * 1000), None), Ok(()));
        // Saved in since: a later time, or a new size.
        assert_eq!(noted.judge(garage, 900, at_ms((BEGAN + 62) * 1000 + 1), None), Err(Stays::Changed));
        assert_eq!(noted.judge(garage, 901, at(BEGAN + 60), None), Err(Stays::Changed));
        // When it last changed can't be read.
        assert_eq!(noted.judge(garage, 900, None, None), Err(Stays::NoTime));
    }

    #[test]
    fn one_written_before_the_note_began_goes_only_while_it_last_changed_as_it_was_made() {
        let before = noted(BEGAN, &[]);
        let old = Path::new("K:/Projects/Night/Night (fixed).bwproject");
        let fixed = BEGAN - 86_400;
        // Fix made it and wrote its last byte a moment later; on a FAT drive it's made once it's written.
        assert_eq!(before.judge(old, 900, at(fixed), at(fixed - 2)), Ok(()));
        assert_eq!(before.judge(old, 900, at(fixed), at(fixed + 2)), Ok(()));
        let took = WRITING_TAKES.as_secs();
        assert_eq!(before.judge(old, 900, at(fixed + took), at(fixed)), Ok(()));
        // Saved in after it was made (still before the note began).
        assert_eq!(before.judge(old, 900, at(fixed + took + 1), at(fixed)), Err(Stays::Changed));
        // Copied from another drive (made after it last changed), or when it was made isn't known: can't be told.
        assert_eq!(before.judge(old, 900, at(fixed), at(fixed + took + 1)), Err(Stays::NotNoted));
        assert_eq!(before.judge(old, 900, at(fixed), None), Err(Stays::NotNoted));
        // Changed after the note began, yet not on it.
        assert_eq!(before.judge(old, 900, at(BEGAN), at(BEGAN)), Err(Stays::NotNoted));
        assert_eq!(before.judge(old, 900, at(BEGAN + 3600), at(BEGAN + 3600)), Err(Stays::NotNoted));
        // A note begun again after damage holds nothing written before.
        assert_eq!(noted(0, &[]).judge(old, 900, at(fixed), at(fixed)), Err(Stays::NotNoted));
    }

    /// On a Mac or Linux a save can make a new file, so when one was made isn't trusted there: one written before the
    /// note began stays. Windows' is (here, made as it was written: it goes).
    #[test]
    fn one_written_before_the_note_began_stays_where_when_it_was_made_cant_be_trusted() {
        let d = folder("made");
        let file = d.join(FILE_NAME);
        // A note that begins an hour from now: the project below was written before it.
        let since = now() + 3600;
        crate::backup::write_whole(&file, &serde_json::to_string(&Note { since, written: Vec::new() }).unwrap())
            .unwrap();
        let fixed = d.join("Old (fixed).bwproject");
        fs::write(&fixed, b"BtWg").unwrap();
        let meta = fs::metadata(&fixed).unwrap();
        let expected = if cfg!(windows) { Ok(()) } else { Err(Stays::NotNoted.why().to_owned()) };
        assert_eq!(Check::new(&file).as_fix_left(&fixed, &meta), expected);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn what_fix_wrote_is_noted_as_it_is_and_the_note_begins_once() {
        let d = folder("wrote");
        let file = d.join(FILE_NAME);
        let fixed = d.join("Garage 2 (fixed).bwproject");
        fs::write(&fixed, b"BtWg fixed").unwrap();
        let before = now();
        begin(&file);
        let note = loaded(&file);
        assert!(note.since >= before && note.written.is_empty(), "{note:?}");
        // Beginning again changes nothing.
        let since = note.since - 10;
        crate::backup::write_whole(&file, &serde_json::to_string(&Note { since, written: Vec::new() }).unwrap())
            .unwrap();
        begin(&file);
        assert_eq!(loaded(&file).since, since);

        wrote(&file, &fixed);
        let meta = fs::metadata(&fixed).unwrap();
        let check = Check::new(&file);
        assert_eq!(check.noted.as_ref().unwrap().since, since as u64 * 1_000_000_000);
        assert_eq!(check.as_fix_left(&fixed, &meta), Ok(()));
        let note = loaded(&file);
        assert_eq!(note.written.len(), 1);
        assert_eq!((note.written[0].bytes, note.written[0].modified), (10, nanos(meta.modified().unwrap()).unwrap()));

        // Saved in since: it's no longer as Fix left it, and the check keeps why.
        fs::write(&fixed, b"BtWg saved in Bitwig").unwrap();
        let later = SystemTime::now() + Duration::from_secs(5);
        fs::File::options().write(true).open(&fixed).unwrap().set_modified(later).unwrap();
        let meta = fs::metadata(&fixed).unwrap();
        assert_eq!(check.as_fix_left(&fixed, &meta), Err(Stays::Changed.why().to_owned()));
        assert_eq!(check.stayed(), HashMap::from([(mo_space::key(&fixed.to_string_lossy()), Stays::Changed)]));
        // Fix writing that name again takes the old one's place.
        wrote(&file, &fixed);
        assert_eq!(loaded(&file).written.len(), 1);
        assert_eq!(Check::new(&file).as_fix_left(&fixed, &meta), Ok(()));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_note_begins_again_holding_nothing_and_one_that_cant_be_saved_keeps_its_time() {
        let d = folder("damaged");
        let file = d.join(FILE_NAME);
        fs::write(&file, "not json").unwrap();
        let read = read(&file).unwrap();
        assert!(read.since == 0 && read.by_path.is_empty());
        assert_eq!(loaded(&file).since, 0, "the new one is saved");

        // A note whose folder isn't there can't be saved: it keeps the time it began (here, as if long ago in this
        // run), and what Fix wrote is still counted while the app runs.
        let away = d.join("gone").join(FILE_NAME);
        begin(&away);
        assert!(!away.exists());
        CHANGING.lock().unwrap().begun.iter_mut().find(|(f, _)| f == &away).unwrap().1 = 1_000;
        let began = super::read(&away).unwrap().since;
        assert_eq!(began, 1_000 * 1_000_000_000);
        let fixed = d.join("Song (fixed).bwproject");
        fs::write(&fixed, b"BtWg").unwrap();
        wrote(&away, &fixed);
        let meta = fs::metadata(&fixed).unwrap();
        let check = Check::new(&away);
        assert_eq!(check.noted.as_ref().unwrap().since, began, "it began once");
        assert_eq!(check.as_fix_left(&fixed, &meta), Ok(()));
        // Once the note can be saved, it's put on it.
        fs::create_dir_all(away.parent().unwrap()).unwrap();
        begin(&away);
        let note = loaded(&away);
        assert_eq!((note.since as u64 * 1_000_000_000, note.written.len()), (began, 1));
        assert!(!CHANGING.lock().unwrap().written.iter().any(|(f, _)| f == &away), "nothing waits any more");
        // One that can't be read at all (a folder in its place) is why each stays.
        let folder_note = d.join("folder");
        fs::create_dir_all(&folder_note).unwrap();
        let check = Check::new(&folder_note);
        let why = check.as_fix_left(&fixed, &meta).unwrap_err();
        assert!(why.starts_with("The app's note of what Fix wrote can't be read now"), "{why}");
        assert!(check.stayed().is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    /// One Free the space put on the note (Fix wrote it before the note began) comes off it again once each Free that
    /// marked it is put back, so it's judged as before: you'd saved in it, so it stays (FS-1, FS-7).
    #[test]
    fn a_mark_comes_off_once_each_free_that_set_it_is_put_back() {
        let d = folder("by-free");
        let file = d.join(FILE_NAME);
        let fixed = d.join("Song/Song (fixed).bwproject");
        fs::create_dir_all(fixed.parent().unwrap()).unwrap();
        // The note begins first, so the fixed project (saved in after) is one it can't vouch for.
        begin(&file);
        fs::write(&fixed, b"BtWg saved in").unwrap();
        assert_eq!(is_freed(&file, &fixed), Ok(false));
        assert_eq!(freed(&file, &fixed, 100), Ok(()));
        assert_eq!(freed(&file, &fixed, 200), Ok(()));
        assert_eq!(is_freed(&file, &fixed), Ok(true));
        assert!(loaded(&file).written.iter().any(|w| w.by_free && w.freed && w.freed_by == [100, 200]));
        let copy = d.join("Song/multi-samples/Kicks-2.multisample").to_string_lossy().into_owned();
        // A Put back with a copy of this folder missed keeps its mark.
        put_back(&file, 100, &[&copy], &[&copy]);
        assert_eq!(is_freed(&file, &fixed), Ok(true));
        // All of the first Free's back: the second's mark stays (FS-1).
        put_back(&file, 100, &[&copy], &[]);
        assert_eq!(is_freed(&file, &fixed), Ok(true));
        // The first Free kept under another time: its mark moves with it.
        moved(&file, 200, 300);
        put_back(&file, 200, &[&copy], &[]);
        assert_eq!(is_freed(&file, &fixed), Ok(true));
        put_back(&file, 300, &[&copy], &[]);
        assert_eq!(is_freed(&file, &fixed), Ok(false));
        assert!(loaded(&file).written.is_empty(), "off the note, not left on it as Fix's own");
        let meta = fs::metadata(&fixed).unwrap();
        assert_eq!(Check::new(&file).as_fix_left(&fixed, &meta), Err(Stays::NotNoted.why().to_owned()));
        // Marked and nothing went: off again.
        assert_eq!(freed(&file, &fixed, 400), Ok(()));
        unfreed(&file, std::slice::from_ref(&fixed), 400);
        assert!(is_freed(&file, &fixed) == Ok(false) && loaded(&file).written.is_empty());
        // A mark from before the app kept which Free set it stays.
        let old = Note {
            since: 0,
            written: vec![Written {
                path: fixed.to_string_lossy().into_owned(),
                bytes: 1,
                modified: 1,
                freed: true,
                by_free: false,
                freed_by: Vec::new(),
            }],
        };
        crate::backup::write_whole(&file, &serde_json::to_string(&old).unwrap()).unwrap();
        put_back(&file, 100, &[&copy], &[]);
        assert_eq!(is_freed(&file, &fixed), Ok(true));
        // A note that can't be read says so, and nothing is marked.
        fs::write(&file, b"").unwrap();
        let _ = fs::remove_file(&file);
        fs::create_dir_all(&file).unwrap();
        assert!(is_freed(&file, &fixed).is_err());
        assert!(freed(&file, &fixed, 500).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    /// The whole-app review of 19 Dec, ZC-6: one Free put on the note, as it was then, may have been saved in before.
    #[test]
    fn one_only_free_put_on_the_note_isnt_as_fix_wrote_it() {
        let d = folder("free-only");
        let file = d.join(FILE_NAME);
        begin(&file);
        let (yours, fixes) = (d.join("Night (fixed).bwproject"), d.join("Night (fixed 2).bwproject"));
        fs::write(&yours, b"BtWg worked in").unwrap();
        fs::write(&fixes, b"BtWg").unwrap();
        wrote(&file, &fixes);
        assert_eq!(freed(&file, &yours, 100), Ok(()));
        assert_eq!(freed(&file, &fixes, 100), Ok(()));
        assert!(!as_noted(&file, &yours));
        assert!(as_noted(&file, &fixes));
        let both = [&yours, &fixes].map(|f| mo_space::key(&f.to_string_lossy()));
        assert_eq!(all_freed(&file), Ok(HashSet::from(both)));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_note_keeps_the_newest_it_may() {
        let d = folder("keep");
        let file = d.join(FILE_NAME);
        let written: Vec<Written> = (0..KEEP_AT_MOST + 2)
            .map(|n| Written {
                path: format!("K:/P/{n} (fixed).bwproject"),
                bytes: 1,
                modified: n as u64,
                freed: false,
                by_free: false,
                freed_by: Vec::new(),
            })
            .collect();
        let since = BEGAN as i64;
        crate::backup::write_whole(&file, &serde_json::to_string(&Note { since, written }).unwrap()).unwrap();
        let fixed = d.join("New (fixed).bwproject");
        fs::write(&fixed, b"BtWg").unwrap();
        wrote(&file, &fixed);
        let note = loaded(&file);
        assert_eq!(note.written.len(), KEEP_AT_MOST);
        assert_eq!(note.written[0].path, "K:/P/3 (fixed).bwproject", "the oldest go first");
        assert_eq!(note.written.last().unwrap().path, fixed.to_string_lossy());
        // What a crash part way through a save leaves of it, the start-up sweep clears (rule 28).
        assert!(crate::backup::WRITTEN_WHOLE.contains(&FILE_NAME));
        let _ = fs::remove_dir_all(&d);
    }
}
