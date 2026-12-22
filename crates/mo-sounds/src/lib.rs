//! Your sound library: every sample the app knows, what analysis found in it, and your own labels, tags, stars and
//! plays.
//!
//! For now this reads the C# app's `sounds.db` (in `%LOCALAPPDATA%\MusicOrganiser`) and never writes to it: the
//! database is opened read-only, so nothing here can change it. Writing comes once a twin test says the Rust app
//! reads your sounds as the C# one does (CLAUDE.md, "How work is done").
//!
//! What's here so far:
//! - [`SoundsDb`]: the database, read-only.
//! - [`compact`]: the Rust app's own compact copy of it (`sounds-rust.db`), made and kept up to date from it.
//! - [`SoundAnalysis`]: what the C# analyser stored for each sound (length, level, pitch, key, chords, waveform…).
//! - [`classify`]: the sound type classifier, learned from your own library (reads the C# app's saved model).
//! - [`index`]: sounds that sound alike ("Sounds like this").
//! - [`learn`]: each sound's type when its name doesn't say, disagreements, and suggested tags.
//! - [`usage`] and [`liking`]: how many of your songs (and saves) use each sound, and Most liked.
//! - [`types`]: the sound type a sample's name or folder gives ("Kick", "Pad"…), and loop, tempo and key from names.
//! - [`music`]: note and key names, and Camelot codes.
//! - [`copies`]: sounds whose audio is exactly the same, for the Sounds page's Hide duplicates.
//! - [`scan`]: finding the sounds in your sample folders, and what a scan has to do (listen, follow moves, forget).

pub mod analyse;
mod analysis;
pub mod classify;
pub mod compact;
pub mod copies;
mod db;
mod dotnet_random;
pub mod duplicates;
pub mod galaxy;
pub mod index;
pub mod kits;
pub mod learn;
pub mod liking;
pub mod music;
pub mod near;
pub mod rediscover;
pub mod scan;
pub mod trimmed;
mod turns;
pub mod types;
pub mod usage;
pub mod word;

pub use analysis::{ChordSpan, Chroma, Peaks, SILENT_DB, SoundAnalysis};
pub use db::{
    Everything, HeardSound, KnownSound, SoundMatch, SoundsDb, SoundsError, StarPoint, TagCount, count_analysed,
    count_clap_could_hear,
};
pub use word::Word;

use chrono::NaiveDateTime;
pub(crate) use mo_formats::paths::file_name;

/// One sample in your sound library, as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub id: i64,
    pub path: String,
    /// Why the file couldn't be analysed, if it couldn't.
    pub error: Option<String>,
    /// What the analyser found; `None` until it has run, or when the stored analysis can't be read.
    pub analysis: Option<SoundAnalysis>,
    /// The type shown: your own label, else the name's, else what the classifier learned.
    pub sound_type: Word,
    /// Where `sound_type` came from: "you", "name", "learned" or "model" ("" when nothing said).
    pub type_source: Word,
    pub type_confidence: f64,
    /// Your own label, when you've set one. These are the strongest training examples.
    pub user_type: Option<Word>,
    /// The type the file's name or folders give, if any.
    pub name_type: Option<Word>,
    /// Sorted by name.
    pub tags: Vec<String>,
    pub favourite: bool,
    /// A copy you've hidden as a duplicate: the file stays, the app just doesn't list it.
    pub hidden: bool,
    /// 0 to 5 stars.
    pub rating: i32,
    pub plays: i32,
    /// When the file was last changed (local time): what "Newest" sorts by.
    pub added: NaiveDateTime,
    /// Plays, drags and sends, recent and older, for Most liked.
    pub activity: SoundActivity,
}

impl Sound {
    /// A sound at `path` with nothing known about it yet (as a scan finds it, before it's analysed).
    pub fn new(id: i64, path: &str) -> Sound {
        Sound {
            id,
            path: path.to_owned(),
            error: None,
            analysis: None,
            sound_type: Word::new(types::UNKNOWN),
            type_source: Word::default(),
            type_confidence: 0.0,
            user_type: None,
            name_type: None,
            tags: Vec::new(),
            favourite: false,
            hidden: false,
            rating: 0,
            plays: 0,
            added: NaiveDateTime::default(),
            activity: SoundActivity::default(),
        }
    }

    /// Whether the sound is one of `types`, matched in any case ("kick" is Kick); none picked is any type. The Type
    /// filter and Rediscover both pick by it, so the two always agree (the whole-app review of 6 Nov, X3-23).
    pub fn is_of_types(&self, types: &[String]) -> bool {
        types::is_one_of(&self.sound_type, types)
    }

    /// Whether it's known to be silent all through, or empty ([`SoundAnalysis::is_silent`]): never while it isn't
    /// analysed. The Sounds page leaves such sounds out until you ask for them, and Kits, Rediscover and Sounds like
    /// this never pick one (Solomon, 12 Nov 2026: "hide silent audio files").
    pub fn is_silent(&self) -> bool {
        self.analysis.as_ref().is_some_and(SoundAnalysis::is_silent)
    }

    /// Whether its file was found empty (0 bytes) when it was last listened to: a sound being written again (a render
    /// over it, a copy) or one that stopped part way. Its row keeps all you gave it (tags, heart, type, plays), but no
    /// list shows it until its file fills again and is listened to again (Solomon, 24 Nov 2026: "don't show anything
    /// empty"; the whole-app review of 26 Nov, ST-3: such a sound was forgotten).
    pub fn is_empty_file(&self) -> bool {
        self.error.as_deref().is_some_and(says_empty)
    }

    /// The file's name without its extension: "Kick_01".
    pub fn name(&self) -> &str {
        stem(file_name(&self.path))
    }

    /// The name of the folder the file is in: "Kicks". Empty for a file at the top of a drive or share ("D:\\x.wav"),
    /// as .NET's `GetFileName(GetDirectoryName(path))` gives it.
    pub fn folder(&self) -> &str {
        let p = self.path.trim_end_matches(['\\', '/']);
        let Some(dir) = p.rfind(['\\', '/']).and_then(|i| p.get(..i)) else {
            return "";
        };
        let is_drive = matches!(dir.as_bytes(), [d, b':'] if d.is_ascii_alphabetic());
        // "\\server\share": a share's root, with no folder of its own.
        let is_share =
            dir.starts_with(r"\\") && dir.get(2..).is_some_and(|rest| rest.matches(['\\', '/']).count() <= 1);
        if is_drive || is_share { "" } else { file_name(dir) }
    }

    /// The length in seconds (0 until analysed).
    pub fn seconds(&self) -> f64 {
        self.analysis.as_ref().map_or(0.0, |a| a.seconds)
    }

    pub fn is_loop(&self) -> bool {
        self.analysis.as_ref().is_some_and(|a| a.is_loop)
    }

    pub fn bpm(&self) -> Option<f64> {
        self.analysis.as_ref().and_then(|a| a.bpm)
    }

    /// The key, short: "Ebm", "F#". Empty when none was found.
    pub fn key(&self) -> String {
        self.analysis.as_ref().and_then(SoundAnalysis::key_name).unwrap_or_default()
    }

    /// The main pitch of a one-shot as a note name: "C2". Empty when none was found.
    pub fn root_note(&self) -> String {
        self.analysis.as_ref().and_then(SoundAnalysis::root_note_name).unwrap_or_default()
    }

    /// The chord, when the whole sound is one.
    pub fn chord(&self) -> &str {
        self.analysis.as_ref().and_then(|a| a.chord.as_deref()).unwrap_or("")
    }

    /// Character words joined: "punchy, dark".
    pub fn character(&self) -> String {
        self.analysis.as_ref().map(|a| a.character.join(", ")).unwrap_or_default()
    }
}

/// Whether why a file couldn't be listened to (as a sound's row keeps it) is that the file was empty (0 bytes:
/// [`mo_audio::EMPTY_FILE`]).
pub(crate) fn says_empty(error: &str) -> bool {
    error.contains(mo_audio::EMPTY_FILE)
}

/// What can be done with a sound that says you like it, as `sound_events.kind` stores it.
pub mod event {
    pub const PLAY: &str = "play";
    pub const DRAG: &str = "drag";
    pub const SEND: &str = "send";
}

/// Deliberate plays, drags out of the app and sends into a DAW: in the last year, and before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoundActivity {
    pub plays: i32,
    pub older_plays: i32,
    pub drags: i32,
    pub older_drags: i32,
    pub sends: i32,
    pub older_sends: i32,
}

/// The folder a file is in, as .NET's `GetDirectoryName` gives it: "D:\\" for a file at a drive's top, "/" at the top
/// of a Mac or Linux disk, and "" for a drive's or disk's top itself (or a bare name). On Windows, `/` and `\\` are
/// both separators; elsewhere too, since a library can hold paths from either.
pub(crate) fn directory(path: &str) -> &str {
    let is_drive = |d: &str| matches!(d.as_bytes(), [l, b':'] if l.is_ascii_alphabetic());
    let Some(i) = path.rfind(['\\', '/']) else { return "" };
    // The top itself: "/", "D:\\".
    if i + 1 == path.len() && (i == 0 || is_drive(&path[..i])) {
        return "";
    }
    if i == 0 {
        return &path[..1];
    }
    let dir = &path[..i];
    if is_drive(dir) { &path[..=i] } else { dir }
}

/// A file name without its extension, as .NET's `GetFileNameWithoutExtension` cuts it: everything before the last dot
/// (so ".wav" alone gives "").
pub(crate) fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) => name.get(..i).unwrap_or(name),
        None => name,
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// A sound at `path` with nothing known about it yet.
    pub(crate) fn sound(id: i64, path: &str) -> Sound {
        Sound::new(id, path)
    }
}
