//! A stand-in for the DAWmate link in Bitwig, for tests: no test reaches a real Bitwig (rule 11). It listens
//! on a free port on this computer, greets each connection as extension 3.34 does, and answers `hello`, `newtrack`,
//! `insert`, `pads`, `clip`, `selectedtrack`, `transport`, `watch`, `stoptracks`, `deleteclip` and `deletetrack` the way the extension does, in its words (`extensions/bitwig-java`'s `Link.java`), on a made-up project:
//! the C# app's stand-in's, "Night Drive", with Drums, Kick, Bass and Master. It handles one request at a time,
//! whichever connection it came on, as the extension makes changes one at a time.
//!
//! This crate's tests have it; another crate's tests get it with the `fake-bitwig` feature:
//!
//! ```toml
//! [dev-dependencies]
//! mo-dawlink = { path = "../mo-dawlink", features = ["fake-bitwig"] }
//! ```
//!
//! Then `FakeBitwig::start()` starts one, `.bitwig()` is where the app finds it (for `send_sound` and the rest), and
//! `.world()` is its Bitwig, to change before a send or look at after one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mo_formats::paths::{file_name, stem};
use serde_json::{Map, Value, json};

use super::link::{ascii_json, take_message};
use super::{Bitwig, DRUM_MACHINE_NAME, DeviceId, Hello, Metre, PLAY_START_NEEDS, PORT, WITH_SONG_NEEDS};

/// The extension's words when "Let the app make changes" is off.
pub const CHANGES_OFF: &str = "Changes are turned off. To let the app change things, turn on \"Let the app make \
                               changes\" in Bitwig: Settings > Controllers > DAWmate.";

/// The sections the stand-in's watch feed gives (extension 3.24, the Groove from 3.27), as a Bitwig with every part of the API does.
const WATCH_SECTIONS: [&str; 8] =
    ["project", "tracks", "selected", "transport", "markers", "notes", "levels", "groove"];

/// How long the app waits for the stand-in: it answers at once, unless a test makes it wait.
const WAIT: Duration = Duration::from_secs(2);

/// The tracks and the devices on each that the extension can reach.
const MAX_TRACKS: usize = 128;
const MAX_DEVICES: usize = 16;

/// The stand-in, listening until it's dropped.
pub struct FakeBitwig {
    port: u16,
    world: Arc<Mutex<World>>,
    stop: Arc<AtomicBool>,
    connections: Arc<Mutex<Vec<TcpStream>>>,
    /// The connections that asked to `watch` (extension 3.24), which [`FakeBitwig::send_watch`] sends to.
    watching: Arc<Mutex<Vec<TcpStream>>>,
    accepting: Option<JoinHandle<()>>,
}

impl FakeBitwig {
    /// Starts one with the usual project ([`World::default`]).
    pub fn start() -> io::Result<FakeBitwig> {
        FakeBitwig::with(World::default())
    }

    /// Starts one with this Bitwig.
    pub fn with(world: World) -> io::Result<FakeBitwig> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        // So the loop that takes connections sees when to stop.
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let world = Arc::new(Mutex::new(world));
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(Mutex::new(Vec::new()));
        let watching = Arc::new(Mutex::new(Vec::new()));
        let accepting = {
            let (world, stop, connections, watching) =
                (Arc::clone(&world), Arc::clone(&stop), Arc::clone(&connections), Arc::clone(&watching));
            thread::Builder::new()
                .name("fake Bitwig".into())
                .spawn(move || accept(&listener, &world, &stop, &connections, &watching))?
        };
        Ok(FakeBitwig { port, world, stop, connections, watching, accepting: Some(accepting) })
    }

    /// Sends every connection watching (extension 3.24) a `watch` event with these sections, as the link does when
    /// they change in Bitwig. It sends no keep-alive of its own (the link sends an empty event every 5 s): a test
    /// that waits past [`super::watch::SILENT`] sends one with `json!({})`. Says how many it went to. (The stand-in sends it from the test's thread: a test that
    /// watches on a connection doesn't send requests on it meanwhile.)
    pub fn send_watch(&self, result: Value) -> usize {
        let lengths = lock(&self.world).lengths;
        let event = json!({ "event": "watch", "time": 0, "result": result });
        let mut watching = lock(&self.watching);
        watching.retain_mut(|stream| write_message(stream, &event, lengths).is_ok());
        watching.len()
    }

    /// How many connections are watching now.
    pub fn watchers(&self) -> usize {
        lock(&self.watching).len()
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The stand-in's Bitwig, to change before a request or look at after one. Requests wait while it's held, so
    /// let go of it (end the statement) before sending anything.
    pub fn world(&self) -> MutexGuard<'_, World> {
        lock(&self.world)
    }

    /// Where the app finds this stand-in, with short waits.
    pub fn bitwig(&self) -> Bitwig {
        Bitwig { port: self.port, connect_timeout: WAIT, timeout: WAIT, change_timeout: WAIT }
    }
}

impl Drop for FakeBitwig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
        for stream in lock(&self.connections).drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        lock(&self.watching).clear();
    }
}

/// The clip launcher slots on a track the link reaches, as its `SCENES`.
const CLIP_SLOTS: usize = 8;

/// What the stand-in does when the app connects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OnConnect {
    /// Greets it, as the link does.
    #[default]
    Greet,
    /// Says nothing: something else listening on the port.
    Nothing,
    /// Sends these bytes, and nothing after: something else again, a web server, say.
    Send(Vec<u8>),
    /// Closes the connection at once.
    HangUp,
}

/// The stand-in's Bitwig: the project it has open, what the link says when it greets, and what the app asked for.
#[derive(Clone, Debug)]
pub struct World {
    /// The greeting, but for `project`, `modified` and `changes`, which come from the fields below unless they're
    /// here (to greet with something else than is so). Set "link" to 1 or 2 to be an older script, take out "onlyIn"
    /// to be one that doesn't honour it, or add an "error" to greet as an extension part of which didn't start.
    pub hello: Map<String, Value>,
    /// The project open, by the name Bitwig shows.
    pub project: String,
    pub modified: bool,
    /// "Let the app make changes".
    pub changes: bool,
    /// The project listing, as the link sees it.
    pub tracks: Vec<FakeTrack>,
    /// The selected track's place in the listing.
    pub selected_track: Option<usize>,
    /// The selected device: its track's place in the listing, and its place in the track's chain.
    pub selected_device: Option<(usize, usize)>,
    /// What a new Drum Machine has on every pad: none, or (as a saved default Drum Machine can, Solomon's does) an
    /// empty Sampler, say.
    pub drum_pads: Vec<FakeDevice>,
    /// The device an audio file goes into when the app adds it to a track's chain: Bitwig's "Sampler".
    pub sample_device: String,
    /// The parameters a Sampler Bitwig makes in a device's place comes with (extension 3.25's `insert` at `replace`).
    pub new_sampler: Vec<FakeParam>,
    /// Parameters (by ID) Bitwig doesn't change when the link sets them.
    pub fixed_params: Vec<String>,
    /// Files (by the last part of their path) Bitwig quietly doesn't load.
    pub unloadable: Vec<String>,
    /// What the stand-in does when the app connects.
    pub on_connect: OnConnect,
    /// Whether each message goes with its 4-byte length in front, as Bitwig sends them; without, it's the JSON alone
    /// on a line, as the script once sent it.
    pub lengths: bool,
    /// Commands the stand-in never answers.
    pub silent: Vec<String>,
    /// Commands the stand-in closes the connection on, instead of answering.
    pub hang_up_on: Vec<String>,
    /// Commands answered only after a while, each once: the first request with the command waits that long.
    pub late: Vec<(String, Duration)>,
    /// Brings another project to the front part way through the next request with this command, as if someone
    /// brought their own to the front just after the change began: (command, the project).
    pub switch_during: Option<(String, String)>,
    /// The project [`World::switch_during`] brought to the front: the tracks shown stay the ones of the song before it,
    /// but the app's clips and tracks aren't in it.
    pub elsewhere: Option<String>,
    /// Whether a record job cut off by another project drops what it had changed, as an extension before 3.32 did
    /// (its answer then has no `putBackLater`).
    pub drops_put_back: bool,
    /// Whether this Bitwig doesn't tell the selected device's sample (`device` answers without `sample`).
    pub no_sample_names: bool,
    /// Whether Bitwig shows no sign of a sample going in when it has the name of the one before: `replaced` is null.
    pub quiet_same_name: bool,
    /// Whether the selection is gone by the time a swap would show (someone clicked another track): the file goes
    /// in, and the answer is `replaced` null with `moved`.
    pub moves_during_swap: bool,
    /// The sample of another Sampler the swap's answer shows instead of the new one's, as when another pad's Sampler
    /// was clicked while Bitwig swapped: the answer names this, and the selected device holds it from then on.
    pub shows_other_sample: Option<String>,
    /// Selects another device when a request with a command comes, as if someone clicked elsewhere in Bitwig while
    /// the change waited its turn.
    pub select_on: Option<SelectOn>,
    /// Brings this project to the front once the next kit's samples are on their pads, before they're named: the link
    /// stops there, with the samples in.
    pub switch_while_filling: Option<String>,
    /// Something else is clicked in Bitwig while the next kit goes in, and the link can't go back to its Drum Machine
    /// (extension 3.34).
    pub clicked_away: Option<ClickedAway>,
    /// Whether the link answers before Bitwig has named a device it added (its name "" in the answer).
    pub unnamed_devices: bool,
    /// Whether Bitwig is too slow to show a Drum Machine's pads to the link, which waits 5 seconds for them when it's
    /// given the Drum Machine's place: it then says the device isn't a Drum Machine, and puts nothing on it.
    pub slow_pads: bool,
    /// Messages sent once, before the next answer: events, or answers to requests long gone.
    pub before_answer: Vec<Value>,
    /// Every request the app sent, as it came (one that wasn't JSON as its text).
    pub requests: Vec<Value>,
    /// Whether Bitwig is playing: a launched clip starts it, `deleteclip` with `transport` stops it.
    pub playing: bool,
    /// The launched clips, as (track's place, slot).
    pub launched: Vec<(usize, usize)>,
    /// The audition clips the link noted (extension 3.19): track ID, slot, and the name the clip came in with.
    pub auditions: Vec<(String, usize, String)>,
    /// The audition tracks the link noted (extension 3.20): track ID, and the name the track came in with.
    pub audition_tracks: Vec<(String, String)>,
    /// The arranger's loop: whether it's on, where it starts and how long it is (beats), and where Play starts from.
    pub transport: FakeTransport,
    /// Where Bitwig started playing from (beats), each time a launched clip started it.
    pub started_at: Vec<f64>,
    /// The loop the link set for an audition clip that plays with a song's bars (extension 3.22), until that clip is
    /// taken out: what it found, what it set, and the clip (track ID, slot).
    pub song_loop: Option<FakeSongLoop>,
    /// Whether Bitwig doesn't show the loop back once the link has put it back: `deleteclip` then answers `loopBack`
    /// false, and the transport stays as the link set it.
    pub loop_stays: bool,
    /// Whether Bitwig doesn't move the play start when `playstart` asks: the link then says so, and it stays.
    pub play_start_stays: bool,
    /// The project's tempo in BPM and its time signature, as `transport` says them.
    pub tempo: f64,
    pub time_signature: String,
    /// The clips on the arranger's timeline that the link's `record` job put there (extension 3.9).
    pub arranger: Vec<FakeArrangerClip>,
    /// How the next `record` goes.
    pub recording: FakeRecording,
    /// Whether Bitwig doesn't show a clip gone once the link deletes it: `deleteclip` answers `deleted` false, the
    /// `record` job `launcherClipDeleted` false, and the clip stays in its slot.
    pub clips_stay: bool,
    /// The `record` job under way: one whose answer is still to come ([`World::late`]), which `recordabort` reaches.
    under_way: Option<UnderWay>,
    /// How many tracks have been made, for their IDs.
    made: usize,
}

/// A `record` job whose answer is still to come ([`World::under_way`]).
#[derive(Clone, Debug, PartialEq)]
struct UnderWay {
    /// Where its take is in [`World::arranger`].
    take: usize,
    /// The launcher clip it records from: the track's place in the listing, the slot and the file.
    track: usize,
    slot: usize,
    file: String,
    /// A bar's length in beats: what an aborted take keeps.
    bar: f64,
    /// Whether `recordabort` asked it to stop.
    abort_asked: bool,
}

/// A clip the link's `record` job recorded into the arranger ([`World::arranger`]).
#[derive(Clone, Debug, PartialEq)]
pub struct FakeArrangerClip {
    /// The track it's on, by the ID Bitwig keeps it under.
    pub track: String,
    /// Where it starts and how long it is, in beats.
    pub at: f64,
    pub length: f64,
    /// The file the launcher clip it was recorded from was made from.
    pub file: String,
    /// Whether the track was armed for it.
    pub armed: bool,
}

/// How the stand-in's `record` job goes ([`World::recording`]): as the link's does when all is well, unless one of
/// these says otherwise.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeRecording {
    /// Settings Bitwig doesn't take for the recording ("pre-roll"): the job answers `refused` with them, and records
    /// nothing.
    pub refuses: Vec<String>,
    /// Settings Bitwig doesn't show back afterwards ("master mute"): the answer's `restoreFailed`.
    pub not_back: Vec<String>,
    /// How the clip's playing ends when not at its end ("timedOut", "stoppedEarly"): the take is what played so far.
    pub ends: Option<String>,
    /// Whether the link never sees the clip's slot playing.
    pub unseen: bool,
    /// Whether the job's answer leaves out what it decided, as an extension that answers another way would: the app
    /// can't read it, though the job ran.
    pub garbled: bool,
}

/// The parts of Bitwig's transport an audition with a song's bars sets and puts back ([`World::transport`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FakeTransport {
    /// Whether the arranger's loop is on.
    pub looping: bool,
    /// Where the loop starts and how long it is, in beats.
    pub loop_start: f64,
    pub loop_length: f64,
    /// Where Play starts from, in beats.
    pub play_start: f64,
}

/// From this version a stop or take-out of an audition finds it in a project saved under another name since.
const NEW_NAME_FROM: &str = "3.34";

/// What the link keeps while an audition clip plays with a song's bars ([`World::song_loop`]).
#[derive(Clone, Debug, PartialEq)]
pub struct FakeSongLoop {
    /// The transport as the link found it, and as it set it.
    pub before: FakeTransport,
    pub set: FakeTransport,
    /// The audition clip the bars go round for, the newest launched with them: track ID and slot. None from the loop
    /// being set until the clip is launched.
    pub clip: Option<(String, usize)>,
}

impl Default for World {
    /// "Night Drive" open, changes allowed, extension 3.34 answering on Bitwig 6.1.5, and the C# stand-in's tracks:
    /// Drums (a group), Kick (audio, with EQ+), Bass (an instrument: Serum, then a Compressor, selected) and the
    /// Master (with a Peak Limiter). The arranger's loop is off, over the first 4 bars, and Play starts at the start.
    /// 120 BPM in 4/4, with nothing recorded into the arranger.
    fn default() -> World {
        let hello = json!({
            "link": 3, "product": "Bitwig Studio", "version": "6.1.5", "api": 23, "platform": "WINDOWS",
            "port": PORT, "engine": true, "onlyIn": true, "runtime": "java", "extension": "3.34", "loopback": true,
            "songLoop": true, "watch": WATCH_SECTIONS,
        });
        let mut serum = FakeDevice::new("Serum", "instrument");
        serum.preset = "Reese".into();
        serum.plugin = true;
        let tracks = vec![
            FakeTrack::new("Drums", "Group", Vec::new()),
            FakeTrack::new("Kick", "Audio", vec![FakeDevice::new("EQ+", "audio-effect")]),
            FakeTrack::new("Bass", "Instrument", vec![serum, FakeDevice::new("Compressor", "audio-effect")]),
            FakeTrack::new("Master", "Master", vec![FakeDevice::new("Peak Limiter", "audio-effect")]),
        ];
        let mut world = World {
            hello: match hello {
                Value::Object(map) => map,
                _ => Map::new(),
            },
            project: "Night Drive".into(),
            modified: false,
            changes: true,
            tracks,
            selected_track: Some(2),
            selected_device: Some((2, 0)),
            drum_pads: Vec::new(),
            sample_device: "Sampler".into(),
            new_sampler: Vec::new(),
            fixed_params: Vec::new(),
            unloadable: Vec::new(),
            on_connect: OnConnect::Greet,
            lengths: true,
            silent: Vec::new(),
            hang_up_on: Vec::new(),
            late: Vec::new(),
            switch_during: None,
            elsewhere: None,
            drops_put_back: false,
            select_on: None,
            no_sample_names: false,
            quiet_same_name: false,
            moves_during_swap: false,
            shows_other_sample: None,
            switch_while_filling: None,
            unnamed_devices: false,
            slow_pads: false,
            clicked_away: None,
            before_answer: Vec::new(),
            requests: Vec::new(),
            playing: false,
            launched: Vec::new(),
            auditions: Vec::new(),
            audition_tracks: Vec::new(),
            transport: FakeTransport { looping: false, loop_start: 0.0, loop_length: 16.0, play_start: 0.0 },
            started_at: Vec::new(),
            song_loop: None,
            loop_stays: false,
            play_start_stays: false,
            tempo: 120.0,
            time_signature: "4/4".into(),
            arranger: Vec::new(),
            recording: FakeRecording::default(),
            clips_stay: false,
            under_way: None,
            made: 0,
        };
        for track in &mut world.tracks {
            world.made += 1;
            track.id = format!("fake-track-{}", world.made);
        }
        world
    }
}

/// How the extension's errors about a part of Bitwig it couldn't use end from 3.30 (`Link.SELF_CHECK_SAYS` in the
/// Java, which this copies).
pub const SELF_CHECK_SAYS: &str = " The self-check Bitwig wrote as it started says why: the newest self-check file \
                                   in the app's data folder, under reports, then bitwig.";

/// A selection that moves when a request comes ([`World::select_on`]), before the request is answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOn {
    /// The request's command ("insert").
    pub command: String,
    /// How many requests with that command pass first.
    pub after: usize,
    /// The device selected from then on: its track's place in the listing, and its place in the chain.
    pub device: (usize, usize),
}

/// A track in the project listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeTrack {
    pub name: String,
    /// "Instrument", "Audio", "Group", "Effect" or "Master".
    pub kind: String,
    /// Its chain.
    pub devices: Vec<FakeDevice>,
    /// The ID Bitwig keeps it under.
    pub id: String,
    /// Its clip launcher slots, from the first: the file each clip was made from, "" for an empty slot.
    pub clips: Vec<String>,
}

impl FakeTrack {
    pub fn new(name: &str, kind: &str, devices: Vec<FakeDevice>) -> FakeTrack {
        FakeTrack { name: name.into(), kind: kind.into(), devices, id: String::new(), clips: Vec::new() }
    }
}

/// A device in a chain, or on a pad.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeDevice {
    pub name: String,
    pub preset: String,
    /// Bitwig's word for its type: "instrument", "audio-effect", "note-effect".
    pub kind: String,
    pub plugin: bool,
    /// A Sampler's sample: the path the app gave.
    pub sample: String,
    /// A Drum Machine's pads, by note; none for any other device.
    pub pads: Option<BTreeMap<u8, FakePad>>,
    /// Its parameters, as `device` shows them when it's selected.
    pub params: Vec<FakeParam>,
}

/// One of a device's parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeParam {
    pub id: String,
    pub name: String,
    /// From 0 to 1, in millionths (as the link sets it); none when Bitwig doesn't tell it.
    pub value: Option<u32>,
}

impl FakeParam {
    pub fn new(id: &str, name: &str, value: f64) -> FakeParam {
        FakeParam { id: id.into(), name: name.into(), value: Some((value.clamp(0.0, 1.0) * 1e6).round() as u32) }
    }
}

impl FakeDevice {
    pub fn new(name: &str, kind: &str) -> FakeDevice {
        FakeDevice { name: name.into(), kind: kind.into(), ..FakeDevice::default() }
    }

    /// A Sampler with this sample on it ("" for none).
    pub fn sampler(sample: &str) -> FakeDevice {
        FakeDevice { sample: sample.into(), ..FakeDevice::new("Sampler", "instrument") }
    }

    /// As the link describes a device it added.
    fn described(&self, index: usize) -> Value {
        json!({
            "index": index, "name": self.name, "preset": self.preset, "kind": self.kind, "plugin": self.plugin,
            "enabled": true,
        })
    }
}

/// When something else is clicked in Bitwig while a kit goes in ([`World::clicked_away`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickedAway {
    /// Before its samples are dropped: nothing goes on any pad.
    BeforeTheSamples,
    /// While they load: they go on, but the link can't look at the pads any more, nor name them.
    AfterTheSamples,
}

/// One of a Drum Machine's pads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakePad {
    pub name: String,
    /// Its chain: a sample dropped on the pad makes a Sampler, first.
    pub devices: Vec<FakeDevice>,
}

impl FakePad {
    /// What the link says is on a pad it leaves alone.
    fn contents(&self, note: u8) -> Value {
        let first = self.devices.first();
        json!({
            "note": note,
            "name": self.name,
            "devices": self.devices.len(),
            "first": first.map(|d| d.name.as_str()).unwrap_or_default(),
            "sample": first.map(|d| file_name(&d.sample)).unwrap_or_default(),
        })
    }

    /// Whether all the pad has is what a Drum Machine preset put there, as the link tells: a Sampler with no sample,
    /// the pad still named as it came (not after a sample), and nothing after it but effects. Such a pad is free.
    fn holds_only_an_empty_sampler(&self) -> bool {
        let Some((first, after)) = self.devices.split_first() else { return false };
        first.name == "Sampler"
            && first.sample.is_empty()
            && (self.name.is_empty() || self.name == first.name)
            && after.iter().all(|d| d.kind == "audio-effect" || d.kind == "audio_to_audio")
    }
}

impl World {
    /// The greeting the link sends: [`World::hello`], with what's open.
    pub fn greeting(&self) -> Value {
        let mut hello = self.hello.clone();
        // A link that couldn't start says only what it knew.
        if !hello.contains_key("error") {
            hello.entry("project").or_insert_with(|| self.project.clone().into());
            hello.entry("modified").or_insert(self.modified.into());
            hello.entry("changes").or_insert(self.changes.into());
        }
        Value::Object(hello)
    }

    /// The command of each request the app sent, in order ("" for one without).
    pub fn commands(&self) -> Vec<String> {
        self.requests.iter().map(|r| r.get("cmd").and_then(Value::as_str).unwrap_or_default().to_owned()).collect()
    }

    /// The track with this name.
    pub fn track(&self, name: &str) -> Option<&FakeTrack> {
        self.tracks.iter().find(|t| t.name == name)
    }

    /// The pads of the first Drum Machine on the track at `track` in the listing.
    pub fn pads(&self, track: usize) -> Option<&BTreeMap<u8, FakePad>> {
        self.tracks.get(track)?.devices.iter().find_map(|d| d.pads.as_ref())
    }

    /// Answers one request: its result, or the link's words for why not.
    fn answer(&mut self, request: &Value) -> Result<Value, String> {
        let Some(map) = request.as_object() else {
            // What JavaScript's request.cmd was: undefined, unless the request is something false.
            let truthy = match request {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
                Value::String(s) => !s.is_empty(),
                Value::Array(_) | Value::Object(_) => true,
            };
            return Err(format!("Unknown command: {}", if truthy { "undefined".into() } else { js(Some(request)) }));
        };
        let cmd = map.get("cmd");
        let changes = match cmd.and_then(Value::as_str) {
            Some("hello" | "selectedtrack" | "transport" | "recordabort" | "watch" | "device") => false,
            Some(
                "set" | "newtrack" | "insert" | "pads" | "clip" | "deleteclip" | "deletetrack" | "stoptracks"
                | "record" | "playstart",
            ) => true,
            _ => return Err(format!("Unknown command: {}", js(cmd))),
        };
        let renamed = self.under_its_new_name(map);
        let map = renamed.as_ref().unwrap_or(map);
        self.check_allowed(map, changes)?;
        if let Some(select) = self.select_on.as_mut()
            && cmd.and_then(Value::as_str) == Some(select.command.as_str())
        {
            if select.after > 0 {
                select.after -= 1;
            } else if let Some(select) = self.select_on.take() {
                self.selected_device = Some(select.device);
                self.selected_track = Some(select.device.0);
            }
        }
        match cmd.and_then(Value::as_str) {
            Some("hello") => match self.hello.get("error").and_then(Value::as_str) {
                Some(error) => Err(error.to_owned()),
                None => Ok(self.greeting()),
            },
            Some("newtrack") => self.new_track(map),
            Some("insert") => self.insert(map),
            Some("clip") => self.add_clip(map),
            Some("selectedtrack") => Ok(self.selected()),
            Some("device") => Ok(self.selected_device_now()),
            Some("set") => self.set_param(map),
            Some("watch") => match map.get("on") {
                None | Some(Value::Null | Value::Bool(true)) => {
                    Ok(json!({ "watching": true, "every": 50, "sections": WATCH_SECTIONS }))
                }
                Some(Value::Bool(false)) => Ok(json!({ "watching": false })),
                Some(_) => Err("on has to be true or false.".into()),
            },
            Some("transport") => Ok(json!({
                "playing": self.playing, "position": self.transport.play_start,
                "playStart": self.transport.play_start, "tempo": self.tempo, "timeSignature": self.time_signature,
            })),
            Some("record") => self.record(map),
            // As the link's `abortRecording` (3.9): not a change, so it goes with changes off and in any project.
            Some("recordabort") => {
                let running = self.under_way.is_some();
                if let Some(job) = &mut self.under_way {
                    job.abort_asked = true;
                }
                Ok(json!({ "running": running }))
            }
            Some("playstart") => self.mark_play_start(map),
            Some("deleteclip") => self.delete_clip(map),
            Some("deletetrack") => self.delete_track(map),
            Some("stoptracks") => self.stop_tracks(map),
            _ => self.fill_pads(map),
        }
    }

    /// As the link's `followNewName` (3.34): a stop or take-out of an audition's clip or track, kept to a project that
    /// was saved under another name since, kept to its new name instead: what it names is in the project open, under the
    /// name it came in with. None for any other request.
    fn under_its_new_name(&self, request: &Map<String, Value>) -> Option<Map<String, Value>> {
        let only = request.get("onlyIn").and_then(Value::as_str)?;
        let elsewhere = self.elsewhere.as_ref() == Some(&self.project);
        if only == self.project || elsewhere || !Hello::from_json(&self.greeting()).at_least(NEW_NAME_FROM) {
            return None;
        }
        let track = |id: &Value| self.tracks.iter().find(|t| id.as_str() == Some(t.id.as_str()));
        let audition_track =
            |id: &Value| track(id).is_some_and(|t| self.audition_tracks.contains(&(t.id.clone(), t.name.clone())));
        let here = match request.get("cmd").and_then(Value::as_str)? {
            "deleteclip" => {
                let slot = request.get("slot").and_then(Value::as_u64).and_then(|s| usize::try_from(s).ok())?;
                let (id, clip) = track(request.get("trackId")?).and_then(|t| Some((&t.id, t.clips.get(slot)?)))?;
                self.auditions.iter().any(|(t, s, name)| t == id && *s == slot && name == sample_name(clip))
            }
            "deletetrack" => audition_track(request.get("trackId")?),
            "stoptracks" => {
                let ids = request.get("trackIds").and_then(Value::as_array)?;
                !ids.is_empty() && ids.iter().all(audition_track)
            }
            _ => false,
        };
        here.then(|| {
            let mut request = request.clone();
            request.insert("onlyIn".into(), self.project.as_str().into());
            request
        })
    }

    /// Refuses a request that may not go ahead now: one kept to another project than the one open (`onlyIn`, which
    /// only a link that says it honours it does), or a change while changes are off.
    fn check_allowed(&self, request: &Map<String, Value>, changes: bool) -> Result<(), String> {
        let honours = self.hello.get("onlyIn").and_then(Value::as_bool) == Some(true);
        match request.get("onlyIn") {
            _ if !honours => {}
            None | Some(Value::Null) => {}
            Some(Value::String(only)) if *only == self.project => {}
            Some(Value::String(only)) => {
                return Err(format!(
                    "Bitwig has \"{}\" open, not \"{only}\", so the link stopped before changing anything there.",
                    self.project
                ));
            }
            Some(_) => return Err("onlyIn has to be a project's name.".into()),
        }
        if changes && !self.changes {
            return Err(CHANGES_OFF.into());
        }
        Ok(())
    }

    /// The link checks again before each step of a change after it waited for Bitwig: this is where a test's other
    /// project comes to the front.
    fn next_step(&mut self, cmd: &str, request: &Map<String, Value>) -> Result<(), String> {
        if self.switch_during.as_ref().is_some_and(|(c, _)| c == cmd)
            && let Some((_, project)) = self.switch_during.take()
        {
            self.elsewhere = Some(project.clone());
            self.project = project;
        }
        self.check_allowed(request, true)
    }

    fn new_track(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let name = match request.get("name") {
            None | Some(Value::Null) => "",
            Some(Value::String(name)) => name.as_str(),
            Some(_) => return Err("A track's name is text.".into()),
        };
        if let Some(colour) = request.get("color").filter(|c| !c.is_null())
            && !colour.as_str().is_some_and(is_colour)
        {
            return Err("A colour is written #rrggbb.".into());
        }
        // After the last main track: the effect tracks and the master move down one.
        let at = self.tracks.iter().position(|t| t.kind == "Effect" || t.kind == "Master").unwrap_or(self.tracks.len());
        let instruments = self.tracks.iter().filter(|t| t.kind == "Instrument").count();
        self.made += 1;
        let mut track = FakeTrack::new(&format!("Inst {}", instruments + 1), "Instrument", Vec::new());
        track.id = format!("fake-track-{}", self.made);
        self.tracks.insert(at, track);
        self.selected_track = self.selected_track.map(|t| if t >= at { t + 1 } else { t });
        self.selected_device = self.selected_device.map(|(t, d)| if t >= at { (t + 1, d) } else { (t, d) });
        self.modified = true;
        self.next_step("newtrack", request)?;
        let track = self.tracks.get_mut(at).ok_or("Bitwig didn't add the track.")?;
        if !name.is_empty() {
            track.name = name.to_owned();
        }
        let answer = json!({ "index": at, "name": track.name, "id": track.id });
        if request.get("audition").and_then(Value::as_bool) == Some(true) && !track.name.is_empty() {
            self.audition_tracks.push((track.id.clone(), track.name.clone()));
        }
        self.selected_track = Some(at);
        self.selected_device = None;
        Ok(answer)
    }

    /// The whole picture the link sends first when the app starts watching (extension 3.24).
    pub fn picture(&self) -> Value {
        let tracks: Vec<Value> = self
            .tracks
            .iter()
            .enumerate()
            .map(|(t, track)| {
                let devices: Vec<Value> = track
                    .devices
                    .iter()
                    .enumerate()
                    .map(|(d, device)| {
                        json!({ "index": d, "name": device.name, "preset": device.preset, "kind": device.kind,
                                "plugin": device.plugin, "enabled": true })
                    })
                    .collect();
                json!({ "index": t, "id": track.id, "name": track.name, "type": track.kind,
                        "group": track.kind == "Group", "color": "#808080", "active": true, "mute": false,
                        "solo": false, "devices": devices })
            })
            .collect();
        let selected = match self.selected_track.and_then(|t| self.tracks.get(t).map(|track| (t, track))) {
            Some((t, track)) => {
                let device = self
                    .selected_device
                    .filter(|(on, _)| *on == t)
                    .and_then(|(_, d)| track.devices.get(d).map(|device| (d, device)))
                    .map(|(d, device)| {
                        json!({ "index": d, "name": device.name, "preset": device.preset, "kind": device.kind,
                                "plugin": device.plugin, "enabled": true })
                    });
                json!({ "track": t, "id": track.id, "name": track.name, "device": device })
            }
            None => json!({ "track": null, "device": null }),
        };
        json!({
            "project": { "name": self.project, "modified": self.modified },
            "transport": { "playing": self.playing, "position": self.transport.play_start,
                           "playStart": self.transport.play_start, "tempo": self.tempo,
                           "timeSignature": self.time_signature },
            "tracks": tracks,
            "selected": selected,
            "markers": [],
            "levels": [],
            "groove": { "on": false, "shuffle": 0.5, "rate": "1/16" },
            "notes": [],
        })
    }

    /// The selected track, as the link's `selectedTrack` (extension 3.19).
    fn selected(&self) -> Value {
        match self.selected_track.and_then(|t| self.tracks.get(t).map(|track| (t, track))) {
            Some((t, track)) => json!({ "index": t, "id": track.id, "name": track.name, "type": track.kind }),
            None => json!({ "index": null }),
        }
    }

    /// A track by `trackId` when the request gives one (extension 3.9), else by its place (`track`).
    fn requested_track(&self, request: &Map<String, Value>) -> Result<usize, String> {
        match request.get("trackId") {
            None | Some(Value::Null) => self.check_track(request.get("track").unwrap_or(&Value::Null)),
            Some(Value::String(id)) if !id.is_empty() => self
                .tracks
                .iter()
                .position(|t| t.id == *id)
                .ok_or_else(|| format!("There's no track with ID {id} in the project listing.")),
            Some(_) => Err("A track's ID is text.".into()),
        }
    }

    /// Takes out an audition clip the link noted, while it keeps its name, as the link's `deleteClip` (3.19).
    /// A take-out's Stop (`transport`). The extension from 3.28 presses it only while Bitwig plays; an older one
    /// pressed it on a stopped Bitwig too, which moves the play start to the beginning (the review's BW-2).
    fn stop_transport(&mut self) {
        if self.playing {
            self.playing = false;
            return;
        }
        let guarded = self
            .hello
            .get("extension")
            .and_then(Value::as_str)
            .and_then(|v| v.split_once('.'))
            .and_then(|(major, minor)| Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?)))
            .is_some_and(|version| version >= (3, 28));
        if !guarded {
            self.transport.play_start = 0.0;
        }
    }

    fn delete_clip(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let id = match request.get("trackId") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => return Err("Say which track, by its ID.".into()),
        };
        let slot = index(request.get("slot"), CLIP_SLOTS).ok_or_else(|| {
            format!(
                "The app can reach the first {CLIP_SLOTS} clip slots on a track, not slot {}.",
                js(request.get("slot"))
            )
        })?;
        if request.get("transport").and_then(Value::as_bool) == Some(true) {
            self.stop_transport();
        }
        let noted = self.auditions.iter().position(|(t, s, _)| *t == id && *s == slot);
        let name = noted.and_then(|n| self.auditions.get(n)).map(|(_, _, name)| name.clone());
        if let Some(n) = noted {
            self.auditions.remove(n);
        }
        let at = self.tracks.iter().position(|t| t.id == id);
        if let Some(t) = at
            && request.get("stop").and_then(Value::as_bool) == Some(true)
        {
            self.launched.retain(|&(lt, _)| lt != t);
        }
        let now =
            at.and_then(|t| self.tracks.get(t)).and_then(|t| t.clips.get(slot)).map(|c| sample_name(c).to_owned());
        let deleted =
            !self.clips_stay && matches!((&name, &now), (Some(name), Some(now)) if !now.is_empty() && name == now);
        if deleted
            && let Some(t) = at
            && let Some(clip) = self.tracks.get_mut(t).and_then(|t| t.clips.get_mut(slot))
        {
            clip.clear();
            self.modified = true;
        }
        // A take-out stopped part way leaves the song's bars for the next try to put back.
        self.next_step("deleteclip", request)?;
        // Whether it's the app's clip still or yours by now, the song's bars it came with stop going round.
        Ok(match self.loop_back_for(|(t, s)| *t == id && *s == slot) {
            Some(back) => json!({ "deleted": deleted, "loopBack": back }),
            None => json!({ "deleted": deleted }),
        })
    }

    /// As the link's `loopBack` (3.22): when the clip the song's bars go round for is one of `which`, the arranger's
    /// loop and the play start go back as the link found them, each only while it's still as the link set it (one you
    /// moved meanwhile is yours). None when it isn't (the bars go round for the newest part only); else whether
    /// Bitwig shows them back ([`World::loop_stays`]).
    fn loop_back_for(&mut self, which: impl Fn(&(String, usize)) -> bool) -> Option<bool> {
        if !self.song_loop.as_ref()?.clip.as_ref().is_some_and(which) {
            return None;
        }
        if self.loop_stays {
            self.song_loop = None;
            return Some(false);
        }
        self.loop_back();
        Some(true)
    }

    /// Puts the arranger's loop and the play start back as the link found them ([`World::song_loop`]), each only
    /// while it's still as the link set it, and lets go of what it found.
    fn loop_back(&mut self) {
        let Some(FakeSongLoop { before, set, .. }) = self.song_loop.take() else { return };
        let now = &mut self.transport;
        if now.looping == set.looping {
            now.looping = before.looping;
        }
        if now.loop_start == set.loop_start {
            now.loop_start = before.loop_start;
        }
        if now.loop_length == set.loop_length {
            now.loop_length = before.loop_length;
        }
        if now.play_start == set.play_start {
            now.play_start = before.play_start;
        }
    }

    /// Stops and takes out an audition track the link noted, while it keeps its name, as the link's `deleteTrack`
    /// (3.20): the tracks after it move up one.
    fn delete_track(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let id = match request.get("trackId") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => return Err("Say which track, by its ID.".into()),
        };
        let noted = self.audition_tracks.iter().position(|(t, _)| *t == id).map(|n| self.audition_tracks.remove(n).1);
        self.auditions.retain(|(t, _, _)| *t != id);
        let at = self.tracks.iter().position(|t| t.id == id);
        if let Some(t) = at {
            self.launched.retain(|&(lt, _)| lt != t);
        }
        if request.get("transport").and_then(Value::as_bool) == Some(true) {
            self.stop_transport();
        }
        self.loop_back_for(|(t, _)| *t == id);
        let deleted = match (at, &noted) {
            (Some(t), Some(name)) => self.tracks.get(t).is_some_and(|track| track.name == *name),
            _ => false,
        };
        if deleted && let Some(t) = at {
            self.tracks.remove(t);
            let after = |x: usize| {
                if x > t {
                    Some(x - 1)
                } else if x == t {
                    None
                } else {
                    Some(x)
                }
            };
            self.launched = self.launched.iter().filter_map(|&(lt, s)| after(lt).map(|lt| (lt, s))).collect();
            self.selected_track = self.selected_track.and_then(after);
            self.selected_device = self.selected_device.and_then(|(st, d)| after(st).map(|st| (st, d)));
            self.modified = true;
        }
        self.next_step("deletetrack", request)?;
        Ok(json!({ "deleted": deleted }))
    }

    /// Stops the launcher clips on the tracks given by ID, as the link's `stopTracks` (3.16; `transport` from 3.20).
    fn stop_tracks(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let Some(Value::Array(ids)) = request.get("trackIds") else {
            return Err("Say which tracks to stop, by their IDs.".into());
        };
        let mut stopped = Vec::new();
        for id in ids {
            let Some(id) = id.as_str() else { return Err("A track's ID is text.".into()) };
            if let Some(t) = self.tracks.iter().position(|track| track.id == id) {
                self.launched.retain(|&(lt, _)| lt != t);
                stopped.push(id.to_owned());
            }
        }
        if request.get("transport").and_then(Value::as_bool) == Some(true) {
            self.stop_transport();
        }
        Ok(json!({ "stopped": stopped }))
    }

    /// Moves where Play starts from, as the link's `playstart` (3.23; an older link doesn't know the command). While
    /// a part plays with its song's bars going round, the mark is where the play start goes back to when it stops.
    fn mark_play_start(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        if !Hello::from_json(&self.greeting()).at_least(PLAY_START_NEEDS) {
            return Err("Unknown command: playstart".into());
        }
        let at = match request.get("at").and_then(Value::as_f64) {
            Some(at) if at.is_finite() && at >= 0.0 => at,
            _ => return Err(format!("at is a number of beats, 0 or more, not {}.", js(request.get("at")))),
        };
        if self.play_start_stays {
            return Err(format!("Bitwig didn't move the play start to beat {}.", js(Some(&json!(at)))));
        }
        let was = self.transport.play_start;
        self.transport.play_start = at;
        if let Some(kept) = self.song_loop.as_mut() {
            kept.before.play_start = at;
        }
        Ok(json!({ "was": was, "playStart": at }))
    }

    /// A bar's length in beats, from the time signature, as the link's `barLength`.
    fn bar_beats(&self) -> Result<f64, String> {
        // Read as the app reads it, which is as the link does: one reading, so the two can't differ.
        Metre { tempo: None, time_signature: self.time_signature.clone() }.bar_beats().ok_or_else(|| {
            format!("The link can't tell a bar's length from Bitwig's time signature \"{}\".", self.time_signature)
        })
    }

    /// Records a launcher clip into the arranger, as the link's `record` job (3.9) answers once it's through: what
    /// it refuses before it begins (in the link's words), then the take on the track's timeline, the launcher clip
    /// taken out when asked, and what it says it saw. The stand-in doesn't play: the take is there at once, and the
    /// settings the job changes meanwhile (the master's mute, the play start, the transport's switches) are as they
    /// were again, unless [`World::recording`] says some aren't. A test that has its answer come late
    /// ([`World::late`]) has the job under way until then, for `recordabort` to stop ([`World::end_recording`]).
    fn record(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let id = match request.get("trackId") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => return Err("Say which track to record by its ID (trackId).".into()),
        };
        let slot = index(request.get("slot"), CLIP_SLOTS).ok_or_else(|| {
            format!(
                "The app can reach the first {CLIP_SLOTS} clip slots on a track, not slot {}.",
                js(request.get("slot"))
            )
        })?;
        let beats = |field: &str, length: bool| match request.get(field).and_then(Value::as_f64) {
            Some(b) if b.is_finite() && (b > 0.0 || (!length && b == 0.0)) => Ok(b),
            _ => Err(format!(
                "{field} is a number of beats, {}, not {}.",
                if length { "more than 0" } else { "0 or more" },
                js(request.get(field))
            )),
        };
        let (at, length) = (beats("at", false)?, beats("length", true)?);
        let on = |field: &str, otherwise: bool| request.get(field).and_then(Value::as_bool).unwrap_or(otherwise);
        let bar = self.bar_beats()?;
        let whole = |beats: f64| (beats / bar - (beats / bar).round()).abs() < 1e-6;
        if !whole(at) || !whole(length) {
            return Err(format!(
                "at, length and replayFrom have to be whole bars: {bar} beats each in {}.",
                self.time_signature
            ));
        }
        let t = self
            .tracks
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| format!("There's no track with ID {id} in the project listing."))?;
        let track = self.tracks.get(t).ok_or("Bitwig didn't add the track.")?;
        let name = track.name.clone();
        let file = match track.clips.get(slot) {
            Some(file) if !file.is_empty() => file.clone(),
            _ => return Err(format!("Slot {slot} on that track has no clip to record.")),
        };
        if self.playing {
            return Err("Bitwig is playing. Stop it, then ask again.".into());
        }
        if let Some(busy) = self.launched.first().and_then(|&(lt, _)| self.tracks.get(lt)) {
            return Err(format!(
                "A launcher clip on \"{}\" is playing, recording or about to. Stop it, then ask again.",
                busy.name
            ));
        }
        let (arm, replay) = (on("arm", false), on("replay", true));
        let mut answer = json!({
            "trackId": id, "track": name, "slot": slot, "at": at, "length": length, "bar": bar, "record": true,
            "arm": arm, "tempo": { "project": self.tempo, "used": self.tempo }, "refused": self.recording.refuses,
            "played": null, "launcherClipDeleted": null, "replay": null,
        });
        let mut say = |key: &str, value: Value| {
            if let Some(map) = answer.as_object_mut() {
                map.insert(key.to_owned(), value);
            }
        };
        // A setting Bitwig doesn't take: everything goes back, and nothing is recorded.
        if !self.recording.refuses.is_empty() {
            say("decided", "refused".into());
            say("after", json!({ "checked": true, "recordOff": true, "playing": false, "restoreFailed": [] }));
            return Ok(answer);
        }
        // Another project comes to the front as it records: the job touches nothing more, and doesn't say what
        // Bitwig shows (that's the other project's now).
        if self.switch_during.as_ref().is_some_and(|(cmd, _)| cmd == "record")
            && let Some((_, project)) = self.switch_during.take()
        {
            self.elsewhere = Some(project.clone());
            self.project = project;
            say("decided", "abandoned".into());
            say("after", json!({ "checked": false, "restoreFailed": null }));
            if !self.drops_put_back {
                say("putBackLater", true.into());
            }
            return Ok(answer);
        }
        // The take: all of it, or what played before the clip's playing ended early (a bar less).
        let ended = self.recording.ends.clone().unwrap_or_else(|| "done".to_owned());
        let taken = if self.recording.ends.is_some() { (length - bar).max(bar) } else { length };
        self.under_way =
            Some(UnderWay { take: self.arranger.len(), track: t, slot, file: file.clone(), bar, abort_asked: false });
        self.arranger.push(FakeArrangerClip { track: id, at, length: taken, file, armed: arm });
        self.modified = true;
        // Asked to take the launcher clip out: whether Bitwig showed it gone; not asked, the link says nothing.
        let deleted = on("deleteLauncherClip", false).then_some(!self.clips_stay);
        if deleted == Some(true)
            && let Some(clip) = self.tracks.get_mut(t).and_then(|t| t.clips.get_mut(slot))
        {
            clip.clear();
        }
        say("decided", if replay { "recorded" } else { "notChecked" }.into());
        say("played", json!({ "from": at, "started": true, "ended": ended, "positionFrom": "bitwig", "heard": 4 }));
        say("seen", json!({ "clipPlayed": !self.recording.unseen, "slotRecording": true }));
        say("launcherClipDeleted", deleted.map_or(Value::Null, Value::Bool));
        say(
            "after",
            json!({
                "checked": true, "recordOff": true, "playing": false, "playStart": self.transport.play_start,
                "restoreFailed": self.recording.not_back,
            }),
        );
        if self.recording.garbled
            && let Some(map) = answer.as_object_mut()
        {
            map.remove("decided");
        }
        Ok(answer)
    }

    /// Whether the `record` job under way has been asked to stop (`recordabort`).
    fn abort_asked(&self) -> bool {
        self.under_way.as_ref().is_some_and(|job| job.abort_asked)
    }

    /// Ends the `record` job under way as its answer (`message`) goes. One asked to stop meanwhile answers `aborted`,
    /// as the link's: what played so far is in the arranger (a bar), and the launcher clip is where it was (the job
    /// only takes it out after a whole take).
    fn end_recording(&mut self, message: &mut Value) {
        let Some(job) = self.under_way.take() else { return };
        if !job.abort_asked {
            return;
        }
        if let Some(take) = self.arranger.get_mut(job.take) {
            take.length = take.length.min(job.bar);
        }
        if let Some(clip) = self.tracks.get_mut(job.track).and_then(|t| t.clips.get_mut(job.slot)) {
            *clip = job.file;
        }
        let Some(result) = message.get_mut("result").and_then(Value::as_object_mut) else { return };
        result.insert("decided".into(), "aborted".into());
        result.insert("launcherClipDeleted".into(), Value::Null);
        if let Some(played) = result.get_mut("played").and_then(Value::as_object_mut) {
            played.insert("ended".into(), "aborted".into());
        }
    }

    /// A file in a track's first empty clip launcher slot (of the first 8 the link reaches), as the link's `addClip`.
    fn add_clip(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let at = self.requested_track(request)?;
        let path = given(request.get("path"), "file")?.to_owned();
        let song_loop = self.asked_loop(request)?;
        let file = file_name(&path);
        let midi = file
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("mid") || ext.eq_ignore_ascii_case("midi"));
        let loads = self.loads(&path) || (midi && !self.unloadable.iter().any(|u| u == file));
        let track = self.tracks.get_mut(at).ok_or("Bitwig didn't add the track.")?;
        let slot = track.clips.iter().position(String::is_empty).unwrap_or(track.clips.len());
        if slot >= CLIP_SLOTS {
            return Err(format!("The track's first {CLIP_SLOTS} clip slots are full."));
        }
        let id = track.id.clone();
        // With a song's bars: Bitwig stops, and the loop and the play start are set before the clip goes in. A clip
        // Bitwig doesn't make leaves them as they were found (and Bitwig stopped).
        if song_loop.is_some() {
            if id.is_empty() {
                return Err("Bitwig hasn't said that track's ID, so the link couldn't take the part out again.".into());
            }
            self.playing = false;
        }
        if !loads {
            return Err(format!("Bitwig didn't make a clip from {path}."));
        }
        if let Some((start, length)) = song_loop {
            let set = FakeTransport { looping: true, loop_start: start, loop_length: length, play_start: start };
            // Bars still kept are those of a part the app never took out: what goes back in the end is what was found
            // before it, less whatever was changed since the link set it (that's yours now, and is what's found).
            let now = self.transport;
            let before = self.song_loop.as_ref().map_or(now, |kept| {
                let (was, set) = (kept.before, kept.set);
                FakeTransport {
                    looping: if now.looping == set.looping { was.looping } else { now.looping },
                    loop_start: if now.loop_start == set.loop_start { was.loop_start } else { now.loop_start },
                    loop_length: if now.loop_length == set.loop_length { was.loop_length } else { now.loop_length },
                    play_start: if now.play_start == set.play_start { was.play_start } else { now.play_start },
                }
            });
            self.transport = set;
            self.song_loop = Some(FakeSongLoop { before, set, clip: None });
        }
        let track = self.tracks.get_mut(at).ok_or("Bitwig didn't add the track.")?;
        if slot == track.clips.len() {
            track.clips.push(path);
        } else if let Some(empty) = track.clips.get_mut(slot) {
            *empty = path;
        }
        if let Err(stopped) = self.next_step("clip", request) {
            // Stopped part way: the loop goes back while its project is still in front (changes were turned off);
            // another project's transport isn't the link's to touch, so there it only lets go of what it found.
            if song_loop.is_some() && self.song_loop.as_ref().is_some_and(|kept| kept.clip.is_none()) {
                let elsewhere = request.get("onlyIn").and_then(Value::as_str).is_some_and(|only| only != self.project);
                if elsewhere {
                    self.song_loop = None;
                } else {
                    self.loop_back();
                }
            }
            return Err(stopped);
        }
        if request.get("audition").and_then(Value::as_bool) == Some(true) && !id.is_empty() {
            let name = self.tracks.get(at).and_then(|t| t.clips.get(slot)).map(|c| sample_name(c).to_owned());
            self.auditions.push((id.clone(), slot, name.unwrap_or_default()));
        }
        if song_loop.is_some()
            && let Some(kept) = self.song_loop.as_mut()
        {
            kept.clip = Some((id, slot));
        }
        if request.get("launch").and_then(Value::as_bool) == Some(true) {
            self.launched.push((at, slot));
            // A launched clip starts Bitwig from where Play starts, when it isn't playing already.
            if !self.playing {
                self.started_at.push(self.transport.play_start);
            }
            self.playing = true;
            return Ok(match song_loop {
                Some(_) => json!({ "slot": slot, "launched": true, "looping": true }),
                None => json!({ "slot": slot, "launched": true }),
            });
        }
        Ok(json!({ "slot": slot }))
    }

    /// The song's bars a `clip` asks Bitwig to loop (`loop`: `start` and `length` in beats), as the link reads them
    /// from extension 3.22: only with a clip the app plays and takes out again. An older link doesn't know the field
    /// and plays the clip as it always did.
    fn asked_loop(&self, request: &Map<String, Value>) -> Result<Option<(f64, f64)>, String> {
        let asked = match request.get("loop") {
            None | Some(Value::Null) => return Ok(None),
            Some(asked) => asked,
        };
        if !Hello::from_json(&self.greeting()).at_least(WITH_SONG_NEEDS) {
            return Ok(None);
        }
        let on = |field: &str| request.get(field).and_then(Value::as_bool) == Some(true);
        if !on("launch") || !on("audition") {
            return Err(
                "Only a part the app plays and takes out again (launch and audition) can loop the song's bars.".into(),
            );
        }
        let beats = |field: &str| asked.get(field).and_then(Value::as_f64).filter(|b| b.is_finite());
        let bars = match (beats("start"), beats("length")) {
            (Some(start), Some(length)) if start >= 0.0 && length > 0.0 => (start, length),
            _ => {
                return Err(format!(
                    "The bars to loop are a start (0 or more) and a length (more than 0) in beats, not {}.",
                    js(Some(asked))
                ));
            }
        };
        // As the greeting says (`songLoop`): a Bitwig that didn't let the link reach its loop refuses the bars.
        if self.greeting().get("songLoop").and_then(Value::as_bool) == Some(false) {
            return Err(format!("This Bitwig didn't let the link set the arranger's loop.{SELF_CHECK_SAYS}"));
        }
        Ok(Some(bars))
    }

    /// The selected device with its parameters, as the link's `device`.
    fn selected_device_now(&self) -> Value {
        let track = self.selected_track.and_then(|t| self.tracks.get(t));
        let device = self.selected_device.and_then(|(t, d)| Some((d, self.tracks.get(t)?.devices.get(d)?)));
        match device {
            Some((index, device)) => json!({
                "track": track.map(|t| t.name.as_str()).unwrap_or_default(),
                "device": device.described(index),
                "trackId": track.map(|t| t.id.as_str()).unwrap_or_default(),
                "position": index,
                "sample": if self.no_sample_names { Value::Null } else { file_name(&device.sample).into() },
                "params": device.params.iter().map(|p| json!({
                    "id": p.id, "name": p.name, "value": p.value.map(|v| f64::from(v) / 1e6), "display": "",
                })).collect::<Vec<_>>(),
                "drumPads": device.pads.is_some(),
            }),
            None => json!({
                "track": track.map(|t| t.name.as_str()).unwrap_or_default(), "device": null, "params": [],
                "drumPads": false,
            }),
        }
    }

    /// Sets one of the selected device's parameters, as the link's `set`.
    fn set_param(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let id = request.get("param").and_then(Value::as_str).unwrap_or_default().to_owned();
        let value = request.get("value").and_then(Value::as_f64).filter(|v| (0.0..=1.0).contains(v));
        let fixed = self.fixed_params.contains(&id);
        let (t, d) = self.selected_device.ok_or("No device is selected in Bitwig.")?;
        let track_id = self.tracks.get(t).map(|t| t.id.clone()).unwrap_or_default();
        let device =
            self.tracks.get_mut(t).and_then(|t| t.devices.get_mut(d)).ok_or("No device is selected in Bitwig.")?;
        if !expected(request, &track_id, d, device) {
            return Err("Another device is selected in Bitwig now than when this was asked for: this setting wasn't \
                        set. Select the device again and ask again."
                .into());
        }
        let param = device
            .params
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("The selected device has no parameter {}.", js(request.get("param"))))?;
        let value = value.ok_or("The value has to be a number from 0 to 1.")?;
        if !fixed {
            param.value = Some((value * 1e6).round() as u32);
        }
        Ok(json!({}))
    }

    fn insert(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let at = request.get("at").filter(|a| !a.is_null());
        let start = at.and_then(Value::as_str) == Some("start");
        if at.and_then(Value::as_str) == Some("replace") {
            return self.replace_selected(request);
        }
        if at.is_some() && !start && at.and_then(Value::as_str) != Some("end") {
            return Err("Insert at the \"start\" or the \"end\" of the chain.".into());
        }
        // By its place, or (extension 3.21) by its ID.
        let by_id = request.get("trackId").is_some_and(|t| !t.is_null());
        let given_track = match request.get("track").filter(|t| !t.is_null()) {
            _ if by_id => Some(self.requested_track(request)?),
            None if start => return Err("Say which track's chain to insert at the start of.".into()),
            None => None,
            Some(t) => Some(self.check_track(t)?),
        };
        let track = match given_track {
            Some(t) => t,
            None => self.selected_track.filter(|&t| t < self.tracks.len()).ok_or("No track is selected in Bitwig.")?,
        };
        let device = match request.get("kind").and_then(Value::as_str) {
            // The stand-in has no plugins.
            Some("vst3" | "clap") => given(request.get("plugin"), "plugin ID").map(|_| None)?,
            Some("vst2") if request.get("plugin").is_some_and(Value::is_number) => None,
            Some("vst2") => return Err("A VST2 plugin's ID is a number.".into()),
            Some("bitwig") => {
                let text = given(request.get("device"), "device ID")?;
                let id = DeviceId::parse(text).ok_or_else(|| {
                    format!("A Bitwig device's ID is a UUID, such as {}, not {text}.", DeviceId::SAMPLER)
                })?;
                self.bitwig_device(id)
            }
            Some("file") => {
                let path = given(request.get("path"), "file")?;
                if self.loads_preset(path) {
                    // A preset loads as the device it was saved from; the stand-in calls it "Polymer".
                    Some(FakeDevice {
                        preset: sample_name(path).to_owned(),
                        ..FakeDevice::new("Polymer", "instrument")
                    })
                } else {
                    self.loads(path).then(|| FakeDevice {
                        name: self.sample_device.clone(),
                        preset: sample_name(path).to_owned(),
                        ..FakeDevice::sampler(path)
                    })
                }
            }
            _ => {
                let kind = js(request.get("kind"));
                return Err(format!("Can't insert a \"{kind}\": use vst3, clap, vst2, bitwig or file."));
            }
        };
        // Bitwig quietly does nothing for what it can't use.
        let Some(device) = device else {
            return Ok(match given_track {
                Some(_) => json!({ "added": false, "index": null, "device": null }),
                None => json!({}),
            });
        };
        let chain = &mut self.tracks.get_mut(track).ok_or("No track is selected in Bitwig.")?.devices;
        let index = if start { 0 } else { chain.len() };
        chain.insert(index, device.clone());
        self.modified = true;
        self.next_step("insert", request)?;
        Ok(match given_track {
            Some(_) => {
                let mut shown = device.described(index);
                if self.unnamed_devices {
                    shown["name"] = "".into();
                }
                json!({ "added": true, "index": index, "device": shown })
            }
            None => json!({}),
        })
    }

    /// A file in the selected device's place (extension 3.25): a sample makes a Sampler with [`World::new_sampler`]'s
    /// parameters instead of it; what Bitwig can't load leaves the device as it was. As extension 3.29 does, it
    /// refuses when the selected device isn't the one to `expect`, and answers whether the sample went in.
    fn replace_selected(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        if request.get("track").or(request.get("trackId")).is_some_and(|t| !t.is_null()) {
            return Err("Replace takes the selected device's place: give no track.".into());
        }
        if request.get("kind").and_then(Value::as_str) != Some("file") {
            return Err("The stand-in only puts files in a device's place.".into());
        }
        let path = given(request.get("path"), "file")?.to_owned();
        let (t, d) = self.selected_device.ok_or("No device is selected in Bitwig.")?;
        let loads = self.loads(&path) && !self.loads_preset(&path);
        let sampler = FakeDevice {
            name: self.sample_device.clone(),
            preset: sample_name(&path).to_owned(),
            params: self.new_sampler.clone(),
            ..FakeDevice::sampler(&path)
        };
        let track_id = self.tracks.get(t).map(|t| t.id.clone()).unwrap_or_default();
        let device =
            self.tracks.get_mut(t).and_then(|t| t.devices.get_mut(d)).ok_or("No device is selected in Bitwig.")?;
        if !expected(request, &track_id, d, device) {
            return Err(
                "Another device is selected in Bitwig now than when this was asked for: nothing was replaced. \
                        Select the device again and ask again."
                    .into(),
            );
        }
        if !loads {
            return Ok(json!({ "replaced": false }));
        }
        // A sample of the name that was there: its name can't show the swap.
        let again = file_name(&device.sample).eq_ignore_ascii_case(file_name(&path));
        *device = sampler;
        if let Some(other) = &self.shows_other_sample {
            device.sample = other.clone();
        }
        let shown = device.described(d);
        let fresh: Vec<String> = device.params.iter().map(|p| p.id.clone()).collect();
        self.modified = true;
        // The link waits to see the swap, and checks the project again as it does.
        self.next_step("insert", request)?;
        if again && self.quiet_same_name {
            return Ok(json!({ "replaced": null }));
        }
        if self.moves_during_swap {
            return Ok(json!({ "replaced": null, "moved": true }));
        }
        let sample = self.shows_other_sample.clone().unwrap_or_else(|| file_name(&path).to_owned());
        Ok(json!({
            "replaced": true, "device": shown, "trackId": track_id, "position": d, "sample": sample,
            "fresh": fresh,
        }))
    }

    fn fill_pads(&mut self, request: &Map<String, Value>) -> Result<Value, String> {
        let list = request.get("pads").and_then(Value::as_array).filter(|l| !l.is_empty()).ok_or("No pads given.")?;
        let mut pads: Vec<(u8, &str, &str)> = Vec::new();
        let mut notes = BTreeSet::new();
        for item in list {
            let note = item
                .as_object()
                .and_then(|pad| index(pad.get("note"), 128))
                .and_then(|n| u8::try_from(n).ok())
                .ok_or("A pad's note is a MIDI note from 0 to 127.")?;
            if !notes.insert(note) {
                return Err(format!("Two samples for note {note}."));
            }
            let path = given(item.get("path"), "sample")?;
            let name = match item.get("name") {
                None | Some(Value::Null) => "",
                Some(Value::String(name)) => name.as_str(),
                Some(_) => return Err("A pad's name is text.".into()),
            };
            pads.push((note, path, name));
        }
        let by_id = request.get("trackId").is_some_and(|t| !t.is_null());
        let (track, device) = match request.get("track").filter(|t| !t.is_null()).or(by_id.then_some(&Value::Null)) {
            Some(t) => {
                // By its place, or (extension 3.21) by its ID.
                let track = if by_id { self.requested_track(request)? } else { self.check_track(t)? };
                let d = request.get("device").filter(|d| !d.is_null()).cloned().unwrap_or(json!(0));
                let device = index(Some(&d), MAX_DEVICES)
                    .filter(|&d| self.device(track, d).is_some())
                    .ok_or_else(|| format!("Track {track} has no device {}.", js(Some(&d))))?;
                self.selected_track = Some(track);
                self.selected_device = Some((track, device));
                self.next_step("pads", request)?;
                if self.slow_pads || !self.device(track, device).is_some_and(|d| d.pads.is_some()) {
                    return Err(format!("Device {device} on track {track} isn't a Drum Machine."));
                }
                (track, device)
            }
            None => {
                let Some((track, device)) = self.selected_device.filter(|&(t, d)| self.device(t, d).is_some()) else {
                    return Err("No device is selected in Bitwig. Select a Drum Machine and send the kit again.".into());
                };
                self.next_step("pads", request)?;
                if !self.device(track, device).is_some_and(|d| d.pads.is_some()) {
                    return Err("The selected device isn't a Drum Machine. Select one and send the kit again.".into());
                }
                (track, device)
            }
        };
        let clicked_away = self.clicked_away.take();
        if clicked_away == Some(ClickedAway::BeforeTheSamples) {
            return Err(super::send::OTHER_DEVICE.into());
        }
        let loads: Vec<bool> = pads.iter().map(|&(_, path, _)| self.loads(path)).collect();
        let (mut filled, mut replaced, mut skipped, mut failed, mut taken) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        {
            let machine = self.pads_of(track, device)?;
            for (&(note, path, _), loads) in pads.iter().zip(loads) {
                let pad = machine.entry(note).or_default();
                let free = pad.devices.is_empty();
                if !free && !pad.holds_only_an_empty_sampler() {
                    skipped.push(note);
                    taken.push(pad.contents(note));
                    continue;
                }
                // A file Bitwig can't load never shows on the pad: the link gives up waiting for it.
                if !loads {
                    failed.push(note);
                    continue;
                }
                if free {
                    // Bitwig names a pad after the sample dropped on it.
                    pad.name = sample_name(path).to_owned();
                    pad.devices.push(FakeDevice::sampler(path));
                } else {
                    replaced.push(note);
                    if let Some(first) = pad.devices.first_mut() {
                        *first = FakeDevice::sampler(path);
                    }
                }
                filled.push(note);
            }
            // Pads nothing went on stay as they were: empty.
            machine.retain(|_, pad| !pad.devices.is_empty());
        }
        self.modified = true;
        // The link waits for the pads to take their samples, and checks again before it names them.
        if let Some(project) = self.switch_while_filling.take() {
            self.project = project;
        }
        self.check_allowed(request, true)?;
        // The link sees another device's pads by now, or none: it can't tell how the samples went, and names no pad.
        if clicked_away == Some(ClickedAway::AfterTheSamples) {
            let mut unsure = [filled, failed].concat();
            unsure.sort_unstable();
            return Ok(
                json!({ "filled": [], "replaced": [], "skipped": skipped, "failed": [], "taken": taken, "unsure": unsure }),
            );
        }
        let machine = self.pads_of(track, device)?;
        for &(note, _, name) in &pads {
            if let Some(pad) = machine.get_mut(&note).filter(|_| !name.is_empty() && filled.contains(&note)) {
                pad.name = name.to_owned();
            }
        }
        Ok(json!({ "filled": filled, "replaced": replaced, "skipped": skipped, "failed": failed, "taken": taken }))
    }

    /// The pads of the Drum Machine at `device` on `track`.
    fn pads_of(&mut self, track: usize, device: usize) -> Result<&mut BTreeMap<u8, FakePad>, String> {
        self.tracks
            .get_mut(track)
            .and_then(|t| t.devices.get_mut(device))
            .and_then(|d| d.pads.as_mut())
            .ok_or_else(|| "The selected device isn't a Drum Machine. Select one and send the kit again.".to_owned())
    }

    /// One of Bitwig's own devices, by its ID: the stand-in knows the Drum Machine, the Sampler and Note Transpose.
    fn bitwig_device(&self, id: DeviceId) -> Option<FakeDevice> {
        match id {
            DeviceId::DRUM_MACHINE => {
                let pad = (!self.drum_pads.is_empty()).then(|| FakePad {
                    name: self.drum_pads.first().map(|d| d.name.clone()).unwrap_or_default(),
                    devices: self.drum_pads.clone(),
                });
                let pads = (0..=127u8).filter_map(|note| Some((note, pad.clone()?))).collect();
                Some(FakeDevice { pads: Some(pads), ..FakeDevice::new(DRUM_MACHINE_NAME, "instrument") })
            }
            DeviceId::SAMPLER => Some(FakeDevice::sampler("")),
            DeviceId::NOTE_TRANSPOSE => Some(FakeDevice::new("Note Transpose", "note-effect")),
            _ => None,
        }
    }

    /// Whether Bitwig loads this file as a sample: audio it can read, and not one a test said it doesn't.
    fn loads(&self, path: &str) -> bool {
        let file = file_name(path);
        let audio = file.rsplit_once('.').is_some_and(|(_, ext)| {
            ["wav", "aif", "aiff", "flac", "mp3", "ogg"].iter().any(|a| ext.eq_ignore_ascii_case(a))
        });
        audio && !self.unloadable.iter().any(|u| u == file)
    }

    /// Whether Bitwig loads this file as a preset: a `.bwpreset` a test didn't say it doesn't.
    fn loads_preset(&self, path: &str) -> bool {
        let file = file_name(path);
        let preset = file.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("bwpreset"));
        preset && !self.unloadable.iter().any(|u| u == file)
    }

    fn device(&self, track: usize, device: usize) -> Option<&FakeDevice> {
        self.tracks.get(track)?.devices.get(device)
    }

    fn check_track(&self, t: &Value) -> Result<usize, String> {
        index(Some(t), MAX_TRACKS)
            .filter(|&t| t < self.tracks.len())
            .ok_or_else(|| format!("There's no track {} in the project listing.", js(Some(t))))
    }
}

/// Takes the app's connections, each on a thread of its own, until the stand-in stops.
fn accept(
    listener: &TcpListener,
    world: &Arc<Mutex<World>>,
    stop: &AtomicBool,
    connections: &Mutex<Vec<TcpStream>>,
    watching: &Arc<Mutex<Vec<TcpStream>>>,
) {
    while !stop.load(Ordering::Relaxed) {
        let Ok((stream, _)) = listener.accept() else {
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        // On some systems a connection takes the listener's non-blocking.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        if let Ok(copy) = stream.try_clone() {
            lock(connections).push(copy);
        }
        let (world, watching) = (Arc::clone(world), Arc::clone(watching));
        let _ = thread::Builder::new()
            .name("fake Bitwig connection".into())
            .spawn(move || serve(stream, &world, &watching));
    }
}

/// What the stand-in does with one request.
enum Reply {
    /// The answer, after any messages a test asked to come first.
    Answer(Vec<Value>),
    Nothing,
    HangUp,
}

/// One connection: the greeting, then each request answered in turn, until the app or the stand-in closes it.
fn serve(mut stream: TcpStream, world: &Mutex<World>, watching: &Mutex<Vec<TcpStream>>) {
    let (on_connect, greeting, lengths) = {
        let w = lock(world);
        (w.on_connect.clone(), w.greeting(), w.lengths)
    };
    let greeted = match on_connect {
        OnConnect::Greet => write_message(&mut stream, &json!({ "event": "hello", "result": greeting }), lengths),
        OnConnect::Nothing => Ok(()),
        OnConnect::Send(bytes) => stream.write_all(&bytes),
        OnConnect::HangUp => {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
    };
    if greeted.is_err() {
        return;
    }
    let (mut pending, mut scanned) = (Vec::new(), 0);
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        pending.extend_from_slice(chunk.get(..n).unwrap_or_default());
        loop {
            // Read as the app reads Bitwig's messages.
            let body = match take_message(&mut pending, &mut scanned) {
                Ok(Some(body)) => body,
                Ok(None) => break,
                Err(_) => {
                    let _ = stream.shutdown(Shutdown::Both);
                    return;
                }
            };
            let (reply, wait, recording) = handle(&mut lock(world), &String::from_utf8_lossy(&body));
            match reply {
                Reply::Answer(mut messages) => {
                    match wait {
                        // A recording under way ends as soon as it's asked to stop, as the link's does.
                        Some(wait) if recording => {
                            let began = Instant::now();
                            while began.elapsed() < wait && !lock(world).abort_asked() {
                                thread::sleep(Duration::from_millis(5));
                            }
                        }
                        Some(wait) => thread::sleep(wait),
                        None => {}
                    }
                    if recording && let Some(answer) = messages.last_mut() {
                        lock(world).end_recording(answer);
                    }
                    // A watch that started (extension 3.24): the whole picture after the answer, and this connection
                    // joins those the test's events go to.
                    let watch = messages.last().and_then(|m| m.pointer("/result/watching")).and_then(Value::as_bool);
                    let watched = watch == Some(true);
                    if watched {
                        messages.push(json!({ "event": "watch", "time": 0, "result": lock(world).picture() }));
                    }
                    if messages.iter().any(|m| write_message(&mut stream, m, lengths).is_err()) {
                        return;
                    }
                    // As the link keeps one watch for each connection: asked again, or stopped, this connection's goes
                    // (by the app's end of it, which its copies share); a new one only once the whole picture is out,
                    // so the test's events come after it.
                    if watch.is_some() {
                        let me = stream.peer_addr().ok();
                        lock(watching).retain(|other| other.peer_addr().ok() != me);
                    }
                    if watched && let Ok(copy) = stream.try_clone() {
                        lock(watching).push(copy);
                    }
                }
                Reply::Nothing => {}
                Reply::HangUp => {
                    let _ = stream.shutdown(Shutdown::Both);
                    return;
                }
            }
        }
    }
}

/// Answers one request, as the link does, and says how long to wait first, and whether that wait is a `record` job
/// under way ([`World::end_recording`] ends it).
fn handle(world: &mut World, text: &str) -> (Reply, Option<Duration>, bool) {
    let Ok(request) = serde_json::from_str::<Value>(text) else {
        world.requests.push(Value::String(text.to_owned()));
        let start: String = text.chars().take(80).collect();
        let error = format!("The request isn't JSON: {start}");
        return (Reply::Answer(vec![json!({ "id": null, "ok": false, "error": error })]), None, false);
    };
    world.requests.push(request.clone());
    let cmd = request.get("cmd").and_then(Value::as_str).unwrap_or_default();
    if world.silent.iter().any(|c| c == cmd) {
        return (Reply::Nothing, None, false);
    }
    if world.hang_up_on.iter().any(|c| c == cmd) {
        return (Reply::HangUp, None, false);
    }
    let wait = world.late.iter().position(|(c, _)| c == cmd).map(|at| world.late.remove(at).1);
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let answer = match world.answer(&request) {
        Ok(result) => json!({ "id": id, "ok": true, "result": result }),
        Err(error) => json!({ "id": id, "ok": false, "error": error }),
    };
    // A recording is only under way while its answer is still to come.
    let recording = cmd == "record" && wait.is_some() && world.under_way.is_some();
    if cmd == "record" && !recording {
        world.under_way = None;
    }
    let mut messages = std::mem::take(&mut world.before_answer);
    messages.push(answer);
    (Reply::Answer(messages), wait, recording)
}

/// A message as the extension sends it: the JSON in plain ASCII and a newline, with the length in front (as Bitwig
/// puts it) unless the test said not to.
fn write_message(stream: &mut TcpStream, message: &Value, lengths: bool) -> io::Result<()> {
    let mut body = ascii_json(message).into_bytes();
    body.push(b'\n');
    let length = u32::try_from(body.len()).map_err(io::Error::other)?;
    let mut frame = Vec::with_capacity(4 + body.len());
    if lengths {
        frame.extend_from_slice(&length.to_be_bytes());
    }
    frame.extend_from_slice(&body);
    stream.write_all(&frame)
}

/// Whether the selected device is the one a request means (`expect`, extension 3.29), each part of it optional.
fn expected(request: &Map<String, Value>, track_id: &str, position: usize, device: &FakeDevice) -> bool {
    let Some(expect) = request.get("expect").filter(|e| !e.is_null()) else { return true };
    expect.get("trackId").is_none_or(|id| id.as_str() == Some(track_id))
        && expect.get("position").is_none_or(|p| p.as_u64() == Some(position as u64))
        && expect.get("name").is_none_or(|n| n.as_str() == Some(device.name.as_str()))
        && expect.get("sample").is_none_or(|s| s.as_str() == Some(file_name(&device.sample)))
}

/// The name Bitwig gives a sample dropped on a pad, or a Sampler it loads: the file's name without its ending, whichever
/// way the path's folders are written.
fn sample_name(path: &str) -> &str {
    stem(file_name(path))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A test that failed while holding the world leaves it as it was.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A text the link says it needs, not empty.
fn given<'a>(value: Option<&'a Value>, what: &str) -> Result<&'a str, String> {
    value.and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| format!("No {what} given."))
}

/// A place in a list of `count`: a whole number from 0, as the link reads one.
fn index(value: Option<&Value>, count: usize) -> Option<usize> {
    let f = value?.as_f64()?;
    (f >= 0.0 && f < count as f64 && f.fract() == 0.0).then_some(f as usize)
}

fn is_colour(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
}

/// A value as JavaScript's String() writes it, as the link's messages show what a request asked for.
fn js(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(Value::Array(items)) => {
            items.iter().map(|i| if i.is_null() { String::new() } else { js(Some(i)) }).collect::<Vec<_>>().join(",")
        }
    }
}
