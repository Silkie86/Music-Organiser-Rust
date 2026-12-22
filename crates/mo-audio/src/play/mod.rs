//! Playing one sound at a time, for auditioning: the C# app's `OpenAlPlayer`, rebuilt on cpal.
//!
//! Sound goes to the output chosen in Settings while it's there, otherwise the computer's default, following it when
//! it changes. When the output goes (unplugged, or a DAW takes the audio interface for itself) the player opens it
//! again and the sound carries on from where it was. Opening and reopening happen on the player's own thread, so the
//! window never waits for them; the output's thread only mixes. A long sound plays as it's read ([`Stream`]).

mod mix;
mod output;
mod stream;

pub use output::{Event, Events, Opened, Outputs, Render, SystemOutputs};
pub use stream::{Maker, Stream};

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use mix::{Flow, FromMixer, Mixer, Place, ToMixer};
use rtrb::{Consumer, RingBuffer};

use crate::{AudioData, AudioError};

/// Times one sound reopens the output before it gives up, so an output that keeps going can't loop (as C#). Only
/// losses close together count ([`STEADY_SECONDS`]).
const MAX_REOPENS: u32 = 3;

/// How long a sound must have played on an output before it went for the loss to count afresh: an output that worked
/// that long isn't one that keeps going. One play can last a whole song or mix, and on Windows every change of the
/// default output loses it, so the fourth change in one play ended the sound though the new output worked (the
/// whole-app review of 26 Nov, AD-3).
const STEADY_SECONDS: u64 = 10;

/// What's told when a sound stops by itself: its key, and for a sound read as it plays that stopped because its file
/// couldn't be read on, why.
type OnEnd = Box<dyn Fn(&str, Option<&AudioError>) + Send>;

/// After an output wouldn't open, how long before trying again: a sweep through sounds mustn't try twenty times a
/// second while a DAW has the interface (as C#).
const WAIT_AFTER_FAILING: Duration = Duration::from_secs(2);

/// How often a new sound looks whether the outputs changed (the chosen one came back, or the default moved).
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// Orders waiting for the player's thread. Fixed, so sending never takes memory on the output's thread; when it's full
/// the player's thread is stuck (a driver hanging), and an order is dropped rather than the window waiting.
const INBOX: usize = 1024;

/// Orders waiting for the output's thread, which takes them every few milliseconds.
const MIXER_INBOX: usize = 64;

/// What the output's thread hands back (a sound ended, a sound to free) waiting for the player's thread. The mixer lets
/// go of at most a sound or two each time it mixes, so this is never near full while the player's thread is alive.
const FROM_MIXER: usize = 256;

/// How often the player's thread takes what the output's thread handed back, while it may hand something back: the
/// output's thread wakes no one (the review's MP-3), so an end is noticed this much later at most.
const MIXER_LOOK: Duration = Duration::from_millis(20);

/// How long after an order the output's thread may still hand something back with no sound playing (a sound stopped
/// fades out first).
const MIXER_SETTLES: Duration = Duration::from_secs(1);

/// Where sound is going: what Settings and the audio log show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputInfo {
    /// The output sounds play through, or `None` when none is open (yet, or none would open).
    pub name: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    /// How long sound takes from being mixed to coming out, in milliseconds, as the system last said.
    pub delay_ms: Option<f64>,
    /// How often the output mixes, in milliseconds (a sound handed over waits half this, on average, to be mixed in).
    pub mix_every_ms: Option<f64>,
    /// Why sound isn't going where it was wanted ("Focusrite USB isn't connected"…), or `None` when it is.
    pub problem: Option<String>,
}

struct Now {
    id: u64,
    key: String,
    /// Where it was told to start (or last moved to), for before the output has played any of it.
    start: f64,
}

#[derive(Default)]
struct Shared {
    now: Mutex<Option<Now>>,
    info: Mutex<OutputInfo>,
    delay: Mutex<Option<Arc<AtomicU64>>>,
    period: Mutex<Option<Arc<AtomicU64>>>,
    /// Where the open output's mixer says the sound is. Each output has its own, so two never write to one.
    place: Mutex<Option<Arc<Place>>>,
    quit: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing holding these locks can leave them half changed, so a panic elsewhere doesn't make them unusable.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Order {
    Play { id: u64, sound: Arc<AudioData>, start: f64, looping: bool, till: Option<f64> },
    Stream { id: u64, stream: Stream },
    Seek { id: u64, new_id: u64, seconds: f64 },
    Stop,
    Choose(Option<String>),
    Check,
    List(Sender<Vec<String>>),
    Output { opening: u64, event: Event },
    Quit,
}

/// Plays one sound at a time. Every call returns at once; the work is done on the player's own thread.
pub struct Player {
    orders: SyncSender<Order>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
}

impl Player {
    /// A player on the computer's own outputs. Nothing opens until the first sound plays.
    ///
    /// `on_end` is called (on the player's thread) with a sound's key when it stops by itself: it played to its end,
    /// or its output went and wouldn't come back, or (for a sound read as it plays) its file couldn't be read on, and
    /// then why (a drive unplugged, the file moved or renamed). Not when it's stopped or replaced.
    pub fn new(on_end: impl Fn(&str, Option<&AudioError>) + Send + 'static) -> Player {
        Player::with_outputs(Box::new(SystemOutputs::new()), on_end)
    }

    /// A player on the outputs given (tests give a stand-in).
    pub fn with_outputs(
        outputs: Box<dyn Outputs>,
        on_end: impl Fn(&str, Option<&AudioError>) + Send + 'static,
    ) -> Player {
        let (orders, inbox) = sync_channel(INBOX);
        let shared = Arc::new(Shared::default());
        let keeper = Keeper {
            outputs,
            inbox,
            orders: orders.clone(),
            shared: Arc::clone(&shared),
            on_end: Box::new(on_end),
            wanted: None,
            open: None,
            openings: 0,
            playing: None,
            why_ended: None,
            reopens: 0,
            failed_at: None,
            looked_at: None,
        };
        // If the thread can't start, every order is dropped and nothing plays; nothing else breaks.
        let _ = std::thread::Builder::new().name("sound output".into()).spawn(move || keeper.run());
        Player { orders, shared, next_id: AtomicU64::new(1) }
    }

    fn send(&self, order: Order) {
        // Never waits: a full inbox means the player's thread is stuck, and then the order can't help anyway.
        let _ = self.orders.try_send(order);
    }

    /// Plays `sound` from `start_seconds`, replacing whatever is playing. `key` names it (its path, the number a page
    /// gave the play, or a key for sound made in memory), as [`Player::playing`] and `on_end` give it back.
    pub fn play(&self, sound: Arc<AudioData>, key: impl Into<String>, start_seconds: f64) {
        let _ = self.play_if(sound, key, start_seconds, || Ok::<(), std::convert::Infallible>(()));
    }

    /// [`Player::play`] only as far as `till` seconds into the sound: it has faded out by then, so nothing of what
    /// comes after is heard, and ends there (`on_end` is called as at a sound's own end).
    pub fn play_part(&self, sound: Arc<AudioData>, key: impl Into<String>, start_seconds: f64, till: f64) {
        let from = |_: Option<(&str, f64)>| Ok::<f64, std::convert::Infallible>(start_seconds);
        let _ = self.start_from(sound, key.into(), false, Some(till), from);
    }

    /// [`Player::play`] going round and round: at its end it starts again with no gap, until it's stopped or
    /// replaced. `on_end` is never called for it.
    pub fn play_looped(&self, sound: Arc<AudioData>, key: impl Into<String>, start_seconds: f64) {
        let _ = self.start(sound, key.into(), start_seconds, true, || Ok::<(), std::convert::Infallible>(()));
    }

    /// [`Player::play_looped`], only if `wanted` still says so as it starts (as [`Player::play_if`]): so a stop asked
    /// for while the loop was being made can't be undone by it starting just after.
    pub fn play_looped_if<E>(
        &self,
        sound: Arc<AudioData>,
        key: impl Into<String>,
        start_seconds: f64,
        wanted: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        self.start(sound, key.into(), start_seconds, true, wanted)
    }

    /// [`Player::play_looped_if`], where `from` says where the loop starts, given the key of the sound playing and where
    /// it is at that moment (in seconds), with nothing able to start or stop meanwhile; or says no (`Err`), and
    /// nothing starts. So a loop made again while the old one played on goes on from where the old one really is as
    /// the new one goes in, not from where it was when it was asked for.
    pub fn play_looped_from<E>(
        &self,
        sound: Arc<AudioData>,
        key: impl Into<String>,
        from: impl FnOnce(Option<(&str, f64)>) -> Result<f64, E>,
    ) -> Result<(), E> {
        self.start_from(sound, key.into(), true, None, from)
    }

    /// [`Player::play`], from where `from` says, given the key of the sound playing and where it is at that moment (in
    /// seconds), with nothing able to start or stop meanwhile; or not at all when it says no (`Err`). So one sound takes
    /// another's place from the same moment in it (the Sounds Edit strip's original, while it's held, and its edit).
    /// Only as far as `till` when there is one, as [`Player::play_part`].
    pub fn play_from<E>(
        &self,
        sound: Arc<AudioData>,
        key: impl Into<String>,
        till: Option<f64>,
        from: impl FnOnce(Option<(&str, f64)>) -> Result<f64, E>,
    ) -> Result<(), E> {
        self.start_from(sound, key.into(), false, till, from)
    }

    /// [`Player::play`], only if `wanted` still says so as the sound starts, with no other play or stop able to come
    /// in between: so a stop or a newer sound asked for just before can't be undone by this one starting after it.
    /// Gives back what `wanted` said. `wanted` should only take a quick look (a stop waits for it).
    pub fn play_if<E>(
        &self,
        sound: Arc<AudioData>,
        key: impl Into<String>,
        start_seconds: f64,
        wanted: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        self.start(sound, key.into(), start_seconds, false, wanted)
    }

    fn start<E>(
        &self,
        sound: Arc<AudioData>,
        key: String,
        start_seconds: f64,
        looping: bool,
        wanted: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        self.start_from(sound, key, looping, None, |_| wanted().map(|()| start_seconds))
    }

    fn start_from<E>(
        &self,
        sound: Arc<AudioData>,
        key: String,
        looping: bool,
        till: Option<f64>,
        from: impl FnOnce(Option<(&str, f64)>) -> Result<f64, E>,
    ) -> Result<(), E> {
        // Held until the order is sent, as `seek` and `stop` hold it, so the player's thread gets the orders in the
        // order they were decided in.
        let mut now = lock(&self.shared.now);
        let playing = now.as_ref().map(|n| {
            let place = lock(&self.shared.place).as_ref().and_then(|p| p.of(n.id)).unwrap_or(n.start);
            (n.key.as_str(), place)
        });
        let start = from(playing)?;
        let start = if start.is_finite() { start.max(0.0) } else { 0.0 };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        *now = Some(Now { id, key, start });
        self.send(Order::Play { id, sound, start, looping, till });
        Ok(())
    }

    /// [`Player::play_if`] for a sound read as it plays ([`Stream`]): from where the stream starts to the end of its
    /// file, however long. A move ([`Player::seek`]), or the output opened again, reads the file again from there.
    pub fn play_stream_if<E>(
        &self,
        stream: Stream,
        key: impl Into<String>,
        wanted: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let mut now = lock(&self.shared.now);
        wanted()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        *now = Some(Now { id, key: key.into(), start: stream.start_seconds() });
        self.send(Order::Stream { id, stream });
        Ok(())
    }

    /// Puts `sound` in the place of the loop playing under `key`, going on from where `from` says, given where the
    /// loop is now (both in seconds); `from` can say no (`None`), and is asked with nothing able to start or stop
    /// meanwhile. Only while that loop is the one playing: a stop, or another sound started meanwhile, isn't undone
    /// by it. Whether it took the loop's place.
    pub fn swap_looped(&self, sound: Arc<AudioData>, key: &str, from: impl FnOnce(f64) -> Option<f64>) -> bool {
        let mut now = lock(&self.shared.now);
        let Some(playing) = now.as_ref().filter(|n| n.key == key) else { return false };
        let place = lock(&self.shared.place).as_ref().and_then(|p| p.of(playing.id)).unwrap_or(playing.start);
        let Some(start) = from(place) else { return false };
        let start = if start.is_finite() { start.max(0.0) } else { 0.0 };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        *now = Some(Now { id, key: key.to_owned(), start });
        self.send(Order::Play { id, sound, start, looping: true, till: None });
        true
    }

    /// Plays on from `seconds` in the sound playing.
    pub fn seek(&self, seconds: f64) {
        let seconds = seconds.max(0.0);
        let mut now = lock(&self.shared.now);
        if let Some(now) = now.as_mut() {
            // A new id, so the place the output last gave (from before the move) isn't shown meanwhile.
            let new_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            self.send(Order::Seek { id: now.id, new_id, seconds });
            now.id = new_id;
            now.start = seconds;
        }
    }

    pub fn stop(&self) {
        let mut now = lock(&self.shared.now);
        *now = None;
        self.send(Order::Stop);
    }

    /// The key of the sound playing, or `None`.
    pub fn playing(&self) -> Option<String> {
        lock(&self.shared.now).as_ref().map(|n| n.key.clone())
    }

    /// Where the sound playing is, in seconds, or `None` when nothing is playing.
    pub fn position(&self) -> Option<f64> {
        let now = lock(&self.shared.now);
        let now = now.as_ref()?;
        let place = lock(&self.shared.place).as_ref().and_then(|p| p.of(now.id));
        Some(place.unwrap_or(now.start))
    }

    /// Plays through this output from now on (`None`: the computer's default), moving a sound that's playing. Before
    /// any sound has played it's only remembered, so the app's start opens nothing.
    pub fn choose(&self, name: Option<String>) {
        self.send(Order::Choose(name));
    }

    /// Looks at the outputs again, moving back to the chosen one if it has returned; [`Player::info`] then says where
    /// sound goes. Opens nothing while no sound is playing.
    pub fn check(&self) {
        self.send(Order::Check);
    }

    /// Where sound is going now.
    pub fn info(&self) -> OutputInfo {
        let mut info = lock(&self.shared.info).clone();
        let ms = |d: &Mutex<Option<Arc<AtomicU64>>>| {
            lock(d).as_ref().map(|d| d.load(Ordering::Relaxed)).filter(|us| *us > 0).map(|us| us as f64 / 1000.0)
        };
        info.delay_ms = ms(&self.shared.delay);
        info.mix_every_ms = ms(&self.shared.period);
        info
    }

    /// The outputs there are now, the computer's default first. Looking takes a moment (it waits for the player's
    /// thread), so call it off the window's thread.
    pub fn outputs(&self) -> Vec<String> {
        let (tx, rx) = channel();
        if self.orders.try_send(Order::List(tx)).is_err() {
            return Vec::new();
        }
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // The player's thread closes the output and ends by itself; nothing waits for it (it may be in a slow driver
        // call, and `on_end` may be what dropped the player).
        self.shared.quit.store(true, Ordering::Relaxed);
        let _ = self.orders.try_send(Order::Quit);
    }
}

/// The sound playing, as the player's thread keeps it to start again after the output is reopened.
struct Playing {
    id: u64,
    /// The sound, or for one read as it plays, its first part.
    sound: Arc<AudioData>,
    /// Where it was told to start, or had got to, in seconds.
    start: f64,
    looping: bool,
    /// Where it ends, in seconds, when that's before the sound's own end.
    till: Option<f64>,
    /// For a sound read as it plays: the file, to read it again from another place (none for one made in memory)…
    source: Option<stream::Source>,
    /// …and the rest of what was read, until it goes to the output's mixer.
    flow: Option<Box<Flow>>,
}

impl Playing {
    /// Whether it's read as it plays.
    fn streams(&self) -> bool {
        self.source.is_some() || self.flow.is_some()
    }
}

struct Open {
    output: Opened,
    to_mixer: SyncSender<ToMixer>,
    /// What its mixer hands back, taken by the player's thread ([`Keeper::take_from_mixer`]).
    from_mixer: Consumer<FromMixer>,
    place: Arc<Place>,
    /// Which opening this is, so word about an older one is ignored.
    opening: u64,
    /// Whether it was opened as the default (following it) rather than by name.
    as_default: bool,
}

/// The player's own thread: opens, moves and reopens the output, and passes orders to the mixer.
struct Keeper {
    outputs: Box<dyn Outputs>,
    inbox: Receiver<Order>,
    orders: SyncSender<Order>,
    shared: Arc<Shared>,
    on_end: OnEnd,
    /// The output chosen in Settings, or `None` for the computer's default.
    wanted: Option<String>,
    open: Option<Open>,
    openings: u64,
    playing: Option<Playing>,
    /// Why the sound playing (by its id) stopped part way, as its read said when its mixer let it go: told with its
    /// end, which comes just after.
    why_ended: Option<(u64, AudioError)>,
    /// Times the sound playing has reopened the output, losses close together.
    reopens: u32,
    failed_at: Option<Instant>,
    looked_at: Option<Instant>,
}

impl Keeper {
    fn run(mut self) {
        // Until when the output's thread may still hand something back with no sound playing.
        let mut settles = Instant::now();
        while !self.shared.quit.load(Ordering::Relaxed) {
            self.take_from_mixer();
            // While a sound waits for an output that wouldn't open, wake up to try again.
            let retry = self.playing.is_some() && self.open.is_none();
            let retry_at = self.failed_at.filter(|_| retry).map(|at| at + WAIT_AFTER_FAILING);
            // While the output's thread may hand something back, look every few milliseconds.
            let listening = self.open.is_some() && (self.playing.is_some() || Instant::now() < settles);
            let look_at = listening.then(|| Instant::now() + MIXER_LOOK);
            let order = match [retry_at, look_at].into_iter().flatten().min() {
                Some(at) => match self.inbox.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(order) => order,
                    Err(RecvTimeoutError::Timeout) => {
                        if retry_at.is_some_and(|r| r <= Instant::now()) {
                            self.retry();
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match self.inbox.recv() {
                    Ok(order) => order,
                    Err(_) => return,
                },
            };
            // What was handed back before the order came goes first: an end, then a move of the sound that ended.
            self.take_from_mixer();
            self.obey(order);
            settles = Instant::now() + MIXER_SETTLES;
        }
    }

    /// Takes what the open output's mixer handed back: an end is passed on, a sound is freed here.
    fn take_from_mixer(&mut self) {
        while let Some(m) = self.open.as_mut().and_then(|o| o.from_mixer.pop().ok()) {
            self.handed_back(m);
        }
    }

    fn handed_back(&mut self, m: FromMixer) {
        match m {
            FromMixer::Ended(id) => {
                let why = self.why_ended.take().filter(|(of, _)| *of == id).map(|(_, why)| why);
                self.ended_because(id, why.as_ref());
            }
            // Freed here, off the output's thread.
            FromMixer::Done(sound) => drop(sound),
            // Its channel let go, which stops its reader. When its read stopped part way, that's why it ended.
            FromMixer::DoneFlow(id, flow) => {
                if let Some(why) = flow.why_ended().filter(|_| self.playing.as_ref().is_some_and(|p| p.id == id)) {
                    self.why_ended = Some((id, why));
                }
                drop(flow);
            }
        }
    }

    /// Lets go of an output no longer used: closed first, so its mixer hands nothing more back, then what it handed
    /// back is taken (a sound that ended just then is still passed on).
    fn let_go(&mut self, old: Option<Open>) {
        let Some(Open { output, mut from_mixer, .. }) = old else { return };
        drop(output);
        while let Ok(m) = from_mixer.pop() {
            self.handed_back(m);
        }
    }

    fn obey(&mut self, order: Order) {
        match order {
            Order::Play { id, sound, start, looping, till } => {
                self.reopens = 0;
                self.playing = Some(Playing { id, sound, start, looping, till, source: None, flow: None });
                self.start_now();
            }
            Order::Stream { id, stream } => {
                self.reopens = 0;
                let start = stream.start_seconds();
                let Stream { source, first, more, said, start: frame } = stream;
                let flow = Some(Box::new(Flow::new(frame, more, said)));
                self.playing = Some(Playing { id, sound: first, start, looping: false, till: None, source, flow });
                self.start_now();
            }
            Order::Seek { id, new_id, seconds } => match self.playing.as_mut().filter(|p| p.id == id) {
                // Read as it plays: what was read is for where it was, so it's read again from there.
                Some(p) if p.streams() => {
                    p.id = new_id;
                    p.start = seconds;
                    p.flow = None;
                    if self.open.is_some() {
                        self.start_playing();
                    }
                }
                Some(p) => {
                    p.id = new_id;
                    p.start = seconds;
                    p.till = p.till.filter(|till| seconds < *till);
                    let from = seconds * f64::from(p.sound.sample_rate);
                    self.tell(ToMixer::Seek { id, new_id, from });
                }
                // It ended just before the move came.
                None => self.ended(new_id),
            },
            Order::Stop => {
                self.playing = None;
                self.tell(ToMixer::Stop);
            }
            Order::Choose(name) => {
                let same = self.wanted == name && self.open.as_ref().is_some_and(|o| o.as_default == name.is_none());
                self.wanted = name;
                self.looked_at = None;
                if !same && self.open.is_some() {
                    self.move_to(self.wanted.clone());
                }
            }
            Order::Check => self.look(true),
            Order::List(reply) => {
                let _ = reply.send(self.outputs.names());
            }
            Order::Output { opening, event } => {
                if !self.open.as_ref().is_some_and(|o| o.opening == opening) {
                    return;
                }
                match event {
                    Event::Lost(why) => {
                        // It played a while on this output first: not an output that keeps going, so this loss
                        // counts afresh.
                        let steady = self.open.as_ref().is_some_and(|o| {
                            o.place.played() >= u64::from(o.output.sample_rate).saturating_mul(STEADY_SECONDS).max(1)
                        });
                        if steady {
                            self.reopens = 0;
                        }
                        self.close(Some(why));
                        if self.playing.is_some() {
                            self.retry();
                        }
                    }
                    // The system moved the sound to the new default output itself: say where it goes now.
                    Event::Moved => {
                        if let Some(name) = self.outputs.default_name() {
                            lock(&self.shared.info).name = Some(name.clone());
                            if let Some(open) = self.open.as_mut() {
                                open.output.name = name;
                            }
                        }
                    }
                }
            }
            Order::Quit => {}
        }
    }

    /// Starts the sound just asked for: on the open output, or by opening one.
    fn start_now(&mut self) {
        if self.open.is_some() {
            self.start_playing();
            // After it has started, so a look that finds nothing to do (or can't move) doesn't hold it up.
            self.look(false);
        } else if !self.waiting() {
            self.open_fresh();
        }
    }

    /// Starts the sound playing on the open output from where it was: a sound read as it plays with what was read of
    /// it, or once that has gone to a mixer, read again from where it was. One that can't be read again ends.
    fn start_playing(&mut self) {
        let Some(p) = self.playing.as_mut() else { return };
        let order = if !p.streams() {
            let rate = f64::from(p.sound.sample_rate);
            let (from, till) = (p.start * rate, p.till.map(|till| till * rate));
            ToMixer::Play { id: p.id, sound: Arc::clone(&p.sound), from, looping: p.looping, till, flow: None }
        } else if let Some(flow) = p.flow.take() {
            let sound = Arc::clone(&p.sound);
            ToMixer::Play { id: p.id, sound, from: 0.0, looping: false, till: None, flow: Some(flow) }
        } else {
            match p.source.as_ref().map(|s| s.read_from(p.start)) {
                Some(Ok((sound, flow))) => {
                    ToMixer::Play { id: p.id, sound, from: 0.0, looping: false, till: None, flow: Some(flow) }
                }
                // It can't be read again: what was playing of it (before a move) stops too.
                read => {
                    let id = p.id;
                    self.tell(ToMixer::Stop);
                    self.ended_because(id, read.and_then(Result::err).as_ref());
                    return;
                }
            }
        };
        self.tell(order);
    }

    /// The sound `id` stopped by itself: if it's still the one playing, it's no longer, and the app is told.
    fn ended(&mut self, id: u64) {
        self.ended_because(id, None);
    }

    /// [`Keeper::ended`], telling the app `why` when it stopped because its file couldn't be read on.
    fn ended_because(&mut self, id: u64, why: Option<&AudioError>) {
        if self.playing.as_ref().is_some_and(|p| p.id == id) {
            self.playing = None;
        }
        let key = {
            let mut now = lock(&self.shared.now);
            match now.as_ref() {
                Some(n) if n.id == id => now.take().map(|n| n.key),
                _ => None,
            }
        };
        if let Some(key) = key {
            (self.on_end)(&key, why);
        }
    }

    /// Tries again to open an output for the sound playing, or gives the sound up once it has tried enough.
    fn retry(&mut self) {
        if self.reopens >= MAX_REOPENS {
            if let Some(id) = self.playing.as_ref().map(|p| p.id) {
                self.ended(id);
            }
            return;
        }
        self.reopens += 1;
        self.open_fresh();
    }

    /// Whether an output failed to open a moment ago, so a new sound shouldn't try yet.
    fn waiting(&self) -> bool {
        self.failed_at.is_some_and(|at| at.elapsed() < WAIT_AFTER_FAILING)
    }

    fn tell(&self, order: ToMixer) {
        if let Some(open) = &self.open {
            // Full only while the output has stopped asking for sound; it's then reopened, and starts the sound
            // playing afresh.
            let _ = open.to_mixer.try_send(order);
        }
    }

    /// Looks whether the output should move: the chosen one is back, or the default changed. At most every few
    /// seconds unless `now`. Opens nothing while no sound is playing.
    fn look(&mut self, now: bool) {
        if !now && self.looked_at.is_some_and(|at| at.elapsed() < LOOK_EVERY) {
            return;
        }
        self.looked_at = Some(Instant::now());
        let Some(open) = &self.open else {
            if now && self.playing.is_some() && !self.waiting() {
                self.open_fresh();
            }
            return;
        };
        let target = match &self.wanted {
            // On the default while the chosen one was away: is it back?
            Some(wanted) if open.as_default && self.outputs.names().contains(wanted) => Some(Some(wanted.clone())),
            Some(_) => None,
            // Following the default: has it moved? (Windows says so itself; a Mac or Linux may not.)
            None => self.outputs.default_name().filter(|d| *d != open.output.name).map(|_| None),
        };
        if let Some(target) = target {
            self.move_to(target);
        }
    }

    /// Where the sound playing has got to, kept for starting it again on another output.
    fn note_place(&mut self) {
        let (Some(open), Some(p)) = (&self.open, self.playing.as_mut()) else { return };
        if let Some(at) = open.place.of(p.id) {
            p.start = at;
            if let Some(now) = lock(&self.shared.now).as_mut().filter(|n| n.id == p.id) {
                now.start = at;
            }
        }
    }

    fn close(&mut self, why: Option<String>) {
        self.note_place();
        let old = self.open.take();
        self.let_go(old);
        *lock(&self.shared.delay) = None;
        *lock(&self.shared.period) = None;
        *lock(&self.shared.place) = None;
        *lock(&self.shared.info) = OutputInfo { problem: why, ..OutputInfo::default() };
    }

    /// Moves to `target` (`None`: the default) while an output is open. The new one is opened before the old one
    /// closes, so if it won't open, sound carries on where it was.
    fn move_to(&mut self, target: Option<String>) {
        match self.open_one(target.as_deref()) {
            Ok(open) => {
                self.note_place();
                self.install(open, None);
            }
            Err(why) => {
                let here = self.open.as_ref().map_or_else(String::new, |o| o.output.name.clone());
                lock(&self.shared.info).problem = Some(format!("{why}, so sound stays on {here}"));
            }
        }
    }

    /// Opens the output wanted, or the default when it won't open, while none is open.
    fn open_fresh(&mut self) {
        self.close(None);
        let opened = match self.wanted.clone() {
            Some(wanted) => match self.open_one(Some(&wanted)) {
                Ok(o) => Ok((o, None)),
                Err(why) => match self.open_one(None) {
                    Ok(o) => Ok((o, Some(format!("{why}, so sound goes to the default output")))),
                    Err(also) => Err(format!("{why}, and the default output wouldn't open either: {also}")),
                },
            },
            None => self.open_one(None).map(|o| (o, None)),
        };
        match opened {
            Ok((open, problem)) => self.install(open, problem),
            Err(why) => {
                self.failed_at = Some(Instant::now());
                lock(&self.shared.info).problem = Some(why);
                if self.reopens >= MAX_REOPENS
                    && let Some(id) = self.playing.as_ref().map(|p| p.id)
                {
                    self.ended(id);
                }
            }
        }
    }

    /// Makes `open` the output (closing any other) and starts the sound playing on it from where it was.
    fn install(&mut self, open: Open, problem: Option<String>) {
        self.failed_at = None;
        *lock(&self.shared.info) = OutputInfo {
            name: Some(open.output.name.clone()),
            sample_rate: open.output.sample_rate,
            channels: open.output.channels,
            delay_ms: None,
            mix_every_ms: None,
            problem,
        };
        *lock(&self.shared.delay) = Some(Arc::clone(&open.output.delay));
        *lock(&self.shared.period) = Some(Arc::clone(&open.output.period));
        *lock(&self.shared.place) = Some(Arc::clone(&open.place));
        let old = self.open.replace(open);
        self.let_go(old);
        self.start_playing();
    }

    /// Opens one output (`None`: the default) with a mixer of its own.
    fn open_one(&mut self, name: Option<&str>) -> Result<Open, String> {
        self.openings += 1;
        let opening = self.openings;
        let (to_mixer, inbox) = sync_channel(MIXER_INBOX);
        let place = Arc::new(Place::default());
        // Handed back without a lock or a wake-up on the output's thread: the player's thread takes it when it next
        // looks ([`MIXER_LOOK`]).
        let (mut to_player, from_mixer) = RingBuffer::new(FROM_MIXER);
        let tell: mix::Tell = Box::new(move |m| {
            // When it's full (the player's thread stuck) a finished sound is freed here instead; rare.
            let _ = to_player.push(m);
        });
        let mut mixer = Mixer::new(inbox, tell, Arc::clone(&place));
        let render: Render = Box::new(move |out, rate, channels| mixer.render(out, rate, channels));
        let events_to = self.orders.clone();
        let events: Events = Box::new(move |event| {
            let _ = events_to.try_send(Order::Output { opening, event });
        });
        let output = self.outputs.open(name, render, events)?;
        Ok(Open { output, to_mixer, from_mixer, place, opening, as_default: name.is_none() })
    }
}

#[cfg(test)]
mod tests;
