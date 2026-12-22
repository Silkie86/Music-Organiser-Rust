//! What's in a Bitwig Studio `.bwproject`: devices, plugins, tracks, tempo, note clips and the plugin states stored in
//! its zip, from the decoded file (see [`super::format`]). The field and class ids were mapped from projects saved by
//! Bitwig 5.1 to 6.1. When a file can't be decoded (a newer format, or damage), the reader looks for readable text in
//! it instead, as the C# app's first Bitwig reader did.
//!
//! A Bitwig project folder usually looks like `My Song/My Song.bwproject`, with `samples/`, `recordings/` and
//! `bounce/` beside it, so the audio in those folders belongs to the project too.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use super::format::{Document, ObjId, Object, Value, decode};
use crate::model::{Confidence, MidiClip, NoteAttribute, NoteEvent, PluginKind, PluginRef, ProjectInfo};
use crate::paths;
use crate::plugins;
use crate::presets::PresetBlob;
use crate::textscan;

pub const DAW: &str = "Bitwig Studio";
/// Goes up by one whenever the reader finds more (or different) things in the same files, so a scan reads every
/// Bitwig project again (rule 7). 2 is the C# reader's: Bitwig 6.1's Sampler analysis decoded, and a collected sample
/// counted once. 3 is what the Rust reader finds differently (DIFFERENCES.md): damaged files read further, and a
/// plugin state too big to be real left out.
/// 4 warns when the plugin settings stored at the end of the file are missing or damaged.
///
/// What a plugin preset taken out of a project is ([`device_kind`], 14 Nov 2026) didn't raise it: only the presets list
/// keeps that, and `mo_presets::sound_store::VERSION` went up for it, so the songs' MIDI and curves aren't read again.
///
/// The time signature read from both its numbers (6/8 no longer 3/4, 19 Nov 2026) didn't raise it either: only the
/// Songs preview and the MIDI page's fits read it, from the save each time, and nothing keeps it.
///
/// Listing a multisample a sample file finds outside the project by its full path (the whole-app review of 19 Nov,
/// FS-5, so Space can tell another folder's save uses a project's copy) didn't raise it: only the songs library keeps a
/// save's samples, and it reads every Bitwig save again once for it (`mo_library::song_writes::to_mend`); raising it
/// would extract every save's MIDI, presets and curves again for nothing.
///
/// Nor did two changes of the whole-app review of Dec 2026, for the same reason (`to_mend` has the songs library read
/// every Bitwig save again once more for them): a sample the save plays from another project's folder is listed, though
/// the project has a file of its own by the same name (ZC#0: another project's `samples\Kick.wav` beside this one's own
/// wasn't, so Space could offer to bin a sample this song plays), and a listed plugin is what its kind field says it is,
/// where it has one (ZF#5).
///
/// 5 leaves a note muted in a clip out of the clip's notes, as FL Studio's reader does (the whole-app review of 26 Nov,
/// CX-1): the MIDI page listed and played them, and its key and chord fits counted them.
pub const VERSION: u32 = 5;

/// Said when the plugin settings stored at the end of a project are missing or can't be opened.
pub const ZIP_DAMAGED: &str = "The plugin settings stored in this project can't be read: the end of the file is \
     missing or damaged, so each plugin's sound isn't known.";
pub const EXTENSIONS: [&str; 1] = ["bwproject"];

// Classes.
pub(super) const CLS_BITWIG_DEVICE: u32 = 0x40;
pub(super) const CLS_VST3_PLUGIN: u32 = 0x728;
pub(super) const CLS_VST2_PLUGIN: u32 = 0x1a5;
pub(super) const CLS_TEMPO: u32 = 0x4c1;
pub(super) const CLS_CLIP: u32 = 0x47;
const CLS_KEY_LANE: u32 = 0x42;
pub(super) const CLS_NOTE: u32 = 0x66;
const CLS_FILE_REF: u32 = 0x2a;
/// A sample file a device uses (a multisample, wavetable or sample): 0xd3a its place inside the project's folder ("" when
/// it isn't in it), 0xd3b its file reference (a [`CLS_FILE_REF`]) that Bitwig finds it by.
const CLS_SAMPLE_FILE: u32 = 0x4a6;
const F_IN_PROJECT: u32 = 0xd3a;
const F_SAMPLE_FILE_REF: u32 = 0xd3b;
const CLS_HARDWARE_IO: u32 = 0x461;
// Fields.
pub(super) const F_DEVICE_NAME: u32 = 0x9a;
/// On a device's definition: 0 when it's switched off with its power button.
const F_DEVICE_ON: u32 = 0xa3;
/// Before Bitwig 6: one automated setting's curve, in a track's old timeline (0x15d) list 0x239.
const CLS_OLD_CURVE: u32 = 0x122;
const F_OLD_CURVES: u32 = 0x239;
const F_OLD_CURVE_TARGET: u32 = 0x4cc;
const F_OLD_CURVE_POINTS: u32 = 0x48e;
const F_OLD_POINT_VALUE: u32 = 0x28f;
/// An on/off setting's point (class 0x7d) has a yes or no here instead.
const F_OLD_POINT_ON: u32 = 0x12e;
const F_DEVICE_VENDOR: u32 = 0x9b;
pub(super) const F_DEVICE_CATEGORY: u32 = 0x9c;
/// What a device is: 0 an audio effect, 1 a note effect, 2 an instrument (as Bitwig 6.1 saves it, on its own devices
/// and on plugins alike).
const F_DEVICE_KIND: u32 = 0x9d;
pub(super) const F_DEVICE_PRESET: u32 = 0x12de;
const F_PLUGIN_STATE: u32 = 0xbe5;
pub(super) const F_TEMPO: u32 = 0x2c8;
const F_TRACK_NAME: u32 = 0x15b;
pub(super) const F_START: u32 = 0x2af;
pub(super) const F_DURATION: u32 = 0x26;
pub(super) const F_VELOCITY: u32 = 0xef;
/// On a clip or a note: 1 when it's muted.
const F_MUTED: u32 = 0x10f8;
pub(super) const F_PITCH: u32 = 0xee;
pub(super) const F_NOTES: u32 = 0x21f;
pub(super) const F_FILE_PATH: u32 = 0x3b;
const F_HARDWARE_NAME: u32 = 0x11a7;
// The track tree: the root's project group holds tracks (and groups of tracks) in one list, effect tracks in another
// and the master in a third field. The "structure" metadata mirrors it with the names Bitwig shows.
pub(super) const F_PROJECT_GROUP: u32 = 0x4dd;
pub(super) const F_GROUP_TRACKS: u32 = 0x4de;
pub(super) const F_GROUP_EFFECT_TRACKS: u32 = 0x4df;
pub(super) const F_MASTER_TRACK: u32 = 0x4e0;
const F_STRUCT_ROOT: u32 = 0xad2;
const F_STRUCT_TRACKS: u32 = 0xace;
const F_STRUCT_EFFECT_TRACKS: u32 = 0xacf;
const F_STRUCT_NAME: u32 = 0xad1;

/// Bitwig's note clips count in ticks of this many to a beat.
const PPQ: u16 = 960;

const INSTRUMENTS: &[&str] = &[
    "Polymer",
    "Phase-4",
    "Polysynth",
    "FM-4",
    "Sampler",
    "E-Kick",
    "E-Snare",
    "E-Hat",
    "E-Clap",
    "E-Cowbell",
    "E-Tom",
    "Drum Machine",
    "Organ",
    "Poly Grid",
    "Wavetable",
    "Instrument Layer",
    "Instrument Selector",
    "HW Instrument",
];

const EFFECTS: &[&str] = &[
    "EQ+",
    "EQ-2",
    "EQ-5",
    "EQ-DJ",
    "Filter+",
    "Delay+",
    "Delay-1",
    "Delay-2",
    "Delay-4",
    "Reverb",
    "Convolution",
    "Compressor",
    "Compressor+",
    "Dynamics",
    "Transient Control",
    "Peak Limiter",
    "Chorus",
    "Chorus+",
    "Flanger",
    "Flanger+",
    "Phaser",
    "Phaser+",
    "Distortion",
    "Saturator",
    "Bit-8",
    "Amp",
    "Treemonster",
    "Tool",
    "Spectral Split",
    "Multiband FX-2",
    "Multiband FX-3",
    "FX Grid",
    "FX Layer",
    "FX Selector",
    "Freq Shifter",
    "Pitch Shifter",
    "Resonator Bank",
    "Ladder",
    "Sweep",
    "Fuzz",
    "Over",
    "Heat",
    "Rotary",
    "Mid-Side Split",
    "Gate",
    "Expander",
    "De-Esser",
    "Ring-Mod",
    "Comb",
    "Tape",
    "Pitch Echo",
    "Frequency Shifter+",
];

const NOTE_EFFECTS: &[&str] = &[
    "Arpeggiator",
    "Note Echo",
    "Note Latch",
    "Multi-Note",
    "Note Length",
    "Quantize",
    "Note Harmonizer",
    "Ricochet",
    "Key Filter",
    "Note Filter",
    "Velocity Curve",
    "Transposition Map",
    "Micro-pitch",
    "Note Grid",
];

/// Device categories that make a plugin an instrument (letter case aside).
const INSTRUMENT_CATEGORIES: &[&str] =
    &["Synth", "Instrument", "Drum Kit", "Drum", "Drums", "Sampler", "Organ", "Piano", "Hardware"];

/// Device categories that plainly make a plugin an audio effect (letter case aside): Bitwig's "Audio FX" and its
/// effects' own ("EQ", "Delay"), and the effect categories a VST3 plugin gives itself ("Fx|Reverb" and the like).
const EFFECT_CATEGORIES: &[&str] = &[
    "Audio FX",
    "FX",
    "Effect",
    "Analyzer",
    "Analysis",
    "Delay",
    "Distortion",
    "Dynamics",
    "EQ",
    "Filter",
    "Mastering",
    "Mixing",
    "Modulation",
    "Pitch Shift",
    "Restoration",
    "Reverb",
    "Spatial",
    "Spectral",
    "Surround",
    "Tools",
    "Utility",
];

fn is_instrument_category(category: &str) -> bool {
    INSTRUMENT_CATEGORIES.iter().any(|c| c.eq_ignore_ascii_case(category))
}

/// A decoded project, with its tracks' names worked out once for everything read from it.
pub struct Project {
    pub doc: Document,
    names: TrackNames,
}

impl Project {
    pub fn new(doc: Document) -> Project {
        let names = track_names(&doc);
        Project { doc, names }
    }

    /// The file's bytes, a project or not: decoded when it's Bitwig's (moved into the document, not copied).
    pub fn open(raw: Vec<u8>) -> Result<Project, Vec<u8>> {
        if !super::is_bitwig(&raw) {
            return Err(raw);
        }
        Ok(Project::new(decode(raw).map_err(|_| Vec::new())?))
    }

    /// The note clips: see [`extract_midi`].
    pub fn midi(&self) -> Vec<MidiClip> {
        extract_midi(&self.doc, &self.names)
    }

    /// The plugin states: see [`extract_presets`].
    pub fn presets(&self) -> Vec<PresetBlob> {
        extract_presets(&self.doc, &self.names)
    }

    /// [`Project::midi`], each clip with the track it's on.
    pub fn midi_on_tracks(&self) -> Vec<(Option<OnTrack>, MidiClip)> {
        midi_on_tracks(&self.doc, &self.names)
    }

    /// [`Project::presets`], each with the track it's on.
    pub fn presets_on_tracks(&self) -> Vec<(Option<OnTrack>, PresetBlob)> {
        presets_on_tracks(&self.doc, &self.names)
    }
}

/// Reads what's in a Bitwig project. A file that isn't one is listed with what's wrong with it, not an error; only a
/// file that can't be read from disk is. The file is held in memory once.
pub fn read(path: &Path) -> std::io::Result<ProjectInfo> {
    let info = match Project::open(std::fs::read(path)?) {
        Ok(project) => read_project(Some(&project), &project.doc.raw, path, &plugins::is_always_known),
        Err(raw) => read_project(None, &raw, path, &plugins::is_always_known),
    };
    Ok(info)
}

/// [`read`] for a file already in memory that lives at `path` (the folders beside it hold its audio).
pub fn read_from(raw: &[u8], path: &Path) -> ProjectInfo {
    let project = decode(raw).ok().map(Project::new);
    read_project(project.as_ref(), raw, path, &plugins::is_always_known)
}

/// [`read_from`] for a project already decoded (`None` when the file isn't Bitwig's); `raw` is the file's bytes.
/// `known` says whether a name is a plugin installed on this PC: only the text scan needs it, as it can't tell a
/// plugin's name from any other text otherwise.
pub fn read_project(project: Option<&Project>, raw: &[u8], path: &Path, known: &dyn Fn(&str) -> bool) -> ProjectInfo {
    let doc = project.map(|p| &p.doc);
    let mut info = ProjectInfo::new(DAW);
    let dir = path.parent().unwrap_or(Path::new("."));
    let used_files = doc.map(|d| d.meta_strings("used_files")).unwrap_or_default();
    let collected = || used_files.iter().flat_map(|f| collected_names(f)).map(|n| n.to_lowercase()).collect();

    match project {
        Some(p) if p.doc.root.is_some() && p.doc.body_error.is_none() => {
            read_decoded(p, &path.to_string_lossy(), &collected(), &mut info)
        }
        _ => {
            let collected = doc.map(|_| collected());
            let save = path.to_string_lossy();
            let why = doc.and_then(|d| d.body_error.as_deref());
            text_scan(raw, (dir, &save), &mut info, why, collected.as_ref(), known)
        }
    }

    if let Some(d) = doc {
        if !d.meta_str("application_version_name").is_empty() {
            info.version = d.meta_str("application_version_name").to_owned();
        }
        if !d.meta_str("title").is_empty() {
            info.title = d.meta_str("title").to_owned();
        }
        for f in &used_files {
            if textscan::is_audio_path(f) || plugins::ends_with_ignore_case(f, ".multisample") {
                info.samples.push(paths::full_path(dir, f));
            }
        }
    }

    add_project_folder_audio(dir, &mut info);
    info.dedupe()
}

/// The object a field holds (following a reference), as the C# reader's `Obj`: not a named one, as
/// [`Document::field_obj`] also gives.
pub(super) fn field_obj(doc: &Document, of: ObjId, id: u32) -> Option<ObjId> {
    match doc.obj(of).get(id)? {
        Value::Obj(s) | Value::BareRef(s) => doc.resolve(*s),
        _ => None,
    }
}

fn ids(doc: &Document) -> impl Iterator<Item = ObjId> + '_ {
    (0..doc.objects.len() as u32).map(ObjId)
}

fn read_decoded(project: &Project, save: &str, collected: &HashSet<String>, info: &mut ProjectInfo) {
    let doc = &project.doc;
    info.confidence = Confidence::Partial;

    let file_refs = || ids(doc).filter(|&o| doc.obj(o).class == CLS_FILE_REF).map(|o| doc.obj(o).str(F_FILE_PATH));
    // Each plugin file with the plugin's name from it.
    let plugin_paths: Vec<(String, &str)> =
        file_refs().filter(|p| textscan::is_plugin_path(p)).map(|p| (plugins::name_from_path(p), p)).collect();

    for o in &doc.objects {
        if o.class == CLS_TEMPO
            && info.tempo.is_none()
            && let Some(bpm) = o.num(F_TEMPO)
            && (10.0..=999.0).contains(&bpm)
        {
            info.tempo = Some(bpm);
        }

        if !o.has(F_DEVICE_NAME) || !o.has(F_DEVICE_VENDOR) {
            continue;
        }
        let (name, vendor) = (o.str(F_DEVICE_NAME), o.str(F_DEVICE_VENDOR));
        if name.is_empty() {
            continue;
        }
        if o.class == CLS_BITWIG_DEVICE {
            let kind = listed_kind(o);
            info.plugins.push(plugin(name, "Bitwig", kind, "Native", ""));
        } else if matches!(o.class, CLS_VST3_PLUGIN | CLS_VST2_PLUGIN) || o.has(F_PLUGIN_STATE) {
            let file = plugin_paths.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or("", |(_, p)| *p);
            let format = match o.class {
                CLS_VST3_PLUGIN => "VST3",
                CLS_VST2_PLUGIN => "VST2",
                _ => plugins::format_from_path(file),
            };
            let kind = listed_kind(o);
            info.plugins.push(plugin(name, vendor, kind, format, file));
        }
    }

    let names = &project.names;
    info.tracks.extend(names.names.iter().filter(|(t, _)| Some(*t) != names.master).map(|(_, n)| n.clone()));

    let mut hardware: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for o in doc.objects.iter().filter(|o| o.class == CLS_HARDWARE_IO) {
        let name = o.str(F_HARDWARE_NAME);
        if !name.is_empty() && seen.insert(name.to_lowercase()) {
            hardware.push(name.to_owned());
        }
    }
    hardware.sort_by(|a, b| culture_order(a, b));
    if !hardware.is_empty() {
        info.details.insert("Hardware I/O".into(), hardware.join(", "));
    }
    info.hardware.extend(hardware);

    // Audio referenced by its full path. Bitwig also keeps where every file it collected into the project folder came
    // from; the copies are listed in `used_files`, so an original only counts when the project has no copy of it. That
    // goes by its name, except where the sample file itself says the project keeps no copy of it ([`kept_outside`]):
    // that one is always listed, as the file by the same name in the project is another one (this song's own
    // "Kick-2.wav" beside the "Kick-2.wav" it plays from another project's folder). Hidden by its name, Space didn't
    // know the other project's sample was in use, and could offer to bin it (the review of Dec 2026, ZC#0). In a save
    // that doesn't say (one from an older Bitwig, perhaps), one in another project's folder counts: at worst the
    // project has a copy of it, and that sample is kept for nothing.
    let played_from_outside: HashSet<ObjId> = ids(doc)
        .filter(|&o| doc.obj(o).class == CLS_SAMPLE_FILE)
        .filter_map(|o| {
            let r = doc.field_obj(o, F_SAMPLE_FILE_REF)?;
            let outside =
                kept_outside(doc.obj(o)).unwrap_or_else(|| in_another_project(save, doc.obj(r).str(F_FILE_PATH)));
            outside.then_some(r)
        })
        .collect();
    for o in ids(doc).filter(|&o| doc.obj(o).class == CLS_FILE_REF) {
        let f = doc.obj(o).str(F_FILE_PATH);
        if textscan::is_audio_path(f)
            && paths::is_absolute(f)
            && (played_from_outside.contains(&o) || !collected.contains(&paths::file_name(f).to_lowercase()))
        {
            info.samples.push(f.to_owned());
        }
    }

    // A multisample a sample file finds outside the project folder by its full path (its place in the project, 0xd3a,
    // empty; the path in its file reference, 0xd3b): Bitwig leaves one it didn't collect out of `used_files`, so a save
    // can use another project's copy this way (the whole-app review of 19 Nov, FS-5). Only that reference counts, not
    // the places it was found before (0x15), which hold old paths.
    for f in ids(doc).filter(|&o| doc.obj(o).class == CLS_SAMPLE_FILE) {
        let Some(r) = doc.field_obj(f, F_SAMPLE_FILE_REF) else { continue };
        let p = doc.obj(r).str(F_FILE_PATH);
        if !(plugins::ends_with_ignore_case(p, ".multisample") && paths::is_absolute(p)) {
            continue;
        }
        // A save without the field (one from an older Bitwig, perhaps): outside unless the path is in this project's
        // own multi-samples folder, by the folder's name (the drive may have had another letter then).
        if kept_outside(doc.obj(f)).unwrap_or_else(|| !in_own_multisamples(save, p)) {
            info.samples.push(p.to_owned());
        }
    }

    let notes = doc.objects.iter().filter(|o| o.class == CLS_NOTE).count();
    info.details.insert("Notes".into(), notes.to_string());
    info.can_extract_midi = notes > 0;

    let zip = zip_entries(doc);
    // The header says plugin settings are stored after the body, but they're missing or won't open (a save
    // interrupted while Bitwig wrote them, or a file cut short).
    if doc.has_zip && zip.is_none() {
        info.warnings.push(ZIP_DAMAGED.to_owned());
    }
    let states = zip.map_or(0, |z| z.names.iter().filter(|n| n.starts_with(STATES)).count());
    if states > 0 {
        info.details.insert("Stored plugin states".into(), states.to_string());
    }
    info.can_extract_presets = states > 0;
}

fn plugin(name: &str, vendor: &str, kind: PluginKind, format: &str, path: &str) -> PluginRef {
    PluginRef {
        name: name.to_owned(),
        vendor: vendor.to_owned(),
        kind,
        format: format.to_owned(),
        path: path.to_owned(),
        id: String::new(),
    }
}

/// Text in about the order .NET's default comparer puts it (as the C# app sorts hardware names): spaces and
/// punctuation before digits, digits before letters, and letters whatever their case. (Names differing only in case
/// are listed once.)
fn culture_order(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |s: &str| -> Vec<(u8, char)> {
        s.chars()
            .flat_map(char::to_lowercase)
            .map(|c| match c {
                c if c.is_alphabetic() => (2, c),
                c if c.is_numeric() => (1, c),
                c => (0, c),
            })
            .collect()
    };
    key(a).cmp(&key(b)).then_with(|| b.cmp(a))
}

/// Whether a sample file ([`CLS_SAMPLE_FILE`]) says the project keeps no copy of it: its place in the project (0xd3a) is
/// empty, or a full path (that field only ever names a place inside the project's folder, so a full path says nothing
/// is there). None when the save doesn't have the field, so it can't be told.
fn kept_outside(file: &Object) -> Option<bool> {
    match file.get(F_IN_PROJECT) {
        Some(Value::Str(place)) => Some(place.as_str().is_empty() || paths::is_absolute(place.as_str())),
        _ => None,
    }
}

/// Where a save says each file it keeps in its own folder was copied from: for each sample file ([`CLS_SAMPLE_FILE`])
/// with a place inside the project's folder (0xd3a, "samples/Air Trumpets-2.wav"), that place and the full path in its
/// file reference (0xd3b), which Bitwig keeps pointing at the file it copied ("C:\ProgramData\Loopmasters\Khords\…
/// \Air Trumpets.wav"; Solomon's Nuero garage 7, 26 Nov 2026). Only full paths; each pair once. It doesn't say the
/// file is still there, nor that it's the same: whoever uses it checks both.
pub fn copied_from(doc: &Document) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = ids(doc)
        .filter(|&o| doc.obj(o).class == CLS_SAMPLE_FILE)
        .filter_map(|f| {
            let inside = doc.obj(f).str(F_IN_PROJECT);
            let r = doc.field_obj(f, F_SAMPLE_FILE_REF)?;
            let from = doc.obj(r).str(F_FILE_PATH);
            (!inside.is_empty() && paths::is_absolute(from)).then(|| (inside.to_owned(), from.to_owned()))
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Whether a multisample's full path is in the project's own `multi-samples` folder. `save` is the save's full path,
/// with either separator.
fn in_own_multisamples(save: &str, path: &str) -> bool {
    kept_in(path, &["multi-samples"]).is_some_and(|project| is_own_folder(save, project))
}

/// Whether a full path is in a folder another project keeps its files in ("…\Other Song\samples\Kick.wav").
fn in_another_project(save: &str, path: &str) -> bool {
    paths::is_absolute(path) && kept_in(path, &PROJECT_FOLDERS).is_some_and(|project| !is_own_folder(save, project))
}

/// The name of the project folder a file is kept in, when it's straight in one of these folders of it.
fn kept_in<'a>(path: &'a str, folders: &[&str]) -> Option<&'a str> {
    let mut above = path.rsplit(['/', '\\']).skip(1);
    let (inside, project) = (above.next()?, above.next()?);
    folders.iter().any(|f| f.eq_ignore_ascii_case(inside)).then_some(project)
}

/// Whether a project folder of this name is the save's own (the one it's in, or the one above Bitwig's `auto-backups`).
/// Only the name is compared: the drive may have had another letter then.
fn is_own_folder(save: &str, project: &str) -> bool {
    let mut above = save.rsplit(['/', '\\']).skip(1);
    let own = match above.next() {
        Some(n) if n.eq_ignore_ascii_case("auto-backups") => above.next(),
        n => n,
    };
    own.is_some_and(|o| o.to_lowercase() == project.to_lowercase())
}

/// The names a file collected into the project can have had before: its own, and its name without each "-2" style
/// ending Bitwig adds when the name is taken ("Snare.wav" collected as "Snare-2.wav"). Only the copy's endings are
/// taken off, so collecting "Kick-01.wav" doesn't hide an original "Kick-02.wav".
pub fn collected_names(copy: &str) -> Vec<String> {
    let name = paths::file_name(copy);
    let ext = paths::extension(name);
    let mut stem = &name[..name.len() - ext.len()];
    let mut out = vec![name.to_owned()];
    while let Some(dash) = stem.rfind('-')
        && dash + 1 < stem.len()
        && stem[dash + 1..].bytes().all(|b| b.is_ascii_digit())
    {
        stem = &stem[..dash];
        out.push(format!("{stem}{ext}"));
    }
    out
}

/// What a device is (a plugin's or one of Bitwig's own), as Bitwig saved it: its kind field ([`saved_kind`]), else
/// its category where that says plainly ([`category_kind`]); `Unknown` when neither does.
pub fn device_kind(device: &Object) -> PluginKind {
    match saved_kind(device) {
        PluginKind::Unknown => category_kind(device),
        kind => kind,
    }
}

/// What a device's kind field says it is (Bitwig 6.1 saves one on its own devices and on plugins alike); `Unknown`
/// when it has none (an older save) or one no Bitwig saves.
pub fn saved_kind(device: &Object) -> PluginKind {
    match device.num(F_DEVICE_KIND) {
        Some(2.0) => PluginKind::Instrument,
        Some(1.0) => PluginKind::NoteEffect,
        Some(0.0) => PluginKind::Effect,
        _ => PluginKind::Unknown,
    }
}

/// What a device's category says it is, only where it says so plainly: an instrument's, "Note FX", or an effect's
/// ([`EFFECT_CATEGORIES`]). `Unknown` for any other (a category a plugin names itself), rather than a guess: only
/// [`listed_kind`], which must say something, calls any other an effect.
pub fn category_kind(device: &Object) -> PluginKind {
    let category = device.str(F_DEVICE_CATEGORY).trim();
    if category.is_empty() {
        PluginKind::Unknown
    } else if is_instrument_category(category) {
        PluginKind::Instrument
    } else if category.eq_ignore_ascii_case("Note FX") {
        PluginKind::NoteEffect
    } else if EFFECT_CATEGORIES.iter().any(|c| c.eq_ignore_ascii_case(category)) {
        PluginKind::Effect
    } else {
        PluginKind::Unknown
    }
}

/// What a device is, where something must be said (a project's plugin list, and which device plays a track): its kind
/// field ([`saved_kind`]), else what its category says (or the name of one of Bitwig's own), else an effect. The kind
/// field comes first because a plugin names its own category: a synth filed under "Generator" was listed as an effect
/// (the whole-app review of Dec 2026, ZF#5).
pub(super) fn listed_kind(device: &Object) -> PluginKind {
    match saved_kind(device) {
        PluginKind::Unknown if device.class == CLS_BITWIG_DEVICE => {
            bitwig_kind(device.str(F_DEVICE_NAME), device.str(F_DEVICE_CATEGORY))
        }
        PluginKind::Unknown if is_instrument_category(device.str(F_DEVICE_CATEGORY)) => PluginKind::Instrument,
        PluginKind::Unknown => PluginKind::Effect,
        kind => kind,
    }
}

fn bitwig_kind(name: &str, category: &str) -> PluginKind {
    if INSTRUMENTS.contains(&name) || is_instrument_category(category) {
        PluginKind::Instrument
    } else if NOTE_EFFECTS.contains(&name) || category.eq_ignore_ascii_case("Note FX") {
        PluginKind::NoteEffect
    } else {
        PluginKind::Effect
    }
}

/// The tracks in a group's list and every list inside them, in order, each once.
fn walk(start: Vec<ObjId>, inside: impl Fn(ObjId) -> Vec<ObjId>) -> Vec<ObjId> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    // What's left of each list being walked, last first.
    let mut stack = vec![start.into_iter().rev().collect::<Vec<_>>()];
    while let Some(left) = stack.last_mut() {
        let Some(t) = left.pop() else {
            stack.pop();
            continue;
        };
        // A group listed inside itself would go round for ever.
        if seen.insert(t) {
            out.push(t);
            stack.push(inside(t).into_iter().rev().collect());
        }
    }
    out
}

struct TrackTree<T> {
    tracks: Vec<T>,
    effect_tracks: Vec<T>,
}

fn body_tracks(doc: &Document) -> (TrackTree<ObjId>, Option<ObjId>) {
    let Some(project) = doc.root.and_then(|r| field_obj(doc, r, F_PROJECT_GROUP)) else {
        return (TrackTree { tracks: Vec::new(), effect_tracks: Vec::new() }, None);
    };
    let tracks = walk(doc.field_list(project, F_GROUP_TRACKS), |g| doc.field_list(g, F_GROUP_TRACKS));
    let tree = TrackTree { tracks, effect_tracks: doc.field_list(project, F_GROUP_EFFECT_TRACKS) };
    (tree, field_obj(doc, project, F_MASTER_TRACK))
}

/// Each automated setting's values in a save from before Bitwig 6, which keeps them on the track itself: its old
/// timeline (0x15d) lists one curve (class 0x122) a setting in 0x239, with 0x4cc what it moves and 0x48e.0x21f its
/// points, 0x28f each one's value (0x12e on or off for an on/off setting) (found on Solomon's Bitwig 4.3 to 5.3 saves, 27 Nov 2026; Bitwig 6 has lanes in
/// 0x2dc9 instead, read by [`super::arrangement`]). Nested tracks have theirs the same way.
pub(crate) fn old_automation(doc: &Document) -> Vec<Vec<f64>> {
    ids(doc)
        .filter(|&o| {
            let object = doc.obj(o);
            object.class == CLS_OLD_CURVE && object.has(F_OLD_CURVE_TARGET)
        })
        // Only the curves a track's old timeline lists: the same class elsewhere is something else's.
        .filter(|&o| doc.ancestor(o, |p, _| doc.field_list(p, F_OLD_CURVES).contains(&o)).is_some())
        .map(|o| {
            doc.field_obj(o, F_OLD_CURVE_POINTS)
                .map(|list| {
                    doc.field_list(list, F_NOTES)
                        .into_iter()
                        .filter_map(|p| doc.obj(p).num(F_OLD_POINT_VALUE).or_else(|| doc.obj(p).num(F_OLD_POINT_ON)))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect()
}

/// The project's mixer for its shape ([`crate::shape`]): each track's effects (a group's own count too, as it's mixed
/// like a track), the effect (send) tracks, and the master's effects, each in the order the file has them. A device in
/// a chain or layer inside a track counts for that track. Instruments and note effects are left out, and so is a
/// deactivated track, with all on it, and every track in a deactivated group: no sound goes through it.
pub(crate) fn chains(doc: &Document) -> crate::shape::Chains {
    let (body, master) = body_tracks(doc);
    // Each group comes before the tracks in it, so what's off is passed down as they're met.
    let mut off: HashSet<ObjId> = HashSet::new();
    for &t in &body.tracks {
        if off.contains(&t) || super::arrangement::switched_off(doc, t).0 {
            off.insert(t);
            off.extend(doc.field_list(t, F_GROUP_TRACKS));
        }
    }
    let active: Vec<ObjId> = body.tracks.iter().copied().filter(|t| !off.contains(t)).collect();
    let at: HashMap<ObjId, usize> = active.iter().enumerate().map(|(i, &t)| (t, i)).collect();
    let sends: HashSet<ObjId> = body.effect_tracks.iter().copied().collect();
    let all: HashSet<ObjId> = body.tracks.iter().chain(&body.effect_tracks).chain(&master).copied().collect();
    let mut chains =
        crate::shape::Chains { tracks: vec![Vec::new(); active.len()], sends: sends.len() as u32, master: Vec::new() };
    for o in ids(doc) {
        let object = doc.obj(o);
        if !object.has(F_DEVICE_NAME) || !matches!(object.class, CLS_BITWIG_DEVICE | CLS_VST3_PLUGIN | CLS_VST2_PLUGIN)
        {
            continue;
        }
        if matches!(device_kind(object), PluginKind::Instrument | PluginKind::NoteEffect) {
            continue;
        }
        // A device switched off with its power button does nothing to the sound: Solomon's template keeps a limiter
        // on the master, usually off, so counting it would make every song look finished.
        if object.num(F_DEVICE_ON) == Some(0.0) {
            continue;
        }
        let name = object.str(F_DEVICE_NAME);
        if name.is_empty() {
            continue;
        }
        let Some(track) = doc.ancestor(o, |p, _| all.contains(&p)) else { continue };
        if Some(track) == master {
            chains.master.push(name.to_owned());
        } else if let Some(list) = at.get(&track).and_then(|&i| chains.tracks.get_mut(i)) {
            list.push(name.to_owned());
        }
    }
    // A group with no effects of its own only gathers its tracks: not a mixer track to count.
    let mut i = 0;
    chains.tracks.retain(|list| {
        let group = active.get(i).is_some_and(|&t| !doc.field_list(t, F_GROUP_TRACKS).is_empty());
        i += 1;
        !(group && list.is_empty())
    });
    chains
}

/// The names Bitwig shows for the tracks, from the "structure" summary in the metadata.
fn structure_names(doc: &Document) -> Option<TrackTree<String>> {
    let Some(Value::Blob(blob)) = doc.meta("structure") else { return None };
    let s = decode(blob.bytes()).ok()?;
    let project = s.root.and_then(|r| field_obj(&s, r, F_STRUCT_ROOT))?;
    if s.body_error.is_some() {
        return None;
    }
    let name = |t: ObjId| s.obj(t).str(F_STRUCT_NAME).to_owned();
    let tracks = walk(s.field_list(project, F_STRUCT_TRACKS), |g| s.field_list(g, F_STRUCT_TRACKS));
    Some(TrackTree {
        tracks: tracks.into_iter().map(name).collect(),
        effect_tracks: s.field_list(project, F_STRUCT_EFFECT_TRACKS).into_iter().map(name).collect(),
    })
}

/// Names for tracks, groups, effect tracks and the master, in the order they're named.
pub struct TrackNames {
    names: Vec<(ObjId, String)>,
    at: HashMap<ObjId, usize>,
    master: Option<ObjId>,
}

/// The track something in a project is on. Two tracks can have the same name (Bitwig names a track after its first
/// device, so two Serum tracks are both "Serum"): the number says which one it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnTrack {
    /// The track's place among the project's tracks, from 0. It's the same for everything read from one [`Project`].
    pub number: usize,
    pub name: String,
}

/// What something that isn't on a track is said to be on.
const NO_TRACK: &str = "Project";

impl TrackNames {
    /// Names a track, or renames it in its place when it's named already.
    fn set(&mut self, t: ObjId, name: String) {
        match self.at.get(&t) {
            Some(&i) => {
                if let Some((_, named)) = self.names.get_mut(i) {
                    *named = name;
                }
            }
            None => {
                self.at.insert(t, self.names.len());
                self.names.push((t, name));
            }
        }
    }

    /// A track's name, when it has one.
    pub(super) fn get(&self, t: ObjId) -> Option<&str> {
        self.names.get(*self.at.get(&t)?).map(|(_, name)| name.as_str())
    }

    /// The track `o` is on, when it's on one.
    fn track_of(&self, doc: &Document, o: ObjId) -> Option<OnTrack> {
        let track = doc.ancestor(o, |p, _| self.at.contains_key(&p))?;
        let number = *self.at.get(&track)?;
        let (_, name) = self.names.get(number)?;
        Some(OnTrack { number, name: name.clone() })
    }
}

/// Display names for tracks, groups, effect tracks and the master. Uses Bitwig's own names when the structure
/// metadata lines up; otherwise the track's name, else (as Bitwig does) its first device's preset or the device itself.
pub fn track_names(doc: &Document) -> TrackNames {
    let (body, master) = body_tracks(doc);
    let shown = structure_names(doc);
    let all: HashSet<ObjId> = body.tracks.iter().chain(&body.effect_tracks).chain(&master).copied().collect();

    let mut device_names: HashMap<ObjId, &str> = HashMap::new();
    for o in ids(doc) {
        let object = doc.obj(o);
        if !object.has(F_DEVICE_NAME) || !matches!(object.class, CLS_BITWIG_DEVICE | CLS_VST3_PLUGIN | CLS_VST2_PLUGIN)
        {
            continue;
        }
        let Some(track) = doc.ancestor(o, |p, _| all.contains(&p)) else { continue };
        if device_names.contains_key(&track) {
            continue;
        }
        let preset = object.str(F_DEVICE_PRESET);
        let name = if preset.is_empty() { object.str(F_DEVICE_NAME) } else { preset };
        if !name.is_empty() {
            device_names.insert(track, name);
        }
    }

    let mut names = TrackNames { names: Vec::new(), at: HashMap::new(), master };
    let mut name = |tracks: &[ObjId], display: Option<&Vec<String>>, fallback: &str| {
        let display = display.filter(|d| d.len() == tracks.len());
        for (i, &t) in tracks.iter().enumerate() {
            let own = doc.obj(t).str(F_TRACK_NAME);
            let name = match display.and_then(|d| d.get(i)).map(String::as_str) {
                Some(shown) if !shown.is_empty() => shown.to_owned(),
                _ if !own.is_empty() => own.to_owned(),
                _ => match device_names.get(&t) {
                    Some(device) => (*device).to_owned(),
                    None => format!("{fallback} {}", i + 1),
                },
            };
            names.set(t, name);
        }
    };
    name(&body.tracks, shown.as_ref().map(|s| &s.tracks), "Track");
    name(&body.effect_tracks, shown.as_ref().map(|s| &s.effect_tracks), "FX");
    if let Some(m) = master {
        names.set(m, "Master".into());
    }
    names
}

/// One MIDI clip per Bitwig note clip, named after its track ("Bass 1", "Bass 2"...). Nothing for a file that didn't
/// decode cleanly. A muted note is left out, as in FL Studio's (MIDI has none); a muted clip is still one, as an FL
/// pattern muted in the playlist is: a part you muted in the song is still a part.
pub fn extract_midi(doc: &Document, names: &TrackNames) -> Vec<MidiClip> {
    midi_on_tracks(doc, names).into_iter().map(|(_, clip)| clip).collect()
}

/// [`extract_midi`], each clip with the track it's on.
fn midi_on_tracks(doc: &Document, names: &TrackNames) -> Vec<(Option<OnTrack>, MidiClip)> {
    if doc.root.is_none() || doc.body_error.is_some() {
        return Vec::new();
    }
    // Each clip's track and notes, in the order the clips are first reached.
    let mut clips: Vec<(Option<OnTrack>, Vec<NoteEvent>)> = Vec::new();
    let mut clip_at: HashMap<ObjId, usize> = HashMap::new();
    for lane in ids(doc).filter(|&o| doc.obj(o).class == CLS_KEY_LANE) {
        let Some(pitch) = doc.obj(lane).num(F_PITCH) else { continue };
        let clip = doc.ancestor(lane, |_, a| a.class == CLS_CLIP).or(doc.obj(lane).parent.map(|(p, _)| p));
        let Some(clip) = clip else { continue };
        let at = *clip_at.entry(clip).or_insert_with(|| {
            clips.push((names.track_of(doc, lane), Vec::new()));
            clips.len() - 1
        });
        let Some((_, notes)) = clips.get_mut(at) else { continue };
        for note in doc.field_list(lane, F_NOTES) {
            let n = doc.obj(note);
            if n.class != CLS_NOTE || n.num(F_MUTED).is_some_and(|m| m > 0.0) {
                continue;
            }
            let start = n.num(F_START).unwrap_or(0.0);
            let length = n.num(F_DURATION).unwrap_or(0.25);
            let velocity = n.num(F_VELOCITY).unwrap_or(0.8);
            let ppq = PPQ as f64;
            notes.push(NoteEvent {
                start: (start.max(0.0) * ppq).round_ties_even() as i64,
                length: ((length * ppq).round_ties_even() as i64).max(1),
                key: (pitch as i32).clamp(0, 127) as u8,
                velocity: crate::model::velocity::from_unit(velocity),
                muted: false,
                step: false,
                attribute: NoteAttribute::NONE,
            });
        }
    }

    let mut out = Vec::new();
    let mut per_track: HashMap<String, u32> = HashMap::new();
    for (on, mut notes) in clips {
        if notes.is_empty() {
            continue;
        }
        let track = on.as_ref().map_or(NO_TRACK, |t| t.name.as_str());
        let n = per_track.entry(track.to_lowercase()).or_insert(0);
        *n += 1;
        let mut clip = MidiClip { name: format!("{track} {n}"), ppq: PPQ, ..MidiClip::default() };
        notes.sort_by_key(|x| (x.start, x.key));
        clip.track(track).extend(notes);
        out.push((on, clip));
    }
    out
}

/// Where Bitwig keeps plugin states in a project's zip.
const STATES: &str = "plugin-states/";

/// A project's zip, opened, with its files' names in the order the zip lists them.
struct Zip<'a> {
    archive: zip::ZipArchive<std::io::Cursor<&'a [u8]>>,
    names: Vec<String>,
}

fn zip_entries(doc: &Document) -> Option<Zip<'_>> {
    let archive = zip::ZipArchive::new(std::io::Cursor::new(doc.zip()?)).ok()?;
    let mut names = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        names.push(archive.name_for_index(i).and_then(Result::ok).map(|n| n.into_owned()).unwrap_or_default());
    }
    Some(Zip { archive, names })
}

/// The plugin states in the project's zip. Bitwig stores them as ordinary preset files (.vstpreset for a VST3, .fxb
/// or .fxp for a VST2), so they load straight into the plugin. Each is named after its track and its preset (or its
/// plugin), and says what its plugin is as its device does ([`device_kind`]). Read even from a file whose objects
/// didn't all decode, as far as they did.
pub fn extract_presets(doc: &Document, names: &TrackNames) -> Vec<PresetBlob> {
    presets_on_tracks(doc, names).into_iter().map(|(_, preset)| preset).collect()
}

/// [`extract_presets`], each with the track it's on.
fn presets_on_tracks(doc: &Document, names: &TrackNames) -> Vec<(Option<OnTrack>, PresetBlob)> {
    let Some(mut zip) = zip_entries(doc) else { return Vec::new() };
    // The device each state belongs to, by its file's name (letter case aside): the first that names it.
    let mut owners: HashMap<String, ObjId> = HashMap::new();
    for o in ids(doc) {
        let state = doc.obj(o).str(F_PLUGIN_STATE);
        if !state.is_empty() {
            owners.entry(state.to_lowercase()).or_insert(o);
        }
    }

    let mut presets = Vec::new();
    for (i, full) in zip.names.iter().enumerate() {
        if !full.starts_with(STATES) {
            continue;
        }
        let Ok(mut entry) = zip.archive.by_index(i) else { continue };
        if entry.size() == 0 {
            continue;
        }
        // A state whose bytes don't come out whole, or that a damaged zip says is gigabytes, is left out, not the
        // rest with it.
        let Some(data) = crate::zipped::read_whole(&mut entry) else { continue };
        let name = paths::entry_name(full);
        let ext = paths::extension(name).to_owned();
        let stem = paths::stem(name);
        let owner = owners.get(&name.to_lowercase()).or_else(|| owners.get(&stem.to_lowercase()));
        presets.push(match owner {
            Some(&owner) => {
                let o = doc.obj(owner);
                let (plugin, preset) = (o.str(F_DEVICE_NAME), o.str(F_DEVICE_PRESET));
                let on = names.track_of(doc, owner);
                let track = on.as_ref().map_or(NO_TRACK, |t| t.name.as_str());
                let shown =
                    if preset.is_empty() { format!("{track} - {plugin}") } else { format!("{track} - {preset}") };
                (on, PresetBlob { kind: device_kind(o), ..PresetBlob::new(&shown, plugin, ext, data) })
            }
            None => (None, PresetBlob::new(stem, "Unknown plugin", ext, data)),
        });
    }
    presets
}

/// Audio in the folders Bitwig keeps beside a project (samples, recordings, audio), and how many bounces it has.
fn add_project_folder_audio(dir: &Path, info: &mut ProjectInfo) {
    for sub in ["samples", "recordings", "audio"] {
        info.samples.extend(files_under(&dir.join(sub)).into_iter().filter(|f| textscan::is_audio_path(f)));
    }
    let bounce = dir.join("bounce");
    if bounce.is_dir() {
        let count = files_under(&bounce).iter().filter(|f| textscan::is_audio_path(f)).count();
        info.details.insert("Bounces".into(), count.to_string());
    }
}

/// Every file in a folder and the folders inside it, a folder's own files before what's in its folders (as .NET lists
/// them). Folders linked in (a shortcut folder, a junction) are gone into too, each once, however they link back.
/// Nothing for a folder that isn't there or can't be read.
fn files_under(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = std::collections::VecDeque::from([dir.to_path_buf()]);
    while let Some(d) = todo.pop_front() {
        // Where it really is, so a link back to a folder already listed isn't listed again.
        if !seen.insert(std::fs::canonicalize(&d).unwrap_or_else(|_| d.clone())) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() || (t.is_symlink() && path.is_dir()) => todo.push_back(path),
                Ok(_) => out.push(path.to_string_lossy().into_owned()),
                Err(_) => {}
            }
        }
    }
    out
}

// ---- When the file can't be decoded: a text scan ----------------------------------------------------------------

/// The folders Bitwig keeps a project's own files in, next to the .bwproject.
pub const PROJECT_FOLDERS: [&str; 6] = ["samples", "recordings", "bounce", "audio", "multi-samples", "wavetables"];

fn text_scan(
    raw: &[u8],
    (dir, save): (&Path, &str),
    info: &mut ProjectInfo,
    why: Option<&str>,
    collected: Option<&HashSet<String>>,
    known: &dyn Fn(&str) -> bool,
) {
    info.confidence = Confidence::Heuristic;
    if !super::is_bitwig(raw) {
        info.warnings.push("The file doesn't start with Bitwig's header, so results may be incomplete.".into());
    }
    let why = why.map(|w| format!(" ({w})")).unwrap_or_default();
    info.warnings.push(format!(
        "This project couldn't be fully decoded{why}, so plugins and samples were found by scanning text inside the \
         file. MIDI and preset extraction aren't available for it."
    ));

    each_blob(raw, |blob| {
        let mut expect_version = false;
        for found in scan_strings(blob) {
            let s = found.trim_matches(['\0', ' ']);
            // The version follows its key, either in the same run of text or as the next one.
            if let Some(v) = version_after_key(s) {
                info.version = v.to_owned();
            } else if expect_version && is_version(s) {
                info.version = s.to_owned();
            }
            expect_version = s.ends_with("application_version_name");
            // A damaged save's multisample by its full path: which text is the one Bitwig opens can't be told here, so
            // each counts (a place it was found before may show as a missing sample), as a save that uses another
            // project's copy must say so (the whole-app review of 19 Nov, FS-5).
            // One collected into the project (by its name) is its own copy, as for audio below.
            if plugins::ends_with_ignore_case(s, ".multisample")
                && let Some(p) = scanned_path(s).filter(|p| paths::is_absolute(p))
                && !collected.is_some_and(|c| c.contains(&paths::file_name(p).to_lowercase()))
                && !in_own_multisamples(save, p)
            {
                info.samples.push(p.to_owned());
            }
            if textscan::is_audio_path(s) {
                // As in a full read, an original that was collected into the project counts once, as its copy; but one
                // in another project's folder may be played from there, which can't be told here, so it counts too.
                if let Some(p) = scanned_path(s) {
                    let original = paths::is_absolute(p);
                    if !original
                        || in_another_project(save, p)
                        || !collected.is_some_and(|c| c.contains(&paths::file_name(p).to_lowercase()))
                    {
                        info.samples.push(if original { p.to_owned() } else { paths::full_path(dir, p) });
                    }
                }
            } else if textscan::is_plugin_path(s) {
                let p = scanned_path(s).unwrap_or(s);
                let (name, format) = (plugins::name_from_path(p), plugins::format_from_path(p));
                info.plugins.push(plugin(&name, "", PluginKind::Unknown, format, p));
            } else if known(s) {
                info.plugins.push(plugin(s, "", plugins::kind_of(s), "", ""));
            } else if INSTRUMENTS.contains(&s) {
                info.plugins.push(plugin(s, "Bitwig", PluginKind::Instrument, "Native", ""));
            } else if EFFECTS.contains(&s) {
                info.plugins.push(plugin(s, "Bitwig", PluginKind::Effect, "Native", ""));
            } else if NOTE_EFFECTS.contains(&s) {
                info.plugins.push(plugin(s, "Bitwig", PluginKind::NoteEffect, "Native", ""));
            }
        }
    });
}

/// "1.2.3", or "5" (`application_version_name\W+(\d+(?:\.\d+)*)`): the version after the key, with something that
/// isn't a letter or digit between them.
fn version_after_key(s: &str) -> Option<&str> {
    const KEY: &str = "application_version_name";
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    for (at, _) in s.match_indices(KEY) {
        let rest = &s[at + KEY.len()..];
        let gap = rest.find(|c: char| is_word(c)).unwrap_or(rest.len());
        if gap == 0 || !rest[gap..].starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let v = &rest[gap..];
        // Digits, then each dot that has digits after it.
        let mut end = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
        while v[end..].starts_with('.') && v[end + 1..].starts_with(|c: char| c.is_ascii_digit()) {
            end += 1 + v[end + 1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len() - end - 1);
        }
        return Some(&v[..end]);
    }
    None
}

/// Digits with at least one dot between them, and nothing else: "6.1".
fn is_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// A path the text scan found, without what was read along with it: Bitwig writes a string's length just before it,
/// and a length that happens to be a readable letter ("D" for 68) joins the text ("DF:\Samples\..."). None for a bare
/// file name: those name the sounds inside a multisample or a Grid's sample list, not files on disk.
fn scanned_path(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    let drive = b.windows(3).position(|w| matches!(w, [d, b':', b'\\' | b'/'] if d.is_ascii_alphabetic()));
    let s = match drive {
        Some(i) if i > 0 => &s[i..],
        _ => {
            let units = s.encode_utf16().count();
            let rest = s.char_indices().nth(1).map_or("", |(i, _)| &s[i..]);
            let first_is_length = units > 2 && s.encode_utf16().next() == Some(((units - 1) & 0xff) as u16);
            let looks_like_path = rest.starts_with('/')
                || rest.starts_with(r"\\")
                || PROJECT_FOLDERS.iter().any(|f| {
                    let r = rest.as_bytes();
                    r.get(f.len()) == Some(&b'/')
                        && r.get(..f.len()).is_some_and(|p| p.eq_ignore_ascii_case(f.as_bytes()))
                });
            if first_is_length && looks_like_path { rest } else { s }
        }
    };
    (s.contains('/') || s.contains('\\')).then_some(s)
}

/// The text in a blob. Bitwig writes a string with a character outside ASCII ("Beyoncé") as UTF-16 (big-endian), with
/// the top bit of its length set; those are read whole first and blanked out, so the plain scan doesn't find pieces of
/// them.
///
/// Each possible string is checked on its bytes, and only one that's kept is made into text. Bytes made to look like
/// one string header after another would still have each checked whole, so the checking stops after a few times the
/// blob's size; any wide strings after that are left to the plain scan.
fn scan_strings(blob: &[u8]) -> Vec<String> {
    let mut bytes = blob.to_vec();
    let mut wide = Vec::new();
    let mut budget = blob.len().saturating_mul(4).saturating_add(1 << 20);
    let mut i = 0;
    while let Some(&[top, zero, high, low]) = bytes.get(i..).and_then(|b| b.first_chunk::<4>()) {
        let chars = (high as usize) << 8 | low as usize;
        let text = bytes.get(i + 4..i + 4 + 2 * chars);
        let Some(text) = text.filter(|_| top == 0x80 && zero == 0 && (4..=4096).contains(&chars)) else {
            i += 1;
            continue;
        };
        let Some(left) = budget.checked_sub(chars) else { break };
        budget = left;
        let units = || text.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c));
        // Mostly ASCII, or else a sample's or plugin's path (told by its ending), and nothing unreadable in it.
        let ascii = units().filter(|&u| u < 0x80).count();
        let path_end = || {
            let tail: String =
                char::decode_utf16(units().skip(chars.saturating_sub(32))).map(|c| c.unwrap_or('\u{FFFD}')).collect();
            textscan::is_audio_path(&tail) || textscan::is_plugin_path(&tail)
        };
        let readable = || char::decode_utf16(units()).all(|c| c.is_ok_and(|c| !c.is_control() && c != '\u{FFFD}'));
        if (ascii * 2 < chars && !path_end()) || !readable() {
            i += 1;
            continue;
        }
        let s: String = char::decode_utf16(units()).map(|c| c.unwrap_or('\u{FFFD}')).collect();
        wide.push(s);
        if let Some(read) = bytes.get_mut(i..i + 4 + 2 * chars) {
            read.fill(0);
        }
        i += 4 + 2 * chars;
    }
    let mut out = textscan::strings(&bytes);
    out.extend(wide);
    out
}

/// How far [`each_blob_within`] goes.
#[derive(Clone, Copy, Debug)]
pub struct BlobLimits {
    /// The most bytes that look like a zlib header to try.
    pub attempts: usize,
    /// The most one stream is unpacked to.
    pub each: u64,
    /// The most all the streams together are unpacked to: made-up streams that each unpack to the most would be
    /// tens of GB to scan.
    pub all: u64,
    /// Whether what a stream gave before it failed is looked through too (a save cut short), and a stream that
    /// unpacked is stepped over, not tried again inside.
    pub thorough: bool,
}

/// The reader's own limits, for a damaged save's text scan.
pub const READER_BLOBS: BlobLimits = BlobLimits { attempts: 200, each: 200_000_000, all: 512_000_000, thorough: false };

/// Hands over the raw file, then each zlib stream inside it (some Bitwig versions keep parts of a project
/// compressed), one at a time, so only one stream is unpacked in memory at once, within [`READER_BLOBS`].
pub fn each_blob(raw: &[u8], scan: impl FnMut(&[u8])) {
    each_blob_within(raw, READER_BLOBS, scan);
}

/// [`each_blob`] within `limits`: false when it stopped short of looking through everything (too many tries, a
/// stream or all of them bigger than allowed), so a caller that must not miss a name can count the file as naming it.
/// Space's check of which Bitwig files still name a copy looks through the streams too (the whole-app review of
/// 19 Nov, FS-24).
pub fn each_blob_within(raw: &[u8], limits: BlobLimits, mut scan: impl FnMut(&[u8])) -> bool {
    let mut left = limits.all;
    scan(raw);
    let mut attempts = 0;
    let mut i = 0;
    while let Some(rest) = raw.get(i..).filter(|r| r.len() > 2) {
        // A zlib header: 0x78, and the two bytes as a number divisible by 31.
        if let [0x78, second, ..] = *rest
            && (0x7800 | second as u32).is_multiple_of(31)
        {
            if attempts >= limits.attempts || left == 0 {
                return false;
            }
            attempts += 1;
            let mut inflated = Vec::new();
            let most = limits.each.min(left);
            let mut decoder = flate2::read::ZlibDecoder::new(rest);
            // Random bytes that happen to look like a zlib header fail in several ways; those are skipped.
            let read = (&mut decoder).take(most).read_to_end(&mut inflated);
            left = left.saturating_sub(inflated.len() as u64);
            if inflated.len() as u64 >= most && limits.thorough {
                return false;
            }
            if (read.is_ok() || limits.thorough) && inflated.len() >= 8 {
                scan(&inflated);
            }
            if limits.thorough && read.is_ok() {
                i += usize::try_from(decoder.total_in()).unwrap_or(1).max(1);
                continue;
            }
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A save from before Bitwig 6: a track's old timeline lists its curves, one moving and one flat; a curve of the
    /// same class that no timeline lists isn't the song's automation.
    #[test]
    fn a_pre_6_saves_automation_curves_are_found_on_its_tracks_old_timeline() {
        use super::super::format::{Object, Slot, Value};
        let mut raw = b"BtWg".to_vec();
        raw.extend_from_slice(format!("000200010000{:08x}{:016x}00", 42, 0).as_bytes());
        let mut doc = super::super::format::decode(raw).unwrap();
        let curve = |doc: &mut Document, values: &[f64]| {
            let points: Vec<Slot> = values
                .iter()
                .map(|&v| {
                    let mut p = Object::new(0x108);
                    p.set(F_OLD_POINT_VALUE, Value::F64(v));
                    Slot::Obj(doc.add(p))
                })
                .collect();
            let mut list = Object::new(0x6e);
            list.set(F_NOTES, Value::List(points));
            let list = doc.add(list);
            let target = doc.add(Object::new(0x65));
            let mut c = Object::new(CLS_OLD_CURVE);
            c.set(F_OLD_CURVE_TARGET, Value::Obj(Slot::Obj(target)));
            c.set(F_OLD_CURVE_POINTS, Value::Obj(Slot::Obj(list)));
            doc.add(c)
        };
        let moving = curve(&mut doc, &[0.2, 0.9, 0.4]);
        let flat = curve(&mut doc, &[0.5, 0.5]);
        // An on/off setting's points (a Button modulator, a mute) say yes or no instead.
        let switch = curve(&mut doc, &[]);
        let ons: Vec<Slot> = [false, true, true, false]
            .into_iter()
            .map(|on| {
                let mut p = Object::new(0x7d);
                p.set(F_OLD_POINT_ON, Value::Bool(u8::from(on)));
                Slot::Obj(doc.add(p))
            })
            .collect();
        let list = doc.field_obj(switch, F_OLD_CURVE_POINTS).unwrap();
        doc.obj_mut(list).set(F_NOTES, Value::List(ons));
        let stray = curve(&mut doc, &[0.0, 1.0]);
        let mut timeline = Object::new(0xe1);
        timeline.set(F_OLD_CURVES, Value::List(vec![Slot::Obj(moving), Slot::Obj(flat), Slot::Obj(switch)]));
        let timeline = doc.add(timeline);
        doc.obj_mut(moving).parent = Some((timeline, F_OLD_CURVES));
        doc.obj_mut(flat).parent = Some((timeline, F_OLD_CURVES));
        doc.obj_mut(switch).parent = Some((timeline, F_OLD_CURVES));
        let holder = doc.add(Object::new(0xe1));
        doc.obj_mut(stray).parent = Some((holder, 0x1));
        assert_eq!(old_automation(&doc), vec![vec![0.2, 0.9, 0.4], vec![0.5, 0.5], vec![0.0, 1.0, 1.0, 0.0]]);
    }

    fn wide(s: &str) -> Vec<u8> {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut b = vec![0x80, 0, (units.len() >> 8) as u8, units.len() as u8];
        b.extend(units.iter().flat_map(|u| u.to_be_bytes()));
        b
    }

    #[test]
    fn the_text_scan_finds_wide_strings_and_leaves_out_unreadable_ones() {
        let mut blob = b"junk".to_vec();
        blob.extend(wide(r"C:\Samples\Beyonc\u{e9}.wav"));
        blob.extend(wide("\u{3042}\u{3044}\u{3046}\u{3048}"));
        blob.extend(wide("bad\u{1}text"));
        let found = scan_strings(&blob);
        assert!(found.iter().any(|s| s == r"C:\Samples\Beyonc\u{e9}.wav"));
        assert!(!found.iter().any(|s| s.contains('\u{3042}')), "mostly not ASCII and not a path");
        assert!(!found.iter().any(|s| s.contains('\u{1}')));
        // A wide path that's mostly not ASCII is kept by its ending.
        assert!(
            scan_strings(&wide("\u{3042}\u{3044}\u{3046}.wav")).iter().any(|s| s == "\u{3042}\u{3044}\u{3046}.wav")
        );
    }

    #[test]
    fn bytes_made_of_string_headers_are_scanned_quickly() {
        let blob: Vec<u8> = [0x80u8, 0, 0x10, 0].repeat(2_000_000);
        let started = std::time::Instant::now();
        scan_strings(&blob);
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    }

    #[test]
    fn a_collected_file_had_its_own_name_and_each_shorter_one() {
        assert_eq!(collected_names("samples/Snare-2.wav"), ["Snare-2.wav", "Snare.wav"]);
        assert_eq!(collected_names("samples/Kick-01-2.wav"), ["Kick-01-2.wav", "Kick-01.wav", "Kick.wav"]);
        assert_eq!(collected_names("Pad-.wav"), ["Pad-.wav"]);
    }

    #[test]
    fn hardware_names_sort_about_as_dotnet_sorts_them() {
        let mut names = ["Box1", "analog", "Box_1", "Zebra", "box 2", "Analog Heat"];
        names.sort_by(|a, b| culture_order(a, b));
        assert_eq!(names, ["analog", "Analog Heat", "box 2", "Box_1", "Box1", "Zebra"]);
    }

    #[test]
    fn finds_the_version_after_its_key() {
        assert_eq!(version_after_key("application_version_name\0\0\u{5}5.2.4"), Some("5.2.4"));
        assert_eq!(version_after_key("application_version_name 6."), Some("6"));
        assert_eq!(version_after_key("application_version_namex 6"), None);
        assert!(is_version("6.1") && !is_version("6") && !is_version("6.") && !is_version("a.1"));
    }

    #[test]
    fn a_device_is_what_it_says_it_is() {
        use crate::bitwig::Field;
        let device = |fields: &[(u32, Value)]| Object {
            fields: fields.iter().map(|(id, value)| Field { id: *id, value: value.clone() }).collect(),
            ..Object::new(CLS_VST3_PLUGIN)
        };
        let text = |t: &str| Value::Str(crate::bitwig::Text::new(t));
        // The kind field wins over the category, which a plugin names itself ("Generator" isn't one Bitwig lists).
        let synth = device(&[(F_DEVICE_CATEGORY, text("Generator")), (F_DEVICE_KIND, Value::U8(2))]);
        assert_eq!((device_kind(&synth), saved_kind(&synth)), (PluginKind::Instrument, PluginKind::Instrument));
        assert_eq!(device_kind(&device(&[(F_DEVICE_KIND, Value::U8(0))])), PluginKind::Effect);
        assert_eq!(device_kind(&device(&[(F_DEVICE_KIND, Value::U8(1))])), PluginKind::NoteEffect);
        // Without it, the category says, where it says plainly.
        for (category, kind) in [
            ("Synth", PluginKind::Instrument),
            ("sampler", PluginKind::Instrument),
            ("EQ", PluginKind::Effect),
            ("Audio FX", PluginKind::Effect),
            ("Reverb", PluginKind::Effect),
            ("Note FX", PluginKind::NoteEffect),
            // A category of the plugin's own isn't taken for an effect's (the project's plugin list does).
            ("Generator", PluginKind::Unknown),
            ("Keys", PluginKind::Unknown),
        ] {
            let d = device(&[(F_DEVICE_CATEGORY, text(category))]);
            assert_eq!((device_kind(&d), category_kind(&d), saved_kind(&d)), (kind, kind, PluginKind::Unknown));
        }
        assert_eq!(bitwig_kind("", "Keys"), PluginKind::Effect);
        // Neither, or a kind no Bitwig saves: not known.
        assert_eq!(device_kind(&device(&[])), PluginKind::Unknown);
        assert_eq!(device_kind(&device(&[(F_DEVICE_KIND, Value::U8(7))])), PluginKind::Unknown);
    }

    #[test]
    fn a_scanned_path_loses_the_length_read_with_it() {
        assert_eq!(scanned_path(r">F:\Samples\a.wav"), Some(r"F:\Samples\a.wav"));
        let collected = "recordings/Untitled Project [0m27s-1m22s].wav";
        assert_eq!(scanned_path(&format!("-{collected}")), Some(collected));
        assert_eq!(scanned_path("-recordings/a.wav"), Some("-recordings/a.wav"));
        assert_eq!(scanned_path("BASSDRUM.wav"), None);
        assert_eq!(scanned_path(r"F:\a.wav"), Some(r"F:\a.wav"));
    }
}
