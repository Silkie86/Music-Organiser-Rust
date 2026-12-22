//! Record: a take of what comes in, saved as a WAV in the app's Recordings folder, that drags into the project like a
//! sound (Solomon, 2026-11-13: "sample my sound card and drag that audio into my project", tried in the plugin first).
//!
//! Two ways in, to find which works on his PC:
//! - the DAW's input to the plugin (its sidechain in Bitwig: the sound card's input picked there), pushed in from the
//!   audio thread;
//! - a sound card's input opened by the plugin itself, in Windows' shared mode beside the DAW (it can't be while
//!   the DAW holds the card for itself, as an ASIO driver can).
//!
//! The take, its trim and its file are `mo_audio::record`'s, which the app can use as it is. A take runs on a thread
//! of its own and outlives the panel: closing the window doesn't stop it.

use crate::threads::{background, lock};
use mo_audio::record::{self, Feed};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the take is gathered and the panel told how it's going.
const GATHER_EVERY: Duration = Duration::from_millis(50);

/// What the panel is told.
#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    /// Recording: how long so far, the loudest so far (dB), and from where.
    Going { seconds: f64, peak_db: Option<f64>, from: String },
    /// Saved, at this file.
    Saved(PathBuf),
    /// It couldn't, and why.
    Failed(String),
}

impl Said {
    /// In words, for the line beside the button.
    pub fn words(&self) -> String {
        match self {
            Said::Going { seconds, peak_db, from } => {
                let whole = seconds.max(0.0) as u64;
                let peak = peak_db.map_or_else(|| "nothing heard yet".to_owned(), |db| format!("peak {db:.0} dB"));
                format!("Recording {}:{:02} from {from}  \u{b7}  {peak}", whole / 60, whole % 60)
            }
            Said::Saved(path) => format!("Saved {}", path.display()),
            Said::Failed(why) => why.clone(),
        }
    }
}

/// The plugin's recorder, shared by its threads.
#[derive(Default)]
pub struct Recorder {
    /// The DAW's input is being recorded: the audio thread takes [`Recorder::feed`] and pushes into it while on.
    daw_on: AtomicBool,
    feed: Mutex<Option<Feed>>,
    /// A take is under way.
    busy: AtomicBool,
    stop: AtomicBool,
    /// The DAW's sample rate, from when it started the track's audio.
    rate: AtomicU32,
    /// The newest for the panel.
    pub said: Mutex<Option<Said>>,
    /// The take's shape as it records, newest for the panel: the last [`SHAPE_SHOWN`] of it (see
    /// [`record::Recording::shape`]).
    pub shape: Mutex<Option<Vec<f32>>>,
    /// How loud the DAW's input to the plugin has been since the panel last asked ([`record::card::Level`]), set
    /// from the audio thread.
    pub daw_level: record::card::Level,
}

/// Marks a take over when its thread ends, however it ends.
struct Over<'a>(&'a Recorder);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.daw_on.store(false, Ordering::Release);
        drop(lock(&self.0.feed).take());
        self.0.busy.store(false, Ordering::Release);
    }
}

/// How much of a take's shape shows as it records: its last 30 seconds.
pub const SHAPE_SHOWN: usize = 30 * record::SHAPE_EVERY as usize;

/// The words for the DAW's input, as the panel names it.
pub const DAW_INPUT: &str = "the DAW's input";

impl Recorder {
    /// The DAW's sample rate (set as the DAW starts the audio).
    pub fn set_rate(&self, rate: u32) {
        self.rate.store(rate, Ordering::Relaxed);
    }

    /// Whether a take is under way.
    pub fn recording(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Starts a take from the sound card input called `card`, or the DAW's input for none, to be saved with the
    /// silence at its ends cut at `trim_db` (none: kept): of `only` one side of it when that says one (0 left,
    /// 1 right), as a mono take. Says why not when one is under way already.
    pub fn start(
        self: &Arc<Self>,
        card: Option<String>,
        trim_db: Option<i32>,
        only: Option<usize>,
    ) -> Result<(), String> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err("A take is under way already".into());
        }
        self.stop.store(false, Ordering::Release);
        let me = Arc::clone(self);
        let started = background("mo-plugin-record", move || {
            // The take is over however its thread ends (a panic too), so the plugin never counts as recording for
            // good, and never waits for one as it goes (the 19 Nov review's PN-4).
            let _over = Over(&me);
            let said = me.take(card, trim_db, only);
            *lock(&me.said) = Some(said);
        });
        if !started {
            self.busy.store(false, Ordering::Release);
            return Err("The take couldn't start: the system wouldn't make its thread".into());
        }
        Ok(())
    }

    /// Ends the take under way: it's saved.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// As the plugin goes (the DAW closes, or the plugin is taken off the track): ends a take under way and waits
    /// for it to be saved, at most `longest`, so the DAW doesn't end before the file is written (the 14 Nov review's
    /// RC-1). Whether it was.
    pub fn finish_before_going(&self, longest: Duration) -> bool {
        if !self.recording() {
            return true;
        }
        self.stop();
        crate::log::line("Record", "The plugin is going: the take under way is saved first");
        let until = std::time::Instant::now() + longest;
        while self.recording() {
            if std::time::Instant::now() >= until {
                crate::log::line("Record", "The take wasn't saved in time: it's mended the next time the plugin loads");
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// The take itself, on its own thread: what became of it.
    fn take(&self, card: Option<String>, trim_db: Option<i32>, only: Option<usize>) -> Said {
        let side = match only {
            Some(0) => ", left side only",
            Some(_) => ", right side only",
            None => "",
        };
        let (input, mut take, from) = match &card {
            Some(name) => match record::card::open(Some(name), only) {
                Ok((input, take)) => {
                    let from = input.name.clone();
                    crate::log::line(
                        "Record",
                        &format!("Recording from {from} ({} Hz, {} channels{side})", input.rate, input.channels),
                    );
                    (Some(input), take, from)
                }
                Err(why) => {
                    crate::log::line("Record", &format!("Couldn't open {name}: {why}"));
                    return Said::Failed(format!("Couldn't open {name}: {why}"));
                }
            },
            None => {
                let rate = self.rate.load(Ordering::Relaxed);
                if rate == 0 {
                    return Said::Failed("The DAW hasn't started the track's audio yet: turn the track on".into());
                }
                let (feed, take) = record::recording_of(rate, 2, only);
                *lock(&self.feed) = Some(feed);
                self.daw_on.store(true, Ordering::Release);
                crate::log::line("Record", &format!("Recording the DAW's input ({rate} Hz{side})"));
                (None, take, DAW_INPUT.to_owned())
            }
        };
        loop {
            std::thread::sleep(GATHER_EVERY);
            let ended = take.gather();
            let shape = take.shape();
            *lock(&self.shape) = Some(shape[shape.len().saturating_sub(SHAPE_SHOWN)..].to_vec());
            *lock(&self.said) =
                Some(Said::Going { seconds: take.seconds(), peak_db: take.peak_db(), from: from.clone() });
            if self.stop.load(Ordering::Acquire) || ended || take.full() {
                break;
            }
        }
        // The way in is closed: the audio thread lets its feed go, a sound card's input closes.
        self.daw_on.store(false, Ordering::Release);
        drop(lock(&self.feed).take());
        drop(input);
        let audio = take.finish();
        let seconds = audio.file_seconds;
        let name = format!("Recording {}", chrono::Local::now().format(mo_app::tidy::TAKE_TIME));
        let folder = folder();
        match record::save(audio, trim_db.map(mo_audio::trim::level_of_db), &folder, &name) {
            Ok(path) => {
                crate::log::line("Record", &format!("Saved {seconds:.1} s from {from} as {}", path.display()));
                Said::Saved(path)
            }
            Err(why) => {
                crate::log::line("Record", &format!("Not saved ({seconds:.1} s from {from}): {why}"));
                // A take that couldn't be written, or given its name, was heard all the same: its input is right.
                let kept = matches!(why, mo_audio::AudioError::Io(_));
                let hint = if card.is_none() && !kept {
                    ". In Bitwig, pick the sound card's input in the plugin's sidechain, and keep the track on"
                } else {
                    ""
                };
                Said::Failed(format!("{why}{hint}"))
            }
        }
    }

    /// On the audio thread, each block: the feed to push the DAW's input into while it's recorded. Never waits: a
    /// feed being handed over is taken next block.
    pub fn feed_for(&self, held: &mut Option<Feed>) {
        if self.daw_on.load(Ordering::Acquire) {
            if held.is_none()
                && let Ok(mut slot) = self.feed.try_lock()
            {
                *held = slot.take();
            }
        } else if held.is_some() {
            *held = None;
        }
    }
}

/// Where takes are saved: the app's Recordings folder, in its data folder.
pub fn folder() -> PathBuf {
    mo_app::paths::data_dir().join(mo_app::data_move::RECORDINGS_FOLDER)
}

/// Saves the takes whose saving was cut off when the DAW closed or crashed ([`record::mend_parts`]), and logs what
/// became of each. A part left alone for a minute isn't being written. Writes to the disk: off the DAW's threads.
pub fn mend_cut_off_takes() {
    for said in record::mend_parts(&folder(), Duration::from_secs(60), mo_app::tidy::is_half_recorded) {
        crate::log::line("Record", &said);
    }
}

/// The sound card inputs to record from, by name. Asks the system: off the panel's thread. Each time the system's list
/// changes, the log says what it has (Solomon, 25 Nov: he thought some inputs were missing).
pub fn inputs() -> Vec<String> {
    static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let inputs = record::card::inputs();
    let mut logged = crate::threads::lock(&LOGGED);
    if *logged != inputs {
        crate::log::line("Record", &format!("The system has {} inputs: {}", inputs.len(), inputs.join("; ")));
        logged.clone_from(&inputs);
    }
    inputs
}

/// The input Record records from, of the one it was left on (`kept`, by its name; "" for the DAW's input) and the
/// inputs the system has now: that one when it's there, else the DAW's input ("").
pub fn kept_input<'a>(kept: &'a str, inputs: &[String]) -> &'a str {
    if inputs.iter().any(|i| i == kept) { kept } else { "" }
}

/// An input's name split into its sound card and the input on it, as Windows names them: "Input 1/2 (Bitwig
/// Connect)" is input "Input 1/2" on "Bitwig Connect". A name without a card in brackets is a card of its own.
pub fn card_and_input(name: &str) -> (&str, &str) {
    let trimmed = name.trim_end();
    if let Some(inner) = trimmed.strip_suffix(')')
        && let Some(open) = inner.find('(')
    {
        let (input, card) = (inner[..open].trim(), inner[open + 1..].trim());
        if !input.is_empty() && !card.is_empty() {
            return (card, input);
        }
    }
    (trimmed, trimmed)
}

/// The sound card inputs shown with how loud they are, opened only to be measured while they're asked for (the
/// Record from menu is open, or one is picked) and closed once they aren't: an input open for nothing can light
/// Windows' "microphone in use" sign. Each is opened on one thread of the plugin's own, which keeps them (an open
/// input can't move between threads on every system).
#[derive(Default)]
pub struct Meters {
    /// The inputs to measure, by name.
    asked: Mutex<Vec<String>>,
    /// How loud each has been since the panel last took them (0 to 1), by name; none for one that couldn't be opened.
    levels: Mutex<Vec<(String, Option<f32>)>>,
    running: AtomicBool,
}

/// An input open to be measured, and how loud it is.
type Measured = (record::card::Input, Arc<record::card::Level>);

/// How often the inputs measured are looked at again, and their levels handed on.
const METER_EVERY: Duration = Duration::from_millis(40);

impl Meters {
    /// Measures `names` from now on (and no others), starting the thread that does if it isn't going.
    pub fn ask(self: &Arc<Self>, names: Vec<String>) {
        let mut asked = lock(&self.asked);
        if *asked == names {
            return;
        }
        *asked = names;
        drop(asked);
        if !self.running.swap(true, Ordering::AcqRel) {
            let me = Arc::clone(self);
            if !background("mo-plugin-meters", move || me.run()) {
                self.running.store(false, Ordering::Release);
            }
        }
    }

    /// The levels since the last time they were taken.
    pub fn take(&self) -> Vec<(String, Option<f32>)> {
        std::mem::take(&mut *lock(&self.levels))
    }

    /// The thread: opens what's asked, closes what isn't, and hands on their levels. Ends once nothing is asked, or
    /// the panel that asked has gone.
    fn run(self: Arc<Self>) {
        let mut open: Vec<(String, Option<Measured>)> = Vec::new();
        loop {
            let asked = lock(&self.asked).clone();
            // The panel holds the other: once it's gone, nothing will read the levels.
            if asked.is_empty() || Arc::strong_count(&self) == 1 {
                drop(std::mem::take(&mut open));
                self.running.store(false, Ordering::Release);
                // Something asked for after the look above started no thread (this one was still going): look again.
                if lock(&self.asked).is_empty()
                    || Arc::strong_count(&self) == 1
                    || self.running.swap(true, Ordering::AcqRel)
                {
                    return;
                }
                continue;
            }
            open.retain(|(name, _)| asked.contains(name));
            for name in &asked {
                if !open.iter().any(|(n, _)| n == name) {
                    let meter = record::card::meter(name);
                    if let Err(why) = &meter {
                        crate::log::line("Record", &format!("Couldn't measure {name}: {why}"));
                    }
                    open.push((name.clone(), meter.ok()));
                }
            }
            let levels = open.iter().map(|(name, m)| (name.clone(), m.as_ref().map(|(_, level)| level.take())));
            {
                let mut kept = lock(&self.levels);
                for (name, level) in levels {
                    match kept.iter_mut().find(|(n, _)| *n == name) {
                        // The loudest since the panel last looked.
                        Some((_, Some(was))) => *was = was.max(level.unwrap_or(0.0)),
                        Some(slot) => slot.1 = level,
                        None => kept.push((name, level)),
                    }
                }
            }
            std::thread::sleep(METER_EVERY);
        }
    }
}

/// A level (a sample's size, 1 at full scale) as a part of a meter's length: its decibels from -60 to 0.
pub fn meter_share(level: f32) -> f32 {
    if level <= 0.0 || !level.is_finite() {
        return 0.0;
    }
    ((20.0 * level.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_input_name_splits_into_its_card_and_the_input_on_it() {
        assert_eq!(card_and_input("Input 1/2 (Bitwig Connect)"), ("Bitwig Connect", "Input 1/2"));
        assert_eq!(card_and_input("Microphone (Blue Snowball)"), ("Blue Snowball", "Microphone"));
        assert_eq!(
            card_and_input("Microphone (ManyCam Virtual Microphone)"),
            ("ManyCam Virtual Microphone", "Microphone")
        );
        assert_eq!(card_and_input("Line In"), ("Line In", "Line In"));
        assert_eq!(card_and_input("(odd)"), ("(odd)", "(odd)"));
    }

    #[test]
    fn an_input_that_isnt_there_now_is_the_daws_input() {
        let inputs = vec!["Input 1/2 (Bitwig Connect)".to_owned(), "Microphone (Blue Snowball)".to_owned()];
        assert_eq!(kept_input("Microphone (Blue Snowball)", &inputs), "Microphone (Blue Snowball)");
        // Unplugged, or the system couldn't say: the DAW's input, with no error.
        assert_eq!(kept_input("Input 3/4 (Scarlett)", &inputs), "");
        assert_eq!(kept_input("Input 1/2 (Bitwig Connect)", &[]), "");
        assert_eq!(kept_input("", &inputs), "");
    }

    #[test]
    fn a_meter_shows_sixty_decibels() {
        assert_eq!(meter_share(0.0), 0.0);
        assert_eq!(meter_share(1.0), 1.0);
        assert_eq!(meter_share(2.0), 1.0);
        assert!((meter_share(0.1) - 2.0 / 3.0).abs() < 1e-5);
        assert_eq!(meter_share(0.0001), 0.0);
        assert_eq!(meter_share(f32::NAN), 0.0);
    }

    #[test]
    fn a_take_thread_that_stops_with_an_error_leaves_nothing_recording() {
        let recorder = Recorder::default();
        recorder.busy.store(true, Ordering::Release);
        recorder.daw_on.store(true, Ordering::Release);
        // The guard the take's thread holds, let go as a panic would let it go.
        let _ = mo_catch::catch(std::panic::AssertUnwindSafe(|| {
            let _over = Over(&recorder);
            panic!("a take that went wrong");
        }));
        assert!(!recorder.recording());
        assert!(!recorder.daw_on.load(Ordering::Acquire));
        assert!(recorder.finish_before_going(Duration::ZERO));
    }

    #[test]
    fn a_take_under_way_is_ended_and_waited_for_as_the_plugin_goes() {
        let recorder = Arc::new(Recorder::default());
        assert!(recorder.finish_before_going(Duration::ZERO), "nothing under way");
        // A take thread that saves once it's told to stop.
        recorder.busy.store(true, Ordering::Release);
        let me = Arc::clone(&recorder);
        let take = std::thread::spawn(move || {
            while !me.stop.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(20));
            me.busy.store(false, Ordering::Release);
        });
        assert!(recorder.finish_before_going(Duration::from_secs(10)));
        assert!(!recorder.recording());
        take.join().unwrap();
        // One that never ends isn't waited for past the limit.
        recorder.busy.store(true, Ordering::Release);
        assert!(!recorder.finish_before_going(Duration::from_millis(30)));
    }

    #[test]
    fn the_audio_thread_takes_the_feed_only_while_recording() {
        let recorder = Recorder::default();
        let mut held = None;
        recorder.feed_for(&mut held);
        assert!(held.is_none());
        let (feed, take) = record::recording(1000, 2);
        *lock(&recorder.feed) = Some(feed);
        recorder.daw_on.store(true, Ordering::Release);
        recorder.feed_for(&mut held);
        held.as_mut().expect("taken").push(&[&[0.5; 10], &[0.5; 10]]);
        recorder.daw_on.store(false, Ordering::Release);
        recorder.feed_for(&mut held);
        assert!(held.is_none(), "let go once the take ends");
        assert_eq!(take.finish().channels[0].len(), 10);
    }

    #[test]
    fn the_line_says_how_its_going() {
        let going = Said::Going { seconds: 72.4, peak_db: Some(-6.2), from: "Line 1/2".into() };
        assert_eq!(going.words(), "Recording 1:12 from Line 1/2  \u{b7}  peak -6 dB");
        let quiet = Said::Going { seconds: 0.0, peak_db: None, from: DAW_INPUT.into() };
        assert!(quiet.words().ends_with("nothing heard yet"));
    }
}
