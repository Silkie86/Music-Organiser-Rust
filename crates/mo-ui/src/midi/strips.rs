//! The small pictures of the notes on the MIDI list's lines. The list is read without its parts' notes, so each line's
//! are read as it shows: those asked for in one turn of the event loop are read together, away from the window's
//! thread, and what their picture needs is kept for the next time they show.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mo_app::note_strip::{self, Paint, Shape};
use mo_app::{background, log};
use mo_midi::store::MidiStore;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use super::{NotesFrom, PAGE, notes_of};
use crate::{AppWindow, MidiData};

/// How many shapes are kept: many screens of lines, a few megabytes at most. Past that the one kept longest goes first.
const KEEP: usize = 2048;

/// How long asks wait after a read failed, so an index that can't be read isn't tried again in every frame.
const RETRY_AFTER: Duration = Duration::from_secs(2);

/// How many times a part that can't be read is asked for before its line goes without a picture (until the page shows
/// another index).
const TRIES: u8 = 3;

/// What a shape is kept by: its notes' fingerprint, and how many bars they're spread over.
type Key = (String, i32);

/// A part whose shape is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    /// Its notes' fingerprint.
    hash: String,
    phrase_id: i64,
    bars: i32,
}

impl Asked {
    fn key(&self) -> Key {
        (self.hash.clone(), self.bars)
    }
}

/// Asks made in one turn of the event loop, of the index at `path`; `index` counts the indexes the page has shown.
struct Ask {
    index: u64,
    path: PathBuf,
    parts: Vec<Asked>,
}

/// The shapes kept, and those asked for.
#[derive(Default)]
struct Kept {
    shapes: HashMap<Key, Shape>,
    /// What's kept, the one kept longest first.
    order: VecDeque<Key>,
    /// Asked for and not back yet.
    asked: HashSet<Key>,
    /// How many times each part that couldn't be read was tried ([`TRIES`]).
    tries: HashMap<Key, u8>,
    /// Asked for in this turn of the event loop, all read together once it ends.
    queued: Vec<Asked>,
    /// When a read last failed, while asks wait ([`RETRY_AFTER`]).
    failed: Option<Instant>,
    /// Goes up with each index the page shows: an answer from the one before is let go.
    index: u64,
}

impl Kept {
    /// Asks for a part's shape, unless it's asked for already (or a read failed a moment ago): true when it's the
    /// first ask of this turn of the event loop, whose end then sends them all.
    fn ask(&mut self, part: Asked) -> bool {
        if self.failed.is_some_and(|at| at.elapsed() < RETRY_AFTER) || !self.asked.insert(part.key()) {
            return false;
        }
        self.queued.push(part);
        self.queued.len() == 1
    }

    /// Lets go of what was asked for in this turn: nothing would read it.
    fn drop_queued(&mut self) {
        for part in std::mem::take(&mut self.queued) {
            self.asked.remove(&part.key());
        }
    }

    /// The page shows another index: the same notes keep their shape (it's kept by their fingerprint and bars), and a part
    /// with none is looked for again, as are those asked of the index before.
    fn new_index(&mut self) {
        self.index += 1;
        self.asked.clear();
        self.queued.clear();
        self.tries.clear();
        self.failed = None;
        self.shapes.retain(|_, shape| !shape.is_empty());
        self.order.retain(|key| self.shapes.contains_key(key));
    }

    /// Keeps the shapes read of index number `index`: true when there's something new to show. A part that
    /// couldn't be read is asked for again as it shows, [`TRIES`] times in all; when none could, once [`RETRY_AFTER`]
    /// has passed.
    fn arrived(&mut self, index: u64, read: Vec<(Asked, Result<Shape, String>)>) -> bool {
        if index != self.index {
            return false;
        }
        let mut any = false;
        let mut wrong = None;
        for (part, shape) in read {
            let key = part.key();
            self.asked.remove(&key);
            match shape {
                Ok(shape) => {
                    self.tries.remove(&key);
                    self.keep(key, shape);
                    any = true;
                }
                Err(e) => {
                    wrong = Some(e);
                    let tries = self.tries.entry(key.clone()).or_default();
                    *tries += 1;
                    if *tries >= TRIES {
                        self.tries.remove(&key);
                        self.keep(key, Shape::default());
                    }
                }
            }
        }
        // Said once, until a read works again.
        if let Some(e) = wrong.as_ref().filter(|_| self.failed.is_none()) {
            log::warning("MIDI", &format!("Couldn't read the notes of a part on show: {e}"));
        }
        self.failed = (wrong.is_some() && !any).then(Instant::now);
        any
    }

    fn keep(&mut self, key: Key, shape: Shape) {
        if self.shapes.insert(key.clone(), shape).is_some() {
            return;
        }
        self.order.push_back(key);
        while self.order.len() > KEEP {
            if let Some(oldest) = self.order.pop_front() {
                self.shapes.remove(&oldest);
            }
        }
    }
}

thread_local! {
    static KEPT: RefCell<Kept> = RefCell::default();
    /// Hands asks to the thread that reads them, started at the first.
    static READER: RefCell<Option<mpsc::Sender<Ask>>> = const { RefCell::new(None) };
    static APP: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
}

/// Hands the lines their pictures.
pub(super) fn connect(app: &AppWindow) {
    APP.with(|a| *a.borrow_mut() = Some(app.as_weak()));
    app.global::<MidiData>().on_strip(|place, width, height, line, ink, tint, lit, _| {
        // More than any list is wide on any screen: a size worked out wrong mid-layout asks for no more than this.
        let paint = Paint {
            width: width.clamp(0, 4096) as usize,
            height: height.clamp(0, 512) as usize,
            line: line.max(1) as usize,
            colour: if lit { tint } else { ink }.as_argb_encoded() & 0xFF_FF_FF,
            alpha: if lit { 1.0 } else { 0.5 },
        };
        picture(place, paint).unwrap_or_default()
    });
}

/// The picture of the part at `place` in the index; none while its notes are read, or when it has none.
fn picture(place: i32, paint: Paint) -> Option<Image> {
    let pixels = PAGE.with(|p| {
        let p = p.borrow();
        let phrase = &p.cat.entry(usize::try_from(place).ok()?)?.phrase;
        KEPT.with(|k| {
            let mut k = k.borrow_mut();
            let part = Asked { hash: phrase.hash.to_string(), phrase_id: phrase.id, bars: phrase.bars };
            if let Some(shape) = k.shapes.get(&part.key()) {
                return (!shape.is_empty()).then(|| note_strip::paint(shape, paint));
            }
            // Made-up parts (the screenshots') have their notes at hand.
            if let Some(from @ NotesFrom::Made(_)) = &p.notes {
                let notes = notes_of(from, phrase.id, &phrase.hash, &mut None).unwrap_or_default();
                let shape = Shape::of(&notes, phrase.bars);
                let pixels = (!shape.is_empty()).then(|| note_strip::paint(&shape, paint));
                k.keep(part.key(), shape);
                return pixels;
            }
            // Sent once this turn of the event loop ends, with the others asked for meanwhile. Without an event loop
            // (nothing would ever come back), not asked for.
            if k.ask(part) && slint::invoke_from_event_loop(send_queued).is_err() {
                k.drop_queued();
            }
            None
        })
    })?;
    if pixels.is_empty() {
        return None;
    }
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(paint.width as u32, paint.height as u32);
    for (to, [r, g, b, a]) in buffer.make_mut_slice().iter_mut().zip(pixels) {
        *to = Rgba8Pixel { r, g, b, a };
    }
    Some(Image::from_rgba8_premultiplied(buffer))
}

/// The page shows another index now: the lines ask for their pictures again.
pub(super) fn new_index(app: &AppWindow) {
    KEPT.with(|k| k.borrow_mut().new_index());
    show_again(app);
}

fn show_again(app: &AppWindow) {
    let data = app.global::<MidiData>();
    data.set_strips_asked(data.get_strips_asked().wrapping_add(1));
}

/// Sends the shapes asked for in this turn of the event loop to be read, from the index the page shows.
fn send_queued() {
    let from = PAGE.with(|p| p.borrow().notes.clone());
    let Some(NotesFrom::Store(path)) = from else {
        KEPT.with(|k| k.borrow_mut().drop_queued());
        return;
    };
    let (index, parts) = KEPT.with(|k| {
        let mut k = k.borrow_mut();
        (k.index, std::mem::take(&mut k.queued))
    });
    if parts.is_empty() {
        return;
    }
    let unsent = READER.with(|r| {
        let mut r = r.borrow_mut();
        if r.is_none() {
            *r = start_reader();
        }
        let ask = Ask { index, path, parts };
        match r.as_ref() {
            Some(reader) => reader.send(ask).err().map(|e| e.0.parts),
            None => Some(ask.parts),
        }
    });
    if let Some(parts) = unsent {
        // Nothing reads them: asked for again in a moment, as after a failed read.
        READER.with(|r| *r.borrow_mut() = None);
        let stopped = |part| (part, Err("their reader stopped".to_owned()));
        arrived(index, parts.into_iter().map(stopped).collect());
    }
}

/// Starts the thread that reads the shapes asked for, at low priority (rule 21).
fn start_reader() -> Option<mpsc::Sender<Ask>> {
    let (reader, asks) = mpsc::channel::<Ask>();
    match background::spawn("MIDI notes on show", move || read_asked(&asks)) {
        Ok(_) => Some(reader),
        Err(e) => {
            log::warning("MIDI", &format!("Couldn't start reading the notes of the parts on show: {e}"));
            None
        }
    }
}

/// Reads the shapes asked for and sends them back to the window. While the list is turned fast the asks pile up: the
/// newest is read first, as its lines are the ones on show. The index is open only while there's something to read, so
/// nothing holds it when it's made again.
fn read_asked(asks: &mpsc::Receiver<Ask>) {
    let mut waiting: Vec<Ask> = Vec::new();
    while let Ok(ask) = asks.recv() {
        waiting.push(ask);
        let mut open: Option<(PathBuf, MidiStore)> = None;
        loop {
            waiting.extend(asks.try_iter());
            let Some(Ask { index, path, parts }) = waiting.pop() else { break };
            let from = NotesFrom::Store(path);
            let read = parts.into_iter().map(|p| {
                // Damaged notes stop only their own part's picture (one warning line in the log).
                let shape = mo_catch::catch(AssertUnwindSafe(|| {
                    Ok(Shape::of(&notes_of(&from, p.phrase_id, &p.hash, &mut open)?, p.bars))
                }))
                .unwrap_or_else(|_| Err("its notes are damaged".to_owned()));
                // Opened afresh after a failure, whatever state it left the index in.
                if shape.is_err() {
                    open = None;
                }
                (p, shape)
            });
            let read: Vec<_> = read.collect();
            let _ = slint::invoke_from_event_loop(move || arrived(index, read));
        }
    }
}

/// What was read is back: the lines show it, and ask again for what couldn't be. When nothing could, they ask once
/// [`RETRY_AFTER`] has passed.
fn arrived(index: u64, read: Vec<(Asked, Result<Shape, String>)>) {
    let _doing = crate::watchdog::doing("MIDI: notes on show arrived");
    let failed = read.iter().any(|(_, shape)| shape.is_err());
    let show = || {
        if let Some(app) = APP.with(|a| a.borrow().as_ref().and_then(slint::Weak::upgrade)) {
            show_again(&app);
        }
    };
    if KEPT.with(|k| k.borrow_mut().arrived(index, read)) {
        show();
    } else if failed {
        slint::Timer::single_shot(RETRY_AFTER + Duration::from_millis(50), show);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mo_formats::{NoteAttribute, NoteEvent};

    fn part(hash: &str) -> Asked {
        Asked { hash: hash.to_owned(), phrase_id: 1, bars: 1 }
    }

    fn key(hash: &str) -> Key {
        part(hash).key()
    }

    fn all_failed(parts: Vec<Asked>) -> Vec<(Asked, Result<Shape, String>)> {
        parts.into_iter().map(|p| (p, Err("no".to_owned()))).collect()
    }

    fn shape() -> Shape {
        let note = NoteEvent {
            start: 0,
            length: 96,
            key: 60,
            velocity: 50_000,
            muted: false,
            step: false,
            attribute: NoteAttribute::NONE,
        };
        Shape::of(&[note], 1)
    }

    #[test]
    fn a_shape_is_asked_for_once_and_kept_once_its_back() {
        let mut k = Kept::default();
        assert!(k.ask(part("a")), "the first ask of the turn sends them all");
        assert!(!k.ask(part("b")) && !k.ask(part("a")));
        let sent = std::mem::take(&mut k.queued);
        assert_eq!(sent, [part("a"), part("b")]);
        assert!(!k.ask(part("a")), "asked for already");
        assert!(k.arrived(0, sent.into_iter().zip([Ok(shape()), Ok(Shape::default())]).collect()));
        assert!(k.asked.is_empty() && k.queued.is_empty());
        assert_eq!((k.shapes.get(&key("a")), k.shapes.get(&key("b"))), (Some(&shape()), Some(&Shape::default())));
    }

    #[test]
    fn a_new_index_keeps_the_shapes_and_lets_go_of_what_the_old_one_was_asked() {
        let mut k = Kept::default();
        k.keep(key("a"), shape());
        k.keep(key("gone"), Shape::default());
        assert!(k.ask(part("b")));
        let old = std::mem::take(&mut k.queued);
        k.new_index();
        assert!(!k.arrived(0, old.into_iter().map(|p| (p, Ok(Shape::default()))).collect()), "the old index's answer");
        assert!(
            k.shapes.contains_key(&key("a"))
                && !k.shapes.contains_key(&key("gone"))
                && !k.shapes.contains_key(&key("b"))
        );
        assert_eq!(k.order, [key("a")]);
        assert!(k.ask(part("b")), "asked of the new one");
    }

    #[test]
    fn a_failed_read_waits_before_its_asked_again_and_the_oldest_shapes_go() {
        let mut k = Kept::default();
        assert!(k.ask(part("a")));
        let sent = std::mem::take(&mut k.queued);
        assert!(!k.arrived(0, all_failed(sent)));
        assert!(!k.ask(part("a")), "not at once");
        k.failed = Instant::now().checked_sub(RETRY_AFTER);
        assert!(k.ask(part("a")));
        for i in 0..KEEP + 3 {
            k.keep(key(&i.to_string()), shape());
        }
        assert_eq!((k.shapes.len(), k.order.len()), (KEEP, KEEP));
        assert!(!k.shapes.contains_key(&key("2")) && k.shapes.contains_key(&key("3")));
    }

    #[test]
    fn one_damaged_part_doesnt_hold_up_the_others_and_is_given_up_on() {
        let mut k = Kept::default();
        k.ask(part("bad"));
        k.ask(part("good"));
        let sent = std::mem::take(&mut k.queued);
        assert!(k.arrived(0, sent.into_iter().zip([Err("no".to_owned()), Ok(shape())]).collect()));
        assert_eq!(k.shapes.get(&key("good")), Some(&shape()));
        for _ in 1..TRIES {
            k.failed = None;
            assert!(k.ask(part("bad")), "tried again");
            let sent = std::mem::take(&mut k.queued);
            k.arrived(0, all_failed(sent));
        }
        assert_eq!(k.shapes.get(&key("bad")), Some(&Shape::default()), "its line goes without");
        k.new_index();
        assert!(k.ask(part("bad")), "the next index may have it");
    }

    #[test]
    fn the_same_notes_over_more_bars_are_another_shape() {
        let mut k = Kept::default();
        k.keep(key("a"), shape());
        assert!(!k.shapes.contains_key(&Asked { bars: 8, ..part("a") }.key()));
    }
}
