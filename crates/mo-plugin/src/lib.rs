//! The DAWmate test plugin: the first step of the CLAP plugin plan (2026-11-07). It proves the parts every
//! later step stands on, inside a real DAW:
//!
//! - the app's own Slint panel opens in the plugin window the DAW lends ([`window`]);
//! - it lists sounds from the app's sound library, read-only, off the DAW's threads ([`library`]);
//! - a click plays a sound through the track, without ever stalling the DAW's audio ([`audition`]);
//! - it lists every CLAP extension the DAW has ([`check`]), to settle which of the plan's extensions Bitwig 6.1
//!   offers.
//!
//! It shows in the DAW as the instrument "DAWmate" (Solomon, 2026-11-25: the installer brings it; it was "DAWmate
//! (test)", and before that "Music Organiser (test)"; its ID is still the first one, so songs that have it go on
//! loading it). The notes played into it are read for their chords
//! ([`chordcheck`]) and passed on out with Thru on. It writes one thing in the app's files: a curve edited in its
//! Curves tab, kept as a new curve in `curves.db` ([`curves::save_as_new`]; Solomon, 20 Nov 2026). And, as the app
//! does, copies of sounds in the export folder: a sound dragged out trimmed, and an edit made in its Edit strip, saved
//! or dragged out (never a sound's own file: rule 2).
//!
//! A DAW calls a plugin from several threads: the main thread (opening the window, starting and stopping the audio)
//! and the audio thread ([`Processor`]). What they share lives in [`Instance`].

// The CLAP plugin wrapper (clack) catches a panic in any call the DAW makes and tells the DAW the call failed; the
// window's own events (drawing, the mouse, keys, its timer) come through Windows' window code instead, so the window
// catches its own (`window.rs`); background threads catch theirs too. Each is written to the plugin's crash note
// ([`threads`]).

pub mod audition;
pub mod check;
pub mod chordcheck;
pub mod curves;
pub mod drag;
pub mod entry;
pub mod favourites;
mod folders;
pub mod galaxy;
mod gpu;
mod kept;
pub mod knobs;
pub mod library;
pub mod listen;
pub mod log;
pub mod midi;
pub mod preset_files;
pub mod presets;
pub mod record;
pub mod state;
pub mod takes;
mod threads;
mod track;
pub mod waves;
mod widths;
mod window;

#[allow(clippy::unwrap_used, clippy::expect_used)]
mod ui {
    slint::include_modules!();
}
pub use ui::{
    ChordBox, ClipTile, CurveEditorData, CurveLine, EditChip, EditMark, EditRoom, EditorDot, ExtensionLine,
    FilterChoice, FilterView, InputLine, LabelLine, MenuItem, Panel, PartLine, PresetLine, RulerMark, SkyName,
    SliceCut, SoundEdit, SoundLine, SweptLine, TakeLine, Theme, TrailDot, YearBar,
};

use audition::{Player, Playing};
use check::Offered;
use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts, PluginAudioPortsImpl,
};
use clack_extensions::gui::{
    AspectRatioStrategy, GuiApiType, GuiConfiguration, GuiResizeHints, GuiSize, PluginGui, PluginGuiImpl, Window,
};
use clack_extensions::log::{HostLog, LogSeverity};
use clack_extensions::note_ports::{
    NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts, PluginNotePortsImpl,
};
use clack_extensions::params::{
    HostParams, ParamDisplayWriter, ParamInfoWriter, ParamRescanFlags, PluginAudioProcessorParams,
    PluginMainThreadParams, PluginParams,
};
use clack_extensions::preset_discovery::prelude::{HostPresetLoad, Location, PluginPresetLoad, PluginPresetLoadImpl};
use clack_extensions::remote_controls::{PluginRemoteControls, PluginRemoteControlsImpl, RemoteControlsPageWriter};
use clack_extensions::render::{PluginRender, PluginRenderImpl, RenderMode};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_extensions::track_info::{HostTrackInfo, PluginTrackInfo, PluginTrackInfoImpl, TrackInfoBuffer};
use clack_plugin::events::io::{InputEvents, OutputEvents};
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::sync::{Arc, Mutex};

/// What the plugin's threads share: set up when the DAW makes the plugin.
pub struct Instance {
    /// The DAW and its version: "Bitwig Studio 6.1.6".
    pub host: String,
    /// Which CLAP extensions the DAW has.
    pub offered: Vec<Offered>,
    /// The track the plugin is on, when the DAW says.
    pub track: Mutex<String>,
    /// The track's colour (red, green, blue), when the DAW says.
    pub track_colour: Mutex<Option<[u8; 3]>>,
    pub player: Arc<Player>,
    /// The plugin's knobs in the DAW ([`knobs`]).
    pub knobs: knobs::Knobs,
    /// Takes recorded from the DAW's input or a sound card ([`record`]).
    pub recorder: Arc<record::Recorder>,
    /// What it hears at its input ([`listen`]).
    pub listener: Arc<listen::Listener>,
    /// The chords played into its note input ([`chordcheck`]).
    pub chords: Arc<chordcheck::Checker>,
    /// The tab the window showed last: it opens on it again.
    pub view: std::sync::atomic::AtomicI32,
    /// The recording part of the window is open (it starts folded away, and stays as it was left while loaded).
    pub record_open: std::sync::atomic::AtomicBool,
    /// What Record records from, as its menu was left while loaded: a sound card's input by its name, "" for the DAW's
    /// input; and which side of it (0 both, 1 left, 2 right). A window opened again records from it too (the 26 Nov
    /// review's CP-4: it went back to the DAW's input, both sides).
    pub record_from: Mutex<String>,
    pub record_side: std::sync::atomic::AtomicI32,
    /// Counts the DAW's loads of a state that set them, so an open window shows what a load said (an undo, a preset):
    /// it compares this with the count it showed last.
    pub record_loaded: std::sync::atomic::AtomicU64,
    /// What the last window left playing as it closed, for the next one ([`window::LeftPlaying`]).
    pub(crate) left_playing: Mutex<Option<window::LeftPlaying>>,
    /// The Sounds tab's Edit strip as the last window left it, for the next one: each sound's edits and their undo
    /// are where they were for as long as the plugin stays loaded (none before the first window, and while one is
    /// open: the window has it then).
    pub(crate) edit_strip: Mutex<Option<mo_app::edit_strip::Strip>>,
    /// The sends of the strip's slices (to Bitwig, or to their folder): the plugin's and not a window's, so one that
    /// ends once its window has gone is heard by the next ([`window::Sends`]).
    pub(crate) edit_sends: Arc<window::Sends>,
    /// The shuffled order's seed: the same each time the window opens, so it opens on the list it showed.
    pub seed: u64,
    /// Keeps what the window read while the plugin is loaded ([`kept`]).
    _alive: kept::Alive,
}

pub struct MoPlugin;

impl Plugin for MoPlugin {
    type AudioProcessor<'a> = Processor;
    type Shared<'a> = Shared;
    type MainThread<'a> = MainThread<'a>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&Shared>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginNotePorts>()
            .register::<PluginGui>()
            .register::<PluginTrackInfo>()
            .register::<PluginParams>()
            .register::<PluginRemoteControls>()
            .register::<PluginPresetLoad>()
            .register::<PluginRender>()
            .register::<PluginState>();
    }
}

impl DefaultPluginFactory for MoPlugin {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::{INSTRUMENT, SAMPLER, STEREO};
        PluginDescriptor::new("com.silkie86.music-organiser.test", "DAWmate")
            .with_vendor("DAWmate")
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_description("Browse and play your sounds inside the DAW (test version)")
            .with_features([INSTRUMENT, SAMPLER, STEREO])
    }

    fn new_shared(host: HostSharedHandle<'_>) -> Result<Shared, PluginError> {
        let info = host.info();
        threads::pin_the_file();
        threads::note_crashes();
        // The tests' stand-in DAW gets no log: tests never write to the real logs folder (rule 11). Nor is the
        // graphics card looked for in it.
        let real = info.vendor().map(|v| v.to_bytes()) != Some(TESTS_VENDOR.as_bytes());
        if real {
            log::start(&format!("DAWmate test plugin {} in {}", env!("CARGO_PKG_VERSION"), check::host_line(&info)));
            // It keeps one data folder for as long as the DAW runs and saves takes there: the app's start mustn't
            // move the data folder from under it (DF-3).
            hold_data_folder();
            // A take cut off last time (the DAW closed or crashed as it was saved) is saved now.
            threads::background("mo-plugin-mend", record::mend_cut_off_takes);
        }
        let offered = check::ask(&info);
        let yes = offered.iter().filter(|o| o.offered).count();
        log::line("Plugin", &format!("Added to a track; the DAW offers {yes} of {} CLAP extensions", offered.len()));
        Ok(Shared {
            instance: Arc::new(Instance {
                host: check::host_line(&info),
                offered,
                track: Mutex::new(String::new()),
                track_colour: Mutex::new(None),
                player: Arc::new(Player::default()),
                knobs: knobs::Knobs::default(),
                recorder: Arc::default(),
                listener: Arc::default(),
                chords: Arc::default(),
                view: std::sync::atomic::AtomicI32::new(0),
                record_open: std::sync::atomic::AtomicBool::new(false),
                record_from: Mutex::new(String::new()),
                record_side: std::sync::atomic::AtomicI32::new(0),
                record_loaded: std::sync::atomic::AtomicU64::new(0),
                left_playing: Mutex::new(None),
                edit_strip: Mutex::new(None),
                edit_sends: Arc::default(),
                seed: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos() as u64),
                _alive: kept::Alive::new(),
            }),
            _card: real.then(gpu::hold),
        })
    }

    fn new_main_thread<'a>(host: HostMainThreadHandle<'a>, shared: &'a Shared) -> Result<MainThread<'a>, PluginError> {
        let main = MainThread {
            host,
            track_info: host.shared().info().get_extension::<HostTrackInfo>(),
            log: host.shared().info().get_extension::<HostLog>(),
            preset_load: host.shared().info().get_extension::<HostPresetLoad>(),
            params: host.shared().info().get_extension::<HostParams>(),
            shared,
            window: RefCell::new(None),
            scale: Cell::new(1.0),
            panel: Cell::new((window::WIDTH, window::HEIGHT)),
        };
        main.read_track();
        Ok(main)
    }
}

/// Who the tests' stand-in DAW says made it (`tests/host.rs`): the plugin keeps no log in it.
pub const TESTS_VENDOR: &str = "DAWmate tests";

pub struct Shared {
    pub instance: Arc<Instance>,
    /// This copy's hold on the graphics card the panel is drawn with (`gpu.rs`).
    _card: Option<gpu::Held>,
}

impl PluginShared<'_> for Shared {}

impl Drop for Shared {
    /// The plugin is going: a take under way is saved before the DAW can end (the 14 Nov review's RC-1).
    fn drop(&mut self) {
        self.instance.recorder.finish_before_going(std::time::Duration::from_secs(5));
    }
}

pub struct MainThread<'a> {
    host: HostMainThreadHandle<'a>,
    track_info: Option<HostTrackInfo>,
    log: Option<HostLog>,
    preset_load: Option<HostPresetLoad>,
    params: Option<HostParams>,
    shared: &'a Shared,
    window: RefCell<Option<baseview::Window>>,
    /// The screen's scaling the DAW gave (Windows and Linux): the window's size in pixels is the panel's times it.
    scale: Cell<f64>,
    /// The panel's size in its own units (before the screen's scaling) once the DAW has resized it: kept while the
    /// plugin is loaded, so the window opens again at the size it was dragged to.
    panel: Cell<(f64, f64)>,
}

impl<'a> PluginMainThread<'a, Shared> for MainThread<'a> {}

impl MainThread<'_> {
    /// Asks the DAW which track the plugin is on.
    fn read_track(&self) {
        let Some(track_info) = self.track_info else { return };
        let mut host = self.host;
        let mut buffer = TrackInfoBuffer::new();
        let info = track_info.get(&mut host, &mut buffer);
        let name = info
            .as_ref()
            .and_then(|info| info.name().map(|n| String::from_utf8_lossy(n).trim_end_matches('\0').to_owned()))
            .unwrap_or_default();
        // A see-through colour is the DAW's "none".
        let colour = info.and_then(|info| info.color()).filter(|c| c.alpha > 0).map(|c| [c.red, c.green, c.blue]);
        *threads::lock(&self.shared.instance.track) = name;
        *threads::lock(&self.shared.instance.track_colour) = colour;
    }

    /// The panel's size as the DAW counts it: in pixels at the scaling it gave (Windows, Linux), or in points (Mac).
    fn panel_size(&self) -> (u32, u32) {
        let scale = self.daw_scale();
        let (width, height) = self.panel.get();
        ((width * scale).round() as u32, (height * scale).round() as u32)
    }

    /// How many of the DAW's units one of the panel's is.
    fn daw_scale(&self) -> f64 {
        if logical_sizes() { 1.0 } else { self.scale.get() }
    }

    /// The size nearest `asked` (in the DAW's units) the panel can be, never bigger than asked unless that's under
    /// the smallest: as the panel's own size and in the DAW's units.
    fn fitted(&self, asked: GuiSize) -> ((f64, f64), GuiSize) {
        let scale = self.daw_scale();
        let panel = fit_panel(f64::from(asked.width) / scale, f64::from(asked.height) / scale);
        (panel, GuiSize { width: (panel.0 * scale).round() as u32, height: (panel.1 * scale).round() as u32 })
    }

    /// A line in the DAW's log (Bitwig: Help, Show log), when the DAW keeps one.
    fn say(&self, severity: LogSeverity, line: &str) {
        let (Some(log), Ok(line)) = (self.log, CString::new(line.replace('\0', " "))) else { return };
        log.log(&self.host.shared(), severity, &line);
    }
}

/// The DAW keeps the plugin's state in its project and hands it back (`state.rs`).
impl PluginStateImpl for MainThread<'_> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        use std::io::Write;
        let instance = &self.shared.instance;
        let from = threads::lock(&instance.record_from).clone();
        let record =
            state::Record { from: &from, side: instance.record_side.load(std::sync::atomic::Ordering::Relaxed) };
        let state = state::write(self.panel.get(), |k| instance.knobs.get(k), record);
        output.write_all(state.as_bytes()).map_err(|_| PluginError::Message("The DAW didn't take the plugin's state"))
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        use std::io::Read;
        let mut state = Vec::new();
        // A state the DAW can't hand over whole is the one thing that fails; whatever it says is taken as it can be.
        input
            .take(state::MOST)
            .read_to_end(&mut state)
            .map_err(|_| PluginError::Message("The DAW couldn't hand the plugin's state back"))?;
        let kept = state::read(&String::from_utf8_lossy(&state));
        if let Some((width, height)) = kept.panel {
            // For the next time the window opens: an open one keeps the size it has.
            self.panel.set(fit_panel(width, height));
        }
        // The knobs where the project left them (the 14 Nov review's PL-4); the DAW then reads them again, which it
        // doesn't record as turns.
        for &(knob, value) in &kept.knobs {
            self.shared.instance.knobs.restore(knob, value, &self.shared.instance.player);
        }
        if let (false, Some(params)) = (kept.knobs.is_empty(), self.params) {
            params.rescan(&self.host, ParamRescanFlags::VALUES);
        }
        // What Record records from, as the project left it (the 26 Nov review's CP-4, kept with the project too): the
        // next window opens on it, and an open one shows it at its next tick. A state from before Record was kept says
        // the DAW's input, both sides. An input that isn't there now is shown, and recorded from, as the DAW's input
        // (`window.rs`), with its name kept for when it's back.
        if let (Some(from), Some(side)) = (kept.record_from.clone(), kept.record_side) {
            let instance = &self.shared.instance;
            *threads::lock(&instance.record_from) = from;
            instance.record_side.store(side, std::sync::atomic::Ordering::Relaxed);
            instance.record_loaded.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        log::line("State", &format!("The DAW handed back the plugin's state: {kept:?}"));
        Ok(())
    }
}

/// A favourite picked in the DAW's browser ([`favourites`]): it plays.
impl PluginPresetLoadImpl for MainThread<'_> {
    fn load_from_location(&self, location: Location, load_key: Option<&std::ffi::CStr>) -> Result<(), PluginError> {
        let id =
            favourites::sound_of(location, load_key).ok_or(PluginError::Message("Not one of the plugin's presets"))?;
        if let Some(sounds_db) = favourites::sounds_db(self.host.shared().info().vendor()) {
            favourites::play(&self.shared.instance.player, sounds_db, id);
        }
        if let Some(preset_load) = self.preset_load {
            preset_load.loaded(&self.host, location, load_key);
        }
        Ok(())
    }
}

impl PluginTrackInfoImpl for MainThread<'_> {
    fn changed(&self) {
        // Shown the next time the panel opens.
        self.read_track();
    }
}

/// The DAW's knobs for the plugin ([`knobs`]): what they are, and their changes while the track's audio is stopped.
impl PluginMainThreadParams for MainThread<'_> {
    fn count(&self) -> u32 {
        knobs::Knob::ALL.len() as u32
    }

    fn get_info(&self, param_index: u32, info: &mut ParamInfoWriter) {
        knobs::Knobs::info(param_index, info);
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        self.shared.instance.knobs.value(param_id)
    }

    fn value_to_text(&self, param_id: ClapId, value: f64, writer: &mut ParamDisplayWriter) -> std::fmt::Result {
        self.shared.instance.knobs.words(param_id, value, writer)
    }

    fn text_to_value(&self, param_id: ClapId, text: &std::ffi::CStr) -> Option<f64> {
        knobs::Knobs::read_words(param_id, &text.to_string_lossy())
    }

    fn flush(&self, input: &InputEvents, output: &mut OutputEvents) {
        let instance = &self.shared.instance;
        instance.knobs.exchange(input, output, &instance.player, None);
    }
}

/// The page the DAW shows the knobs on (Bitwig: the device's remote controls).
impl PluginRemoteControlsImpl for MainThread<'_> {
    fn count(&self) -> u32 {
        1
    }

    fn get(&self, page_index: u32, writer: &mut RemoteControlsPageWriter) {
        if page_index == 0 {
            knobs::Knobs::page(writer);
        }
    }
}

/// The knobs' changes between blocks of sound, while the track's audio runs.
impl PluginAudioProcessorParams for Processor {
    fn flush(&mut self, input: &InputEvents, output: &mut OutputEvents) {
        self.instance.knobs.exchange(input, output, &self.instance.player, Some(&mut self.playing));
    }
}

/// The audio thread's part: plays what the panel picked.
pub struct Processor {
    /// What the threads share: the knobs.
    instance: Arc<Instance>,
    playing: Playing,
    /// The panel's player: told the DAW's tempo.
    player: Arc<Player>,
    /// Room for the right side when the DAW gives only one output channel (made here, not on the audio thread).
    spare: Vec<f32>,
    /// The take of the DAW's input under way, while there is one ([`record::Recorder::feed_for`]).
    feed: Option<mo_audio::record::Feed>,
    /// The listener's half on the audio thread: each block of the input goes in ([`listen`]).
    tap: mo_listen::Tap,
    /// The sample rate, for where the song is at a block's end.
    rate: f64,
    /// Chord check's half on the audio thread: the notes played in, with their beats ([`chordcheck`]).
    catch: chordcheck::Catch,
}

impl<'a> PluginAudioProcessor<'a, Shared, MainThread<'a>> for Processor {
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &MainThread<'a>,
        shared: &'a Shared,
        audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        let rate = audio_config.sample_rate.round().clamp(1.0, f64::from(u32::MAX)) as u32;
        log::line(
            "Audio",
            &format!(
                "The DAW started the track's audio: {rate} Hz, up to {} frames at a time",
                audio_config.max_frames_count
            ),
        );
        shared.instance.recorder.set_rate(rate);
        let (tap, ear) = mo_listen::tap(audio_config.sample_rate, 2);
        shared.instance.listener.start(ear);
        let catch = shared.instance.chords.start();
        Ok(Processor {
            catch,
            feed: None,
            tap,
            rate: audio_config.sample_rate,
            instance: Arc::clone(&shared.instance),
            playing: shared.instance.player.start(rate),
            player: Arc::clone(&shared.instance.player),
            spare: vec![0.0; audio_config.max_frames_count as usize],
        })
    }

    fn process(&mut self, process: Process, mut audio: Audio, events: Events) -> Result<ProcessStatus, PluginError> {
        use clack_plugin::events::event_types::TransportFlags;
        // The DAW's tempo, for MIDI parts played at it (a plain store: nothing here waits).
        if let Some(transport) = process.transport
            && transport.flags.contains(TransportFlags::HAS_TEMPO)
        {
            self.player.set_tempo(transport.tempo);
        }
        // Where the DAW's song is: a part plays in step with it while it plays, and stops when it stops.
        let song = process.transport.filter(|t| t.flags.contains(TransportFlags::HAS_BEATS_TIMELINE)).map(|t| {
            audition::Song {
                playing: t.flags.contains(TransportFlags::IS_PLAYING),
                beats: t.song_pos_beats.to_float(),
                tempo: t.flags.contains(TransportFlags::HAS_TEMPO).then_some(t.tempo),
                // Beats a bar: a 6/8 bar is three (quarter-note) beats.
                bar: (t.flags.contains(TransportFlags::HAS_TIME_SIGNATURE) && t.time_signature_denominator > 0).then(
                    || {
                        let len = f64::from(t.time_signature_numerator) * 4.0 / f64::from(t.time_signature_denominator);
                        (t.bar_start.to_float(), len)
                    },
                ),
            }
        });
        // The notes played in, for Chord check (and Thru), each with its beat: the song's while it plays.
        let clock = chordcheck::Clock {
            song: song
                .filter(|s| s.playing)
                .map(|s| chordcheck::SongAt { beat: s.beats, bar: s.bar.filter(|(_, len)| *len > 0.0) }),
            beats_a_frame: chordcheck::Clock::beats_a_frame(
                process.transport.filter(|t| t.flags.contains(TransportFlags::HAS_TEMPO)).map(|t| t.tempo),
                self.rate,
            ),
            frames: audio.frames_count(),
        };
        self.catch.block(events.input, clock);
        // The DAW's knobs turned, and the panel's changes told back. (A knob turned partway through the block counts
        // from its start: a knob here picks and switches, it doesn't shape the sound.)
        self.instance.knobs.exchange(events.input, events.output, &self.instance.player, Some(&mut self.playing));
        // The input: listened to always, and recorded while a take of the DAW's input is under way, as it came.
        self.instance.recorder.feed_for(&mut self.feed);
        let mut frames = 0;
        if let Some(input) = audio.input_port(0)
            && let Ok(channels) = input.channels()
            && let Some(channels) = channels.into_f32()
        {
            let first = channels.channel(0).unwrap_or(&[]);
            let second = channels.channel(1).unwrap_or(first);
            frames = first.len().max(second.len());
            // How loud it is, for the Record from menu's meter (a plain store: nothing here waits).
            let peak = first.iter().chain(second).fold(0.0f32, |m, s| m.max(s.abs()));
            self.instance.recorder.daw_level.note(peak);
            self.tap.push(&[first, second]);
            if let Some(feed) = &mut self.feed {
                feed.push(&[first, second]);
            }
        }
        // Where the song is at the block's end, for the bar the heard notes go in.
        let place = song.filter(|s| s.playing).map(|s| {
            let speed = s.tempo.unwrap_or(120.0) / 60.0;
            listen::Place {
                beat: s.beats + frames as f64 / self.rate * speed,
                beats_a_second: speed,
                bar: s.bar.map(|(_, len)| len),
            }
        });
        self.instance.listener.tell(self.tap.frames(), place);
        let Some(mut port) = audio.output_port(0) else { return Ok(ProcessStatus::Continue) };
        let Some(mut channels) = port.channels()?.into_f32() else { return Ok(ProcessStatus::Continue) };
        if channels.channel_count() >= 2 {
            let (mut left, mut right) = channels.split_at_mut(1);
            if let (Some(left), Some(right)) = (left.channel_mut(0), right.channel_mut(0)) {
                let len = left.len().min(right.len());
                self.playing.fill_in_song(&mut left[..len], &mut right[..len], song);
            }
        } else if let Some(only) = channels.channel_mut(0) {
            let len = only.len().min(self.spare.len());
            self.playing.fill_in_song(&mut only[..len], &mut self.spare[..len], song);
            // More frames than the DAW said it would ever ask for: the rest stays quiet.
            only[len..].fill(0.0);
        }
        // A part's notes going out (Send MIDI) and what was played in passed on as it came (Thru), after the knobs'
        // changes (all at the block's start), in the order of their place in the block: the DAW wants them in order.
        let mut sent = self.playing.sent().iter().peekable();
        let mut played = events.input.iter().filter(|e| self.catch.passes(e)).peekable();
        loop {
            use clack_plugin::events::event_types::{NoteOffEvent, NoteOnEvent};
            use clack_plugin::events::{Match, Pckn};
            // No room left in the DAW's list: the rest go with nothing said (the DAW's list is far bigger than a
            // block's notes).
            let sent_first = match (sent.peek(), played.peek()) {
                (Some(s), Some(p)) => s.offset <= p.header().time(),
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if sent_first {
                let Some(note) = sent.next() else { break };
                let at = Pckn::new(0u16, 0u16, u16::from(note.key), Match::<u32>::All);
                let _ = if note.on {
                    events.output.try_push(NoteOnEvent::new(note.offset, at, note.velocity))
                } else {
                    events.output.try_push(NoteOffEvent::new(note.offset, at, note.velocity))
                };
            } else if let Some(event) = played.next() {
                let _ = events.output.try_push(event);
            }
        }
        // Always on: a pick can start playing at any moment.
        Ok(ProcessStatus::Continue)
    }

    fn deactivate(self, main_thread: &MainThread<'a>) {
        main_thread.shared.instance.player.stop_all();
        // Record says to turn the track on again, as before the first start (a take under way read the rate already).
        main_thread.shared.instance.recorder.set_rate(0);
        main_thread.shared.instance.listener.stop();
        main_thread.shared.instance.chords.stop();
        log::line("Audio", "The DAW stopped the track's audio");
    }
}

impl PluginAudioPortsImpl for MainThread<'_> {
    fn count(&self, _is_input: bool) -> u32 {
        1
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        // In: what Record takes from the DAW (Bitwig's sidechain for an instrument). Not the main input: the plugin
        // makes its sound, it doesn't change the track's.
        if is_input && index == 0 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(3),
                name: b"In",
                channel_count: 2,
                flags: AudioPortFlags::empty(),
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: None,
            });
        }
        if !is_input && index == 0 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(1),
                name: b"Sounds",
                channel_count: 2,
                flags: AudioPortFlags::IS_MAIN,
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: None,
            });
        }
    }
}

impl PluginNotePortsImpl for MainThread<'_> {
    fn count(&self, _is_input: bool) -> u32 {
        // One in (the notes Chord check reads), one out: a MIDI part's notes with Send MIDI on, and the notes played in
        // with Thru on.
        1
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut NotePortInfoWriter) {
        if index != 0 {
            return;
        }
        writer.set(&NotePortInfo {
            id: ClapId::new(if is_input { 1 } else { 2 }),
            name: if is_input { b"Notes" } else { b"Parts out" },
            preferred_dialect: Some(NoteDialect::Clap),
            supported_dialects: NoteDialects::CLAP | NoteDialects::MIDI,
        });
    }
}

/// The DAW says when it writes its song to a file faster than it plays (an export, a bounce): nothing starts by itself
/// then ([`Player::set_exporting`]). An export made at the speed of the song isn't told apart from Play. CLAP doesn't say
/// that a DAW must tell when it's over, so a sound picked by hand always plays.
impl PluginRenderImpl for MainThread<'_> {
    fn has_hard_realtime_requirement(&self) -> bool {
        false
    }

    fn set(&self, mode: RenderMode) -> Result<(), PluginError> {
        let exporting = mode == RenderMode::Offline;
        self.shared.instance.player.set_exporting(exporting);
        let what = if exporting {
            "The DAW is exporting: nothing starts by itself till it's done, or till a sound is picked"
        } else {
            "The DAW plays live"
        };
        log::line("Audio", what);
        Ok(())
    }
}

/// The panel size nearest `width` by `height` that the panel can be: between the smallest it still fits in and the
/// biggest a screen could be. A size that isn't a number gives the size it opens at.
fn fit_panel(width: f64, height: f64) -> (f64, f64) {
    let fit = |asked: f64, least: f64, most: f64, usual: f64| {
        if asked.is_finite() { asked.clamp(least, most) } else { usual }
    };
    (
        fit(width, window::LEAST_WIDTH, window::MOST_WIDTH, window::WIDTH),
        fit(height, window::LEAST_HEIGHT, window::MOST_HEIGHT, window::HEIGHT),
    )
}

/// Whether the DAW gives and takes window sizes in points before the screen's scaling (Mac) rather than in pixels.
fn logical_sizes() -> bool {
    GuiApiType::default_for_current_platform().is_some_and(|api| api.uses_logical_size())
}

/// The window kinds the plugin can draw in: the system's own (Windows, Mac, Linux X11), inside the DAW's window.
fn embedded(configuration: &GuiConfiguration) -> bool {
    !configuration.is_floating
        && GuiApiType::default_for_current_platform().is_some_and(|api| configuration.api_type == api)
}

impl PluginGuiImpl for MainThread<'_> {
    fn is_api_supported(&self, configuration: GuiConfiguration) -> bool {
        embedded(&configuration)
    }

    fn get_preferred_api(&self) -> Option<GuiConfiguration<'_>> {
        Some(GuiConfiguration { api_type: GuiApiType::default_for_current_platform()?, is_floating: false })
    }

    fn create(&self, configuration: GuiConfiguration) -> Result<(), PluginError> {
        if embedded(&configuration) { Ok(()) } else { Err(PluginError::Message("This window kind isn't supported")) }
    }

    fn destroy(&self) {
        // Its window goes, and Slint's panel with it.
        if self.window.borrow_mut().take().is_some() {
            log::line("Window", "Closed");
        }
    }

    fn set_scale(&self, scale: f64) -> Result<(), PluginError> {
        if scale.is_finite() && scale > 0.0 {
            self.scale.set(scale);
        }
        log::line("Window", &format!("The DAW gave the screen's scaling: {scale}"));
        Ok(())
    }

    fn get_size(&self) -> Option<GuiSize> {
        let (width, height) = self.panel_size();
        Some(GuiSize { width, height })
    }

    fn can_resize(&self) -> bool {
        true
    }

    fn get_resize_hints(&self) -> Option<GuiResizeHints> {
        Some(GuiResizeHints {
            can_resize_horizontally: true,
            can_resize_vertically: true,
            strategy: AspectRatioStrategy::Disregard,
        })
    }

    fn adjust_size(&self, size: GuiSize) -> Option<GuiSize> {
        Some(self.fitted(size).1)
    }

    fn set_size(&self, size: GuiSize) -> Result<(), PluginError> {
        let (panel, fitted) = self.fitted(size);
        self.panel.set(panel);
        if let Some(window) = self.window.borrow().as_ref() {
            let size: baseview::dpi::Size = if logical_sizes() {
                baseview::dpi::LogicalSize::new(panel.0, panel.1).into()
            } else {
                baseview::dpi::PhysicalSize::new(fitted.width, fitted.height).into()
            };
            window.resize(size).map_err(|_| PluginError::Message("Couldn't resize the plugin's window"))?;
        }
        Ok(())
    }

    fn set_parent(&self, parent: Window) -> Result<(), PluginError> {
        self.read_track();
        let (width, height) = self.panel_size();
        let size = if logical_sizes() {
            baseview::dpi::LogicalSize::new(f64::from(width), f64::from(height)).into()
        } else {
            baseview::dpi::PhysicalSize::new(width, height).into()
        };
        let started = std::time::Instant::now();
        match window::open(&parent, size, Arc::clone(&self.shared.instance)) {
            Ok(window) => {
                *self.window.borrow_mut() = Some(window);
                log::took("Window", &format!("Opened at {width} x {height}"), started);
                Ok(())
            }
            Err(why) => {
                log::line("Window", &format!("Couldn't open: {why}"));
                self.say(LogSeverity::Error, &format!("DAWmate: {why}"));
                Err(PluginError::Message("Couldn't open the plugin's window"))
            }
        }
    }

    fn set_transient(&self, _window: Window) -> Result<(), PluginError> {
        Ok(())
    }

    fn show(&self) -> Result<(), PluginError> {
        if let Some(window) = self.window.borrow().as_ref() {
            let _ = window.show();
        }
        Ok(())
    }

    fn hide(&self) -> Result<(), PluginError> {
        if let Some(window) = self.window.borrow().as_ref() {
            let _ = window.hide();
        }
        Ok(())
    }
}

clack_export_entry!(entry::MoEntry);

/// Holds the data folder's open lock for as long as the DAW runs (DF-3), once per DAW process. A start of the app may
/// hold it alone for a moment as it switches folders: then this keeps trying in the background, and says in the
/// plugin's own log when the switch left this DAW on the old folder, where takes go until the DAW restarts (DA-6).
fn hold_data_folder() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let say_if_moved = || {
            if let Some(now) = mo_app::data_move::folder_moved_since() {
                log::line(
                    "Data folder",
                    &format!(
                        "The app now keeps its data in {}, but this DAW started on {}: takes saved here go there \
                         until the DAW is restarted",
                        now.display(),
                        mo_app::paths::data_dir().display()
                    ),
                );
            }
        };
        match mo_app::data_move::hold_open_lock() {
            Ok(()) => say_if_moved(),
            Err(why) => {
                log::line("Data folder", &format!("{why}; trying again in the background"));
                threads::background("mo-plugin-data-lock", move || {
                    for _ in 0..HOLD_TRIES {
                        std::thread::sleep(std::time::Duration::from_secs(5));
                        if mo_app::data_move::hold_open_lock().is_ok() {
                            say_if_moved();
                            return;
                        }
                    }
                    log::line(
                        "Data folder",
                        "Gave up holding the data folder's lock: a switch could leave this DAW behind",
                    );
                });
            }
        }
    });
}

/// How many times, 5 s apart, the plugin tries the data folder's lock again: 2 minutes, longer than a switch (at most
/// 90 s), and short, as a DAW on a Mac may unload the plugin under a sleeping thread.
const HOLD_TRIES: u32 = 24;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_fits_what_the_daw_asks_within_its_limits() {
        assert_eq!(fit_panel(900.0, 700.0), (900.0, 700.0));
        assert_eq!(fit_panel(10.0, 10.0), (window::LEAST_WIDTH, window::LEAST_HEIGHT));
        assert_eq!(fit_panel(1e9, 600.0), (window::MOST_WIDTH, 600.0));
        assert_eq!(fit_panel(f64::NAN, f64::INFINITY), (window::WIDTH, window::HEIGHT));
    }
}
