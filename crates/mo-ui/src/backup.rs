//! Fills the Backup page from `mo_app::backup` and answers its buttons. Everything slow (walking the folders,
//! reading the library, the backup itself, reading and removing older versions) runs on low-priority threads (rule
//! 21); the window only ever shows what they send back (rule 12). Working out what goes is redone after every change,
//! newest ask first, with what was worked out before still shown until then; then what of it is new, and the files the
//! backup keeps that are gone from your folders (not while a backup runs: it's writing what's looked at). A run works
//! out what goes for itself and hands that to the page, so it's never done twice at once. The drive's older versions
//! are read again when the drive changes and after a run that kept some, or a removal.
//!
//! What the page shows is put on it in `show` (from plain data, so `mo-screens` can too); the card of a picked song, its
//! saves on the backup and getting one back are in `song_card`; the made-up pictures' data in `samples`. One job at a
//! time writes to the backup, or reads it in earnest: a run, a removal of older versions, or a song being got back.

mod samples;
mod show;
mod song_card;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use chrono::Local;
use mo_app::activity::Feed;
use mo_app::background::{self, Newest};
use mo_app::backup::{
    self, BackedUp, DriveRoom, Facts, FilesCard, HeldSong, LeftOutWords, Lost, News, PlanState, Prepared, Problem,
    Progress, Ran, Settings, SongList, SongOrder, SongView, State, There, bytes_of, level_at, library_folders,
    song_list, turn_to_work_out,
};
use mo_app::backup_gone::{self, Warning};
use mo_app::backup_older::{self, KeptState};
use mo_app::log;
use mo_app::places::Place;
use mo_app::song_room::{self, BACKUP_PRINTS};
use mo_backup::folders::Mode;
use mo_backup::gone::Holdings;
use mo_backup::older::{self, Kept};
use mo_backup::plan::LeftOut;
use mo_library::Library;
use mo_space::folder_move::SystemDrives;
use mo_space::prints::Prints;
use slint::{ComponentHandle, Weak};

pub use samples::{
    Sample, sample, sample_files, sample_gone, sample_no_older, sample_older, sample_song, sample_song_held,
    sample_songs, sample_songs_held, sample_songs_none,
};
pub use show::{
    OlderCard, show_choices, show_files, show_gone, show_keys, show_older, show_overview, show_removing, show_songs,
};
pub use song_card::{SongPanel, show_song_card};

use crate::{AppKeys, AppWindow, BackupData};

/// What the page knows, on the window's thread.
#[derive(Default)]
struct Section {
    settings: Settings,
    settings_file: PathBuf,
    /// When each song last reached the drive, and its file.
    backed: BackedUp,
    backed_file: PathBuf,
    library: PathBuf,
    /// The drive's room, and the drive it was measured on.
    room: Option<(PathBuf, DriveRoom)>,
    /// Whether the backup was there when it was last asked, and which.
    there: Option<(PathBuf, There)>,
    /// What goes, as last worked out; `old` once a change has made it out of date (it's still shown until the next
    /// one is there, BK-13).
    prepared: Option<Arc<Prepared>>,
    old: bool,
    /// When it was worked out.
    planned: Option<Instant>,
    /// It's being worked out now.
    planning: bool,
    /// How often the library took in new or changed saves, and how often it had when what's in `prepared` was asked
    /// for: more since, and that's out of date too ([`songs_changed`]).
    changes: u64,
    planned_changes: u64,
    /// It's worked out again for those soon ([`catch_up`]).
    catching_up: bool,
    /// What of `prepared` is new, and the drive that was asked.
    news: Option<(PathBuf, Arc<News>)>,
    /// The songs the backup holds that aren't in your folders, by the last look, and the drive that was asked. Kept
    /// while what's new is looked up again (after a run, for another format), and once the drive isn't plugged in.
    held: Option<(PathBuf, Arc<Vec<HeldSong>>)>,
    /// The backup's folder wasn't there when its drive was asked, and what's in it hasn't been read since: whatever is
    /// known of the last backup may not be about that ([`Facts::was_gone`]).
    was_gone: Option<PathBuf>,
    /// Sample folders you said are gone while a backup ran ([`forget`]): the plan it hands on was made before that.
    forgotten_since: Vec<PathBuf>,
    /// Folders that weren't plugged in are being looked for ([`look_for_folders`]).
    looking_for_folders: bool,
    /// Why that drive couldn't be read, when the last look failed.
    look_failed: Option<(PathBuf, String)>,
    failed: Option<String>,
    /// Counts the asks, so a plan made for an older folder list is dropped.
    asked: u64,
    running: Option<Arc<AtomicBool>>,
    /// Where that run is.
    progress: Option<Progress>,
    /// Set while a backup runs, so the planner doesn't look for gone files on the drive it's writing.
    drive_busy: Arc<AtomicBool>,
    /// Stops the plan being worked out (and the look for gone files after it) when a newer one is asked for, or a
    /// backup starts.
    plan_stop: Arc<AtomicBool>,
    /// The page has been shown, so its folders are walked (not before: nobody may open it).
    shown: bool,
    /// The older versions on the drive as last read, and the drive they were read from; or why they couldn't be.
    kept: Option<(PathBuf, Result<Arc<Kept>, String>)>,
    /// Counts the reads of the older versions, so one for a drive picked before is dropped; and the one `kept` is of.
    older_asked: u64,
    older_read: u64,
    /// Stops the read of the older versions when a newer one is asked for.
    older_stop: Arc<AtomicBool>,
    /// The question asked before older versions go: the drive, and exactly what goes on a yes.
    older_ask: Option<(PathBuf, backup_older::Ask)>,
    /// What the last removal did.
    older_done: String,
    /// The removal of older versions running now: what stops it, and how far it is.
    removing: Option<Arc<AtomicBool>>,
    removed: (String, f32),
    /// The files the backup keeps that are gone from your folders, and the drive they were looked for on.
    gone: Option<(PathBuf, Warning)>,
    /// Where Show on the backup reports a file it couldn't show.
    feed: Feed,
    /// What goes, by song: whether that's what's on show (not by folder), what the list shows (its search, its chips,
    /// its order), the song on each of its lines, and the one each line's tick is about: none for one that always goes
    /// ([`backup::SongList::ticks`]).
    by_song: bool,
    song_view: SongView,
    song_rows: Vec<u64>,
    song_ids: Vec<Option<u64>>,
    /// The picked song, and what its card shows.
    picked: Option<u64>,
    card: song_card::Card,
    /// What each line of what goes by folder is, and whether it's ticked.
    rows: Vec<(RowOf, bool)>,
    /// The reasons on the Left out card, by line.
    left_out: Vec<LeftOutWords>,
    /// The list of files open on the right, and what it lists; `files_asked` counts the asks, so one made for older
    /// choices is dropped.
    files: Option<(Listed, FilesCard)>,
    files_asked: u64,
    /// The drive the last run went to, and what it couldn't take: the first of them, and how many there were.
    problems: Option<(PathBuf, (Vec<Problem>, usize))>,
    /// What the page shows, which a run's progress only changes a part of.
    overview: Option<backup::Overview>,
    /// The drive wasn't plugged in: it's looked for again soon ([`watch_drive`]).
    watching: bool,
    /// When a run's progress was last put on the page.
    drawn: Option<Instant>,
    /// A choice changed while a backup ran: it was stopped, and starts again with the change once it has stopped (the
    /// whole-app review of 19 Dec, BK-3: a folder turned off during a run went on being copied).
    again: bool,
}

/// What a line of what goes, by folder, is about.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RowOf {
    /// A folder on the list, by its place.
    Folder(usize),
    /// The heading over the folders outside it.
    Heading,
    /// One of those.
    Outside(PathBuf),
}

/// What the list of files on the right lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Listed {
    LeftOut(LeftOut),
    New,
    Trouble,
}

/// A job for the planner.
struct Job {
    /// The ask's number.
    asked: u64,
    /// The settings then.
    settings: Settings,
    /// The library's file.
    library: PathBuf,
    stop: Arc<AtomicBool>,
    /// What goes, when that's still right and only the backup drive has to be looked at (after a run, say).
    plan: Option<Arc<Prepared>>,
    /// [`Section::changes`] then.
    changes: u64,
    /// A backup has just ended: its drive is looked at on the pool that copied, as the shared one can be busy for
    /// minutes with a scan, and until then the page can't say what the backup did.
    after_run: bool,
}

/// Runs a planner's look at the drive on the shared pool, or on the copying one ([`Job::after_run`]). Never the plan
/// itself: that holds the turn ([`turn_to_work_out`]) the next run waits for on the copying pool.
fn on_pool<T: Send>(after_run: bool, work: impl FnOnce() -> T + Send) -> T {
    if after_run { background::on_copy_pool(work) } else { background::on_bulk_pool(work) }
}

/// How old what's shown may be before it's worked out again as the page is opened.
const PLAN_KEEPS: Duration = Duration::from_secs(10 * 60);

/// The most often what goes is worked out again by itself for new saves, while the page stays on show: each time walks
/// your folders.
const CATCH_UP: Duration = Duration::from_secs(60);

/// A job for the older versions' reader: the ask's number, the drive, and what stops it.
type OlderJob = (u64, PathBuf, Arc<AtomicBool>);

thread_local! {
    static SECTION: RefCell<Section> = RefCell::default();
    static PLANNER: RefCell<Option<Newest<Job>>> = const { RefCell::new(None) };
    static OLDER: RefCell<Option<Newest<OlderJob>>> = const { RefCell::new(None) };
    static WRITER: RefCell<Option<Newest<()>>> = const { RefCell::new(None) };
}

/// Backup's own files waiting to be written, newest wins: `backup.txt`, then `backup-songs.txt`. Written on the
/// "Backup files" thread (rule 12: no waiting on the disk on the window's thread), and whatever is still waiting as
/// the app closes is written then.
static FILES: Mutex<[Option<(PathBuf, String)>; 2]> = Mutex::new([None, None]);

/// Held while files are written, so a newer text never lands before an older one.
static WRITING: Mutex<()> = Mutex::new(());

/// What the backup holds as last read, so each look only reads again what changed on the drive (tens of MB for a big
/// backup). Shared by the planner and the picked song's card, one at a time ([`holdings`]).
static HOLDINGS: LazyLock<Mutex<Holdings>> = LazyLock::new(Mutex::default);

/// [`HOLDINGS`], once nobody else reads the drive for it. `None` when `stop` is set meanwhile. Never on the window's
/// thread: a first look at a big backup takes a while.
fn holdings(stop: &AtomicBool) -> Option<MutexGuard<'static, Holdings>> {
    loop {
        match HOLDINGS.try_lock() {
            Ok(held) => return Some(held),
            // A look that broke part way: read afresh.
            Err(TryLockError::Poisoned(broken)) => {
                let mut held = broken.into_inner();
                *held = Holdings::default();
                HOLDINGS.clear_poison();
                return Some(held);
            }
            Err(TryLockError::WouldBlock) if stop.load(Ordering::Relaxed) => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(30)),
        }
    }
}

const SETTINGS_SLOT: usize = 0;
const SONGS_SLOT: usize = 1;

/// Hands a file's text to the writer: only the newest text of each file is written.
fn write_later(slot: usize, path: PathBuf, text: String) {
    FILES.lock().unwrap_or_else(PoisonError::into_inner)[slot] = Some((path, text));
    let asked = WRITER.with(|w| w.borrow().as_ref().map(|w| w.ask(())).is_some());
    if !asked {
        // No writer thread (the system wouldn't start one): written here, so nothing is lost.
        write_waiting();
    }
}

/// Writes every file waiting, the safe way.
fn write_waiting() {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let waiting = std::mem::take(&mut *FILES.lock().unwrap_or_else(PoisonError::into_inner));
    for (i, (path, text)) in waiting.into_iter().enumerate().filter_map(|(i, f)| Some((i, f?))) {
        if let Err(e) = backup::write_whole(&path, &text) {
            let what = if i == SETTINGS_SLOT { "the backup settings" } else { "which songs are backed up" };
            log::warning("Backup", &format!("Couldn't keep {what}: {e}"));
        }
    }
}

/// The fingerprints of the songs' saves the last plans read, so a plan doesn't read an unchanged save again to find
/// its copies (the whole-app review of 6 Nov, E1-5): kept here between plans and in their store between starts, taken
/// from it by the first plan. Shared by the planner and a run, which works out what goes afresh as it starts.
static PRINTS: Mutex<Option<Arc<Prints>>> = Mutex::new(None);

/// The kept fingerprints, opened from their store the first time.
fn prints() -> Arc<Prints> {
    let mut kept = PRINTS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(kept.get_or_insert_with(|| {
        Arc::new(song_room::prints_in(&mo_app::paths::data_dir().join(BACKUP_PRINTS), "Backup"))
    }))
}

/// A run's end, handed from its thread: what it did and the drive it went to. The window's thread takes it; as the
/// app closes, [`finish_up`] does.
static FINISHED: Mutex<Option<(Ran, Option<PathBuf>)>> = Mutex::new(None);
static FINISHED_READY: Condvar = Condvar::new();

/// The longest the app waits, as it closes, for a backup it stopped to end tidily (its record and lists saved).
const CLOSE_WAIT: Duration = Duration::from_secs(20);

/// As the app closes: a backup still running is stopped and given a little time to end tidily (the backup's record,
/// the run's line and which songs went are kept), then every file still waiting is written.
pub fn finish_up() {
    let running = SECTION.with(|s| s.borrow().running.clone());
    if let Some(stop) = running {
        log::warning("Backup", "The app closed during a backup: the backup stops (what it copied stays)");
        stop.store(true, Ordering::Relaxed);
        let deadline = std::time::Instant::now() + CLOSE_WAIT;
        let mut finished = FINISHED.lock().unwrap_or_else(PoisonError::into_inner);
        while finished.is_none() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            finished = FINISHED_READY.wait_timeout(finished, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        match finished.take() {
            Some((ran, drive)) => {
                drop(finished);
                ended(ran, drive, false);
            }
            None => log::warning("Backup", "The backup didn't stop in time: its record may be a run behind"),
        }
    }
    song_card::finish_up();
    write_waiting();
}

pub fn connect(app: &AppWindow, library: PathBuf, feed: Feed) {
    let settings_file = mo_app::paths::data_dir().join(backup::SETTINGS_FILE);
    let settings = Settings::load(&settings_file);
    let backed_file = mo_app::paths::data_dir().join(backup::SONGS_FILE);
    let backed = BackedUp::load(&backed_file);
    let drive_busy = Arc::new(AtomicBool::new(false));
    SECTION.with(|s| {
        let mut s = s.borrow_mut();
        s.settings = settings;
        s.settings_file = settings_file;
        s.backed = backed;
        s.backed_file = backed_file;
        s.library = library;
        s.feed = feed;
        s.drive_busy = drive_busy.clone();
        // The song you worked on last first: the one you'd look for.
        s.song_view.order = SongOrder::Saved;
    });
    let weak = app.as_weak();
    // The fingerprints of the songs' saves (`PRINTS`): after a plan that broke they're forgotten, in case what was
    // kept is why.
    let planner = Newest::start("Backup plan", move |job: Job| {
        let Job { asked, settings, library, stop, plan, changes, after_run } = job;
        let Some(drive) = settings.drive.clone() else { return };
        let there = There::of(&drive);
        let room = mo_space::app_files::drive_space(&drive)
            .filter(|_| there == There::Here)
            .map(|r| (drive.clone(), DriveRoom { free: r.free, total: r.total }));
        let store = mo_app::paths::data_dir().join(BACKUP_PRINTS);
        let mut broke = false;
        let only_look = plan.is_some();
        // Whether the drive is there is said at once: walking your folders can take a minute.
        if !only_look {
            let (weak, on, room) = (weak.clone(), drive.clone(), room.clone());
            let _ = slint::invoke_from_event_loop(move || {
                let current = SECTION.with(|s| {
                    let mut s = s.borrow_mut();
                    let current = s.asked == asked;
                    if current {
                        s.room = room;
                        s.note_there(on, there);
                    }
                    current
                });
                if current {
                    show(&weak);
                    song_card::ask_if_unknown(&weak);
                }
            });
        }
        // With no folder on, nothing's walked and nothing goes, but the songs the backup has are still looked up: the
        // folder of one you want back may be off the list.
        let any_on = settings.any_on();
        let result = plan.map(Ok).unwrap_or_else(|| {
            // A plan that breaks says so on the page, instead of "Working out what goes…" for good; so does one whose
            // store of prints breaks as it's opened.
            let planned = background::guarded(|| {
                // A plan without songs would have every print forgotten.
                let prints = any_on.then(prints);
                // On the shared pool, also after a run: it holds the turn, and the next run waits for that on the
                // copying one (the review of 22 Dec, FIXES2#1: the thread the plan waited on could take that run's work
                // on top of its own, and the two waited for each other).
                background::on_bulk_pool(|| {
                    // Its turn only once it runs: the pool can be busy for minutes with a scan, and a backup you
                    // ask for meanwhile would wait for that too (ZA#8).
                    let _turn = turn_to_work_out(&stop).ok_or("Stopped")?;
                    let lib = Library::open_read_only(&library).map_err(|e| e.to_string())?;
                    backup::prepare(&lib, &settings, prints.as_deref(), &stop).map(Arc::new)
                })
            });
            broke = planned.is_err();
            planned.and_then(|plan| plan)
        });
        if broke {
            // Let go of the store first, so it can be removed; not while a run still reads it (the next plan that
            // breaks tries again).
            let kept = PRINTS.lock().unwrap_or_else(PoisonError::into_inner).take();
            if kept.is_none_or(|p| Arc::strong_count(&p) == 1) {
                mo_space::prints::forget(&store);
            }
        }
        let ready = result.as_ref().ok().map(Arc::clone);
        let plan_weak = weak.clone();
        let on = drive.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let planned = SECTION.with(|s| {
                let mut s = s.borrow_mut();
                if s.asked != asked {
                    // Not freed here: a plan of 200,000 files takes long enough to be felt (BK-20).
                    background::free_later(result);
                    return true;
                }
                s.planning = false;
                s.room = room;
                s.note_there(on, there);
                match result {
                    Ok(p) if !only_look => s.take_plan(p, changes),
                    Ok(_) => {}
                    Err(e) => {
                        s.drop_plan();
                        s.failed = Some(e);
                    }
                }
                s.prepared.is_some() && any_on && there != There::NoFolder
            });
            // No look for gone files comes: the strip from before goes.
            if !planned {
                put_gone(&plan_weak, None);
            }
            show(&plan_weak);
            list_again(&plan_weak);
            song_card::ask_if_unknown(&plan_weak);
            // Saves made while it was worked out may not be in it.
            catch_up(&plan_weak);
        });
        // Then what's new, and the files the backup keeps that are gone from the folders just walked: slower (the
        // backup's record and every song zip are read), so the plan is shown first. Not while a backup is writing them:
        // the look asked for after it does.
        let Some(prepared) = ready.filter(|_| there == There::Here) else { return };
        if drive_busy.load(Ordering::Relaxed) {
            return;
        }
        let Some(mut held) = holdings(&stop) else { return };
        // The guard itself stays on this thread.
        let holdings: &mut Holdings = &mut held;
        match on_pool(after_run, || backup::look(&prepared, &settings, holdings, &SystemDrives, &stop)) {
            Ok(news) => {
                let (weak, on) = (weak.clone(), drive.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    if SECTION.with(|s| s.borrow().asked == asked) {
                        take_news(&on, Arc::new(news));
                        show(&weak);
                        list_again(&weak);
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return,
            Err(e) => {
                log::warning("Backup", &format!("Couldn't look for what's new: {e}"));
                // The page says so, instead of looking for ever; what was known before it isn't sure any more.
                let (weak, on) = (weak.clone(), drive.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let current = SECTION.with(|s| {
                        let mut s = s.borrow_mut();
                        let current = s.asked == asked;
                        if current {
                            background::free_later(s.news.take());
                            s.look_failed = Some((on, e.to_string()));
                        }
                        current
                    });
                    if current {
                        show(&weak);
                        list_again(&weak);
                    }
                });
            }
        }
        // With every folder off, what's gone from them can't be told.
        if !any_on {
            return;
        }
        let found = on_pool(after_run, || backup_gone::find(&prepared, &settings, &drive, holdings, &stop));
        let warning = match found {
            Ok(gone) => backup_gone::warning(&gone),
            // A newer plan is on its way, and looks again.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return,
            Err(e) => {
                log::warning("Backup", &format!("Couldn't look for the files gone from your folders: {e}"));
                return;
            }
        };
        drop(held);
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let current = SECTION.with(|s| s.borrow().asked == asked);
            if current {
                put_gone(&weak, Some((drive, warning)));
            }
        });
    });
    match planner {
        Ok(p) => PLANNER.with(|slot| *slot.borrow_mut() = Some(p)),
        Err(e) => log::error("Backup", &format!("Couldn't start the backup planner: {e}")),
    }
    // The older versions on the drive, and the drive's room (which a removal changes).
    let weak = app.as_weak();
    let reader = Newest::start("Backup older versions", move |(asked, drive, stop): OlderJob| {
        let room = mo_space::app_files::drive_space(&drive).map(|r| DriveRoom { free: r.free, total: r.total });
        let read = background::on_bulk_pool(|| older::read(&drive, &stop));
        let read = read.map(Arc::new).map_err(|e| kept_error(&e, &drive));
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            SECTION.with(|s| {
                let mut s = s.borrow_mut();
                if s.older_asked != asked {
                    return;
                }
                s.older_read = asked;
                if let Some(room) = room {
                    s.room = Some((drive.clone(), room));
                }
                s.kept = Some((drive, read));
            });
            show(&weak);
        });
    });
    match reader {
        Ok(r) => OLDER.with(|slot| *slot.borrow_mut() = Some(r)),
        Err(e) => log::error("Backup", &format!("Couldn't start reading the older versions: {e}")),
    }
    match Newest::start("Backup files", |()| write_waiting()) {
        Ok(w) => WRITER.with(|slot| *slot.borrow_mut() = Some(w)),
        Err(e) => log::error("Backup", &format!("Couldn't start the backup files' writer: {e}")),
    }

    song_card::connect(app);
    connect_top(app);
    connect_folders(app);
    connect_songs(app);
    connect_choices(app);
    show(&app.as_weak());
    // The app opened on the page. It may have been shown already, before the settings were read and the planner
    // started (when nothing could be worked out): worked out now, for the settings as read.
    let already = SECTION.with(|s| s.borrow().shown);
    if already {
        replan();
        reread_older();
    } else if app.get_place() == Place::Backup.index() as i32 {
        shown(app);
    }
}

/// The top card's buttons.
fn connect_top(app: &AppWindow) {
    let data = app.global::<BackupData>();
    let weak = app.as_weak();
    data.on_run(move || start_run(&weak));
    data.on_stop(|| {
        SECTION.with(|s| {
            let mut s = s.borrow_mut();
            s.again = false;
            for stop in [&s.running, &s.removing].into_iter().flatten().chain(s.card.stops()) {
                stop.store(true, Ordering::Relaxed);
            }
        });
    });
    for id in ["backup.pickDrive", "backup.reveal", "backup.olderReveal"] {
        let weak = app.as_weak();
        let act = move || {
            if let Some(app) = weak.upgrade() {
                run_action(&app, id);
            }
        };
        match id {
            "backup.pickDrive" => data.on_pick_drive(act),
            "backup.reveal" => data.on_reveal(act),
            _ => data.on_older_reveal(act),
        }
    }
    let weak = app.as_weak();
    data.on_menu_chosen(move |id| {
        if let Some(app) = weak.upgrade() {
            run_action(&app, &id);
        }
    });
    let weak = app.as_weak();
    data.on_list_new(move || list_files(&weak, Listed::New));
    let weak = app.as_weak();
    data.on_list_trouble(move || list_files(&weak, Listed::Trouble));
    data.on_gone_show(|i| {
        let found = SECTION.with(|s| {
            let s = s.borrow();
            let line = usize::try_from(i).ok().and_then(|i| s.gone.as_ref()?.1.lines.get(i).cloned());
            line.map(|l| (l.show, s.feed.clone()))
        });
        if let Some((path, feed)) = found {
            reveal(&feed, &path);
        }
    });
}

/// Shows a file in its folder.
fn reveal(feed: &Feed, path: &Path) {
    let folder = path.parent().map(|f| f.display().to_string()).unwrap_or_default();
    crate::files::reveal(feed, &path.display().to_string(), &folder);
}

/// What goes, by folder.
fn connect_folders(app: &AppWindow) {
    let data = app.global::<BackupData>();
    let weak = app.as_weak();
    data.on_view_picked(move |i| {
        if let Some(app) = weak.upgrade() {
            show_view(&app, i == 1);
        }
    });
    let row = |i: i32| SECTION.with(|s| usize::try_from(i).ok().and_then(|i| s.borrow().rows.get(i).cloned()));
    let weak = app.as_weak();
    data.on_row_ticked(move |i| match row(i) {
        Some((RowOf::Folder(n), on)) => change(&weak, |s| s.set_on(n, !on)),
        // The plan knows which samples those are, so what goes isn't worked out again.
        Some((RowOf::Outside(path), on)) => {
            keep(|s| s.set_outside(&path, !on));
            run_again(&weak);
            show(&weak);
            list_again(&weak);
        }
        _ => {}
    });
    let weak = app.as_weak();
    data.on_mode_picked(move |i, m| {
        if let Some((RowOf::Folder(n), _)) = row(i) {
            change(&weak, |s| s.set_mode(n, if m == 0 { Mode::Whole } else { Mode::Slimmed }));
        }
    });
    let weak = app.as_weak();
    data.on_row_removed(move |i| {
        match row(i) {
            Some((RowOf::Folder(n), _)) => change(&weak, |s| s.remove_folder(n)),
            // Only one that isn't plugged in has the ×: gone for good, it's forgotten.
            Some((RowOf::Outside(path), _)) => forget(&weak, path),
            _ => {}
        }
    });
}

/// A sample folder that isn't plugged in is gone for good. A backup that runs goes on (LAST1#3 of the 22 Dec review: it
/// started again): nothing it copies is in that folder.
fn forget(weak: &Weak<AppWindow>, folder: PathBuf) {
    if SECTION.with(|s| s.borrow().running.is_none()) {
        change(weak, |s| s.forget_outside(&folder));
        return;
    }
    keep(|s| s.forget_outside(&folder));
    SECTION.with(|s| s.borrow_mut().forgotten_since.push(folder));
    show(weak);
    list_again(weak);
}

/// What goes, by song: a tick is kept and shown at once; what goes isn't worked out again (the plan knows whose each
/// file is).
fn connect_songs(app: &AppWindow) {
    let data = app.global::<BackupData>();
    let weak = app.as_weak();
    data.on_song_ticked(move |row| {
        let id = SECTION.with(|s| {
            let s = s.borrow();
            usize::try_from(row).ok().and_then(|i| s.song_ids.get(i).copied().flatten())
        });
        if let Some(id) = id {
            keep(|s| {
                let on = s.song_on(id);
                s.set_songs([id], !on);
            });
            // A backup running starts again with the change.
            run_again(&weak);
            show(&weak);
            list_again(&weak);
        }
    });
    let weak = app.as_weak();
    data.on_songs_all(move |on| {
        let ids: Vec<u64> = SECTION.with(|s| s.borrow().song_ids.iter().copied().flatten().collect());
        if !ids.is_empty() {
            keep(|s| s.set_songs(ids, on));
            run_again(&weak);
            show(&weak);
            list_again(&weak);
        }
    });
    let weak = app.as_weak();
    data.on_songs_searched(move |text| {
        SECTION.with(|s| s.borrow_mut().song_view.search = text.to_string());
        show_song_list(&weak);
    });
    let weak = app.as_weak();
    data.on_songs_chip(move |chip| {
        SECTION.with(|s| {
            let view = &mut s.borrow_mut().song_view;
            // One of them: no song is two of these.
            let on = |name: &str, was: bool| chip == name && !was;
            (view.only_new, view.only_off, view.only_gone) =
                (on("new", view.only_new), on("off", view.only_off), on("gone", view.only_gone));
        });
        show_song_list(&weak);
    });
    let weak = app.as_weak();
    data.on_songs_sort_picked(move |column| {
        SECTION.with(|s| {
            let view = &mut s.borrow_mut().song_view;
            let order = SongOrder::of(&column);
            // The same column again turns it round.
            view.reversed = view.order == order && !view.reversed;
            view.order = order;
        });
        show_song_list(&weak);
    });
    let weak = app.as_weak();
    data.on_song_picked(move |row| {
        let id = SECTION.with(|s| usize::try_from(row).ok().and_then(|i| s.borrow().song_rows.get(i).copied()));
        if let (Some(app), Some(id)) = (weak.upgrade(), id) {
            pick_song(&app, Some(id));
        }
    });
    let weak = app.as_weak();
    data.on_step(move |by| {
        if let Some(app) = weak.upgrade() {
            step(&app, by);
        }
    });
}

/// The card on the right.
fn connect_choices(app: &AppWindow) {
    let data = app.global::<BackupData>();
    let weak = app.as_weak();
    data.on_closed(move || {
        if let Some(app) = weak.upgrade() {
            close_side(&app);
        }
    });
    let weak = app.as_weak();
    data.on_level_picked(move |i| change(&weak, |s| s.level = level_at(usize::try_from(i).unwrap_or(1))));
    let weak = app.as_weak();
    data.on_format_picked(move |i| {
        // What goes doesn't depend on the format: kept and shown, not worked out again.
        let format = if i == 1 { backup::Format::Zips } else { backup::Format::Folders };
        keep(|s| s.format = format);
        // A backup running starts again in the new format. What's new does depend on it.
        if !run_again(&weak) {
            look_again();
        }
        show(&weak);
    });
    let weak = app.as_weak();
    data.on_left_out_picked(move |i| {
        let why = SECTION.with(|s| usize::try_from(i).ok().and_then(|i| s.borrow().left_out.get(i).map(|l| l.why)));
        if let Some(why) = why {
            list_files(&weak, Listed::LeftOut(why));
        }
    });
    data.on_file_shown(|i| {
        let found = SECTION.with(|s| {
            let s = s.borrow();
            let (_, card) = s.files.as_ref()?;
            Some((card.rows.get(usize::try_from(i).ok()?)?.path.clone(), s.feed.clone()))
        });
        if let Some((path, feed)) = found {
            reveal(&feed, &path);
        }
    });
    let weak = app.as_weak();
    data.on_older_picked(move |id| {
        let now = Local::now().naive_local();
        SECTION.with(|s| {
            let mut s = s.borrow_mut();
            if s.busy().is_some() {
                return;
            }
            let Some(drive) = s.settings.drive.clone() else { return };
            let ask = match &s.kept {
                Some((d, Ok(kept))) if *d == drive => backup_older::ask(kept, &id, now),
                _ => None,
            };
            s.older_ask = ask.map(|a| (drive, a));
            s.older_done.clear();
        });
        // Asked on the choices' card (Remove older versions is on the top card too, when the drive is too small).
        if let Some(app) = weak.upgrade() {
            while SECTION.with(|s| s.borrow().side()) != Side::Choices {
                close_side(&app);
            }
        }
        show(&weak);
    });
    let weak = app.as_weak();
    data.on_older_cancel(move || {
        SECTION.with(|s| s.borrow_mut().older_ask = None);
        show(&weak);
    });
    let weak = app.as_weak();
    data.on_older_remove(move || start_removal(&weak));
}

/// Shows what goes by song or by folder.
fn show_view(app: &AppWindow, by_song: bool) {
    SECTION.with(|s| s.borrow_mut().by_song = by_song);
    let data = app.global::<BackupData>();
    data.set_view(i32::from(by_song));
    // In a narrow window a song's card or a list of files is over what goes: it's what you asked to see.
    while data.get_narrow() && close_side(app) {}
    show_side(app);
}

/// Ctrl+F: what goes by song, whose search box it's for, in sight.
pub fn to_search(app: &AppWindow) {
    show_view(app, true);
}

/// What the card on the right shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Choices,
    Song,
    Files,
}

fn show_side(app: &AppWindow) {
    let side = SECTION.with(|s| s.borrow().side());
    app.global::<BackupData>().set_side(match side {
        Side::Choices => 0,
        Side::Song => 1,
        Side::Files => 2,
    });
}

/// Puts away what's over the choices: a list of files first, then the picked song's card. Whether there was any.
fn close_side(app: &AppWindow) -> bool {
    match SECTION.with(|s| s.borrow().side()) {
        Side::Choices => return false,
        Side::Files => SECTION.with(|s| {
            let mut s = s.borrow_mut();
            s.files = None;
            s.files_asked += 1;
        }),
        Side::Song => pick_song(app, None),
    }
    show_side(app);
    true
}

/// Esc on the page (`app.escape`), the same order on every page, one step a press (the whole-app review of 6 Nov,
/// X3-12): the song search is cleared, else the card over the choices closes. Says whether it did either.
pub fn escape(app: &AppWindow) -> bool {
    let data = app.global::<BackupData>();
    if data.get_view() == 1 && !data.get_songs_search().is_empty() {
        data.set_songs_search(slint::SharedString::new());
        data.invoke_songs_searched(slint::SharedString::new());
        return true;
    }
    close_side(app)
}

/// Picks a song (or none) and shows its card.
fn pick_song(app: &AppWindow, id: Option<u64>) {
    let changed = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        // Its card is what you asked to see, not the files listed before.
        s.files = None;
        s.files_asked += 1;
        std::mem::replace(&mut s.picked, id) != id
    });
    if changed {
        song_card::picked(app);
    }
    show_picked(app);
    show_side(app);
}

/// Lights the picked song's line.
fn show_picked(app: &AppWindow) {
    let at = SECTION.with(|s| {
        let s = s.borrow();
        s.picked.and_then(|id| s.song_rows.iter().position(|&r| r == id))
    });
    app.global::<BackupData>().set_songs_picked(at.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
}

/// The song above (`by` -1) or below (1) the picked one, or the first.
pub fn step(app: &AppWindow, by: i32) -> bool {
    let next = SECTION.with(|s| {
        let s = s.borrow();
        let last = s.song_rows.len().checked_sub(1).filter(|_| s.by_song)?;
        let at = match s.picked.and_then(|id| s.song_rows.iter().position(|&r| r == id)) {
            None => 0,
            Some(i) => i.saturating_add_signed(by as isize).min(last),
        };
        Some((at, s.song_rows[at]))
    });
    let Some((at, id)) = next else { return false };
    pick_song(app, Some(id));
    let data = app.global::<BackupData>();
    data.set_show_row(i32::try_from(at).unwrap_or(i32::MAX));
    data.set_show_ask(data.get_show_ask().wrapping_add(1));
    true
}

/// Lists the files behind a count on the right. Listing goes over every file there is, so it's done off the window's
/// thread, newest ask wins; the card opens at once.
fn list_files(weak: &Weak<AppWindow>, what: Listed) {
    let Some(app) = weak.upgrade() else { return };
    let job = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        s.files_asked += 1;
        let made = match what {
            Listed::Trouble => s.trouble().map(|(problems, of)| FilesCard::couldnt_go(problems, of)),
            _ => None,
        };
        let words = match what {
            Listed::LeftOut(why) => s.left_out.iter().find(|l| l.why == why).cloned(),
            _ => None,
        };
        let looking = |title: String| FilesCard { title, line: "Looking…".to_owned(), ..FilesCard::default() };
        // What's new is being looked for (a backup has just ended, say): its list waits for that, and doesn't go on
        // showing what was new before.
        let state = s.overview.as_ref().map(|o| o.status.state);
        if what == Listed::New && s.facts().news.is_none() && matches!(state, Some(State::Looking | State::Running)) {
            s.files = Some((what, looking("New files".to_owned())));
            return None;
        }
        // Nothing behind it any more: an open list of it closes.
        let gone = match what {
            Listed::Trouble => made.is_none(),
            Listed::LeftOut(_) => words.is_none(),
            Listed::New => s.facts().news.is_none(),
        };
        if gone {
            s.files = None;
            return None;
        }
        let same = matches!(&s.files, Some((shown, _)) if *shown == what);
        if let Some(card) = made {
            s.files = Some((what, card));
            return None;
        }
        // Until it's made: its name over an empty list, or the list before a change.
        if !same {
            let title = words.as_ref().map_or_else(|| "New files".to_owned(), |w| w.title.clone());
            s.files = Some((what, looking(title)));
        }
        let news = s.facts().news.is_some().then(|| s.news.as_ref().map(|(_, n)| Arc::clone(n))).flatten();
        Some((s.files_asked, s.prepared.clone()?, s.settings.clone(), news, words))
    });
    show_files_open(&app);
    let Some((asked, prepared, settings, news, words)) = job else { return };
    let weak = weak.clone();
    let started = background::spawn("Backup files list", move || {
        let made = background::guarded(|| match (&words, &news) {
            (Some(words), _) => FilesCard::left_out(&prepared, &settings, words),
            (None, Some(news)) => FilesCard::new_since(&prepared, &settings, news),
            (None, None) => FilesCard::default(),
        });
        // Off the window's thread, when it's the last to hold the plan.
        drop((prepared, news));
        let _ = slint::invoke_from_event_loop(move || {
            let current = SECTION.with(|s| {
                let mut s = s.borrow_mut();
                if s.files_asked != asked {
                    return false;
                }
                let card = made.unwrap_or_else(|why| FilesCard {
                    title: "Couldn't list them".to_owned(),
                    line: why,
                    ..FilesCard::default()
                });
                s.files = Some((what, card));
                true
            });
            if let (true, Some(app)) = (current, weak.upgrade()) {
                show_files_open(&app);
            }
        });
    });
    if let Err(e) = started {
        log::error("Backup", &format!("Couldn't start listing files: {e}"));
    }
}

/// What a list of files open on the right was made from has changed: made again.
fn list_again(weak: &Weak<AppWindow>) {
    if let Some(what) = SECTION.with(|s| s.borrow().files.as_ref().map(|(what, _)| *what)) {
        list_files(weak, what);
    }
}

fn show_files_open(app: &AppWindow) {
    let card = SECTION.with(|s| s.borrow().files.as_ref().map(|(_, card)| card.clone()));
    show_side(app);
    if let Some(card) = card {
        show_files(app, &card);
    }
}

/// Runs one of the page's own actions, from its key, a menu or Ctrl+K (the whole-app review of 6 Nov, X3-21), as its
/// buttons do: Back up now while nothing runs, Stop while something does. Whether it did anything, so an unused key
/// goes on.
pub fn run_action(app: &AppWindow, id: &str) -> bool {
    let data = app.global::<BackupData>();
    let weak = app.as_weak();
    let (busy, running, stoppable, drive, here, feed) = SECTION.with(|s| {
        let s = s.borrow();
        let stoppable = s.running.is_some() || s.removing.is_some() || s.card.stops().is_some();
        let here = s.away().is_none();
        (s.busy().is_some(), s.running.is_some(), stoppable, s.settings.drive.clone(), here, s.feed.clone())
    });
    match id {
        "backup.now" if data.get_top().can_run => data.invoke_run(),
        "backup.stop" if stoppable => data.invoke_stop(),
        "backup.reveal" if here && let Some(drive) = &drive => {
            crate::files::open_folder(&feed, &drive.display().to_string());
        }
        "backup.olderReveal"
            if here
                && !data.get_older_size().is_empty()
                && let Some(drive) = &drive =>
        {
            let folder = drive.join(mo_backup::copy::OLDER_VERSIONS);
            crate::files::open_folder(&feed, &folder.display().to_string());
        }
        "backup.pickDrive" if !busy => pick_drive(&weak),
        "backup.look" if !running && drive.is_some() => {
            replan();
            reread_older();
            show(&weak);
        }
        "backup.addFolder" => pick_folder("Pick a folder to back up", move |path| {
            add_folders(&weak, true, move || Ok(vec![path]));
        }),
        "backup.addFound" => {
            let library = SECTION.with(|s| s.borrow().library.clone());
            add_folders(&weak, false, move || {
                Library::open_read_only(&library).and_then(|lib| library_folders(&lib)).map_err(|e| e.to_string())
            });
        }
        "backup.folders" => show_view(app, false),
        "backup.songs" => show_view(app, true),
        "backup.getBack" if data.get_song().can_get && data.get_side() == 1 => data.invoke_get_back(),
        _ => return false,
    }
    true
}

/// Asks for the backup's place, and takes it.
fn pick_drive(weak: &Weak<AppWindow>) {
    let weak = weak.clone();
    pick_folder("Pick the backup drive (or a folder on it)", move |path| {
        // A question asked about the old drive's older versions isn't for this one.
        SECTION.with(|s| {
            let mut s = s.borrow_mut();
            s.older_ask = None;
            s.older_done.clear();
        });
        // Nor are the files the old drive keeps.
        put_gone(&weak, None);
        use_place(&weak, path);
    });
}

/// The page is on show: the first time, its folders are walked to work out what goes, and the drive's older versions
/// are read. They're read again each time it's shown after a read that failed (the drive may be plugged in now), and
/// so is what goes, when that was a while ago or you've saved songs since. The drive is looked at again when it (or the
/// backup's folder) wasn't there, couldn't be read or had too little room: you may have done something about it. So are
/// folders of yours that weren't plugged in.
pub fn shown(app: &AppWindow) {
    let (first, failed, old, again) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let first = !std::mem::replace(&mut s.shown, true);
        let idle = s.running.is_none();
        let expired = s.behind() || s.planned.is_some_and(|t| t.elapsed() > PLAN_KEEPS);
        // One that's being worked out goes on: the page takes it when it's there.
        let old = idle && !s.planning && (s.failed.is_some() || expired);
        let state = backup::overview(&s.facts()).status.state;
        let again = idle && matches!(state, State::NotThere | State::FolderGone | State::CantLook | State::NoRoom);
        (first, matches!(s.kept, Some((_, Err(_)))), old, again)
    });
    if first || old {
        replan();
        // What was worked out before is out of date from now on: the page doesn't go on saying all is well.
        show(&app.as_weak());
    } else if again {
        look_again();
    }
    if first || failed {
        reread_older();
    }
    // What the drive watch found while the page was away isn't sure any more.
    watch_drive();
    look_for_folders(&app.as_weak());
}

/// The window came to the front with the page on show: you may have been in Explorer, making the backup's folder again
/// or plugging a drive in, so those are looked for (the review of 22 Dec, FIXES2#4 and #9: doing just what the page asked
/// changed nothing on it). Saves you made in your DAW meanwhile are caught up with now, not as they were made: nobody
/// was looking, and each time walks your folders and wakes the backup drive (FIXES2#10).
pub fn came_to_front(app: &AppWindow) {
    if crate::place() != Some(Place::Backup) {
        return;
    }
    let (on_show, gone) = SECTION.with(|s| {
        let s = s.borrow();
        (s.shown, s.away() == Some(There::NoFolder) && s.running.is_none() && !s.planning)
    });
    if !on_show {
        return;
    }
    let weak = app.as_weak();
    if gone {
        look_again();
        reread_older();
    }
    look_for_folders(&weak);
    // It said there are new saves while nobody looked ([`waits_for_you`]).
    if SECTION.with(|s| s.borrow().behind()) {
        show(&weak);
    }
    catch_up(&weak);
}

/// Folders that weren't plugged in as what goes was worked out (on the list, or with samples your songs use) are looked
/// for: with one of them there, it's worked out again. Only they are asked, off the window's thread.
fn look_for_folders(weak: &Weak<AppWindow>) {
    let Some((folders, asked)) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let idle = s.running.is_none() && !s.planning && !s.looking_for_folders;
        let folders = s.prepared.as_ref().filter(|_| idle)?.not_plugged_in();
        s.looking_for_folders = !folders.is_empty();
        s.looking_for_folders.then_some((folders, s.asked))
    }) else {
        return;
    };
    let weak = weak.clone();
    let started = background::spawn("Backup folder watch", move || {
        // As the plan asks (`mo_backup::folders::gather`): one that's there, but whose place the system can't tell, is
        // missing to it, and would be looked for again each time.
        let there = folders.iter().any(|f| f.is_dir() && std::fs::canonicalize(f).is_ok());
        let _ = slint::invoke_from_event_loop(move || {
            let again = SECTION.with(|s| {
                let mut s = s.borrow_mut();
                s.looking_for_folders = false;
                // Not when it has been asked for meanwhile, or a run makes its own.
                there && s.asked == asked && s.running.is_none()
            });
            if again {
                replan();
                show(&weak);
            }
        });
    });
    if started.is_err() {
        SECTION.with(|s| s.borrow_mut().looking_for_folders = false);
    }
}

/// The library has new or changed saves (you saved a song, or it caught up with your folders). What goes was worked out
/// without them, so the page can't say everything is on the backup: on show, it says it's looking and what goes is
/// worked out again soon; else that's done as the page is opened ([`shown`]). A backup works out what goes afresh.
pub fn songs_changed(app: &AppWindow) {
    let news = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let was_behind = s.behind();
        s.changes += 1;
        !was_behind && s.shown && s.running.is_none()
    });
    let weak = app.as_weak();
    if news && crate::place() == Some(Place::Backup) {
        show(&weak);
        list_again(&weak);
    }
    catch_up(&weak);
}

/// The ticks to change now that you've said other saves are one song ([`Settings::ticks_after`]), for [`tick_songs`].
pub fn ticks_after(before: &[mo_app::songs::SongRow], after: &[mo_app::songs::SongRow]) -> Vec<(u64, bool)> {
    let (before, after) = (before.iter().map(|r| &r.song), after.iter().map(|r| &r.song));
    SECTION.with(|s| s.borrow().settings.ticks_after(before, after))
}

/// Ticks (true) or unticks songs, and keeps it.
pub fn tick_songs(ticks: Vec<(u64, bool)>) {
    if !ticks.is_empty() {
        keep(|s| ticks.into_iter().for_each(|(id, on)| s.set_songs([id], on)));
    }
}

fn in_front(app: &AppWindow) -> bool {
    app.global::<AppKeys>().get_window_active()
}

/// Works out what goes again when the library has taken in saves since, at most every [`CATCH_UP`]. Only while the page
/// is on show in a window in front ([`came_to_front`] asks again) and no backup runs.
fn catch_up(weak: &Weak<AppWindow>) {
    if crate::place() != Some(Place::Backup) || !weak.upgrade().is_some_and(|app| in_front(&app)) {
        return;
    }
    let Some(wait) = SECTION.with(|s| s.borrow_mut().catch_up_in()) else { return };
    if wait.is_zero() {
        replan();
        show(weak);
        return;
    }
    let weak = weak.clone();
    slint::Timer::single_shot(wait, move || {
        SECTION.with(|s| s.borrow_mut().catching_up = false);
        catch_up(&weak);
    });
}

/// How often a backup drive that isn't there is looked for while the page is on show.
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// The drive isn't plugged in: it's looked for every few seconds while the page is on show, so the page comes to life
/// by itself once it is. Only one that isn't there is asked; one that is can sleep, also when the backup's folder on it
/// is gone (that one's looked for as the window comes to the front).
fn watch_drive() {
    let start = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let start = !s.watching && s.shown && s.running.is_none() && s.away() == Some(There::NoDrive);
        s.watching |= start;
        start
    });
    if start {
        slint::Timer::single_shot(LOOK_EVERY, look_for_drive);
    }
}

fn look_for_drive() {
    let away = SECTION.with(|s| {
        let s = s.borrow();
        let away = s.away() == Some(There::NoDrive) && s.running.is_none();
        s.settings.drive.clone().filter(|_| away && crate::place() == Some(Place::Backup))
    });
    // Opening the page again looks for it, and starts this again.
    let Some(drive) = away else {
        SECTION.with(|s| s.borrow_mut().watching = false);
        return;
    };
    let started = background::spawn("Backup drive watch", move || {
        let there = There::of(&drive) != There::NoDrive;
        let _ = slint::invoke_from_event_loop(move || {
            let same = SECTION.with(|s| {
                let mut s = s.borrow_mut();
                s.watching = false;
                s.settings.drive.as_ref() == Some(&drive)
            });
            if there && same {
                look_again();
                reread_older();
            } else {
                watch_drive();
            }
        });
    });
    if started.is_err() {
        SECTION.with(|s| s.borrow_mut().watching = false);
    }
}

/// Asks for the drive's older versions (and its room) to be read again.
fn reread_older() {
    let job = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        s.older_asked += 1;
        // A read still going is for a drive picked before, or is out of date: it stops.
        s.older_stop.store(true, Ordering::Relaxed);
        s.older_stop = Arc::new(AtomicBool::new(false));
        s.settings.drive.clone().map(|d| (s.older_asked, d, s.older_stop.clone()))
    });
    if let Some(job) = job {
        OLDER.with(|r| {
            if let Some(r) = r.borrow().as_ref() {
                r.ask(job);
            }
        });
    }
}

/// Why the older versions couldn't be read, as the card says it. Asks the drive.
fn kept_error(e: &std::io::Error, drive: &Path) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        backup_older::away(drive, There::of(drive))
    } else {
        format!("Couldn't read them: {e}")
    }
}

/// Whether a backup drive was picked, there now or not.
pub fn has_drive() -> bool {
    SECTION.with(|s| s.borrow().settings.drive.is_some())
}

/// Opens the system's folder picker without holding up the window, and hands on the folder picked.
pub(crate) fn pick_folder(title: &'static str, then: impl FnOnce(PathBuf) + 'static) {
    pick_folder_from(title, None, then);
}

/// [`pick_folder`], opening on a folder.
fn pick_folder_from(title: &'static str, start: Option<PathBuf>, then: impl FnOnce(PathBuf) + 'static) {
    let asked = slint::spawn_local(async move {
        let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
        if let Some(start) = start {
            dialog = dialog.set_directory(start);
        }
        if let Some(folder) = dialog.pick_folder().await {
            then(folder.path().to_path_buf());
        }
    });
    if let Err(e) = asked {
        log::error("Backup", &format!("Couldn't open the folder picker: {e}"));
    }
}

/// Changes the settings and keeps them. A backup already running goes on with the settings it started with: call
/// [`run_again`] after a change that alters what goes.
fn keep(edit: impl FnOnce(&mut Settings)) {
    let (path, text) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        edit(&mut s.settings);
        (s.settings_file.clone(), s.settings.to_text())
    });
    write_later(SETTINGS_SLOT, path, text);
}

/// Changes the settings, keeps them, and works out what goes again.
fn change(weak: &Weak<AppWindow>, edit: impl FnOnce(&mut Settings)) {
    keep(edit);
    // A run that starts again works it out for itself, and hands it on.
    if run_again(weak) {
        SECTION.with(|s| s.borrow_mut().old = true);
    } else {
        replan();
    }
    show(weak);
    list_again(weak);
}

/// Adds folders to the list: those that `found` finds, less the ones on it already under another name and (unless you
/// `picked` them) those in a folder you turned off. Off the window's thread, as it asks the drives.
fn add_folders(
    weak: &Weak<AppWindow>,
    picked: bool,
    found: impl FnOnce() -> Result<Vec<PathBuf>, String> + Send + 'static,
) {
    let list = SECTION.with(|s| s.borrow().settings.folders.clone());
    let weak = weak.clone();
    let started = background::spawn("Backup folders", move || {
        let found = found().map(|found| backup::to_add(&list, found, picked));
        let _ = slint::invoke_from_event_loop(move || match found {
            Ok(found) => {
                let line = found.line();
                if !line.is_empty() {
                    log::info("Backup", &line);
                }
                if !found.add.is_empty() {
                    change(&weak, |s| found.add.into_iter().for_each(|p| s.add_folder(p)));
                }
            }
            Err(e) => log::warning("Backup", &format!("Couldn't read your folders from the library: {e}")),
        });
    });
    if let Err(e) = started {
        log::error("Backup", &format!("Couldn't start reading your folders: {e}"));
    }
}

/// What goes has changed: a backup running stops, and starts again with the change as soon as it has stopped (files
/// it already copied are checked again quickly, from the backup's record). Off means off at once, not after hours.
/// Whether one does.
fn run_again(weak: &Weak<AppWindow>) -> bool {
    let stopping = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let Some(stop) = s.running.clone() else { return false };
        // Already stopping because you pressed Stop: it stays stopped.
        if stop.load(Ordering::Relaxed) && !s.again {
            return false;
        }
        s.again = true;
        stop.store(true, Ordering::Relaxed);
        true
    });
    if stopping {
        show_running(weak);
    }
    stopping
}

/// Asks the planner to work out what goes for the settings as they are now. What it was before is shown until then.
fn replan() {
    ask_planner(false, false);
}

/// Asks the planner to look at the backup drive again: whether it's there, its room, what's new and what's gone. What
/// goes is still right (or, when it isn't, is worked out again first).
fn look_again() {
    ask_planner(true, false);
}

/// `after_run`: see [`Job::after_run`].
fn ask_planner(only_look: bool, after_run: bool) {
    let job = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        s.asked += 1;
        s.failed = None;
        s.look_failed = None;
        // The plan being worked out now is for older choices: it stops.
        s.plan_stop.store(true, Ordering::Relaxed);
        s.plan_stop = Arc::new(AtomicBool::new(false));
        let plan = s.prepared.clone().filter(|_| only_look && !s.old && !s.behind());
        s.old |= plan.is_none();
        s.planning = plan.is_none() && s.settings.drive.is_some();
        s.settings.drive.is_some().then(|| Job {
            asked: s.asked,
            settings: s.settings.clone(),
            library: s.library.clone(),
            stop: s.plan_stop.clone(),
            plan,
            changes: s.changes,
            after_run,
        })
    });
    if let Some(job) = job {
        PLANNER.with(|p| {
            if let Some(p) = p.borrow().as_ref() {
                p.ask_freeing_later(job);
            }
        });
    }
}

impl Section {
    /// Which song is on each line of the list.
    fn note_songs(&mut self, list: &backup::SongList) {
        self.song_ids = list.ticks();
        self.song_rows = list.rows.iter().map(|r| r.id).collect();
    }

    /// Shows a plan just worked out, asked for when the library had taken in saves `changes` times. The one before is
    /// let go off the window's thread (BK-20).
    fn take_plan(&mut self, plan: Arc<Prepared>, changes: u64) {
        self.drop_plan();
        // The folders outside the list it met are kept, for when the drive of one isn't plugged in; and those you said
        // are gone for good, without any that's there again, but with those since this plan was asked for.
        let since = std::mem::take(&mut self.forgotten_since);
        if self.settings.outside_seen != plan.outside_seen || self.settings.forgotten != plan.forgotten {
            self.settings.outside_seen.clone_from(&plan.outside_seen);
            self.settings.forgotten.clone_from(&plan.forgotten);
            for folder in &since {
                self.settings.forget_outside(folder);
            }
            write_later(SETTINGS_SLOT, self.settings_file.clone(), self.settings.to_text());
        }
        self.prepared = Some(plan);
        self.planned = Some(Instant::now());
        self.planned_changes = changes;
    }

    /// The library has taken in saves since what goes was worked out.
    fn behind(&self) -> bool {
        self.changes != self.planned_changes
    }

    /// Nothing is being looked at: what goes is only out of date for those saves, and is worked out again once the window
    /// is in front ([`catch_up`]). On a second screen the page said it was looking for as long as you worked in your DAW
    /// (LAST1#2 of the 22 Dec review).
    fn waits_for_you(&self) -> bool {
        self.behind() && !self.old && !self.planning && self.running.is_none()
    }

    /// How long till what goes is worked out again for those saves, noting that it will be; `None` when it needn't, or
    /// is already going to be.
    fn catch_up_in(&mut self) -> Option<Duration> {
        let due = self.behind() && self.prepared.is_some() && self.running.is_none();
        if !due || self.planning || self.catching_up {
            return None;
        }
        let wait = self.planned.map_or(Duration::ZERO, |t| CATCH_UP.saturating_sub(t.elapsed()));
        self.catching_up = !wait.is_zero();
        Some(wait)
    }

    fn drop_plan(&mut self) {
        background::free_later((self.prepared.take(), self.news.take()));
        self.old = false;
        self.planned = None;
        self.failed = None;
        self.look_failed = None;
    }

    /// Notes whether the backup on this drive is there. With its folder gone, nothing that was read of it is right any
    /// more, also once there's a folder by that name again: it may be a new, empty one (the review of 22 Dec, FIXES2#3:
    /// the page said everything was on it).
    fn note_there(&mut self, drive: PathBuf, there: There) {
        if there == There::NoFolder {
            background::free_later((self.news.take(), self.held.take()));
            self.kept = Some((drive.clone(), Err(backup_older::away(&drive, there))));
            self.was_gone = Some(drive.clone());
        }
        self.there = Some((drive, there));
    }

    /// Keeps what a look at this drive found. Whether the settings, and which songs are backed up, have to be written
    /// for it.
    fn take_news(&mut self, drive: &Path, news: Arc<News>) -> (bool, bool) {
        let (mut settings, mut songs) = (false, false);
        if news.known() {
            self.held = Some((drive.to_path_buf(), Arc::clone(&news.songs)));
            self.was_gone = None;
            // It was wiped, or its folder made again: the last backup isn't on it, so nothing goes on saying so.
            if news.nothing_there() {
                settings = self.settings.note_empty(drive);
                songs = self.backed.forget(drive);
            }
            settings |= self.settings.note_held(drive, news.holds);
        }
        background::free_later(self.news.replace((drive.to_path_buf(), news)));
        self.look_failed = None;
        (settings, songs)
    }

    /// The song list, as the page shows it now.
    fn songs(&self) -> SongList {
        let facts = self.facts();
        let held = self.held().map(|h| h.as_slice());
        song_list(&self.settings, facts.plan, facts.news, held, &self.song_view, facts.now)
    }

    /// The songs that are only on the list because the backup picked now has them, once it has been looked at.
    fn held(&self) -> Option<&Arc<Vec<HeldSong>>> {
        self.here(&self.held)
    }

    /// What the page knows of a song that isn't in your folders, by which its saves are found should the library not
    /// have it.
    fn lost(&self, id: u64) -> Option<Lost> {
        let song = self.held()?.iter().find(|h| h.id == id)?;
        Some(Lost { key: song.key.clone(), title: song.title.clone() })
    }

    /// What goes, as the page shows it now.
    fn plan(&self) -> PlanState<'_> {
        match (&self.prepared, &self.failed) {
            _ if self.settings.drive.is_none() => PlanState::Waiting,
            // Nothing goes, but there's a list of the songs the backup has.
            (None, _) if !self.settings.any_on() => PlanState::Waiting,
            (_, Some(why)) => PlanState::Failed(why),
            // While a backup runs, what's on show is what it copies.
            (Some(p), None) if self.old || (self.behind() && self.running.is_none()) => PlanState::Old(p),
            (Some(p), None) => PlanState::Ready(p),
            (None, None) => PlanState::Working,
        }
    }

    /// What the card on the right shows.
    fn side(&self) -> Side {
        match (&self.files, self.picked) {
            (Some(_), _) => Side::Files,
            (None, Some(_)) if self.by_song => Side::Song,
            _ => Side::Choices,
        }
    }

    /// What keeps the backup drive busy, in a few words: one job at a time writes to it, or reads it in earnest.
    fn busy(&self) -> Option<&'static str> {
        match (&self.running, &self.removing) {
            (Some(_), _) => Some("A backup is running"),
            (None, Some(_)) => Some("Removing older versions"),
            (None, None) => self.card.getting().then_some("Getting a song back"),
        }
    }

    /// What the last run on this drive couldn't take: the first of them, and how many there were.
    fn trouble(&self) -> Option<(&[Problem], usize)> {
        let (problems, of) = self.here(&self.problems)?;
        (*of > 0).then_some((problems, *of))
    }

    /// Of what's kept about a drive, only that of the one picked now.
    fn here<'a, T>(&self, kept: &'a Option<(PathBuf, T)>) -> Option<&'a T> {
        kept.as_ref().filter(|(d, _)| Some(d) == self.settings.drive.as_ref()).map(|(_, t)| t)
    }

    /// Why the backup can't be reached, when it couldn't be when it was last asked.
    fn away(&self) -> Option<There> {
        self.here(&self.there).copied().filter(|there| *there != There::Here)
    }

    /// Everything the page's words are made from.
    fn facts(&self) -> Facts<'_> {
        let there = self.here(&self.there).copied();
        Facts {
            settings: &self.settings,
            there,
            was_gone: self.was_gone.is_some() && self.was_gone == self.settings.drive && there != Some(There::NoFolder),
            room: self.here(&self.room).copied(),
            plan: self.plan(),
            // Looked up for the other format, it isn't what a run would copy now; nor is it once the folder it was
            // looked up in is gone.
            news: self
                .here(&self.news)
                .map(|n| &**n)
                .filter(|n| n.format == self.settings.format && there != Some(There::NoFolder)),
            look_failed: self.here(&self.look_failed).map(String::as_str),
            running: self.progress.as_ref().filter(|_| self.running.is_some()),
            now: Local::now().naive_local(),
        }
    }
}

/// Keeps what's new of the plan shown, looked up on this drive, and how much that holds for when it isn't plugged in.
fn take_news(drive: &Path, news: Arc<News>) {
    let (changed, songs) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let (changed, songs) = s.take_news(drive, news);
        (changed, songs.then(|| (s.backed_file.clone(), s.backed.to_text())))
    });
    if let Some((path, text)) = songs {
        write_later(SONGS_SLOT, path, text);
    }
    if changed {
        keep(|_| {});
    }
}

/// Whether a run can start once the one going (if any) has ended: a drive, a folder that's on, and nothing else going
/// on the drive.
fn can_run(s: &Section) -> bool {
    s.settings.drive.is_some() && s.settings.any_on() && s.removing.is_none() && !s.card.getting()
}

/// The most often a run's progress is put on the page.
const DRAW_EVERY: Duration = Duration::from_millis(150);

fn start_run(weak: &Weak<AppWindow>) {
    let Some((library, settings, stop, asked, changes, feed)) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        if s.running.is_some() || !can_run(&s) {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        s.running = Some(stop.clone());
        s.progress = Some(Progress::Looking);
        s.drawn = None;
        // The run changes the drive: a question about its older versions would be out of date, and a look for gone
        // files still going stops.
        s.older_ask = None;
        s.drive_busy.store(true, Ordering::Relaxed);
        // So does a plan being worked out: the run makes its own and hands it to the page (RA#0, ZW#1). What the
        // planner still sends is out of date.
        s.plan_stop.store(true, Ordering::Relaxed);
        s.asked += 1;
        s.planning = false;
        s.failed = None;
        Some((s.library.clone(), s.settings.clone(), stop, s.asked, s.changes, s.feed.clone()))
    }) else {
        return;
    };
    // The run looks through the folders and songs first, so what has changed since the page's plan was made (a new
    // save, a new song, a folder turned off) goes as it is now (the whole-app review of 19 Dec, BK-2).
    // The question about older versions goes from the page at once.
    show(weak);
    // Its line in the rail, on whatever page you are.
    let job = feed.start("Backing up", &Progress::Looking.line());
    let run_weak = weak.clone();
    let started = background::spawn("Backup", move || {
        let weak = run_weak;
        let progress_weak = weak.clone();
        let drive = settings.drive.clone().unwrap_or_default();
        let progress = |p: Progress| {
            if let Progress::Going(live) = &p {
                job.progress(live.done(), Some(&bytes_of(live.bytes_done, live.bytes_of)));
            }
            let weak = progress_weak.clone();
            let drive = drive.clone();
            let _ = slint::invoke_from_event_loop(move || {
                // Stopped to start again with a change: the page says so until it does.
                if SECTION.with(|s| s.borrow().again) {
                    return;
                }
                let looked = match &p {
                    // Of the run's own plan, which the page has by now.
                    Progress::Looked(news) if SECTION.with(|s| s.borrow().asked == asked && !s.borrow().old) => {
                        take_news(&drive, Arc::clone(news));
                        true
                    }
                    _ => false,
                };
                let draw = SECTION.with(|s| {
                    let mut s = s.borrow_mut();
                    s.progress = Some(p);
                    let draw = s.drawn.is_none_or(|t| t.elapsed() >= DRAW_EVERY);
                    if draw {
                        s.drawn = Some(Instant::now());
                    }
                    draw
                });
                if looked {
                    show(&weak);
                    list_again(&weak);
                } else if draw {
                    show_running(&weak);
                }
            });
        };
        // A run that breaks part way still ends here, so the page lets go of it and says so, instead of staying busy
        // with Run and Stop doing nothing (the panic hook has logged what broke).
        let ran = mo_catch::catch_crash(std::panic::AssertUnwindSafe(|| {
            // Asked before the long look through your folders (ZA#9).
            if let Some(why) = backup::not_there(&settings) {
                return backup::Ran::not_looked(Local::now().naive_local(), &why);
            }
            let prints = prints();
            // On the copying pool, as the copying is: the shared one can be busy for minutes with a scan, and a
            // backup you asked for would sit there looking (ZA#8).
            let prepared = background::on_copy_pool(|| {
                // The planner's work was asked to stop as this began; Stop is heard while it does.
                let _turn = turn_to_work_out(&stop).ok_or("Stopped")?;
                let lib = Library::open_read_only(&library).map_err(|e| e.to_string())?;
                backup::prepare(&lib, &settings, Some(&prints), &stop).map(Arc::new)
            });
            match prepared {
                Ok(prepared) => {
                    let (plan, weak) = (Arc::clone(&prepared), weak.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        // Not when a choice changed meanwhile: the run is about to start again.
                        let shown = SECTION.with(|s| {
                            let mut s = s.borrow_mut();
                            let right = s.asked == asked && !s.again;
                            if right {
                                s.take_plan(plan, changes)
                            } else {
                                background::free_later(plan)
                            }
                            right
                        });
                        if shown {
                            show(&weak);
                            list_again(&weak);
                        }
                    });
                    background::on_copy_pool(|| backup::run(&prepared, &settings, &stop, &progress))
                }
                Err(why) => backup::Ran::not_looked(Local::now().naive_local(), &why),
            }
        }))
        .unwrap_or_else(|_| backup::Ran::broke(Local::now().naive_local()));
        let (went, line) = (ran.finished, ran.last.line.clone());
        *FINISHED.lock().unwrap_or_else(PoisonError::into_inner) = Some((ran, settings.drive.clone()));
        FINISHED_READY.notify_all();
        let _ = slint::invoke_from_event_loop(move || {
            // Taken here, unless the app is closing and took it first.
            let Some((ran, drive)) = FINISHED.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
            // Started again only when it can be (every folder turned off: it just ends, and says how it went).
            let again = SECTION.with(|s| {
                let mut s = s.borrow_mut();
                std::mem::take(&mut s.again) && can_run(&s)
            });
            let ok = ran.last.ok;
            let reread = ended(ran, drive, again);
            // Its line in the rail says how it went; you stopped it or changed something, and that's no failure.
            match (again, went, ok) {
                (true, ..) => job.done_as("Backing up again", "With your change"),
                (_, true, true) => job.done_as("Backed up", &line),
                (_, true, false) => job.failed_as("Backed up, but not everything", &line),
                _ if stop.load(Ordering::Relaxed) => job.done_as("Backup stopped", &line),
                _ => job.failed_as("The backup didn't finish", &line),
            }
            if reread {
                reread_older();
            }
            // A choice changed while it ran: it goes again, with the change. It works out what goes and what's new
            // itself: the planner doing so too was the same work twice at once (RA#0).
            if again {
                start_run(&weak);
            } else {
                // The drive's room and what's new have changed.
                ask_planner(true, true);
            }
            show(&weak);
            // The picked song's new save is on the backup now.
            song_card::ask_again(&weak);
            list_again(&weak);
        });
    });
    if let Err(e) = started {
        log::error("Backup", &format!("Couldn't start the backup: {e}"));
        SECTION.with(|s| {
            let mut s = s.borrow_mut();
            s.running = None;
            s.progress = None;
            s.drive_busy.store(false, Ordering::Relaxed);
        });
        // The look that was stopped is asked for again.
        look_again();
        show(weak);
    }
}

/// A run has ended: its line and the songs that went are kept (written on the writer's thread). Whether the older
/// versions should be read again.
fn ended(ran: Ran, drive: Option<PathBuf>, again: bool) -> bool {
    let last = &ran.last;
    if !last.ok && !again {
        log::warning("Backup", &last.line);
    }
    let (settings, songs, reread) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        s.running = None;
        s.progress = None;
        s.drive_busy.store(false, Ordering::Relaxed);
        // The older versions as read are still right unless the run kept more, or they weren't read from this drive
        // (or couldn't be).
        let read = matches!(&s.kept, Some((d, Ok(_))) if Some(d) == s.settings.drive.as_ref());
        // A run that broke may have kept some before it stopped.
        let reread = ran.kept_older > 0 || !last.ok || !read;
        // Nothing was on it as the run began: the songs a backup before took aren't there any more.
        let wiped = drive.as_deref().is_some_and(|d| ran.was_empty && s.backed.forget(d));
        // The drive the run went to, which may not be the one picked now.
        let songs = match &drive {
            Some(d) if !ran.went.is_empty() => {
                s.backed.add(d, &ran.went, last.when);
                Some((s.backed_file.clone(), s.backed.to_text()))
            }
            _ => wiped.then(|| (s.backed_file.clone(), s.backed.to_text())),
        };
        // A run stopped only to start again with a change isn't the last backup: the one it starts is.
        // What was new before it isn't any more: the page says it's looking until that's looked up again, not that what
        // it has just copied is still to go.
        if !again {
            background::free_later(s.news.take());
        }
        if let Some(d) = drive.as_deref().filter(|_| ran.finished || !again) {
            s.settings.note_run(d, &ran);
            s.problems = Some((d.to_path_buf(), (ran.problems.clone(), ran.problems_of)));
        }
        ((s.settings_file.clone(), s.settings.to_text()), songs, reread)
    });
    if let Some((path, text)) = songs {
        write_later(SONGS_SLOT, path, text);
    }
    write_later(SETTINGS_SLOT, settings.0, settings.1);
    reread
}

/// The most removals the log lists one by one.
const LOGGED_LEFT: usize = 20;

/// Yes to the question: removes exactly what it named, on a low-priority thread, then reads the older versions again.
fn start_removal(weak: &Weak<AppWindow>) {
    let Some((drive, ask, stop, feed)) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        if s.busy().is_some() {
            return None;
        }
        let (drive, ask) = s.older_ask.take()?;
        // Only on the drive it was asked about, which is still the one picked.
        if s.settings.drive.as_ref() != Some(&drive) {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        s.removing = Some(stop.clone());
        s.older_done.clear();
        let total: usize = ask.runs().iter().map(|r| r.versions.len()).sum();
        s.removed = (backup_older::removing_line(0, total), 0.0);
        Some((drive, ask, stop, s.feed.clone()))
    }) else {
        show(weak);
        return;
    };
    show(weak);
    let job = feed.start("Removing older versions", "");
    let run_weak = weak.clone();
    let started = background::spawn("Backup remove older versions", move || {
        let weak = run_weak;
        let progress_weak = weak.clone();
        // The window hears each hundredth of the way, not every file.
        let heard = Cell::new(usize::MAX);
        let progress = |done: usize, of: usize| {
            let step = done.saturating_mul(100) / of.max(1);
            if heard.replace(step) != step {
                let weak = progress_weak.clone();
                let part = done as f32 / of.max(1) as f32;
                let line = backup_older::removing_line(done, of);
                job.progress(part, Some(&line));
                let _ = slint::invoke_from_event_loop(move || {
                    SECTION.with(|s| s.borrow_mut().removed = (line.clone(), part));
                    if let Some(app) = weak.upgrade() {
                        show_removing(&app, &line, part);
                    }
                });
            }
        };
        let removed = older::remove(&drive, &ask.runs(), &stop, &progress);
        let line = match &removed {
            Ok(r) => {
                for (path, why) in r.left.iter().take(LOGGED_LEFT) {
                    log::warning("Backup", &format!("Kept an older version: {}: {why}", path.display()));
                }
                if r.left.len() > LOGGED_LEFT {
                    log::warning("Backup", &format!("…and {} more kept", r.left.len() - LOGGED_LEFT));
                }
                backup_older::removed_line(r)
            }
            Err(_) => {
                let why = There::of(&drive).line(&drive);
                format!("{}, so nothing was removed", why.unwrap_or_else(|| "The backup drive went away".to_owned()))
            }
        };
        log::info("Backup", &format!("Older versions on {}: {line}", drive.display()));
        match &removed {
            Ok(_) => job.done_as("Older versions", &line),
            Err(_) => job.failed_as("Older versions", &line),
        }
        let _ = slint::invoke_from_event_loop(move || {
            SECTION.with(|s| {
                let mut s = s.borrow_mut();
                s.removing = None;
                s.older_done = line;
                // The listing from before is out of date: the card says it's looking until the new one is read, so
                // nothing in it can be asked about again.
                s.kept = None;
            });
            reread_older();
            show(&weak);
            // The older ones of the picked song may be gone.
            song_card::ask_again(&weak);
        });
    });
    if let Err(e) = started {
        log::error("Backup", &format!("Couldn't start removing older versions: {e}"));
        SECTION.with(|s| s.borrow_mut().removing = None);
        show(weak);
    }
}

/// Puts everything on the page.
fn show(weak: &Weak<AppWindow>) {
    let Some(app) = weak.upgrade() else { return };
    let now = Local::now().naive_local();
    let (overview, settings, busy, trouble, older, songs, view) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let facts = s.facts();
        let mut overview = backup::overview(&facts);
        if overview.status.state == State::Looking && s.waits_for_you() && !in_front(&app) {
            overview.status.line = "New saves since then".to_owned();
        }
        let songs = s.songs();
        // And its older versions, not another drive's.
        let kept = match (&s.kept, &s.settings.drive) {
            (Some((d, Ok(kept))), Some(drive)) if d == drive => KeptState::Ready(kept),
            (Some((d, Err(why))), Some(drive)) if d == drive => KeptState::Failed(why),
            _ => KeptState::Waiting,
        };
        let older = OlderCard {
            lines: backup_older::lines(s.settings.drive.is_some(), kept, now),
            ask: s.older_ask.as_ref().map(|(_, a)| a.question.clone()).unwrap_or_default(),
            done: s.older_done.clone(),
            ready: s.busy().is_none(),
            removing: s.removing.is_some().then(|| s.removed.clone()),
        };
        let trouble = s.trouble().is_some();
        // The run says so itself.
        let busy = s.busy().filter(|_| s.running.is_none());
        s.rows = show::row_list(&overview).into_iter().map(|(of, row)| (of, row.on)).collect();
        s.left_out.clone_from(&overview.left_out);
        s.note_songs(&songs);
        s.overview = Some(overview.clone());
        (overview, s.settings.clone(), busy, trouble, older, songs, s.song_view.clone())
    });
    show_overview(&app, &overview, &settings, busy, trouble);
    show_again(&app);
    show_choices(&app, &settings);
    show_older(&app, older);
    show_songs(&app, &songs, &view, overview.status.state);
    show_picked(&app);
    show_side(&app);
    song_card::show(&app);
    // The song panel's "Backed up" line follows the drive and the last run.
    crate::songs::backup_changed(&app);
    watch_drive();
}

/// Puts how far a run is on the page, and nothing else.
fn show_running(weak: &Weak<AppWindow>) {
    let Some(app) = weak.upgrade() else { return };
    // Nobody looks: opening the page shows all of it.
    if crate::place() != Some(Place::Backup) {
        return;
    }
    let shown = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let mut overview = s.overview.take()?;
        overview.go_on(&s.facts());
        s.overview = Some(overview.clone());
        Some((overview, s.settings.clone()))
    });
    if let Some((overview, settings)) = shown {
        show_overview(&app, &overview, &settings, None, false);
        show_again(&app);
    }
}

/// A run that was stopped to start again with a change says so, until it does.
fn show_again(app: &AppWindow) {
    if SECTION.with(|s| s.borrow().again) {
        let data = app.global::<BackupData>();
        let mut top = data.get_top();
        top.line = "Starting again with your change…".into();
        data.set_top(top);
    }
}

/// Puts only the song list on the page, for what changes nothing else (the search, the chips, the order), from its top:
/// the rest of the page isn't worked out again for each letter typed.
fn show_song_list(weak: &Weak<AppWindow>) {
    let Some(app) = weak.upgrade() else { return };
    let (songs, view, state) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let songs = s.songs();
        s.note_songs(&songs);
        let state = s.overview.as_ref().map_or(State::Looking, |o| o.status.state);
        (songs, s.song_view.clone(), state)
    });
    show_songs(&app, &songs, &view, state);
    show_picked(&app);
    let data = app.global::<BackupData>();
    data.set_show_row(0);
    data.set_show_ask(data.get_show_ask().wrapping_add(1));
}

/// Keeps the files gone from your folders that were found on a drive (or none), and puts them on the page when that's
/// the drive picked now. Only when they change, as the list can be long (and a new list goes back to its top).
fn put_gone(weak: &Weak<AppWindow>, gone: Option<(PathBuf, Warning)>) {
    let shown = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        if s.gone == gone {
            return None;
        }
        s.gone = gone;
        Some(match (&s.gone, &s.settings.drive) {
            (Some((d, w)), Some(drive)) if d == drive => w.clone(),
            _ => Warning::default(),
        })
    });
    if let (Some(shown), Some(app)) = (shown, weak.upgrade()) {
        show_gone(&app, &shown);
    }
}

/// Takes a picked folder as the backup's place: a whole drive gets a folder of the app's own on it
/// ([`backup::place_for`]), made off the window's thread, as a sleeping drive takes seconds to answer.
fn use_place(weak: &Weak<AppWindow>, picked: PathBuf) {
    let weak = weak.clone();
    let started = background::spawn("Backup place", move || {
        let place = backup::make_place(&picked).unwrap_or_else(|e| {
            log::warning("Backup", &format!("Couldn't make a folder for the backup on {}: {e}", picked.display()));
            picked
        });
        let _ = slint::invoke_from_event_loop(move || {
            change(&weak, |s| s.drive = Some(place));
            reread_older();
            // The open song's saves are on the drive before.
            song_card::drive_changed(&weak);
        });
    });
    if let Err(e) = started {
        log::error("Backup", &format!("Couldn't start looking at the backup drive: {e}"));
    }
}

/// The song panel's "Backed up" line for a song (empty until a backup drive is picked).
pub fn song_line(song: &mo_library::songs::Song, newest: chrono::NaiveDateTime) -> String {
    SECTION.with(|s| {
        let s = s.borrow();
        let id = backup::song_id(song);
        if s.settings.drive.is_some() && !backup::song_goes(&s.settings, id, Path::new(&song.latest.path)) {
            return backup::SONG_OFF_LINE.to_owned();
        }
        // Wherever it was backed up to isn't there now.
        if let (Some(drive), Some(There::NoFolder)) = (&s.settings.drive, s.away()) {
            return There::NoFolder.line(drive).unwrap_or_default();
        }
        if s.facts().was_gone {
            return "Not checked since the backup's folder was gone".to_owned();
        }
        s.backed.song_line(s.settings.drive.as_deref(), id, newest, Local::now().naive_local())
    })
}

#[cfg(test)]
mod tests {
    use mo_backup::folders::Folder;

    use super::*;

    /// BACKUP2#0: with new saves since, the page can't go on saying everything is on the backup.
    #[test]
    fn new_saves_make_what_goes_out_of_date_until_its_worked_out_again() {
        let mut s = Section::default();
        s.settings.drive = Some(PathBuf::from("/backup"));
        s.settings.folders = vec![Folder { path: PathBuf::from("/music"), mode: Mode::Slimmed }];
        s.changes = 3;
        assert_eq!(s.catch_up_in(), None, "nothing's worked out yet: opening the page does that");
        s.take_plan(Arc::default(), 3);
        assert!(matches!(s.plan(), PlanState::Ready(_)) && s.catch_up_in().is_none());

        s.changes += 1;
        assert!(matches!(s.plan(), PlanState::Old(_)));
        let wait = s.catch_up_in().unwrap_or_default();
        assert!(wait > CATCH_UP / 2 && wait <= CATCH_UP, "not straight after the last time: {wait:?}");
        assert_eq!(s.catch_up_in(), None, "it's coming");
        // Worked out longer ago: at once, unless that's being done already.
        (s.catching_up, s.planned, s.planning) = (false, None, true);
        assert_eq!(s.catch_up_in(), None);
        s.planning = false;
        assert_eq!(s.catch_up_in(), Some(Duration::ZERO));
        // A backup works it out for itself, and shows what it copies.
        s.running = Some(Arc::default());
        assert!(matches!(s.plan(), PlanState::Ready(_)) && s.catch_up_in().is_none());
        s.running = None;

        // Asked for before the last save came in: that one may not be in it.
        s.changes += 1;
        s.take_plan(Arc::default(), 4);
        assert!(matches!(s.plan(), PlanState::Old(_)) && s.catch_up_in().is_some());
        assert!(s.waits_for_you());
        s.catching_up = false;
        s.take_plan(Arc::default(), 5);
        assert!(matches!(s.plan(), PlanState::Ready(_)) && s.catch_up_in().is_none() && !s.waits_for_you());
    }

    /// LAST1#3: the plan a running backup made before your click doesn't bring the folder back.
    #[test]
    fn a_folder_forgotten_while_a_backup_runs_stays_forgotten() {
        let (splice, old) = (PathBuf::from("/mnt/splice/Kicks"), PathBuf::from("/mnt/old/Kicks"));
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/mo-ui-backup-forgotten.txt");
        let mut s = Section { settings_file: file, ..Section::default() };
        let mut plan = Prepared::default();
        plan.outside_seen = [splice.clone()].into();
        plan.forgotten = [old.clone()].into();
        s.settings.forget_outside(&splice);
        s.forgotten_since.push(splice.clone());
        s.take_plan(Arc::new(plan), 0);
        assert!(s.settings.outside_seen.is_empty() && s.forgotten_since.is_empty());
        assert_eq!(s.settings.forgotten.iter().collect::<Vec<_>>(), [&old, &splice]);
    }

    /// FIXES2#3: what was read of a backup isn't right any more once its folder was gone, also when there's one by that
    /// name again.
    #[test]
    fn a_backup_folder_that_was_gone_is_not_known_until_its_looked_at() {
        let drive = PathBuf::from("/backup");
        let mut s = Section::default();
        s.settings.drive = Some(drive.clone());
        s.settings.folders = vec![Folder { path: PathBuf::from("/music"), mode: Mode::Slimmed }];
        let mut plan = Prepared::default();
        plan.made_for = (s.settings.folders.clone(), s.settings.level);
        s.take_plan(Arc::new(plan), 0);
        let song = HeldSong {
            id: 7,
            title: "Night Drive".to_owned(),
            key: "a key".to_owned(),
            newest: None,
            why: backup::NotGoing::Gone,
        };
        s.held = Some((drive.clone(), Arc::new(vec![song])));
        s.note_there(drive.clone(), There::Here);
        assert_eq!((s.songs().rows.len(), s.facts().was_gone), (1, false));
        assert_eq!(s.lost(7).map(|l| (l.key, l.title)), Some(("a key".to_owned(), "Night Drive".to_owned())));
        // Not plugged in, it still has them.
        s.note_there(drive.clone(), There::NoDrive);
        assert_eq!(s.songs().gone, 1);

        s.note_there(drive.clone(), There::NoFolder);
        assert_eq!(backup::overview(&s.facts()).status.state, State::FolderGone);
        assert!(s.songs().rows.is_empty() && s.lost(7).is_none() && matches!(s.kept, Some((_, Err(_)))));
        s.note_there(drive, There::Here);
        let status = backup::overview(&s.facts()).status;
        assert_eq!((status.state, status.head.as_str()), (State::Looking, "/backup is there again"));
        // Another drive: nothing of this one is about it.
        s.settings.drive = Some(PathBuf::from("/other"));
        assert!(!s.facts().was_gone);
    }

    /// FIXES2#0: with every folder off nothing goes, but there's still a list of the songs the backup has.
    #[test]
    fn the_songs_on_the_backup_are_listed_with_every_folder_off() {
        let mut s = Section::default();
        s.settings.drive = Some(PathBuf::from("/backup"));
        assert!(matches!(s.plan(), PlanState::Waiting));
        s.take_plan(Arc::default(), 0);
        assert!(matches!(s.plan(), PlanState::Ready(_)));
        assert_eq!(backup::overview(&s.facts()).status.state, State::NoFolders);
    }
}
