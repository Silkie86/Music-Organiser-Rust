//! The library: every project save the app knows, your own fields on them (status, rating, key, notes, tags), and the
//! saves grouped into songs.
//!
//! The app's own library is `songs.db` ([`songs_db`]), made once from the C# app's `library.db` (in
//! `%LOCALAPPDATA%\MusicOrganiser`); until it's made the app reads `library.db`. Everything that reads opens either
//! read-only, so nothing that reads can change it. What writes: [`folders`] and its kin (the folders the app looks in,
//! Solomon's OK 2026-11-03, one checked transaction at a time), and [`song_writes`] and [`converts`], which keep what
//! the app reads of your saves and the Bitwig copies it converts, only ever in the app's own `songs.db`.

pub mod converts;
mod db;
pub mod dust_off;
pub mod first_use;
pub mod folders;
pub mod list_copy;
pub mod moves;
pub mod plugin_folders;
pub mod plugin_writes;
pub mod plugins;
pub mod read;
pub mod sample_writes;
pub mod samples;
pub mod scan;
mod setting_list;
pub mod song_fields;
pub mod song_writes;
pub mod songs;
pub mod songs_backup;
pub mod songs_db;
pub mod stage;
pub mod watch;

pub use db::{
    Library, LibraryError, NO_ROOM, PathSet, ProjectFile, ProjectPlugin, ProjectSample, SampleUsage, SampleUse,
    SaveDetail, UsageRules, is_damage, is_full, says_damage,
};
pub use mo_formats::{Confidence, PluginKind};
/// The short text a [`PluginUse`] holds its names in.
pub use smol_str::SmolStr;
pub use songs::{SaveRun, Song, SongChoices, SongDoubt};

use chrono::NaiveDateTime;

/// The statuses a song can have, in the order they're offered.
pub const STATUSES: [&str; 7] = ["Idea", "In progress", "Arranging", "Mixing", "Finished", "Released", "Archived"];

/// One project save as the library lists it (a row of `projects`, with its counts). Times are local time.
#[derive(Clone, Debug)]
pub struct Save {
    pub id: i64,
    pub path: String,
    /// The file's name without its extension: "Didums_77".
    pub name: String,
    /// "FL Studio", "Bitwig", "Studio One", "MIDI" …
    pub daw: String,
    pub folder: String,
    pub size: i64,
    /// When the file was last written, as the scan saw it.
    pub modified: NaiveDateTime,
    /// The same, as stored: Unix seconds.
    pub mtime: i64,
    pub tempo: Option<f64>,
    /// The DAW version that saved it.
    pub version: String,
    pub confidence: Confidence,
    /// The file has moved or gone since the scan.
    pub file_missing: bool,
    /// Why the file couldn't be read, when it couldn't.
    pub error: Option<String>,
    pub last_opened: Option<NaiveDateTime>,

    pub plugin_count: u32,
    pub sample_count: u32,
    pub missing_plugins: u32,
    pub missing_samples: u32,
    /// Your tags, in order.
    pub tags: Vec<String>,
    pub plugin_names: Vec<String>,
    /// Hardware it uses (Elektron boxes and the like).
    pub hardware: Vec<String>,

    // Your own fields, kept across rescans.
    pub status: String,
    pub rating: i32,
    pub favourite: bool,
    /// The key you gave it.
    pub musical_key: String,
    /// The key its notes point to (drums left out), or "" when they don't point to one.
    pub detected_key: String,
    /// When the project was first made, as its file records it (FL Studio does).
    pub created: Option<NaiveDateTime>,
    /// How many notes play in it, how many bars they run, and how many channels or tracks it has; -1 when unknown.
    pub note_count: i32,
    pub length_bars: i32,
    pub track_count: i32,
    pub notes: String,
    /// What's still to do on the song, and what's done, in your order (yours, as its notes are: every save of the
    /// song has the same list, rule 14).
    pub todos: Vec<Todo>,
    /// How long FL Studio has had it open, in minutes, as the file counts it (FL saves only). Never kept in the
    /// library on its own (rule 23): a read finds it in the file, and the list works it out from the details it keeps
    /// ([`Library::minutes_spent`]).
    pub minutes_spent: Option<u32>,
}

/// One thing to do on a song, as you typed it on its card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Todo {
    pub text: String,
    pub done: bool,
    /// When it was put on the list, in Unix seconds.
    pub added: i64,
}

impl Default for Save {
    fn default() -> Save {
        Save {
            id: 0,
            path: String::new(),
            name: String::new(),
            daw: String::new(),
            folder: String::new(),
            size: 0,
            modified: NaiveDateTime::default(),
            mtime: 0,
            tempo: None,
            version: String::new(),
            confidence: Confidence::Full,
            file_missing: false,
            error: None,
            last_opened: None,
            plugin_count: 0,
            sample_count: 0,
            missing_plugins: 0,
            missing_samples: 0,
            tags: Vec::new(),
            plugin_names: Vec::new(),
            hardware: Vec::new(),
            status: STATUSES[0].to_owned(),
            rating: 0,
            favourite: false,
            musical_key: String::new(),
            detected_key: String::new(),
            created: None,
            note_count: -1,
            length_bars: -1,
            track_count: -1,
            notes: String::new(),
            todos: Vec::new(),
            minutes_spent: None,
        }
    }
}
