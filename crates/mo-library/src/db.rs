//! Reading a song library without ever changing it: the app's own `songs.db` ([`crate::songs_db`]), or `library.db`,
//! the C# app's database, which `songs.db` was made from.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Datelike, Local, NaiveDateTime};
use mo_formats::case;
use mo_formats::dates::RealDates;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Statement};
use serde::de::{Deserializer, MapAccess, Visitor};

use crate::read::Installed;
use crate::scan::KnownFile;
use crate::songs::SongChoices;
use crate::{Confidence, PluginKind, STATUSES, Save};

/// What went wrong reading the library.
#[derive(Debug)]
pub enum LibraryError {
    /// The file isn't there, can't be opened, or isn't a DAWmate library.
    Open { path: PathBuf, why: String },
    /// A read failed (the file is damaged, or locked for longer than the wait).
    Read(rusqlite::Error),
    /// A change ([`crate::folders`]) wasn't made: why. Nothing was changed.
    Write { path: PathBuf, why: String },
    /// A setting holds something that isn't what it should be (a folder list that isn't a list of text): what's
    /// wrong with it. Asked of where reading it as empty could let something of yours be removed.
    Setting { key: String, why: String },
    /// A change wasn't made because another write held the library for longer than the wait (the app's own keeping of
    /// what it read, or another copy of the app). Nothing was changed; trying again later can work.
    Busy { path: PathBuf },
}

/// What SQLite's "database or disk is full" means, in plain words: it says the same whichever drive it was.
pub const NO_ROOM: &str = "a drive has no room left: the one the library is on, or the one with Windows' temp folder \
                           (usually C:), where working files go. Free some room on it and try again";

/// SQLite's own words for it.
const SQLITE_FULL_TEXT: &str = "database or disk is full";

/// `why`, with SQLite's "database or disk is full" in plain words ([`NO_ROOM`]).
fn plainly(why: &str) -> std::borrow::Cow<'_, str> {
    if why.contains(SQLITE_FULL_TEXT) { why.replace(SQLITE_FULL_TEXT, NO_ROOM).into() } else { why.into() }
}

/// Makes a read-only connection sort and group in memory. Left to itself SQLite writes a big sort (the saves list is
/// a few MB) to a working file in Windows' temp folder, so a read failed with "database or disk is full" once drive
/// C: had no room left (Solomon's log, 2026-11-11), though the library is on another drive and nothing of it is
/// written.
pub(crate) fn sort_in_memory(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "temp_store", "MEMORY")
}

/// Whether SQLite stopped because a drive is full.
pub fn is_full(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)
}

/// Whether SQLite found the file damaged (one cut short, a page spoilt, something that isn't a database), or the disk
/// couldn't read part of it (a bad sector): reading it again won't help. As the sound library has it.
pub fn is_damage(e: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode;
    match e {
        rusqlite::Error::SqliteFailure(f, _) => {
            matches!(f.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) || is_failed_read(e)
        }
        _ => false,
    }
}

/// Whether the disk couldn't read part of the file: a bad sector, or only a drive that didn't answer just then (slow to
/// wake, a loose cable), which reads it a moment later.
pub(crate) fn is_failed_read(e: &rusqlite::Error) -> bool {
    use rusqlite::ffi;
    matches!(e, rusqlite::Error::SqliteFailure(e, _)
        if matches!(e.extended_code, ffi::SQLITE_IOERR_READ | ffi::SQLITE_IOERR_SHORT_READ))
}

/// Whether `why` has SQLite's own words for a damaged file, or for something that isn't a database.
pub fn says_damage(why: &str) -> bool {
    why.contains("database disk image is malformed") || why.contains("file is not a database")
}

impl LibraryError {
    /// Whether the library is damaged ([`is_damage`]), so trying again won't help.
    pub fn is_damaged(&self) -> bool {
        match self {
            LibraryError::Read(e) => is_damage(e),
            LibraryError::Open { why, .. } | LibraryError::Write { why, .. } => says_damage(why),
            LibraryError::Setting { .. } | LibraryError::Busy { .. } => false,
        }
    }

    /// Whether it's [`LibraryError::is_damaged`] only as a read of it failed: the drive may not have answered just
    /// then, so it's worth trying again a few times before it's taken for damage.
    pub fn is_failed_read(&self) -> bool {
        matches!(self, LibraryError::Read(e) if is_failed_read(e))
    }

    /// Whether trying again in a moment could work: the library was busy.
    pub fn is_busy(&self) -> bool {
        matches!(self, LibraryError::Busy { .. })
    }
}

impl fmt::Display for LibraryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LibraryError::Open { path, why } => {
                write!(f, "Couldn't open the library {}: {}", path.display(), plainly(why))
            }
            LibraryError::Read(e) if is_full(e) => write!(f, "Couldn't read the library: {NO_ROOM}"),
            LibraryError::Read(e) => write!(f, "Couldn't read the library: {e}"),
            LibraryError::Write { path, why } => {
                write!(f, "Couldn't change the library {}: {}", path.display(), plainly(why))
            }
            LibraryError::Setting { key, why } => write!(f, "The library's {key} setting couldn't be read: {why}"),
            LibraryError::Busy { path } => {
                write!(
                    f,
                    "The library {} was busy with another change, so nothing was changed: try it again in a moment",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for LibraryError {}

impl From<rusqlite::Error> for LibraryError {
    fn from(e: rusqlite::Error) -> LibraryError {
        LibraryError::Read(e)
    }
}

/// A plugin one save uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectPlugin {
    pub name: String,
    pub vendor: String,
    pub kind: PluginKind,
    /// "VST", "VST3", "CLAP", "AU", "Native" (a DAW's own device) …
    pub format: String,
    pub path: String,
    pub installed: bool,
}

/// A sound file one save uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSample {
    pub path: String,
    /// Whether it was where the project says when the save was read.
    pub found: bool,
    /// It's loaded but no note plays it.
    pub unplayed: bool,
    /// It has notes, but all of them are muted: it still counts as played, unless Settings says a sound muted in a
    /// song's newest save isn't used ([`crate::UsageRules::not_muted_in_newest`]).
    pub muted: bool,
}

impl ProjectSample {
    /// How the library keeps whether the save plays it (the C# app's `SampleUse`): 0 it plays, 1 no notes, 2 all its
    /// notes muted.
    pub fn use_number(&self) -> i64 {
        match (self.unplayed, self.muted) {
            (true, _) => 1,
            (false, true) => 2,
            (false, false) => 0,
        }
    }
}

/// Everything the library keeps on one save, for the song panel.
#[derive(Clone, Debug, Default)]
pub struct SaveDetail {
    pub save: Save,
    /// The song title the project itself gives, if any.
    pub title: String,
    /// Instruments first, then by name.
    pub plugins: Vec<ProjectPlugin>,
    /// Missing ones first, then by path.
    pub samples: Vec<ProjectSample>,
    pub tracks: Vec<String>,
    /// What the reader found, in its order: ("Time signature", "4/4") …
    pub details: Vec<(String, String)>,
    pub warnings: Vec<String>,
    pub can_extract_midi: bool,
    pub can_extract_presets: bool,
}

/// File paths, matched ignoring letter case as the library matches them.
#[derive(Clone, Debug, Default)]
pub struct PathSet(HashSet<String>);

impl PathSet {
    pub fn contains(&self, path: &str) -> bool {
        self.0.contains(&case::key(path))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The library, open for reading only: SQLite itself refuses any change, so the C# app's data is safe.
///
/// SQLite may leave `library.db-wal` and `library.db-shm` beside the file after reading (it needs them to read while
/// the C# app writes). They hold nothing of their own, and the C# app goes on using them as it always does.
pub struct Library {
    pub(crate) conn: Connection,
    path: PathBuf,
    /// The tables this library has: one made by an older C# app may lack some, which then read as empty.
    pub(crate) tables: HashSet<String>,
    /// The list query, naming the columns this library has (all but the big `info`, which only the detail needs).
    summaries: String,
    /// The columns `projects` has: an older C# app's lacks some.
    pub(crate) columns: HashSet<String>,
}

impl Library {
    /// Opens the library at `path` for reading. It must already exist: this never makes one.
    pub fn open_read_only(path: &Path) -> Result<Library, LibraryError> {
        let open_error = |why: String| LibraryError::Open { path: path.to_owned(), why };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(|e| open_error(e.to_string()))?;
        // The C# app may be saving a scan while this reads: wait a little for it rather than fail.
        conn.busy_timeout(Duration::from_secs(2)).map_err(|e| open_error(e.to_string()))?;
        conn.pragma_update(None, "query_only", true).map_err(|e| open_error(e.to_string()))?;
        sort_in_memory(&conn).map_err(|e| open_error(e.to_string()))?;
        let names = |sql: &str| -> rusqlite::Result<Vec<String>> {
            let mut st = conn.prepare(sql)?;
            st.query_map([], |r| r.get::<_, String>(0))?.collect()
        };
        let tables: HashSet<String> = names("SELECT name FROM sqlite_master WHERE type = 'table'")
            .map_err(|e| open_error(format!("it isn't a DAWmate library ({e})")))?
            .into_iter()
            .collect();
        if !tables.contains("projects") {
            return Err(open_error("it isn't a DAWmate library (it has no projects table)".into()));
        }
        let columns = names("SELECT name FROM pragma_table_info('projects')").map_err(|e| open_error(e.to_string()))?;
        let summaries = summaries_query(&columns, &tables);
        let columns = columns.into_iter().collect();
        Ok(Library { conn, path: path.to_owned(), tables, summaries, columns })
    }

    /// Copies the library, as it is at this moment, to a new file at `to` (which mustn't exist yet). The copy is one
    /// consistent snapshot, even while the C# app is saving; the library itself is only read.
    pub fn copy_to(&self, to: &Path) -> Result<(), LibraryError> {
        let error = |why: String| LibraryError::Open { path: to.to_owned(), why };
        if to.exists() {
            return Err(error("a file is already there".into()));
        }
        let mut copy = Connection::open(to).map_err(|e| error(e.to_string()))?;
        let done = rusqlite::backup::Backup::new(&self.conn, &mut copy)
            .and_then(|b| b.run_to_completion(1024, Duration::ZERO, None));
        drop(copy);
        if let Err(e) = done {
            // A half-made copy holds the library's names and paths: it doesn't stay.
            // SQLite names the journal after the whole file name ("x.sqlite-journal"), whatever its extension.
            let mut journal = to.as_os_str().to_owned();
            journal.push("-journal");
            for f in [to.to_owned(), PathBuf::from(journal)] {
                let _ = std::fs::remove_file(f);
            }
            return Err(error(e.to_string()));
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn has(&self, table: &str) -> bool {
        self.tables.contains(table)
    }

    /// Every save's file as the library last read it, for a scan to tell what's new or changed. As the C# app, a save
    /// whose key or notes were never worked out, or whose file was missing, is read again whatever its date.
    pub fn known_files(&self) -> Result<Vec<KnownFile>, LibraryError> {
        let has = |c: &str| self.columns.contains(c);
        // A column the library doesn't have reads as nothing, so its files are read again.
        let or_zero = |c: &str| if has(c) { format!("COALESCE({c}, 0)") } else { "0".to_owned() };
        let reread = if has("detected_key") && has("note_count") && has("file_missing") {
            "(detected_key IS NULL OR note_count IS NULL OR COALESCE(file_missing, 0) = 1)"
        } else {
            "1"
        };
        let sql = format!(
            "SELECT id, path, {}, {}, {}, {reread} FROM projects",
            or_zero("size"),
            or_zero("mtime"),
            or_zero("file_missing")
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([], |r| {
            Ok(KnownFile {
                id: r.get(0)?,
                path: r.get(1)?,
                size: r.get(2)?,
                mtime: r.get(3)?,
                missing: r.get::<_, i64>(4)? != 0,
                reread: r.get::<_, i64>(5)? != 0,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The plugins on this computer as the C# app last found them: their names, and the ids its plugin scanner found
    /// inside plugin files. Empty when it hasn't looked yet.
    pub fn installed(&self) -> Result<Installed, LibraryError> {
        Ok(installed_in(&self.conn, self.has("installed_plugins"), self.has("scanned_plugins"))?)
    }

    /// Every save, the most recently written first.
    pub fn saves(&self) -> Result<Vec<Save>, LibraryError> {
        self.saves_and_source().map(|(saves, _)| saves)
    }

    /// [`Library::saves`], and where they came from for the app's own library ("from the app's copy", or from
    /// library.db and why: `mo_library::list_copy`), for the log; None for any other library.
    pub fn saves_and_source(&self) -> Result<(Vec<Save>, Option<String>), LibraryError> {
        // The app's own songs.db reads its list quickly: no copy of it is needed.
        if self.has("project_info") {
            return Ok((self.summaries("", [])?, Some("from songs.db".to_owned())));
        }
        // For the C# app's library, from the app's small copy of the list when the library hasn't changed since.
        crate::list_copy::saves(
            &self.path,
            &self.summaries,
            |each| self.summaries_each("", [], each),
            |st| {
                let cols = SaveColumns::of(st);
                st.query_map([], |r| Ok(cols.save(r)))?.collect()
            },
        )
    }

    /// The save at this path (ignoring case, as the library does), if the library has it.
    pub fn save_at(&self, path: &str) -> Result<Option<Save>, LibraryError> {
        Ok(self.summaries("WHERE p.path = ?1", [path])?.into_iter().next())
    }

    pub(crate) fn summaries<P: rusqlite::Params>(&self, filter: &str, args: P) -> Result<Vec<Save>, LibraryError> {
        self.summaries_each(filter, args, &mut |_| {})
    }

    /// The saves the list query finds, newest first, handing `each` every row as it's read.
    fn summaries_each<P: rusqlite::Params>(
        &self,
        filter: &str,
        args: P,
        each: &mut dyn FnMut(&Row<'_>),
    ) -> Result<Vec<Save>, LibraryError> {
        let mut st = self.conn.prepare(&format!("{} {filter} ORDER BY p.mtime DESC", self.summaries))?;
        let cols = SaveColumns::of(&st);
        let rows = st.query_map(args, |r| {
            each(r);
            Ok(cols.save(r))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// How long FL Studio had each of these saves open, in minutes, as its reader kept it ("Time spent" among the
    /// save's details, from FL's own count): only those that have it. Reads and uncompresses each save's details, so
    /// call it away from the window's thread, for the few saves wanted (each song's newest FL save).
    pub fn minutes_spent(&self, ids: &[i64]) -> Result<HashMap<i64, u32>, LibraryError> {
        let mut found = HashMap::new();
        let packed = self.has("project_info");
        let mut st = if packed {
            self.conn.prepare("SELECT info FROM project_info WHERE project_id = ?1")?
        } else if self.columns.iter().any(|c| c == "info") {
            self.conn.prepare("SELECT info FROM projects WHERE id = ?1")?
        } else {
            return Ok(found);
        };
        for id in ids {
            let info: Option<String> = st
                .query_row([id], |r| {
                    Ok(match r.get_ref(0)? {
                        ValueRef::Blob(b) if packed => {
                            crate::songs_db::inflate(b).ok().map(|t| String::from_utf8_lossy(&t).into_owned())
                        }
                        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                        _ => None,
                    })
                })
                .optional()?
                .flatten();
            if let Some(minutes) = info.as_deref().and_then(minutes_in) {
                found.insert(*id, minutes);
            }
        }
        Ok(found)
    }

    /// One save with its plugins, samples and what its reader found; `None` when there's no save with this id.
    pub fn detail(&self, id: i64) -> Result<Option<SaveDetail>, LibraryError> {
        // One read for all of it, so a scan the C# app saves meanwhile can't mix old counts with new lists.
        let read = self.conn.unchecked_transaction()?;
        let Some(save) = self.summaries("WHERE p.id = ?1", [id])?.into_iter().next() else { return Ok(None) };
        let row = self
            .conn
            .query_row("SELECT * FROM projects WHERE id = ?1", [id], |r| {
                let d = SaveDetail {
                    title: text(r, "title"),
                    can_extract_midi: int(r, "can_midi") == Some(1),
                    can_extract_presets: int(r, "can_presets") == Some(1),
                    ..SaveDetail::default()
                };
                Ok((d, text(r, "info")))
            })
            .optional()?;
        let Some((mut d, info)) = row else { return Ok(None) };
        // The app's own songs.db keeps them compressed in a table of their own ([`crate::songs_db`]). Ones that can't
        // be uncompressed (a bad sector) read as none, as JSON that can't be read does.
        let info = if self.has("project_info") {
            let blob: Option<Vec<u8>> = self
                .conn
                .query_row("SELECT info FROM project_info WHERE project_id = ?1", [id], |r| r.get(0))
                .optional()?;
            blob.and_then(|b| crate::songs_db::inflate(&b).ok())
                .map(|t| String::from_utf8_lossy(&t).into_owned())
                .unwrap_or_default()
        } else {
            info
        };
        read_info(&info, &mut d);
        d.save = save;
        // Both in the order they were written (asked for: an index may hold them in another), which the sorts below
        // keep for two of the same name.
        if self.has("plugins") {
            let mut st = self.conn.prepare("SELECT * FROM plugins WHERE project_id = ?1 ORDER BY rowid")?;
            d.plugins = st
                .query_map([id], |r| {
                    Ok(ProjectPlugin {
                        name: text(r, "name"),
                        vendor: text(r, "vendor"),
                        kind: plugin_kind(int(r, "kind").unwrap_or(0)),
                        format: text(r, "format"),
                        path: text(r, "path"),
                        installed: int(r, "installed") == Some(1),
                    })
                })?
                .collect::<Result<_, _>>()?;
        }
        if self.has("samples") {
            let mut st = self.conn.prepare("SELECT * FROM samples WHERE project_id = ?1 ORDER BY rowid")?;
            d.samples = st
                .query_map([id], |r| {
                    Ok(ProjectSample {
                        path: text(r, "path"),
                        found: int(r, "found") == Some(1),
                        unplayed: int(r, "unplayed") == Some(1),
                        muted: int(r, "unplayed") == Some(2),
                    })
                })?
                .collect::<Result<_, _>>()?;
        }
        drop(read);
        // In the order a save read live gives them (read.rs), so the panel doesn't change order once the watch reads
        // the save again: instruments first then the rest by name, missing samples first then by path, ignoring case.
        d.plugins.sort_by_cached_key(|p| (p.kind != PluginKind::Instrument, case::to_lower(&p.name)));
        d.samples.sort_by_cached_key(|s| (s.found, case::to_lower(&s.path)));
        Ok(Some(d))
    }

    /// Every save's samples as the projects store them (a full path, a relative one, or a file name), by save id: for
    /// the backup, which takes the samples each song uses along with it.
    pub fn sample_paths(&self) -> Result<HashMap<i64, Vec<String>>, LibraryError> {
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        if !self.has("samples") {
            return Ok(out);
        }
        let mut st = self.conn.prepare("SELECT project_id, path FROM samples")?;
        let rows = st.query_map([], |r| Ok((int(r, "project_id").unwrap_or(0), text(r, "path"))))?;
        for row in rows {
            let (project, path) = row?;
            out.entry(project).or_default().push(path);
        }
        Ok(out)
    }

    /// [`Library::sample_paths`], for these saves only.
    pub fn sample_paths_of(&self, saves: &[i64]) -> Result<HashMap<i64, Vec<String>>, LibraryError> {
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        if !self.has("samples") {
            return Ok(out);
        }
        let mut st = self.conn.prepare("SELECT path FROM samples WHERE project_id = ?1")?;
        for &id in saves {
            let paths = st.query_map([id], |r| Ok(text(r, "path")))?.collect::<Result<Vec<String>, _>>()?;
            out.insert(id, paths);
        }
        Ok(out)
    }

    /// The saves that use one of these sample files, as the library last read them: each with the sample's path as
    /// stored and the save's path. A file matches as Clean up matches them (letter case, `/` or `\\`, and the drive
    /// letter aside: a save made when the drive was F: still counts now it's K:). A path stored relative to its save
    /// isn't one of these files. For Space's Free the space: a save in another folder can name a project's copy.
    pub fn saves_using(&self, files: &[String]) -> Result<Vec<(String, String)>, LibraryError> {
        let wanted: HashSet<String> =
            files.iter().map(|f| crate::plugins::sample_key(f)).filter(|k| !k.is_empty()).collect();
        if wanted.is_empty() || !self.has("samples") || !self.has("projects") {
            return Ok(Vec::new());
        }
        let mut st = self.conn.prepare(
            "SELECT s.path AS path, p.path AS project_path FROM samples s JOIN projects p ON p.id = s.project_id",
        )?;
        let rows = st.query_map([], |r| Ok((text(r, "path"), text(r, "project_path"))))?;
        let mut out = Vec::new();
        for row in rows {
            let (sample, save) = row?;
            if wanted.contains(&crate::plugins::sample_key(&sample)) {
                out.push((sample, save));
            }
        }
        Ok(out)
    }

    /// Your say on which saves are one song (table `song_choices`).
    pub fn song_choices(&self) -> Result<SongChoices, LibraryError> {
        if !self.has("song_choices") {
            return Ok(SongChoices::default());
        }
        let mut st = self.conn.prepare("SELECT kind, a, b FROM song_choices")?;
        let rows: Vec<(String, String, String)> =
            st.query_map([], |r| Ok((text(r, "kind"), text(r, "a"), text(r, "b"))))?.collect::<Result<_, _>>()?;
        Ok(SongChoices::from_rows(rows.iter().map(|(k, a, b)| (k.as_str(), a.as_str(), b.as_str()))))
    }

    /// Every setting whose key starts with `prefix` (as spelt), with its text; one that isn't text is left out. The
    /// settings are a short table, so they're all looked at: no character in `prefix` is read as a pattern.
    pub fn settings_starting(&self, prefix: &str) -> Result<Vec<(String, String)>, LibraryError> {
        if !self.has("settings") {
            return Ok(Vec::new());
        }
        let mut st = self.conn.prepare("SELECT key, value FROM settings")?;
        let mut rows = st.query([])?;
        let mut found = Vec::new();
        while let Some(r) = rows.next()? {
            if let (ValueRef::Text(key), ValueRef::Text(value)) = (r.get_ref("key")?, r.get_ref("value")?)
                && key.starts_with(prefix.as_bytes())
            {
                found.push((String::from_utf8_lossy(key).into_owned(), String::from_utf8_lossy(value).into_owned()));
            }
        }
        Ok(found)
    }

    /// A setting the C# app keeps, if it's set.
    pub fn setting(&self, key: &str) -> Result<Option<String>, LibraryError> {
        if !self.has("settings") {
            return Ok(None);
        }
        let mut st = self.conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        let mut rows = st.query([key])?;
        // A value of NULL is no value, as in the C# app.
        Ok(rows.next()?.and_then(|r| match r.get_ref("value") {
            Ok(ValueRef::Text(t)) => Some(String::from_utf8_lossy(t).into_owned()),
            _ => None,
        }))
    }

    /// A setting that holds a list (kept as JSON); empty when it isn't set or can't be read.
    pub fn list_setting(&self, key: &str) -> Result<Vec<String>, LibraryError> {
        let Some(json) = self.setting(key)? else { return Ok(Vec::new()) };
        Ok(serde_json::from_str::<Vec<String>>(&json).unwrap_or_default())
    }

    /// A setting's text, or `None` when it isn't set (or is NULL); a value that isn't text is an error, never no value.
    pub fn strict_setting(&self, key: &str) -> Result<Option<String>, LibraryError> {
        if !self.has("settings") {
            return Ok(None);
        }
        let mut st = self.conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        let mut rows = st.query([key])?;
        let Some(r) = rows.next()? else { return Ok(None) };
        match r.get_ref("value")? {
            ValueRef::Null => Ok(None),
            ValueRef::Text(t) => Ok(Some(String::from_utf8_lossy(t).into_owned())),
            _ => Err(LibraryError::Setting { key: key.to_owned(), why: "it isn't text".to_owned() }),
        }
    }

    /// A list setting, as [`Library::list_setting`], but one that isn't a list of text is an error rather than no
    /// folders: for where an empty list would let something of yours be removed.
    pub fn strict_list_setting(&self, key: &str) -> Result<Vec<String>, LibraryError> {
        if self.has("settings") {
            let mut st = self.conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
            let mut rows = st.query([key])?;
            if let Some(r) = rows.next()? {
                let bad = |why: String| LibraryError::Setting { key: key.to_owned(), why };
                return match r.get_ref("value")? {
                    ValueRef::Null => Ok(Vec::new()),
                    ValueRef::Text(t) => serde_json::from_str::<Option<Vec<String>>>(&String::from_utf8_lossy(t))
                        .map(Option::unwrap_or_default)
                        .map_err(|e| bad(format!("it isn't a list of folders ({e})"))),
                    _ => Err(bad("it isn't text".to_owned())),
                };
            }
        }
        Ok(Vec::new())
    }

    /// The project folders the app scans.
    pub fn roots(&self) -> Result<Vec<String>, LibraryError> {
        if !self.has("roots") {
            return Ok(Vec::new());
        }
        let mut st = self.conn.prepare("SELECT path FROM roots ORDER BY path")?;
        Ok(st.query_map([], |r| Ok(text(r, "path")))?.collect::<Result<_, _>>()?)
    }

    /// The copies the old C# app's Fix made and still asked about (its Keep or Delete) when the app took its library
    /// over: until Keep, a song opened its original, so the Songs list leaves these out. Nothing here adds to them:
    /// Space's own "(fixed)" projects are kept on a note of their own (`mo_app::space_fix_note`).
    pub fn pending_fixes(&self) -> Result<PathSet, LibraryError> {
        if !self.has("settings") {
            return Ok(PathSet::default());
        }
        let mut st = self.conn.prepare("SELECT value FROM settings WHERE key LIKE 'fix_check:%' AND value <> ''")?;
        let paths = st.query_map([], |r| Ok(case::key(&text(r, "value"))))?.collect::<Result<_, _>>()?;
        Ok(PathSet(paths))
    }

    /// Every tag and how many saves have it, the most used first.
    pub fn all_tags(&self) -> Result<Vec<(String, u32)>, LibraryError> {
        if !self.has("tags") {
            return Ok(Vec::new());
        }
        let mut st = self.conn.prepare("SELECT tag, COUNT(*) AS n FROM tags GROUP BY tag ORDER BY n DESC, tag")?;
        let tags =
            st.query_map([], |r| Ok((text(r, "tag"), int(r, "n").and_then(|n| u32::try_from(n).ok()).unwrap_or(0))))?;
        Ok(tags.collect::<Result<_, _>>()?)
    }

    /// How many of your projects use each sample, how many of those were saved since `recent_since` (local time), and
    /// the years they were saved in, as the C# app's `SampleUsageByAge` (for the Sounds page's "Used in" and Most
    /// liked). One entry per path, ignoring case (all of a path's letters, where SQLite's own grouping only knew A to
    /// Z); projects whose file has gone don't count. `rules` leave out saves that hold a sample without playing it
    /// (Settings, Sounds). Every save the library keeps counts, as in the C# app.
    pub fn sample_usage(&self, recent_since: NaiveDateTime, rules: UsageRules) -> Result<Vec<SampleUse>, LibraryError> {
        Ok(self.sample_usage_with_projects(recent_since, rules, &|_| true)?.uses)
    }

    /// [`Library::sample_usage`], with the file of each project counted and when it was last saved, read in the same
    /// pass (its path is beside the date the count reads already), and the song it's a save of, as the Songs page
    /// groups saves: the Sounds page counts the songs a sound is used in, and its card names them. Only the saves
    /// `listed` says the Songs page lists (by path) count and are grouped, so a sound in an FL backup copy or a Fix
    /// copy waiting for Keep isn't in a song the Songs page doesn't show (`mo_app::live::Listed`).
    pub fn sample_usage_with_projects(
        &self,
        recent_since: NaiveDateTime,
        rules: UsageRules,
        listed: &dyn Fn(&str) -> bool,
    ) -> Result<SampleUsage, LibraryError> {
        if !self.has("samples") {
            return Ok(SampleUsage::default());
        }
        // One read for all of it, so a scan writing to the library meanwhile can't add a save whose samples are counted
        // here but which isn't among the saves grouped into songs (it would count as a song of its own).
        let _read = self.conn.unchecked_transaction()?;
        // A time the clocks skipped (the hour lost in spring) is read as the hour after; one they went through twice,
        // as the first.
        let since = recent_since
            .and_local_timezone(Local)
            .earliest()
            .or_else(|| (recent_since + chrono::Duration::hours(1)).and_local_timezone(Local).earliest())
            .map_or_else(|| recent_since.and_utc().timestamp(), |t| t.timestamp());
        let notes = i64::from(rules.needs_notes);
        let mut st = self.conn.prepare("SELECT name FROM pragma_table_info('samples')")?;
        let has_unplayed = st.query_map([], |r| r.get::<_, String>(0))?.any(|c| c.is_ok_and(|c| c == "unplayed"));
        // An older library has no `unplayed` (every sample counts as played) or no `file_missing` (every file is there).
        let unplayed = if has_unplayed { "s.unplayed" } else { "0" };
        let present = if self.columns.contains("file_missing") { "COALESCE(p.file_missing, 0) = 0" } else { "1" };

        // A sound muted in a song's newest save doesn't count for that song at all: its older saves (and copies of
        // them elsewhere) are left out too.
        let real = RealDates::now();
        let leave_muted_out = rules.not_muted_in_newest && has_unplayed;
        // The saves as songs, read once: for the songs' newest saves, and to date each sample's first use by. The
        // saves the Songs page doesn't list don't count at all.
        let (saves, unlisted): (Vec<Save>, Vec<Save>) = self.saves()?.into_iter().partition(|s| listed(&s.path));
        let mut hidden: HashSet<i64> = unlisted.iter().map(|s| s.id).collect();
        let songs = crate::songs::group_songs(&saves, &self.song_choices()?, &real);
        let first_uses = crate::first_use::FirstUses::new(&songs, &real);
        // Each save's song (its place in `songs`) and the song's name, for the projects counted to say which song
        // they're a save of (Solomon's F12 note of 23 Nov 2026: a sound "used in 44 projects" was in 44 saves of one).
        // A copy (the same file as one of the song's saves, in another folder) says so: the Songs page hides it.
        let mut song_of: HashMap<i64, (u32, Arc<str>, bool)> = HashMap::new();
        for (at, song) in songs.iter().enumerate() {
            let (at, name) = (u32::try_from(at).unwrap_or(u32::MAX), Arc::<str>::from(song.name.as_str()));
            for save in song.saves() {
                song_of.insert(save.id, (at, name.clone(), false));
            }
            for copy in &song.copies {
                song_of.insert(copy.id, (at, name.clone(), true));
            }
        }
        // A project the saves didn't list (it can't be grouped) is a song of its own, numbered after the rest, unless
        // `listed` hides it.
        let mut alone = u32::try_from(songs.len()).unwrap_or(u32::MAX);
        let mut newest: HashMap<i64, i64> = HashMap::new();
        let mut muted: HashSet<(i64, String)> = HashSet::new();
        if leave_muted_out {
            for song in &songs {
                for save in song.older.iter().chain(&song.copies).chain([&song.latest]) {
                    newest.insert(save.id, song.latest.id);
                }
            }
            let mut st = self.conn.prepare("SELECT project_id, path FROM samples WHERE unplayed = 2")?;
            let rows = st.query_map([], |r| Ok((int(r, "project_id").unwrap_or(0), text(r, "path"))))?;
            for row in rows {
                let (project, path) = row?;
                if newest.get(&project) == Some(&project) {
                    muted.insert((project, case::to_lower(&path)));
                }
            }
        }

        // One way of counting whatever the rules: grouped ignoring case, in the order each path first appears, each
        // project once.
        let mut st = self.conn.prepare(&format!(
            "SELECT s.path, s.project_id, p.mtime, p.path AS project_path FROM samples s
             JOIN projects p ON p.id = s.project_id WHERE {present} AND (?1 = 0 OR {unplayed} <> 1)"
        ))?;
        let mut rows = st.query([notes])?;
        struct Group {
            path: String,
            projects: HashSet<i64>,
            recent: u32,
            years: Vec<i32>,
        }
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Group> = HashMap::new();
        let mut projects: HashMap<i64, ProjectFile> = HashMap::new();
        while let Some(r) = rows.next()? {
            let (path, project, mtime) = (text(r, "path"), int(r, "project_id").unwrap_or(0), int(r, "mtime"));
            if hidden.contains(&project) {
                continue;
            }
            if !muted.is_empty() {
                let save = *newest.get(&project).unwrap_or(&project);
                if muted.contains(&(save, case::to_lower(&path))) {
                    continue;
                }
            }
            // The project's file, the first time it's met.
            if let std::collections::hash_map::Entry::Vacant(e) = projects.entry(project) {
                let path = text(r, "project_path");
                let (song, song_name, copy) = match song_of.get(&project) {
                    Some(song) => song.clone(),
                    None if !listed(&path) => {
                        hidden.insert(project);
                        continue;
                    }
                    None => {
                        let song = alone;
                        alone = alone.saturating_add(1);
                        let name = crate::songs::split(mo_formats::paths::stem(mo_formats::paths::file_name(&path))).0;
                        (song, Arc::from(name.as_str()), false)
                    }
                };
                let recent = mtime.is_some_and(|m| m >= since);
                e.insert(ProjectFile { id: project, path, mtime: mtime.unwrap_or(0), song, song_name, recent, copy });
            }
            let key = case::key(&path);
            let group = match groups.entry(key) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    order.push(e.key().clone());
                    e.insert(Group { path, projects: HashSet::new(), recent: 0, years: Vec::new() })
                }
            };
            if group.projects.insert(project) {
                if mtime.is_some_and(|m| m >= since) {
                    group.recent += 1;
                }
                if let Some(t) = mtime.and_then(local) {
                    group.years.push(t.year());
                }
            }
        }
        let uses = order
            .into_iter()
            .filter_map(|key| groups.remove(&key))
            .map(|mut g| {
                g.years.sort_unstable();
                g.years.dedup();
                let first_used = first_uses.of(&g.projects);
                let mut project_ids: Vec<i64> = g.projects.into_iter().collect();
                project_ids.sort_unstable();
                SampleUse {
                    path: g.path,
                    projects: u32::try_from(project_ids.len()).unwrap_or(u32::MAX),
                    recent: g.recent,
                    years: g.years,
                    project_ids,
                    first_used,
                }
            })
            .collect();
        Ok(SampleUsage { uses, projects })
    }
}

/// How your projects use samples, from [`Library::sample_usage_with_projects`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SampleUsage {
    /// Each sample path's use, as [`Library::sample_usage`] gives it.
    pub uses: Vec<SampleUse>,
    /// The file of each project counted there, by id.
    pub projects: HashMap<i64, ProjectFile>,
}

/// A project's file, as [`Library::sample_usage_with_projects`] gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFile {
    /// The save's id in the library (the Songs page opens it by that).
    pub id: i64,
    pub path: String,
    /// When it was last saved, as the scan saw it: Unix seconds.
    pub mtime: i64,
    /// Which song it's a save of, as the Songs page groups saves: the same number for every save of one song, within
    /// one read.
    pub song: u32,
    /// That song's name, as the Songs page shows it ("bass junkie_50k" for "bass junkie_50k_26"), shared by its saves.
    pub song_name: Arc<str>,
    /// Whether it was saved since the date the counts were asked for (as [`SampleUse::recent`] counts).
    pub recent: bool,
    /// The same file as one of its song's saves, found in another folder ([`crate::songs::Song::copies`]): the Songs
    /// page hides it, and doesn't count it as a save.
    pub copy: bool,
}

/// Which saves count as using a sample (Settings, Sounds), for the DAWs whose reader can tell (FL Studio so far).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageRules {
    /// Only where the sample's channel has notes or clips.
    pub needs_notes: bool,
    /// Not in a song whose newest save has it muted.
    pub not_muted_in_newest: bool,
}

/// One sample path's use across your projects, from [`Library::sample_usage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleUse {
    /// As one of the projects stores it: a full path, a relative one, or just a file name.
    pub path: String,
    pub projects: u32,
    /// How many of `projects` were saved since the date asked about.
    pub recent: u32,
    /// The years those projects were last saved in, oldest first.
    pub years: Vec<i32>,
    /// The projects themselves, by id, smallest first.
    pub project_ids: Vec<i64>,
    /// When you first used it in a song, comparing each song's saves ([`crate::first_use`]): a newer save of an old
    /// song doesn't make it newer. None when no save that has it has a real date. Local time.
    pub first_used: Option<NaiveDateTime>,
}

/// The C# app's list query: each save's own columns (as many as this library has, leaving out `info`) with its
/// counts, tags and plugin names. A count from a table the library lacks is none.
fn summaries_query(columns: &[String], tables: &HashSet<String>) -> String {
    let mut list: Vec<String> =
        columns.iter().filter(|c| c.as_str() != "info").map(|c| format!("p.\"{}\"", c.replace('"', "\"\""))).collect();
    let mut sub = |table: &str, sql: &str, name: &str| {
        list.push(if tables.contains(table) { format!("({sql}) AS {name}") } else { format!("NULL AS {name}") });
    };
    sub("plugins", "SELECT COUNT(*) FROM plugins WHERE project_id = p.id", "plugin_count");
    sub("plugins", "SELECT COUNT(*) FROM plugins WHERE project_id = p.id AND installed = 0", "missing_plugins");
    sub("samples", "SELECT COUNT(*) FROM samples WHERE project_id = p.id", "sample_count");
    sub("samples", "SELECT COUNT(*) FROM samples WHERE project_id = p.id AND found = 0", "missing_samples");
    sub("tags", "SELECT group_concat(tag, char(31)) FROM tags WHERE project_id = p.id", "tag_list");
    // Each to-do as "done, added, text" apart by char(30), in your order. A library made before to-dos has none.
    sub(
        "todos",
        "SELECT group_concat(done || char(30) || added || char(30) || text, char(31) ORDER BY n) FROM todos \
         WHERE project_id = p.id",
        "todo_list",
    );
    // In the order the save's plugins were written, whichever index SQLite reads them from (songs.db's holds them by
    // name): the order is asked for, a sort of one save's few names, still without a look at the table.
    sub(
        "plugins",
        "SELECT group_concat(name, char(31) ORDER BY rowid) FROM plugins WHERE project_id = p.id",
        "plugin_list",
    );
    format!("SELECT {} FROM projects p", list.join(", "))
}

// A column that's missing (a library made before it was added) or holds something else reads as empty, as in the C#
// app, rather than failing the whole list.

/// [`Library::installed`] from an open library, given which of its two tables it has.
pub(crate) fn installed_in(conn: &Connection, names: bool, scans: bool) -> rusqlite::Result<Installed> {
    let mut installed = Installed::default();
    if names {
        let mut st = conn.prepare("SELECT name, name_key FROM installed_plugins")?;
        let rows: Vec<(String, String)> =
            st.query_map([], |r| Ok((text(r, "name"), text(r, "name_key"))))?.collect::<Result<_, _>>()?;
        for (name, key) in rows {
            installed.names.insert(case::to_lower(&name));
            installed.keys.insert(key);
        }
    }
    if scans {
        let mut st = conn.prepare("SELECT id, path FROM scanned_plugins")?;
        let rows: Vec<(String, String)> =
            st.query_map([], |r| Ok((text(r, "id"), text(r, "path"))))?.collect::<Result<_, _>>()?;
        installed = installed.with_scans(rows);
    }
    Ok(installed)
}

pub(crate) fn text(r: &Row<'_>, col: &str) -> String {
    match r.get_ref(col) {
        Ok(ValueRef::Text(t)) => String::from_utf8_lossy(t).into_owned(),
        _ => String::new(),
    }
}

/// A text column as [`text`] reads it, held in the value itself when it's short (no piece of memory of its own).
pub(crate) fn short(r: &Row<'_>, col: &str) -> smol_str::SmolStr {
    match r.get_ref(col) {
        Ok(ValueRef::Text(t)) => match String::from_utf8_lossy(t) {
            std::borrow::Cow::Borrowed(t) => t.into(),
            std::borrow::Cow::Owned(t) => t.into(),
        },
        _ => smol_str::SmolStr::default(),
    }
}

pub(crate) fn int(r: &Row<'_>, col: &str) -> Option<i64> {
    match r.get_ref(col) {
        Ok(ValueRef::Integer(i)) => Some(i),
        _ => None,
    }
}

/// Unix seconds as local time, as the C# app shows them.
pub(crate) fn local(seconds: i64) -> Option<NaiveDateTime> {
    chrono::DateTime::from_timestamp(seconds, 0).map(|t| t.with_timezone(&Local).naive_local())
}

/// The detail FL saves have for how long FL Studio had them open (`mo_formats::fl`).
pub(crate) const TIME_SPENT: &str = "Time spent";

/// The minutes in a save's details' "Time spent" ("2 h 24 min", "13 min": `mo_formats::fl::project_time`), from the
/// details as they're kept (JSON); none when it hasn't one.
pub(crate) fn minutes_in(info: &str) -> Option<u32> {
    let info: serde_json::Value = serde_json::from_str(info).ok()?;
    minutes_of(info.get("Details")?.get(TIME_SPENT)?.as_str()?)
}

/// The minutes in FL's "Time spent" as its reader words it ("2 h 24 min", "13 min").
pub(crate) fn minutes_of(text: &str) -> Option<u32> {
    let mut minutes = 0u32;
    let mut words = text.split_whitespace();
    let mut any = false;
    while let (Some(n), Some(unit)) = (words.next(), words.next()) {
        let n: u32 = n.parse().ok()?;
        minutes = minutes.checked_add(match unit {
            "h" => n.checked_mul(60)?,
            "min" => n,
            _ => return None,
        })?;
        any = true;
    }
    any.then_some(minutes)
}

/// The to-dos as [`summaries_query`] reads them: "done\u{1e}added\u{1e}text", apart by `\u{1f}`. One that can't be
/// read that way is left out.
fn todo_list(s: &str) -> Vec<crate::Todo> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split('\u{1f}')
        .filter_map(|one| {
            let mut parts = one.splitn(3, '\u{1e}');
            let done = parts.next()? == "1";
            let added = parts.next()?.parse().ok()?;
            Some(crate::Todo { text: parts.next()?.to_owned(), done, added })
        })
        .collect()
}

fn split_list(s: &str) -> Vec<String> {
    if s.is_empty() { Vec::new() } else { s.split('\u{1f}').map(str::to_owned).collect() }
}

fn confidence(n: i64) -> Confidence {
    match n {
        0 => Confidence::Full,
        1 => Confidence::Partial,
        2 => Confidence::Heuristic,
        _ => Confidence::Catalogue,
    }
}

pub(crate) fn plugin_kind(n: i64) -> PluginKind {
    match n {
        1 => PluginKind::Instrument,
        2 => PluginKind::Effect,
        3 => PluginKind::NoteEffect,
        _ => PluginKind::Unknown,
    }
}

/// Where each of a save's columns is in a list query, found once per query rather than by name for every field of
/// every row; `None` for a column this library doesn't have.
struct SaveColumns {
    id: Option<usize>,
    path: Option<usize>,
    name: Option<usize>,
    daw: Option<usize>,
    folder: Option<usize>,
    size: Option<usize>,
    mtime: Option<usize>,
    tempo: Option<usize>,
    version: Option<usize>,
    confidence: Option<usize>,
    file_missing: Option<usize>,
    error: Option<usize>,
    last_opened: Option<usize>,
    plugin_count: Option<usize>,
    sample_count: Option<usize>,
    missing_plugins: Option<usize>,
    missing_samples: Option<usize>,
    tag_list: Option<usize>,
    todo_list: Option<usize>,
    plugin_list: Option<usize>,
    hardware: Option<usize>,
    status: Option<usize>,
    rating: Option<usize>,
    favourite: Option<usize>,
    musical_key: Option<usize>,
    detected_key: Option<usize>,
    created: Option<usize>,
    note_count: Option<usize>,
    length_bars: Option<usize>,
    track_count: Option<usize>,
    notes: Option<usize>,
}

impl SaveColumns {
    fn of(st: &Statement<'_>) -> SaveColumns {
        let at = |name: &str| st.column_index(name).ok();
        SaveColumns {
            id: at("id"),
            path: at("path"),
            name: at("name"),
            daw: at("daw"),
            folder: at("folder"),
            size: at("size"),
            mtime: at("mtime"),
            tempo: at("tempo"),
            version: at("version"),
            confidence: at("confidence"),
            file_missing: at("file_missing"),
            error: at("error"),
            last_opened: at("last_opened"),
            plugin_count: at("plugin_count"),
            sample_count: at("sample_count"),
            missing_plugins: at("missing_plugins"),
            missing_samples: at("missing_samples"),
            tag_list: at("tag_list"),
            todo_list: at("todo_list"),
            plugin_list: at("plugin_list"),
            hardware: at("hardware"),
            status: at("status"),
            rating: at("rating"),
            favourite: at("favourite"),
            musical_key: at("musical_key"),
            detected_key: at("detected_key"),
            created: at("created"),
            note_count: at("note_count"),
            length_bars: at("length_bars"),
            track_count: at("track_count"),
            notes: at("notes"),
        }
    }

    fn save(&self, r: &Row<'_>) -> Save {
        let value = |c: Option<usize>| c.and_then(|c| r.get_ref(c).ok());
        let text_or = |c: Option<usize>| match value(c) {
            Some(ValueRef::Text(t)) => Some(String::from_utf8_lossy(t).into_owned()),
            _ => None,
        };
        let text = |c: Option<usize>| text_or(c).unwrap_or_default();
        let int = |c: Option<usize>| match value(c) {
            Some(ValueRef::Integer(i)) => Some(i),
            _ => None,
        };
        let count = |c: Option<usize>| int(c).and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
        // A count that's -1 when unknown.
        let known = |c: Option<usize>| int(c).and_then(|n| i32::try_from(n).ok()).unwrap_or(-1);
        let mtime = int(self.mtime).unwrap_or(0);
        let status = text(self.status);
        let mut tags = split_list(&text(self.tag_list));
        tags.sort();
        Save {
            id: int(self.id).unwrap_or(0),
            path: text(self.path),
            name: text(self.name),
            daw: text(self.daw),
            folder: text(self.folder),
            size: int(self.size).unwrap_or(0),
            modified: local(mtime).unwrap_or_default(),
            mtime,
            tempo: match value(self.tempo) {
                Some(ValueRef::Real(t)) => Some(t),
                _ => None,
            },
            version: text(self.version),
            confidence: confidence(int(self.confidence).unwrap_or(0)),
            file_missing: int(self.file_missing) == Some(1),
            error: text_or(self.error),
            last_opened: int(self.last_opened).and_then(local),
            plugin_count: count(self.plugin_count),
            sample_count: count(self.sample_count),
            missing_plugins: count(self.missing_plugins),
            missing_samples: count(self.missing_samples),
            tags,
            plugin_names: split_list(&text(self.plugin_list)),
            hardware: text(self.hardware).split(", ").filter(|h| !h.is_empty()).map(str::to_owned).collect(),
            // An empty status is an idea, as in the C# app.
            status: if status.is_empty() { STATUSES[0].to_owned() } else { status },
            rating: int(self.rating).and_then(|n| i32::try_from(n).ok()).unwrap_or(0),
            favourite: int(self.favourite) == Some(1),
            musical_key: text(self.musical_key),
            detected_key: text(self.detected_key),
            created: int(self.created).and_then(local),
            note_count: known(self.note_count),
            length_bars: known(self.length_bars),
            track_count: known(self.track_count),
            notes: text(self.notes),
            todos: todo_list(&text(self.todo_list)),
            // Learnt later, from the kept details ([`Library::minutes_spent`]).
            minutes_spent: None,
        }
    }
}

/// The reader's findings the C# app keeps as JSON: `{"Tracks": [...], "Details": {...}, "Warnings": [...]}`. As there,
/// one that doesn't read as that shape leaves them all empty.
fn read_info(json: &str, d: &mut SaveDetail) {
    #[derive(serde::Deserialize)]
    struct Info {
        #[serde(rename = "Tracks", default)]
        tracks: Option<Vec<String>>,
        #[serde(rename = "Details", default)]
        details: Option<InOrder>,
        #[serde(rename = "Warnings", default)]
        warnings: Option<Vec<String>>,
    }
    let Ok(info) = serde_json::from_str::<Info>(json) else { return };
    d.tracks = info.tracks.unwrap_or_default();
    d.details = info.details.map(|o| o.0).unwrap_or_default();
    d.warnings = info.warnings.unwrap_or_default();
}

/// A JSON object of text, kept in the order it was written (serde_json's own map would sort it).
struct InOrder(Vec<(String, String)>);

impl<'de> serde::Deserialize<'de> for InOrder {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<InOrder, D::Error> {
        struct Pairs;
        impl<'de> Visitor<'de> for Pairs {
            type Value = InOrder;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object of text")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<InOrder, M::Error> {
                let mut pairs = Vec::new();
                while let Some(pair) = map.next_entry::<String, String>()? {
                    pairs.push(pair);
                }
                Ok(InOrder(pairs))
            }
        }
        d.deserialize_map(Pairs)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn fls_words_for_the_time_read_as_minutes() {
        assert_eq!(super::minutes_of("2 h 24 min"), Some(144));
        assert_eq!(super::minutes_of("13 min"), Some(13));
        assert_eq!(super::minutes_of("3 h"), Some(180));
        assert_eq!(super::minutes_of(""), None);
        assert_eq!(super::minutes_of("about an hour"), None);
        assert_eq!(super::minutes_of("2 days"), None);
        assert_eq!(super::minutes_in(r#"{"Details":{"Time spent":"1 h 5 min"}}"#), Some(65));
        assert_eq!(super::minutes_in(r#"{ "Details": { "Time spent": "2 h" } }"#), Some(120), "spaces too");
        assert_eq!(super::minutes_in(r#"{"Details":{}}"#), None);
        assert_eq!(super::minutes_in("not JSON"), None);
    }

    #[test]
    fn the_librarys_own_connection_refuses_every_write() {
        // Under a fixed name in the build's own folder, never a random temp one.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/mo-library-db-unit");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.db");
        let made = Connection::open(&path).unwrap();
        made.execute_batch("CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT, rating INTEGER); INSERT INTO projects (path, rating) VALUES ('K:/a.flp', 1);").unwrap();
        drop(made);
        let before = std::fs::read(&path).unwrap();

        let lib = Library::open_read_only(&path).unwrap();
        let query_only: i64 = lib.conn.query_row("PRAGMA query_only", [], |r| r.get(0)).unwrap();
        // 2 is memory: a sort never goes to a working file on another drive.
        assert_eq!(lib.conn.query_row("PRAGMA temp_store", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        let full = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None);
        let said = LibraryError::Read(full).to_string();
        assert_eq!(said, format!("Couldn't read the library: {NO_ROOM}"));
        assert!(!NO_ROOM.contains("  "), "{NO_ROOM}");
        let opened = LibraryError::Open { path: "songs.db".into(), why: "database or disk is full".into() };
        assert_eq!(opened.to_string(), format!("Couldn't open the library songs.db: {NO_ROOM}"));
        assert_eq!(query_only, 1);
        assert!(lib.conn.execute("UPDATE projects SET rating = 5", []).is_err());
        assert!(lib.conn.execute_batch("CREATE TABLE x (y)").is_err());
        // Even with query_only switched off again, the file was opened read-only.
        lib.conn.pragma_update(None, "query_only", false).unwrap();
        assert!(lib.conn.execute("UPDATE projects SET rating = 5", []).is_err());
        drop(lib);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_save_with_no_missing_flag_is_known_as_not_missing() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/mo-library-db-null-missing");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.db");
        let made = Connection::open(&path).unwrap();
        made.execute_batch(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT, size INTEGER, mtime INTEGER, \
             detected_key TEXT, note_count INTEGER, file_missing INTEGER DEFAULT 0);
             INSERT INTO projects (path, size, mtime, detected_key, note_count, file_missing)
             VALUES ('K:/a.flp', 1, 2, 'C major', 10, NULL), ('K:/b.flp', 1, 2, 'C major', 10, 1);",
        )
        .unwrap();
        drop(made);
        let known = Library::open_read_only(&path).unwrap().known_files().unwrap();
        let flags: Vec<(bool, bool)> = known.iter().map(|k| (k.missing, k.reread)).collect();
        assert_eq!(flags, [(false, false), (true, true)]);
    }
}
