//! What the panel knows of what plays (what was clicked, its number, the "Playing" line), kept in step with the
//! player. The DAW's stop ends a loop and keeps it for the DAW's next play ([`Stands::Kept`]): what was known of it
//! is kept as long, so the panel says it plays when it plays again. And the DAW's tempo, once it has settled.

use super::Heard;
use crate::audition::{Played, Player, Stands};
use crate::ui::Panel;
use slint::SharedString;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How the line that names what plays begins: anything else it says is news of another kind.
const PLAYING: &str = "Playing ";

/// A loop the DAW stopped, kept for its next play: its number, what was clicked for it, and its "Playing" line.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Waits {
    n: u64,
    heard: Option<Heard>,
    line: String,
}

pub(super) struct Hearing {
    player: Arc<Player>,
    /// What was last clicked to be heard, and whether it has started ([`super::Shown`]'s own).
    heard: Rc<Cell<Option<(Heard, bool)>>>,
    /// The number of the sound playing ([`super::Shown`]'s own).
    playing: Rc<Cell<Option<u64>>>,
    /// The "Playing" line of the sound playing.
    line: RefCell<String>,
    waits: RefCell<Option<Waits>>,
}

impl Hearing {
    /// `line` and `waits`: as the last window left them, for what still plays or waits.
    pub(super) fn new(
        player: Arc<Player>,
        heard: Rc<Cell<Option<(Heard, bool)>>>,
        playing: Rc<Cell<Option<u64>>>,
        line: String,
        waits: Option<Waits>,
    ) -> Hearing {
        Hearing { player, heard, playing, line: RefCell::new(line), waits: RefCell::new(waits) }
    }

    /// The "Playing" line of what plays, and the loop kept for the DAW's next play, for the next window.
    pub(super) fn left(&self) -> (String, Option<Waits>) {
        (self.line.borrow().clone(), self.waits.borrow().clone())
    }

    /// Says again what plays, on a panel just made.
    pub(super) fn show(&self, panel: &Panel) {
        if self.playing.get().is_some() {
            panel.set_playing(self.line.borrow().as_str().into());
        }
    }

    fn say(&self, panel: &Panel, line: String) {
        panel.set_playing(line.as_str().into());
        *self.line.borrow_mut() = line;
    }

    /// The MIDI part to keep at the DAW's tempo: the one last clicked, once it plays, or the one kept for the DAW's
    /// next play (by its place in the MIDI tab's catalogue). Not one still being made for its click: made again, it
    /// would take the click's place, and one made again never starts by itself ([`Player::swap_made`]), so the click
    /// would play nothing.
    pub(super) fn part(&self) -> Option<usize> {
        let heard = match self.heard.get() {
            Some((heard, started)) => started.then_some(heard),
            None => self.waits.borrow().as_ref().and_then(|waits| waits.heard),
        };
        match heard {
            Some(Heard::Part(at)) => Some(at),
            _ => None,
        }
    }

    /// How a click's sound went: it plays, or why not. `newest`: nothing was clicked since. Once something was, that's
    /// what a click stops, and it stays so whatever became of the one before: that only plays till the newer one is
    /// ready.
    pub(super) fn answered(&self, panel: &Panel, played: Played, newest: bool) {
        // The Edit strip's play is handed over at once, with no read to wait for: how an older pick went can come
        // here after it has started. That play is what's heard then, and stays so.
        let strip_plays = matches!(self.heard.get(), Some((Heard::Edit(_), _)));
        match played {
            Played::Playing(_, n) if self.playing.get().is_some_and(|since| since > n) => {}
            Played::Not(_) if strip_plays || !newest => {}
            Played::Playing(name, n) => {
                self.playing.set(Some(n));
                // What was clicked is what's heard now.
                if newest {
                    self.heard.set(self.heard.get().map(|(what, _)| (what, true)));
                }
                self.say(panel, format!("{PLAYING}{name}"));
            }
            // The player stopped what played before it.
            Played::Not(why) => {
                self.playing.set(None);
                self.heard.set(None);
                panel.set_playing(why.into());
            }
        }
    }

    /// The part made again at the DAW's new tempo took the old one's place, playing or waiting for the DAW's next
    /// play; or it couldn't, and the old one goes on.
    pub(super) fn remade(&self, panel: &Panel, played: Played) {
        match played {
            Played::Playing(name, n) => {
                if let Some(waits) = self.waits.borrow_mut().as_mut() {
                    waits.n = waits.n.max(n);
                } else if matches!(self.heard.get(), Some((Heard::Part(_), _)))
                    && self.playing.get().is_none_or(|newest| newest < n)
                {
                    self.playing.set(Some(n));
                    self.say(panel, format!("{PLAYING}{name}"));
                }
            }
            Played::Not(why) => panel.set_playing(why.into()),
        }
    }

    /// In step with the player, each tick: what has ended is let go, and a loop the DAW stopped is known again once
    /// it plays again.
    pub(super) fn tick(&self, panel: &Panel) {
        if let Some(n) = self.playing.get() {
            let line = panel.get_playing();
            let named = line.starts_with(PLAYING);
            if named && *self.line.borrow() != line.as_str() {
                // The Edit strip says its own play's.
                *self.line.borrow_mut() = line.to_string();
            }
            let stands = self.player.stands(n);
            if stands != Stands::Plays {
                let heard = self.heard.get().filter(|(_, started)| *started);
                if stands == Stands::Kept {
                    let line = self.line.borrow().clone();
                    *self.waits.borrow_mut() = Some(Waits { n, heard: heard.map(|(what, _)| what), line });
                }
                self.playing.set(None);
                // It ended: a click on it plays it again. (Not while a newer pick is still being read.)
                if heard.is_some() {
                    self.heard.set(None);
                }
                // Anything else the line says (a drag that couldn't go) isn't about this sound: it stays.
                if named {
                    panel.set_playing(SharedString::new());
                }
            }
        }
        self.goes_on(panel);
    }

    /// The loop kept for the DAW's next play: once it plays, what was known of it is what's heard again. Not while a
    /// newer pick is on its way, which was asked for since and takes over in a moment.
    fn goes_on(&self, panel: &Panel) {
        let mut waits = self.waits.borrow_mut();
        let Some(Waits { n, heard, line }) = waits.as_ref() else { return };
        // Whether it has started: one just remade, still on its way to the audio thread, hasn't.
        if self.player.place(*n).is_some() {
            if self.heard.get().is_none() && self.playing.get().is_none() {
                self.playing.set(Some(*n));
                self.heard.set(heard.map(|what| (what, true)));
                let said = panel.get_playing();
                if said.is_empty() || said.starts_with(PLAYING) {
                    panel.set_playing(line.as_str().into());
                }
                *self.line.borrow_mut() = line.clone();
                *waits = None;
            }
        } else if self.player.stands(*n) == Stands::Over {
            *waits = None;
        }
    }
}

/// How long the DAW's tempo has to stay before what plays is made again at it: not at each step of one being dragged.
const TEMPO_SETTLES: Duration = Duration::from_millis(250);

/// The DAW's tempo as last seen, and since when.
#[derive(Default)]
pub(super) struct Settled(Cell<Option<(f64, Instant)>>);

impl Settled {
    /// `now`, the DAW's tempo, once it has stayed the same for a moment ([`TEMPO_SETTLES`]): asked each tick.
    pub(super) fn tempo(&self, now: Option<f64>) -> Option<f64> {
        let now = now?;
        match self.0.get() {
            Some((seen, since)) if seen == now => (since.elapsed() >= TEMPO_SETTLES).then_some(now),
            _ => {
                self.0.set(Some((now, Instant::now())));
                None
            }
        }
    }
}

/// Whether a sound made at `made_at` is to be made again at the DAW's tempo `now`: it moved by more than the drift
/// the player puts right on its own (0.2%), or the sound wasn't made at the DAW's tempo at all.
pub(super) fn tempo_moved(made_at: Option<f64>, now: f64) -> bool {
    made_at.is_none_or(|m| (now / m - 1.0).abs() > 0.002)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audition::{MadeLoop, Playing, Song};

    /// The panel's side and the audio thread's side of one plugin, with a stand-in for the DAW's song.
    struct Bench {
        panel: Panel,
        _window: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
        player: Arc<Player>,
        audio: Playing,
        heard: Rc<Cell<Option<(Heard, bool)>>>,
        playing: Rc<Cell<Option<u64>>>,
        hearing: Hearing,
    }

    impl Bench {
        fn new() -> Bench {
            let (panel, window) = super::super::tests::test_panel();
            let player = Arc::new(Player::default());
            let audio = player.start(48_000);
            let (heard, playing) = (Rc::new(Cell::new(None)), Rc::new(Cell::new(None)));
            let hearing =
                Hearing::new(Arc::clone(&player), Rc::clone(&heard), Rc::clone(&playing), String::new(), None);
            Bench { panel, _window: window, player, audio, heard, playing, hearing }
        }

        /// The DAW's audio thread plays a block, its song playing or stopped; then the panel's timer runs.
        fn block(&mut self, plays: bool) {
            let (mut l, mut r) = (vec![0.0; 64], vec![0.0; 64]);
            let song = Song { playing: plays, beats: 0.0, tempo: Some(120.0), bar: None };
            self.audio.fill_in_song(&mut l, &mut r, Some(song));
            self.hearing.tick(&self.panel);
        }

        /// A loop named `name` made and handed over (in place of what plays when `swap`): how that went.
        fn made(&self, name: &str, swap: bool) -> Played {
            let (tx, rx) = std::sync::mpsc::channel();
            let audio =
                mo_audio::AudioData { sample_rate: 48_000, channels: vec![vec![0.5; 480]], ..Default::default() };
            let make = Box::new(move || Ok((MadeLoop::Sound(audio), None)));
            let told = move |played| tx.send(played).unwrap();
            if swap {
                self.player.swap_made(name.into(), make, told);
            } else {
                self.player.play_made(name.into(), make, told);
            }
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        }

        /// A click on the part at place `at`, and the DAW's song playing it.
        fn plays(&mut self, at: usize, name: &str) {
            self.heard.set(Some((Heard::Part(at), false)));
            self.hearing.answered(&self.panel, self.made(name, false), true);
            self.block(true);
        }

        fn says(&self) -> String {
            self.panel.get_playing().to_string()
        }
    }

    #[test]
    fn a_loop_the_daw_starts_again_is_known_again() {
        let mut b = Bench::new();
        b.plays(3, "Bassline");
        let n = b.playing.get().unwrap();
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing Bassline", Some((Heard::Part(3), true))));
        // The DAW stops: nothing plays, and a click would play it. The tempo is still followed.
        b.block(false);
        assert_eq!((b.says().as_str(), b.heard.get(), b.playing.get()), ("", None, None));
        assert_eq!(b.hearing.part(), Some(3));
        // The DAW plays: so does the loop, and the panel says so; a click would stop it.
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing Bassline", Some((Heard::Part(3), true))));
        assert_eq!(b.playing.get(), Some(n));
        // Stopped by the plugin while the DAW is stopped: it's forgotten for good.
        b.block(false);
        b.player.stop();
        b.block(false);
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get(), b.playing.get()), ("", None, None));
        assert_eq!(b.hearing.part(), None);
    }

    #[test]
    fn a_part_remade_while_the_daw_is_stopped_waits_with_what_was_known_of_it() {
        let mut b = Bench::new();
        b.plays(3, "Bassline");
        let old = b.playing.get().unwrap();
        b.block(false);
        // The tempo changed: the part is made again, and nothing is said to play until the DAW does.
        let played = b.made("Bassline", true);
        b.hearing.remade(&b.panel, played);
        b.hearing.tick(&b.panel);
        assert_eq!((b.says().as_str(), b.heard.get(), b.playing.get()), ("", None, None));
        b.block(false);
        assert_eq!((b.says().as_str(), b.playing.get()), ("", None));
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing Bassline", Some((Heard::Part(3), true))));
        assert_eq!(b.playing.get(), Some(old + 1), "the new one");
        // Made again as it plays: it takes over there.
        let played = b.made("Bassline", true);
        b.hearing.remade(&b.panel, played);
        b.block(true);
        assert_eq!((b.playing.get(), b.heard.get()), (Some(old + 2), Some((Heard::Part(3), true))));
    }

    #[test]
    fn what_was_clicked_since_is_what_plays_not_the_loop_kept() {
        let mut b = Bench::new();
        b.plays(3, "Bassline");
        b.block(false);
        // Another part clicked, still being made as the DAW plays: the kept one is heard till then, and the click stands.
        b.heard.set(Some((Heard::Part(8), false)));
        b.block(true);
        assert_eq!((b.heard.get(), b.playing.get()), (Some((Heard::Part(8), false)), None));
        let played = b.made("Chords", false);
        b.hearing.answered(&b.panel, played, true);
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing Chords", Some((Heard::Part(8), true))));
        b.block(true);
        assert_eq!(b.says(), "Playing Chords");
    }

    #[test]
    fn a_part_still_being_made_for_its_click_isnt_made_again_till_it_plays() {
        // LAST#1: made again at the DAW's new tempo while it was still being made, it took the click's place and never
        // started.
        let mut b = Bench::new();
        b.heard.set(Some((Heard::Part(3), false)));
        assert_eq!(b.hearing.part(), None);
        let played = b.made("Bassline", false);
        b.hearing.answered(&b.panel, played, true);
        assert_eq!(b.hearing.part(), Some(3), "the tempo is followed from here");
        let played = b.made("Bassline", true);
        b.hearing.remade(&b.panel, played);
        b.block(true);
        let n = b.playing.get().unwrap();
        assert!(b.player.place(n).is_some(), "it's heard");
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing Bassline", Some((Heard::Part(3), true))));
    }

    #[test]
    fn an_older_clicks_answer_leaves_what_was_clicked_since_alone() {
        // LAST#2: the older one's failure forgot the newer click, so a click on what played started it again.
        let mut b = Bench::new();
        let slots = Arc::new(super::super::Slots::default());
        let (older, newer) = (slots.clicked(), slots.clicked());
        b.heard.set(Some((Heard::Line(8), false)));
        older(Played::Not("Couldn't read kick.wav".into()));
        let (played, newest) = slots.answer().unwrap();
        assert!(!newest && slots.answer().is_none());
        b.hearing.answered(&b.panel, played, newest);
        assert_eq!((b.says().as_str(), b.heard.get()), ("", Some((Heard::Line(8), false))));
        newer(b.made("snare.wav", false));
        let (played, newest) = slots.answer().unwrap();
        b.hearing.answered(&b.panel, played, newest);
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing snare.wav", Some((Heard::Line(8), true))));

        // An older one that plays, and ends before the newer one is ready.
        let (older, newer) = (slots.clicked(), slots.clicked());
        b.heard.set(Some((Heard::Line(9), false)));
        older(b.made("kick.wav", false));
        let (played, newest) = slots.answer().unwrap();
        b.hearing.answered(&b.panel, played, newest);
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing kick.wav", Some((Heard::Line(9), false))));
        b.player.stop();
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get(), b.playing.get()), ("", Some((Heard::Line(9), false)), None));
        newer(b.made("hat.wav", false));
        let (played, newest) = slots.answer().unwrap();
        b.hearing.answered(&b.panel, played, newest);
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing hat.wav", Some((Heard::Line(9), true))));
        // Told after the newer one's answer, an older one's is dropped.
        let (older, newer) = (slots.clicked(), slots.clicked());
        newer(Played::Not("newer".into()));
        older(Played::Not("older".into()));
        assert_eq!(slots.answer(), Some((Played::Not("newer".into()), true)));
    }

    #[test]
    fn a_message_stays_when_the_sound_ends_and_the_sound_is_still_let_go() {
        // ZQ#6: a drag that couldn't go says so, and what plays is still known.
        let mut b = Bench::new();
        b.plays(3, "Bassline");
        b.panel.set_playing("Can't drag kick.wav: the file isn't there".into());
        b.block(true);
        assert_eq!(b.heard.get(), Some((Heard::Part(3), true)));
        b.player.stop();
        b.block(true);
        assert_eq!((b.heard.get(), b.playing.get()), (None, None), "a click plays it again");
        assert_eq!(b.says(), "Can't drag kick.wav: the file isn't there");
    }

    #[test]
    fn the_next_window_says_what_still_plays_and_knows_the_loop_kept() {
        let mut b = Bench::new();
        b.plays(3, "Bassline");
        let next = |b: &Bench| {
            let (line, waits) = b.hearing.left();
            Hearing::new(Arc::clone(&b.player), Rc::clone(&b.heard), Rc::clone(&b.playing), line, waits)
        };
        b.panel.set_playing("".into());
        b.hearing = next(&b);
        b.hearing.show(&b.panel);
        assert_eq!(b.says(), "Playing Bassline");
        // Closed while the DAW is stopped: the next window's panel says nothing, till the DAW plays it.
        b.block(false);
        b.hearing = next(&b);
        b.hearing.show(&b.panel);
        assert_eq!(b.says(), "");
        b.block(true);
        assert_eq!((b.says().as_str(), b.heard.get()), ("Playing Bassline", Some((Heard::Part(3), true))));
    }

    #[test]
    fn the_tempo_counts_once_it_has_stayed_a_moment() {
        let settled = Settled::default();
        assert_eq!(settled.tempo(None), None);
        assert_eq!(settled.tempo(Some(120.0)), None);
        assert_eq!(settled.tempo(Some(121.0)), None);
        let since = Instant::now().checked_sub(TEMPO_SETTLES).unwrap();
        settled.0.set(Some((121.0, since)));
        assert_eq!(settled.tempo(Some(121.0)), Some(121.0));
        assert_eq!(settled.tempo(Some(122.0)), None, "moved again");
    }
}
