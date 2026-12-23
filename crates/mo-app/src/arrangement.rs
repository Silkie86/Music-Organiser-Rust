//! The arrangement on top of a song's card: the project drawn as its DAW's arrangement shows it (spec section
//! 3, Songs). Track names down the left, bars along the top, and each clip in its place with its notes, its audio or
//! its automation curve inside. The whole song fits the width at first; the mouse wheel scrolls, Ctrl + wheel zooms
//! about the mouse, dragging moves around and a double-click fits it all in (again to go back). Ported from the C#
//! app's `ArrangementView`.
//!
//! [`View`] keeps where the view is and answers the mouse; [`View::frame`] works out what to draw, away from the window's
//! thread: the shapes, as a [`Scene`] the graphics card draws (or the processor, where there's no card: see
//! [`crate::shapes`]), and the words as labels for the window to lay on top, so they use the app's own fonts.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mo_formats::arrangement::{Arrangement, AudioPart, LaneKind, PreviewClip, PreviewLane};

use mo_library::samples::{SampleLocator, TreeRead, is_daw_content};
use mo_library::songs::thousands;

use crate::plugins::folder_fixes::drive_there;
use crate::shapes::{Colour, Scene};
use crate::themes::Look;

/// A project's arrangement views, and the audio files they play once those have been looked for: [`read`] gives the
/// views, and [`find_samples`] the files after, as looking for them can take much longer than reading the save (it may
/// read whole folder trees and the Sounds library).
#[derive(Clone, Debug, Default)]
pub struct Preview {
    /// Only made with each one's [`Measured`] ([`Preview::new`]), so the two always go together.
    views: Vec<Arc<Arrangement>>,
    /// Each view's [`Measured`], in the same order: worked out with the views, off the window's thread.
    measured: Vec<Arc<Measured>>,
    /// The audio files found on this computer, by the path the project saved: `None` while they're still to be looked
    /// for.
    pub found: Option<Arc<HashMap<String, PathBuf>>>,
}

impl Preview {
    /// The views read, each [`Measured`] here: a song can have millions of notes, so never on the window's thread.
    pub fn new(views: Vec<Arc<Arrangement>>, found: Option<Arc<HashMap<String, PathBuf>>>) -> Preview {
        let measured = views.iter().map(|a| Arc::new(Measured::of(a))).collect();
        Preview { views, measured, found }
    }

    /// The views read, in the order the project has them.
    pub fn views(&self) -> &[Arc<Arrangement>] {
        &self.views
    }

    /// The view at `index`, with its [`Measured`]: none past the last.
    pub fn view(&self, index: usize) -> Option<(&Arc<Arrangement>, &Arc<Measured>)> {
        Some((self.views.get(index)?, self.measured.get(index)?))
    }
}

/// What a [`View`] of an arrangement needs from going through all of it: how many beats it shows, how tall its lanes
/// are, each lane's lowest and highest note (so the same note sits at the same height in every clip) and the line
/// under the picture ([`summary`]). Worked out once, with the views ([`Preview::new`]), so picking a view on the
/// window's thread only copies it (review A-3).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measured {
    song_beats: f64,
    content_height: f64,
    keys: Arc<Vec<(u8, u8)>>,
    /// "140 BPM · 32 bars · 0:55 · 6 tracks · 18 clips · 412 notes".
    pub summary: String,
    /// "32 bars · 0:55 · 6 tracks", beside Play.
    pub brief: String,
}

impl Measured {
    pub fn of(arrangement: &Arrangement) -> Measured {
        // Never past the readers' longest song (mo_formats::arrangement::MOST_BEATS), so the bar numbers can count it.
        let length = arrangement.length();
        let song_beats = arrangement.signature.beats().max(length * 1.02);
        let content_height = arrangement.lanes.iter().map(lane_height).sum();
        let keys = arrangement
            .lanes
            .iter()
            .map(|l| {
                let mut keys = l.clips.iter().flat_map(|c| &c.notes).map(|n| n.key);
                let first = keys.next();
                first.map_or((60, 60), |k| keys.fold((k, k), |(lo, hi), k| (lo.min(k), hi.max(k))))
            })
            .collect();
        Measured {
            song_beats,
            content_height,
            keys: Arc::new(keys),
            summary: summary(arrangement),
            brief: brief(arrangement),
        }
    }
}

/// A step slower than this is written to the log, with how long it took.
const SLOW: Duration = Duration::from_secs(1);

/// An audio file's sound boiled down for drawing its waveform: the loudest a channel gets in each slice of the file.
/// Made by [`Peaks::new`] (or [`Peaks::of`], [`Peaks::read`]), which keeps a coarser copy as well, for drawing a long
/// file zoomed out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Peaks {
    /// How long the whole file is, in seconds (it may be longer than what was read: a damaged file's sound stops at
    /// the damage).
    file_seconds: f64,
    /// How many seconds each value covers.
    step: f64,
    /// The loudest (0 to 1) in each slice, from the file's start.
    values: Vec<f32>,
    /// The loudest of each [`COARSE`] values in turn ([`Peaks::loudest`]).
    coarse: Vec<f32>,
}

/// Each slice of a waveform: 5 ms, so even a clip zoomed far in looks smooth, and a minute is 12,000 numbers.
const PEAK_STEP: f64 = 0.005;

/// How many of a waveform's values each coarser one stands for (a third of a second), as the whole of each file is
/// read now: a pixel that stands for a long stretch of a file (an hour-long one, zoomed out) looks at one number for
/// each third of a second instead of 64, and at most 63 either side one by one.
const COARSE: usize = 64;

/// How much of a file [`Peaks::read`] holds at a time: half a minute (10 MB of a stereo 44.1 kHz file), however long
/// the file is.
const PART_SECONDS: f64 = 30.0;

/// What reads the waveforms ([`Peaks::read`]), for the store kept between runs (`peaks_store::PeakStore::open`): when
/// it changes, waveforms read before are read again. They were read from a file's first minute only, up to 15 Nov
/// (a beta F12 note: a long clip's waveform stopped part way along); up to 20 Nov a frame the decoder refused was
/// left out, so all after it came early and the clip's waveform was stretched (the whole-app review of 19 Nov, SN-18);
/// and up to 27 Nov an MP3 joined onto another ended where the first one did (the whole-app review of 26 Nov, AD-2).
pub const PEAKS_READER: &str = "mo-audio, the whole file, refused frames as silence, joined MP3s whole";

impl Peaks {
    /// The waveform of a file `file_seconds` long, `step` seconds to each of its `values`.
    pub fn new(file_seconds: f64, step: f64, values: Vec<f32>) -> Peaks {
        let coarse = values.chunks(COARSE).map(|c| c.iter().fold(0.0f32, |m, &v| m.max(v))).collect();
        Peaks { file_seconds, step, values, coarse }
    }

    /// Boils down a file's samples (`channels`, at `sample_rate` a second).
    pub fn of(sample_rate: u32, channels: &[Vec<f32>], file_seconds: f64) -> Peaks {
        let mut fold = Fold::new(sample_rate);
        fold.add(channels);
        fold.done(file_seconds)
    }

    /// Reads the whole of the sound file at `path` a part at a time ([`PART_SECONDS`]), so even an hour-long file
    /// never has more than a part of it in memory, and boils it down as [`Peaks::of`] does. None when it can't be read,
    /// or when `wanted` says, between parts, that it isn't wanted any more. Reads the disk, so never on the window's
    /// thread.
    pub fn read(path: &Path, wanted: &dyn Fn() -> bool) -> Option<Peaks> {
        let mut fold: Option<Fold> = None;
        let mut stopped = false;
        let file_seconds = mo_audio::read_parts(path, PART_SECONDS, &mut |sample_rate, channels| {
            fold.get_or_insert_with(|| Fold::new(sample_rate)).add(channels);
            stopped = !wanted();
            !stopped
        })
        .ok()?;
        if stopped {
            return None;
        }
        // A file with no sound in it is kept as one, so it isn't read again at each pick.
        Some(fold.map_or_else(|| Peaks::new(file_seconds, PEAK_STEP, Vec::new()), |f| f.done(file_seconds)))
    }

    /// The loudest from `from` to `to` seconds into the file, or none past what was read. Whole runs of [`COARSE`]
    /// values in the stretch are looked at by their coarser one, and only the values either side one by one: the same
    /// answer, as each coarser value is the loudest of its run.
    pub fn loudest(&self, from: f64, to: f64) -> Option<f32> {
        let (from, to) = (from.min(to), from.max(to));
        let first = (from / self.step).floor().max(0.0) as usize;
        let last = ((to / self.step).ceil() as usize).max(first.saturating_add(1)).min(self.values.len());
        if first >= last {
            return None;
        }
        let loudest = |values: &[f32]| values.iter().fold(0.0f32, |m, &v| m.max(v));
        let (runs_from, runs_to) = (first.div_ceil(COARSE), last / COARSE);
        Some(if runs_from < runs_to && runs_to <= self.coarse.len() {
            loudest(&self.values[first..runs_from * COARSE])
                .max(loudest(&self.coarse[runs_from..runs_to]))
                .max(loudest(&self.values[runs_to * COARSE..last]))
        } else {
            loudest(&self.values[first..last])
        })
    }
}

impl Peaks {
    /// The whole file as `count` bars side by side, each how loud its stretch is on the whole (the middle of its peaks,
    /// not the loudest one: a finished song touches full scale all the way through, and would be a plain block). Always
    /// as long as the file says it is: past what could be read (a damaged one), silence. None when it has no sound.
    pub fn bars(&self, count: usize) -> Vec<f32> {
        if self.values.is_empty() {
            return Vec::new();
        }
        let said = if self.step > 0.0 { (self.file_seconds / self.step).round() as usize } else { 0 };
        let whole = said.max(self.values.len());
        (0..count)
            .map(|i| {
                // A short file has several bars to a value.
                let from = i * whole / count;
                let to = ((i + 1) * whole / count).max(from + 1);
                let read = self.values.get(from..to.min(self.values.len())).unwrap_or(&[]);
                read.iter().sum::<f32>() / (to - from) as f32
            })
            .collect()
    }
}

/// A file's samples boiled down into [`Peaks`] as they come, a part at a time: a slice can start in one part and end in
/// the next, so it gives what [`Peaks::of`] gives for the whole file at once.
struct Fold {
    sample_rate: u32,
    /// Frames in a slice ([`PEAK_STEP`] at the file's rate).
    per: usize,
    /// How many frames of the slice being boiled down have come so far, and the loudest of them.
    filled: usize,
    loudest: f32,
    values: Vec<f32>,
}

impl Fold {
    fn new(sample_rate: u32) -> Fold {
        let per = ((f64::from(sample_rate) * PEAK_STEP).round() as usize).max(1);
        Fold { sample_rate, per, filled: 0, loudest: 0.0, values: Vec::new() }
    }

    /// The next part of the file, a channel each: as long as its longest channel (a shorter one adds nothing past its
    /// end).
    fn add(&mut self, channels: &[Vec<f32>]) {
        let frames = channels.iter().map(Vec::len).max().unwrap_or(0);
        let mut at = 0;
        while at < frames {
            let to = (at + self.per - self.filled).min(frames);
            self.loudest = channels
                .iter()
                .flat_map(|c| c.get(at..to.min(c.len())).unwrap_or(&[]))
                .fold(self.loudest, |m, v| m.max(v.abs()));
            self.filled += to - at;
            at = to;
            if self.filled == self.per {
                self.values.push(self.loudest.min(1.0));
                (self.filled, self.loudest) = (0, 0.0);
            }
        }
    }

    /// The waveform of all that came, the last slice as full as it got, for a file `file_seconds` long.
    fn done(mut self, file_seconds: f64) -> Peaks {
        if self.filled > 0 {
            self.values.push(self.loudest.min(1.0));
        }
        Peaks::new(file_seconds, self.per as f64 / f64::from(self.sample_rate.max(1)), self.values)
    }
}

/// Why the arrangement of the save at `project` couldn't be read (`e`, from reading its file), for the page: a save
/// that isn't there says whether its drive is plugged in, one the app may not open says so, anything else as the system
/// says it, without its error number. Told by the kind of error, which means the same on every system (the whole-app
/// review of 14 Nov, SG-7: by its number, a drive that isn't plugged in read as a save moved or deleted, and on a Mac
/// a disk that couldn't be read as one the app isn't allowed to open).
fn couldnt_read(project: &Path, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound if !drive_there(project) => {
            "Couldn't read the arrangement: the save's drive isn't plugged in.".to_owned()
        }
        std::io::ErrorKind::NotFound => {
            "Couldn't read the arrangement: the save isn't where it was. It may have been moved or deleted.".to_owned()
        }
        std::io::ErrorKind::PermissionDenied => {
            "Couldn't read the arrangement: the app isn't allowed to open the save.".to_owned()
        }
        _ => {
            let why = e.to_string();
            let plain = why.split(" (os error").next().unwrap_or(&why).trim_end_matches('.');
            format!("Couldn't read the arrangement: {plain}.")
        }
    }
}

/// Reads a project's arrangement views. Its audio files are looked for after, by [`find_samples`] (until then
/// `found` is `None`; it's empty at once when no clip plays one). Reads the disk, so never on the window's thread. An
/// error is the message to show instead.
pub fn read(project: &Path) -> Result<Preview, String> {
    let started = Instant::now();
    // A reader that trips on a damaged save (overflow checks stay on) says so here, as the library's scan does,
    // instead of ending the page's reader with the arrangement never shown.
    let views: Vec<Arc<Arrangement>> = mo_catch::catch(|| mo_formats::arrangement::read(project))
        .map_err(|_| "Couldn't read the arrangement: the save holds something the reader didn't expect.".to_owned())?
        .map_err(|e| {
            // What happened and what to do, in a line; the system's own words go to the log (the UX review of
            // 10 Nov, C6: "No such file or directory (os error 2)" was on the page).
            crate::log::warning("Arrangement", &format!("Couldn't read {}: {e}", project.display()));
            couldnt_read(project, &e)
        })?
        .into_iter()
        .map(Arc::new)
        .collect();
    let took = started.elapsed();
    if took >= SLOW {
        let name = mo_formats::paths::file_name(&project.to_string_lossy()).to_owned();
        crate::log::info("Arrangement", &format!("Read the arrangement of {name} in {}", seconds(took)));
    }
    let found = audio_parts(&views).next().is_none().then(Arc::default);
    Ok(Preview::new(views, found))
}

/// Every audio part the views play, in order, the same file as often as it's played.
fn audio_parts(views: &[Arc<Arrangement>]) -> impl Iterator<Item = &AudioPart> {
    views.iter().flat_map(|a| parts_of(a))
}

/// Every audio part one view plays, in order.
fn parts_of(a: &Arrangement) -> impl Iterator<Item = &AudioPart> {
    a.lanes.iter().flat_map(|l| &l.clips).flat_map(|c| &c.audio)
}

/// Looks for the audio files a project's views play the way the Samples tab does (rule 13: the project's folders
/// first, then the DAW's own, then the Sounds library, when `locator` has it), giving those found, by the path the
/// project saved. The DAW's own content ("%FLStudioFactoryData%…") counts as found even where it isn't at a path of its
/// own, as the Samples tab counts it. Gives `None`, stopping early, once `wanted` says they aren't wanted any more
/// (another song was picked); a file being looked for then is looked for to the end first. A search slower than a
/// second is written to the log, stopped or not, with the folder trees it read and how long each took. Reads the disk,
/// so never on the window's thread.
pub fn find_samples(
    views: &[Arc<Arrangement>],
    project: &Path,
    locator: &SampleLocator,
    wanted: impl Fn() -> bool,
) -> Option<HashMap<String, PathBuf>> {
    let started = Instant::now();
    let (trees_before, library_before) = (locator.trees_read(), locator.library_read());
    let project_path = project.to_string_lossy();
    let mut found = HashMap::new();
    let mut looked = HashSet::new();
    let mut stopped = false;
    for part in audio_parts(views) {
        if looked.contains(part.path.as_str()) {
            continue;
        }
        if !wanted() {
            stopped = true;
            break;
        }
        looked.insert(part.path.as_str());
        if let Some(f) = locator.locate(&part.path, &project_path) {
            found.insert(part.path.clone(), PathBuf::from(f));
        } else if is_daw_content(&part.path) {
            found.insert(part.path.clone(), PathBuf::from(&part.path));
        }
    }
    let took = started.elapsed();
    if took >= SLOW {
        let name = mo_formats::paths::file_name(&project_path).to_owned();
        let trees: Vec<TreeRead> = locator.tree_reads().into_iter().filter(|t| t.number >= trees_before).collect();
        // The library is read once for a locator: by this search if it hadn't been before.
        let library = locator.library_read().filter(|_| library_before.is_none());
        let search = Search { name: &name, looked: looked.len(), found: found.len(), took, stopped };
        crate::log::info("Arrangement", &search.line(&trees, library));
    }
    (!stopped).then_some(found)
}

/// How long the folder trees a search has read (and the Sounds library) are trusted: songs picked within a minute
/// share them, later ones look again, so a file put back is seen, as the library's own updates do.
const FOLDERS_FRESH: Duration = Duration::from_secs(60);

/// What songs' audio files are looked for with, one search after another: the folder trees read for one song are kept
/// for the next while they're fresh ([`FOLDERS_FRESH`]), so going through the songs of one folder, or of one DAW,
/// doesn't read the same folders (FL Studio's, say) for each.
pub struct SampleFinder {
    sounds_db: Option<PathBuf>,
    kept: Option<(Instant, Arc<SampleLocator>)>,
}

impl SampleFinder {
    /// Looks in the Sounds library at `sounds_db` last, when given.
    pub fn new(sounds_db: Option<PathBuf>) -> SampleFinder {
        SampleFinder { sounds_db, kept: None }
    }

    /// The locator for a search starting `now`: the last one while what it read is fresh, otherwise a new one.
    pub fn locator(&mut self, now: Instant) -> Arc<SampleLocator> {
        match &self.kept {
            Some((at, locator)) if now.saturating_duration_since(*at) < FOLDERS_FRESH => locator.clone(),
            _ => {
                let locator = Arc::new(crate::sound_library::locator(self.sounds_db.as_deref()));
                self.kept = Some((now, locator.clone()));
                locator
            }
        }
    }
}

/// A search for a project's audio files, for the log: the project's file name, how many files were looked for and
/// found, how long it took, and whether it stopped early (another song was picked).
struct Search<'a> {
    name: &'a str,
    looked: usize,
    found: usize,
    took: Duration,
    stopped: bool,
}

impl Search<'_> {
    /// The log's line about a slow search: "Looked for the 52 audio files of rainforest.flp in 41.2 s, 40 found: read
    /// K:\Projects (184,224 files and folders) in 30.1 s; the Sounds library in 6.0 s", or "Stopped looking for the
    /// audio files of rainforest.flp after 41.2 s (another song was picked), 12 looked for and 10 found: read …".
    fn line(&self, trees: &[TreeRead], library: Option<Duration>) -> String {
        let (name, took, found) = (self.name, seconds(self.took), thousands(self.found));
        let mut line = if self.stopped {
            let looked = thousands(self.looked);
            format!(
                "Stopped looking for the audio files of {name} after {took} (another song was picked), {looked} looked \
                 for and {found} found"
            )
        } else if self.looked == 1 {
            format!("Looked for the audio file of {name} in {took}, {found} found")
        } else {
            format!("Looked for the {} audio files of {name} in {took}, {found} found", thousands(self.looked))
        };
        let mut reads: Vec<String> = trees
            .iter()
            .map(|t| format!("{} ({} files and folders) in {}", t.folder, thousands(t.entries), seconds(t.took)))
            .collect();
        if let Some(took) = library {
            reads.push(format!("the Sounds library in {}", seconds(took)));
        }
        if !reads.is_empty() {
            line.push_str(": read ");
            line.push_str(&reads.join("; "));
        }
        line
    }
}

fn seconds(took: Duration) -> String {
    format!("{:.1} s", took.as_secs_f64())
}

/// What the page says under a view: the reader's notes, then how many of its audio clips' files aren't on this
/// computer, once they've been looked for (`found`).
pub fn notes(a: &Arrangement, found: Option<&HashMap<String, PathBuf>>) -> Vec<String> {
    let mut notes = a.notes.clone();
    let missing = found.map_or(0, |found| parts_of(a).filter(|p| !found.contains_key(&p.path)).count());
    if missing == 1 {
        notes.push("1 audio clip's file isn't on this computer, so it's drawn without its sound.".to_owned());
    } else if missing > 1 {
        notes.push(format!(
            "{missing} audio clips' files aren't on this computer, so they're drawn without their sound."
        ));
    }
    notes
}

/// "140 BPM · 32 bars · 0:55 · 6 tracks · 18 clips · 412 notes".
pub fn summary(a: &Arrangement) -> String {
    let mut parts = vec![format!("{} BPM", crate::songs::tempo_text(a.tempo)), brief(a)];
    parts.push(count(tracks(a).map(|l| l.clips.len()).sum::<usize>() as u64, "clip"));
    let notes = a.note_count();
    if notes > 0 {
        parts.push(count(notes as u64, "note"));
    }
    parts.join(" · ")
}

/// The part of it worth seeing at a glance: "8 bars · 0:14 · 3 tracks".
pub fn brief(a: &Arrangement) -> String {
    let mut parts = Vec::new();
    let length = a.length();
    if length > 0.0 {
        let bars = (a.bars() - 1e-6).ceil().max(0.0) as u64;
        parts.push(count(bars, "bar"));
        let seconds = a.seconds().round() as u64;
        parts.push(if seconds >= 3600 {
            format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
        } else {
            format!("{}:{:02}", seconds / 60, seconds % 60)
        });
    }
    parts.push(count(tracks(a).filter(|l| l.kind != LaneKind::Group).count() as u64, "track"));
    parts.join(" · ")
}

/// The lanes that are the song's tracks: a take that isn't playing (a Studio One layer) is drawn under its track, but
/// isn't a track or its clips.
fn tracks(a: &Arrangement) -> impl Iterator<Item = &PreviewLane> {
    a.lanes.iter().filter(|l| !l.layer)
}

/// What the switch under the picture calls a view: a project FL Studio saved shows as it is there, or as it would open
/// in Bitwig. The others keep their own names.
pub fn view_name(view: &str) -> &str {
    match view {
        mo_formats::fl::arrangement::PLAYLIST_VIEW => "In FL Studio",
        mo_formats::fl::arrangement::BITWIG_VIEW => "In Bitwig",
        other => other,
    }
}

/// "1 bar", "1,204 notes".
fn count(n: u64, what: &str) -> String {
    format!("{} {what}{}", thousands(usize::try_from(n).unwrap_or(usize::MAX)), if n == 1 { "" } else { "s" })
}

/// The colours the drawing uses, from the app's look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub surface: u32,
    pub raised: u32,
    pub stroke: u32,
    pub hover: u32,
    pub muted: u32,
    pub faint: u32,
    pub accent: u32,
    /// Markers and automation.
    pub warning: u32,
    /// Audio.
    pub ok: u32,
    /// A light theme: notes and curves are drawn darker than their clip, not lighter, so they stand out.
    pub light: bool,
}

impl Palette {
    pub fn from_look(look: &Look) -> Palette {
        let t = &look.theme;
        Palette {
            surface: t.surface,
            raised: t.surface_raised,
            stroke: t.stroke,
            hover: t.hover,
            muted: t.muted,
            faint: t.faint,
            accent: look.accent,
            // The same in every theme, as in the window's Theme.
            warning: 0xF2B33D,
            ok: 0x4ACB8B,
            light: t.light,
        }
    }
}

/// Where a label goes: the strip of track names, the timeline under the ruler, or the ruler. Each is clipped to its
/// own area; positions are from the view's top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    Header,
    Timeline,
    Ruler,
}

/// How a label looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// A track's name; a group's is bolder.
    Lane { group: bool, muted: bool, small: bool },
    /// What plays a track, under its name.
    Detail,
    /// A bar number.
    Bar,
    /// A marker's name, on its flag.
    Marker,
    /// A clip's name, on its title bar.
    Clip,
    /// "muted", in a clip's corner, and "file not on this computer".
    Small,
}

/// Words to lay over the picture: `width` is the room there is (the window cuts them short), `height` the line they're
/// centred in.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub area: Area,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub text: String,
    pub style: Style,
}

/// What's under the mouse: where it is, and "Bar 3.2 · Bass · 12 notes".
#[derive(Clone, Debug, PartialEq)]
pub struct Hover {
    pub x: f64,
    pub y: f64,
    pub text: String,
}

/// A view worked out for drawing: its shapes (in points, for the graphics card or [`Scene::paint`]) and the words to lay
/// on them.
#[derive(Clone, Debug)]
pub struct Frame {
    pub scene: Scene,
    pub labels: Vec<Label>,
    pub hover: Option<Hover>,
    pub header_width: f64,
    pub ruler_height: f64,
}

/// The most clip names laid on the picture at once: past that, they're too small to read anyway.
const MOST_CLIP_LABELS: usize = 600;
const SCROLLBAR: f64 = 5.0;
/// A view narrower than this has narrower track names, so the timeline keeps most of it.
const NARROW: f64 = 640.0;
/// How far the lanes shrink, and grow, to fill the view's height: thin enough still to say each track's name.
const LEAST_SCALE: f64 = 0.55;
const MOST_SCALE: f64 = 1.7;

/// Where the view is, kept on the window's thread and copied to the drawing thread for each frame.
#[derive(Clone, Debug)]
pub struct View {
    arrangement: Arc<Arrangement>,
    found: Arc<HashMap<String, PathBuf>>,
    /// Whether the audio files have been looked for (and so `found` holds every one that's here): until then each
    /// clip is drawn as if its file were here, so none is called missing before that's known.
    looked: bool,
    /// The waveforms of the audio files read so far, by the path the project saved.
    peaks: Arc<HashMap<String, Arc<Peaks>>>,
    pub width: f64,
    pub height: f64,
    /// How wide the track names are, as you dragged them (the Songs page's `songs.tracks`); 0 for the usual width.
    names: f64,
    /// Pixels per beat; 0 fits the song to the width.
    zoom: f64,
    /// The beat at the timeline's left edge, and how far down the lanes are scrolled.
    left: f64,
    top: f64,
    /// You moved the view along the song yourself (the wheel, a zoom, a drag), so it stays there while the song plays
    /// on out of sight ([`View::follow`]).
    away: bool,
    /// After a double-click every lane is squeezed to fit the height, however thin, so the whole project is on screen.
    fit_all: bool,
    hover: Option<(f64, f64)>,
    drag: Option<(f64, f64, f64, f64)>,
    /// A left press on a clip or a track's name, and where: it's dragged out of the app once the mouse moves far
    /// enough ([`View::left_press`]).
    held: Option<(crate::drag_out::Pick, f64, f64)>,
    song_beats: f64,
    content_height: f64,
    /// Each lane's lowest and highest note, so the same note sits at the same height in every clip.
    keys: Arc<Vec<(u8, u8)>>,
}

pub mod peaks_store;
/// What a drag out of the app picks up from the view, and what it carries (`drag_out`).
mod pick;

fn lane_height(lane: &PreviewLane) -> f64 {
    match lane.kind {
        LaneKind::Group => 26.0,
        LaneKind::Automation => 32.0,
        _ => 46.0,
    }
}

impl View {
    /// A view of `arrangement`, measured here: [`View::measured`] takes what [`Preview::new`] worked out instead.
    pub fn new(arrangement: Arc<Arrangement>, found: Arc<HashMap<String, PathBuf>>) -> View {
        let measured = Measured::of(&arrangement);
        View::measured(arrangement, &measured, found)
    }

    /// A view of `arrangement` with what going through all of it gave ([`Measured`]), so making one is quick.
    pub fn measured(arrangement: Arc<Arrangement>, measured: &Measured, found: Arc<HashMap<String, PathBuf>>) -> View {
        let (song_beats, content_height, keys) = (measured.song_beats, measured.content_height, measured.keys.clone());
        View {
            arrangement,
            found,
            looked: true,
            peaks: Arc::default(),
            width: 0.0,
            height: 0.0,
            names: 0.0,
            zoom: 0.0,
            left: 0.0,
            top: 0.0,
            away: false,
            fit_all: false,
            hover: None,
            drag: None,
            held: None,
            song_beats,
            content_height,
            keys,
        }
    }

    pub fn arrangement(&self) -> &Arc<Arrangement> {
        &self.arrangement
    }

    /// The ruler: bar numbers, and a second row for markers when the song has any.
    pub fn ruler_height(&self) -> f64 {
        if self.arrangement.markers.is_empty() { 24.0 } else { 42.0 }
    }

    /// How wide the track names are: as you dragged them, else 172, 118 in a narrow view and less in a very narrow one;
    /// never more than half the view, so the timeline keeps room.
    pub fn header_width(&self) -> f64 {
        let usual = if self.width < NARROW { (self.width * 0.4).min(118.0) } else { 172.0 };
        let wanted = if self.names > 0.0 { self.names } else { usual };
        wanted.min((self.width / 2.0).max(usual.min(wanted)))
    }

    /// The width you dragged the track names to (0 for the usual one). Keeps the place in the song in sight.
    pub fn set_names_width(&mut self, width: f64) {
        self.names = if width.is_finite() { width.max(0.0) } else { 0.0 };
        self.clamp();
    }

    fn timeline_width(&self) -> f64 {
        (self.width - self.header_width() - 8.0).max(1.0)
    }

    fn fit_zoom(&self) -> f64 {
        self.timeline_width() / self.song_beats
    }

    fn zoom(&self) -> f64 {
        if self.zoom > 0.0 { self.zoom } else { self.fit_zoom() }
    }

    /// The lanes fill the height: thinner or taller than their usual height, within what reads well, so most songs show
    /// every track at once (the song's card, mock-ups agreed 23 Dec 2026).
    fn lane_scale(&self) -> f64 {
        if self.content_height <= 0.0 {
            return 1.0;
        }
        let fit = (self.height - self.ruler_height()) / self.content_height;
        fit.clamp(if self.fit_all { 0.0 } else { LEAST_SCALE }, MOST_SCALE)
    }

    /// Draws the audio clips' waveforms from these (the audio files are read after the arrangement, so it shows first).
    pub fn set_peaks(&mut self, peaks: Arc<HashMap<String, Arc<Peaks>>>) {
        self.peaks = peaks;
    }

    /// The same view while its audio files are still being looked for ([`find_samples`]): until [`View::set_found`],
    /// each clip is drawn as if its file were here, so none is called missing before that's known.
    pub fn looking_for_files(mut self) -> View {
        self.looked = false;
        self
    }

    /// The audio files have been looked for: these were found.
    pub fn set_found(&mut self, found: Arc<HashMap<String, PathBuf>>) {
        self.found = found;
        self.looked = true;
    }

    /// Whether the audio file the project saved as `saved` is here, as far as is known yet.
    fn file_here(&self, saved: &str) -> bool {
        !self.looked || self.found.contains_key(saved)
    }

    fn x(&self, beat: f64) -> f64 {
        self.header_width() + (beat - self.left) * self.zoom()
    }

    fn beat(&self, x: f64) -> f64 {
        self.left + (x - self.header_width()) / self.zoom()
    }

    /// The beat a press at `x`, `y` on the ruler is at, within the song: none off the ruler, or left of the timeline.
    pub fn ruler_beat(&self, x: f64, y: f64) -> Option<f64> {
        (y >= 0.0 && y < self.ruler_height() && x > self.header_width() && x < self.width)
            .then(|| self.beat(x).clamp(0.0, self.song_beats))
    }

    /// Where `beat` is across the view, while it's in sight on the timeline.
    pub fn x_at(&self, beat: f64) -> Option<f64> {
        let x = self.x(beat);
        (x >= self.header_width() && x <= self.width).then_some(x)
    }

    /// Moves the view along so `beat` is in sight, when it's gone past the timeline's right edge (or is left of its
    /// left), as a DAW's view follows its playhead: a page on, with the beat near its left. Whether it moved. A view
    /// you moved yourself stays where you put it, and follows again once the beat is in sight there, or once Play is
    /// pressed ([`View::follow_again`]): else no other part of the song could be looked at while it plays (the 19
    /// December 2026 review's GM-7).
    pub fn follow(&mut self, beat: f64) -> bool {
        let x = self.x(beat);
        if !x.is_finite() {
            return false;
        }
        if x >= self.header_width() && x <= self.width - SCROLLBAR {
            self.away = false;
            return false;
        }
        if self.away {
            return false;
        }
        let old = self.left;
        self.left = beat - 0.02 * self.timeline_width() / self.zoom();
        self.clamp();
        (self.left - old).abs() > 1e-9
    }

    /// The view follows the playhead again, wherever you moved it ([`View::follow`]).
    pub fn follow_again(&mut self) {
        self.away = false;
    }

    fn clamp(&mut self) {
        let visible = self.timeline_width() / self.zoom();
        self.left = self.left.clamp(0.0, (self.song_beats - visible).max(0.0));
        let lanes = self.height - self.ruler_height();
        self.top = self.top.clamp(0.0, (self.content_height * self.lane_scale() - lanes).max(0.0));
    }

    pub fn resize(&mut self, width: f64, height: f64) {
        (self.width, self.height) = (width.max(0.0), height.max(0.0));
        self.clamp();
    }

    /// The mouse wheel, by notches (positive away from you): scrolls up and down, sideways with Shift (or a sideways
    /// wheel), and zooms about the mouse with Ctrl.
    pub fn wheel(&mut self, x: f64, across: f64, down: f64, ctrl: bool, shift: bool) {
        let hx = self.header_width();
        if ctrl {
            let at = x.max(hx);
            let beat = self.beat(at);
            let fit = self.fit_zoom();
            let zoom = (self.zoom() * 1.25f64.powf(down)).clamp(fit, fit.max(400.0));
            self.left = beat - (at - hx) / zoom;
            // All the way out is "fit", so the whole song keeps fitting when the panel is resized.
            self.zoom = if zoom <= fit * 1.000_001 { 0.0 } else { zoom };
            self.away = true;
        } else if shift || across.abs() > down.abs() {
            self.away = true;
            self.left -= (if across != 0.0 { across } else { down }) * 60.0 / self.zoom();
        } else {
            self.top -= down * 40.0;
        }
        self.clamp();
    }

    pub fn press(&mut self, x: f64, y: f64) {
        self.drag = Some((x, y, self.left, self.top));
    }

    /// The whole song across and every track down; again goes back to tracks tall enough to read.
    pub fn double_click(&mut self) {
        self.fit_all = !(self.fit_all && self.zoom == 0.0);
        self.zoom = 0.0;
        (self.left, self.top) = (0.0, 0.0);
        self.drag = None;
    }

    pub fn moved(&mut self, x: f64, y: f64) {
        self.hover = Some((x, y));
        if let Some((fx, fy, left, top)) = self.drag {
            self.left = left - (x - fx) / self.zoom();
            self.top = top - (y - fy);
            self.clamp();
            // A drag only up and down leaves it following.
            self.away |= (self.left - left).abs() > 1e-9;
        }
    }

    pub fn release(&mut self) {
        self.drag = None;
        self.held = None;
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn leave(&mut self) {
        self.hover = None;
    }

    /// Where a clip is drawn in a lane whose top is at `y` and `lh` high.
    fn clip_box(&self, clip: &PreviewClip, y: f64, lh: f64) -> Box2 {
        let (x0, x1) = (self.x(clip.start), self.x(clip.end()));
        let pad = (lh * 0.1).min(3.0);
        Box2::new(x0 + 0.5, y + pad, (x1 - x0 - 1.0).max(2.0), (lh - 2.0 * pad - 1.0).max(1.0))
    }

    /// What's under the mouse: the bar and beat, and the clip there. Cheap (no drawing), so the window can ask on
    /// every mouse move; nothing while dragging or off the timeline.
    pub fn hover(&self) -> Option<Hover> {
        let (px, py) = self.hover?;
        let (hx, ruler) = (self.header_width(), self.ruler_height());
        if self.drag.is_some() || px <= hx || px >= self.width || py >= self.height || self.width < 60.0 {
            return None;
        }
        let a = &self.arrangement;
        let beat = self.beat(px).max(0.0);
        let bpb = a.signature.beats();
        // The beat in the bar counts the signature's own beats: eighths in 6/8.
        let in_bar = (beat % bpb) * f64::from(a.signature.bottom()) / 4.0;
        let mut text = format!("Bar {}.{}", ((beat / bpb) as u64).saturating_add(1), in_bar as u64 + 1);
        if py >= ruler {
            let scale = self.lane_scale();
            let mut y = ruler - self.top;
            for lane in &a.lanes {
                let lh = lane_height(lane) * scale;
                if py >= y && py < y + lh {
                    if let Some(clip) = lane.clips.iter().rev().find(|c| self.clip_box(c, y, lh).contains(px, py)) {
                        text.push_str("  ·  ");
                        text.push_str(&describe(lane, clip, |saved| self.file_here(saved)));
                    }
                    break;
                }
                y += lh;
            }
        }
        Some(Hover { x: px, y: py, text })
    }

    /// How many bars apart the ruler's numbers are, so they're at least 44 points apart.
    fn bar_step(&self) -> u64 {
        let bar = self.zoom() * self.arrangement.signature.beats();
        let mut step = 1;
        while (step as f64) * bar < 44.0 && step < 1 << 40 {
            step *= 2;
        }
        step
    }

    /// Each bar with a number on the ruler, with where it is.
    fn bars(&self, step: u64) -> Vec<(u64, f64)> {
        let bpb = self.arrangement.signature.beats();
        let zoom = self.zoom();
        if !(zoom > 0.0 && zoom.is_finite()) {
            return Vec::new();
        }
        let first = ((self.left / bpb / step as f64).floor().max(0.0) as u64).saturating_mul(step);
        let mut out = Vec::new();
        let mut bar = first;
        // At most so many turns, whatever is pushed: far to the right the numbers stop moving.
        for _ in 0..8192 {
            let x = self.x(bar as f64 * bpb);
            if x > self.width || out.len() > 4096 {
                break;
            }
            if x >= self.header_width() {
                out.push((bar, x));
            }
            let Some(next) = bar.checked_add(step) else { break };
            bar = next;
        }
        out
    }

    /// Works out what to draw for the view at `scale` pixels to a point (a waveform has a column for each pixel). Away
    /// from the window's thread: a big song has millions of notes.
    pub fn frame(&self, palette: &Palette, scale: f64) -> Frame {
        let mut d = Draw::new(self, palette, scale);
        d.draw();
        Frame {
            scene: d.scene,
            labels: d.labels,
            hover: self.hover(),
            header_width: self.header_width(),
            ruler_height: self.ruler_height(),
        }
    }
}

/// A rectangle in points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Box2 {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Box2 {
    fn new(x: f64, y: f64, w: f64, h: f64) -> Box2 {
        Box2 { x, y, w, h }
    }

    fn right(&self) -> f64 {
        self.x + self.w
    }

    fn bottom(&self) -> f64 {
        self.y + self.h
    }

    fn intersect(&self, o: &Box2) -> Option<Box2> {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (r, b) = (self.right().min(o.right()), self.bottom().min(o.bottom()));
        (r > x && b > y).then(|| Box2::new(x, y, r - x, b - y))
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

/// Crisp rectangles of one colour, as few as fill the same pixels: ones in the same row of pixels that touch or overlap
/// there become one. Fitted to the view, a dense clip has many notes to a pixel, and a huge song millions; this keeps
/// them to about one a run of pixels (what the view has room for), so drawing them stays quick on the card and the
/// processor alike, and a see-through clip's notes don't build up where they overlap.
struct Runs {
    scale: f32,
    /// Each run, and its left and right in pixels.
    runs: Vec<(Box2, f32, f32)>,
    /// For each row of pixels (its top and bottom), the run added to it last.
    last: HashMap<(i32, i32), usize>,
}

impl Runs {
    fn new(scale: f64) -> Runs {
        Runs { scale: scale as f32, runs: Vec::new(), last: HashMap::new() }
    }

    /// Adds a rectangle: to the run last added in its row of pixels when the two touch or overlap there, else as a
    /// run of its own. One that fills no pixel is left out, as either painter would leave it.
    fn add(&mut self, b: Box2) {
        let (x, y, w, h) = (b.x as f32, b.y as f32, b.w as f32, b.h as f32);
        let Some([left, top, right, bottom]) = crate::shapes::crisp([x, y, x + w, y + h], self.scale) else {
            return;
        };
        let row = (top as i32, bottom as i32);
        if let Some(&i) = self.last.get(&row)
            && let Some((run, l, r)) = self.runs.get_mut(i)
            && left <= *r
            && right >= *l
        {
            let (from, to) = (run.x.min(b.x), run.right().max(b.right()));
            *run = Box2::new(from, run.y, to - from, run.h);
            (*l, *r) = (l.min(left), r.max(right));
            return;
        }
        self.last.insert(row, self.runs.len());
        self.runs.push((b, left, right));
    }

    fn boxes(self) -> impl Iterator<Item = Box2> {
        self.runs.into_iter().map(|(b, ..)| b)
    }
}

/// Moves a colour `amount` of the way to black.
fn darken(rgb: u32, amount: f64) -> u32 {
    let ch = |shift: u32| (((rgb >> shift) & 0xFF) as f64 * (1.0 - amount)).round().clamp(0.0, 255.0) as u32;
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// `rgb` moved `amount` of the way to white.
fn lighten(rgb: u32, amount: f64) -> u32 {
    let ch = |shift: u32| {
        let c = ((rgb >> shift) & 0xFF) as f64;
        ((c + (255.0 - c) * amount).round() as u32).min(255)
    };
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Works out a view's shapes and words.
struct Draw<'a> {
    v: &'a View,
    p: &'a Palette,
    /// Pixels to a point.
    scale: f64,
    scene: Scene,
    labels: Vec<Label>,
    clip_labels: usize,
}

impl<'a> Draw<'a> {
    fn new(v: &'a View, p: &'a Palette, scale: f64) -> Draw<'a> {
        let scale = crate::shapes::usable_scale(scale);
        Draw { v, p, scale, scene: Scene::new(v.width, v.height, p.surface), labels: Vec::new(), clip_labels: 0 }
    }

    fn rect(&mut self, r: Box2, c: Colour) {
        self.scene.rect((r.x, r.y, r.w, r.h), c);
    }

    /// A rectangle with rounded corners, filled and (when `edge` is some) outlined.
    fn rounded(&mut self, r: Box2, radius: f64, fill: Colour, edge: Option<Colour>) {
        self.scene.rounded((r.x, r.y, r.w, r.h), radius, fill, edge);
    }

    fn label(&mut self, area: Area, r: Box2, text: impl Into<String>, style: Style) {
        self.labels.push(Label { area, x: r.x, y: r.y, width: r.w.max(0.0), height: r.h, text: text.into(), style });
    }

    fn draw(&mut self) {
        let v = self.v;
        let a = v.arrangement.clone();
        let (w, h) = (v.width, v.height);
        if w < 60.0 || h < 40.0 {
            return;
        }
        let (hx, ruler) = (v.header_width(), v.ruler_height());
        let step = v.bar_step();
        let bars = v.bars(step);

        // Bar lines behind everything.
        for &(bar, x) in &bars {
            let c = if bar % (step * 4) == 0 { self.p.stroke } else { self.p.hover };
            self.rect(Box2::new(x, ruler, 1.0, h - ruler), Colour::rgb(c, 1.0));
        }

        // Lanes.
        let scale = v.lane_scale();
        let mut y = ruler - v.top;
        for (i, lane) in a.lanes.iter().enumerate() {
            let lh = lane_height(lane) * scale;
            if y + lh >= ruler && y <= h {
                let keys = v.keys.get(i).copied().unwrap_or((60, 60));
                self.lane(lane, y, lh, keys);
            }
            y += lh;
        }
        if y < h {
            self.rect(Box2::new(0.0, y, w, 1.0), Colour::rgb(self.p.stroke, 1.0));
        }

        self.ruler(&a, &bars);
        self.rect(Box2::new(hx - 1.0, 0.0, 1.0, h), Colour::rgb(self.p.stroke, 1.0));

        // Thin scroll bars when zoomed in or when the lanes don't fit.
        let (tw, zoom) = (v.timeline_width(), v.zoom());
        let visible = tw / zoom;
        if visible < v.song_beats - 1e-6 {
            let bw = (tw * visible / v.song_beats).max(16.0);
            let r = Box2::new(hx + tw * v.left / v.song_beats, h - SCROLLBAR - 2.0, bw, SCROLLBAR);
            self.rounded(r, 2.5, Colour::rgb(self.p.faint, 1.0), None);
        }
        let lanes = h - ruler;
        let content = v.content_height * scale;
        if content > lanes + 1.0 {
            let bh = (lanes * lanes / content).max(16.0);
            let r = Box2::new(w - SCROLLBAR - 2.0, ruler + lanes * v.top / content, SCROLLBAR, bh);
            self.rounded(r, 2.5, Colour::rgb(self.p.faint, 1.0), None);
        }
    }

    fn ruler(&mut self, a: &Arrangement, bars: &[(u64, f64)]) {
        let v = self.v;
        let (w, h, hx, ruler) = (v.width, v.height, v.header_width(), v.ruler_height());
        self.rect(Box2::new(0.0, 0.0, w, ruler), Colour::rgb(self.p.raised, 1.0));
        self.rect(Box2::new(0.0, ruler - 1.0, w, 1.0), Colour::rgb(self.p.stroke, 1.0));
        for &(bar, x) in bars {
            self.rect(Box2::new(x, 17.0, 1.0, 6.0), Colour::rgb(self.p.muted, 1.0));
            self.label(Area::Ruler, Box2::new(x + 4.0, 0.0, 40.0, 17.0), (bar + 1).to_string(), Style::Bar);
        }
        // Markers on their own row, each name cut short where the next marker starts.
        let mut markers: Vec<_> = a.markers.iter().collect();
        markers.sort_by(|m, n| m.beat.total_cmp(&n.beat));
        for (i, m) in markers.iter().enumerate() {
            let at = v.x(m.beat);
            let next = markers.get(i + 1).map_or(w, |n| v.x(n.beat));
            if next <= hx || at > w {
                continue;
            }
            // A marker that starts left of the view still names the part the view is in: its flag is pinned to the
            // left edge, and only its line is left out.
            let x = at.max(hx);
            let room = next - x - 3.0;
            if at >= hx {
                self.rect(Box2::new(x, 24.0, 1.5, h - 24.0), Colour::rgb(self.p.warning, 1.0));
            }
            if room < 8.0 {
                continue;
            }
            let name = if m.name.is_empty() { "Marker" } else { m.name.as_str() };
            // About how wide the name is at the ruler's size; the window cuts it to the room there is.
            let wide = (name.chars().count() as f64 * 7.4 + 10.0).min(room);
            self.rounded(Box2::new(x, 24.0, wide, 15.0), 3.0, Colour::rgb(self.p.warning, 1.0), None);
            self.label(Area::Ruler, Box2::new(x + 4.0, 24.0, wide - 6.0, 15.0), name, Style::Marker);
        }
    }

    /// The colour a clip is drawn in: its own, else its lane's, else one for what the lane holds.
    fn colour_of(&self, lane: &PreviewLane, clip: Option<&PreviewClip>) -> u32 {
        clip.and_then(|c| c.colour).or(lane.colour).unwrap_or(match lane.kind {
            LaneKind::Audio => self.p.ok,
            LaneKind::Automation => self.p.warning,
            _ => self.p.accent,
        })
    }

    /// Draws one lane: its name on the left, its clips on the timeline.
    fn lane(&mut self, lane: &PreviewLane, y: f64, lh: f64, keys: (u8, u8)) {
        let v = self.v;
        let (w, hx, ruler) = (v.width, v.header_width(), v.ruler_height());
        let c = self.colour_of(lane, None);
        if lane.kind == LaneKind::Group {
            self.rect(Box2::new(0.0, y, w, lh - 1.0), Colour::rgb(c, 0.08));
        }
        self.rect(Box2::new(0.0, y + lh - 1.0, w, 1.0), Colour::rgb(self.p.stroke, 1.0));

        // The name, with a strip of the lane's colour like a DAW's track header.
        let indent = 10.0 + lane.depth.min(8) as f64 * 12.0;
        let inset = (lh * 0.15).min(6.0);
        self.rounded(
            Box2::new(indent - 6.0, y + inset, 3.0, (lh - 2.0 * inset - 1.0).max(1.0)),
            1.5,
            Colour::rgb(c, 1.0),
            None,
        );
        let style = Style::Lane {
            group: lane.kind == LaneKind::Group,
            muted: lane.muted,
            small: lane.kind == LaneKind::Automation,
        };
        let room = hx - indent - 10.0;
        if !lane.detail.is_empty() && lh >= 40.0 {
            self.label(Area::Header, Box2::new(indent, y + lh / 2.0 - 16.0, room, 16.0), lane.name.clone(), style);
            self.label(Area::Header, Box2::new(indent, y + lh / 2.0, room, 15.0), lane.detail.clone(), Style::Detail);
        } else if lh >= 14.0 {
            // Squeezed lanes are too thin for names.
            self.label(Area::Header, Box2::new(indent, y, room, lh), lane.name.clone(), style);
        }

        let area = Box2::new(hx, y.max(ruler), w - hx, (y + lh).min(v.height) - y.max(ruler));
        for clip in &lane.clips {
            let (x0, x1) = (v.x(clip.start), v.x(clip.end()));
            if x1 < hx || x0 > w {
                continue;
            }
            let r = v.clip_box(clip, y, lh);
            let c = self.colour_of(lane, Some(clip));
            self.clip(clip, r, area, c, keys);
        }
    }

    fn clip(&mut self, clip: &PreviewClip, r: Box2, area: Box2, c: u32, keys: (u8, u8)) {
        let fade = if clip.muted { 0.35 } else { 1.0 };
        // Only what shows of the clip is drawn; one cut by the edges is drawn square there.
        let Some(shown) = r.intersect(&area) else { return };
        self.rounded(shown, 3.0, Colour::rgb(c, 0.24 * fade), Some(Colour::rgb(c, 0.75 * fade)));
        let title = if r.h >= 30.0 && r.w > 28.0 { 13.0 } else { 0.0 };
        if title > 0.0 {
            if let Some(bar) = Box2::new(r.x, r.y, r.w, title).intersect(&area) {
                self.rect(bar, Colour::rgb(c, 0.55 * fade));
            }
            if !clip.name.is_empty() && r.w > 34.0 && self.clip_labels < MOST_CLIP_LABELS {
                let x = r.x.max(area.x) + 4.0;
                let room = r.right().min(area.right()) - x - 4.0;
                if room > 12.0 {
                    self.clip_labels += 1;
                    self.label(Area::Timeline, Box2::new(x, r.y, room, title), clip.name.clone(), Style::Clip);
                }
            }
        }
        let inner = Box2::new(r.x + 2.0, r.y + title + 2.0, (r.w - 4.0).max(1.0), (r.h - title - 4.0).max(1.0));
        let Some(visible) = inner.intersect(&area) else { return };
        let fill = Colour::rgb(if self.p.light { darken(c, 0.35) } else { lighten(c, 0.25) }, fade);
        if !clip.notes.is_empty() {
            self.notes(clip, inner, visible, fill, keys);
        }
        for part in &clip.audio {
            self.audio(part, clip, inner, visible, c, fade);
        }
        if clip.points.len() > 1 {
            self.curve(clip, inner, visible, fill);
        }
        // Only where the clip has room for it, and counted with the clip names, so squeezed lanes aren't covered over.
        if clip.muted && r.w > 46.0 && r.h >= 14.0 && r.right() <= area.right() && self.clip_labels < MOST_CLIP_LABELS {
            self.clip_labels += 1;
            self.label(
                Area::Timeline,
                Box2::new(r.right() - 42.0, r.bottom() - 13.0, 40.0, 12.0),
                "muted",
                Style::Small,
            );
        }
    }

    /// Draws a clip's notes as a little piano roll, spread over the lane's lowest to highest key.
    fn notes(&mut self, clip: &PreviewClip, inner: Box2, visible: Box2, fill: Colour, keys: (u8, u8)) {
        let v = self.v;
        let (lo, hi) = (keys.0 as f64, keys.1 as f64);
        let rows = (hi - lo + 1.0).max(1.0);
        let row_h = (inner.h / rows).clamp(1.2, 5.0);
        let span = inner.h - row_h;
        let zoom = v.zoom();
        let mut runs = Runs::new(self.scale);
        for n in clip.notes.iter().filter(|n| !n.muted) {
            let x = v.x(clip.start + n.start);
            let nw = (n.length * zoom - 0.5).max(1.2);
            let ny = inner.y + if rows <= 1.0 { span / 2.0 } else { span * (1.0 - (n.key as f64 - lo) / (rows - 1.0)) };
            if let Some(b) = Box2::new(x, ny, nw, row_h).intersect(&visible) {
                runs.add(b);
            }
        }
        for r in runs.boxes() {
            self.rect(r, fill);
        }
    }

    fn audio(&mut self, part: &AudioPart, clip: &PreviewClip, inner: Box2, visible: Box2, c: u32, fade: f64) {
        let v = self.v;
        let x0 = v.x(clip.start + part.start).max(visible.x);
        let x1 = v.x(clip.start + part.start + part.length).min(visible.right());
        if x1 <= x0 {
            return;
        }
        let mid = inner.y + inner.h / 2.0;
        if let Some(peaks) = v.peaks.get(&part.path)
            && self.waveform(part, clip, peaks, (x0, x1), inner, visible, c, fade)
        {
            return;
        }
        if v.file_here(&part.path) {
            // The sound itself is drawn once its file has been read; until then (or when it can't be) a soft band.
            let band = Box2::new(x0, mid - inner.h * 0.3, x1 - x0, inner.h * 0.6);
            if let Some(b) = band.intersect(&visible) {
                self.rect(b, Colour::rgb(c, 0.22 * fade));
            }
            return;
        }
        // No file: a flat line and a note, so it's clear the clip is there but its sound isn't.
        if let Some(b) = Box2::new(x0, mid, x1 - x0, 1.0).intersect(&visible) {
            self.rect(b, Colour::rgb(c, 0.6 * fade));
        }
        if x1 - x0 > 120.0 && visible.h >= 12.0 {
            // Just above the line, or at the top of a clip too thin for that.
            let y = (mid - 13.0).max(visible.y).min(visible.bottom() - 12.0);
            let r = Box2::new(x0 + 4.0, y, x1 - x0 - 8.0, 12.0);
            self.label(Area::Timeline, r, "file not on this computer", Style::Small);
        }
    }

    /// Draws an audio part's waveform, a thin bar a pixel, mirrored about the clip's middle. False when the file's
    /// speed in the song can't be told, so the caller draws the plain band.
    #[allow(clippy::too_many_arguments)]
    fn waveform(
        &mut self,
        part: &AudioPart,
        clip: &PreviewClip,
        peaks: &Peaks,
        (x0, x1): (f64, f64),
        inner: Box2,
        visible: Box2,
        c: u32,
        fade: f64,
    ) -> bool {
        let rate = part.rate(peaks.file_seconds);
        // A damaged save can give a length or a place in the file that isn't a number ("NaN", "Infinity"): such a
        // part is drawn without its waveform rather than stopping the drawing.
        if !(rate > 0.0 && rate.is_finite() && part.length.is_finite() && part.length >= 0.0 && part.from.is_finite()) {
            return false;
        }
        let v = self.v;
        let mid = inner.y + inner.h / 2.0;
        let half = inner.h * 0.46;
        // Seconds into the file at beat `b` of the song (a reversed part plays from its end back).
        let start = clip.start + part.start;
        let at = |b: f64| {
            let into = (b - start).clamp(0.0, part.length);
            part.from + (if part.reversed { part.length - into } else { into }) * rate
        };
        let fill = Colour::rgb(if self.p.light { darken(c, 0.35) } else { lighten(c, 0.25) }, 0.9 * fade);
        // A column for each pixel, on the pixel grid.
        let column = 1.0 / self.scale;
        let (first, last) = ((x0 * self.scale).floor() as i64, (x1 * self.scale).ceil() as i64);
        for i in first..last {
            let x = i as f64 * column;
            let (b0, b1) = (v.beat(x), v.beat(x + column));
            if let Some(loud) = peaks.loudest(at(b0), at(b1)) {
                let h = (f64::from(loud) * half).max(0.5);
                if let Some(b) = Box2::new(x, mid - h, column, 2.0 * h).intersect(&visible) {
                    self.rect(b, fill);
                }
            }
        }
        true
    }

    fn curve(&mut self, clip: &PreviewClip, inner: Box2, visible: Box2, fill: Colour) {
        let v = self.v;
        let points: Vec<(f64, f64)> = clip
            .points
            .iter()
            .map(|p| (v.x(clip.start + p.beat), inner.bottom() - p.value.clamp(0.0, 1.0) * inner.h))
            .collect();
        for pair in points.windows(2) {
            let [a, b] = pair else { continue };
            if let Some((from, to)) = clip_segment(*a, *b, &visible) {
                self.scene.line(from, to, 1.5, fill);
            }
        }
    }
}

/// The part of the line from `a` to `b` inside `r` (Liang and Barsky's way), or none when it's all outside.
fn clip_segment(a: (f64, f64), b: (f64, f64), r: &Box2) -> Option<((f64, f64), (f64, f64))> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-dx, a.0 - r.x), (dx, r.right() - a.0), (-dy, a.1 - r.y), (dy, r.bottom() - a.1)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    (t0 <= t1).then_some(((a.0 + t0 * dx, a.1 + t0 * dy), (a.0 + t1 * dx, a.1 + t1 * dy)))
}

/// One line about a clip for the hover label: "Verse · 12 notes", "Vox.wav (not on this computer)", "muted".
fn describe(lane: &PreviewLane, clip: &PreviewClip, file_here: impl Fn(&str) -> bool) -> String {
    let mut bits = vec![if clip.name.is_empty() { lane.name.clone() } else { clip.name.clone() }];
    if !clip.notes.is_empty() {
        bits.push(count(clip.notes.iter().filter(|n| !n.muted).count() as u64, "note"));
    }
    if let Some(part) = clip.audio.first() {
        let name = mo_formats::paths::file_name(&part.path).to_owned();
        bits.push(if file_here(&part.path) { name } else { format!("{name} (not on this computer)") });
    }
    if !clip.points.is_empty() {
        bits.push("automation".to_owned());
    }
    if clip.muted {
        bits.push("muted".to_owned());
    }
    bits.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_read_is_said_in_plain_words() {
        use std::io::{Error, ErrorKind};
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("no such save.flp");
        let gone = couldnt_read(&here, &Error::from(ErrorKind::NotFound));
        assert!(gone.contains("isn't where it was") && !gone.contains("os error"), "{gone}");
        // On a drive that isn't plugged in: said so, not moved or deleted (the whole-app review of 14 Nov, SG-7). A
        // Mac's drives are in /Volumes, Linux's in /media/<you>, /run/media/<you> or /mnt.
        let away: &[&str] = if cfg!(windows) {
            &[r"Q:\No Such Drive\Songs\Night Drive.flp"]
        } else {
            &[
                "/Volumes/No Such Drive/Songs/Night Drive.flp",
                "/media/you/No Such Drive/Songs/Night Drive.flp",
                "/run/media/you/No Such Drive/Night Drive.flp",
                "/mnt/no-such-drive/Night Drive.flp",
            ]
        };
        for away in away {
            assert_eq!(
                couldnt_read(Path::new(away), &Error::from(ErrorKind::NotFound)),
                "Couldn't read the arrangement: the save's drive isn't plugged in.",
                "{away}"
            );
        }
        // A path naming no drive (the library never keeps one) is on this one: so moved or deleted.
        let near = couldnt_read(Path::new("Night Drive.flp"), &Error::from(ErrorKind::NotFound));
        assert!(near.contains("isn't where it was"), "{near}");
        assert!(couldnt_read(&here, &Error::from(ErrorKind::PermissionDenied)).contains("isn't allowed"));
        // By its kind, not its number: what isn't a missing file or a refusal is said as the system says it.
        let failing = Error::other("Input/output error (os error 5)");
        assert_eq!(couldnt_read(&here, &failing), "Couldn't read the arrangement: Input/output error.");
        assert_eq!(couldnt_read(&here, &Error::other("disk trouble")), "Couldn't read the arrangement: disk trouble.");
        // A real read of a save that isn't there.
        let said = read(&here).err().unwrap_or_default();
        assert!(said.contains("isn't where it was"), "{said}");
    }

    #[test]
    fn a_waveform_keeps_the_loudest_of_each_slice() {
        // 1,000 frames a second: a slice is 5 frames. Quiet, then a loud click in the second slice of the right channel.
        let left = vec![0.1f32; 20];
        let mut right = vec![-0.05f32; 20];
        right[7] = -0.9;
        let p = Peaks::of(1000, &[left, right], 0.02);
        assert_eq!(p.values.len(), 4);
        assert!((p.step - 0.005).abs() < 1e-9);
        assert_eq!(p.values[1], 0.9);
        assert_eq!(p.values[0], 0.1);
        assert_eq!(p.loudest(0.0, 0.004), Some(0.1));
        assert_eq!(p.loudest(0.004, 0.0), Some(0.1));
        assert_eq!(p.loudest(0.0, 0.02), Some(0.9));
        // Past what was read.
        assert_eq!(p.loudest(0.03, 0.04), None);
        // A place in the file no number can hold (a damaged save's "1e300" or "Infinity") is just past the end.
        assert_eq!(p.loudest(1e300, f64::INFINITY), None);
        assert_eq!(p.loudest(f64::NAN, f64::NAN), Some(0.1));
    }

    #[test]
    fn a_long_waveform_gives_the_same_loudest_through_its_coarser_copy() {
        // 1,000 values of a made-up wave, so runs of 64 are cut every way by the stretches asked for.
        let values: Vec<f32> = (0..1000u32).map(|i| ((i * 7919 % 1000) as f32 / 1000.0).powi(3)).collect();
        let peaks = Peaks::new(5.0, 0.005, values.clone());
        let plain = |first: usize, last: usize| values[first..last].iter().fold(0.0f32, |m, &v| m.max(v));
        for first in (0..1000).step_by(13) {
            for last in (first + 1..=1000).step_by(29).chain([1000]) {
                let (from, to) = (first as f64 * 0.005 + 0.0001, last as f64 * 0.005 - 0.0001);
                assert_eq!(peaks.loudest(from, to), Some(plain(first, last)), "{first}..{last}");
            }
        }
        // Without its coarser copy (as `Default` makes it) it still answers, value by value.
        let bare = Peaks { file_seconds: 5.0, step: 0.005, values: values.clone(), ..Peaks::default() };
        assert_eq!(bare.loudest(0.0, 5.0), peaks.loudest(0.0, 5.0));
        assert_eq!(peaks.coarse.len(), 16);
    }

    #[test]
    fn a_waveform_boiled_down_a_part_at_a_time_is_the_same_as_all_at_once() {
        // 1,000 frames a second, so a slice is 5 frames: the parts end part way through slices, one is a single frame
        // and one is empty, and the last slice is cut short by the file's end.
        let left: Vec<f32> = (0..23).map(|i| (i as f32 * 0.37).sin() * 0.9).collect();
        let right: Vec<f32> = (0..23).map(|i| -(i as f32 * 0.21).cos() * 0.5).collect();
        let whole = Peaks::of(1000, &[left.clone(), right.clone()], 0.023);
        assert_eq!(whole.values.len(), 5);
        let mut fold = Fold::new(1000);
        for (a, b) in [(0, 3), (3, 10), (10, 11), (11, 11), (11, 23)] {
            fold.add(&[left[a..b].to_vec(), right[a..b].to_vec()]);
        }
        assert_eq!(fold.done(0.023), whole);
    }

    #[test]
    fn a_long_file_is_read_whole_for_its_waveform() {
        // The beta F12 note of 15 Nov: a long clip's waveform stopped part way along, as only the file's first minute
        // was read. 70 seconds at 1,300 frames a second (a slice is 7 frames, so the half-minute parts end part way
        // through one), quiet but for a click at 65 s.
        let dir = std::env::temp_dir().join(format!("mo-app-arrangement-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test folder");
        let path = dir.join("long.wav");
        let mut samples = vec![0.01f32; 91_000];
        samples[84_503] = -0.8;
        mo_audio::write_wav(&path, &[samples], 1_300, 24).expect("write");

        let peaks = Peaks::read(&path, &|| true).expect("read");
        assert_eq!((peaks.file_seconds, peaks.values.len()), (70.0, 13_000));
        assert!(peaks.loudest(65.0, 65.01).is_some_and(|v| v > 0.79), "{:?}", peaks.loudest(65.0, 65.01));
        assert!(peaks.loudest(69.9, 70.0).is_some_and(|v| v < 0.02));
        let all = mo_audio::read(&path, f64::INFINITY).expect("read all at once");
        assert_eq!(peaks, Peaks::of(all.sample_rate, &all.channels, all.file_seconds));

        // Another song picked meanwhile: stopped after the part being read, and nothing to keep.
        let asked = std::cell::Cell::new(0);
        let gone = || {
            asked.set(asked.get() + 1);
            false
        };
        assert_eq!(Peaks::read(&path, &gone), None);
        assert_eq!(asked.get(), 1);
        // A file that can't be read: none, drawn as a plain band.
        assert_eq!(Peaks::read(&dir.join("not here.wav"), &|| true), None);
        // A file with no sound in it: kept as one, empty.
        let empty = dir.join("empty.wav");
        mo_audio::write_wav(&empty, &[Vec::new()], 1_300, 24).expect("write");
        let none = Peaks::read(&empty, &|| true).expect("read");
        assert!(none.values.is_empty() && none.file_seconds == 0.0, "{none:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use mo_formats::arrangement::{PreviewMarker, PreviewNote, PreviewPoint};

    use crate::drag_out::Pick;

    fn note(start: f64, key: u8) -> PreviewNote {
        PreviewNote { start, length: 1.0, key, velocity: 40000, ..PreviewNote::default() }
    }

    fn song() -> Arrangement {
        let mut keys = PreviewLane::new("Keys", LaneKind::Instrument);
        keys.detail = "Serum".into();
        keys.colour = Some(0x3366CC);
        keys.clips = vec![
            PreviewClip {
                name: "Verse".into(),
                start: 0.0,
                length: 16.0,
                notes: vec![note(0.0, 60), note(4.0, 72)],
                ..PreviewClip::default()
            },
            PreviewClip {
                name: "Chorus".into(),
                start: 16.0,
                length: 16.0,
                muted: true,
                notes: vec![note(0.0, 64)],
                ..PreviewClip::default()
            },
        ];
        let mut vox = PreviewLane::new("Vox", LaneKind::Audio);
        vox.clips = vec![PreviewClip {
            name: "Vox".into(),
            start: 8.0,
            length: 8.0,
            audio: vec![AudioPart {
                path: r"C:\Samples\Vox.wav".into(),
                start: 0.0,
                length: 8.0,
                from: 0.0,
                seconds_per_beat: Some(0.5),
                whole_file_beats: None,
                reversed: false,
                ..Default::default()
            }],
            ..PreviewClip::default()
        }];
        let mut cutoff = PreviewLane::new("Cutoff", LaneKind::Automation);
        cutoff.clips = vec![PreviewClip {
            name: "Cutoff".into(),
            start: 0.0,
            length: 32.0,
            points: vec![PreviewPoint { beat: 0.0, value: 0.0 }, PreviewPoint { beat: 32.0, value: 1.0 }],
            ..PreviewClip::default()
        }];
        Arrangement {
            view: "FL Studio playlist",
            tempo: 140.0,
            signature: mo_formats::arrangement::TimeSignature::FOUR_FOUR,
            lanes: vec![keys, vox, cutoff],
            markers: vec![PreviewMarker { beat: 16.0, name: "Drop".into() }],
            notes: Vec::new(),
        }
    }

    /// The height at which the song's lanes are as tall as they come: its ruler, two tracks and an automation lane.
    const FULL: f64 = 42.0 + 46.0 + 46.0 + 32.0;

    fn view(width: f64, height: f64) -> View {
        let mut v = View::new(Arc::new(song()), Arc::default());
        v.resize(width, height);
        v
    }

    fn pixel(p: &tiny_skia::Pixmap, x: u32, y: u32) -> [u8; 4] {
        let c = p.pixel(x, y).expect("inside the picture");
        [c.red(), c.green(), c.blue(), c.alpha()]
    }

    fn palette() -> Palette {
        Palette::from_look(&Look::from_settings(None, None))
    }

    /// The ruler says which beat a click is at, a beat in sight says where it is, and a playhead past the right edge
    /// brings the view a page on.
    #[test]
    fn the_ruler_and_the_playhead_find_beats_on_the_view() {
        let mut v = view(900.0, 300.0);
        let (hx, ruler) = (v.header_width(), v.ruler_height());
        assert_eq!(v.ruler_beat(hx - 1.0, 5.0), None, "on the track names");
        assert_eq!(v.ruler_beat(hx + 100.0, ruler + 1.0), None, "under the ruler");
        let beat = v.ruler_beat(hx + 100.0, 5.0).unwrap();
        assert!((v.x_at(beat).unwrap() - (hx + 100.0)).abs() < 1e-6);
        // Fitted, the whole song is in sight: nothing to follow.
        assert!(!v.follow(beat));
        // Zoomed in, a beat past the right edge brings the view to it.
        v.wheel(hx + 1.0, 0.0, 8.0, true, false);
        let far = v.ruler_beat(v.width - 20.0, 5.0).unwrap() + 4.0;
        assert_eq!(v.x_at(far), None);
        // The playhead was in sight there on its way to the edge.
        assert!(!v.follow(far - 4.0));
        assert!(v.follow(far));
        let x = v.x_at(far).unwrap();
        assert!(x > hx && x < hx + 60.0, "{x}");
        assert!(!v.follow(far));
    }

    /// The 19 December 2026 review's GM-7: while the song's MIDI played, a scroll, a zoom or a drag to another part of
    /// the song was undone at the next tick, so nothing but the playhead's part could be looked at.
    #[test]
    fn a_view_you_moved_stays_there_while_the_song_plays_on() {
        let (mut v, hx) = (view(900.0, 300.0), view(900.0, 300.0).header_width());
        v.wheel(hx + 1.0, 0.0, 8.0, true, false);
        let playing = v.ruler_beat(hx + 40.0, 5.0).unwrap();
        assert!(!v.follow(playing));
        // Scrolled along with Shift: the playhead is out of sight, and the view stays.
        let away = |v: &mut View| {
            let left = v.left;
            assert_eq!(v.x_at(playing), None);
            assert!(!v.follow(playing) && (v.left - left).abs() < 1e-9);
        };
        v.wheel(hx + 1.0, 0.0, -20.0, false, true);
        away(&mut v);
        // Play pressed again: it goes to the playhead.
        v.follow_again();
        assert!(v.follow(playing) && v.x_at(playing).is_some());
        // Dragged along: the same, also once the mouse lets go.
        v.press(hx + 600.0, 100.0);
        v.moved(hx - 600.0, 100.0);
        v.release();
        away(&mut v);
        // The playhead comes into sight there: followed again from then on.
        let here = v.ruler_beat(v.width - 20.0, 5.0).unwrap();
        assert!(!v.follow(here));
        assert!(v.follow(here + 4.0));
        // Scrolled up and down only, it goes on following.
        v.wheel(hx + 1.0, 0.0, -1.0, false, false);
        assert!(v.follow(0.0));
    }

    /// Notes in the same pixels are drawn as one rectangle: as few as the pixels they fill, and those very pixels,
    /// see-through ones (a muted clip's) included.
    #[test]
    fn notes_in_the_same_pixels_are_drawn_as_one() {
        let scale = 1.5;
        let fill = Colour::rgb(0xFFFFFF, 0.35);
        let (mut each, mut merged) = (Scene::new(100.0, 12.0, 0x101010), Scene::new(100.0, 12.0, 0x101010));
        let mut runs = Runs::new(scale);
        // 2,000 notes a sixteenth of a point apart in two rows, then two more in the first row, apart.
        let notes = (0..2000)
            .map(|i| Box2::new(f64::from(i % 1000) * 0.0625, if i < 1000 { 2.0 } else { 6.0 }, 1.25, 1.25))
            .chain([Box2::new(80.0, 2.0, 1.25, 1.25), Box2::new(90.0, 2.0, 1.25, 1.25)]);
        for b in notes {
            each.rect((b.x, b.y, b.w, b.h), fill);
            runs.add(b);
        }
        for b in runs.boxes() {
            merged.rect((b.x, b.y, b.w, b.h), fill);
        }
        assert_eq!(merged.shapes.len(), 4, "a run in each row, and the two apart");
        assert!(merged.paint(scale).data() == each.paint(scale).data(), "the same pixels");
    }

    /// A clip far too dense for the view, fitted, is drawn as about one rectangle a run of pixels.
    #[test]
    fn a_huge_clip_is_as_many_rectangles_as_the_view_has_room_for() {
        let mut song = song();
        song.lanes[0].clips[0].notes = (0..100_000).map(|i| note(f64::from(i) * 0.00016, 60 + (i % 4) as u8)).collect();
        let mut v = View::new(Arc::new(song), Arc::default());
        v.resize(900.0, 300.0);
        let shapes = v.frame(&palette(), 2.0).scene.shapes.len();
        assert!(shapes < 500, "{shapes} shapes for 100,000 notes");
    }

    #[test]
    fn a_clip_ending_at_1e20_beats_neither_panics_nor_hangs() {
        let mut song = song();
        song.lanes[0].clips[1].start = 1e20;
        let mut v = View::new(Arc::new(song), Arc::default());
        v.resize(900.0, 300.0);
        v.moved(880.0, 10.0);
        assert!(v.hover().is_some_and(|h| h.text.starts_with("Bar ")));
        v.frame(&palette(), 1.0);
        // Zoomed in and scrolled far to the right, where the bars are drawn.
        for _ in 0..40 {
            v.wheel(800.0, 0.0, 5.0, true, false);
        }
        v.wheel(800.0, -1e12, 0.0, false, true);
        v.moved(880.0, 10.0);
        let _ = v.hover();
        v.frame(&palette(), 1.0);
    }

    #[test]
    fn each_view_is_measured_once_with_the_views() {
        let a = Arc::new(song());
        let preview = Preview::new(vec![a.clone()], None);
        let (_, m) = preview.view(0).unwrap();
        // Each lane's lowest and highest note: the Keys lane's, and middle C for the lanes with none.
        assert_eq!(*m.keys, [(60, 72), (60, 60), (60, 60)]);
        assert_eq!((&m.summary, &m.brief), (&summary(&a), &brief(&a)));
        assert_eq!(**m, Measured::of(&a));
        // A view made from it is the one made in place.
        let quick = View::measured(a.clone(), m, Arc::default());
        let slow = View::new(a, Arc::default());
        assert_eq!((quick.song_beats, quick.content_height), (slow.song_beats, slow.content_height));
        assert_eq!(quick.keys, slow.keys);
    }

    #[test]
    fn a_file_is_as_many_bars_as_asked_each_as_loud_as_its_stretch() {
        let p = Peaks::new(1.0, 0.1, vec![0.0, 1.0, 0.5, 0.5, 0.0, 0.0, 1.0, 1.0, 0.2, 0.4]);
        let bars = p.bars(5);
        assert_eq!(bars.len(), 5);
        for (bar, wanted) in bars.iter().zip([0.5, 0.5, 0.0, 1.0, 0.3]) {
            assert!((bar - wanted).abs() < 1e-6, "{bars:?}");
        }
        // A short file has as many bars as asked too, each value over several of them.
        assert_eq!(p.bars(10), p.values);
        let wide = p.bars(1000);
        assert_eq!((wide.len(), wide[99], wide[100], wide[999]), (1000, 0.0, 1.0, 0.4));
        // Damaged half way: the second half is silent, not the first stretched over it.
        assert_eq!(Peaks::new(2.0, 0.5, vec![1.0, 0.5]).bars(4), [1.0, 0.5, 0.0, 0.0]);
        assert!(p.bars(0).is_empty() && Peaks::default().bars(100).is_empty());
    }

    #[test]
    fn sums_up_the_song() {
        assert_eq!(summary(&song()), "140 BPM · 8 bars · 0:14 · 3 tracks · 4 clips · 2 notes");
        assert_eq!(brief(&song()), "8 bars · 0:14 · 3 tracks");
        // A take that isn't playing (a Studio One layer) is drawn, but isn't one of the song's tracks or clips.
        let mut a = song();
        let mut take = a.lanes[0].clone();
        (take.layer, take.muted) = (true, true);
        a.lanes.push(take);
        assert_eq!(summary(&a), summary(&song()));
        let mut a = song();
        a.tempo = 92.5;
        a.lanes.clear();
        assert_eq!(summary(&a), "92.5 BPM · 0 tracks · 0 clips");
        assert_eq!(count(1204, "note"), "1,204 notes");
    }

    #[test]
    fn the_song_fits_the_width_and_zooms_about_the_mouse() {
        let mut v = view(1000.0, 300.0);
        // 32 beats and a little room after: the last clip's end is inside the view.
        assert!(v.x(32.0) < 1000.0 - 8.0);
        assert_eq!(v.x(0.0), 172.0);
        let under = v.beat(500.0);
        v.wheel(500.0, 0.0, 2.0, true, false);
        assert!((v.beat(500.0) - under).abs() < 1e-9, "the beat under the mouse stays put");
        assert!(v.zoom() > v.fit_zoom());
        // Zooming out never goes past the whole song.
        v.wheel(500.0, 0.0, -20.0, true, false);
        assert_eq!(v.zoom(), v.fit_zoom());
        assert_eq!(v.left, 0.0);
        // ...and stays fitted when the view is made wider.
        v.resize(1400.0, 300.0);
        assert_eq!(v.zoom(), v.fit_zoom());
        // A narrow view has a narrower header.
        assert_eq!(view(400.0, 300.0).header_width(), 118.0);
        assert_eq!(view(180.0, 300.0).header_width(), 72.0);
    }

    #[test]
    fn track_names_as_wide_as_dragged_within_half_the_view() {
        let mut v = view(1000.0, 300.0);
        v.set_names_width(250.0);
        assert_eq!(v.header_width(), 250.0);
        v.set_names_width(900.0);
        assert_eq!(v.header_width(), 500.0);
        // Narrower than usual is kept as it is, however narrow the view.
        v.set_names_width(100.0);
        v.resize(300.0, 300.0);
        assert_eq!(v.header_width(), 100.0);
        // Back to the usual width.
        v.set_names_width(0.0);
        assert_eq!(v.header_width(), 118.0);
    }

    #[test]
    fn a_drag_out_picks_the_clip_or_track_under_the_mouse() {
        let v = view(1000.0, FULL);
        let ruler = v.ruler_height();
        let (keys, vox, cutoff) = (ruler + 20.0, ruler + 46.0 + 20.0, ruler + 92.0 + 10.0);
        // On a track's name: the whole track.
        assert_eq!(v.pick_at(50.0, keys), Some(Pick::Lane(0)));
        assert_eq!(v.pick_at(50.0, vox), Some(Pick::Lane(1)));
        // On a clip: that clip, the muted Chorus too (it was picked).
        assert_eq!(v.pick_at(v.x(2.0), keys), Some(Pick::Clip { lane: 0, clip: 0 }));
        assert_eq!(v.pick_at(v.x(20.0), keys), Some(Pick::Clip { lane: 0, clip: 1 }));
        assert_eq!(v.pick_at(v.x(10.0), vox), Some(Pick::Clip { lane: 1, clip: 0 }));
        // Empty space, the ruler and automation carry nothing, so a drag there moves the view.
        assert_eq!(v.pick_at(v.x(2.0), vox), None);
        assert_eq!(v.pick_at(v.x(2.0), 10.0), None);
        assert_eq!(v.pick_at(v.x(2.0), cutoff), None);
        assert_eq!(v.pick_at(50.0, cutoff), None);
        // Where it's drawn, for the outline while it's carried.
        let (x, y, w, h) = v.pick_box(Pick::Clip { lane: 0, clip: 0 }).unwrap();
        assert!((x - v.x(0.0)).abs() < 1.0, "{x}");
        assert!(y > ruler && y + h <= ruler + 46.0 && w > 0.0 && h > 0.0);
        assert_eq!(v.pick_box(Pick::Lane(1)).map(|b| (b.0, b.1, b.2)), Some((0.0, ruler + 46.0, 1000.0)));
        assert_eq!(v.pick_box(Pick::Lane(9)), None);
        // Scrolled out of sight.
        let mut low = view(1000.0, 60.0);
        low.wheel(500.0, 0.0, -10.0, false, false);
        assert_eq!(low.pick_box(Pick::Lane(0)), None);
        // A track with nothing in it: its name moves the view too.
        let mut empty = song();
        empty.lanes[0].clips.clear();
        let mut v = View::new(Arc::new(empty), Arc::default());
        v.resize(1000.0, FULL);
        assert_eq!(v.pick_at(50.0, keys), None);
    }

    #[test]
    fn a_left_press_on_a_clip_drags_it_out_once_the_mouse_moves_four_points() {
        let mut v = view(1000.0, FULL);
        let (x, y) = (v.x(2.0), v.ruler_height() + 20.0);
        v.left_press(x, y);
        // Held, not moving the view.
        assert!(!v.dragging());
        assert_eq!(v.moved_far(x + 4.0, y - 4.0), None, "four points isn't far enough");
        assert_eq!(v.moved_far(x + 1.0, y + 4.5), Some(Pick::Clip { lane: 0, clip: 0 }));
        // Given once: the press is over.
        assert_eq!(v.moved_far(x + 30.0, y), None);
        // Letting go before it's far enough calls it off.
        v.left_press(x, y);
        v.release();
        assert_eq!(v.moved_far(x + 30.0, y), None);
        // On empty space the left button moves the view, and nothing is dragged out.
        let empty = (v.x(2.0), v.ruler_height() + 46.0 + 20.0);
        v.left_press(empty.0, empty.1);
        assert!(v.dragging());
        assert_eq!(v.moved_far(empty.0 + 30.0, empty.1), None);
        v.release();
        assert!(!v.dragging());
    }

    #[test]
    fn audio_waits_for_the_song_s_files_to_be_looked_for_and_notes_do_not() {
        let mut v = View::new(Arc::new(song()), Arc::default()).looking_for_files();
        let vox = v.arrangement.lanes.iter().position(|l| l.clips.iter().any(|c| !c.audio.is_empty())).unwrap();
        assert_eq!(v.drag_out(Pick::Lane(vox))().err().as_deref(), Some(pick::STILL_LOOKING));
        assert!(v.drag_out(Pick::Clip { lane: 0, clip: 0 })().is_ok(), "notes don't need the files");
        v.set_found(Arc::default());
        assert_ne!(v.drag_out(Pick::Lane(vox))().err().as_deref(), Some(pick::STILL_LOOKING));
    }

    #[test]
    fn dragging_moves_around_and_a_double_click_fits_everything() {
        let mut v = view(800.0, 90.0);
        v.wheel(400.0, 0.0, 3.0, true, false);
        v.press(400.0, 80.0);
        v.moved(300.0, 40.0);
        assert!(v.left > 0.0);
        assert!(v.top > 0.0, "three lanes don't fit 90 points");
        v.release();
        v.double_click();
        assert_eq!((v.left, v.top, v.zoom), (0.0, 0.0, 0.0));
        assert!(v.lane_scale() < LEAST_SCALE, "every lane squeezed in");
        v.double_click();
        assert_eq!(v.lane_scale(), LEAST_SCALE, "again goes back");
    }

    #[test]
    fn the_lanes_fill_the_height_within_what_reads_well() {
        assert_eq!(view(800.0, FULL).lane_scale(), 1.0);
        // Two thirds of the room: every lane still in sight.
        let v = view(800.0, 42.0 + 124.0 * 0.66);
        assert!((v.lane_scale() - 0.66).abs() < 1e-9);
        // A little room, and a lot.
        assert_eq!(view(800.0, 60.0).lane_scale(), LEAST_SCALE);
        assert_eq!(view(800.0, 900.0).lane_scale(), MOST_SCALE);
    }

    #[test]
    fn draws_clips_in_their_colours_with_names_laid_on_top() {
        let mut v = view(800.0, FULL);
        v.moved(300.0, 50.0);
        let f = v.frame(&palette(), 2.0);
        let picture = f.scene.paint(2.0);
        assert_eq!((picture.width(), picture.height()), (1600, 332));
        let names: Vec<_> = f.labels.iter().map(|l| (l.area, l.text.as_str())).collect();
        for expected in [
            (Area::Header, "Keys"),
            (Area::Header, "Serum"),
            (Area::Header, "Vox"),
            (Area::Timeline, "Verse"),
            (Area::Timeline, "muted"),
            (Area::Timeline, "file not on this computer"),
            (Area::Ruler, "1"),
            (Area::Ruler, "Drop"),
        ] {
            assert!(names.contains(&expected), "{expected:?} in {names:?}");
        }
        // The Verse clip's title bar is the lane's blue, over the surface.
        let x = v.x(2.0);
        let px = pixel(&picture, (x * 2.0) as u32, ((v.ruler_height() + 6.0) * 2.0) as u32);
        assert!(px[2] > px[0] && px[2] > px[1], "{px:?}");
        assert_eq!(f.hover, v.hover(), "the window asks the view itself between pictures");
        let hover = f.hover.expect("the mouse is over a clip");
        assert!(hover.text.starts_with("Bar "), "{}", hover.text);
        assert!(hover.text.ends_with("Verse · 2 notes"), "{}", hover.text);
    }

    /// While its audio files are still being looked for, no clip is called missing: its file is drawn as a soft band
    /// and named as it is. Once they've been looked for, a clip whose file isn't here says so.
    #[test]
    fn a_clip_isnt_called_missing_while_its_file_is_looked_for() {
        let mut v = View::new(Arc::new(song()), Arc::default()).looking_for_files();
        v.resize(800.0, 200.0);
        // Over the Vox clip.
        v.moved(v.x(12.0), v.ruler_height() + 46.0 + 20.0);
        let labels = |v: &View| v.frame(&palette(), 1.0).labels.into_iter().map(|l| l.text).collect::<Vec<_>>();
        assert!(!labels(&v).iter().any(|l| l == "file not on this computer"), "{:?}", labels(&v));
        assert!(v.hover().expect("over a clip").text.ends_with("Vox · Vox.wav"));
        v.set_found(Arc::default());
        assert!(labels(&v).iter().any(|l| l == "file not on this computer"));
        assert!(v.hover().expect("over a clip").text.ends_with("Vox · Vox.wav (not on this computer)"));
        // Found: named as it is again.
        v.set_found(Arc::new(HashMap::from([(r"C:\Samples\Vox.wav".to_owned(), PathBuf::from("/s/Vox.wav"))])));
        assert!(!labels(&v).iter().any(|l| l == "file not on this computer"));
        assert!(v.hover().expect("over a clip").text.ends_with("Vox · Vox.wav"));
    }

    /// The page says how many audio clips' files aren't here, after the reader's own notes, once they've been looked
    /// for: each clip counted, however many play the same file.
    #[test]
    fn the_notes_count_the_clips_whose_files_arent_here() {
        let mut a = song();
        a.notes.push("Some patterns are past the song's end.".into());
        assert_eq!(notes(&a, None), a.notes, "not looked for yet");
        let mut gone = notes(&a, Some(&HashMap::new()));
        assert_eq!(
            gone.pop().as_deref(),
            Some("1 audio clip's file isn't on this computer, so it's drawn without its sound.")
        );
        assert_eq!(gone, a.notes);
        let vox = a.lanes[1].clips[0].clone();
        a.lanes[1].clips.push(PreviewClip { start: 24.0, ..vox });
        assert_eq!(
            notes(&a, Some(&HashMap::new())).last().map(String::as_str),
            Some("2 audio clips' files aren't on this computer, so they're drawn without their sound.")
        );
        let found = HashMap::from([(r"C:\Samples\Vox.wav".to_owned(), PathBuf::from("/s/Vox.wav"))]);
        assert_eq!(notes(&a, Some(&found)), a.notes, "all here");
    }

    /// Songs picked within a minute share the folders read; after that they're read again.
    #[test]
    fn the_folders_read_are_kept_for_a_minute() {
        let mut finder = SampleFinder::new(None);
        let start = Instant::now();
        let first = finder.locator(start);
        assert!(Arc::ptr_eq(&first, &finder.locator(start + Duration::from_secs(59))));
        let later = finder.locator(start + FOLDERS_FRESH);
        assert!(!Arc::ptr_eq(&first, &later));
        assert!(Arc::ptr_eq(&later, &finder.locator(start + FOLDERS_FRESH + Duration::from_secs(1))));
    }

    /// A slow search for a project's audio files says in the log how long it took, and what it read for how long;
    /// also when it stopped because another song was picked.
    #[test]
    fn a_slow_search_says_what_it_read() {
        let tree = |number, folder: &str, entries, took| TreeRead {
            number,
            folder: folder.into(),
            entries,
            took: Duration::from_secs_f64(took),
        };
        let trees = [
            tree(0, r"K:\FL Projects", 184_224, 30.06),
            tree(1, r"C:\Program Files\Image-Line\FL Studio 2024\Data\Patches\Packs", 8_423, 4.4),
        ];
        let search = Search {
            name: "rainforest.flp",
            looked: 52,
            found: 40,
            took: Duration::from_secs_f64(41.2),
            stopped: false,
        };
        assert_eq!(
            search.line(&trees, Some(Duration::from_secs(6))),
            r"Looked for the 52 audio files of rainforest.flp in 41.2 s, 40 found: read K:\FL Projects (184,224 files and folders) in 30.1 s; C:\Program Files\Image-Line\FL Studio 2024\Data\Patches\Packs (8,423 files and folders) in 4.4 s; the Sounds library in 6.0 s"
        );
        let one = Search { name: "beat.flp", looked: 1, found: 0, took: Duration::from_millis(1260), stopped: false };
        assert_eq!(one.line(&[], None), "Looked for the audio file of beat.flp in 1.3 s, 0 found");
        let stopped = Search { looked: 12, found: 10, stopped: true, ..search };
        assert_eq!(
            stopped.line(&trees[..1], None),
            r"Stopped looking for the audio files of rainforest.flp after 41.2 s (another song was picked), 12 looked for and 10 found: read K:\FL Projects (184,224 files and folders) in 30.1 s"
        );
    }

    #[test]
    fn a_marker_left_of_the_view_still_names_the_part_it_is_in() {
        let mut v = view(800.0, 200.0);
        v.wheel(700.0, 0.0, 8.0, true, false);
        assert!(v.left > 16.0, "scrolled past the Drop marker at beat 16");
        let f = v.frame(&palette(), 1.0);
        let drop = f.labels.iter().find(|l| l.text == "Drop").expect("the Drop flag is pinned at the left");
        assert!(drop.x >= v.header_width());
    }

    #[test]
    fn a_tiny_view_draws_nothing_but_its_background() {
        let f = view(30.0, 20.0).frame(&palette(), 1.0);
        assert!(f.labels.is_empty());
        assert!(f.scene.shapes.is_empty());
        assert_eq!(f.scene.pixel_size(1.0), (30, 20));
    }

    #[test]
    fn lines_are_cut_to_a_box() {
        let r = Box2::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(clip_segment((-5.0, 5.0), (15.0, 5.0), &r), Some(((0.0, 5.0), (10.0, 5.0))));
        assert_eq!(clip_segment((-5.0, -5.0), (-1.0, 20.0), &r), None);
        assert_eq!(clip_segment((2.0, 2.0), (3.0, 3.0), &r), Some(((2.0, 2.0), (3.0, 3.0))));
    }
}
