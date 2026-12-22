//! Scanning the sample folders for new, changed, moved and gone sounds, and keeping what's found in the app's own sound
//! library (stage 2 of "the sound library grows again", review finding X1-own1). Since the C# app retired, nothing
//! did: new samples never showed on the Sounds page.
//!
//! As the C# app's `SoundOrganiser.Scan`: the folders are walked ([`scan::find_sounds`]); only files new or changed by
//! their size and time are listened to; renamed and moved ones keep everything you gave them; a folder on an unplugged
//! drive keeps its sounds ([`scan::plan`]). It all runs off the window's thread, on the bulk pool at low priority
//! (rule 21), a few sounds at a time, each few kept in one short write ([`grow`]).
//!
//! A file that couldn't be listened to is kept with why and left alone until it changes, or until the reader learns
//! to read more ([`mo_audio::READS`]): then the next scan tries just those again, once, and notes it in the library.
//! One that only couldn't be reached just now (its drive pulled out, another program holding it) isn't kept at all, so
//! the next scan finds it new or changed again (ZH-1, the review of 22 Dec 2026).
//!
//! Forgetting a sound takes what you gave it, so sounds that look gone are asked twice: of their own sample folder,
//! whose drive the library notes ([`scan::sift_gone`]), and of the whole library ([`scan::MOST_GONE`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDateTime};
use mo_library::scan::{Found, FoundFile, count_inside, is_inside};
use mo_sounds::compact::{self, grow};
use mo_sounds::scan::{self, FEW_GONE, LeftFor, LeftIn, MOST_GONE, ScanPlan};
use mo_sounds::{KnownSound, SoundsDb, analyse};
use rayon::prelude::*;

use crate::background;
use crate::backup::thousands;

/// How many sounds are listened to before what was found is kept: each write stays short, and a stop (the app closed)
/// loses no more than this.
const AT_A_TIME: usize = 64;

/// How many times that are listened to again, of the sounds the app hears better now, before the library notes how far
/// that has got.
const NOTED_EVERY: usize = 8;

/// What a scan did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scanned {
    /// How many sound files are in the sample folders.
    pub found: usize,
    /// What changed in the library.
    pub kept: grow::Kept,
    /// Of the files listened to, how many couldn't be (kept with why, as the C# app kept them).
    pub unreadable: usize,
    /// Of those, how many were new files: they aren't counted as new sounds found.
    pub unheard_new: usize,
    /// How many unchanged sounds that couldn't be listened to before were tried again, as the reader has learnt to
    /// read more since ([`mo_audio::READS`]). They count in [`grow::Kept::updated`], but not in `unreadable`: that
    /// they couldn't be read was known.
    pub tried_again: usize,
    /// Of those, how many could be listened to this time.
    pub heard_now: usize,
    /// How many unchanged sounds were listened to again as the app hears them better than it did
    /// ([`scan::heard_better`]). They count in [`grow::Kept::updated`].
    pub better: usize,
    /// How many files couldn't be reached just now ([`cant_reach`]): nothing was kept of them, and the next scan tries
    /// them again.
    pub unreached: usize,
    /// Why the library couldn't note that its unread sounds were tried, when it couldn't: they're tried again at the
    /// next scan, and nothing else is lost.
    pub unnoted: Option<String>,
    /// How many sounds looked gone but weren't forgotten: too many of the library at once ([`MOST_GONE`]).
    pub not_forgotten: usize,
    /// The sample folders whose sounds looked gone but weren't forgotten, as it may not be their own drive that's
    /// there, or they may have been moved ([`scan::sift_gone`]).
    pub left: Vec<LeftIn>,
    /// How long it took.
    pub took: Duration,
    /// Why it stopped part way, when it did: what was kept before stays kept, and the rest is tried again at the next
    /// scan.
    pub stopped: Option<String>,
    /// The files listened to and kept (new and changed sounds), for the page to read only their fingerprints, not
    /// every one again (review finding S-5).
    pub listened: Vec<String>,
}

/// Scans `folders` and keeps what's new, changed, moved or gone in the app's own sound library beside `sounds_db`.
/// `None` when there's nothing to scan: no folders, or no library that's the app's own (one still following
/// `sounds.db` is made from it instead). `progress` is told how many files have been listened to, of how many, before
/// the first and after each few; it's called on this thread. Waits for the work, so never on the window's thread.
///
/// An error when nothing could be done (the library couldn't be read); a write that fails once some are kept stops the
/// scan with what was kept ([`Scanned::stopped`]), for the page to take it.
pub fn scan(sounds_db: &Path, folders: &[String], progress: &dyn Fn(usize, usize)) -> Result<Option<Scanned>, String> {
    let began = Instant::now();
    let copy = compact::copy_of(sounds_db);
    if folders.is_empty() || compact::own_since(&copy).is_none() {
        return Ok(None);
    }
    // Settings shows how far it is, folder by folder, whatever happens to it ([`state`]).
    let mut told = Told::new(sounds_db, folders);
    let (found, empty) = background::on_bulk_pool(|| scan::find_sounds(folders));
    let known = match SoundsDb::open_read_only(&copy).and_then(|db| db.known_files()) {
        Ok(known) => known,
        Err(e) => {
            told.ended(Some(e.to_string()));
            return Err(e.to_string());
        }
    };
    let ScanPlan { mut listen, moves, forget } = scan::plan(&found, &empty, &known, folders);
    let mut scanned = Scanned { found: found.files.len(), ..Scanned::default() };
    let again = try_again(&copy, &mut listen, &found, &moves, folders);
    let better = hear_better(&copy, &found, &listen, &moves);
    told.found(&found, &listen, again.as_ref().map(|a| &a.added), better.as_ref().map_or(&[], |b| &b.files));
    let sifted = ask_folders(&copy, forget, &known, &found, folders);
    let forget = match sifted {
        Ok(sifted) => {
            scanned.left = sifted.left;
            // Which drive each folder is on is noted before any sound found there is kept: they're told by it.
            scanned.stopped = grow::note_folders(sounds_db, &sifted.notes).err().map(|e| e.to_string());
            let all_at_once = sifted.forget.len() - sifted.long_gone;
            if all_at_once > FEW_GONE && all_at_once as f64 > known.len() as f64 * MOST_GONE {
                scanned.not_forgotten = sifted.forget.len();
                Vec::new()
            } else {
                sifted.forget
            }
        }
        Err(why) => {
            scanned.stopped = Some(why);
            Vec::new()
        }
    };
    let to_do = ToDo {
        folders,
        listen: &listen,
        moves: &moves,
        forget: &forget,
        again: again.as_ref().map(|a| &a.added),
        better: better.as_ref(),
    };
    let progress = |done: usize, of: usize, files: &[FoundFile], heard: &[bool]| {
        told.listened(files, heard);
        progress(done, of);
    };
    if scanned.stopped.is_none() {
        match keep_all(sounds_db, &known, &to_do, &mut scanned, &progress) {
            // Noted only once every one was tried: a scan stopped part way, or one with an unread sound on an
            // unplugged drive or that couldn't be reached, tries them again at the next. A note that can't be written
            // costs only that.
            Ok(again_unreached) => {
                if again.is_some_and(|a| a.waiting + again_unreached == 0) {
                    scanned.unnoted = grow::note_unread_tried(sounds_db, scan::READS).err().map(|e| e.to_string());
                }
            }
            Err(why) => scanned.stopped = Some(why),
        }
    }
    scanned.took = began.elapsed();
    told.ended(scanned.stopped.clone());
    // Sounds joined, moved or went: the Songs list looks again for the samples it has marked missing.
    if scanned.kept.any() {
        SOUNDS_CHANGED.fetch_add(1, Ordering::Relaxed);
    }
    Ok(Some(scanned))
}

/// How many scans in this run have changed the sound library ([`sounds_changed`]).
static SOUNDS_CHANGED: AtomicU64 = AtomicU64::new(0);

/// How many scans in this run have kept new, changed, moved or gone sounds: when it goes up, the Songs list looks
/// again for the samples it has marked missing (a sample folder added in Settings may hold them).
pub fn sounds_changed() -> u64 {
    SOUNDS_CHANGED.load(Ordering::Relaxed)
}

/// Where scanning one sample folder is, or was at the last scan, for Settings' folder rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderScan {
    /// The folder, as the list has it.
    pub folder: String,
    /// How many sound files are in it (and the folders in it).
    pub files: usize,
    /// Of those, how many are new or changed, to listen to this scan.
    pub to_listen: usize,
    /// Of those, how many have been listened to so far.
    pub listened: usize,
    /// Of those, how many couldn't be.
    pub unreadable: usize,
    /// It couldn't be read (a drive unplugged, a folder gone): its sounds were kept as they were.
    pub away: bool,
}

/// Where scanning the sample folders is: the scan going now, or the last one this run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanState {
    /// The scan hasn't ended yet.
    pub running: bool,
    /// It's still looking for sound files: [`ScanState::folders`] is empty until it's done.
    pub looking: bool,
    /// The folders it scans, as the list had them when it started.
    pub scanning: Vec<String>,
    /// Each sample folder it scans.
    pub folders: Vec<FolderScan>,
    /// When it started, and when it ended.
    pub started: NaiveDateTime,
    pub ended: Option<NaiveDateTime>,
    /// Why it stopped part way, or couldn't be done, when it did.
    pub stopped: Option<String>,
}

impl ScanState {
    /// Whether this scan takes in `folder` (by the list's spelling): not one added after it started.
    pub fn scans(&self, folder: &str) -> bool {
        self.scanning.iter().any(|f| f == folder)
    }

    /// This folder's part of it, by the list's spelling.
    pub fn folder(&self, folder: &str) -> Option<&FolderScan> {
        self.folders.iter().find(|f| f.folder == folder)
    }
}

/// The scan state of each sound library scanned this run (the app has one; tests make many), newest last.
static STATES: Mutex<Vec<(PathBuf, ScanState)>> = Mutex::new(Vec::new());

/// Counts every change to [`STATES`], so a page can tell when to show it again ([`state_turn`]).
static STATE_TURN: AtomicU64 = AtomicU64::new(0);

/// Where scanning the sample folders into the library beside `sounds_db` is: `None` before its first scan this run.
pub fn state(sounds_db: &Path) -> Option<ScanState> {
    let states = STATES.lock().unwrap_or_else(PoisonError::into_inner);
    states.iter().find(|(db, _)| db == sounds_db).map(|(_, s)| s.clone())
}

/// [`state`] of the library scanned last this run, whichever it is: the app only ever scans its own.
pub fn latest_state() -> Option<ScanState> {
    STATES.lock().unwrap_or_else(PoisonError::into_inner).last().map(|(_, s)| s.clone())
}

/// Goes up each time a scan's state changes: a page showing it reads it again only then.
pub fn state_turn() -> u64 {
    STATE_TURN.load(Ordering::Relaxed)
}

/// Puts `state` in for the library beside `sounds_db`, as a scan would: for the screenshots, which scan nothing.
pub fn show_state(sounds_db: &Path, state: ScanState) {
    let mut states = STATES.lock().unwrap_or_else(PoisonError::into_inner);
    states.retain(|(db, _)| db != sounds_db);
    states.push((sounds_db.to_path_buf(), state));
    STATE_TURN.fetch_add(1, Ordering::Relaxed);
}

/// Tells [`STATES`] how a scan is going, folder by folder.
struct Told {
    sounds_db: PathBuf,
    folders: Vec<String>,
    /// The unchanged sounds listened to again: those that couldn't be read before, tried again as the reader learnt
    /// more ([`scan::Again::added`]), and those the app hears better now ([`scan::heard_better`]). They're not new,
    /// so the rows leave them out.
    again: HashSet<String>,
    /// Whether it was told the scan ended: if it's let go before (a scan that tripped up), it says so itself.
    ended: bool,
}

impl Drop for Told {
    fn drop(&mut self) {
        if !self.ended {
            self.ended(Some("It stopped on something the app didn't expect (the log says what).".to_owned()));
        }
    }
}

impl Told {
    /// A scan of `folders` started: looking for sound files.
    fn new(sounds_db: &Path, folders: &[String]) -> Told {
        let told =
            Told { sounds_db: sounds_db.to_path_buf(), folders: folders.to_vec(), again: HashSet::new(), ended: false };
        let started = Local::now().naive_local();
        let scanning = folders.to_vec();
        told.change(|s| *s = ScanState { running: true, looking: true, scanning, started, ..ScanState::default() });
        told
    }

    fn change(&self, change: impl FnOnce(&mut ScanState)) {
        let mut states = STATES.lock().unwrap_or_else(PoisonError::into_inner);
        let at = match states.iter().position(|(db, _)| *db == self.sounds_db) {
            Some(at) => at,
            None => {
                states.push((self.sounds_db.clone(), ScanState::default()));
                states.len() - 1
            }
        };
        // Newest last, for [`latest_state`].
        let mut this = states.remove(at);
        change(&mut this.1);
        states.push(this);
        STATE_TURN.fetch_add(1, Ordering::Relaxed);
    }

    /// The sound files are found, and `listen` are the ones to listen to: counted for each folder (a file in a folder
    /// inside another listed one counts in both). `again` and `better` are the ones left out ([`Told::again`]).
    fn found(&mut self, found: &Found, listen: &[FoundFile], again: Option<&HashSet<String>>, better: &[FoundFile]) {
        self.again = again.cloned().unwrap_or_default();
        self.again.extend(better.iter().map(|f| f.path.to_ascii_lowercase()));
        let new: Vec<FoundFile>;
        let listen = if self.again.is_empty() {
            listen
        } else {
            new = listen.iter().filter(|f| !self.again.contains(&f.path.to_ascii_lowercase())).cloned().collect();
            &new
        };
        let (files, to_listen) = background::on_bulk_pool(|| {
            (count_inside(&found.files, &self.folders), count_inside(listen, &self.folders))
        });
        let folders: Vec<FolderScan> = self
            .folders
            .iter()
            .zip(files.into_iter().zip(to_listen))
            .map(|(folder, (files, to_listen))| FolderScan {
                folder: folder.clone(),
                files,
                to_listen,
                away: found.unreadable.iter().any(|u| is_inside(folder, u)),
                ..FolderScan::default()
            })
            .collect();
        self.change(|s| {
            s.looking = false;
            s.folders = folders;
        });
    }

    /// These `files` were listened to, and whether each could be. One that couldn't be reached counts as unreadable
    /// too: the row says how many of its files the page can't show.
    fn listened(&self, files: &[FoundFile], heard: &[bool]) {
        self.change(|s| {
            for f in &mut s.folders {
                for (file, heard) in files.iter().zip(heard) {
                    if is_inside(&file.path, &f.folder) && !self.again.contains(&file.path.to_ascii_lowercase()) {
                        f.listened += 1;
                        f.unreadable += usize::from(!heard);
                    }
                }
            }
        });
    }

    /// The scan ended, done or stopped part way (`stopped`).
    fn ended(&mut self, stopped: Option<String>) {
        self.ended = true;
        let ended = Local::now().naive_local();
        self.change(|s| {
            s.running = false;
            s.looking = false;
            s.ended = Some(ended);
            s.stopped = stopped;
        });
    }
}

/// When the reader has learnt to read more since the sounds that couldn't be listened to were last tried
/// ([`scan::READS`]), adds just those to `listen`, to be tried again, once. Sounds read fine before aren't touched
/// (their size and time say they're the same). `None` when there's no need, or the library can't say just now: the
/// scan goes on without, and the next one asks again.
fn try_again(
    copy: &Path,
    listen: &mut Vec<FoundFile>,
    found: &Found,
    moves: &[(String, String)],
    folders: &[String],
) -> Option<scan::Again> {
    if grow::unread_tried(copy).ok()?.unwrap_or(0) >= scan::READS {
        return None;
    }
    let unread = SoundsDb::open_read_only(copy).and_then(|db| db.unread_files()).ok()?;
    // One renamed or moved since is tried under its new name.
    let now_at: HashMap<String, &String> = moves.iter().map(|(from, to)| (from.to_ascii_lowercase(), to)).collect();
    let unread: Vec<String> =
        unread.into_iter().map(|p| now_at.get(&p.to_ascii_lowercase()).map_or(p, |to| (*to).clone())).collect();
    Some(scan::again(listen, found, &unread, folders))
}

/// When the app has learnt to hear sounds better since they were listened to ([`scan::READS`]), the ones to listen to
/// again, once, after the new and changed ones ([`scan::heard_better`]). `None` when there's no need, or the library
/// can't say just now: the next scan asks again. The ones on an unplugged drive aren't waited for: they were heard
/// well enough to be there.
fn hear_better(copy: &Path, found: &Found, listen: &[FoundFile], moves: &[(String, String)]) -> Option<Better> {
    let got = grow::heard_again(copy).ok()?;
    if got.reads >= scan::READS {
        return None;
    }
    let mut heard = SoundsDb::open_read_only(copy).and_then(|db| db.heard_files()).ok()?;
    let now_at: HashMap<String, &String> = moves.iter().map(|(from, to)| (from.to_ascii_lowercase(), to)).collect();
    for h in &mut heard {
        if let Some(to) = now_at.get(&h.path.to_ascii_lowercase()) {
            h.path = (*to).clone();
        }
    }
    let kinds = mo_audio::read_anew_since(got.reads);
    let better = || scan::heard_better(found, &heard, listen, kinds, got.to.as_deref());
    Some(Better { files: background::on_bulk_pool(better), reads: got.reads })
}

/// The sounds the app hears better now ([`hear_better`]).
struct Better {
    files: Vec<FoundFile>,
    /// The reader all such sounds were listened to with before ([`grow::HeardAgain::reads`]).
    reads: i64,
}

/// Asks each sample folder that's there which of the sounds that look gone (`forget`) to forget ([`scan::sift_gone`]).
fn ask_folders(
    copy: &Path,
    forget: Vec<String>,
    known: &[KnownSound],
    found: &Found,
    folders: &[String],
) -> Result<scan::Sifted, String> {
    let away = scan::away(found, folders);
    let here: Vec<&str> =
        folders.iter().filter(|f| !away.iter().any(|a| is_inside(f, a))).map(String::as_str).collect();
    let noted = grow::folder_drives(copy, &here).map_err(|e| e.to_string())?;
    let here: Vec<scan::FolderNow<'_>> = here
        .into_iter()
        .zip(noted)
        .map(|(folder, noted)| scan::FolderNow { folder, drive: mo_space::clean::drive_id(Path::new(folder)), noted })
        .collect();
    let now = Local::now().timestamp();
    Ok(background::on_bulk_pool(|| scan::sift_gone(forget, known, &here, now)))
}

/// What a scan of `folders` has to do: [`ScanPlan`]'s parts, the unread sounds tried again among `listen`, if any (in
/// lower case, as [`scan::Again::added`] has them), and the ones to listen to again after them, if that's due.
struct ToDo<'a> {
    folders: &'a [String],
    listen: &'a [FoundFile],
    moves: &'a [(String, String)],
    forget: &'a [String],
    again: Option<&'a HashSet<String>>,
    better: Option<&'a Better>,
}

/// Follows the moved and gone sounds, then listens to the new and changed ones a few at a time, each few kept in one
/// write, then those the app hears better now, counting what was kept in `scanned` as it goes. How many of the unread
/// sounds tried again couldn't be reached.
fn keep_all(
    sounds_db: &Path,
    known: &[KnownSound],
    to_do: &ToDo<'_>,
    scanned: &mut Scanned,
    progress: &Progress<'_>,
) -> Result<usize, String> {
    let ToDo { folders, listen, moves, forget, again, better } = *to_do;
    let again = again.filter(|a| !a.is_empty());
    if !moves.is_empty() || !forget.is_empty() {
        let followed = grow::follow(sounds_db, moves, forget).map_err(|e| e.to_string())?;
        scanned.kept.moved = followed.moved;
        scanned.kept.forgotten = followed.forgotten;
    }
    let hear_again: &[FoundFile] = better.map_or(&[], |b| &b.files);
    let of = listen.len() + hear_again.len();
    if of > 0 {
        progress(0, of, &[], &[]);
    }
    // The paths the library knows (letter case aside, as SQLite compares them), to tell a new file that couldn't be
    // listened to from a changed one: gathered only once there's one.
    let mut known_paths: Option<HashSet<String>> = None;
    let mut done = 0;
    let mut again_unreached = 0;
    // The sample folders that went away while the scan listened (a drive pulled out): the rest of their files aren't
    // tried, as each would take a while to say so on a network drive.
    let mut went: Vec<&String> = Vec::new();
    let parts = listen.chunks(AT_A_TIME).map(|files| (files, false));
    let parts = parts.chain(hear_again.chunks(AT_A_TIME).map(|files| (files, true)));
    for (at, (files, is_better)) in parts.enumerate() {
        let hear = |f: &FoundFile| if went.iter().any(|w| is_inside(&f.path, w)) { None } else { listen_to(f) };
        let heard: Vec<Heard> = background::on_bulk_pool(|| files.par_iter().map(hear).collect());
        let could: Vec<bool> = heard.iter().map(|l| l.as_ref().is_some_and(|l| l.analysed.is_ok())).collect();
        let missed = heard.iter().filter(|l| l.is_none()).count();
        if missed > 0 {
            scanned.unreached += missed;
            went = folders.iter().filter(|f| !Path::new(f.as_str()).is_dir()).collect();
            again_unreached += files
                .iter()
                .zip(&heard)
                .filter(|(f, l)| l.is_none() && again.is_some_and(|a| a.contains(&f.path.to_ascii_lowercase())))
                .count();
        }
        let listened: Vec<grow::Listened> = heard.into_iter().flatten().collect();
        let kept = grow::keep(sounds_db, &listened).map_err(|e| e.to_string())?;
        scanned.kept.added += kept.added;
        scanned.kept.updated += kept.updated;
        scanned.listened.extend(listened.iter().map(|l| l.path.clone()));
        if let Some(b) = better.filter(|_| is_better) {
            scanned.better += listened.len();
            if at % NOTED_EVERY == 0 {
                note_better(sounds_db, b.reads, files.last());
            }
        }
        done += files.len();
        progress(done, of, files, &could);
        for l in &listened {
            if again.is_some_and(|a| a.contains(&l.path.to_ascii_lowercase())) {
                scanned.tried_again += 1;
                scanned.heard_now += usize::from(l.analysed.is_ok());
                continue;
            }
            if l.analysed.is_ok() {
                continue;
            }
            scanned.unreadable += 1;
            let known = known_paths.get_or_insert_with(|| {
                known
                    .iter()
                    .map(|k| &k.path)
                    .chain(moves.iter().map(|(_, to)| to))
                    .map(|p| p.to_ascii_lowercase())
                    .collect()
            });
            if !known.contains(&l.path.to_ascii_lowercase()) {
                scanned.unheard_new += 1;
            }
        }
    }
    if better.is_some() {
        note_better(sounds_db, scan::READS, None);
    }
    Ok(again_unreached)
}

/// Notes how far listening again to the sounds the app hears better now has got ([`grow::HeardAgain`]): all of them
/// with the reader `reads`, and since then as far as `last`. What it can't note costs only that they're listened to
/// once more, so it only goes in the log.
fn note_better(sounds_db: &Path, reads: i64, last: Option<&FoundFile>) {
    if let Err(e) = grow::note_heard_again(sounds_db, &grow::HeardAgain { reads, to: last.map(|f| f.path.clone()) }) {
        crate::log::warning("Sounds", &format!("Couldn't note which sounds were listened to again: {e}"));
    }
}

/// What [`keep_all`] tells as it goes: how many files have been listened to, of how many, and the few just listened to
/// with whether each could be.
type Progress<'a> = dyn Fn(usize, usize, &[FoundFile], &[bool]) + 'a;

/// What came of listening to a file; `None` when it couldn't be reached ([`cant_reach`]).
type Heard = Option<grow::Listened>;

/// Whether a sound file only couldn't be reached just now (its drive went away, the network did, another program holds
/// it), which says nothing of the file itself. Reading past its end, or being told no for good, does; so does a disk
/// that has lost part of it (Windows' errors 23 and 1392).
fn cant_reach(e: &mo_audio::AudioError) -> bool {
    use std::io::ErrorKind::{InvalidData, InvalidInput, PermissionDenied, UnexpectedEof, Unsupported};
    let mo_audio::AudioError::Io(e) = e else { return false };
    let lost = cfg!(windows) && matches!(e.raw_os_error(), Some(23 | 1392));
    !lost && !matches!(e.kind(), InvalidData | InvalidInput | PermissionDenied | UnexpectedEof | Unsupported)
}

/// Listens to one sound file. A file that can't be read, or that trips the reader up (a damaged file), is kept with
/// why, as the C# app kept it: it isn't listened to again until it changes. `None` when it couldn't be reached.
fn listen_to(file: &FoundFile) -> Heard {
    let path = Path::new(&file.path);
    let analysed = match mo_catch::catch(|| analyse::analyse_file(path)) {
        Ok(Ok(analysed)) => Ok(analysed),
        Ok(Err(e)) if cant_reach(&e) => return None,
        Ok(Err(e)) => Err(format!("Couldn't read the file: {e}")),
        Err(_) => Err("Couldn't read the file: it tripped the reader up (the file may be damaged)".to_owned()),
    };
    Some(grow::Listened { path: file.path.clone(), size: file.size, mtime: file.mtime, analysed })
}

/// What the log says a scan did.
pub fn scanned_line(s: &Scanned) -> String {
    let k = &s.kept;
    let mut line = format!(
        "{} sound files in the sample folders: {} new, {} listened to again, {} moved, {} gone, in {:.1} s",
        thousands(s.found),
        thousands(k.added),
        thousands(k.updated),
        thousands(k.moved),
        thousands(k.forgotten),
        s.took.as_secs_f32()
    );
    if s.unreadable > 0 {
        line.push_str(&format!("; {} couldn't be listened to", thousands(s.unreadable)));
    }
    if s.tried_again > 0 {
        line.push_str(&format!(
            "; {} that couldn't be read before were tried again, {} can be read now",
            thousands(s.tried_again),
            thousands(s.heard_now)
        ));
    }
    if let Some(why) = &s.unnoted {
        line.push_str(&format!("; couldn't note that they were tried, so they will be again: {why}"));
    }
    if s.better > 0 {
        line.push_str(&format!("; {} were listened to again as the app hears them better now", thousands(s.better)));
    }
    if s.unreached > 0 {
        line.push_str(&format!(
            "; {} couldn't be reached and are tried again at the next scan",
            thousands(s.unreached)
        ));
    }
    for left in &s.left {
        let why = match left.why {
            LeftFor::OtherDrive => "another drive is there now",
            LeftFor::AWeek => "they're most of it, so they're kept for a week",
            LeftFor::Unsure => "they're most of it, and it may be another drive",
        };
        let sounds = thousands(left.sounds);
        line.push_str(&format!("; {sounds} that look gone from {} were left, as {why}", left.folder));
    }
    if s.not_forgotten > 0 {
        line.push_str(&format!(
            "; {} that look gone were left, as that's over half the library",
            thousands(s.not_forgotten)
        ));
    }
    if let Some(why) = &s.stopped {
        line.push_str(&format!("; it stopped part way: {why}"));
    }
    line
}

/// What the card says once a scan that listened to sounds is done: a headline, and a line that's never empty.
pub fn scanned_card(s: &Scanned) -> (String, String) {
    let k = &s.kept;
    // A file that couldn't be listened to isn't a sound found.
    // Sounds listened to again because the app learnt more didn't change.
    let changed = k.updated.saturating_sub(s.tried_again + s.better);
    let title = match (k.added.saturating_sub(s.unheard_new), changed, s.tried_again, s.better) {
        (0, 0, 0, 0) if s.unreached > 0 && s.unreadable == 0 => "Couldn't reach your new sound files".to_owned(),
        (0, 0, 0, 0) => "Couldn't listen to your new sound files".to_owned(),
        (0, 0, 0, _) => "Listened to some sounds again".to_owned(),
        (0, 0, _, _) => "Tried the sounds that couldn't be read before".to_owned(),
        (0, _, _, _) => "Listened to your changed sounds".to_owned(),
        (1, _, _, _) => "Found a new sound".to_owned(),
        (n, _, _, _) => format!("Found {} new sounds", thousands(n)),
    };
    let mut detail = Vec::new();
    if changed > 0 {
        detail.push(format!("{} changed, listened to again", thousands(changed)));
    }
    if s.tried_again > 0 {
        detail.push(match s.heard_now {
            0 => format!("{} still can't be read", thousands(s.tried_again)),
            n if n == s.tried_again => format!("{} that couldn't be read before can be now", thousands(n)),
            n => format!("{} of {} that couldn't be read before can be now", thousands(n), thousands(s.tried_again)),
        });
    }
    if s.better > 0 {
        detail.push(format!("{} the app hears better now", thousands(s.better)));
    }
    if k.moved > 0 {
        detail.push(format!("{} moved", thousands(k.moved)));
    }
    if k.forgotten > 0 {
        detail.push(format!("{} gone", thousands(k.forgotten)));
    }
    if s.unreadable > 0 {
        detail.push(format!("{} couldn't be listened to", thousands(s.unreadable)));
    }
    if s.unreached > 0 {
        detail.push(format!("{} couldn't be reached, tried again next time", thousands(s.unreached)));
    }
    // Never empty: the card would keep saying how far listening got.
    if detail.is_empty() {
        return (title, "They're in your sound library now.".to_owned());
    }
    (title, format!("{}.", detail.join(", ")))
}

/// What the card says when a scan that listened to sounds stopped part way ([`Scanned::stopped`]).
pub fn stopped_card(s: &Scanned) -> (String, String) {
    let why = s.stopped.as_deref().unwrap_or_default().trim_end_matches('.');
    let k = &s.kept;
    if k.added + k.updated == 0 {
        return ("Couldn't keep your new sounds".to_owned(), format!("{why}. They're tried again at the next start."));
    }
    (
        "Couldn't keep all your new sounds".to_owned(),
        format!(
            "{} were kept, then: {why}. The rest are tried again at the next start.",
            thousands(k.added + k.updated)
        ),
    )
}

/// What the card says when sounds that look gone were left, of the whole library ([`MOST_GONE`]) or of a sample folder
/// where that's news ([`LeftIn::news`]); `None` when there's nothing to say.
pub fn looks_gone_line(s: &Scanned) -> Option<String> {
    let mut lines = Vec::new();
    if s.not_forgotten > 0 {
        lines.push(format!(
            "{} sounds look gone from your sample folders, over half your library, so they weren't forgotten. If a \
             drive or folder moved, check the sample folders in Settings.",
            thousands(s.not_forgotten)
        ));
    }
    for left in s.left.iter().filter(|l| l.news) {
        let why = match left.why {
            LeftFor::OtherDrive => "Another drive is in their place, so they were kept, with all you gave them.",
            LeftFor::AWeek => {
                "They're kept for a week. If you moved them, add their new folder in Settings, and they keep all you \
                 gave them."
            }
            LeftFor::Unsure => {
                "They were kept, in case their drive isn't plugged in. If they're really gone, take the folder off \
                 the list in Settings to hide them."
            }
        };
        let (sounds, look) = if left.sounds == 1 { ("sound", "looks") } else { ("sounds", "look") };
        lines.push(format!("{} {sounds} {look} gone from {}. {why}", thousands(left.sounds), left.folder));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_a_scan_did() {
        let s = Scanned {
            found: 453_885,
            kept: grow::Kept { added: 1_204, updated: 3, moved: 12, forgotten: 2 },
            unreadable: 2,
            unheard_new: 1,
            took: Duration::from_millis(61_250),
            ..Scanned::default()
        };
        assert_eq!(
            scanned_line(&s),
            "453,885 sound files in the sample folders: 1,204 new, 3 listened to again, 12 moved, 2 gone, in 61.2 s; \
             2 couldn't be listened to"
        );
        assert_eq!(
            scanned_card(&s),
            (
                "Found 1,203 new sounds".to_owned(),
                "3 changed, listened to again, 12 moved, 2 gone, 2 couldn't be listened to.".to_owned()
            )
        );
        let one = Scanned { kept: grow::Kept { added: 1, ..grow::Kept::default() }, ..Scanned::default() };
        assert_eq!(
            scanned_card(&one),
            ("Found a new sound".to_owned(), "They're in your sound library now.".to_owned())
        );
        let left = Scanned { not_forgotten: 230_000, ..Scanned::default() };
        assert!(looks_gone_line(&left).unwrap().starts_with("230,000 sounds look gone"));
        assert!(scanned_line(&left).ends_with("230,000 that look gone were left, as that's over half the library"));
        // One sample folder's, told once.
        let of = |why, news| LeftIn { folder: r"E:\".to_owned(), sounds: 1_204, why, news };
        let other = Scanned { left: vec![of(LeftFor::OtherDrive, true)], ..Scanned::default() };
        assert_eq!(
            looks_gone_line(&other).unwrap(),
            r"1,204 sounds look gone from E:\. Another drive is in their place, so they were kept, with all you gave them."
        );
        assert!(
            scanned_line(&other).ends_with(r"; 1,204 that look gone from E:\ were left, as another drive is there now")
        );
        let told = Scanned { left: vec![of(LeftFor::AWeek, false)], ..Scanned::default() };
        assert_eq!(looks_gone_line(&told), None);
        assert!(scanned_line(&told).contains("1,204 that look gone"));
        // Only new files that couldn't be listened to.
        let unheard = Scanned {
            kept: grow::Kept { added: 2, ..grow::Kept::default() },
            unreadable: 2,
            unheard_new: 2,
            ..Scanned::default()
        };
        assert_eq!(scanned_card(&unheard).0, "Couldn't listen to your new sound files");
        // Only files that couldn't be reached: nothing was kept of them.
        let unreached = Scanned { unreached: 1_100, ..Scanned::default() };
        assert_eq!(
            scanned_card(&unreached),
            (
                "Couldn't reach your new sound files".to_owned(),
                "1,100 couldn't be reached, tried again next time.".to_owned()
            )
        );
        // Only sounds the app hears better now.
        let better =
            Scanned { kept: grow::Kept { updated: 9, ..grow::Kept::default() }, better: 9, ..Scanned::default() };
        assert_eq!(
            scanned_card(&better),
            ("Listened to some sounds again".to_owned(), "9 the app hears better now.".to_owned())
        );
        // Only sounds tried again with a reader that reads more.
        let again = Scanned {
            kept: grow::Kept { updated: 40, ..grow::Kept::default() },
            tried_again: 40,
            heard_now: 37,
            ..Scanned::default()
        };
        assert_eq!(
            scanned_card(&again),
            (
                "Tried the sounds that couldn't be read before".to_owned(),
                "37 of 40 that couldn't be read before can be now.".to_owned()
            )
        );
        assert!(
            scanned_line(&again).ends_with("; 40 that couldn't be read before were tried again, 37 can be read now")
        );
        let none = Scanned { heard_now: 0, ..again.clone() };
        assert_eq!(scanned_card(&none).1, "40 still can't be read.");
        // Stopped part way, and before anything was kept.
        let stopped = Scanned {
            kept: grow::Kept { added: 128, ..grow::Kept::default() },
            stopped: Some("There isn't room on the disk.".to_owned()),
            ..Scanned::default()
        };
        assert_eq!(
            stopped_card(&stopped),
            (
                "Couldn't keep all your new sounds".to_owned(),
                "128 were kept, then: There isn't room on the disk. The rest are tried again at the next start."
                    .to_owned()
            )
        );
        assert!(scanned_line(&stopped).ends_with("; it stopped part way: There isn't room on the disk."));
        let none = Scanned { stopped: Some("busy".to_owned()), ..Scanned::default() };
        assert_eq!(stopped_card(&none).0, "Couldn't keep your new sounds");
    }
}
