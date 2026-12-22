//! A part picked on the picked sound's card (the 1.1 plan's light sample edits): a press and drag across its waveform
//! picks one, its edges snapping to the sound's hits (Shift: no snap). The part is what Play plays, and what the card's
//! handle carries out of the app (Ctrl as it's pressed: the whole file) as a copy in the export folder's
//! `Edited sounds` ([`mo_app::edit_copy`]); a press inside it that moves carries it out too. Esc, a click outside it
//! or picking another sound lets it go. The original is never changed (rule 2).
//!
//! The hits are found once the mouse comes over the waveform (or presses on it), on a thread of their own (rule 12),
//! and kept for the last few sounds.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;

use mo_app::background::Newest;
use mo_app::sound_part::{length_text, marks, snap_to};
use mo_app::{edit_copy, log};
use mo_audio::hits::USUAL_RISE_DB;
use slint::{ComponentHandle, SharedString};

use super::PAGE;
use crate::{AppWindow, SoundsData};

/// How many sounds' hits are kept: a few hundred places each at the most.
const KEEP: usize = 16;

/// A part picked: whose (the sound's id), and from and to, 0 to 1 of the way through its waveform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Part {
    pub id: i64,
    pub from: f64,
    pub to: f64,
}

/// Which sound, and which file it was: its id, and when its file was last changed as the list says. A file replaced
/// since has hits of its own.
type Which = (i64, NaiveDateTime);

/// How long a sound whose hits couldn't be found waits before they're looked for again (its drive may be away).
const RETRY_AFTER: Duration = Duration::from_secs(2);

/// The hits of a sound to find: whose, from which file.
struct Job {
    which: Which,
    path: PathBuf,
    window: slint::Weak<AppWindow>,
}

thread_local! {
    static PART: Cell<Option<Part>> = const { Cell::new(None) };
    /// The sound whose waveform was last pressed on: a part picked on it goes to it alone, not to another sound picked
    /// while the button was still down (by the arrow keys).
    static PRESSED: Cell<Option<i64>> = const { Cell::new(None) };
    /// Each sound's hits found, as places from 0 to 1 of the way through it (those that rise by [`USUAL_RISE_DB`] or
    /// more), the newest last.
    static KEPT: RefCell<VecDeque<(Which, Arc<[f64]>)>> = const { RefCell::new(VecDeque::new()) };
    /// The sound whose hits were asked for last, so the mouse coming over its waveform again doesn't ask again.
    static ASKED: Cell<Option<Which>> = const { Cell::new(None) };
    /// The sound whose hits couldn't be found last, and when.
    static FAILED: Cell<Option<(Which, Instant)>> = const { Cell::new(None) };
    /// The thread that finds them, started at the first ask.
    static READER: RefCell<Option<Newest<Job>>> = const { RefCell::new(None) };
}

pub(super) fn wire(app: &AppWindow) {
    let data = app.global::<SoundsData>();
    let weak = app.as_weak();
    data.on_pick_part(move |from, to| {
        if let Some(app) = weak.upgrade() {
            pick(&app, f64::from(from), f64::from(to));
        }
    });
    data.on_snap_part(snap);
    let weak = app.as_weak();
    data.on_wants_hits(move || {
        if let Some(app) = weak.upgrade() {
            ask_hits(&app);
        }
    });
    let weak = app.as_weak();
    data.on_part_pressed(move || {
        PRESSED.set(picked().map(|(id, _)| id));
        if let Some(app) = weak.upgrade() {
            ask_hits(&app);
        }
    });
}

/// The picked sound's id, and how long it lasts (0 when that isn't known yet).
fn picked() -> Option<(i64, f64)> {
    PAGE.with(|p| {
        let p = p.borrow();
        let s = p.picked.and_then(|at| p.list.sound(at))?;
        Some((s.id, s.analysis.as_ref().map_or(0.0, |a| a.seconds)))
    })
}

/// The picked sound and its file as the list has it now.
fn picked_file() -> Option<Which> {
    PAGE.with(|p| {
        let p = p.borrow();
        p.picked.and_then(|at| p.list.sound(at)).map(|s| (s.id, s.added))
    })
}

/// The part picked on the sound `id`'s card, if one is.
pub(super) fn of(id: i64) -> Option<Part> {
    PART.get().filter(|p| p.id == id)
}

/// The part picked on the picked sound's card, in seconds into it, if one is.
pub(super) fn picked_seconds() -> Option<(f64, f64)> {
    let (id, seconds) = picked()?;
    let part = of(id)?;
    Some((part.from * seconds, part.to * seconds))
}

/// Picks the part of the picked sound from `from` to `to` (0 to 1 of the way through), or lets it go when it's too
/// short to be one (`pick-part(0, 0)`). Only on the sound whose waveform was pressed on: another sound picked while the
/// button was down keeps what it had.
fn pick(app: &AppWindow, from: f64, to: f64) {
    let Some((id, seconds)) = picked() else { return };
    if PRESSED.get() != Some(id) {
        return;
    }
    let (from, to) = (from.min(to).clamp(0.0, 1.0), from.max(to).clamp(0.0, 1.0));
    let part = ((to - from) * seconds >= edit_copy::LEAST_PART_SECONDS).then_some(Part { id, from, to });
    PART.set(part);
    show(app);
    super::edit_strip::card_part_changed(app);
}

/// Lets the part go. Whether one was on show on the card (Esc's step): a part of a sound that's no longer picked (the
/// sounds were read again, say) goes without a word.
pub(super) fn let_go(app: &AppWindow) -> bool {
    let shown = picked().and_then(|(id, _)| of(id)).is_some();
    if PART.take().is_some() {
        show(app);
        super::edit_strip::card_part_changed(app);
    }
    shown
}

/// Forgets the part picked, with no sound picked any more (the sounds were read again).
pub(super) fn forget() {
    PART.set(None);
}

/// The sound `id` has been picked: another sound's part goes, and its hits show if they've been found.
pub(super) fn sound_picked(app: &AppWindow, id: i64) {
    if PART.get().is_some_and(|p| p.id != id) {
        PART.set(None);
    }
    show(app);
}

/// Shows the part picked (none, unless it's the picked sound's) and the picked sound's hits on its card.
fn show(app: &AppWindow) {
    let data = app.global::<SoundsData>();
    let picked = picked();
    let part = picked.and_then(|(id, seconds)| of(id).map(|p| (p, seconds)));
    match part {
        Some((p, seconds)) => {
            data.set_part_from(p.from as f32);
            data.set_part_to(p.to as f32);
            data.set_part_text(length_text((p.to - p.from) * seconds).into());
        }
        None => {
            data.set_part_from(0.0);
            data.set_part_to(0.0);
            data.set_part_text(SharedString::new());
        }
    }
    let hits = picked_file().and_then(kept);
    data.set_part_hits(hits.map_or_else(SharedString::new, |h| marks(&h).into()));
}

/// The sound `which`'s hits, once found.
fn kept(which: Which) -> Option<Arc<[f64]>> {
    KEPT.with(|k| k.borrow().iter().find(|(w, _)| *w == which).map(|(_, at)| Arc::clone(at)))
}

/// Keeps `at` as the sound `which`'s hits, the newest, in place of its older file's, letting the oldest go past
/// [`KEEP`].
fn keep(which: Which, at: Arc<[f64]>) {
    KEPT.with(|k| {
        let mut k = k.borrow_mut();
        k.retain(|((id, _), _)| *id != which.0);
        k.push_back((which, at));
        while k.len() > KEEP {
            k.pop_front();
        }
    });
}

/// Where a part's edge goes with the mouse at `at` (0 to 1 of the way through the picked sound): on the nearest of its
/// hits no further away than `within`, else at `at` (and always with `within` 0: Shift).
fn snap(at: f32, within: f32) -> f32 {
    let Some(hits) = picked_file().and_then(kept) else { return at };
    snap_to(&hits, f64::from(at), f64::from(within)) as f32
}

/// Whether the sound `which`'s hits are to be looked for: not when they're kept or being found, nor when they
/// couldn't be a moment ago.
fn to_find(which: Which) -> bool {
    let failed = FAILED.get().is_some_and(|(w, at)| w == which && at.elapsed() < RETRY_AFTER);
    kept(which).is_none() && ASKED.get() != Some(which) && !failed
}

/// The look for the sound `which`'s hits is back. When it failed (`at` none) nothing is kept, so they're looked for
/// again the next time the mouse comes over its waveform: its drive may only have been away for a moment.
fn found(which: Which, at: Option<Arc<[f64]>>) {
    match at {
        Some(at) => keep(which, at),
        None => FAILED.set(Some((which, Instant::now()))),
    }
    if ASKED.get() == Some(which) {
        ASKED.set(None);
    }
}

/// Finds the picked sound's hits, unless they're kept or being found, or it's too long to have them
/// ([`edit_copy::HITS_MOST_SECONDS`]).
fn ask_hits(app: &AppWindow) {
    let (Some((_, seconds)), Some(which)) = (picked(), picked_file()) else { return };
    if seconds <= 0.0 || seconds > edit_copy::HITS_MOST_SECONDS || !to_find(which) {
        return;
    }
    let Some(path) = PAGE.with(|p| {
        let p = p.borrow();
        p.picked.and_then(|at| p.list.sound(at)).map(|s| PathBuf::from(&s.path))
    }) else {
        return;
    };
    // The screenshots have no event loop to send them back with.
    if super::HERE.with(|h| *h.borrow()) {
        return;
    }
    ASKED.set(Some(which));
    let job = Job { which, path, window: app.as_weak() };
    READER.with(|r| {
        let mut r = r.borrow_mut();
        if r.is_none() {
            match Newest::start("Find hits", find) {
                Ok(reader) => *r = Some(reader),
                Err(e) => {
                    log::warning("Sounds", &format!("Couldn't start finding a sound's hits: {e}"));
                    ASKED.set(None);
                    return;
                }
            }
        }
        if let Some(reader) = r.as_ref() {
            reader.ask(job);
        }
    });
}

/// Finds a sound's hits, on the reader's thread, and hands them to the card.
fn find(job: Job) {
    let Job { which, path, window } = job;
    let at: Option<Arc<[f64]>> = match edit_copy::hits_of(&path) {
        Ok(hits) if hits.seconds > 0.0 => Some(
            hits.at
                .iter()
                .filter(|(_, rise)| *rise >= USUAL_RISE_DB)
                .map(|(at, _)| (at / hits.seconds).clamp(0.0, 1.0))
                .collect(),
        ),
        Ok(_) => Some(Arc::default()),
        Err(why) => {
            // Until they're found, a part is picked without snapping.
            log::warning("Sounds", &format!("Couldn't find the hits: {why}"));
            None
        }
    };
    let _ = slint::invoke_from_event_loop(move || {
        found(which, at);
        if let Some(app) = window.upgrade() {
            show(&app);
        }
    });
}

/// For the screenshots: the picked sound's hits, at `at` (0 to 1), as if they'd been found.
pub fn hits_for_screens(app: &AppWindow, at: &[f64]) {
    if let Some(which) = picked_file() {
        keep(which, at.into());
        show(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_file_or_a_failed_look_has_its_hits_found_again() {
        let day = |d: u32| {
            chrono::NaiveDate::from_ymd_opt(2026, 12, d).and_then(|d| d.and_hms_opt(9, 0, 0)).unwrap_or_default()
        };
        let (first, second) = ((7, day(1)), (7, day(2)));
        ASKED.set(Some(first));
        assert!(!to_find(first), "being found");
        found(first, Some([0.0, 0.5].into()));
        assert!(!to_find(first) && kept(first).is_some());
        // The file is another one now: the old one's hits aren't its.
        assert!(kept(second).is_none() && to_find(second));
        // Its drive is away for a moment: nothing is kept, and it's only not tried again straight away.
        ASKED.set(Some(second));
        found(second, None);
        assert!(kept(second).is_none() && !to_find(second));
        FAILED.set(Some((second, Instant::now().checked_sub(RETRY_AFTER).unwrap())));
        assert!(to_find(second));
        found(second, Some([0.0, 0.25].into()));
        assert_eq!(kept(second).as_deref(), Some(&[0.0, 0.25][..]));
        assert!(kept(first).is_none(), "one sound, one list of hits");
    }
}
