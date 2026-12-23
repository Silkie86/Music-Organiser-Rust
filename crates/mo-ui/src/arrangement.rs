//! Fills the arrangement on a song's Overview. Picking a song asks a background thread to read its newest save
//! (newest ask wins, rule 12); the mouse then moves the view here on the window's thread, and each change asks a
//! second background thread to work out what to draw. The graphics card draws it (`canvas`), or where there's no card
//! the processor does, on that thread (`mo_app::shapes`); the picture and its words are put on the page, unless
//! another song has been picked meanwhile.

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use mo_app::arrangement::peaks_store::{self, PeakStore};
use mo_app::arrangement::{self as arr, Area, Frame, Hover, Palette, Peaks, Preview, Style, View};
use mo_app::background::{self, Newest};
use mo_app::log;
use mo_app::themes::Look;
use rayon::prelude::*;
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};

use crate::canvas::{self, Canvas, Kind};
use crate::gpu;
use crate::{AppWindow, ArrKind, ArrLabel, ArrangementData};

/// What the page says when there's no save to read.
const NOT_HERE: &str = "This save isn't on this computer, so its arrangement can't be drawn.";
const READING: &str = "Reading the arrangement…";
const NOT_YET: &str = "Arrangements can be drawn for FL Studio, Bitwig and Studio One projects.";

/// A picture to work out: for which song, which picture (they're counted), the view as it is, its colours, pixels to a
/// point, and whether the graphics card draws it (else the processor does, on the drawing thread).
type DrawJob = (u64, u64, View, Palette, f64, bool);

/// The audio files to look for: for which song, its save, and the views read from it.
type FindJob = (u64, PathBuf, Vec<Arc<mo_formats::arrangement::Arrangement>>);

#[derive(Default)]
struct State {
    /// Counts the songs shown, so a read or a picture that arrives after another song was picked is dropped.
    asked: u64,
    /// Counts the pictures asked for.
    pictures: u64,
    preview: Option<Preview>,
    /// The audio clips' waveforms, once their files have been read.
    peaks: Arc<HashMap<String, Arc<Peaks>>>,
    view: Option<View>,
    /// The size the page gives the picture, in points.
    size: (f64, f64),
    /// How wide the track names are, as dragged (`songs.tracks`); 0 for the usual width.
    names: f64,
    palette: Option<Palette>,
    /// Read and draw here instead of on the background threads: for the screenshots, which have no event loop.
    here: bool,
}

/// The words on the picture: one list for each strip, kept and changed line by line, so moving the view doesn't make
/// the window build every word again.
#[derive(Default)]
struct Words {
    header: Rc<VecModel<ArrLabel>>,
    timeline: Rc<VecModel<ArrLabel>>,
    ruler: Rc<VecModel<ArrLabel>>,
}

/// The song shown last, so the reading thread can stop reading an older song's audio files.
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// The newest picture the drawing thread has sent the window (as `State::pictures` counts them): one older than that
/// is passed over when it gets there, as it would only be drawn over at once.
static SENT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static WORDS: Words = Words::default();
    static READER: RefCell<Option<Newest<(u64, PathBuf)>>> = const { RefCell::new(None) };
    static DRAWER: RefCell<Option<Newest<DrawJob>>> = const { RefCell::new(None) };
    /// The painter on the graphics card.
    static CARD: RefCell<gpu::Painter<Canvas>> = const { RefCell::new(gpu::Painter::new()) };
}

/// Gives the track names the width they were dragged to (0 for the usual one), and draws the song again.
pub fn names_width(app: &AppWindow, width: f32) {
    let width = f64::from(width);
    change(&app.as_weak(), |s| {
        s.names = width;
        if let Some(v) = s.view.as_mut() {
            v.set_names_width(width);
        }
    });
}

/// Wires the preview's mouse and view chips, and starts its reading and drawing threads.
pub fn connect(app: &AppWindow) {
    let data = app.global::<ArrangementData>();
    let weak = app.as_weak();
    data.on_names_resizing(move |w| {
        if let Some(app) = weak.upgrade() {
            app.global::<crate::Widths>().set_songs_tracks(w);
            names_width(&app, w);
        }
    });
    let weak = app.as_weak();
    data.on_pick_view(move |i| {
        if let Some(app) = weak.upgrade() {
            pick_view(&app, usize::try_from(i).unwrap_or(0));
        }
    });
    let weak = app.as_weak();
    data.on_resized(move |w, h| {
        change(&weak, |s| s.size = (f64::from(w), f64::from(h)));
    });
    let weak = app.as_weak();
    data.on_wheel(move |x, across, down, ctrl, shift| {
        with_view(&weak, |v| {
            v.wheel(f64::from(x), f64::from(across), f64::from(down), ctrl, shift);
            true
        });
    });
    let weak = app.as_weak();
    data.on_grab(move |x, y| {
        // On the ruler it moves the playhead (and the song's MIDI playing with it).
        let on_ruler = STATE.with(|s| s.borrow().view.as_ref().and_then(|v| v.ruler_beat(f64::from(x), f64::from(y))));
        if let Some(beat) = on_ruler
            && let Some(app) = weak.upgrade()
        {
            crate::arrangement_play::ruler(&app, beat);
        }
        // On a clip or a track's name the press may become a drag out of the app; elsewhere (the ruler too) it moves
        // the view.
        with_view(&weak, |v| {
            v.left_press(f64::from(x), f64::from(y));
            false
        });
    });
    let weak = app.as_weak();
    data.on_side_grab(move |x, y| {
        with_view(&weak, |v| {
            v.press(f64::from(x), f64::from(y));
            false
        });
    });
    // Only moving the view changes the picture; the mouse just moving changes what's under it, which the window shows
    // itself.
    let weak = app.as_weak();
    data.on_moved(move |x, y| {
        // While a drag out of the app is made and carried, the view stays as it is, with nothing shown under the mouse.
        if crate::drag::busy() {
            return;
        }
        let (x, y) = (f64::from(x), f64::from(y));
        let out = STATE.with(|s| s.borrow_mut().view.as_mut().and_then(|v| v.moved_far(x, y)));
        if let Some(pick) = out {
            if let Some(app) = weak.upgrade() {
                drag_out(&app, pick);
            }
            return;
        }
        with_view(&weak, |v| {
            v.moved(x, y);
            v.dragging()
        });
    });
    let weak = app.as_weak();
    data.on_let_go(move || {
        if let Some(app) = weak.upgrade() {
            crate::drag::let_go(&app);
        }
        with_view(&weak, |v| {
            v.release();
            false
        });
    });
    let weak = app.as_weak();
    data.on_side_let_go(move || {
        with_view(&weak, |v| {
            v.release();
            false
        });
    });
    let weak = app.as_weak();
    data.on_double_clicked(move || {
        with_view(&weak, |v| {
            v.double_click();
            true
        });
    });
    let weak = app.as_weak();
    data.on_left(move || {
        with_view(&weak, |v| {
            v.leave();
            false
        });
    });

    // Looking for a save's audio files can take far longer than reading it (whole folder trees, the Sounds library), so
    // it has a thread of its own: the arrangement shows as soon as its save is read, and the next song picked is read
    // meanwhile. The folders read are kept for the next song for a minute. Then the files' waveforms.
    let weak = app.as_weak();
    let mut samples = arr::SampleFinder::new(Some(mo_app::sound_library::database_in(&mo_app::paths::data_dir())));
    let finder = Newest::start("Arrangement samples", move |(asked, path, views): FindJob| {
        let wanted = || SHOWN.load(Ordering::Relaxed) == asked;
        if !wanted() {
            return;
        }
        let locator = samples.locator(std::time::Instant::now());
        let Some(found) = arr::find_samples(&views, &path, &locator, wanted) else { return };
        let found = Arc::new(found);
        let shown = found.clone();
        let _ = weak.upgrade_in_event_loop(move |app| samples_found(&app, asked, shown));
        if !found.is_empty() && wanted() {
            let show = |peaks: Arc<HashMap<String, Arc<Peaks>>>| {
                let _ = weak.upgrade_in_event_loop(move |app| waves_arrived(&app, asked, peaks));
            };
            show(read_peaks(&found, asked, &show));
        }
    });
    let finder = match finder {
        Ok(f) => Some(f),
        Err(e) => {
            log::error("Arrangement", &format!("Couldn't start looking for the arrangement's audio files: {e}"));
            None
        }
    };
    let weak = app.as_weak();
    let reader = Newest::start("Arrangement", move |(asked, path): (u64, PathBuf)| {
        let read = arr::read(&path);
        let looking = read.as_ref().ok().filter(|p| p.found.is_none()).map(|p| p.views().to_vec());
        let _ = weak.upgrade_in_event_loop(move |app| arrived(&app, asked, read));
        if let (Some(views), Some(finder)) = (looking, &finder) {
            finder.ask((asked, path, views));
        }
    });
    match reader {
        Ok(r) => READER.with(|slot| *slot.borrow_mut() = Some(r)),
        Err(e) => log::error("Arrangement", &format!("Couldn't start the arrangement's reader: {e}")),
    }
    WORDS.with(|w| {
        data.set_header_labels(ModelRc::from(w.header.clone()));
        data.set_timeline_labels(ModelRc::from(w.timeline.clone()));
        data.set_ruler_labels(ModelRc::from(w.ruler.clone()));
    });
    let weak = app.as_weak();
    let drawer =
        Newest::start("Arrangement drawing", move |(asked, number, view, palette, scale, on_card): DrawJob| {
            // Worked out here, and for the processor drawn here too, so the window's thread only puts it up.
            let picture = Picture::new(view.frame(&palette, scale), scale, on_card);
            SENT.fetch_max(number, Ordering::Relaxed);
            let _ = weak.upgrade_in_event_loop(move |app| drawn(&app, asked, Some(number), picture));
        });
    match drawer {
        Ok(d) => DRAWER.with(|slot| *slot.borrow_mut() = Some(d)),
        Err(e) => log::error("Arrangement", &format!("Couldn't start drawing the arrangement: {e}")),
    }
}

/// Uses a look's colours, and draws again in them.
pub fn set_look(app: &AppWindow, look: &Look) {
    STATE.with(|s| s.borrow_mut().palette = Some(Palette::from_look(look)));
    redraw(app);
}

/// Reads and draws on the window's thread from now on: for the screenshots, which have no event loop to post to.
pub fn draw_here() {
    STATE.with(|s| s.borrow_mut().here = true);
}

/// Whether it reads and draws on the window's thread ([`draw_here`]): the screenshots.
pub fn drawing_here() -> bool {
    STATE.with(|s| s.borrow().here)
}

/// Shows the arrangement of the save at `path` (the picked song's newest), or empties the preview when no song is
/// picked or its save has gone.
pub fn show_song(app: &AppWindow, path: Option<&str>, missing: bool) {
    let data = app.global::<ArrangementData>();
    let (asked, here) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.asked += 1;
        s.preview = None;
        s.peaks = Arc::default();
        s.view = None;
        (s.asked, s.here)
    });
    SHOWN.store(asked, Ordering::Relaxed);
    clear(&data);
    crate::arrangement_play::shown(app, None);
    let Some(path) = path.filter(|p| !p.is_empty()) else { return };
    if missing {
        data.set_message(NOT_HERE.into());
        return;
    }
    data.set_message(READING.into());
    let path = PathBuf::from(path);
    if here {
        // The screenshots: their made-up songs, with their audio files looked for at once, without the real Sounds
        // library.
        let mut read = arr::read(&path);
        if let Ok(p) = read.as_mut()
            && p.found.is_none()
        {
            let locator = mo_app::sound_library::locator(None);
            p.found = arr::find_samples(p.views(), &path, &locator, || true).map(Arc::new);
        }
        arrived(app, asked, read);
        return;
    }
    READER.with(|slot| {
        if let Some(reader) = slot.borrow().as_ref() {
            reader.ask((asked, path));
        }
    });
}

/// Shows an arrangement already read: for the screenshots.
pub fn show_preview(app: &AppWindow, preview: Preview) {
    let asked = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.asked += 1;
        s.asked
    });
    arrived(app, asked, Ok(preview));
}

fn clear(data: &ArrangementData) {
    data.set_views(ModelRc::default());
    data.set_view(0);
    data.set_summary(SharedString::new());
    data.set_brief(SharedString::new());
    data.set_notes(ModelRc::default());
    data.set_picture(Image::default());
    WORDS.with(|w| {
        for model in [&w.header, &w.timeline, &w.ruler] {
            model.clear();
        }
    });
    data.set_hover_text(SharedString::new());
    data.set_dragging(false);
    data.set_message(SharedString::new());
}

/// A save's arrangement has been read: shown if its song is still the one picked.
fn arrived(app: &AppWindow, asked: u64, read: Result<Preview, String>) {
    if STATE.with(|s| s.borrow().asked != asked) {
        return;
    }
    let data = app.global::<ArrangementData>();
    let preview = match read {
        Ok(p) => p,
        Err(e) => {
            log::warning("Arrangement", &e);
            data.set_message(e.into());
            return;
        }
    };
    if preview.views().is_empty() {
        data.set_message(NOT_YET.into());
        return;
    }
    data.set_views(strings(preview.views().iter().map(|a| mo_app::arrangement::view_name(a.view).to_owned())));
    STATE.with(|s| s.borrow_mut().preview = Some(preview));
    pick_view(app, 0);
}

/// How often the waves read so far are shown while others are still being read: the whole of each file is read, so
/// a long one (an hour's mix) would otherwise hold back the waves of all the rest.
const SHOW_EVERY: Duration = Duration::from_millis(300);

/// The waves read so far ([`read_peaks`]), and when they were last shown.
struct SoFar {
    peaks: HashMap<String, Arc<Peaks>>,
    shown: Instant,
    /// Whether some have been read since.
    new: bool,
}

/// Each audio file the arrangement plays boiled down to a waveform: kept from an earlier pick (or run) while the file is
/// unchanged, else read (the whole file, a part at a time: [`Peaks::read`]) on the bulk pool, a few files at a time,
/// and kept for next time. What's ready goes to `show` while the rest are read: the kept ones at once, then those read,
/// every [`SHOW_EVERY`] at the most (as each file is read, and between the parts of a long one). Stops early when
/// another song has been picked, between files and between the parts of one; a file that can't be read is drawn as a
/// plain band. Runs on the page's finder thread, never the window's.
fn read_peaks(
    found: &HashMap<String, PathBuf>,
    asked: u64,
    show: &(dyn Fn(Arc<HashMap<String, Arc<Peaks>>>) + Sync),
) -> Arc<HashMap<String, Arc<Peaks>>> {
    let started = Instant::now();
    let wanted = || SHOWN.load(Ordering::Relaxed) == asked;
    // Each file once, with the names the save gives it.
    let mut files: HashMap<&PathBuf, Vec<&String>> = HashMap::new();
    for (saved, file) in found {
        files.entry(file).or_default().push(saved);
    }
    STORE.with(|cell| {
        let mut cell = cell.borrow_mut();
        if matches!(*cell, Kept::NotYet) {
            let at = mo_app::paths::data_dir().join(peaks_store::FILE_NAME);
            *cell = match PeakStore::open(&at, arr::PEAKS_READER) {
                Ok(store) => Kept::Open(store),
                Err(e) => {
                    // Said once: the waveforms are read each time until the app starts again.
                    log::warning("Arrangement", &format!("Waveforms are read each time, not kept: {e}"));
                    Kept::Never
                }
            };
        }
        let mut store = match &mut *cell {
            Kept::Open(store) => Some(store),
            _ => None,
        };
        let mut peaks: HashMap<String, Arc<Peaks>> = HashMap::new();
        let mut used: Vec<&Path> = Vec::new();
        let mut todo: Vec<(&PathBuf, Stamp)> = Vec::new();
        for (&file, names) in &files {
            if !wanted() {
                return Arc::new(peaks);
            }
            let stamp = peaks_store::stamp(file);
            match (stamp, store.as_deref()) {
                (Some(st), Some(store)) if let Some(kept) = store.get(file, st) => {
                    let kept = Arc::new(kept);
                    peaks.extend(names.iter().map(|n| ((*n).clone(), kept.clone())));
                    used.push(file);
                }
                _ => todo.push((file, stamp)),
            }
        }
        let kept = used.len();
        if !todo.is_empty() && !peaks.is_empty() {
            show(Arc::new(peaks.clone()));
        }
        let so_far = Mutex::new(SoFar { peaks, shown: Instant::now(), new: false });
        let show_due = || {
            let mut s = so_far.lock().unwrap_or_else(PoisonError::into_inner);
            if s.new && s.shown.elapsed() >= SHOW_EVERY && wanted() {
                show(Arc::new(s.peaks.clone()));
                (s.shown, s.new) = (Instant::now(), false);
            }
        };
        // On the bulk pool, a few at a time: each goes through its whole file, holding half a minute of it in memory
        // at a time, they're usually on one drive, and other pages' jobs aren't held up behind them.
        // With nothing to read the pool isn't asked at all: the kept waveforms show at once, whatever it's busy with
        // (RA-3).
        let read: Vec<(&PathBuf, Stamp, Arc<Peaks>)> = if todo.is_empty() {
            Vec::new()
        } else {
            background::on_bulk_pool(|| {
                todo.par_iter()
                    .filter_map(|&(file, stamp)| {
                        if !wanted() {
                            return None;
                        }
                        let between_parts = || {
                            show_due();
                            wanted()
                        };
                        // A sound that trips the reader is drawn without its wave; the others still come.
                        let p =
                            mo_catch::catch(AssertUnwindSafe(|| Peaks::read(file, &between_parts))).ok().flatten()?;
                        let p = Arc::new(p);
                        if let Some(names) = files.get(file) {
                            let mut s = so_far.lock().unwrap_or_else(PoisonError::into_inner);
                            s.peaks.extend(names.iter().map(|n| ((*n).clone(), p.clone())));
                            s.new = true;
                        }
                        show_due();
                        Some((file, stamp, p))
                    })
                    .collect()
            })
        };
        let peaks = so_far.into_inner().unwrap_or_else(PoisonError::into_inner).peaks;
        if let Some(store) = store.as_mut() {
            // Kept only for a file that didn't change while it was read.
            let keep: Vec<(PathBuf, (i64, i64), &Peaks)> = read
                .iter()
                .filter_map(|(file, stamp, p)| {
                    let st = (*stamp)?;
                    (peaks_store::stamp(file) == Some(st)).then(|| ((*file).clone(), st, p.as_ref()))
                })
                .collect();
            if let Err(e) = store.put(&keep, &used) {
                log::warning("Arrangement", &format!("Couldn't keep the waveforms for next time: {e}"));
            }
        }
        let decoded = read.len();
        if decoded > 0 {
            log::info(
                "Arrangement",
                &format!(
                    "Waveforms: {kept} kept, {decoded} read from their files in {:.1} s",
                    started.elapsed().as_secs_f64()
                ),
            );
        }
        Arc::new(peaks)
    })
}

/// An audio file's last-written time and size when it was looked at (`peaks_store::stamp`).
type Stamp = Option<(i64, i64)>;

/// The waveform store, on the finder's thread.
enum Kept {
    /// Not opened yet: opened at the first pick.
    NotYet,
    Open(PeakStore),
    /// It couldn't be opened (said once in the log): not tried again until the app starts again.
    Never,
}

thread_local! {
    /// The waveform store, opened on the finder's thread at its first pick and kept there.
    static STORE: RefCell<Kept> = const { RefCell::new(Kept::NotYet) };
}

/// The save's audio files have been looked for: the clips whose files aren't here are marked so (in the picture and
/// the label under the mouse), and the page says how many, if their song is still the one picked.
fn samples_found(app: &AppWindow, asked: u64, found: Arc<HashMap<String, PathBuf>>) {
    let shown = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        if s.asked != asked {
            return None;
        }
        s.preview.as_mut()?.found = Some(found.clone());
        let view = s.view.as_mut()?;
        view.set_found(found.clone());
        let a = view.arrangement().clone();
        let notes = arr::notes(&a, Some(&found));
        Some((a, notes, view.hover()))
    });
    let Some((a, notes, hover)) = shown else { return };
    let data = app.global::<ArrangementData>();
    show_hover(&data, hover);
    if show_notes(&data, &a, notes) {
        redraw(app);
    }
}

/// The waveforms came: drawn, if their song is still the one picked.
fn waves_arrived(app: &AppWindow, asked: u64, peaks: Arc<HashMap<String, Arc<Peaks>>>) {
    let current = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.asked != asked {
            return false;
        }
        s.peaks = peaks.clone();
        if let Some(v) = s.view.as_mut() {
            v.set_peaks(peaks);
        }
        true
    });
    if current {
        redraw(app);
    }
}

/// Shows the project's view at `index` (the FL playlist, or as it opens in Bitwig), fitted to the width.
fn pick_view(app: &AppWindow, index: usize) {
    let data = app.global::<ArrangementData>();
    let shown = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let p = s.preview.as_ref()?;
        // Measured with the views on the reader's thread: here it's only copied (a song can have millions of notes).
        let (a, measured) = p.view(index).map(|(a, m)| (a.clone(), m.clone()))?;
        let mut view = match &p.found {
            Some(found) => View::measured(a.clone(), &measured, found.clone()),
            None => View::measured(a.clone(), &measured, Arc::default()).looking_for_files(),
        };
        let notes = arr::notes(&a, p.found.as_deref());
        view.set_peaks(s.peaks.clone());
        view.resize(s.size.0, s.size.1);
        view.set_names_width(s.names);
        s.view = Some(view);
        Some((a, measured, notes))
    });
    let Some((a, measured, notes)) = shown else { return };
    crate::arrangement_play::shown(app, Some(a.clone()));
    crate::arrangement_play::view_moved(app);
    data.set_view(i32::try_from(index).unwrap_or(0));
    data.set_summary(measured.summary.as_str().into());
    data.set_brief(measured.brief.as_str().into());
    if show_notes(&data, &a, notes) {
        redraw(app);
    }
}

/// Puts a view's notes under its picture; or, for a view with nothing to draw, the reason in the picture's place.
/// Whether there's a picture to draw.
fn show_notes(data: &ArrangementData, a: &mo_formats::arrangement::Arrangement, notes: Vec<String>) -> bool {
    if a.lanes.is_empty() {
        let why = notes.join(" ");
        data.set_notes(ModelRc::default());
        data.set_message(if why.is_empty() {
            "Nothing has been placed in this arrangement yet.".into()
        } else {
            why.into()
        });
        return false;
    }
    data.set_notes(strings(notes.into_iter()));
    data.set_message(SharedString::new());
    true
}

// ---- Dragging a clip or a track out to a DAW (`drag.rs`) ---------------------------------------------------------
//
// A clip, or a whole track by its name, goes out as a MIDI file of its notes (written to Temp) and its audio clips'
// samples. The left button drags those; on empty space it moves the view, and the right or middle button moves the view
// anywhere.

/// Drags `pick` out of the app: dims it where it is, and makes what it carries (a MIDI file in Temp for its notes)
/// while the drag gets going.
fn drag_out(app: &AppWindow, pick: mo_app::drag_out::Pick) {
    let Some((make, at)) = STATE.with(|s| {
        let s = s.borrow();
        let v = s.view.as_ref()?;
        Some((v.drag_out(pick), v.pick_box(pick)))
    }) else {
        return;
    };
    let under_way = crate::drag::start(
        app,
        crate::drag::Drag {
            make: Box::new(move |_| {
                make()?.write(&std::env::temp_dir()).map_err(|e| format!("Couldn't write the MIDI file in Temp: {e}."))
            }),
            done: Box::new(|app, outcome| {
                app.global::<ArrangementData>().set_lifted(false);
                if outcome == crate::drag::Outcome::Landed {
                    crate::drag::glow(app, |app, on| app.global::<ArrangementData>().set_landed(on));
                }
            }),
        },
    );
    let data = app.global::<ArrangementData>();
    data.set_hover_text(SharedString::new());
    if let Some(at) = at.filter(|_| under_way) {
        lift(&data, at);
        data.set_landed(false);
        data.set_lifted(true);
    }
}

/// Puts the dimming and the landing glow over `at` (x, y, width, height on the view).
fn lift(data: &ArrangementData, (x, y, w, h): (f64, f64, f64, f64)) {
    data.set_lifted_x(x as f32);
    data.set_lifted_y(y as f32);
    data.set_lifted_width(w as f32);
    data.set_lifted_height(h as f32);
}

/// For the screenshots: the clip or track at `x`, `y` on the view as it looks while it's dragged out, or once it has
/// landed, without dragging anything; and what its card shows (no files: nothing is written). None when there's
/// nothing there to drag.
pub fn show_lifted(app: &AppWindow, x: f32, y: f32, landed: bool) -> Option<mo_app::drag_out::Payload> {
    let found = STATE.with(|s| {
        let s = s.borrow();
        let v = s.view.as_ref()?;
        let pick = v.pick_at(f64::from(x), f64::from(y))?;
        Some((v.pick_box(pick)?, v.drag_out(pick)))
    });
    let data = app.global::<ArrangementData>();
    if let Some((at, _)) = &found {
        lift(&data, *at);
    }
    data.set_lifted(found.is_some() && !landed);
    data.set_landed(found.is_some() && landed);
    let out = (found?.1)().ok()?;
    Some(mo_app::drag_out::Payload {
        files: Vec::new(),
        cards: out.cards,
        caption: out.caption,
        numbered: out.numbered,
    })
}

/// Changes what the view knows and draws it again.
fn change(weak: &slint::Weak<AppWindow>, f: impl FnOnce(&mut State)) {
    let Some(app) = weak.upgrade() else { return };
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        f(&mut s);
        let size = s.size;
        if let Some(v) = s.view.as_mut() {
            v.resize(size.0, size.1);
        }
    });
    redraw(&app);
    crate::arrangement_play::view_moved(&app);
}

/// Puts the playhead at `beat` on the view, or takes it away (none, or a beat out of sight). With `follow`, a beat
/// gone past the view's right edge brings the view a page on, as a DAW follows its playhead.
pub fn place_playhead(app: &AppWindow, beat: Option<f64>, follow: bool) {
    let (x, moved) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let (Some(v), Some(beat)) = (s.view.as_mut(), beat) else { return (None, false) };
        let moved = follow && !v.dragging() && v.follow(beat);
        (v.x_at(beat), moved)
    });
    let data = app.global::<ArrangementData>();
    data.set_playhead_shown(x.is_some());
    if let Some(x) = x {
        data.set_playhead_x(x as f32);
    }
    if moved {
        redraw(app);
    }
}

/// Play was pressed: the view follows the playhead again, wherever you moved it ([`View::follow`]).
pub fn follow_again() {
    STATE.with(|s| {
        if let Some(v) = s.borrow_mut().view.as_mut() {
            v.follow_again();
        }
    });
}

/// Tells the view what the mouse did, shows what's under it now, and draws it again when `f` says the picture changed.
fn with_view(weak: &slint::Weak<AppWindow>, f: impl FnOnce(&mut View) -> bool) {
    let Some(app) = weak.upgrade() else { return };
    let done = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let v = s.view.as_mut()?;
        let changed = f(v);
        Some((changed, v.dragging(), v.hover()))
    });
    let Some((changed, dragging, hover)) = done else { return };
    let data = app.global::<ArrangementData>();
    data.set_dragging(dragging);
    show_hover(&data, hover);
    if changed {
        redraw(&app);
    }
    crate::arrangement_play::view_moved(&app);
}

fn show_hover(data: &ArrangementData, hover: Option<Hover>) {
    match hover {
        Some(h) => {
            data.set_hover_x(h.x as f32);
            data.set_hover_y(h.y as f32);
            data.set_hover_text(h.text.into());
        }
        None => data.set_hover_text(SharedString::new()),
    }
}

/// Asks for a picture of the view as it is now: for the graphics card when there's one to draw on.
fn redraw(app: &AppWindow) {
    let scale = f64::from(app.window().scale_factor());
    let job = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let view = s.view.clone()?;
        (view.width >= 1.0 && view.height >= 1.0).then_some(())?;
        s.pictures += 1;
        Some((s.asked, s.pictures, view, s.palette?, scale, s.here))
    });
    let Some((asked, number, view, palette, scale, here)) = job else { return };
    if here {
        drawn(app, asked, None, Picture::new(view.frame(&palette, scale), scale, false));
        return;
    }
    let on_card = usable_card().is_some();
    DRAWER.with(|slot| {
        if let Some(drawer) = slot.borrow().as_ref() {
            drawer.ask((asked, number, view, palette, scale, on_card));
        }
    });
}

/// The graphics card to draw the arrangement on, when there's one it can draw on: not one that refused to. The
/// screenshots never ask (they draw here, on the processor).
fn usable_card() -> Option<(gpu::Gpu, u64)> {
    CARD.with(|c| c.borrow().card())
}

/// A graphics card was handed over (the window is up): the painter is set up on it, away from
/// the window's thread, and the arrangement is drawn again on it once it's ready (by the processor until then).
pub fn graphics_ready(app: &AppWindow) {
    gpu::prepare(app, "Arrangement", &CARD, |gpu| Canvas::new(&gpu.device, &gpu.queue, Kind::Picture), redraw);
    redraw(app);
}

/// The card went (the window closed): the painter goes with it, at once, even as the window
/// itself goes.
pub fn card_gone() {
    CARD.with(|c| c.borrow_mut().gone());
}

/// The card went: the picture made on it isn't shown any more. It's drawn again on the next card, or on the processor.
pub fn graphics_gone(app: &AppWindow) {
    let weak = app.as_weak();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<ArrangementData>().set_picture(Image::default());
            redraw(&app);
        }
    });
}

/// What the arrangement's steps on the window's thread are called in the freeze lines.
const STEPS: canvas::Steps = canvas::Steps {
    set_up: "Arrangement: set up the GPU painter",
    draw: "Arrangement: draw on the GPU",
    show: "Arrangement: show the CPU picture",
};

/// A worked out view, ready for the window: made on the drawing thread.
struct Picture {
    drawing: canvas::Drawing,
    header: Vec<ArrLabel>,
    timeline: Vec<ArrLabel>,
    ruler: Vec<ArrLabel>,
    header_width: f32,
    ruler_height: f32,
}

impl Picture {
    fn new(frame: Frame, scale: f64, on_card: bool) -> Picture {
        let Frame { scene, labels, header_width, ruler_height, .. } = frame;
        let drawing = canvas::Drawing::new(&scene, scale, on_card);
        let (mut header, mut timeline, mut ruler) = (Vec::new(), Vec::new(), Vec::new());
        for l in labels {
            let (kind, muted) = kind(l.style);
            let line = ArrLabel {
                x: l.x as f32,
                y: l.y as f32,
                width: l.width as f32,
                height: l.height as f32,
                text: l.text.into(),
                kind,
                muted,
            };
            match l.area {
                Area::Header => header.push(line),
                Area::Timeline => timeline.push(line),
                Area::Ruler => ruler.push(line),
            }
        }
        Picture {
            drawing,
            header,
            timeline,
            ruler,
            header_width: header_width as f32,
            ruler_height: ruler_height as f32,
        }
    }
}

/// A picture has been worked out (picture `number`, or here and now): drawn on the card if it's for the card, and put
/// on the page with its words, unless another song has been picked since or a newer picture is on its way already.
fn drawn(app: &AppWindow, asked: u64, number: Option<u64>, picture: Picture) {
    if STATE.with(|s| s.borrow().asked != asked) || number.is_some_and(|n| n < SENT.load(Ordering::Relaxed)) {
        return;
    }
    let data = app.global::<ArrangementData>();
    match canvas::show(picture.drawing, &CARD, &STEPS) {
        Ok(Some(image)) => data.set_picture(image),
        // The card went since this was asked for: drawn again, on the processor.
        Ok(None) => {
            redraw(app);
            return;
        }
        Err(e) => {
            log::error(
                "Arrangement",
                &format!("The graphics card couldn't draw the arrangement, so the processor does: {e}"),
            );
            redraw(app);
            return;
        }
    }
    let _doing = crate::watchdog::doing("Arrangement: place the words");
    data.set_header_width(picture.header_width);
    data.set_ruler_height(picture.ruler_height);
    WORDS.with(|w| {
        canvas::refill(&w.header, picture.header);
        canvas::refill(&w.timeline, picture.timeline);
        canvas::refill(&w.ruler, picture.ruler);
    });
    // What's under the mouse now, which may have moved on since this picture was asked for.
    show_hover(&data, STATE.with(|s| s.borrow().view.as_ref().and_then(View::hover)));
}

/// A label's look, and whether it's greyed out.
fn kind(style: Style) -> (ArrKind, bool) {
    match style {
        Style::Lane { group: true, muted, .. } => (ArrKind::Group, muted),
        Style::Lane { small: true, muted, .. } => (ArrKind::Automation, muted),
        Style::Lane { muted, .. } => (ArrKind::Lane, muted),
        Style::Detail => (ArrKind::Detail, false),
        Style::Bar => (ArrKind::Bar, false),
        Style::Marker => (ArrKind::Marker, false),
        Style::Clip => (ArrKind::Clip, false),
        Style::Small => (ArrKind::Small, false),
    }
}

fn strings(items: impl Iterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.map(SharedString::from).collect::<Vec<_>>()))
}

/// A made-up arrangement for the screenshots: names and notes invented here (rule 4).
pub fn sample_preview() -> Preview {
    use mo_formats::arrangement::{
        Arrangement, AudioPart, LaneKind, PreviewClip, PreviewLane, PreviewMarker, PreviewNote, PreviewPoint,
    };
    let note = |start: f64, key: u8, length: f64| PreviewNote {
        start,
        length,
        key,
        velocity: 48000,
        ..PreviewNote::default()
    };
    let pattern = |name: &str, start: f64, length: f64, notes: Vec<PreviewNote>| PreviewClip {
        name: name.into(),
        start,
        length,
        notes,
        ..PreviewClip::default()
    };
    let beat = |bar: f64| bar * 4.0;
    let mut drums = PreviewLane::new("Drums", LaneKind::Group);
    drums.colour = Some(0xE0645A);
    let mut kick = PreviewLane::new("Kick", LaneKind::Instrument);
    kick.depth = 1;
    kick.detail = "FPC".into();
    kick.colour = Some(0xE0645A);
    let kicks: Vec<_> = (0..16).map(|i| note(i as f64, 36, 0.5)).collect();
    kick.clips = (0..6).map(|i| pattern("Kick", beat(8.0 + i as f64 * 4.0), 16.0, kicks.clone())).collect();
    let mut hats = PreviewLane::new("Hats", LaneKind::Instrument);
    hats.depth = 1;
    hats.detail = "FPC".into();
    hats.colour = Some(0xE89A5A);
    let hat: Vec<_> = (0..32).map(|i| note(i as f64 * 0.5, 42 + (i % 2) as u8 * 4, 0.25)).collect();
    hats.clips = (0..5).map(|i| pattern("Hats", beat(12.0 + i as f64 * 4.0), 16.0, hat.clone())).collect();
    let mut bass = PreviewLane::new("Bass", LaneKind::Instrument);
    bass.detail = "Serum".into();
    bass.colour = Some(0x5EA8FF);
    let line: Vec<_> =
        [36u8, 36, 43, 41, 36, 39, 43, 34].iter().enumerate().map(|(i, k)| note(i as f64 * 2.0, *k, 1.5)).collect();
    bass.clips = (0..4).map(|i| pattern("Bass line", beat(16.0 + i as f64 * 4.0), 16.0, line.clone())).collect();
    let mut keys = PreviewLane::new("Keys", LaneKind::Instrument);
    keys.detail = "Keyscape".into();
    keys.colour = Some(0x9B7BFF);
    let chords: Vec<_> = [[60u8, 64, 67], [57, 60, 64], [62, 65, 69], [59, 62, 67]]
        .iter()
        .enumerate()
        .flat_map(|(i, c)| c.iter().map(move |k| note(i as f64 * 4.0, *k, 3.5)))
        .collect();
    keys.clips = vec![
        pattern(
            "Intro chords",
            0.0,
            beat(8.0),
            [chords.clone(), chords.iter().map(|n| PreviewNote { start: n.start + 16.0, ..*n }).collect()].concat(),
        ),
        pattern("Chords", beat(16.0), beat(8.0), chords.clone()),
        PreviewClip { muted: true, ..pattern("Chords (old)", beat(24.0), beat(4.0), chords.clone()) },
    ];
    let mut vox = PreviewLane::new("Vocal", LaneKind::Audio);
    vox.colour = Some(0x4ACB8B);
    let take = |name: &str, path: &str, start: f64, length: f64| PreviewClip {
        name: name.into(),
        start,
        length,
        audio: vec![AudioPart {
            path: path.into(),
            start: 0.0,
            length,
            from: 0.0,
            seconds_per_beat: Some(0.5),
            whole_file_beats: None,
            reversed: false,
            ..Default::default()
        }],
        ..PreviewClip::default()
    };
    // The first take's file is on this computer (its waveform is `sample_peaks`); the second's isn't.
    vox.clips = vec![
        take("Vocal take 3", SAMPLE_TAKE, beat(16.0), beat(8.0)),
        take("Vocal take 1", r"C:\Made up\Vocal take 1.wav", beat(26.0), beat(6.0)),
    ];
    let mut cutoff = PreviewLane::new("Filter cutoff", LaneKind::Automation);
    cutoff.colour = Some(0xF2B33D);
    cutoff.clips = vec![PreviewClip {
        name: "Cutoff".into(),
        start: 0.0,
        length: beat(16.0),
        points: vec![
            PreviewPoint { beat: 0.0, value: 0.1 },
            PreviewPoint { beat: beat(6.0), value: 0.35 },
            PreviewPoint { beat: beat(8.0), value: 0.2 },
            PreviewPoint { beat: beat(15.5), value: 0.95 },
            PreviewPoint { beat: beat(16.0), value: 0.6 },
        ],
        ..PreviewClip::default()
    }];
    let playlist = Arrangement {
        view: "FL Studio playlist",
        tempo: 128.0,
        signature: mo_formats::arrangement::TimeSignature::FOUR_FOUR,
        lanes: vec![drums, kick, hats, bass, keys, vox, cutoff],
        markers: vec![
            PreviewMarker { beat: 0.0, name: "Intro".into() },
            PreviewMarker { beat: beat(16.0), name: "Drop".into() },
            PreviewMarker { beat: beat(24.0), name: "Break".into() },
        ],
        notes: Vec::new(),
    };
    let mut bitwig = playlist.clone();
    bitwig.view = "As it opens in Bitwig";
    let found = HashMap::from([(SAMPLE_TAKE.to_owned(), PathBuf::from(SAMPLE_TAKE))]);
    Preview::new(vec![Arc::new(playlist), Arc::new(bitwig)], Some(Arc::new(found)))
}

/// The made-up song's vocal take that's on this computer.
const SAMPLE_TAKE: &str = r"C:\Made up\Vocal take 3.wav";

/// A made-up waveform for the made-up song's vocal take (rule 4: no real sound): sixteen seconds of phrases that swell
/// and fade, as `Peaks::of` would boil a file down.
pub fn sample_peaks() -> Arc<HashMap<String, Arc<Peaks>>> {
    let step = 0.005;
    let values = (0..3200)
        .map(|i| {
            let t = f64::from(i) * step;
            // A phrase every two seconds, louder in the middle of each, with a little wobble.
            let phrase = (t % 2.0) / 2.0;
            let swell = (phrase * std::f64::consts::PI).sin().powf(0.7);
            let wobble = 0.75 + 0.25 * (t * 37.0).sin() * (t * 11.0).cos();
            (swell * wobble * if phrase > 0.9 { 0.1 } else { 0.95 }) as f32
        })
        .collect();
    let peaks = Peaks::new(16.0, step, values);
    Arc::new(HashMap::from([(SAMPLE_TAKE.to_owned(), Arc::new(peaks))]))
}

/// Shows waveforms already worked out: for the screenshots.
pub fn show_peaks(app: &AppWindow, peaks: Arc<HashMap<String, Arc<Peaks>>>) {
    let asked = STATE.with(|s| s.borrow().asked);
    waves_arrived(app, asked, peaks);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::testing::{card, read_back};
    use mo_app::themes::Look;
    use slint::wgpu_30::wgpu;

    /// Draws the made-up song on whatever graphics card there is (a software one will do) and on the processor, in a
    /// few views (fitted, zoomed in on the vocal's waveform, every lane squeezed in, on Paper, at 1, 1.5 and 2 pixels
    /// to a point), and checks the two pictures agree: the same shapes in the same places, differing only a little at
    /// soft edges. With ARRANGEMENT_GPU_LOOK set to a folder, writes both pictures and their difference there, to judge
    /// by eye. With ARRANGEMENT_GPU_TIME set, times the card's frames too (a software card's time is the processor's).
    #[test]
    #[ignore]
    fn the_card_draws_what_the_processor_draws() {
        let Some((device, queue)) = card() else {
            eprintln!("No graphics card here, not even a software one: nothing to compare");
            return;
        };
        let out = std::env::var("ARRANGEMENT_GPU_LOOK").ok();
        let timed = std::env::var("ARRANGEMENT_GPU_TIME").is_ok();
        let mut canvas = Canvas::new(&device, &queue, Kind::Picture);
        let preview = sample_preview();
        let peaks = sample_peaks();
        let graphite = Palette::from_look(&Look::from_settings(None, None));
        let paper = Palette::from_look(&Look::from_settings(Some("Paper"), None));
        type Setup = fn(&mut View);
        let views: [(&str, Palette, f64, Setup); 6] = [
            ("fitted", graphite, 1.0, |_| {}),
            ("fitted-2x", graphite, 2.0, |_| {}),
            ("zoomed-1.5x", graphite, 1.5, |v| v.wheel(560.0, 0.0, 6.0, true, false)),
            ("squeezed", graphite, 1.0, |v| v.double_click()),
            ("paper", paper, 1.0, |_| {}),
            ("paper-zoomed-2x", paper, 2.0, |v| v.wheel(560.0, 0.0, 6.0, true, false)),
        ];
        for (name, palette, scale, setup) in views {
            let mut view = View::new(preview.views()[0].clone(), preview.found.clone().unwrap_or_default());
            view.set_peaks(peaks.clone());
            view.resize(900.0, 300.0);
            setup(&mut view);
            let frame = view.frame(&palette, scale);
            let size = frame.scene.pixel_size(scale);
            let cpu = frame.scene.paint(scale);
            let bytes = frame.scene.pack(scale);
            let picture = canvas.draw(size, scale as f32, frame.scene.background, &bytes, 0.0);
            let gpu = read_back(&device, &queue, &picture);
            assert_eq!((gpu.width(), gpu.height()), (cpu.width(), cpu.height()), "{name}");
            // How far apart each pixel is: the most any of its colours differs.
            let mut diff = image::RgbaImage::new(gpu.width(), gpu.height());
            let (mut off, mut far, mut most) = (0usize, 0usize, 0u8);
            for (x, y, g) in gpu.enumerate_pixels() {
                let c = cpu.pixel(x, y).expect("inside");
                let d = [g[0].abs_diff(c.red()), g[1].abs_diff(c.green()), g[2].abs_diff(c.blue())];
                let d = d.into_iter().max().unwrap_or(0);
                most = most.max(d);
                off += usize::from(d > 8);
                far += usize::from(d > 64);
                diff.put_pixel(x, y, image::Rgba([d.saturating_mul(4), d.saturating_mul(4), d.saturating_mul(4), 255]));
            }
            let pixels = (gpu.width() * gpu.height()) as usize;
            eprintln!(
                "{name}: {} shapes, {off} of {pixels} pixels differ by more than 8, {far} by more than 64, at most {most}",
                frame.scene.shapes.len()
            );
            if let Some(out) = &out {
                gpu.save(format!("{out}/arrangement-{name}-card.png")).expect("saved");
                let cpu_png =
                    image::RgbaImage::from_raw(cpu.width(), cpu.height(), cpu.data().to_vec()).expect("same size");
                cpu_png.save(format!("{out}/arrangement-{name}-processor.png")).expect("saved");
                diff.save(format!("{out}/arrangement-{name}-difference.png")).expect("saved");
            }
            if timed {
                let started = std::time::Instant::now();
                for _ in 0..20 {
                    let _ = canvas.draw(size, scale as f32, frame.scene.background, &bytes, 0.0);
                    device.poll(wgpu::PollType::wait_indefinitely()).expect("the card finishes");
                }
                let card = started.elapsed().as_secs_f64() * 1000.0 / 20.0;
                let started = std::time::Instant::now();
                for _ in 0..20 {
                    let _ = frame.scene.paint(scale);
                }
                let processor = started.elapsed().as_secs_f64() * 1000.0 / 20.0;
                eprintln!("TIMING {name}: {card:.2} ms on the card, {processor:.2} ms on the processor");
            }
            // Sharp shapes fill the same pixels on both. Soft edges are worked out a little differently by each, so a
            // few pixels along them differ a little; a pixel far out is a shape in the wrong place or colour.
            assert_eq!(far, 0, "{name}: {far} pixels differ by more than 64");
            assert!(off * 50 <= pixels, "{name}: {off} pixels differ by more than 8");
        }
    }
}
