//! The picked song's card: every save of it on the backup, where the one picked would go, and getting it back into a
//! new folder. The drive is read, and the copying done, on low-priority threads; one job at a time uses the drive, so
//! not while a backup runs or older versions go.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::Local;
use mo_app::background::{self, Newest};
use mo_app::backup::{self, Lost, OnBackup, SaveLine, bytes_of, new_folder, saves_on_backup};
use mo_app::{backup_older, log};
use mo_backup::older::Kept;
use mo_library::Library;
use mo_space::folder_move::SystemDrives;
use slint::{ComponentHandle, ModelRc, Weak};

use super::show::with_slash;
use super::{SECTION, Section, holdings, pick_folder_from};
use crate::{AppWindow, BackupData, BackupSave, BackupSongCard};

/// What the card knows, on the window's thread: a part of the page's.
#[derive(Default)]
pub(super) struct Card {
    /// Counts the reads of a song's saves, so one for a song picked before is dropped.
    asked: u64,
    looking: bool,
    /// What's on the backup may have changed since `on` was read (a run or a removal ended): its saves may not be where
    /// it says any more, so none is got back until they're read again.
    out_of_date: bool,
    stop: Arc<AtomicBool>,
    /// What the song list knew of the picked song as it was picked, when it isn't in your folders.
    lost: Option<Lost>,
    /// The picked song's saves on the backup, or why they can't be told. `None` until they're read.
    on: Option<Result<Arc<OnBackup>, String>>,
    /// The save picked, by its place.
    save: usize,
    /// The folder you picked for it.
    to: Option<PathBuf>,
    /// Where the picked save goes: the folder, and the new folder in it. `None` until it's looked for; none in it when
    /// not even its drive is there.
    place: Option<Option<(PathBuf, PathBuf)>>,
    place_asked: u64,
    getting: Option<Getting>,
    got: Option<Got>,
}

/// A song being got back.
struct Getting {
    song: u64,
    title: String,
    stop: Arc<AtomicBool>,
    done: u64,
    of: u64,
}

/// What came of the last one.
struct Got {
    song: u64,
    line: String,
    /// The save, and the new folder it's in; none when it didn't come back.
    at: Option<(PathBuf, PathBuf)>,
}

/// A read of a song's saves on the backup.
struct Ask {
    asked: u64,
    song: u64,
    lost: Option<Lost>,
    drive: PathBuf,
    library: PathBuf,
    /// The older versions, when they're known: they're read otherwise.
    older: Option<Arc<Kept>>,
    stop: Arc<AtomicBool>,
}

/// Where a save would go.
struct AskPlace {
    asked: u64,
    on: Arc<OnBackup>,
    save: usize,
    to: Option<PathBuf>,
}

thread_local! {
    static READER: RefCell<Option<Newest<Ask>>> = const { RefCell::new(None) };
    static PLACES: RefCell<Option<Newest<AskPlace>>> = const { RefCell::new(None) };
}

/// Whether a song is being got back, for the app closing.
static GETTING: Mutex<bool> = Mutex::new(false);
static GETTING_ENDED: Condvar = Condvar::new();

/// The longest the app waits, as it closes, for a song being got back to stop and take its half-made folder away.
const CLOSE_WAIT: Duration = Duration::from_secs(10);

impl Card {
    pub fn getting(&self) -> bool {
        self.getting.is_some()
    }

    /// What stops the song being got back.
    pub fn stops(&self) -> Option<&Arc<AtomicBool>> {
        self.getting.as_ref().map(|g| &g.stop)
    }

    fn found(&self) -> Option<&Arc<OnBackup>> {
        self.on.as_ref().and_then(|on| on.as_ref().ok())
    }
}

pub(super) fn connect(app: &AppWindow) {
    let weak = app.as_weak();
    let reader = Newest::start("Backup song", move |ask: Ask| {
        let Ask { asked, song, lost, drive, library, older, stop } = ask;
        let found = background::guarded(|| {
            let mut held = holdings(&stop).ok_or("Stopped")?;
            // The guard itself stays on this thread.
            let held = &mut *held;
            background::on_bulk_pool(|| {
                let library = Library::open_read_only(&library).map_err(|e| e.to_string())?;
                saves_on_backup(&library, &drive, song, lost.as_ref(), held, older.as_deref(), &stop)
            })
        })
        .and_then(|found| found);
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let current = SECTION.with(|s| {
                let card = &mut s.borrow_mut().card;
                if card.asked != asked {
                    return false;
                }
                // The same save stays picked when the list is read again.
                let was = card.found().and_then(|on| on.saves.get(card.save)).cloned();
                let found = found.map(Arc::new);
                let at = found.as_ref().ok().and_then(|on| on.saves.iter().position(|s| Some(s) == was.as_ref()));
                card.save = at.unwrap_or(0);
                card.on = Some(found);
                (card.looking, card.out_of_date) = (false, false);
                true
            });
            if let (true, Some(app)) = (current, weak.upgrade()) {
                ask_place();
                show(&app);
            }
        });
    });
    match reader {
        Ok(r) => READER.with(|slot| *slot.borrow_mut() = Some(r)),
        Err(e) => log::error("Backup", &format!("Couldn't start the reader of a song's backed up saves: {e}")),
    }
    let weak = app.as_weak();
    let places = Newest::start("Backup song place", move |AskPlace { asked, on, save, to }: AskPlace| {
        let place = on.saves.get(save).and_then(|save| {
            let folder = to.filter(|f| f.is_dir()).or_else(|| on.starts_in(save))?;
            let new = new_folder(&folder, &on.title);
            Some((folder, new))
        });
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let current = SECTION.with(|s| {
                let card = &mut s.borrow_mut().card;
                let current = card.place_asked == asked;
                if current {
                    card.place = Some(place);
                }
                current
            });
            if let (true, Some(app)) = (current, weak.upgrade()) {
                show(&app);
            }
        });
    });
    match places {
        Ok(p) => PLACES.with(|slot| *slot.borrow_mut() = Some(p)),
        Err(e) => log::error("Backup", &format!("Couldn't start looking for where a song goes: {e}")),
    }

    let data = app.global::<BackupData>();
    let weak = app.as_weak();
    data.on_save_picked(move |i| {
        let changed = SECTION.with(|s| {
            let card = &mut s.borrow_mut().card;
            let Some(i) = usize::try_from(i).ok().filter(|&i| card.found().is_some_and(|on| i < on.saves.len())) else {
                return false;
            };
            // What came of getting another one back says nothing of this one.
            card.got = None;
            std::mem::replace(&mut card.save, i) != i
        });
        if changed {
            ask_place();
        }
        if let Some(app) = weak.upgrade() {
            show(&app);
        }
    });
    let weak = app.as_weak();
    data.on_pick_place(move || {
        let (start, picked) = SECTION.with(|s| {
            let s = s.borrow();
            (s.card.place.clone().flatten().map(|(folder, _)| folder), s.picked)
        });
        let weak = weak.clone();
        pick_folder_from("Pick the folder it goes in", start, move |folder| {
            // Not when another song was picked meanwhile: it goes where that one's folder is.
            let same = SECTION.with(|s| {
                let mut s = s.borrow_mut();
                let same = s.picked == picked;
                if same {
                    s.card.to = Some(folder);
                    s.card.got = None;
                }
                same
            });
            if same {
                ask_place();
                if let Some(app) = weak.upgrade() {
                    show(&app);
                }
            }
        });
    });
    let weak = app.as_weak();
    data.on_get_back(move || get_back(&weak));
    data.on_got_shown(|| {
        let found = SECTION.with(|s| {
            let s = s.borrow();
            Some((s.card.got.as_ref()?.at.clone()?, s.feed.clone()))
        });
        if let Some(((save, folder), feed)) = found {
            crate::files::reveal(&feed, &save.display().to_string(), &folder.display().to_string());
        }
    });
}

/// Another song was picked, or none.
pub(super) fn picked(app: &AppWindow) {
    SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let lost = s.picked.and_then(|id| s.lost(id));
        let card = &mut s.card;
        (card.on, card.save, card.to, card.place, card.lost) = (None, 0, None, None, lost);
        card.out_of_date = false;
    });
    app.global::<BackupData>().set_saves_y(0.0);
    ask();
    show(app);
}

/// Another backup drive was picked: the picked song's saves are read from that one, and nothing of the one before is
/// shown or got back meanwhile (the review of 22 Dec, FIXES2#6).
pub(super) fn drive_changed(weak: &Weak<AppWindow>) {
    SECTION.with(|s| {
        let card = &mut s.borrow_mut().card;
        (card.on, card.save, card.place) = (None, 0, None);
        // A place asked for a save on the drive before isn't for this one.
        card.place_asked += 1;
    });
    ask_again(weak);
}

/// What's on the backup may have changed (a run or a removal ended): the picked song's saves are read again.
pub(super) fn ask_again(weak: &Weak<AppWindow>) {
    SECTION.with(|s| s.borrow_mut().card.out_of_date = true);
    ask();
    if let Some(app) = weak.upgrade() {
        show(&app);
    }
}

/// The backup drive was looked at: the picked song's saves are read when they couldn't be before, or not again since
/// they may have changed.
pub(super) fn ask_if_unknown(weak: &Weak<AppWindow>) {
    let unknown = SECTION.with(|s| {
        let s = s.borrow();
        s.picked.is_some() && !s.card.looking && (s.card.out_of_date || s.card.found().is_none())
    });
    if unknown {
        ask_again(weak);
    }
}

fn ask() {
    let job = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        let card = &mut s.card;
        card.asked += 1;
        card.stop.store(true, Ordering::Relaxed);
        card.stop = Arc::default();
        card.looking = false;
        let (asked, stop) = (card.asked, Arc::clone(&card.stop));
        // Not while it's being written: it's asked again when that's done.
        if s.running.is_some() || s.removing.is_some() || s.away().is_some() {
            return None;
        }
        let (song, drive) = (s.picked?, s.settings.drive.clone()?);
        // As the Older versions card has them, unless they're being read again.
        let older = match &s.kept {
            Some((d, Ok(kept))) if *d == drive && s.older_read == s.older_asked => Some(Arc::clone(kept)),
            _ => None,
        };
        s.card.looking = true;
        Some(Ask { asked, song, lost: s.card.lost.clone(), drive, library: s.library.clone(), older, stop })
    });
    if let Some(job) = job {
        READER.with(|r| {
            if let Some(r) = r.borrow().as_ref() {
                r.ask(job);
            }
        });
    }
}

/// Looks for where the picked save goes.
fn ask_place() {
    let job = SECTION.with(|s| {
        let card = &mut s.borrow_mut().card;
        card.place_asked += 1;
        card.place = None;
        let on = Arc::clone(card.found()?);
        Some(AskPlace { asked: card.place_asked, on, save: card.save, to: card.to.clone() })
    });
    if let Some(job) = job {
        PLACES.with(|p| {
            if let Some(p) = p.borrow().as_ref() {
                p.ask(job);
            }
        });
    }
}

/// How often how far it is is put on the page.
const TELL_EVERY: Duration = Duration::from_millis(100);

/// Gets the picked save back: into a new folder, never over anything.
fn get_back(weak: &Weak<AppWindow>) {
    let Some((on, save, folder, drive, library, stop, feed)) = SECTION.with(|s| {
        let mut s = s.borrow_mut();
        if s.busy().is_some() || s.card.looking || s.card.out_of_date {
            return None;
        }
        let on = Arc::clone(s.card.found()?);
        let save = on.saves.get(s.card.save)?.clone();
        let (folder, _) = s.card.place.clone()??;
        let drive = s.settings.drive.clone()?;
        let stop = Arc::new(AtomicBool::new(false));
        s.card.got = None;
        s.card.getting =
            Some(Getting { song: on.song, title: on.title.clone(), stop: Arc::clone(&stop), done: 0, of: 0 });
        Some((on, save, folder, drive, s.library.clone(), stop, s.feed.clone()))
    }) else {
        return;
    };
    *GETTING.lock().unwrap_or_else(PoisonError::into_inner) = true;
    // The top card's button waits for it.
    super::show(weak);
    let title = on.title.clone();
    let job = feed.start(&format!("Getting {title} back"), "");
    let thread_weak = weak.clone();
    let song = on.song;
    let started = background::spawn("Backup get back", move || {
        let weak = thread_weak;
        let told: Cell<Option<Instant>> = Cell::new(None);
        let tell = |done: u64, of: u64| {
            if told.get().is_some_and(|t| t.elapsed() < TELL_EVERY) {
                return;
            }
            told.set(Some(Instant::now()));
            job.progress(part(done, of), Some(&bytes_of(done, of)));
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                SECTION.with(|s| {
                    if let Some(g) = &mut s.borrow_mut().card.getting {
                        (g.done, g.of) = (done, of);
                    }
                });
                if let Some(app) = weak.upgrade() {
                    show(&app);
                }
            });
        };
        let ended = mo_catch::catch_crash(std::panic::AssertUnwindSafe(|| {
            let library = Library::open_read_only(&library).map_err(|e| e.to_string())?;
            let mut held = holdings(&stop).ok_or("Stopped")?;
            let data = mo_app::paths::data_dir();
            backup::get_back(&library, &drive, &on, &save, &folder, &data, &mut held, &SystemDrives, &tell, &stop)
        }))
        .unwrap_or_else(|_| Err("Something went wrong. The log says what".to_owned()));
        let got = match ended {
            Ok(back) => {
                job.done_as(&format!("{title} is back"), &back.back.folder.display().to_string());
                Got { song, line: back.line(), at: Some((back.back.save.clone(), back.back.folder.clone())) }
            }
            Err(why) if stop.load(Ordering::Relaxed) => {
                job.done_as(&format!("{title} wasn't got back"), &why);
                Got { song, line: why, at: None }
            }
            Err(why) => {
                job.failed_as(&format!("{title} didn't come back"), &why);
                Got { song, line: why, at: None }
            }
        };
        *GETTING.lock().unwrap_or_else(PoisonError::into_inner) = false;
        GETTING_ENDED.notify_all();
        let _ = slint::invoke_from_event_loop(move || got_back(&weak, got));
    });
    if let Err(e) = started {
        *GETTING.lock().unwrap_or_else(PoisonError::into_inner) = false;
        let line = format!("Couldn't get it back: {e}");
        log::error("Backup", &line);
        got_back(weak, Got { song, line, at: None });
    }
}

fn got_back(weak: &Weak<AppWindow>, got: Got) {
    SECTION.with(|s| {
        let card = &mut s.borrow_mut().card;
        (card.getting, card.got) = (None, Some(got));
    });
    // Its new folder has that name now: another one would be numbered.
    ask_place();
    ask_if_unknown(weak);
    super::show(weak);
}

/// As the app closes: a song being got back stops, and is given a little time to take its half-made folder away.
pub(super) fn finish_up() {
    let Some(stop) = SECTION.with(|s| s.borrow().card.stops().cloned()) else { return };
    stop.store(true, Ordering::Relaxed);
    let going = GETTING.lock().unwrap_or_else(PoisonError::into_inner);
    let (going, _) =
        GETTING_ENDED.wait_timeout_while(going, CLOSE_WAIT, |going| *going).unwrap_or_else(PoisonError::into_inner);
    if *going {
        log::warning("Backup", "A song being got back didn't stop in time: its new folder may be half made");
    }
}

fn part(done: u64, of: u64) -> f32 {
    if of == 0 { 0.0 } else { (done as f64 / of as f64) as f32 }
}

/// Everything the card shows.
#[derive(Clone, Debug, Default)]
pub struct SongPanel {
    pub title: String,
    /// "Bitwig Studio · 42 samples".
    pub line: String,
    /// Why there are no saves to show.
    pub note: String,
    pub saves: Vec<SaveLine>,
    /// The one picked.
    pub save: usize,
    /// Where it goes: the folder, and the new folder in it.
    pub goes: Option<(PathBuf, PathBuf)>,
    /// Why Get it back does nothing now, or empty.
    pub why_not: String,
    /// How far, while it's being got back: 0 to 1, and a line.
    pub getting: Option<(f32, String)>,
    /// What came of it, and whether there's a folder to show.
    pub got: Option<(String, bool)>,
}

/// Puts the picked song's card on the page as things are now.
pub(super) fn show(app: &AppWindow) {
    let panel = SECTION.with(|s| panel(&s.borrow()));
    if let Some(panel) = panel {
        show_song_card(app, &panel);
    }
}

fn panel(s: &Section) -> Option<SongPanel> {
    let id = s.picked?;
    let card = &s.card;
    let found = card.found();
    let listed = || s.prepared.as_ref()?.picks.iter().find(|p| p.id == id).map(|p| p.title.clone());
    let title = || listed().or_else(|| card.lost.as_ref().map(|l| l.title.clone()));
    let place = card.place.clone();
    let note = match (&card.on, &s.settings.drive) {
        (Some(Ok(_)), _) => "Not on the backup yet".to_owned(),
        (_, None) => "Pick a backup drive first".to_owned(),
        (_, Some(drive)) if let Some(there) = s.away() => backup_older::away(drive, there),
        (Some(Err(why)), _) => why.clone(),
        (None, _) if s.running.is_some() => "Its saves show here when the backup is done".to_owned(),
        (None, _) => "Looking…".to_owned(),
    };
    let getting = card.getting.as_ref();
    let why_not = match (getting, s.busy()) {
        (Some(g), _) if g.song != id => format!("Getting {} back", g.title),
        (_, Some(busy)) => busy.to_owned(),
        _ if let Some((drive, there)) = s.settings.drive.as_ref().zip(s.away()) => {
            there.line(drive).unwrap_or_default()
        }
        _ if card.looking || card.out_of_date => "Looking…".to_owned(),
        _ if found.is_none_or(|on| on.saves.is_empty()) => "Nothing of it on the backup to get back".to_owned(),
        _ => match &place {
            None => "Looking for where it goes…".to_owned(),
            Some(None) => "Pick a folder for it first".to_owned(),
            Some(Some(_)) => String::new(),
        },
    };
    Some(SongPanel {
        title: found.map(|on| on.title.clone()).or_else(title).unwrap_or_default(),
        line: found.map(|on| on.line.clone()).unwrap_or_default(),
        note,
        saves: found.map(|on| on.lines(Local::now().naive_local())).unwrap_or_default(),
        save: card.save,
        goes: place.flatten(),
        why_not,
        getting: getting
            .filter(|g| g.song == id)
            .map(|g| (part(g.done, g.of), if g.of == 0 { "Looking…".to_owned() } else { bytes_of(g.done, g.of) })),
        got: card.got.as_ref().filter(|g| g.song == id).map(|g| (g.line.clone(), g.at.is_some())),
    })
}

/// Puts a song's card on the page.
pub fn show_song_card(app: &AppWindow, panel: &SongPanel) {
    let data = app.global::<BackupData>();
    let (folder, name) = panel.goes.as_ref().map_or_else(Default::default, |(folder, new)| {
        // On its own line under the folder, without that part again.
        let name = new.strip_prefix(folder).unwrap_or(new);
        (with_slash(folder), name.display().to_string())
    });
    let (part, getting_line) = panel.getting.clone().unwrap_or_default();
    let (got, shows) = panel.got.clone().unwrap_or_default();
    data.set_song(BackupSongCard {
        title: panel.title.as_str().into(),
        line: panel.line.as_str().into(),
        note: panel.note.as_str().into(),
        goes_folder: folder.into(),
        goes_name: name.into(),
        can_get: panel.why_not.is_empty(),
        why_not: panel.why_not.as_str().into(),
        getting: panel.getting.is_some(),
        part,
        getting_line: getting_line.into(),
        got_bad: !got.is_empty() && !shows,
        got: got.into(),
        got_shows: shows,
    });
    let saves: Vec<BackupSave> = panel
        .saves
        .iter()
        .map(|s| {
            let from = if s.older { "Kept in Older versions when a later backup replaced it\n" } else { "" };
            BackupSave {
                name: s.name.as_str().into(),
                when: s.when.as_str().into(),
                older: s.older,
                tip: format!("{from}{} · from {}\nOn the backup: {}", s.size, s.was, s.on_backup).into(),
            }
        })
        .collect();
    super::show::put(&data.get_saves(), saves, |m: ModelRc<BackupSave>| data.set_saves(m));
    data.set_save(i32::try_from(panel.save).unwrap_or(0));
}

#[cfg(test)]
mod tests {
    use mo_app::backup::There;
    use mo_backup::get_back::{At, Saved};

    use super::*;

    /// BACKUP2#6: a run or a removal may have moved what the list names.
    #[test]
    fn no_save_is_got_back_from_a_list_thats_out_of_date() {
        let at = At::Zip { zip: PathBuf::from("Night Drive.zip"), inside: "Night Drive.flp".to_owned() };
        let save = Saved { at, was: PathBuf::from("/music/Night Drive.flp"), size: 5, time: 0, older: false };
        let title = "Night Drive".to_owned();
        let on = OnBackup { song: 1, title, saves: vec![save], ..OnBackup::default() };
        let place = (PathBuf::from("/music"), PathBuf::from("/music/Night Drive (from backup)"));
        let mut s = Section { picked: Some(1), ..Section::default() };
        s.settings.drive = Some(PathBuf::from("/backup"));
        (s.card.on, s.card.place) = (Some(Ok(Arc::new(on))), Some(Some(place)));
        let why_not = |s: &Section| panel(s).map(|p| p.why_not).unwrap_or_default();
        assert_eq!(why_not(&s), "");
        s.card.out_of_date = true;
        assert_eq!(why_not(&s), "Looking…");
        (s.card.out_of_date, s.card.looking) = (false, true);
        assert_eq!(why_not(&s), "Looking…");
        s.there = Some((PathBuf::from("/backup"), There::NoFolder));
        assert_eq!(why_not(&s), "/backup isn't there any more");
        // Its list is shown all along.
        assert_eq!(panel(&s).map(|p| p.saves.len()), Some(1));
    }
}
