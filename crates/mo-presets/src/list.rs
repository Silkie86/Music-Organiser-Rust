//! The sounds made inside one song: each plugin's saved settings with where it sits, whether it plays, and the part
//! it plays. FL Studio and Bitwig saves can be listed; Studio One's can't (its reader doesn't take out plugin states).
//!
//! The page lists many songs, so an entry's settings can be let go once it's listed ([`SongPreset::forget_data`]);
//! exporting reads the save again.

use std::collections::{BTreeMap, BTreeSet};

use mo_formats::bitwig::{OnTrack, Project};
use mo_formats::fl::events;
use mo_formats::fl::presets::extract_presets;
use mo_formats::fl::song::{FlSong, read_song};
use mo_formats::presets::PresetBlob;
use mo_formats::{MidiClip, NoteEvent};

use crate::role::{Basis, Guess, Part, Role, Shift, Thresholds, guess};

/// One sound made inside a song.
#[derive(Clone, Debug, PartialEq)]
pub struct SongPreset {
    /// The plugin's settings, as the reader took them out (see `mo_formats::presets::PresetBlob`).
    pub blob: PresetBlob,
    /// How big the settings are, kept when the bytes themselves are let go.
    pub size: usize,
    /// The channel or track it's on, as the page shows it ("Bass", or for an FL effect the insert's place).
    pub track: String,
    /// An instrument whose channel or track plays no notes (the page tucks these away, as the C# Presets window did
    /// with FL synths nobody played).
    pub plays_nothing: bool,
    pub guess: Guess,
    /// The fingerprint a fix to its part is kept by ([`crate::fixes::fix_key`]: the plugin, its settings and the notes
    /// it plays), kept when the bytes are let go, so a fix holds for every copy of the sound in every save.
    pub hash: String,
    /// The fingerprint it had while Bitwig tracks that share a name were taken as one (until 22 Dec 2026), when that's
    /// another one: a part you set then goes on to [`SongPreset::hash`] ([`crate::fixes::go_on`]). Only from a save
    /// just read, never kept.
    pub was: Option<String>,
    /// The part you set, which wins over [`SongPreset::guess`]; the guess stays, so taking the fix away shows it again.
    pub fixed: Option<Role>,
}

impl SongPreset {
    fn new(blob: PresetBlob, track: String, plays_nothing: bool, guess: Guess, parts: &[&[NoteEvent]]) -> SongPreset {
        let hash = crate::fixes::fix_key(&blob.plugin, &blob.data, parts);
        SongPreset { size: blob.data.len(), blob, track, plays_nothing, guess, hash, was: None, fixed: None }
    }

    /// The part shown: yours when you set one, else the guess.
    pub fn role(&self) -> Option<Role> {
        self.fixed.or(self.guess.role)
    }

    /// Lets go of the settings' bytes, keeping everything the list shows.
    pub fn forget_data(&mut self) {
        self.blob.data = Vec::new();
    }

    /// Who made the plugin, as the page's filter sorts it.
    pub fn native(&self) -> bool {
        self.blob.native
    }

    /// What says which preset this is within its save, so it can be found again there (to export it): the place it
    /// sits and the plugin.
    /// An FL instrument's channel number goes in too: FL names a new channel after its plugin, so two "Serum"
    /// channels are common and each must be told apart. (A fix to its part is kept by [`SongPreset::hash`], not this.)
    pub fn place_key(&self) -> String {
        let place = if self.blob.place.is_empty() { &self.track } else { &self.blob.place };
        let channel = self.blob.channel.map(|c| format!("#{c}")).unwrap_or_default();
        format!("{}{channel}|{}", place.to_lowercase(), self.blob.plugin.to_lowercase())
    }
}

/// Each sound's key within its save: its [`SongPreset::place_key`], with "~2", "~3"... after the second and later of
/// sounds that share one (two Fruity Limiters on one insert), in the order the save has them. So a key always names
/// exactly one sound, and the same one each time the save is read.
pub fn place_keys(sounds: &[SongPreset]) -> Vec<String> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    sounds
        .iter()
        .map(|s| {
            let key = s.place_key();
            let n = seen.entry(key.clone()).or_insert(0);
            *n += 1;
            if *n == 1 { key } else { format!("{key}~{n}") }
        })
        .collect()
}

/// The sounds in an FL Studio project's bytes, with their parts guessed. `None` when it isn't an FL project.
pub fn read_fl(raw: &[u8], limits: &Thresholds) -> Option<Vec<SongPreset>> {
    let flp = events::load(raw).ok()?;
    let song = read_song(&flp);
    Some(from_fl(&song, extract_presets(&flp), limits))
}

/// The insert an FL effect's place names ("Insert 3 · Vocals" is 3, "Master" or a renamed "Master · Bus" 0), as
/// `extract_presets` writes it.
fn insert_of(place: &str) -> Option<u32> {
    if place == "Master" || place.starts_with("Master · ") {
        return Some(0);
    }
    let rest = place.strip_prefix("Insert ")?;
    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// FL Studio: instruments get their channel's guess; an effect gets the part of the channels feeding its insert
/// (the one with the most notes when they play different parts).
pub fn from_fl(song: &FlSong, presets: Vec<PresetBlob>, limits: &Thresholds) -> Vec<SongPreset> {
    // Each channel's guess, once.
    let mut by_channel: BTreeMap<u32, (Guess, usize, &str)> = BTreeMap::new();
    let mut notes_of: BTreeMap<u32, &[NoteEvent]> = BTreeMap::new();
    // How far each channel's instrument moves its notes, where its settings say (see `crate::octave`).
    let plugin_shift: BTreeMap<u32, f64> =
        presets.iter().filter_map(|b| Some((b.channel?, crate::octave::plugin_shift(&b.plugin, &b.data)?))).collect();
    for c in &song.channels {
        let preset_name = c.instrument.as_ref().and_then(|i| i.state.as_ref()).map_or("", |s| s.name.as_str());
        let plugin = c.instrument.as_ref().map_or("", |i| i.name.as_str());
        let names = [c.name.as_str(), preset_name, plugin];
        // A channel switched off in the Channel Rack plays nothing, whatever its clips hold.
        let notes: &[NoteEvent] = if c.enabled { &c.notes } else { &[] };
        let shift =
            Shift { plugin: plugin_shift.get(&c.index).copied(), ..Shift::fl_channel(c.root_key, c.pitch_cents) };
        let part = Part { notes, ppq: song.ppq, shift, names: &names };
        let playing = notes.iter().filter(|n| !n.muted).count();
        by_channel.insert(c.index, (guess(&part, limits), playing, c.name.as_str()));
        notes_of.insert(c.index, notes);
    }

    presets
        .into_iter()
        .map(|blob| {
            if let Some(ch) = blob.channel {
                let (g, playing, name) = by_channel
                    .get(&ch)
                    .map(|(g, p, n)| (g.clone(), *p, (*n).to_owned()))
                    .unwrap_or_else(|| (Guess::none("Its channel wasn't found"), 0, blob.name.clone()));
                let plays_nothing = playing == 0;
                let notes = notes_of.get(&ch).copied().unwrap_or_default();
                return SongPreset::new(blob, name, plays_nothing, g, &[notes]);
            }
            let insert = insert_of(&blob.place);
            // What it hears: the notes of every channel feeding its insert (none for the master).
            let heard: Vec<&[NoteEvent]> = match insert {
                Some(at) if at > 0 => song
                    .channels
                    .iter()
                    .filter(|c| c.insert == at)
                    .filter_map(|c| notes_of.get(&c.index).copied())
                    .collect(),
                _ => Vec::new(),
            };
            let g = match insert {
                Some(0) => Guess::none("On the master, so it hears the whole song"),
                Some(at) => {
                    let feeding: Vec<_> = song
                        .channels
                        .iter()
                        .filter(|c| c.insert == at)
                        .filter_map(|c| by_channel.get(&c.index))
                        .collect();
                    track_guess(&feeding, &format!("Insert {at}"))
                }
                None => Guess::none("Where it sits wasn't found"),
            };
            let track = if blob.place.is_empty() { blob.name.clone() } else { blob.place.clone() };
            // An effect plays no notes of its own, so it's never "unused".
            SongPreset::new(blob, track, false, g, &heard)
        })
        .collect()
}

/// An effect's guess from the parts feeding where it sits: the role with the most notes.
fn track_guess(feeding: &[&(Guess, usize, &str)], place: &str) -> Guess {
    let mut notes_by_role: BTreeMap<Role, (usize, Vec<&str>)> = BTreeMap::new();
    for (g, playing, name) in feeding {
        if let Some(role) = g.role
            && *playing > 0
        {
            let e = notes_by_role.entry(role).or_default();
            e.0 += playing;
            e.1.push(name);
        }
    }
    let Some((role, (_, names))) = notes_by_role.iter().max_by_key(|(r, (n, _))| (*n, std::cmp::Reverse(**r))) else {
        return Guess::none(if feeding.is_empty() {
            format!("Nothing plays into {place}")
        } else {
            format!("What plays into {place} gives no guess")
        });
    };
    let mut reason = format!("Sits on {place}, fed by {}", names.join(", "));
    if notes_by_role.len() > 1 {
        // The other parts too, most notes first.
        let mut others: Vec<_> = notes_by_role.iter().filter(|(r, _)| *r != role).collect();
        others.sort_by_key(|(r, (n, _))| (std::cmp::Reverse(*n), **r));
        let others: Vec<String> =
            others.iter().map(|(r, (_, ns))| format!("{} ({})", ns.join(", "), r.label().to_lowercase())).collect();
        reason += &format!(" ({} plays the most notes there), and {}", role.label().to_lowercase(), others.join(", "));
    }
    // Only as sure as what it took its part from.
    let weak = notes_by_role.len() > 1 || feeding.iter().any(|(g, _, _)| g.role == Some(*role) && g.weak);
    let octave_checked = feeding.iter().filter(|(g, _, _)| g.role == Some(*role)).all(|(g, _, _)| g.octave_checked);
    Guess { role: Some(*role), basis: Basis::Track, reason, octave_checked, weak }
}

/// Bitwig: every preset on a track (instrument or effect) gets that track's guess. Presets and clips are matched by
/// the track's number, never by its name: Bitwig names a track after its first device, so two Serum tracks share one.
/// Note Transpose devices aren't read yet, so the guess says the transpose wasn't checked.
pub fn from_bitwig(project: &Project, limits: &Thresholds) -> Vec<SongPreset> {
    from_bitwig_parts(project.presets_on_tracks(), &project.midi_on_tracks(), limits)
}

/// Said about a Bitwig project whose body didn't decode, so its notes couldn't be read.
pub const NOTES_UNREAD: &str =
    "This project's tracks couldn't all be read, so its notes are unknown: each sound's part is guessed from its name.";

/// Sounds from a project whose notes couldn't be read: none "plays no notes", and each guess says why it had none.
pub fn notes_unread(mut sounds: Vec<SongPreset>) -> Vec<SongPreset> {
    for s in &mut sounds {
        s.plays_nothing = false;
        if let Some(rest) = s.guess.reason.strip_prefix("Plays no notes") {
            s.guess.reason = format!("Its notes couldn't be read{rest}");
        }
    }
    sounds
}

/// [`from_bitwig`], from what the reader took out: each preset and clip with the track it's on.
pub fn from_bitwig_parts(
    presets: Vec<(Option<OnTrack>, PresetBlob)>,
    clips: &[(Option<OnTrack>, MidiClip)],
    limits: &Thresholds,
) -> Vec<SongPreset> {
    // Each track's notes by its number, its clips laid one after another so they don't overlap.
    let mut tracks: BTreeMap<usize, Laid> = BTreeMap::new();
    for (on, clip) in clips {
        let Some(on) = on else { continue };
        let track = tracks.entry(on.number).or_insert_with(|| Laid { notes: Vec::new(), ppq: clip.ppq, end: 0 });
        for (_, notes) in &clip.tracks {
            track.lay(notes, clip.ppq);
        }
    }
    let together = laid_by_name(clips);
    // How far each track's instrument moves its notes, where a plugin's settings on it say (see `crate::octave`).
    let mut plugin_shift: BTreeMap<usize, f64> = BTreeMap::new();
    for (on, blob) in &presets {
        if let Some(on) = on
            && tracks.contains_key(&on.number)
            && let Some(semitones) = crate::octave::plugin_shift(&blob.plugin, &blob.data)
        {
            plugin_shift.entry(on.number).or_insert(semitones);
        }
    }

    let mut guesses: BTreeMap<(Option<usize>, String), Guess> = BTreeMap::new();
    presets
        .into_iter()
        .map(|(on, blob)| {
            let number = on.as_ref().map(|t| t.number);
            // A sound on no track is shown as on what its name starts with.
            let track_name =
                on.map(|t| t.name).unwrap_or_else(|| blob.name.split(" - ").next().unwrap_or_default().to_owned());
            let (notes, ppq) =
                number.and_then(|n| tracks.get(&n)).map_or((&[][..], 960), |t| (t.notes.as_slice(), t.ppq));
            let shift = Shift {
                semitones: 0.0,
                plugin: number.and_then(|n| plugin_shift.get(&n)).copied(),
                transpose_checked: false,
            };
            let g = guesses
                .entry((number, track_name.clone()))
                .or_insert_with(|| {
                    let names = [track_name.as_str(), blob.name.as_str(), blob.plugin.as_str()];
                    guess(&Part { notes, ppq, shift, names: &names }, limits)
                })
                .clone();
            // Only an instrument can be unused, as its device says (the Bitwig reader's `device_kind`): an effect on an
            // audio track, or a plugin the song doesn't say is a synth, isn't taken for an unused synth.
            let silent = notes.iter().all(|n| n.muted);
            let plays_nothing = blob.kind == mo_formats::PluginKind::Instrument && silent;
            // One with no notes of its own has no part to go on to.
            let was = together
                .get(track_name.as_str())
                .filter(|_| number.is_some() && !silent)
                .map(|all| crate::fixes::fix_key(&blob.plugin, &blob.data, &[&all.notes]));
            let mut sound = SongPreset::new(blob, track_name, plays_nothing, g, &[notes]);
            sound.was = was.filter(|was| *was != sound.hash);
            sound
        })
        .collect()
}

/// The notes of the tracks that share a name, all of each name's clips laid one after another in the project's order,
/// as they were taken before each track had its own ([`SongPreset::was`]). A name only one track with notes has isn't
/// here: its notes are that track's.
fn laid_by_name(clips: &[(Option<OnTrack>, MidiClip)]) -> BTreeMap<&str, Laid> {
    let mut first_of: BTreeMap<&str, usize> = BTreeMap::new();
    let mut shared: BTreeSet<&str> = BTreeSet::new();
    for on in clips.iter().filter_map(|(on, _)| on.as_ref()) {
        if *first_of.entry(&on.name).or_insert(on.number) != on.number {
            shared.insert(&on.name);
        }
    }
    let mut together: BTreeMap<&str, Laid> = BTreeMap::new();
    for (on, clip) in clips {
        let Some(name) = on.as_ref().map(|t| t.name.as_str()).filter(|n| shared.contains(n)) else { continue };
        let all = together.entry(name).or_insert_with(|| Laid { notes: Vec::new(), ppq: clip.ppq, end: 0 });
        for (_, notes) in &clip.tracks {
            all.lay(notes, clip.ppq);
        }
    }
    together
}

/// A track's clips laid one after another.
struct Laid {
    notes: Vec<NoteEvent>,
    /// Ticks to a beat, the first clip's.
    ppq: u16,
    /// Where the last clip ends.
    end: i64,
}

impl Laid {
    /// Lays a clip's notes, `ppq` ticks to a beat, after the ones already here.
    fn lay(&mut self, notes: &[NoteEvent], ppq: u16) {
        // In 128 bits, then held within 64: a damaged project's note can last i64::MAX ticks, and later ticks must
        // still come out later.
        let scale = |t: i64| {
            if ppq == self.ppq || ppq == 0 {
                t
            } else {
                let scaled = i128::from(t) * i128::from(self.ppq) / i128::from(ppq);
                i64::try_from(scaled).unwrap_or(if scaled < 0 { i64::MIN } else { i64::MAX })
            }
        };
        let offset = self.end;
        self.end = notes
            .iter()
            .map(|n| offset.saturating_add(scale(n.start)).saturating_add(scale(n.length).max(0)))
            .fold(offset, i64::max);
        self.notes.extend(notes.iter().map(|n| NoteEvent {
            start: offset.saturating_add(scale(n.start)),
            length: scale(n.length),
            ..*n
        }));
    }
}

/// Your fixes win over every guess: `fixes` maps a [`SongPreset::hash`] to the part you set (see
/// [`crate::fixes::RoleFixes`]). A sound with no fix there loses any fix it had, so this also shows a cleared one.
pub fn apply_fixes(presets: &mut [SongPreset], fixes: &std::collections::HashMap<String, Role>) {
    for p in presets {
        p.fixed = fixes.get(&p.hash).copied();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_insert_from_an_effects_place() {
        assert_eq!(insert_of("Master"), Some(0));
        assert_eq!(insert_of("Insert 3"), Some(3));
        assert_eq!(insert_of("Insert 12 · Vocals"), Some(12));
        assert_eq!(insert_of(""), None);
        assert_eq!(insert_of("Inserted"), None);
        assert_eq!(insert_of("Master · Bus"), Some(0), "a renamed master");
    }
}
