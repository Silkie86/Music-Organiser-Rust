//! Watching folders (and everything under them) for files appearing, changing, moving or going, as the C# app's
//! `FolderWatch` does: what changed is reported together once the folders have been quiet for a moment, because a DAW
//! writes a project in several steps and a sample pack unzips thousands of files. This is how the app keeps up with
//! your projects while it's open, instead of walking every folder again.
//!
//! When too much changes at once for the system to name every file, or a whole folder moves, the watched folder is
//! reported as overflowed and the caller walks it instead.
//!
//! **What Windows doesn't say.** On Windows none of these is ever told (notify 8.2 passes on neither the error nor the
//! empty list Windows gives), so the watch doesn't count on hearing them:
//!
//! - Too much changed at once (a big folder copied in, a pack unzipped: about 100 file names), and Windows threw the
//!   whole list away. So after a burst ([`BURST`]) the folder is looked through again once it's quiet, and one where
//!   anything changed is looked through again every now and then ([`AGAIN_AFTER`]): [`Changes::again`].
//! - The watch of a folder ended (its drive was pulled out, a network place dropped). So each folder is looked at once a
//!   minute ([`LOOK_EVERY`]): one that wasn't there, or that went and came back, is watched (again) and looked through.
//! - Changes behind a folder link: they happen in the folder it points to. So the links the scan followed are watched on
//!   their own ([`FolderWatch::follow`]).
//!
//! A folder where nothing changes is never looked through for any of this, so a drive that's asleep stays asleep.
//!
//! The quiet wait is written here rather than taken from `notify-debouncer-full` (spec section 12 names it): that one
//! reports each file once *it* has been quiet, while the app wants one report once the whole folder is, with folders
//! to walk again when files can't be named.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use notify::event::{ModifyKind, RemoveKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::scan::{is_ignored, key_inside, looks_like_folder, path_key, skip_dir};

/// What changed while the folders were busy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Files that appeared, changed, moved or went, sorted ignoring case.
    pub files: Vec<String>,
    /// Watched folders where too much changed to name each file, or a folder moved or went: walk these again.
    pub overflowed: Vec<String>,
    /// Paths that went without the system saying whether each was a file or a folder (Windows never says), and that
    /// may have been a folder: the saves listed inside one are looked at again, with no walk.
    pub went: Vec<String>,
    /// Folders to look through again though nothing says a save changed in them (a watched folder, or a folder link in
    /// one): the system may have dropped some of what changed there, or they weren't there till now. Reported on
    /// their own, with nothing else, so the caller can look through them away from what waits for the rest.
    pub again: Vec<String>,
    /// Those of [`Changes::again`] that are there again after they weren't (their drive was plugged in, their network
    /// place is back), or are there for the first time since the watch began.
    pub back: Vec<String>,
}

/// The most project files a folder moved in is listed by; past that the watched folder is walked instead.
const MOVED_IN_LIMIT: usize = 5000;

/// The most entries a folder moved in is looked through for project files (a sample pack holds tens of thousands);
/// past that the watched folder is walked instead, by the scan's own threads.
const MOVED_IN_LOOK: usize = 20_000;

/// File types that are often there in music folders and are never folders: a path of one of these (or any audio) that
/// went without the system saying what it was is taken for a file. Any other name that went ("Beat.v2", "Mix.old") may
/// have been a folder: the saves listed inside it are looked at again (Windows never says which, and a folder that's
/// gone can't be asked).
const FILE_TYPES: [&str; 44] = [
    "7z",
    "aif",
    "aifc",
    "aiff",
    "als",
    "asd",
    "bak",
    "bwclip",
    "bwpreset",
    "cfg",
    "dat",
    "db",
    "dll",
    "exe",
    "fst",
    "fxb",
    "fxp",
    "gif",
    "ini",
    "jpeg",
    "jpg",
    "json",
    "lnk",
    "log",
    "m4a",
    "mid",
    "midi",
    "mp3",
    "multisample",
    "nki",
    "nmsv",
    "ogg",
    "part",
    "pdf",
    "png",
    "rar",
    "reapeaks",
    "sf2",
    "sfz",
    "tmp",
    "txt",
    "vstpreset",
    "wav",
    "zip",
];

/// The most paths that went kept for a look; past that, their watched folder is walked instead.
const MOST_WENT: usize = 1000;

/// How long changes wait at most while the folders stay busy (a long recording, a big unzip): a save made meanwhile
/// is reported after this, not only once everything stops.
const LONGEST_WAIT: Duration = Duration::from_secs(10);

/// How many different files or folders changing in a watched folder without [`STILL`] in between are a burst: Windows
/// may have dropped some of them (its list holds about 100 names, and holds none of them once it runs over), so the
/// folder is looked through again. Well under what fits, and well over what saving a song touches. Files, not changes:
/// one long recording is one file however often it's written to.
const BURST: usize = 50;

/// How long a watched folder must be still before it's looked through again: every change counts here, not only
/// project files, so a copy or an unzip still going isn't looked at half done.
const STILL: Duration = Duration::from_secs(10);

/// How long a burst that never stops waits at most before the folder is looked through anyway.
const LONGEST_BURST: Duration = Duration::from_secs(5 * 60);

/// How long after a watched folder was last looked through (or first watched) it's looked through again, once
/// something changed in it: this catches what a smaller burst dropped. Ten minutes: a look lists every folder in it,
/// a second or two's reading on a fast drive, so it's well under a hundredth of the time even while you work there; and
/// it follows a change, seconds later, so the drive is awake already (Windows puts one to sleep after 20 quiet minutes,
/// if at all). A folder nothing changes in is never looked through, however long it's been.
const AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);

/// How often each folder is looked at, whether it's there and still the one watched. One that's watched is held open by
/// its watch, so asking about it reads nothing from its drive (a sleeping one sleeps on).
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// A folder that takes long to answer (a network place that's gone: 20 seconds or so) is asked again only after this
/// many times as long.
const SLOW_LOOK_WAIT: u32 = 10;

/// How often in a row watching a folder that's there is tried when the system refuses it, until it goes and comes back.
const WATCH_TRIES: u8 = 3;

/// Whether changes behind a folder link in a watched folder aren't told on this system (Windows), so the link is watched
/// on its own ([`FolderWatch::follow`]) and looked through on its own.
pub const LINKS_APART: bool = cfg!(windows);

/// How the watch keeps time, and what it can't count on the system for: as this system needs it ([`Pace::here`]), or as
/// a test does.
#[derive(Clone, Copy, Debug)]
struct Pace {
    quiet: Duration,
    still: Duration,
    longest_burst: Duration,
    again_after: Duration,
    look_every: Duration,
    /// The system drops changes without a word when there are too many at once (Windows). Elsewhere it says so, and
    /// the folder counts as overflowed.
    drops_news: bool,
    /// As [`LINKS_APART`].
    links_apart: bool,
}

impl Pace {
    fn here(quiet: Duration) -> Pace {
        Pace {
            quiet,
            still: STILL,
            longest_burst: LONGEST_BURST,
            again_after: AGAIN_AFTER,
            look_every: LOOK_EVERY,
            drops_news: cfg!(windows),
            links_apart: LINKS_APART,
        }
    }
}

/// The system's watcher, shared by the watch's own threads, which only hold on to it while they use it: it ends with
/// the [`FolderWatch`].
type Shared = Mutex<RecommendedWatcher>;

fn lock(watcher: &Shared) -> MutexGuard<'_, RecommendedWatcher> {
    watcher.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Folders whose watch couldn't be begun again ([`Gather::renew`]), for the [`Keeper`] to begin at its next look.
type Lost = Arc<Mutex<Vec<String>>>;

/// Watches some folders until it's dropped. What was seen by then and not reported yet is still reported.
pub struct FolderWatch {
    /// Dropping the watcher ends its events, and with them the thread that gathers them.
    _watcher: Arc<Shared>,
    /// The folder links to watch too, for the thread that looks after the folders ([`Keeper`]); dropped, it ends.
    links: mpsc::Sender<Vec<String>>,
    links_apart: bool,
    count: usize,
    waiting: usize,
}

impl FolderWatch {
    /// Watches `folders` for files `wanted` says matter, leaving out what the scan leaves out, and calls `report` on a
    /// low-priority thread of its own once nothing has changed for `quiet`. One that isn't there is waited for: once
    /// it's there it's watched, and reported to be looked through ([`Changes::back`]).
    pub fn start(
        folders: &[String],
        wanted: fn(&str) -> bool,
        quiet: Duration,
        report: impl FnMut(Changes) + Send + 'static,
    ) -> notify::Result<FolderWatch> {
        FolderWatch::start_at(folders, wanted, Pace::here(quiet), report)
    }

    fn start_at(
        folders: &[String],
        wanted: fn(&str) -> bool,
        pace: Pace,
        report: impl FnMut(Changes) + Send + 'static,
    ) -> notify::Result<FolderWatch> {
        let (tx, rx) = mpsc::channel::<News>();
        // An empty entry names no folder (as a key it would be "/", with every other folder inside it).
        let folders: Vec<&String> = folders.iter().filter(|f| !f.trim().is_empty()).collect();
        // Every folder, once, to judge the files in it by: a folder inside another is still a root of its own, so a
        // save in K:\Music\Old\Backup (a root, inside the Backup folder K:\Music's walk skips) counts, as the scan
        // walks it on its own.
        let mut all: Vec<String> = Vec::new();
        for f in &folders {
            if !all.iter().any(|r| path_key(r) == path_key(f)) {
                all.push((*f).clone());
            }
        }
        // The same folder written twice, or one inside another, is watched once, as part of the outer one.
        let roots: Vec<String> = all
            .iter()
            .filter(|f| {
                let key = path_key(f);
                !all.iter().any(|o| o != *f && path_key(o) != key && key_inside(&key, &path_key(o)))
            })
            .cloned()
            .collect();
        // One watcher for every folder; each event is told apart by the folder it's inside.
        let told = tx.clone();
        let mut watcher = notify::recommended_watcher(move |e: notify::Result<Event>| {
            let _ = told.send(News::Event(e));
        })?;
        let kept: Vec<Kept> =
            roots.iter().map(|root| Kept { mark: watch_now(&mut watcher, root), ..Kept::new(root, false) }).collect();
        let watched: Vec<String> = kept.iter().filter(|k| k.mark.is_some()).map(|k| k.path.clone()).collect();
        let count = watched.len();
        let waiting = kept.len() - count;
        let watcher = Arc::new(Mutex::new(watcher));
        let lost = Lost::default();
        let gather = Gather::new(all, watched, wanted, pace, Arc::downgrade(&watcher), lost.clone());
        let keeper = Keeper { watcher: Arc::downgrade(&watcher), folders: kept, lost, tell: tx };
        let (links, asked) = mpsc::channel();
        // Rule 21: what they do (looking at a folder moved in) never gets in the way of the window or a DAW.
        let start = |name: &str, work: Box<dyn FnOnce() + Send>| {
            thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let _ = thread_priority::set_current_thread_priority(thread_priority::ThreadPriority::Min);
                    work();
                })
                .map_err(|e| notify::Error::generic(&e.to_string()))
        };
        start("Folder watch", Box::new(move || gather.run(rx, report)))?;
        // On a thread of its own: a folder whose drive or network place is away can take seconds to say so.
        start("Folder watch: drives", Box::new(move || keeper.run(asked, pace.look_every)))?;
        Ok(FolderWatch { _watcher: watcher, links, links_apart: pace.links_apart, count, waiting })
    }

    /// How many folders were being watched as the watch began.
    pub fn count(&self) -> usize {
        self.count
    }

    /// How many weren't there then, and are watched once they are.
    pub fn waiting(&self) -> usize {
        self.waiting
    }

    /// Watches the folder links the scan followed in the watched folders too ([`crate::scan::Found::links`]), these and
    /// no others from now on: Windows tells of a change behind one only to a watch of the link itself. What changes
    /// there is reported under the link's own path, as the scan lists it. Elsewhere the system's watch follows links by
    /// itself, and this does nothing.
    pub fn follow(&self, links: Vec<String>) {
        if self.links_apart {
            let _ = self.links.send(links);
        }
    }
}

/// What the gathering thread is told.
enum News {
    /// What the system says changed.
    Event(notify::Result<Event>),
    /// A folder (`link`: a folder link in one) is watched from now on; `back` when it wasn't there before.
    Watched { path: String, link: bool, back: bool },
    /// A folder isn't there any more, or isn't to be watched any more.
    Away(String),
}

/// Watches the folder at `path`, if it's there and the system will.
fn watch_now(watcher: &mut RecommendedWatcher, path: &str) -> Option<Mark> {
    if !Path::new(path).is_dir() {
        return None;
    }
    let mark = Mark::of(path)?;
    watcher.watch(Path::new(path), RecursiveMode::Recursive).ok()?;
    Some(mark)
}

/// What a folder was as its watch began, to tell whether it's still that one. A drive pulled out and put back is a new
/// one to whatever had something on it open, however quickly it was: the system's watch has ended, and on Windows it
/// doesn't say so.
///
/// On Windows: the folder held open, which fails to answer once its drive has gone. (Asked for nothing, and shared with
/// everyone, so it's in nobody's way: the watch itself holds the folder open too.)
#[cfg(windows)]
struct Mark(fs::File);

#[cfg(windows)]
impl Mark {
    fn of(path: &str) -> Option<Mark> {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Windows opens a folder only with this (FILE_FLAG_BACKUP_SEMANTICS).
        const A_FOLDER: u32 = 0x0200_0000;
        // Shared for reading, writing and removing.
        const SHARED: u32 = 1 | 2 | 4;
        fs::OpenOptions::new().access_mode(0).share_mode(SHARED).custom_flags(A_FOLDER).open(path).ok().map(Mark)
    }

    fn still(&self, path: &str) -> bool {
        self.0.metadata().is_ok() && Path::new(path).is_dir()
    }
}

/// Elsewhere: the drive and the folder's number on it.
#[cfg(not(windows))]
struct Mark((u64, u64));

#[cfg(not(windows))]
impl Mark {
    fn of(path: &str) -> Option<Mark> {
        use std::os::unix::fs::MetadataExt as _;
        fs::metadata(path).ok().map(|m| Mark((m.dev(), m.ino())))
    }

    fn still(&self, path: &str) -> bool {
        Mark::of(path).is_some_and(|now| now.0 == self.0)
    }
}

/// A folder the [`Keeper`] looks after.
struct Kept {
    path: String,
    link: bool,
    /// What it was as its watch began; none while it isn't watched.
    mark: Option<Mark>,
    /// Not looked at yet: a link just followed, which the caller has just walked.
    new: bool,
    /// How often in a row the system wouldn't watch it, though it's there.
    refused: u8,
    /// Not looked at again before this: it took long to answer.
    not_before: Option<Instant>,
}

impl Kept {
    fn new(path: &str, link: bool) -> Kept {
        Kept { path: path.to_owned(), link, mark: None, new: link, refused: 0, not_before: None }
    }
}

/// Keeps the watch on its folders as their drives come and go: looks at each now and then, and watches one that's there
/// and isn't watched (any more).
struct Keeper {
    watcher: Weak<Shared>,
    folders: Vec<Kept>,
    lost: Lost,
    tell: mpsc::Sender<News>,
}

impl Keeper {
    fn run(mut self, asked: mpsc::Receiver<Vec<String>>, every: Duration) {
        loop {
            match asked.recv_timeout(every) {
                Ok(links) => self.follow(&links),
                Err(RecvTimeoutError::Timeout) => {}
                // The watch has been dropped.
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.look();
        }
    }

    /// Takes `links` as the folder links to watch from now on.
    fn follow(&mut self, links: &[String]) {
        let wanted: HashSet<String> = links.iter().map(|l| path_key(l)).collect();
        let (stay, go): (Vec<Kept>, Vec<Kept>) =
            std::mem::take(&mut self.folders).into_iter().partition(|k| !k.link || wanted.contains(&path_key(&k.path)));
        self.folders = stay;
        for gone in go.iter().filter(|k| k.mark.is_some()) {
            self.unwatch(&gone.path);
        }
        for link in links {
            let key = path_key(link);
            if !self.folders.iter().any(|k| path_key(&k.path) == key) {
                self.folders.push(Kept::new(link, true));
            }
        }
    }

    fn unwatch(&self, path: &str) {
        if let Some(watcher) = self.watcher.upgrade() {
            let _ = lock(&watcher).unwatch(Path::new(path));
        }
        let _ = self.tell.send(News::Away(path.to_owned()));
    }

    fn look(&mut self) {
        // Not watched any more, though its drive may never have gone: begun again below, as one that's back.
        // Taken first: held through the loop, this lock and the watcher's could each wait for the other (a watch begun
        // again holds the watcher's).
        let lost = std::mem::take(&mut *self.lost.lock().unwrap_or_else(PoisonError::into_inner));
        for path in lost {
            if let Some(k) = self.folders.iter_mut().find(|k| k.path == path) {
                k.mark = None;
                self.unwatch(&path);
            }
        }
        for at in 0..self.folders.len() {
            let Some(k) = self.folders.get(at) else { return };
            if k.not_before.is_some_and(|at| Instant::now() < at) {
                continue;
            }
            let began = Instant::now();
            let path = k.path.clone();
            let there = Path::new(&path).is_dir();
            let watched = k.mark.is_some();
            let still = there && k.mark.as_ref().is_some_and(|m| m.still(&path));
            if watched && !still {
                self.unwatch(&path);
            }
            let Some(k) = self.folders.get_mut(at) else { return };
            if !still {
                k.mark = None;
            }
            if !there {
                k.refused = 0;
            } else if !still && k.refused < WATCH_TRIES {
                let Some(watcher) = self.watcher.upgrade() else { return };
                k.mark = watch_now(&mut lock(&watcher), &path);
                if k.mark.is_some() {
                    k.refused = 0;
                    let _ = self.tell.send(News::Watched { path, link: k.link, back: !k.new });
                } else {
                    k.refused += 1;
                }
            }
            k.new = false;
            let took = began.elapsed();
            k.not_before = (took >= Duration::from_secs(1)).then(|| Instant::now() + took * SLOW_LOOK_WAIT);
        }
    }
}

#[derive(Default)]
struct Pending {
    /// By each path's [`path_key`], so one file named in two cases or with other slashes is one change.
    files: BTreeMap<String, String>,
    overflowed: BTreeSet<String>,
    went: BTreeMap<String, String>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.overflowed.is_empty() && self.went.is_empty()
    }

    fn len(&self) -> usize {
        self.files.len() + self.overflowed.len() + self.went.len()
    }

    fn take(&mut self) -> Changes {
        let p = std::mem::take(self);
        Changes {
            files: p.files.into_values().collect(),
            overflowed: p.overflowed.into_iter().collect(),
            went: p.went.into_values().collect(),
            ..Changes::default()
        }
    }
}

/// A folder that's watched, and what has gone on in it since it was last looked through.
struct Place {
    path: String,
    /// It as a [`path_key`], and where it really is (a Mac names `/var/…` as `/private/var/…`).
    keys: (String, Option<String>),
    link: bool,
    /// The different files and folders that changed since it was last still, up to [`BURST`] of them, by a hash.
    names: HashSet<u64>,
    /// When the first of those changed, and the last thing; none since it was last looked through.
    first: Option<Instant>,
    last: Option<Instant>,
    /// When it was last looked through, or its watch began.
    looked: Instant,
}

impl Place {
    fn new(path: String, link: bool) -> Place {
        let keys = keys_of(&path);
        Place { path, keys, link, names: HashSet::new(), first: None, last: None, looked: Instant::now() }
    }

    fn holds(&self, key: &str) -> bool {
        holds(&self.keys, key)
    }

    /// The file or folder with this [`path_key`] changed in it at `now`.
    fn saw(&mut self, key: &str, now: Instant, pace: &Pace) {
        // Still since: what changed then is no part of a burst now.
        if self.last.is_some_and(|last| now.saturating_duration_since(last) >= pace.still) {
            self.names.clear();
        }
        if self.names.is_empty() {
            self.first = Some(now);
        }
        self.last = Some(now);
        if self.names.len() < BURST {
            let mut hash = DefaultHasher::new();
            key.hash(&mut hash);
            self.names.insert(hash.finish());
        }
    }

    fn burst(&self) -> bool {
        self.names.len() >= BURST
    }

    /// When it's to be looked through again; never while nothing has changed in it since it was.
    fn due(&self, pace: &Pace) -> Option<Instant> {
        let still = self.last? + pace.still;
        Some(if self.burst() {
            still.min(self.first? + pace.longest_burst)
        } else {
            still.max(self.looked + pace.again_after)
        })
    }

    fn looked_through(&mut self, now: Instant) {
        self.names.clear();
        (self.first, self.last, self.looked) = (None, None, now);
    }
}

/// A folder as a [`path_key`], and where it really is, if that can be told.
fn keys_of(path: &str) -> (String, Option<String>) {
    (path_key(path), fs::canonicalize(path).ok().and_then(|c| c.to_str().map(path_key)))
}

/// Whether the path with the key `path` is in the folder with `keys` ([`keys_of`]).
fn holds(keys: &(String, Option<String>), path: &str) -> bool {
    key_inside(path, &keys.0) || keys.1.as_ref().is_some_and(|real| key_inside(path, real))
}

struct Gather {
    /// Every folder files are judged by (the scan's roots, inner ones too).
    roots: Vec<String>,
    /// The folders actually watched (the outermost, and folder links in them): all but the links walked again when the
    /// system loses track without saying where.
    places: Vec<Place>,
    /// Each root as [`keys_of`] gives it.
    keys: Vec<(String, Option<String>)>,
    pace: Pace,
    watcher: Weak<Shared>,
    lost: Lost,
    wanted: fn(&str) -> bool,
    changes: Pending,
    /// Whether the event being taken in touched a file that matters, new or already waiting (a DAW writing one save
    /// in several steps), or a folder to walk: the quiet wait then starts again.
    touched: bool,
}

impl Gather {
    fn new(
        roots: Vec<String>,
        watched: Vec<String>,
        wanted: fn(&str) -> bool,
        pace: Pace,
        watcher: Weak<Shared>,
        lost: Lost,
    ) -> Gather {
        let places: Vec<Place> = watched.into_iter().map(|w| Place::new(w, false)).collect();
        // Where a folder really is can only be told while it's there: the others' once they are ([`Gather::watched`]).
        let keys = roots
            .iter()
            .map(|r| {
                let key = path_key(r);
                if places.iter().any(|p| key_inside(&key, &p.keys.0)) { keys_of(r) } else { (key, None) }
            })
            .collect();
        Gather { roots, places, keys, pace, watcher, lost, wanted, changes: Pending::default(), touched: false }
    }

    fn run(mut self, rx: mpsc::Receiver<News>, mut report: impl FnMut(Changes)) {
        let quiet = self.pace.quiet;
        // When the last change that mattered came, and when the first still waiting did.
        let (mut last, mut first) = (Instant::now(), Instant::now());
        loop {
            let mut wait = if self.changes.is_empty() {
                Duration::from_secs(3600)
            } else {
                quiet.saturating_sub(last.elapsed()).min(LONGEST_WAIT.saturating_sub(first.elapsed()))
            };
            if let Some(due) = self.places.iter().filter_map(|p| p.due(&self.pace)).min() {
                wait = wait.min(due.saturating_duration_since(Instant::now()));
            }
            match rx.recv_timeout(wait) {
                Ok(News::Watched { path, link, back }) => {
                    self.watched(&path, link);
                    // Nobody has looked in it since it went, or since the watch began.
                    if back {
                        report(Changes { again: vec![path.clone()], back: vec![path], ..Changes::default() });
                    }
                }
                Ok(News::Away(path)) => self.places.retain(|p| p.path != path),
                Ok(News::Event(event)) => {
                    let before = self.changes.len();
                    self.touched = false;
                    self.take_in(event);
                    // Only a change that matters starts the quiet wait again: a folder busy with other files (a
                    // recording, an unzip) doesn't hold a save back. A save still being written does, even when
                    // it's already waiting.
                    if self.touched {
                        if before == 0 {
                            first = Instant::now();
                        }
                        last = Instant::now();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    // The watch was dropped (the project folders changed on Settings, and another took its place): what
                    // it had seen and not told yet is told, or a save made just before is missed until the next start
                    // (the whole-app review of 19 Dec, BG-6).
                    if !self.changes.is_empty() {
                        report(self.changes.take());
                    }
                    let again: Vec<String> = self.places.iter().filter(|p| p.burst()).map(|p| p.path.clone()).collect();
                    if !again.is_empty() {
                        report(Changes { again, ..Changes::default() });
                    }
                    return;
                }
            }
            if !self.changes.is_empty() && (last.elapsed() >= quiet || first.elapsed() >= LONGEST_WAIT) {
                report(self.changes.take());
            }
            let again = self.take_due(Instant::now());
            if !again.is_empty() {
                again.iter().for_each(|path| self.renew(path));
                report(Changes { again, ..Changes::default() });
            }
        }
    }

    /// `path` is watched from now on.
    fn watched(&mut self, path: &str, link: bool) {
        let place = Place::new(path.to_owned(), link);
        for (root, keys) in self.roots.iter().zip(&mut self.keys) {
            if key_inside(&keys.0, &place.keys.0) {
                *keys = keys_of(root);
            }
        }
        self.places.retain(|p| p.keys.0 != place.keys.0);
        self.places.push(place);
    }

    /// The watched folders to look through again by `now` ([`Place::due`]), which then count as looked through.
    fn take_due(&mut self, now: Instant) -> Vec<String> {
        let mut again = Vec::new();
        for place in &mut self.places {
            if place.due(&self.pace).is_some_and(|due| due <= now) {
                place.looked_through(now);
                again.push(place.path.clone());
            }
        }
        again
    }

    /// Begins the system's watch of a folder again, before it's looked through: Windows' may have ended without a word
    /// (it gives an error rather than an empty list for a network place where too much changed at once).
    fn renew(&self, path: &str) {
        if self.pace.drops_news
            && let Some(watcher) = self.watcher.upgrade()
        {
            let mut watcher = lock(&watcher);
            let _ = watcher.unwatch(Path::new(path));
            // Refused, its drive may have gone again, or only not answered just then, which the keeper can't see (its
            // own hold on the folder lives through that): it's told.
            let refused = watcher.watch(Path::new(path), RecursiveMode::Recursive).is_err();
            drop(watcher);
            if refused {
                self.lost.lock().unwrap_or_else(PoisonError::into_inner).push(path.to_owned());
            }
        }
    }

    /// Counts what changed, whatever it was, towards the folder it's in being looked through again.
    fn count(&mut self, paths: &[String], now: Instant) {
        if !self.pace.drops_news {
            return;
        }
        for path in paths {
            let key = path_key(path);
            let innermost = self.places.iter_mut().filter(|p| p.holds(&key)).max_by_key(|p| p.keys.0.len());
            if let Some(place) = innermost {
                place.saw(&key, now, &self.pace);
            }
        }
    }

    /// The watched folder `path` is in: the innermost, should one be inside another.
    fn root_of(&self, path: &str) -> Option<String> {
        let key = path_key(path);
        self.roots
            .iter()
            .zip(&self.keys)
            .filter(|(_, keys)| holds(keys, &key))
            .max_by_key(|(_, (k, _))| k.split('/').count())
            .map(|(r, _)| r.clone())
    }

    fn file(&mut self, path: &str) {
        if (self.wanted)(path) && !is_ignored(path, &self.roots) {
            self.changes.files.entry(path_key(path)).or_insert_with(|| path.to_owned());
            self.touched = true;
        }
    }

    fn overflow(&mut self, path: Option<&str>) {
        self.touched = true;
        match path.and_then(|p| self.root_of(p)) {
            Some(root) => {
                self.changes.overflowed.insert(root);
            }
            // Not told where: every watched folder is walked again.
            None => {
                let watched = self.places.iter().filter(|p| !p.link).map(|p| p.path.clone());
                self.changes.overflowed.extend(watched);
            }
        }
    }

    fn take_in(&mut self, event: notify::Result<Event>) {
        let event = match event {
            Ok(e) => e,
            Err(e) => {
                // The system lost track (its list of changes ran over): walk the folders it names, or all of them.
                let paths: Vec<String> = e.paths.iter().filter_map(|p| p.to_str().map(str::to_owned)).collect();
                if paths.is_empty() {
                    self.overflow(None);
                }
                paths.iter().for_each(|p| self.overflow(Some(p)));
                return;
            }
        };
        let paths: Vec<String> = event.paths.iter().filter_map(|p| p.to_str().map(str::to_owned)).collect();
        if event.need_rescan() {
            if paths.is_empty() {
                self.overflow(None);
            }
            paths.iter().for_each(|p| self.overflow(Some(p)));
            return;
        }
        if !matches!(event.kind, EventKind::Access(_)) {
            self.count(&paths, Instant::now());
        }
        match event.kind {
            EventKind::Create(_) => paths.iter().for_each(|p| self.appeared(p)),
            EventKind::Remove(RemoveKind::File) => paths.iter().for_each(|p| self.file(p)),
            EventKind::Remove(RemoveKind::Folder) => paths.iter().for_each(|p| self.overflow(Some(p))),
            EventKind::Remove(_) => paths.iter().for_each(|p| self.gone(p)),
            EventKind::Modify(ModifyKind::Name(mode)) => match (mode, paths.as_slice()) {
                (RenameMode::Both, [from, to]) => {
                    if Path::new(to).is_dir() {
                        self.overflow(Some(to));
                    } else {
                        self.file(from);
                        self.file(to);
                    }
                }
                (RenameMode::From, _) => paths.iter().for_each(|p| self.gone(p)),
                (RenameMode::To, _) => paths.iter().for_each(|p| self.appeared(p)),
                // The system couldn't say which end it is: a path that's there now arrived, one that isn't went.
                _ => paths.iter().for_each(|p| if Path::new(p).exists() { self.appeared(p) } else { self.gone(p) }),
            },
            EventKind::Modify(_) | EventKind::Any | EventKind::Other => {
                // A folder's own date changes as files come and go in it; its files report themselves.
                let wanted = self.wanted;
                paths.iter().filter(|p| wanted(p) && !Path::new(p.as_str()).is_dir()).for_each(|p| self.file(p));
            }
            EventKind::Access(_) => {}
        }
    }

    fn appeared(&mut self, path: &str) {
        if !Path::new(path).is_dir() {
            self.file(path);
            return;
        }
        // A folder link put in the folder: what's behind it may need a watch of its own, which the walk sees to.
        if self.pace.links_apart && fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
            self.overflow(Some(path));
            return;
        }
        // A folder moved in from elsewhere arrives whole, as one event: its files aren't named one by one, so list
        // them (a folder made empty reports its files itself as they're added, and lists as nothing here).
        let mut look = Look { wanted: self.wanted, files: Vec::new(), seen: 0 };
        if look.list(Path::new(path), 0).is_err() || look.files.len() > MOVED_IN_LIMIT || look.seen > MOVED_IN_LOOK {
            self.overflow(Some(path));
        } else {
            look.files.iter().for_each(|f| self.file(f));
        }
    }

    /// A path that went without the system saying whether it was a file or a folder.
    fn gone(&mut self, path: &str) {
        if (self.wanted)(path) {
            self.file(path);
        } else if may_be_folder(path) && self.root_of(path).is_some() && !is_ignored(&format!("{path}/x"), &self.roots)
        {
            // Perhaps a folder: its files aren't named one by one, and it can't be told from a file any more except
            // by its name. A hidden file (".DS_Store") is never taken for one, nor one in a folder the scan skips.
            if self.changes.went.len() >= MOST_WENT {
                self.overflow(Some(path));
            } else {
                self.changes.went.entry(path_key(path)).or_insert_with(|| path.to_owned());
                self.touched = true;
            }
        }
    }
}

/// Whether a path that went may have been a folder: any name but a hidden one or one of the [`FILE_TYPES`].
fn may_be_folder(path: &str) -> bool {
    let name = mo_formats::paths::file_name(path);
    if name.starts_with('.') {
        return false;
    }
    looks_like_folder(path) || {
        let ext = mo_formats::paths::extension(name).get(1..).unwrap_or_default();
        !FILE_TYPES.iter().any(|t| t.eq_ignore_ascii_case(ext)) && !mo_formats::textscan::is_audio_path(path)
    }
}

/// Looks through a folder moved in for project files.
struct Look {
    wanted: fn(&str) -> bool,
    files: Vec<String>,
    /// Entries looked at so far.
    seen: usize,
}

impl Look {
    /// How deep it goes, as the scan: it also stops a folder link back up its own tree.
    const DEEPEST: usize = 64;

    fn list(&mut self, dir: &Path, depth: usize) -> std::io::Result<()> {
        let parent = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
        for entry in fs::read_dir(dir)? {
            if self.files.len() > MOVED_IN_LIMIT || self.seen > MOVED_IN_LOOK {
                return Ok(());
            }
            self.seen += 1;
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.to_str().map(str::to_owned) else { continue };
            // A link is followed to what it points at, as the scan does.
            let is_dir = match entry.file_type()? {
                k if k.is_symlink() => fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false),
                k => k.is_dir(),
            };
            if is_dir {
                let folder = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                if depth < Self::DEEPEST && !skip_dir(folder, &parent) {
                    self.list(&path, depth + 1)?;
                }
            } else if (self.wanted)(&name) {
                self.files.push(name);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::is_project_file;
    use notify::event::CreateKind;
    use std::path::PathBuf;

    /// The app's own pace, on a system that drops changes as Windows does, whichever this is.
    fn windows() -> Pace {
        Pace { drops_news: true, links_apart: true, ..Pace::here(Duration::from_secs(3)) }
    }

    /// A gather judging by `roots` and watching the first.
    fn gather(roots: &[&str]) -> Gather {
        let watched = roots.iter().take(1).map(|r| (*r).to_owned()).collect();
        let roots = roots.iter().map(|r| (*r).to_owned()).collect();
        Gather::new(roots, watched, is_project_file, windows(), Weak::new(), Lost::default())
    }

    fn event(kind: EventKind, paths: &[&str]) -> notify::Result<Event> {
        let mut e = Event::new(kind);
        for p in paths {
            e = e.add_path(PathBuf::from(p));
        }
        Ok(e)
    }

    #[test]
    fn gathers_wanted_files_and_overflows() {
        let mut g = gather(&["/m", "/m/inner"]);
        g.take_in(event(EventKind::Create(CreateKind::File), &["/m/Song_2.flp", "/m/kick.wav"]));
        g.take_in(event(EventKind::Modify(ModifyKind::Any), &["/m/SONG_2.flp"]));
        g.take_in(event(EventKind::Modify(ModifyKind::Name(RenameMode::Both)), &["/m/a.flp", "/m/b.flp"]));
        g.take_in(event(EventKind::Remove(RemoveKind::Any), &["/m/inner/Old songs"]));
        g.take_in(event(EventKind::Remove(RemoveKind::Any), &["/m/kick.wav"]));
        // A backup copy is left out, as the scan leaves it out; a Mac's ".DS_Store" going isn't a folder going.
        g.take_in(event(EventKind::Create(CreateKind::File), &["/m/Song/Backup/Song_2.flp"]));
        g.take_in(event(EventKind::Remove(RemoveKind::Any), &["/m/.DS_Store"]));
        let c = g.changes.take();
        assert_eq!(c.files, ["/m/a.flp", "/m/b.flp", "/m/Song_2.flp"]);
        assert!(c.overflowed.is_empty());
        assert_eq!(c.went, ["/m/inner/Old songs"]);
        assert!(g.changes.is_empty());
        g.take_in(Err(notify::Error::generic("too many changes")));
        assert_eq!(g.changes.take().overflowed, ["/m"]);
        // The system said it was a folder, whatever its name looks like.
        g.take_in(event(EventKind::Remove(RemoveKind::Folder), &["/m/Mixes.old"]));
        g.take_in(Err(notify::Error::generic("lost track").add_path(PathBuf::from("/m/inner/x"))));
        assert_eq!(g.changes.take().overflowed, ["/m", "/m/inner"]);
        g.take_in(event(EventKind::Access(notify::event::AccessKind::Any), &["/m/c.flp"]));
        assert!(g.changes.is_empty());
    }

    #[test]
    fn a_save_still_being_written_starts_the_quiet_wait_again() {
        let mut g = gather(&["/m"]);
        g.take_in(event(EventKind::Create(CreateKind::File), &["/m/Song_2.flp"]));
        assert!(g.touched);
        // The same save written again: nothing new waits, but the quiet wait starts again.
        g.touched = false;
        g.take_in(event(EventKind::Modify(ModifyKind::Any), &["/m/Song_2.flp"]));
        assert!(g.touched);
        // Other files in a busy folder don't hold the save back.
        g.touched = false;
        g.take_in(event(EventKind::Modify(ModifyKind::Any), &["/m/take 3.wav"]));
        assert!(!g.touched);
    }

    #[test]
    fn a_folder_named_like_a_file_that_went_is_walked_again() {
        let mut g = gather(&["/m"]);
        for gone in ["/m/Beat.v2", "/m/Mix.old", "/m/Song.wip", "/m/Drums"] {
            g.take_in(event(EventKind::Remove(RemoveKind::Any), &[gone]));
            let c = g.changes.take();
            assert_eq!((c.went.as_slice(), c.overflowed.len()), ([gone.to_owned()].as_slice(), 0), "{gone}");
        }
        for file in [
            "/m/kick.wav",
            "/m/Loop.flac",
            "/m/Song.flp.tmp",
            "/m/notes.TXT",
            "/m/.DS_Store",
            "/m/Kick.asd",
            "/m/Song/Backup/Old.v2",
            "/elsewhere/Beat.v2",
        ] {
            g.take_in(event(EventKind::Remove(RemoveKind::Any), &[file]));
            assert!(g.changes.is_empty(), "{file}");
        }
    }

    /// ZD-3 of the 22 Dec review: Windows drops the news when a lot changes at once, and says nothing.
    #[test]
    fn a_folder_where_a_lot_changed_at_once_is_looked_through_again() {
        let mut g = gather(&["/m"]);
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        // Sounds unzipped into it: no project file among those Windows did name.
        for i in 0..BURST {
            g.count(&[format!("/m/Pack/hit {i}.wav")], at(1));
        }
        assert!(g.take_due(at(5)).is_empty(), "not while it may still be going on");
        assert_eq!(g.take_due(at(11)), ["/m"]);
        assert!(g.take_due(at(3600)).is_empty(), "once, and never while nothing changes");
        // A copy that goes on and on is looked at all the same after a while.
        for i in 0..600 {
            g.count(&[format!("/m/Old/Song {i}.flp")], at(4000 + i));
        }
        assert_eq!(g.take_due(at(4000 + 300)), ["/m"]);
    }

    #[test]
    fn a_folder_where_little_changes_is_looked_through_again_only_now_and_then() {
        let mut g = gather(&["/m"]);
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        // One long recording is one file, however often it's written to.
        for i in 0..500 {
            g.count(&["/m/Song/take 1.wav".to_owned()], at(i));
        }
        assert!(g.take_due(at(515)).is_empty());
        // Songs saved a while apart aren't a burst either, but some may have been missed: once ten minutes are up.
        for i in 0..80 {
            g.count(&[format!("/m/Song/Song_{i}.flp")], at(520 + i / 40 * 30));
        }
        assert!(g.take_due(at(590)).is_empty());
        assert_eq!(g.take_due(at(660)), ["/m"]);
        // Nothing since: its drive may be asleep, and nothing here wakes it.
        assert!(g.take_due(at(9000)).is_empty());
        // Elsewhere the system says when it lost track, so nothing is looked through for this.
        let mut elsewhere = gather(&["/m"]);
        elsewhere.pace.drops_news = false;
        for i in 0..BURST * 2 {
            elsewhere.count(&[format!("/m/{i}.flp")], at(1));
        }
        assert!(elsewhere.take_due(at(9000)).is_empty());
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mo-library-watch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn text(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    /// Watches `folders`, looking at them every tenth of a second, and hears what it reports.
    fn watch(folders: &[String], quiet: Duration) -> (FolderWatch, mpsc::Receiver<Changes>) {
        let (tx, rx) = mpsc::channel();
        let pace = Pace { look_every: Duration::from_millis(100), links_apart: true, ..Pace::here(quiet) };
        let watch = FolderWatch::start_at(folders, is_project_file, pace, move |c| {
            let _ = tx.send(c);
        });
        (watch.unwrap(), rx)
    }

    /// Writes `file` again and again until a report names it, for up to half a minute: some systems start hearing
    /// changes a moment after a watch begins. Whether one did.
    fn heard_of(rx: &mpsc::Receiver<Changes>, file: &Path) -> bool {
        let name = file.file_name().unwrap().to_str().unwrap();
        (0..30).any(|round| {
            fs::write(file, format!("save {round}")).unwrap();
            rx.recv_timeout(Duration::from_secs(1)).is_ok_and(|c| c.files.iter().any(|f| f.ends_with(name)))
        })
    }

    /// The first thing reported that `is` what's waited for, for up to half a minute.
    fn hear(rx: &mpsc::Receiver<Changes>, is: impl Fn(&Changes) -> bool) -> Option<Changes> {
        let until = Instant::now() + Duration::from_secs(30);
        while let Ok(c) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            if is(&c) {
                return Some(c);
            }
        }
        None
    }

    /// ZD-4 of the 22 Dec review: a project folder on a drive that wasn't there as the app started was never watched.
    #[test]
    fn a_folder_that_comes_later_is_watched_and_looked_through() {
        let dir = folder("later");
        let drive = dir.join("drive").join("Songs");
        let (watch, rx) = watch(&[text(&drive)], Duration::from_millis(100));
        assert_eq!(watch.count(), 0);
        for song in ["Night_1.flp", "Night_2.flp"] {
            fs::create_dir_all(&drive).unwrap();
            let back = hear(&rx, |c| !c.back.is_empty()).expect("it's there now");
            assert_eq!((back.again, back.back), (vec![text(&drive)], vec![text(&drive)]));
            assert!(heard_of(&rx, &drive.join(song)), "and it's watched");
            // Pulled out, for long enough to be seen; then put back.
            fs::remove_dir_all(&drive).unwrap();
            thread::sleep(Duration::from_millis(500));
        }
        drop(watch);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The review of the 22 Dec fixes: a folder whose watch couldn't be begun again before a look, as a network place
    /// didn't answer just then, was watched by nobody until the next start.
    #[test]
    fn a_folder_whose_watch_couldnt_be_begun_again_is_watched_at_the_next_look() {
        let dir = folder("lost");
        let path = text(&dir);
        let mut watcher = notify::recommended_watcher(|_: notify::Result<Event>| {}).unwrap();
        let kept = Kept { mark: watch_now(&mut watcher, &path), ..Kept::new(&path, false) };
        let watcher = Arc::new(Mutex::new(watcher));
        let (tell, told) = mpsc::channel();
        let lost = Lost::default();
        let mut keeper = Keeper { watcher: Arc::downgrade(&watcher), folders: vec![kept], lost: lost.clone(), tell };
        let mut g = gather(&[path.as_str()]);
        (g.watcher, g.lost) = (Arc::downgrade(&watcher), lost);
        // Begun again as it should be: nothing for the keeper to do.
        g.renew(&path);
        keeper.look();
        assert!(told.try_recv().is_err());
        // Not there for a moment, and back before the keeper looks, the same folder as before to it.
        let aside = dir.with_extension("aside");
        fs::rename(&dir, &aside).unwrap();
        g.renew(&path);
        fs::rename(&aside, &dir).unwrap();
        keeper.look();
        assert!(matches!(told.try_recv(), Ok(News::Away(p)) if p == path));
        assert!(matches!(told.try_recv(), Ok(News::Watched { path: p, link: false, back: true }) if p == path));
        keeper.look();
        assert!(told.try_recv().is_err(), "once");
        let _ = fs::remove_dir_all(&dir);
    }

    /// BG-6 of the 19 Dec review: what a watch had seen as another took its place was never told.
    #[test]
    fn a_watch_let_go_tells_what_it_had_seen() {
        let dir = folder("let-go");
        let (watch, rx) = watch(&[text(&dir)], Duration::from_secs(8));
        // Written a few times, as in `heard_of`; far less than the quiet it waits for.
        for round in 0..4 {
            fs::write(dir.join("Night_1.flp"), format!("save {round}")).unwrap();
            thread::sleep(Duration::from_millis(500));
        }
        assert!(rx.try_recv().is_err());
        drop(watch);
        let told = rx.recv_timeout(Duration::from_secs(5)).expect("told as it's let go");
        assert!(told.files.len() == 1 && told.files[0].ends_with("Night_1.flp"), "{told:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// ZD-7 of the 22 Dec review: a folder link the scan followed is watched on its own, waited for while it leads
    /// nowhere, and let go once it isn't followed any more.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_link_is_watched_on_its_own() {
        let dir = folder("link");
        let (songs, elsewhere) = (dir.join("Songs"), dir.join("elsewhere"));
        fs::create_dir_all(&songs).unwrap();
        let link = songs.join("Old Projects");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let (watch, rx) = watch(&[text(&songs)], Duration::from_millis(100));
        watch.follow(vec![text(&link)]);
        thread::sleep(Duration::from_millis(500));
        fs::create_dir_all(&elsewhere).unwrap();
        let back = hear(&rx, |c| !c.back.is_empty()).expect("the drive it leads to is there now");
        assert_eq!(back.again, [text(&link)], "only what's behind it is looked through");
        fs::write(elsewhere.join("Night_1.flp"), b"x").unwrap();
        assert!(hear(&rx, |c| c.files == [text(&link.join("Night_1.flp"))]).is_some(), "named as the scan lists it");
        watch.follow(Vec::new());
        thread::sleep(Duration::from_millis(500));
        while rx.try_recv().is_ok() {}
        fs::write(elsewhere.join("Night_2.flp"), b"x").unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_err(), "let go");
        drop(watch);
        let _ = fs::remove_dir_all(&dir);
    }
}
