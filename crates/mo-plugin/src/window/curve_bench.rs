//! The curve editor in the panel's Curves tab: the app's own (`mo_app::curve_card`, shown by the app's `CurveBench`),
//! so a curve is edited here as it is there (Solomon's plan, step 8: "the same editor in the plugin's Curves tab").
//! Its picture is worked out and drawn on a background thread, newest ask first; Hear plays the tone through the
//! track, at the song's speed when the DAW says it.

use super::hearing::{Settled, tempo_moved};
use super::{Carried, Slots};
use crate::audition::{MadeLoop, Played, Player, Stands};
use crate::curves::Saved;
use crate::threads::{background, lock};
use crate::{ClipTile, CurveEditorData, EditorDot, MenuItem, Panel, RulerMark, Theme};
use mo_app::background::Newest;
use mo_app::curve_card::{self, Card, Heard, SongSwing};
use mo_app::curve_groove::{self, Swing};
use mo_app::curve_hear::{self, Hear};
use mo_app::curve_picture::{self, Colours};
use mo_app::curve_touch::Keys;
use mo_app::presets::Offer;
use mo_app::shapes::{self, Colour};
use mo_dawlink::bitwig::watch::State;
use mo_dawlink::bitwig::{Groove, Watch};
use mo_presets::curves::Curve;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an answer about a tone asked for is waited for: one that a newer sound overtook is never answered.
const TONE_WAIT: Duration = Duration::from_secs(5);

/// How long the watch on Bitwig is kept once the editor is out of sight.
const WATCH_KEPT: Duration = Duration::from_secs(90);

/// A part action's short name on its button (the menu's own words are its tip).
fn short(offer: &Offer) -> &'static str {
    use mo_app::presets::curve_act as act;
    match offer.id {
        act::REVERSE => "Reverse",
        act::FLIP => "Flip",
        act::STEPS => "Steps",
        // Arrows, not words: the row must fit the panel.
        act::NUDGE_LEFT => "\u{2190}",
        act::NUDGE_RIGHT => "\u{2192}",
        act::QUANTISE => "Quantise",
        act::REMOVE_POINTS => "Remove points",
        act::KEEP_CLIP if offer.text.starts_with("Forget") => "Forget clip",
        act::KEEP_CLIP => "Keep as clip",
        act::CUT_TIME => "Cut time out",
        act::HIGHLIGHT_ALL => "Highlight all",
        _ => "Do",
    }
}

/// A picture to work out: what the card asks for, the colours, and pixels to a point.
struct Ask {
    of: curve_card::Ask,
    colours: Colours,
    scale: f64,
}

/// A picture worked out, of which curve (as the card counts them), with the ruler's marks and where the curve ends.
struct Drawn {
    shown: u64,
    pixels: SharedPixelBuffer<Rgba8Pixel>,
    ruler: Vec<(f32, String, bool)>,
    end_x: f32,
}

impl Drawn {
    fn new(ask: &Ask) -> Drawn {
        let of = &ask.of;
        let scale = shapes::usable_scale(ask.scale);
        let scene = curve_picture::picture(&of.shape, of.highlight, of.grid, of.frame, scale, &ask.colours);
        let pixmap = scene.paint(scale);
        let (ruler, end_x) = curve_card::ruler(of.shape.length(), of.frame);
        Drawn {
            shown: of.shown,
            pixels: SharedPixelBuffer::clone_from_slice(pixmap.data(), pixmap.width(), pixmap.height()),
            ruler,
            end_x,
        }
    }
}

/// A colour of the panel's as the picture takes it.
fn colour(c: slint::Color) -> Colour {
    Colour { r: c.red(), g: c.green(), b: c.blue(), a: c.alpha() }
}

/// Where a Save as new curve's answer goes. Let go with no answer given (the work stopped part way, or never ran), it
/// answers that the save failed, so the button isn't left waiting.
struct Answer {
    to: Arc<Mutex<Option<Result<Saved, String>>>>,
    given: bool,
}

impl Answer {
    fn give(mut self, how: Result<Saved, String>) {
        *lock(&self.to) = Some(how);
        self.given = true;
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if !self.given {
            *lock(&self.to) = Some(Err("Couldn't save the curve: the save stopped part way.".into()));
        }
    }
}

/// Whether a tone can be heard at the song's tempo `bpm`: at any other it's heard at its own.
fn can_hear(bpm: &f64) -> bool {
    (curve_hear::BPM_LOW..=curve_hear::BPM_HIGH).contains(bpm)
}

pub(super) struct Bench {
    card: RefCell<Card>,
    /// The curve open in the editor: its place in the list as read, and the curve as found.
    open: RefCell<Option<(usize, Curve)>>,
    drawer: RefCell<Option<Newest<Ask>>>,
    drawn: Arc<Mutex<Option<Drawn>>>,
    /// The part's actions as the buttons last showed them, and how many points were picked then.
    offers: RefCell<Vec<Offer>>,
    picked: Cell<usize>,
    player: Arc<Player>,
    /// How asking for the tone went, once that's known; and since when one is asked for and not answered yet.
    played: Arc<Mutex<Option<Played>>>,
    making: Cell<Option<Instant>>,
    /// The tone playing, as the player numbers it, and what it was made from.
    tone: Cell<Option<u64>>,
    heard: RefCell<Option<Heard>>,
    /// The DAW's tempo: the tone is made again once a new one has stayed a moment.
    tempo: Settled,
    /// The song as Bitwig shows it, watched only while the editor is in sight (for "Swing as the song"); what of it
    /// the button last went by; since when the editor is out of sight; and the swing the button would give.
    watch: RefCell<Option<Watch>>,
    seen: RefCell<Option<(State, bool, Option<Groove>)>>,
    unwatched: Cell<Option<Instant>>,
    groove: Cell<Option<Swing>>,
    /// Save as new curve: how it went, once that's known; and whether one is on its way (not asked again meanwhile).
    saved: Arc<Mutex<Option<Result<Saved, String>>>>,
    saving: Cell<bool>,
}

impl Bench {
    pub(super) fn new(player: Arc<Player>) -> Rc<Bench> {
        Rc::new(Bench {
            card: RefCell::default(),
            open: RefCell::new(None),
            drawer: RefCell::new(None),
            drawn: Arc::default(),
            offers: RefCell::default(),
            picked: Cell::new(0),
            player,
            played: Arc::default(),
            making: Cell::new(None),
            tone: Cell::new(None),
            heard: RefCell::new(None),
            tempo: Settled::default(),
            watch: RefCell::new(None),
            seen: RefCell::new(None),
            unwatched: Cell::new(None),
            groove: Cell::new(None),
            saved: Arc::default(),
            saving: Cell::new(false),
        })
    }

    /// Wires the editor's bench to the card, and starts its drawing thread.
    pub(super) fn fill_in(self: &Rc<Self>, panel: &Panel, slots: &Arc<Slots>) {
        let data = panel.global::<CurveEditorData>();
        data.set_mac(cfg!(target_os = "macos"));
        self.show_grid(panel);
        data.set_metronome(self.card.borrow().hear().click);
        // What the mouse did, and then what to show of it.
        let then = |what: fn(&mut Card, (i32, f64, f64, Keys)) -> bool| {
            let (me, weak) = (Rc::clone(self), panel.as_weak());
            move |told: (i32, f64, f64, Keys)| {
                let held = me.card.borrow().in_hand();
                let drawn = what(&mut me.card.borrow_mut(), told);
                // Points picked or let go change what the part's buttons would do, with no change to the curve.
                let picked = me.card.borrow().picked();
                let repicked = me.picked.replace(picked) != picked;
                if let Some(panel) = weak.upgrade() {
                    if drawn {
                        me.redraw(&panel);
                    }
                    // The part buttons wait for what's in hand to be let go (they can't be pressed till then), and
                    // follow it then: a click on a clip changed the highlight at its press.
                    let in_hand = me.card.borrow().in_hand();
                    me.show(&panel, (!in_hand && (drawn || held)) || repicked);
                }
            }
        };
        let mouse = then(|c, (kind, x, y, keys)| c.mouse(kind, x, y, keys));
        data.on_mouse(move |kind, x, y, shift, alt, ctrl| {
            mouse((kind, f64::from(x), f64::from(y), Keys { shift, alt, ctrl }));
        });
        let ruler = then(|c, (kind, x, _, keys)| c.ruler(kind, x, keys));
        data.on_ruler_mouse(move |kind, x, shift, alt, ctrl| {
            ruler((kind, f64::from(x), 0.0, Keys { shift, alt, ctrl }))
        });
        let strip = then(|c, (kind, x, _, keys)| c.strip(kind, x, keys));
        data.on_strip(move |kind, x, shift, alt, ctrl| strip((kind, f64::from(x), 0.0, Keys { shift, alt, ctrl })));
        // What's in sight changed, not the curve: the picture is drawn again, and the part buttons stay as they are
        // (working them out on every wheel notch held the DAW's thread on big curves: the 19 Nov 2026 review's CU-6).
        let seen = |what: fn(&mut Card, (i32, f64, f64, Keys)) -> bool| {
            let (me, weak) = (Rc::clone(self), panel.as_weak());
            move |told: (i32, f64, f64, Keys)| {
                let drawn = what(&mut me.card.borrow_mut(), told);
                if let Some(panel) = weak.upgrade() {
                    if drawn {
                        me.redraw(&panel);
                    }
                    me.show(&panel, false);
                }
            }
        };
        let wheel = seen(|c, (along, x, by, _)| c.wheel(x, by, along != 0));
        data.on_wheel(move |x, by, along| wheel((i32::from(along), f64::from(x), f64::from(by), Keys::default())));
        let laid_out = seen(|c, (_, width, height, _)| {
            c.laid_out(width, height);
            true
        });
        data.on_laid_out(move |width, height| laid_out((0, f64::from(width), f64::from(height), Keys::default())));
        let undo = then(|c, (back, ..)| c.step_back(back != 0));
        let redo = undo.clone();
        data.on_undo(move || undo((1, 0.0, 0.0, Keys::default())));
        data.on_redo(move || redo((0, 0.0, 0.0, Keys::default())));
        let (me, weak) = (Rc::clone(self), panel.as_weak());
        data.on_grid_picked(move |chip| {
            me.card.borrow_mut().pick_grid(chip);
            if let Some(panel) = weak.upgrade() {
                me.show_grid(&panel);
                me.redraw(&panel);
                me.show(&panel, true);
            }
        });
        let (me, weak) = (Rc::clone(self), panel.as_weak());
        data.on_menu_chosen(move |id| {
            me.card.borrow_mut().act(&id);
            if let Some(panel) = weak.upgrade() {
                // Shown again either way: a drag in hand may have been put back.
                me.redraw(&panel);
                me.show(&panel, true);
            }
        });
        let (me, weak) = (Rc::clone(self), panel.as_weak());
        data.on_metronome_toggled(move || {
            me.card.borrow_mut().set_hear(None, None);
            if let Some(panel) = weak.upgrade() {
                panel.global::<CurveEditorData>().set_metronome(me.card.borrow().hear().click);
            }
        });
        let (me, weak) = (Rc::clone(self), panel.as_weak());
        data.on_hear(move || {
            let Some(panel) = weak.upgrade() else { return };
            // One kept for the DAW's next play isn't heard now: the click plays it.
            let plays = me.tone.get().is_some_and(|n| me.player.stands(n) == Stands::Plays);
            if plays || me.making.get().is_some() {
                me.stop(&panel);
            } else {
                me.play(&panel, false);
            }
        });
        let (me, weak) = (Rc::clone(self), panel.as_weak());
        panel.on_curve_groove(move || {
            let Some(panel) = weak.upgrade() else { return };
            let Some(swing) = me.groove.get() else {
                // No swing to give: the click says why, as the tip does.
                panel.set_curve_said(panel.get_curve_groove_says());
                return;
            };
            // The song's swing takes the place of the swing this button last gave, never on top of it (the card
            // knows which that was).
            let done = me.card.borrow_mut().swing_as_song(swing.step, swing.amount);
            me.redraw(&panel);
            me.show(&panel, true);
            panel.set_curve_said(match done {
                SongSwing::Done => SharedString::new(),
                SongSwing::Already => "The curve has the song's swing already.".into(),
                SongSwing::Nothing => "That swing changes nothing here: the curve is flat, or the part is shorter \
                                       than two of the swing's steps."
                    .into(),
            });
        });
        let (me, weak) = (Rc::clone(self), panel.as_weak());
        panel.on_curve_back(move || {
            let Some(panel) = weak.upgrade() else { return };
            me.stop(&panel);
            panel.set_curve_editing(false);
            panel.set_curve_said(SharedString::new());
        });
        let (me, weak) = (Rc::clone(self), panel.as_weak());
        panel.on_curve_save_as_new(move || {
            let Some(panel) = weak.upgrade() else { return };
            let Some((_, found)) = me.open.borrow().clone() else { return };
            let Some(shape) = me.card.borrow().edited() else {
                panel.set_curve_said("Nothing to save: the curve is as it was found.".into());
                return;
            };
            if me.saving.replace(true) {
                return;
            }
            panel.set_curve_said(SharedString::new());
            // Answered however the work ends: a save that stopped part way (the crash note has why) says so, and the
            // button works again.
            let answer = Answer { to: Arc::clone(&me.saved), given: false };
            let started = background("mo-plugin-curve-save", move || {
                let path = mo_app::paths::data_dir().join(mo_presets::curves::FILE_NAME);
                let how = crate::curves::save_as_new(&path, found.id, &found.name, shape);
                answer.give(how);
            });
            if !started {
                // (The answer went with the work that never ran: taken back, these words are the ones said.)
                lock(&me.saved).take();
                me.saving.set(false);
                panel.set_curve_said(
                    "Couldn't save the curve: the system gave no thread to do it on. Try again.".into(),
                );
            }
        });
        let (me, weak, slots) = (Rc::clone(self), panel.as_weak(), Arc::clone(slots));
        panel.on_curve_edit_drag_out(move || {
            let Some((at, found)) = me.open.borrow().clone() else { return };
            if let Some(panel) = weak.upgrade() {
                panel.set_curve_said(SharedString::new());
            }
            // As it is now: with the edits, or as found when there are none.
            let curve = match me.card.borrow().edited() {
                Some((points, length)) => crate::curves::edited(&found, points, length),
                None => found,
            };
            let slots = Arc::clone(&slots);
            let asked = slots.ask_drag();
            background("mo-plugin-drag", move || {
                let file = crate::curves::drag_file(&curve, &std::env::temp_dir());
                slots.drag_ready(asked, Carried::Curve(at), file);
            });
        });
        let drawn = Arc::clone(&self.drawn);
        match Newest::start("mo-plugin-curve-picture", move |ask: Ask| *lock(&drawn) = Some(Drawn::new(&ask))) {
            Ok(drawer) => *self.drawer.borrow_mut() = Some(drawer),
            Err(e) => crate::log::line("Curves", &format!("Couldn't start drawing the curve editor: {e}")),
        }
    }

    /// Opens `curve` (at place `at` of the list) in the editor, in the list's place. Picked again, a curve is as it
    /// was left.
    pub(super) fn open(&self, panel: &Panel, at: usize, curve: &Curve) {
        let data = panel.global::<CurveEditorData>();
        self.stop(panel);
        data.set_name(curve.name.as_str().into());
        if self.card.borrow_mut().open(&curve.id, &curve.name, &curve.points, curve.length_beats) {
            data.set_picture(Image::default());
            data.set_ruler(ModelRc::default());
            data.set_end_x(-1.0);
        }
        *self.open.borrow_mut() = Some((at, curve.clone()));
        panel.set_curve_said(SharedString::new());
        panel.set_curve_editing(true);
        self.redraw(panel);
        self.show(panel, true);
    }

    /// Whether the editor is open on the curve with this id.
    pub(super) fn is_open_on(&self, id: &str) -> bool {
        self.open.borrow().as_ref().is_some_and(|(_, c)| c.id == id)
    }

    /// A curve just kept by Save as new curve, for the list to take in (then [`Bench::open`] shows it): the curve the
    /// edits were made on is as it was found again, as in the app. A save that failed says why.
    pub(super) fn take_saved(&self, panel: &Panel) -> Option<Saved> {
        let how = lock(&self.saved).take()?;
        self.saving.set(false);
        match how {
            Ok(saved) => {
                self.card.borrow_mut().forget(&saved.from, &saved.shape);
                Some(saved)
            }
            Err(why) => {
                panel.set_curve_said(why.into());
                None
            }
        }
    }

    /// Which key does what, as the app's Settings have it now.
    pub(super) fn set_keys(&self, map: mo_app::curve_keys::KeyMap) {
        self.card.borrow_mut().set_keys(map);
    }

    /// The curves were read again: the one open is found among them again (it may have another place), or the
    /// editor closes when it's gone.
    pub(super) fn read_again(&self, panel: &Panel, curves: &[Curve]) {
        let Some((_, was)) = self.open.borrow().clone() else { return };
        match curves.iter().enumerate().find(|(_, c)| c.id == was.id) {
            // As it's found now: its name may be new.
            Some((at, now)) => {
                panel.global::<CurveEditorData>().set_name(now.name.as_str().into());
                // (Found at another height or length, and not worked on: the card shows it as it's found now.)
                let anew = self.card.borrow_mut().open(&now.id, &now.name, &now.points, now.length_beats);
                *self.open.borrow_mut() = Some((at, now.clone()));
                if anew {
                    self.stop(panel);
                    let data = panel.global::<CurveEditorData>();
                    data.set_picture(Image::default());
                    data.set_ruler(ModelRc::default());
                    data.set_end_x(-1.0);
                    self.redraw(panel);
                }
                self.show(panel, anew);
            }
            None => {
                self.stop(panel);
                self.card.borrow_mut().close();
                *self.open.borrow_mut() = None;
                panel.set_curve_editing(false);
                self.show(panel, true);
            }
        }
    }

    /// The grid's chips as the grid is now.
    fn show_grid(&self, panel: &Panel) {
        let (step, triplet, dotted) = self.card.borrow().grid_chips();
        let data = panel.global::<CurveEditorData>();
        data.set_grid_step(step);
        data.set_grid_triplet(triplet);
        data.set_grid_dotted(dotted);
    }

    /// Shows what lies over the picture as the mouse and the edits have it now; and, when the curve or its highlight
    /// may have changed (`curve`), the part's actions (working them out tries each on the curve: not on every move
    /// of the mouse).
    fn show(&self, panel: &Panel, curve: bool) {
        let data = panel.global::<CurveEditorData>();
        let now = self.card.borrow_mut().showing(cfg!(target_os = "macos"));
        let changed = now.changed;
        mo_app::show_curve_card!(data, now, EditorDot, ClipTile);
        data.set_changed(changed);
        if !curve {
            return;
        }
        let offers = self.card.borrow().part_offers();
        if *self.offers.borrow() != offers {
            // "Remove points" only while there are points picked: the row must fit the panel.
            let lines: Vec<MenuItem> = offers
                .iter()
                .filter(|o| o.enabled || o.id != mo_app::presets::curve_act::REMOVE_POINTS)
                .map(|o| MenuItem {
                    what: short(o).into(),
                    key: o.text.as_str().into(),
                    id: o.id.into(),
                    enabled: o.enabled,
                })
                .collect();
            data.set_part_menu(ModelRc::new(VecModel::from(lines)));
            *self.offers.borrow_mut() = offers;
        }
    }

    /// Asks for a picture of the curve as it is now.
    fn redraw(&self, panel: &Panel) {
        let Some(of) = self.card.borrow_mut().ask() else { return };
        let t = panel.global::<Theme>();
        let well = t.get_well();
        let colours = Colours {
            well: u32::from(well.red()) << 16 | u32::from(well.green()) << 8 | u32::from(well.blue()),
            stroke: colour(t.get_stroke()),
            text: colour(t.get_text()),
            muted: colour(t.get_muted()),
            accent: colour(t.get_accent()),
        };
        let ask = Ask { of, colours, scale: f64::from(panel.window().scale_factor()) };
        if let Some(drawer) = self.drawer.borrow().as_ref() {
            drawer.ask(ask);
        }
    }

    /// Hear: the curve as the volume of a tone, round and round through the track; at the song's speed (and in step
    /// with it) when the DAW says what that is, else at 120. `again`: made again after an edit, it goes on from where
    /// the tone playing is, not from its start.
    fn play(&self, panel: &Panel, again: bool) {
        let Some((points, length, hear)) = self.card.borrow().to_hear() else { return };
        let song = self.player.tempo().filter(can_hear);
        let hear = Hear { bpm: song.unwrap_or(hear.bpm), ..hear };
        // The same place only means the same thing in a curve of the same length: another length starts afresh.
        let again = again && self.heard.borrow().as_ref().is_some_and(|(_, was, _)| (was - length).abs() < 1e-9);
        *self.heard.borrow_mut() = Some((points.clone(), length, hear));
        self.making.set(Some(Instant::now()));
        panel.global::<CurveEditorData>().set_playing(true);
        let in_step = song.map(|bpm| (curve_hear::heard_beats(length), bpm));
        let make = Box::new(move || Ok((MadeLoop::Sound(curve_hear::tone(&points, length, hear)), in_step)));
        let played = Arc::clone(&self.played);
        let told = move |how| *lock(&played) = Some(how);
        if again {
            self.player.swap_made("Curve".into(), make, told);
        } else {
            self.player.play_made("Curve".into(), make, told);
        }
    }

    /// Stops the tone, if it's this editor's and may still be playing (or is being made, or kept for the DAW's next
    /// play): never another sound that has taken its place since.
    pub(super) fn stop(&self, panel: &Panel) {
        let ours = self.tone.take().is_some_and(|n| self.player.stands(n) != Stands::Over);
        if self.making.take().is_some() || ours {
            self.player.stop();
        }
        *self.heard.borrow_mut() = None;
        let data = panel.global::<CurveEditorData>();
        data.set_playing(false);
        data.set_playhead(-1.0);
    }

    /// Watches the song in Bitwig while the editor is in sight (`wanted`), for the swing "Swing as the song" would
    /// give: the button follows the song's Groove as it changes. Out of sight for [`WATCH_KEPT`], nothing is watched
    /// (kept that long, so going from curve to curve isn't a new connection to Bitwig each time).
    fn watch_song(&self, panel: &Panel, wanted: bool) {
        let mut watch = self.watch.borrow_mut();
        if !wanted {
            let since = self.unwatched.get().unwrap_or_else(Instant::now);
            self.unwatched.set(Some(since));
            if watch.is_some() && since.elapsed() > WATCH_KEPT {
                *watch = None;
                *self.seen.borrow_mut() = None;
                self.groove.set(None);
                panel.set_curve_groove_says(SharedString::new());
            }
            return;
        }
        self.unwatched.set(None);
        let live = watch.get_or_insert_with(|| Watch::start(mo_dawlink::bitwig::PORT)).now();
        // Only what the button goes by: the feed has news many times a second while the song plays.
        let seen = (live.state.clone(), live.sections.iter().any(|s| s == "groove"), live.groove);
        if self.seen.borrow().as_ref() == Some(&seen) {
            return;
        }
        *self.seen.borrow_mut() = Some(seen);
        let (swing, says) = match curve_groove::of(&live) {
            Ok((swing, says)) => (Some(swing), says),
            Err(why) => (None, why),
        };
        self.groove.set(swing);
        panel.set_curve_groove_says(says.into());
    }

    /// Takes in a picture worked out, and moves the play line. A curve edited while its tone plays has the tone made
    /// again once the mouse lets go (Solomon, 14 Nov 2026: what's heard follows the edits), and so has one whose song
    /// changed its tempo (as a MIDI part is made again: Solomon, 23 Nov 2026).
    pub(super) fn tick(&self, panel: &Panel, in_sight: bool) {
        let tempo = self.tempo.tempo(self.player.tempo().filter(can_hear));
        self.watch_song(panel, in_sight && panel.get_curve_editing() && panel.get_in_bitwig());
        let data = panel.global::<CurveEditorData>();
        if let Some(drawn) = lock(&self.drawn).take()
            && drawn.shown == self.card.borrow().shown()
        {
            data.set_picture(Image::from_rgba8_premultiplied(drawn.pixels));
            let marks: Vec<RulerMark> =
                drawn.ruler.into_iter().map(|(x, text, bar)| RulerMark { x, text: text.into(), bar }).collect();
            data.set_ruler(ModelRc::new(VecModel::from(marks)));
            data.set_end_x(drawn.end_x);
        }
        if let Some(how) = lock(&self.played).take()
            && self.making.take().is_some()
        {
            match how {
                Played::Playing(_, n) => {
                    self.tone.set(Some(n));
                    data.set_playing(true);
                }
                Played::Not(why) => {
                    self.stop(panel);
                    panel.set_curve_said(why.into());
                }
            }
        }
        // A tone being made: the one before it ends as this one starts, which isn't a stop. One never answered (a
        // newer sound overtook it) is given up on, with nothing stopped.
        if let Some(since) = self.making.get() {
            if since.elapsed() <= TONE_WAIT {
                return;
            }
            self.making.set(None);
            if self.tone.get().is_none() {
                *self.heard.borrow_mut() = None;
                data.set_playing(false);
                data.set_playhead(-1.0);
            }
        }
        let Some(n) = self.tone.get() else { return };
        match self.player.stands(n) {
            Stands::Plays => data.set_playing(true),
            // The DAW stopped: the tone plays again with its next play, and is made again then if it's stale.
            Stands::Kept => {
                data.set_playing(false);
                data.set_playhead(-1.0);
                return;
            }
            // It ended, or another sound took its place.
            Stands::Over => {
                self.tone.set(None);
                *self.heard.borrow_mut() = None;
                data.set_playing(false);
                data.set_playhead(-1.0);
                return;
            }
        }
        let card = self.card.borrow();
        if let (Some(place), Some((_, length, _))) = (self.player.place(n), self.heard.borrow().as_ref()) {
            let frame = card.frame();
            let beat = f64::from(place) * curve_hear::heard_beats(*length);
            let view = frame.view;
            let in_sight = frame.fits() && beat >= view.start - 1e-9 && beat <= view.start + view.span + 1e-9;
            data.set_playhead(if in_sight { frame.x(beat) as f32 } else { -1.0 });
        }
        // Nothing is made again while the mouse holds something: the curve changes with every move.
        if card.in_hand() {
            return;
        }
        // Edited, the metronome turned over, or the song's tempo changed since the tone was made: made again, once
        // nothing is in hand.
        let stale = match (card.to_hear(), self.heard.borrow().as_ref()) {
            (Some((points, length, hear)), Some(heard)) => {
                tempo.is_some_and(|now| tempo_moved(Some(heard.2.bpm), now))
                    || !curve_card::same_heard(&(points, length, Hear { bpm: heard.2.bpm, ..hear }), heard)
            }
            _ => false,
        };
        drop(card);
        if stale {
            self.play(panel, true);
        }
    }
}
