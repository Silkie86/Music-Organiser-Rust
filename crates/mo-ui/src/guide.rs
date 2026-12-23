//! The quick start guide on the window ([`mo_app::guide`] has its rules and words): over the page, beside the rail, a
//! new install opens on it, and Settings › Folders and Ctrl+K open it again. Looking for folders, counting what's in
//! them and keeping your answers all run on background threads; what they find is shown as it comes. A Yes goes on to
//! the next question at once, and is kept meanwhile in the folder lists Settings › Folders changes.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::Local;
use mo_app::activity::Feed;
use mo_app::guide::find::Where;
use mo_app::guide::{self as rules, Added, Change, Found, Guide, Kept, Reading, Step};
use mo_app::places::Place;
use mo_app::settings::{Tab, pick_title};
use mo_app::{background, log};
use mo_library::folders::FolderList;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};

use crate::{AppWindow, GuideData, GuideRead, GuideRow, MidiData, Theme};

/// Whether the guide is open, for any thread (the name of what's on show, for the log and a note).
static IS_OPEN: AtomicBool = AtomicBool::new(false);

/// How often the last screen looks at how far the reading is.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// A Yes this soon after rows came or went isn't taken: they moved the button, and what was ticked, under your hand.
const SETTLE: Duration = Duration::from_millis(400);

#[derive(Default)]
struct Page {
    library: PathBuf,
    feed: Option<Feed>,
    /// The guide while it's open.
    guide: Option<Guide>,
    /// Set as the guide closes: what looks for it stops, and what it still says is for no one.
    stop: Arc<AtomicBool>,
    /// The folder lists as they're kept are in: a Yes before that would change them by what isn't known yet.
    lists_in: bool,
    /// The rows came or went last then.
    moved: Option<Instant>,
    /// Answers still to be kept, in order, and whether some are being kept now.
    answers: VecDeque<Vec<Change>>,
    keeping: bool,
    /// The guide has done its job, and doesn't open by itself again once every answer is kept.
    done: bool,
    /// Project folders are being kept: Songs hasn't been told yet.
    songs_wait: bool,
    /// Their saves were seen being read.
    songs_seen: bool,
    /// A MIDI folder was added when the MIDI page had begun this many readings: the next one reads it.
    midi_waits: Option<usize>,
    /// Your MIDI is to be read once your songs are in the library, though its page wasn't shown yet ([`begin_midi`]).
    midi_due: bool,
    problem: String,
    /// Looks at how far the reading is while the last screen shows.
    clock: Option<Timer>,
    /// What the last screen says instead of what's going on, for the screenshots.
    made_up: Option<Reading>,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::default();
}

/// Whether the guide is over the page, from any thread.
pub fn is_open() -> bool {
    IS_OPEN.load(Ordering::Relaxed)
}

/// Whether it's asking one of its questions, so the rest of the app waits (the last screen lets you go anywhere).
pub fn is_asking() -> bool {
    PAGE.with(|p| p.borrow().guide.as_ref().is_some_and(|g| g.step() != Step::Ready))
}

/// Wires the guide, and opens it on a new install (`new`: its song library was made just now), or when it was closed
/// halfway the last time.
pub fn connect(app: &AppWindow, library: PathBuf, feed: Feed, new: bool) {
    PAGE.with(|p| {
        let mut p = p.borrow_mut();
        (p.library, p.feed) = (library, Some(feed));
    });
    wire(app);
    if new {
        crate::settings::remember(rules::KEY, rules::OPEN);
    }
    if new || crate::settings::value(rules::KEY).as_deref() == Some(rules::OPEN) {
        start(app, true);
    }
}

fn wire(app: &AppWindow) {
    let data = app.global::<GuideData>();
    data.set_name(rules::NAME.into());
    data.set_product(mo_app::product::NAME.into());
    let line = |place: Place| i32::try_from(place.index()).unwrap_or(-1);
    let places = Step::QUESTIONS.iter().filter_map(|s| s.place()).map(line).collect::<Vec<_>>();
    data.set_places(ModelRc::new(VecModel::from(places)));
    data.set_backup_place(line(Place::Backup));
    let on = |act: fn(&AppWindow)| {
        let weak = app.as_weak();
        move || {
            if let Some(app) = weak.upgrade() {
                act(&app);
            }
        }
    };
    data.on_say_yes(on(yes));
    data.on_say_otherwise(on(otherwise));
    data.on_back(on(back));
    data.on_add(on(|app| pick(app, None)));
    data.on_show_bitwig(on(|app| {
        finish(app);
        crate::settings::open_on(app, Tab::Daws);
    }));
    data.on_pick_drive(on(|app| {
        crate::go_to(app, Place::Backup.index() as i32);
        crate::backup::run_action(app, "backup.pickDrive");
    }));
    data.on_find_anything(on(crate::finder::toggle));
    data.on_show_more(on(|app| {
        if let Some((step, _)) = with_guide(|g| g.turned_up()).flatten() {
            with_guide(|g| g.go_to(step));
            shown(app);
        }
    }));
    let weak = app.as_weak();
    data.on_tick(move |id, ticked| {
        if let Some(app) = weak.upgrade() {
            with_guide(|g| g.tick(id, ticked));
            show(&app);
        }
    });
    let weak = app.as_weak();
    data.on_change(move |id| {
        if let Some(app) = weak.upgrade() {
            pick(&app, Some(id));
        }
    });
}

/// Does something to the guide, when it's open.
fn with_guide<T>(act: impl FnOnce(&mut Guide) -> T) -> Option<T> {
    PAGE.with(|p| p.borrow_mut().guide.as_mut().map(act))
}

/// Opens the guide again, on your folders as they are now (Settings › Folders, Ctrl+K). On its last screen it goes back
/// to the first question.
pub fn open(app: &AppWindow) {
    if !is_open() {
        start(app, false);
    } else if !is_asking() {
        with_guide(|g| g.go_to(Step::Projects));
        shown(app);
    }
}

/// Opens it at its first question and starts looking. `first` on a new install: what's found is ticked.
fn start(app: &AppWindow, first: bool) {
    let stop = Arc::new(AtomicBool::new(false));
    let library = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        p.guide = Some(Guide::new(first, Default::default()));
        (p.stop, p.lists_in, p.moved, p.done) = (stop.clone(), false, None, false);
        p.problem.clear();
        p.library.clone()
    });
    // The keys are the guide's now, not a shortcut's being changed.
    crate::settings::stop_listening();
    log::info("Guide", if first { "Opened, on a new install" } else { "Opened again" });
    shown(app);
    let weak = app.as_weak();
    let started = background::spawn("Quick start guide", move || {
        let lists = rules::read_lists(&library);
        let (listed, why) = match lists {
            Ok(lists) => (lists, String::new()),
            Err(e) => (Default::default(), format!("Your folder lists couldn't be read: {e}")),
        };
        let opened = listed.clone();
        on_window(&weak, &stop, move |app| {
            PAGE.with(|p| {
                let mut p = p.borrow_mut();
                p.guide = Some(Guide::new(first, opened));
                (p.lists_in, p.problem) = (true, why);
            });
            show(app);
        });
        let tell = |found: Found| on_window(&weak, &stop, move |app| take(app, found));
        let stopped = || stop.load(Ordering::Relaxed);
        // On the pool that walks the drives: a few threads keep a drive busy.
        background::on_bulk_pool(|| rules::look(&Where::here(), &listed, &stopped, &tell));
    });
    if let Err(e) = started {
        log::error("Guide", &format!("Couldn't start looking for folders: {e}"));
        PAGE.with(|p| p.borrow_mut().lists_in = true);
    }
}

/// Does something on the window's thread, unless the guide this was for has closed since.
fn on_window(weak: &Weak<AppWindow>, stop: &Arc<AtomicBool>, act: impl FnOnce(&AppWindow) + Send + 'static) {
    let stop = stop.clone();
    let _ = weak.upgrade_in_event_loop(move |app| {
        if !stop.load(Ordering::Relaxed) {
            act(&app);
        }
    });
}

/// Takes in what a look found, and shows it.
fn take(app: &AppWindow, found: Found) {
    // The folders your songs use that weren't offered yet are counted now they are; and how many samples your songs
    // use of each is asked once every folder is on show.
    let (more, over) = match &found {
        Found::Used { more, .. } => (more.iter().map(|f| f.to_string_lossy().into_owned()).collect(), false),
        Found::Done => (Vec::new(), true),
        _ => (Vec::<String>::new(), false),
    };
    let offered = with_guide(|g| {
        let before = g.folders(Step::Samples);
        g.take(found);
        let now = g.folders(Step::Samples);
        more.into_iter().filter(|f| now.contains(f) && !before.contains(f)).collect::<Vec<_>>()
    });
    show(app);
    count(app, Step::Samples, offered.unwrap_or_default());
    if over {
        ask_used(app);
    }
}

/// Counts what's in `folders` of `step`, away from the window.
fn count(app: &AppWindow, step: Step, folders: Vec<String>) {
    if folders.is_empty() {
        return;
    }
    let (weak, stop) = (app.as_weak(), PAGE.with(|p| p.borrow().stop.clone()));
    let started = background::spawn("Quick start guide count", move || {
        let tell = |found: Found| on_window(&weak, &stop, move |app| take(app, found));
        let stopped = || stop.load(Ordering::Relaxed);
        for folder in folders {
            background::on_bulk_pool(|| rules::count(step, &folder, &stopped, &tell));
        }
    });
    if let Err(e) = started {
        log::error("Guide", &format!("Couldn't start counting a folder: {e}"));
    }
}

/// Asks the library which samples your songs use: how many in each folder offered, and the folders to offer for them.
fn ask_used(app: &AppWindow) {
    let asked = PAGE.with(|p| {
        let p = p.borrow();
        let g = p.guide.as_ref()?;
        Some((p.library.clone(), g.project_folders().to_vec(), g.folders(Step::Samples), p.stop.clone()))
    });
    let Some((library, projects, offered, stop)) = asked else { return };
    let weak = app.as_weak();
    let started = background::spawn("Quick start guide samples", move || {
        match rules::used(&Where::here(), &library, &projects, &offered) {
            Ok(found) => on_window(&weak, &stop, move |app| take(app, found)),
            Err(e) => log::warning("Guide", &format!("Couldn't tell which samples your songs use: {e}")),
        }
    });
    if let Err(e) = started {
        log::error("Guide", &format!("Couldn't start looking at your songs' samples: {e}"));
    }
}

/// Songs were read and are in the library now: which samples they use, for the sample folders on show.
pub fn songs_kept(app: &AppWindow) {
    if is_open() && is_asking() {
        ask_used(app);
    }
}

/// Begins reading your MIDI once every answer is kept and your songs are in the library: a new install's page would
/// only do it at its first visit, and the last screen says it's being read. Asked by that screen's clock, and after
/// the guide has closed by one of its own.
fn begin_midi(app: &AppWindow) {
    let songs_busy = mo_app::live::reading_now().is_some() || crate::songs::taking_up_folders();
    let (now, later) = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        let ready = !songs_busy && !p.songs_wait && !p.keeping && p.answers.is_empty() && p.made_up.is_none();
        let now = ready && std::mem::take(&mut p.midi_due);
        (now, p.midi_due && p.guide.is_none())
    });
    if now {
        crate::midi::read_without_a_visit(app);
    } else if later {
        let weak = app.as_weak();
        Timer::single_shot(LOOK_EVERY, move || {
            if let Some(app) = weak.upgrade() {
                begin_midi(&app);
            }
        });
    }
}

/// The folder's own name, without where it is.
fn last_name(folder: &str) -> &str {
    folder.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or(folder)
}

/// Asks for a folder: in the place of row `id`, or one more.
fn pick(app: &AppWindow, id: Option<i32>) {
    let Some(step) = with_guide(|g| g.step()) else { return };
    let Some(list) = step.list() else { return };
    let (weak, stop) = (app.as_weak(), PAGE.with(|p| p.borrow().stop.clone()));
    crate::backup::pick_folder(pick_title(list), move |folder| {
        let Some(app) = weak.upgrade().filter(|_| !stop.load(Ordering::Relaxed)) else { return };
        let folder = folder.display().to_string();
        let added = with_guide(|g| {
            // The picker stays open over the window: the guide could have gone on under it.
            (g.step() == step).then(|| match id {
                Some(id) => g.change(id, folder.clone()),
                None => g.add(folder.clone()),
            })
        });
        let Some(added) = added.flatten() else { return };
        PAGE.with(|p| {
            p.borrow_mut().problem = match &added {
                Added::Inside(around) => {
                    format!("{} is in {}, which is ticked already.", last_name(&folder), last_name(around))
                }
                Added::New | Added::There => String::new(),
            }
        });
        show(&app);
        if added == Added::New {
            count(&app, step, vec![folder]);
            if step == Step::Samples {
                ask_used(&app);
            }
        }
    });
}

/// The lit button: yes to the question on show, or on the last screen, your songs.
pub fn yes(app: &AppWindow) {
    let asked = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        if !p.lists_in || p.moved.is_some_and(|at| at.elapsed() < SETTLE) {
            return None;
        }
        // The next question comes under the same button: a double click answers only this one.
        p.moved = Some(Instant::now());
        let g = p.guide.as_mut()?;
        Some((g.step() != Step::Ready).then(|| g.yes_to()))
    });
    match asked {
        None => {}
        Some(None) => crate::go_to(app, Place::Songs.index() as i32),
        Some(Some(changes)) => {
            keep(app, changes);
            shown(app);
        }
    }
}

/// The quiet words: Skip the guide, or on the MIDI question "I don't have any".
fn otherwise(app: &AppWindow) {
    if with_guide(|g| g.step()) == Some(Step::Midi) {
        with_guide(Guide::none_of_them);
        PAGE.with(|p| p.borrow_mut().moved = None);
        yes(app);
        return;
    }
    let changes = PAGE.with(|p| {
        let p = p.borrow();
        p.guide.as_ref().filter(|_| p.lists_in).map(Guide::skipped).unwrap_or_default()
    });
    log::info("Guide", "Skipped");
    keep(app, changes);
    finish(app);
}

/// Back a question (Esc too).
pub fn back(app: &AppWindow) {
    with_guide(Guide::back);
    PAGE.with(|p| p.borrow_mut().moved = Some(Instant::now()));
    shown(app);
}

/// Keeps an answer in the folder lists, after the ones before it.
fn keep(app: &AppWindow, changes: Vec<Change>) {
    if changes.is_empty() {
        return;
    }
    let first = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        p.problem.clear();
        if changes.iter().any(|c| c.add && c.list == FolderList::Projects) {
            (p.songs_wait, p.songs_seen) = (true, false);
        }
        if changes.iter().any(|c| c.add && c.list == FolderList::Midi) {
            (p.midi_waits, p.midi_due) = (Some(crate::midi::readings_begun()), true);
        }
        p.answers.push_back(changes);
        !std::mem::replace(&mut p.keeping, true)
    });
    if first {
        keep_next(app);
    }
}

fn keep_next(app: &AppWindow) {
    let next = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        let next = p.answers.pop_front();
        p.keeping = next.is_some();
        next.map(|changes| (p.library.clone(), changes))
    });
    let Some((library, changes)) = next else {
        done_once_kept();
        return;
    };
    let weak = app.as_weak();
    let started = background::spawn("Quick start guide folders", move || {
        let was = keep_all(&library, changes, &weak);
        // Where one wasn't kept, the guide goes by the lists as they are, so another Yes tries it again.
        let lists = (!was.failed.is_empty()).then(|| rules::read_lists(&library).ok()).flatten();
        let _ = weak.upgrade_in_event_loop(move |app| kept(&app, &was, lists));
    });
    if let Err(e) = started {
        log::error("Guide", &format!("Couldn't start keeping your folders: {e}"));
        PAGE.with(|p| {
            let mut p = p.borrow_mut();
            (p.keeping, p.songs_wait, p.midi_waits, p.midi_due) = (false, false, None, false);
            p.problem = format!("Your folders couldn't be kept: {e}");
        });
        show(app);
    }
}

/// Keeps `changes` and tells each page whose folders changed, as Settings › Folders does.
fn keep_all(library: &std::path::Path, changes: Vec<Change>, weak: &Weak<AppWindow>) -> Kept {
    let kept = rules::keep(library, changes);
    for Change { list, folder, add } in &kept.done {
        log::info("Guide", &format!("{} {folder} ({list:?} folders)", if *add { "Added" } else { "Removed" }));
    }
    for why in &kept.failed {
        log::warning("Guide", why);
    }
    if kept.changed(FolderList::Projects, false) {
        crate::songs::project_folders_changed();
    }
    // One taken off needs no scan: its sounds are kept as they are.
    if kept.changed(FolderList::Samples, true) {
        crate::sounds::sample_folders_changed();
    }
    if kept.changed(FolderList::Midi, false) {
        crate::midi::midi_folders_changed(weak.clone());
    }
    kept
}

/// An answer was kept, or some of it wasn't.
fn kept(app: &AppWindow, was: &Kept, lists: Option<[Vec<String>; 3]>) {
    let closed_with = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        // Another answer may wait behind this one.
        let to_come = |list| p.answers.iter().flatten().any(|c| c.add && c.list == list);
        let (songs, midi) = (to_come(FolderList::Projects), to_come(FolderList::Midi));
        p.songs_wait = songs;
        if was.failed.is_empty() {
            return None;
        }
        if !midi && !was.changed(FolderList::Midi, true) {
            (p.midi_waits, p.midi_due) = (None, false);
        }
        let why = was.failed.join("\n");
        if let Some(g) = p.guide.as_mut() {
            for (step, now) in Step::QUESTIONS.iter().zip(lists.into_iter().flatten()) {
                if let Some(list) = step.list() {
                    g.list_is(list, now);
                }
            }
            p.problem = format!("{why}\nGo back to that question and say yes again.");
            // Closed like this, a new install's opens again at the next start.
            p.done = false;
            return None;
        }
        Some((p.feed.clone()?, why))
    });
    if let Some((feed, why)) = closed_with {
        feed.notice("Some folders couldn't be kept", &format!("{why}\nSettings \u{203a} Folders adds them again."));
    }
    crate::settings::folders_changed(app);
    show(app);
    keep_next(app);
}

/// The guide is done with: it doesn't open by itself again.
fn finish(app: &AppWindow) {
    done();
    close(app);
}

fn done() {
    PAGE.with(|p| p.borrow_mut().done = true);
    done_once_kept();
}

/// Remembers that the guide has done its job, once every answer is kept: an app closed before that asks again at the
/// next start, rather than leave out folders you said yes to.
fn done_once_kept() {
    let now = PAGE.with(|p| {
        let p = p.borrow();
        p.done && p.made_up.is_none() && !p.keeping && p.answers.is_empty()
    });
    if now {
        crate::settings::remember(rules::KEY, rules::DONE);
    }
}

/// Another place is shown: the last screen is done with then. Halfway through a question the guide makes way (a card's
/// button went there), and a new install's opens again at the next start.
pub fn left(app: &AppWindow) {
    if is_open() {
        if is_asking() { close(app) } else { finish(app) }
    }
}

fn close(app: &AppWindow) {
    PAGE.with(|p| {
        let mut p = p.borrow_mut();
        p.stop.store(true, Ordering::Relaxed);
        (p.guide, p.clock) = (None, None);
    });
    IS_OPEN.store(false, Ordering::Relaxed);
    app.global::<GuideData>().set_open(false);
    app.global::<Theme>().set_here(app.get_place());
    crate::refresh_keys(app);
    show_cards(app);
    begin_midi(app);
    log::info("Guide", "Closed");
}

/// The cards that wait while a question is on show, now it isn't (or the other way round).
fn show_cards(app: &AppWindow) {
    if let Some(feed) = PAGE.with(|p| p.borrow().feed.clone()) {
        crate::cards::refresh(app, &feed);
    }
}

/// A key while the guide is open: Enter is the lit button, Esc goes back a question.
pub fn key(app: &AppWindow, key: &str) -> bool {
    // The key sheet is over it.
    if app.get_sheet_open() {
        return false;
    }
    match key {
        "Enter" => yes(app),
        "Esc" => back(app),
        _ => return false,
    }
    true
}

/// Shows a screen just come to: its place lit on the rail, its keys on the key sheet, and the clock of the last one.
fn shown(app: &AppWindow) {
    IS_OPEN.store(true, Ordering::Relaxed);
    let step = with_guide(|g| g.step());
    // The place's colour first, as when a place is gone to.
    let line = step.and_then(Step::place).map_or_else(|| app.get_place(), |p| p.index() as i32);
    app.global::<Theme>().set_here(line);
    if step == Some(Step::Ready) {
        let weak = app.as_weak();
        let clock = Timer::default();
        clock.start(TimerMode::Repeated, LOOK_EVERY, move || {
            if let Some(app) = weak.upgrade() {
                show_reads(&app);
            }
        });
        PAGE.with(|p| p.borrow_mut().clock = Some(clock));
        let data = app.global::<GuideData>();
        let bitwig = with_guide(|g| g.has_daw("Bitwig Studio")).unwrap_or(false);
        data.set_bitwig(bitwig && !crate::daws::bitwig_was_linked());
        data.set_backup(!crate::backup::has_drive());
        data.set_jump_key(crate::shortcuts().shown_key("app.jump").into());
        let begun = crate::midi::readings_begun();
        PAGE.with(|p| {
            let mut p = p.borrow_mut();
            // The MIDI in the songs, though there are no packs.
            let new = p.guide.as_ref().is_some_and(Guide::is_first) && p.made_up.is_none();
            if new && begun == 0 && p.midi_waits.is_none() {
                (p.midi_waits, p.midi_due) = (Some(begun), true);
            }
        });
        show_reads(app);
        done();
    } else {
        PAGE.with(|p| p.borrow_mut().clock = None);
    }
    show(app);
    app.global::<GuideData>().set_open(true);
    crate::refresh_keys(app);
    show_cards(app);
}

/// Shows the guide as it stands.
fn show(app: &AppWindow) {
    let data = app.global::<GuideData>();
    PAGE.with(|p| {
        let mut p = p.borrow_mut();
        let Some(g) = p.guide.as_ref() else { return };
        let row = |r: rules::Shown| GuideRow {
            id: r.id,
            name: r.name.into(),
            daw: r.daw.into(),
            path: r.path.into(),
            missing: r.missing,
            ticked: r.ticked,
            count: r.count.into(),
            note: r.note.into(),
        };
        let rows: Vec<GuideRow> = g.shown(Local::now().date_naive()).into_iter().map(row).collect();
        let same_step = data.get_step() == i32::try_from(g.step().index()).unwrap_or(0);
        let moved = same_step && slint::Model::row_count(&data.get_rows()) != rows.len();
        data.set_step(i32::try_from(g.step().index()).unwrap_or(0));
        data.set_title(g.step().title().into());
        data.set_under(g.under().into());
        data.set_looking(g.looking().into());
        data.set_yes(g.yes().into());
        let (words, tip) = g.otherwise();
        data.set_otherwise(words.into());
        data.set_otherwise_tip(tip.into());
        data.set_problem(p.problem.as_str().into());
        data.set_more(g.turned_up().map(|(_, words)| words).unwrap_or_default().into());
        put_rows(&data, rows);
        if moved {
            p.moved = Some(Instant::now());
        }
    });
}

/// Puts the rows on show, each in its place, so one that's under the mouse or being clicked isn't made anew.
fn put_rows(data: &GuideData<'_>, rows: Vec<GuideRow>) {
    use slint::Model;
    let now = data.get_rows();
    if now.row_count() != rows.len() {
        data.set_rows(ModelRc::new(VecModel::from(rows)));
        return;
    }
    for (i, row) in rows.into_iter().enumerate() {
        if now.row_data(i).as_ref() != Some(&row) {
            now.set_row_data(i, row);
        }
    }
}

/// How far reading your music is, for the last screen.
fn reading(app: &AppWindow) -> Reading {
    let midi = app.global::<MidiData>();
    let midi_on = midi.get_reading();
    let (songs, begun) = (mo_app::live::reading_now(), crate::midi::readings_begun());
    PAGE.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(made_up) = &p.made_up {
            return made_up.clone();
        }
        p.midi_waits = p.midi_waits.filter(|before| *before == begun);
        p.songs_seen |= songs.is_some();
        Reading {
            songs_busy: p.songs_wait || crate::songs::taking_up_folders(),
            songs,
            songs_were_read: p.songs_seen,
            sounds: mo_app::sound_scan::latest_state(),
            midi_waits: p.midi_waits.is_some(),
            midi: midi_on.then(|| midi.get_done()),
        }
    })
}

fn show_reads(app: &AppWindow) {
    begin_midi(app);
    let now = reading(app);
    let Some(reads) = with_guide(|g| g.rows_read(&now)) else { return };
    let read = |r: rules::Read| GuideRead { level: r.level, words: r.words.into(), done: r.done };
    app.global::<GuideData>().set_reads(ModelRc::new(VecModel::from(reads.map(read).to_vec())));
}

/// Shows a guide made up for the screenshots, which look for nothing and keep nothing: `now` is how far the reading is
/// on its last screen.
pub fn show_made_up(app: &AppWindow, guide: Guide, now: Reading) {
    wire(app);
    PAGE.with(|p| {
        let mut p = p.borrow_mut();
        (p.guide, p.made_up, p.lists_in) = (Some(guide), Some(now), true);
    });
    shown(app);
}

/// Puts a made-up guide away.
pub fn close_made_up(app: &AppWindow) {
    close(app);
    PAGE.with(|p| p.borrow_mut().made_up = None);
}
