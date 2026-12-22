//! Fills the Backup page from `mo_app::backup` and answers its buttons. Everything slow (walking the folders,
//! reading the library, the backup itself, reading and removing older versions) runs on low-priority threads (rule
//! 21); the window only ever shows what they send back (rule 12). Working out what goes is redone after every change,
//! newest ask first, with what was worked out before still shown until then; then what of it is new, and the files the
//! backup keeps that are gone from your folders (not while a backup runs: it's writing what's looked at). A run works
//! out what goes for itself and hands that to the page, so it's never done twice at once. The drive's older versions
//! are read again when the drive changes and after a run that kept some, or a removal.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::Local;
use mo_app::activity::Feed;
use mo_app::background::{self, Newest};
use mo_app::backup::{
    self, BackedUp, DriveRoom, Facts, News, PageLines, PlanState, Prepared, Progress, Ran, Settings, SongList,
    SongOrder, SongView, State, level_at, library_folders, page_lines, song_list, turn_to_work_out,
};
use mo_app::backup_gone::{self, Warning};
use mo_app::backup_older::{self, KeptState};
use mo_app::log;
use mo_app::song_room::{self, BACKUP_PRINTS};
use mo_backup::folders::Mode;
use mo_backup::gone::Holdings;
use mo_backup::older::{self, Kept, Run};
use mo_library::Library;
use mo_space::folder_move::SystemDrives;
use mo_space::prints::Prints;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{AppWindow, BackupData, BackupFolderLine, BackupSongLine, GoneLine, LeftOutLine, MenuItem};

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
    /// Whether the drive was there when it was last asked, and which.
    there: Option<(PathBuf, bool)>,
    /// What goes, as last worked out; `old` once a change has made it out of date (it's still shown until the next
    /// one is there, BK-13).
    prepared: Option<Arc<Prepared>>,
    old: bool,
    /// When it was worked out.
    planned: Option<Instant>,
    /// What of `prepared` is new, and the drive that was asked.
    news: Option<(PathBuf, Arc<News>)>,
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
    /// Counts the reads of the older versions, so one for a drive picked before is dropped.
    older_asked: u64,
    /// Stops the read of the older versions when a newer one is asked for.
    older_stop: Arc<AtomicBool>,
    /// The question asked before older versions go: the drive, and exactly what goes on a yes.
    older_ask: Option<(PathBuf, backup_older::Ask)>,
    /// What the last removal did.
    older_done: String,
    /// The removal of older versions running now: what stops it.
    removing: Option<Arc<AtomicBool>>,
    /// The files the backup keeps that are gone from your folders, and the drive they were looked for on.
    gone: Option<(PathBuf, Warning)>,
    /// Where Show on the backup reports a file it couldn't show.
    feed: Feed,
    /// What the song list shows (its search, the Unticked chip, its order), and the song each line's tick is about, in
    /// its order: none for one that always goes ([`SongList::ticks`]).
    song_view: SongView,
    song_ids: Vec<Option<u64>>,
    /// A choice changed while a backup ran: it was stopped, and starts again with the change once it has stopped (the
    /// whole-app review of 19 Dec, BK-3: a folder turned off during a run went on being copied).
    again: bool,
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
}

/// How old what's shown may be before it's worked out again as the page is opened.
const PLAN_KEEPS: Duration = Duration::from_secs(10 * 60);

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

/// A run's end, handed from its thread: what it did and the drive it went to. The window's thread takes it; as the
/// app closes, [`finish_up`] does.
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
    });
    let weak = app.as_weak();
    // What the backup holds as last read, so each look only reads again what changed on the drive.
    let mut holdings = Holdings::default();
    // The fingerprints of the songs' saves (`PRINTS`): after a plan that broke they're forgotten, in case what was
    // kept is why.
    let planner = Newest::start("Backup plan", move |Job { asked, settings, library, stop, plan }: Job| {
        let Some(drive) = settings.drive.clone() else { return };
        let there = drive.is_dir();
        let room = mo_space::app_files::drive_space(&drive)
            .filter(|_| there)
            .map(|r| (drive.clone(), DriveRoom { free: r.free, total: r.total }));
        let store = mo_app::paths::data_dir().join(BACKUP_PRINTS);
        let mut broke = false;
        let only_look = plan.is_some();
        // Nothing to walk yet: only the drive's room is wanted.
        let result = plan.map(Ok).or_else(|| {
            settings.any_on().then(|| {
                // A plan that breaks says so on the page, instead of "Working out what goes…" for good; so does one whose
                // store of prints breaks as it's opened.
                let planned = background::guarded(|| {
                    let prints = prints();
                    background::on_bulk_pool(|| {
                        // Its turn only once it runs: the pool can be busy for minutes with a scan, and a backup you
                        // ask for meanwhile would wait for that too (ZA#8).
                        let _turn = turn_to_work_out(&stop).ok_or("Stopped")?;
                        let lib = Library::open_read_only(&library).map_err(|e| e.to_string())?;
                        backup::prepare(&lib, &settings, Some(&prints), &stop).map(Arc::new)
                    })
                });
                broke = planned.is_err();
                planned.and_then(|plan| plan)
            })
        });
        if broke {
            // Let go of the store first, so it can be removed; not while a run still reads it (the next plan that
            // breaks tries again).
            let kept = PRINTS.lock().unwrap_or_else(PoisonError::into_inner).take();
            if kept.is_none_or(|p| Arc::strong_count(&p) == 1) {
                mo_space::prints::forget(&store);
            }
        }
        let ready = match &result {
            Some(Ok(p)) => Some(Arc::clone(p)),
            _ => None,
        };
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
                s.room = room;
                s.there = Some((on, there));
                match result {
                    Some(Ok(p)) if !only_look => s.take_plan(p),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        s.drop_plan();
                        s.failed = Some(e);
                    }
                    None => s.drop_plan(),
                }
                s.prepared.is_some()
            });
            // No plan, so no look for gone files: the strip from before goes.
            if !planned {
                put_gone(&plan_weak, None);
            }
            show(&plan_weak);
        });
        // Then what's new, and the files the backup keeps that are gone from the folders just walked: slower (the
        // backup's record and every song zip are read), so the plan is shown first. Not while a backup is writing them:
        // the look asked for after it does.
        let Some(prepared) = ready.filter(|_| there) else { return };
        if drive_busy.load(Ordering::Relaxed) {
            return;
        }
        match background::on_bulk_pool(|| backup::look(&prepared, &settings, &mut holdings, &SystemDrives, &stop)) {
            Ok(news) => {
                let (weak, on) = (weak.clone(), drive.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    if SECTION.with(|s| s.borrow().asked == asked) {
                        take_news(&on, Arc::new(news));
                        show(&weak);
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
                    }
                });
            }
        }
        let found = background::on_bulk_pool(|| backup_gone::find(&prepared, &settings, &drive, &mut holdings, &stop));
        let warning = match found {
            Ok(gone) => backup_gone::warning(&gone),
            // A newer plan is on its way, and looks again.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return,
            Err(e) => {
                log::warning("Backup", &format!("Couldn't look for the files gone from your folders: {e}"));
                return;
            }
        };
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
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            SECTION.with(|s| {
                let mut s = s.borrow_mut();
                if s.older_asked != asked {
                    return;
                }
                if let Some(room) = room {
                    s.room = Some((drive.clone(), room));
                }
                s.kept = Some((drive, read.map(Arc::new).map_err(|e| kept_error(&e))));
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

    let data = app.global::<BackupData>();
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
    // The song list: a tick is kept and shown at once; what goes isn't worked out again (the plan knows whose each
    // file is).
    let weak = app.as_weak();
    data.on_song_ticked(move |row| {
        // A backup running starts again with the change.
        let id = SECTION.with(|s| {
            let s = s.borrow();
            usize::try_from(row).ok().and_then(|i| s.song_ids.get(i).copied().flatten())
        });
        if let Some(id) = id {
            keep(|s| {
                let on = s.song_on(id);
                s.set_songs([id], !on);
            });
            run_again(&weak);
            show(&weak);
        }
    });
    let weak = app.as_weak();
    data.on_songs_all(move |on| {
        let ids: Vec<u64> = SECTION.with(|s| s.borrow().song_ids.iter().copied().flatten().collect());
        if !ids.is_empty() {
            keep(|s| s.set_songs(ids, on));
            run_again(&weak);
            show(&weak);
        }
    });
    let weak = app.as_weak();
    data.on_songs_searched(move |text| {
        SECTION.with(|s| s.borrow_mut().song_view.search = text.to_string());
        show_song_list(&weak);
    });
    let weak = app.as_weak();
    data.on_songs_only_off_toggled(move || {
        SECTION.with(|s| {
            let view = &mut s.borrow_mut().song_view;
            view.only_off = !view.only_off;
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
    data.on_mode_picked(move |row, m| {
        let mode = match m {
            0 => Mode::Whole,
            2 => Mode::Off,
            _ => Mode::Slimmed,
        };
        change(&weak, |s| s.set_mode(usize::try_from(row).unwrap_or(usize::MAX), mode));
    });
    let weak = app.as_weak();
    data.on_remove_folder(move |row| change(&weak, |s| s.remove_folder(usize::try_from(row).unwrap_or(usize::MAX))));
    let weak = app.as_weak();
    data.on_add_folder(move || {
        let weak = weak.clone();
        pick_folder("Pick a folder to back up", move |path| {
            add_folders(&weak, true, move || Ok(vec![path]));
        });
    });
    let weak = app.as_weak();
    data.on_pick_drive(move || {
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
    });
    let weak = app.as_weak();
    data.on_add_library_folders(move || {
        let library = SECTION.with(|s| s.borrow().library.clone());
        add_folders(&weak, false, move || {
            Library::open_read_only(&library).and_then(|lib| library_folders(&lib)).map_err(|e| e.to_string())
        });
    });
    let weak = app.as_weak();
    data.on_run(move || start_run(&weak));
    data.on_stop(|| {
        SECTION.with(|s| {
            let mut s = s.borrow_mut();
            s.again = false;
            for stop in [&s.running, &s.removing].into_iter().flatten() {
                stop.store(true, Ordering::Relaxed);
            }
        });
    });
    let weak = app.as_weak();
    data.on_older_picked(move |id| {
        let now = Local::now().naive_local();
        SECTION.with(|s| {
            let mut s = s.borrow_mut();
            if s.running.is_some() || s.removing.is_some() {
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
        show(&weak);
    });
    let weak = app.as_weak();
    data.on_older_cancel(move || {
        SECTION.with(|s| s.borrow_mut().older_ask = None);
        show(&weak);
    });
    let weak = app.as_weak();
    data.on_older_remove(move || start_removal(&weak));
    data.on_gone_show(|i| {
        let found = SECTION.with(|s| {
            let s = s.borrow();
            let line = usize::try_from(i).ok().and_then(|i| s.gone.as_ref()?.1.lines.get(i).cloned());
            line.map(|l| (l.show, s.feed.clone()))
        });
        if let Some((path, feed)) = found {
            let folder = path.parent().map(|f| f.display().to_string()).unwrap_or_default();
            crate::files::reveal(&feed, &path.display().to_string(), &folder);
        }
    });
    show(&app.as_weak());
    // The app opened on the page. It may have been shown already, before the settings were read and the planner
    // started (when nothing could be worked out): worked out now, for the settings as read.
    let already = SECTION.with(|s| s.borrow().shown);
    if already {
        replan();
        reread_older();
    } else if app.get_place() == mo_app::places::Place::Backup.index() as i32 {
        shown();
    }
}

/// Runs one of the page's own actions, from its key or Ctrl+K (the whole-app review of 6 Nov, X3-21), as its buttons
/// do: Back up now once what goes is worked out and nothing runs, Stop while something does. Whether it did anything,
/// so an unused key goes on.
pub fn run_action(app: &AppWindow, id: &str) -> bool {
    let data = app.global::<BackupData>();
    let idle = data.get_busy().is_empty();
    match id {
        "backup.now" if idle && data.get_can_run() => data.invoke_run(),
        "backup.stop" if !idle => data.invoke_stop(),
        _ => return false,
    }
    true
}

/// The page is on show: the first time, its folders are walked to work out what goes, and the drive's older versions
/// are read. They're read again each time it's shown after a read that failed (the drive may be plugged in now), and
/// so is what goes, when that was a while ago (you've saved songs since). The drive is looked at again when it wasn't
/// there, couldn't be read or had too little room: you may have done something about it.
pub fn shown() {
    let (first, failed, old, again) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let first = !std::mem::replace(&mut s.shown, true);
        let idle = s.running.is_none();
        let old = idle && (s.failed.is_some() || s.planned.is_some_and(|t| t.elapsed() > PLAN_KEEPS));
        let again = idle
            && matches!(backup::overview(&s.facts()).status.state, State::NotThere | State::CantLook | State::NoRoom);
        (first, matches!(s.kept, Some((_, Err(_)))), old, again)
    });
    if first || old {
        replan();
    } else if again {
        look_again();
    }
    if first || failed {
        reread_older();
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

/// Why the older versions couldn't be read, as the card says it.
fn kept_error(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "The backup drive isn't plugged in, so its older versions can't be seen.".to_owned()
    } else {
        format!("Couldn't read the older versions on the backup drive: {e}")
    }
}

/// Opens the system's folder picker without holding up the window, and hands on the folder picked.
pub(crate) fn pick_folder(title: &'static str, then: impl FnOnce(PathBuf) + 'static) {
    let asked = slint::spawn_local(async move {
        if let Some(folder) = rfd::AsyncFileDialog::new().set_title(title).pick_folder().await {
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
        set_busy(weak, "Starting again with your change…", 0.0);
    }
    stopping
}

/// Asks the planner to work out what goes for the settings as they are now. What it was before is shown until then.
fn replan() {
    ask_planner(false);
}

/// Asks the planner to look at the backup drive again: whether it's there, its room, what's new and what's gone. What
/// goes is still right (or, when it isn't, is worked out again first).
fn look_again() {
    ask_planner(true);
}

fn ask_planner(only_look: bool) {
    let job = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        s.asked += 1;
        s.failed = None;
        s.look_failed = None;
        // The plan being worked out now is for older choices: it stops.
        s.plan_stop.store(true, Ordering::Relaxed);
        s.plan_stop = Arc::new(AtomicBool::new(false));
        let plan = s.prepared.clone().filter(|_| only_look && !s.old);
        s.old |= plan.is_none();
        s.settings.drive.is_some().then(|| Job {
            asked: s.asked,
            settings: s.settings.clone(),
            library: s.library.clone(),
            stop: s.plan_stop.clone(),
            plan,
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
    /// Shows a plan just worked out. The one before is let go off the window's thread (BK-20).
    fn take_plan(&mut self, plan: Arc<Prepared>) {
        self.drop_plan();
        self.prepared = Some(plan);
        self.planned = Some(Instant::now());
    }

    fn drop_plan(&mut self) {
        background::free_later((self.prepared.take(), self.news.take()));
        self.old = false;
        self.planned = None;
        self.failed = None;
        self.look_failed = None;
    }

    /// What goes, as the page shows it now.
    fn plan(&self) -> PlanState<'_> {
        match (&self.prepared, &self.failed) {
            _ if self.settings.drive.is_none() || !self.settings.any_on() => PlanState::Waiting,
            (_, Some(why)) => PlanState::Failed(why),
            (Some(p), None) if self.old => PlanState::Old(p),
            (Some(p), None) => PlanState::Ready(p),
            (None, None) => PlanState::Working,
        }
    }

    /// Of what's kept about a drive, only that of the one picked now.
    fn here<'a, T>(&self, kept: &'a Option<(PathBuf, T)>) -> Option<&'a T> {
        kept.as_ref().filter(|(d, _)| Some(d) == self.settings.drive.as_ref()).map(|(_, t)| t)
    }

    /// Everything the page's words are made from.
    fn facts(&self) -> Facts<'_> {
        Facts {
            settings: &self.settings,
            there: self.here(&self.there).copied(),
            room: self.here(&self.room).copied(),
            plan: self.plan(),
            // Looked up for the other format, it isn't what a run would copy now.
            news: self.here(&self.news).map(|n| &**n).filter(|n| n.format == self.settings.format),
            look_failed: self.here(&self.look_failed).map(String::as_str),
            running: self.progress.as_ref().filter(|_| self.running.is_some()),
            now: Local::now().naive_local(),
        }
    }
}

/// Keeps what's new of the plan shown, looked up on this drive, and how much that holds for when it isn't plugged in.
fn take_news(drive: &Path, news: Arc<News>) {
    let holds = news.known().then_some(news.holds);
    let changed = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        background::free_later(s.news.replace((drive.to_path_buf(), news)));
        s.look_failed = None;
        holds.is_some_and(|bytes| s.settings.note_held(drive, bytes))
    });
    if changed {
        keep(|_| {});
    }
}

/// Whether a run can start: a drive, a folder that's on, and no removal of older versions going.
fn can_run(s: &Section) -> bool {
    s.settings.drive.is_some() && s.settings.any_on() && s.removing.is_none()
}

fn start_run(weak: &Weak<AppWindow>) {
    let Some((library, settings, stop, asked)) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        // Not while older versions are being removed: one job on the drive at a time.
        if s.running.is_some() || !can_run(&s) {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        s.running = Some(stop.clone());
        s.progress = Some(Progress::Looking);
        // The run changes the drive: a question about its older versions would be out of date, and a look for gone
        // files still going stops.
        s.older_ask = None;
        s.drive_busy.store(true, Ordering::Relaxed);
        // So does a plan being worked out: the run makes its own and hands it to the page (RA#0, ZW#1). What the
        // planner still sends is out of date.
        s.plan_stop.store(true, Ordering::Relaxed);
        s.asked += 1;
        s.failed = None;
        Some((s.library.clone(), s.settings.clone(), stop, s.asked))
    }) else {
        return;
    };
    // The run looks through the folders and songs first, so what has changed since the page's plan was made (a new
    // save, a new song, a folder turned off) goes as it is now (the whole-app review of 19 Dec, BK-2).
    set_busy(weak, &Progress::Looking.line(), 0.0);
    // The question about older versions goes from the page at once.
    show(weak);
    let run_weak = weak.clone();
    let started = background::spawn("Backup", move || {
        let weak = run_weak;
        let progress_weak = weak.clone();
        let drive = settings.drive.clone().unwrap_or_default();
        let progress = move |p: Progress| {
            let weak = progress_weak.clone();
            let drive = drive.clone();
            let _ = slint::invoke_from_event_loop(move || {
                // Stopped to start again with a change: the page says so until it does.
                if SECTION.with(|s| s.borrow().again) {
                    return;
                }
                set_busy(&weak, &p.line(), p.done());
                let looked = match &p {
                    // Of the run's own plan, which the page has by now.
                    Progress::Looked(news) if SECTION.with(|s| s.borrow().asked == asked && !s.borrow().old) => {
                        take_news(&drive, Arc::clone(news));
                        true
                    }
                    _ => false,
                };
                SECTION.with(|s| s.borrow_mut().progress = Some(p));
                if looked {
                    show(&weak);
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
                                s.take_plan(plan)
                            } else {
                                background::free_later(plan)
                            }
                            right
                        });
                        if shown {
                            show(&weak);
                        }
                    });
                    background::on_copy_pool(|| backup::run(&prepared, &settings, &stop, &progress))
                }
                Err(why) => backup::Ran::not_looked(Local::now().naive_local(), &why),
            }
        }))
        .unwrap_or_else(|_| backup::Ran::broke(Local::now().naive_local()));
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
            let reread = ended(ran, drive, again);
            set_busy(&weak, "", 0.0);
            if reread {
                reread_older();
            }
            // A choice changed while it ran: it goes again, with the change. It works out what goes and what's new
            // itself: the planner doing so too was the same work twice at once (RA#0).
            if again {
                start_run(&weak);
            } else {
                // The drive's room and what's new have changed.
                look_again();
            }
            show(&weak);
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
        set_busy(weak, "", 0.0);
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
        // The drive the run went to, which may not be the one picked now.
        let songs = match &drive {
            Some(d) if !ran.went.is_empty() => {
                s.backed.add(d, &ran.went, last.when);
                Some((s.backed_file.clone(), s.backed.to_text()))
            }
            _ => None,
        };
        // A run stopped only to start again with a change isn't the last backup: the one it starts is.
        if let Some(d) = drive.as_deref().filter(|_| ran.finished || !again) {
            s.settings.note_run(d, &ran);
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
    let Some((drive, ask, stop)) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        if s.running.is_some() || s.removing.is_some() {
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
        Some((drive, ask, stop))
    }) else {
        show(weak);
        return;
    };
    let total: usize = ask.runs().iter().map(|r| r.versions.len()).sum();
    set_busy(weak, &backup_older::removing_line(0, total), 0.0);
    show(weak);
    let run_weak = weak.clone();
    let started = background::spawn("Backup remove older versions", move || {
        let weak = run_weak;
        let progress_weak = weak.clone();
        // The window hears each hundredth of the way, not every file.
        let heard = Cell::new(usize::MAX);
        let progress = move |done: usize, of: usize| {
            let step = done.saturating_mul(100) / of.max(1);
            if heard.replace(step) != step {
                let weak = progress_weak.clone();
                let part = done as f32 / of.max(1) as f32;
                let _ = slint::invoke_from_event_loop(move || {
                    set_busy(&weak, &backup_older::removing_line(done, of), part);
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
            Err(_) => "The backup drive isn't there, so nothing was removed".to_owned(),
        };
        log::info("Backup", &format!("Older versions on {}: {line}", drive.display()));
        let _ = slint::invoke_from_event_loop(move || {
            SECTION.with(|s| {
                let mut s = s.borrow_mut();
                s.removing = None;
                s.older_done = line;
                // The listing from before is out of date: the card says it's looking until the new one is read, so
                // nothing in it can be asked about again.
                s.kept = None;
            });
            set_busy(&weak, "", 0.0);
            reread_older();
            show(&weak);
        });
    });
    if let Err(e) = started {
        log::error("Backup", &format!("Couldn't start removing older versions: {e}"));
        SECTION.with(|s| s.borrow_mut().removing = None);
        set_busy(weak, "", 0.0);
        show(weak);
    }
}

fn set_busy(weak: &Weak<AppWindow>, text: &str, done: f32) {
    if let Some(app) = weak.upgrade() {
        let data = app.global::<BackupData>();
        data.set_busy(SharedString::from(text));
        data.set_done(done);
    }
}

/// Puts the words on the page.
fn show(weak: &Weak<AppWindow>) {
    let Some(app) = weak.upgrade() else { return };
    let now = Local::now().naive_local();
    let (lines, older, songs, view, why_not): (PageLines, OlderCard, SongList, SongView, String) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let facts = s.facts();
        let songs = song_list(&s.settings, facts.plan, facts.news, &s.song_view, now);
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
        };
        let mut lines = page_lines(&s.settings, facts.room, facts.plan, now);
        let status = backup::overview(&facts).status;
        lines.last_line = match (facts.running, s.settings.drive.is_some()) {
            // The run says so itself, above.
            (Some(_), _) | (None, false) => lines.last_line,
            (None, true) if status.trouble.is_empty() => format!("{} · {}", status.head, status.line),
            (None, true) => format!("{} · {}\n{}", status.head, status.line, status.trouble),
        };
        s.song_ids = songs.ticks();
        (lines, older, songs, s.song_view.clone(), status.why_not)
    });
    show_lines(&app, lines);
    app.global::<BackupData>().set_can_run(why_not.is_empty());
    app.global::<BackupData>().set_run_why(why_not.into());
    show_older(&app, older);
    show_songs(&app, &songs, &view);
    // The song panel's "Backed up" line follows the drive and the last run.
    crate::songs::backup_changed(&app);
}

/// Puts only the song list on the page, for what changes nothing else (the search, the Unticked chip, the order):
/// the rest of the page isn't worked out again for each letter typed.
fn show_song_list(weak: &Weak<AppWindow>) {
    let Some(app) = weak.upgrade() else { return };
    let now = Local::now().naive_local();
    let (songs, view) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let facts = s.facts();
        let songs = song_list(&s.settings, facts.plan, facts.news, &s.song_view, now);
        s.song_ids = songs.ticks();
        (songs, s.song_view.clone())
    });
    show_songs(&app, &songs, &view);
}

/// What the Older versions card shows: its words, the question being asked (or none) and the last removal's line.
pub struct OlderCard {
    pub lines: backup_older::Lines,
    pub ask: String,
    pub done: String,
}

/// Puts the Older versions card's words on the page.
pub fn show_older(app: &AppWindow, card: OlderCard) {
    let data = app.global::<BackupData>();
    data.set_older_size(card.lines.size.into());
    data.set_older_count(card.lines.count.into());
    data.set_older_note(card.lines.note.into());
    let choices: Vec<MenuItem> = card
        .lines
        .choices
        .into_iter()
        .map(|c| MenuItem { what: c.what.into(), key: SharedString::new(), id: c.id.into(), enabled: c.enabled })
        .collect();
    data.set_older_choices(ModelRc::new(VecModel::from(choices)));
    data.set_older_ask(card.ask.into());
    data.set_older_done(card.done.into());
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

/// Puts the warning about files gone from your folders on the page (an empty one hides the strip).
pub fn show_gone(app: &AppWindow, warning: &Warning) {
    let data = app.global::<BackupData>();
    data.set_gone_line(warning.line.as_str().into());
    data.set_gone_quiet(warning.quiet);
    data.set_gone_note(warning.note.as_str().into());
    let lines: Vec<GoneLine> =
        warning.lines.iter().map(|l| GoneLine { was: l.was.as_str().into(), note: l.note.as_str().into() }).collect();
    data.set_gone(ModelRc::new(VecModel::from(lines)));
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
        s.backed.song_line(s.settings.drive.as_deref(), id, newest, Local::now().naive_local())
    })
}

/// The song list's songs as last put on the page, by id, and the lines it shows them with.
type SongLines = (Vec<u64>, std::rc::Rc<VecModel<BackupSongLine>>);

thread_local! {
    /// The song list's lines as last put on the page: a tick changes only its own line, so the list keeps its place.
    static SONG_LINES: RefCell<Option<SongLines>> = const { RefCell::new(None) };
}

/// Puts the song list on the page. The same songs in the same order as before are changed line by line (a tick, a
/// size), so the list stays where it was scrolled to; any other list is put in whole.
pub fn show_songs(app: &AppWindow, list: &SongList, view: &SongView) {
    use slint::Model;
    let data = app.global::<BackupData>();
    data.set_songs_only_off(view.only_off);
    data.set_songs_sort(view.order.column().into());
    data.set_songs_reversed(view.reversed);
    data.set_songs_line(list.line.as_str().into());
    data.set_songs_all_on(list.all_on);
    data.set_songs_some_on(list.some_on);
    let line = |r: &backup::SongRow| BackupSongLine {
        title: r.title.as_str().into(),
        saved: r.saved.as_str().into(),
        size: r.size.as_str().into(),
        on: r.on,
        always: r.always,
    };
    let ids: Vec<u64> = list.rows.iter().map(|r| r.id).collect();
    let reused = SONG_LINES.with(|kept| {
        let kept = kept.borrow();
        let Some((was, model)) = kept.as_ref().filter(|(was, _)| *was == ids) else { return false };
        debug_assert_eq!(was.len(), model.row_count());
        for (i, r) in list.rows.iter().enumerate() {
            let new = line(r);
            if model.row_data(i).as_ref() != Some(&new) {
                model.set_row_data(i, new);
            }
        }
        true
    });
    if !reused {
        let model = std::rc::Rc::new(VecModel::from(list.rows.iter().map(line).collect::<Vec<_>>()));
        data.set_songs(ModelRc::from(model.clone()));
        SONG_LINES.with(|kept| *kept.borrow_mut() = Some((ids, model)));
    }
}

/// Puts a set of words on the page.
pub fn show_lines(app: &AppWindow, lines: PageLines) {
    let data = app.global::<BackupData>();
    data.set_drive(lines.drive.into());
    data.set_drive_fill(lines.drive_fill);
    data.set_drive_state(lines.drive_state);
    data.set_drive_line(lines.drive_line.into());
    data.set_last_line(lines.last_line.into());
    data.set_level(lines.level as i32);
    data.set_level_note(lines.level_note.into());
    data.set_format(lines.format as i32);
    data.set_format_note(lines.format_note.into());
    let folders: Vec<BackupFolderLine> = lines
        .folders
        .into_iter()
        .map(|f| BackupFolderLine { path: f.path.into(), size: f.size.into(), mode: f.mode as i32 })
        .collect();
    data.set_folders(ModelRc::new(VecModel::from(folders)));
    data.set_goes(lines.goes.into());
    data.set_of_all(lines.of_all.into());
    data.set_goes_part(lines.goes_part);
    data.set_updating(lines.updating);
    let left: Vec<LeftOutLine> = lines
        .left_out
        .into_iter()
        .map(|(why, note, size)| LeftOutLine { why: why.into(), note: note.into(), size: size.into() })
        .collect();
    data.set_left_out(ModelRc::new(VecModel::from(left)));
    data.set_plan_note(lines.plan_note.into());
}

/// Made-up words for the screenshots: a drive, five folders (one unplugged) and a worked-out plan, with two of its
/// songs unticked.
pub fn sample_lines() -> PageLines {
    let (settings, prepared) = sample();
    let room = Some(DriveRoom { free: 1100 * GB, total: 1862 * GB });
    page_lines(&settings, room, PlanState::Ready(&prepared), Local::now().naive_local())
}

/// The made-up plan's song list, as it first shows.
pub fn sample_songs() -> SongList {
    let (settings, prepared) = sample();
    song_list(&settings, PlanState::Ready(&prepared), None, &SongView::default(), Local::now().naive_local())
}

const GB: u64 = 1 << 30;

fn sample() -> (Settings, Prepared) {
    use mo_app::backup::{LastRun, Owned, SongPick};
    use mo_backup::folders::Folder;
    use mo_backup::plan::{LeftOut, Plan, Skipped};
    use mo_space::size::FileEntry;
    let now = Local::now().naive_local();
    let folder = |p: &str, mode| Folder { path: PathBuf::from(p), mode };
    let settings = Settings {
        drive: Some(PathBuf::from(r"E:\Music Backup")),
        folders: vec![
            folder(r"I:\FL Studio Data\Projects", Mode::Slimmed),
            folder(r"I:\Samples", Mode::Slimmed),
            folder(r"K:\Bitwig Studio\Projects", Mode::Slimmed),
            folder(r"K:\Bitwig Studio\Library", Mode::Whole),
            folder(r"F:\Old Projects 2019", Mode::Slimmed),
        ],
        last_run: Some(LastRun {
            when: now - chrono::Duration::days(1),
            ok: true,
            line: "3,881 checked · 12 new or changed".to_owned(),
        }),
        // "Test Loop 3" and "Untitled 14" unticked.
        skip_songs: [4, 9].into_iter().collect(),
        ..Settings::default()
    };
    let file = |size| FileEntry { path: PathBuf::from("x"), size, modified: now };
    let skipped = |size, why| Skipped { file: file(size), why };
    let songs = [
        ("Night Drive", 2, 1_900),
        ("Garage Project", 9, 6_400),
        ("Neon Remix 40", 30, 10_500),
        ("Test Loop 3", 70, 41_000),
        ("Jazzy Garage 14", 120, 12_300),
        ("Sunday Keys", 200, 820),
        ("Dub Sketch", 260, 3_100),
        ("Late Bus", 400, 2_250),
        ("Untitled 14", 700, 19_800),
        ("Rain on Glass", 900, 5_600),
    ];
    let mut copy = vec![file(512 * GB)];
    let mut picks = Vec::new();
    let mut owned = Vec::new();
    for (i, (title, days, kb)) in songs.into_iter().enumerate() {
        let id = i as u64 + 1;
        let bytes = kb << 10;
        copy.push(file(bytes));
        owned.push(Owned { songs: vec![id], files: vec![copy.len() - 1], bytes });
        picks.push(SongPick {
            id,
            title: title.to_owned(),
            newest: Some(now - chrono::Duration::days(days)),
            newest_at: Some(copy.len() - 1),
            bytes,
            always: false,
        });
    }
    picks.sort_by(|a, b| a.title.cmp(&b.title));
    let prepared = Prepared {
        plan: Plan {
            copy,
            left_out: vec![
                skipped(214 * GB, LeftOut::UnusedSound),
                skipped(31 * GB, LeftOut::MidSittingSave),
                skipped(13 * GB, LeftOut::OldAutosave),
                skipped(6 * GB, LeftOut::Cache),
            ],
        },
        all_bytes: 781 * GB,
        folder_bytes: vec![Some(184 * GB), Some(412 * GB), Some(96 * GB), Some(58 * GB), None],
        made_for: (settings.folders.clone(), settings.level),
        picks,
        owned,
        ..Prepared::default()
    };
    (settings, prepared)
}

/// Made-up older versions for the screenshots: 38 backups' worth over the past year, and (with `asking`) the question
/// asked before the ones more than 6 months old go.
pub fn sample_older(asking: bool) -> OlderCard {
    use mo_backup::older::Version;
    let now = Local::now().naive_local();
    let runs: Vec<Run> = (0..38u32)
        .rev()
        .map(|i| {
            let when = now - chrono::Duration::days(i64::from(10 * i + 1));
            let versions = (0..20 + i)
                .map(|n| Version { path: PathBuf::from(format!("x{n}")), size: 700_000, modified: None, shared: None })
                .collect();
            Run { stamp: older::stamp(when), when, versions }
        })
        .collect();
    let kept = Arc::new(Kept { runs, others: 0 });
    let ask = if asking { backup_older::ask(&kept, "older-6", now).map(|a| a.question) } else { None };
    OlderCard {
        lines: backup_older::lines(true, KeptState::Ready(&kept), now),
        ask: ask.unwrap_or_default(),
        done: String::new(),
    }
}

/// Made-up files gone from your folders for the screenshots: three of yours (one kept in a song zip too) and two
/// autosaves FL Studio cleared away.
pub fn sample_gone() -> Warning {
    use mo_backup::gone::{Gone, Kept};
    let now = Local::now();
    let saved = |days: i64| i128::from((now - chrono::Duration::days(days)).timestamp()) * 1_000_000_000;
    let on_backup = |path: &str| PathBuf::from(format!(r"E:\Music Backup\{}", path.replacen(":", "", 1)));
    let gone = |was: &str, size: u64, days: i64, zip: Option<&str>| {
        let mut kept = vec![Kept::Copy(on_backup(was))];
        kept.extend(zip.map(|z| Kept::InZip(PathBuf::from(format!(r"E:\Music Backup\Songs\{z}")))));
        Gone { was: PathBuf::from(was), size, time: saved(days), kept }
    };
    backup_gone::warning(&[
        gone(r"I:\FL Studio Data\Projects\Night Drive\Night Drive_3.flp", 412_000, 40, Some("Night Drive.zip")),
        gone(r"I:\Samples\Drums\Kicks\Kick Deep 04.wav", 1_180_000, 120, None),
        gone(r"I:\Samples\Vocals\Chop Ah.wav", 2_640_000, 200, None),
        gone(
            r"I:\FL Studio Data\Projects\Night Drive\Backup\Night Drive (overwritten at 2213h05).flp",
            400_000,
            3,
            None,
        ),
        gone(
            r"I:\FL Studio Data\Projects\Night Drive\Backup\Night Drive (overwritten at 2240h11).flp",
            401_000,
            3,
            None,
        ),
    ])
}
