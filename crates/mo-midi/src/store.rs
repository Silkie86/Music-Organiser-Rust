//! The Rust app's own MIDI index, `midi-index.db`, beside the library: the only MIDI index the app opens. The C#
//! app's `midi.db` is opened once, read-only, to take in the corrections you made there ([`bring_up_to_date`]), and
//! never again after that.
//!
//! Each fact is stored once (rule 23):
//! - `files`: which file the index read, when it was last changed, its size, and what read it, so it's only read again
//!   when one of those changes. Nothing else about a project: its name, folder, DAW and tempo are in the song library,
//!   joined by path (letter case aside), never by the library's save id, which can change.
//! - `notes`: each set of notes once, with the facts that come from the notes alone (how many, bars, lowest and
//!   highest, pitch-class shares, shape). A pattern kept through 36 saves of a song is stored once, where the C#
//!   `midi.db` stores it 36 times. Notes keep MIDI 2.0's 16-bit velocity and their attribute (rule 22), so two files
//!   with the same notes played harder are two rows (`sound`), which share the C# app's note `hash` (timing and keys
//!   only), by which the page groups copies and your corrections hold.
//! - `note_data`: the notes themselves ([`NOTE_BYTES`] each), in a table of their own, so the rows the list reads pack
//!   tightly and the list never goes past the notes: only the piano roll and a key read again open them.
//! - `parts`: where each set of notes was found and what its names say: one row per part per file.
//! - `keys`: `mo-harmony`'s key reading of each set of notes (8 bytes, [`KeyFact`]), with what read it
//!   ([`keys::VERSION`]) and how (the kind the notes were heard as, and whether they're a piece cut from a longer
//!   stretch), so it's read again from the stored notes, without opening any file, when the finder gets better or the
//!   kind changes (rule 7). It's per set of notes, velocities and all: a stray soft touch isn't heard. A table of its
//!   own, so the list reads it without going past the notes, and finding what to read again is one index lookup.
//! - `shapes`: each set of notes' shape in any key (8 bytes, [`crate::analyser::shape_of`]), so a pack's loop in
//!   every key is one line on the page. A table of its own, added after layout 2 came out: an index made before it
//!   gets the table when the indexer opens it, and its shapes from the stored notes after the next read.
//! - `slots`: how long each set of notes plays each pitch class in every two quarter notes ([`crate::fit::slots_of`]):
//!   what a search for parts that go with a song sorts every part by first ([`slots`]). Added the same way as
//!   `shapes`, with what made them, so they're made again from the stored notes when that changes.
//! - `your_roles`, `your_octaves`: what you said about a set of notes, by its note hash, so it holds for every copy: the
//!   ones you made in the C# app, taken in once, and the Rust app's own, which win (a row with no value says "back to
//!   the app's guess", which wins too).
//! - `about`: what the index says of itself: when the C# app's corrections were taken in.
//!
//! The layout has a number (`PRAGMA user_version`, [`LAYOUT`]). An index of an older layout is copied into a new file
//! of this one, checked row by row against it, and then given its name ([`MidiStore::open`]): never changed in place.
//!
//! Writes happen on one connection, in batches, from the indexer's one saving thread; the page reads on its own
//! connections, so neither waits (rule 12).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mo_formats::dates::RealDates;
use mo_formats::{NoteAttribute, NoteEvent, case};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::analyser;
use crate::extract::Found;
use crate::fit;
use crate::index::{MidiError, MidiIndex, Source, SourceKind, StoredPhrase};
use crate::index::{features_at, short_text};
use crate::keys;
use crate::made::made;
use crate::member::PhraseMember;
use crate::roles::{Role, RoleWhy};
use mo_harmony::{KeyFact, Slot};
use smol_str::SmolStr;

mod slots;

pub use slots::SlotBook;

/// The index's file name, in the same folder as the library.
pub const FILE_NAME: &str = "midi-index.db";

/// Marks a file as `midi-index.db` ("MOMI"), so the C# `midi.db` or another app's database is never taken for it.
const APPLICATION_ID: i64 = 0x4D4F_4D49;

/// The tables, as this app's layout ([`LAYOUT`]) has them.
const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS files (
        id INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE COLLATE NOCASE,
        kind INTEGER NOT NULL,          -- 0 a project, 1 a .mid file
        mtime INTEGER NOT NULL,         -- Unix seconds; -1 when it couldn't be opened (read again next time)
        size INTEGER NOT NULL,
        version INTEGER NOT NULL,       -- what read it (extract::FILE_VERSION, extract::project_version)
        error TEXT                      -- why it couldn't be read, or NULL
    );
    CREATE TABLE IF NOT EXISTS notes (
        id INTEGER PRIMARY KEY,
        sound TEXT NOT NULL UNIQUE,     -- the hash of its note_data: these exact notes, velocities and all
        hash TEXT NOT NULL,             -- the C# app's note hash: timing and keys only
        count INTEGER NOT NULL,
        bars INTEGER NOT NULL,
        lowest INTEGER NOT NULL,
        highest INTEGER NOT NULL,
        chroma BLOB NOT NULL,           -- 12 bytes, the strongest 255
        features BLOB NOT NULL          -- 48 bytes, 0 to 1 as 0 to 255; the scale counts from the key
    );
    CREATE TABLE IF NOT EXISTS note_data (
        notes INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
        data BLOB NOT NULL              -- NOTE_BYTES a note (encode_notes)
    );
    CREATE TABLE IF NOT EXISTS parts (
        id INTEGER PRIMARY KEY,
        file INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
        notes INTEGER NOT NULL REFERENCES notes(id),
        part TEXT NOT NULL,
        clip TEXT NOT NULL,
        role INTEGER NOT NULL,          -- Role::code
        why INTEGER NOT NULL,           -- RoleWhy::code: which of the analyser's few reasons, made into words on show
        drums INTEGER NOT NULL,
        program INTEGER,
        track_name TEXT NOT NULL,
        members TEXT                    -- PhraseMember::encode, for a phrase joined from clips
    );
    CREATE TABLE IF NOT EXISTS keys (
        notes INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
        version INTEGER NOT NULL,       -- keys::VERSION that read it; 0 not read yet
        role INTEGER NOT NULL,          -- the kind the notes were heard as (Role::code)
        cut INTEGER NOT NULL,           -- 1 for a piece cut from a longer stretch, heard as a window
        fact BLOB                       -- mo-harmony's KeyFact (8 bytes); NULL for drums or no pitched notes
    );
    -- The notes' shape in any key (analyser::shape_of): a loop and the same loop moved up or down share it. Filled
    -- when notes are saved, and for notes saved before this table was there, after a read (indexer::fill_shapes).
    CREATE TABLE IF NOT EXISTS shapes (
        notes INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
        shape INTEGER NOT NULL
    );
    -- How long the notes play each pitch class in every two quarter notes (fit::slots_of), for a search's first
    -- look. Filled when notes are saved; for notes saved before this table was there, or by another version, after
    -- a read (indexer::fill_slots).
    CREATE TABLE IF NOT EXISTS slots (
        notes INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE,
        version INTEGER NOT NULL,       -- fit::SLOTS_VERSION that made them
        data BLOB NOT NULL              -- slots::encode
    );
    -- NULL: back to the app's guess (which wins over the C# app's correction too).
    CREATE TABLE IF NOT EXISTS your_roles (hash TEXT PRIMARY KEY, role INTEGER) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS your_octaves (hash TEXT PRIMARY KEY, octaves INTEGER) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS about (name TEXT PRIMARY KEY, value) WITHOUT ROWID;
";

/// The tables' indexes: made after the rows when the index is copied into a new layout, so each is built once.
const INDEXES: &str = "
    CREATE INDEX IF NOT EXISTS ix_notes_hash ON notes(hash);
    CREATE INDEX IF NOT EXISTS ix_parts_file ON parts(file);
    CREATE INDEX IF NOT EXISTS ix_parts_notes ON parts(notes);
    CREATE INDEX IF NOT EXISTS ix_keys_version ON keys(version);
    CREATE INDEX IF NOT EXISTS ix_slots_version ON slots(version);
";

/// The tables' layout this app makes (`PRAGMA user_version`). 3: a part's reason for its kind as a number
/// (`RoleWhy::code`; 2 kept its words in every row). 2: the notes in `note_data`, a table of their own (1 kept them in
/// the last column of `notes`, and 0 had no `keys`).
pub const LAYOUT: i64 = 3;

/// `about`'s row saying when the C# app's corrections were taken in (Unix seconds).
const TOOK_IN_OLD: &str = "took_in_old_corrections";

/// How long a write waits for another to finish.
const WAIT: Duration = Duration::from_secs(5);

/// Room always left free on the index's disk when it's copied into a new layout.
const SPARE_ROOM: u64 = 256 << 20;

/// One copy into a new layout at a time in this app (the page and Ctrl+K can each read the index at once), and no
/// reader here opens the index while one is being made: a reader opened after the check that nothing has it open, and
/// before the copy takes its name, would be left on the old file on a Mac or Linux.
static BRINGING: Mutex<()> = Mutex::new(());

/// How copying an index of an older layout into this one went ([`copy_to_layout`]).
#[derive(Debug, PartialEq, Eq)]
enum Copied {
    /// Copied, checked and given its name: how many sets of notes and parts it holds.
    Done { notes: i64, parts: i64 },
    /// It was already of this layout (another copy of the app copied it meanwhile).
    Already,
    /// Not this time, and why: the index stays as it was, and it's tried again the next time it's opened.
    NotNow(String),
}

/// Copies the index at `path`, of an older layout, into a new file of this one beside it (`midi-index.db.new-<process>`),
/// checks every row of the copy against the index, and then gives the copy the index's name. The index itself is only
/// read: if anything goes wrong on the way, the copy is thrown away and the index stays as it was. Only done while
/// nothing else has the index open (another copy of the app, or a reader in this one): what that wrote meanwhile would
/// be lost, and the log SQLite keeps beside the index would be read into the new file as if it were its own.
fn copy_to_layout(path: &Path) -> Result<Copied, String> {
    let part = with_ending(path, &format!(".new-{}", std::process::id()));
    remove_with_sides(&part)?;
    let _part = Part(part.clone());
    let Some(old) = path.to_str() else { return Err("its folder's name can't be handed to SQLite".into()) };
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if let Ok(free) = fs4::available_space(dir) {
        // The copy is no bigger than the index and its log: the notes are the same, only packed apart.
        let takes = ["", "-wal"]
            .iter()
            .filter_map(|end| fs::metadata(with_ending(path, end)).ok())
            .map(|m| m.len())
            .sum::<u64>()
            .saturating_add(SPARE_ROOM);
        if free < takes {
            return Ok(Copied::NotNow(format!(
                "only {} MB is free on its disk, and copying it takes up to {} MB",
                free >> 20,
                takes >> 20
            )));
        }
    }
    let Some((notes, parts)) = fill_copy(&part, old)? else { return Ok(Copied::Already) };
    // The last connection to an index to close takes SQLite's files beside it away (once it has put what its log held
    // into the index), and the copy's was the last here: still there, something else has the index open.
    if ["-wal", "-shm"].iter().any(|end| with_ending(path, end).exists()) {
        return Ok(Copied::NotNow("another copy of the app has it open".into()));
    }
    // Windows doesn't let a file another program has open be replaced, so one opened since is never lost either.
    if let Err(e) = fs::rename(&part, path) {
        return Ok(Copied::NotNow(format!("the copy couldn't be given its name ({e})")));
    }
    Ok(Copied::Done { notes, parts })
}

/// The copy being made: removed, with SQLite's files beside it, on every way out (there's nothing left to remove once
/// it has the index's name).
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = remove_with_sides(&self.0);
    }
}

/// Fills the new file at `part` from the index at `old` in one read of it, checks it, and puts it on the disk: how many
/// sets of notes and parts it holds, or `None` when the index is of this layout already.
fn fill_copy(part: &Path, old: &str) -> Result<Option<(i64, i64)>, String> {
    let sql = |e: rusqlite::Error| e.to_string();
    let conn = Connection::open(part).map_err(sql)?;
    conn.busy_timeout(WAIT).map_err(sql)?;
    // A file being made needs no journal: if this stops half way, it's thrown away. The rows are the index's own, so
    // nothing is checked against another table as it goes in: the copy is checked whole once it's in.
    conn.pragma_update(Some("main"), "journal_mode", "OFF").map_err(sql)?;
    conn.pragma_update(Some("main"), "synchronous", "OFF").map_err(sql)?;
    conn.pragma_update(None, "foreign_keys", false).map_err(sql)?;
    conn.pragma_update(None, "application_id", APPLICATION_ID).map_err(sql)?;
    conn.execute_batch(TABLES).map_err(sql)?;
    // Opened for writing (nothing is written to it), so that when this connection closes, it's the one that tidies
    // SQLite's files beside the index away if it's the last.
    conn.execute("ATTACH DATABASE ?1 AS old", [old]).map_err(sql)?;
    // One read of the index from here to the end: what's copied and what it's checked against are the same.
    conn.execute_batch("BEGIN").map_err(sql)?;
    let id: i64 = conn.query_row("PRAGMA old.application_id", [], |r| r.get(0)).map_err(sql)?;
    let layout: i64 = conn.query_row("PRAGMA old.user_version", [], |r| r.get(0)).map_err(sql)?;
    if id != APPLICATION_ID {
        return Err("it isn't the Rust app's MIDI index".into());
    }
    if layout >= LAYOUT {
        return Ok(None);
    }
    let tables: Vec<String> = {
        let mut st = conn.prepare("SELECT name FROM old.sqlite_master WHERE type = 'table'").map_err(sql)?;
        st.query_map([], |r| r.get(0)).map_err(sql)?.collect::<rusqlite::Result<_>>().map_err(sql)?
    };
    let has = |name: &str| tables.iter().any(|t| t == name);
    if !["files", "notes", "parts"].iter().all(|t| has(t)) {
        return Err("it has no files, notes or parts table".into());
    }
    copy_rows(&conn, &has).map_err(sql)?;
    conn.execute_batch(INDEXES).map_err(sql)?;
    let counts = check_rows(&conn, &has).map_err(sql)??;
    conn.pragma_update(Some("main"), "user_version", LAYOUT).map_err(sql)?;
    conn.execute_batch("COMMIT").map_err(sql)?;
    let check: String = conn.query_row("PRAGMA main.integrity_check", [], |r| r.get(0)).map_err(sql)?;
    if check != "ok" {
        return Err(format!("the copy didn't read back whole ({check})"));
    }
    // From now on it's written while the page may be reading it: in WAL mode readers never wait for a writer.
    conn.pragma_update(Some("main"), "journal_mode", "WAL").map_err(sql)?;
    conn.close().map_err(|(_, e)| e.to_string())?;
    // On the disk before it has the index's name, so an index with that name is whole even after a power cut.
    fs::OpenOptions::new()
        .write(true)
        .open(part)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("the copy couldn't be put on the disk ({e})"))?;
    Ok(Some(counts))
}

/// Copies every row of the index (`old`) into the copy's tables, each keeping its id, in the order of its ids.
fn copy_rows(conn: &Connection, has: &dyn Fn(&str) -> bool) -> rusqlite::Result<()> {
    // The notes themselves: in `note_data` from layout 2, in the last column of `notes` before.
    let note_data = if has("note_data") {
        "INSERT INTO main.note_data (notes, data) SELECT notes, data FROM old.note_data ORDER BY notes;"
    } else {
        "INSERT INTO main.note_data (notes, data) SELECT id, data FROM old.notes ORDER BY id;"
    };
    conn.execute_batch(&format!(
        "INSERT INTO main.files (id, path, kind, mtime, size, version, error)
             SELECT id, path, kind, mtime, size, version, error FROM old.files ORDER BY id;
         INSERT INTO main.notes (id, sound, hash, count, bars, lowest, highest, chroma, features)
             SELECT id, sound, hash, count, bars, lowest, highest, chroma, features FROM old.notes ORDER BY id;
         {note_data}
         INSERT INTO main.parts (id, file, notes, part, clip, role, why, drums, program, track_name, members)
             SELECT id, file, notes, part, clip, role, {why}, drums, program, track_name, members
             FROM old.parts ORDER BY id;",
        why = why_code_of("why"),
    ))?;
    if has("keys") {
        conn.execute_batch(
            "INSERT INTO main.keys (notes, version, role, cut, fact)
                 SELECT notes, version, role, cut, fact FROM old.keys ORDER BY notes;",
        )?;
    }
    // Sets of notes saved before keys were read (layout 0): not read yet, so the next run reads them.
    conn.execute(
        "INSERT OR IGNORE INTO main.keys (notes, version, role, cut, fact) SELECT id, 0, ?1, 0, NULL FROM main.notes",
        [Role::Other.code()],
    )?;
    // What's made from the notes comes too, so 360,000 parts' shapes and slots aren't made again after the copy; and
    // what the index says of itself (when the C# app's corrections were taken in).
    for (table, columns) in [
        ("your_roles", "hash, role"),
        ("your_octaves", "hash, octaves"),
        ("shapes", "notes, shape"),
        ("slots", "notes, version, data"),
        ("about", "name, value"),
    ] {
        if has(table) {
            conn.execute_batch(&format!("INSERT INTO main.{table} ({columns}) SELECT {columns} FROM old.{table};"))?;
        }
    }
    Ok(())
}

/// SQL that turns the words an older layout stored for a part's reason (in `column`) into its [`RoleWhy`] number:
/// words this app doesn't give any more are 0, no reason.
fn why_code_of(column: &str) -> String {
    let mut sql = format!("CASE {column}");
    for why in RoleWhy::all() {
        sql.push_str(&format!(" WHEN '{}' THEN {}", why.words().replace('\'', "''"), why.code()));
    }
    sql.push_str(" ELSE 0 END");
    sql
}

/// A part's reason as the index holds it: a number from layout 3, its words before (an older index the page reads as
/// it is, until it's copied into this layout).
fn role_why(stored: rusqlite::types::ValueRef<'_>) -> RoleWhy {
    match stored {
        rusqlite::types::ValueRef::Integer(code) => RoleWhy::from_code(code),
        rusqlite::types::ValueRef::Text(words) => std::str::from_utf8(words).map_or(RoleWhy::NONE, RoleWhy::from_words),
        _ => RoleWhy::NONE,
    }
}

/// Whether the copy holds every row of the index (`old`) as it was, and nothing else: how many sets of notes and parts
/// it holds when it does, else what differs.
fn check_rows(conn: &Connection, has: &dyn Fn(&str) -> bool) -> rusqlite::Result<Result<(i64, i64), String>> {
    let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0));
    // The notes themselves, where the index keeps them ([`copy_rows`]).
    let (old_data, data_join) =
        if has("note_data") { ("od.data", "JOIN old.note_data od ON od.notes = o.id") } else { ("o.data", "") };
    let notes_same = format!(
        "SELECT COUNT(*) FROM old.notes o JOIN main.notes m ON m.id = o.id JOIN main.note_data d ON d.notes = o.id
         {data_join}
         WHERE m.sound IS o.sound AND m.hash IS o.hash AND m.count IS o.count AND m.bars IS o.bars
             AND m.lowest IS o.lowest AND m.highest IS o.highest AND m.chroma IS o.chroma
             AND m.features IS o.features AND d.data IS {old_data}"
    );
    let parts_same = format!(
        "SELECT COUNT(*) FROM old.parts o JOIN main.parts m ON m.id = o.id
         WHERE m.file IS o.file AND m.notes IS o.notes AND m.part IS o.part AND m.clip IS o.clip
             AND m.role IS o.role AND m.why IS ({why}) AND m.drums IS o.drums AND m.program IS o.program
             AND m.track_name IS o.track_name AND m.members IS o.members",
        why = why_code_of("o.why")
    );
    // Each table: the index's rows, the copy's, and how many of the index's are in the copy as they were. Paths are
    // compared letter for letter, not as the column's letter case rule would.
    let mut extra: Vec<(&str, String, String, String)> = Vec::new();
    let mut tables = vec![
        (
            "files",
            "SELECT COUNT(*) FROM old.files",
            "SELECT COUNT(*) FROM main.files",
            "SELECT COUNT(*) FROM old.files o JOIN main.files m ON m.id = o.id
             WHERE m.path = o.path COLLATE BINARY AND m.kind IS o.kind AND m.mtime IS o.mtime AND m.size IS o.size
                 AND m.version IS o.version AND m.error IS o.error",
        ),
        ("notes", "SELECT COUNT(*) FROM old.notes", "SELECT COUNT(*) FROM main.notes", &notes_same),
        (
            "note_data",
            "SELECT COUNT(*) FROM old.notes",
            "SELECT COUNT(*) FROM main.note_data",
            "SELECT COUNT(*) FROM main.note_data d JOIN main.notes n ON n.id = d.notes",
        ),
        ("parts", "SELECT COUNT(*) FROM old.parts", "SELECT COUNT(*) FROM main.parts", &parts_same),
        // Every set of notes has its key row: the index's own, or "not read yet".
        (
            "keys",
            "SELECT COUNT(*) FROM main.notes",
            "SELECT COUNT(*) FROM main.keys",
            "SELECT COUNT(*) FROM main.keys k JOIN main.notes n ON n.id = k.notes",
        ),
    ];
    if has("keys") {
        tables.push((
            "keys read",
            "SELECT COUNT(*) FROM old.keys",
            "SELECT COUNT(*) FROM old.keys",
            "SELECT COUNT(*) FROM old.keys o JOIN main.keys m ON m.notes = o.notes
             WHERE m.version IS o.version AND m.role IS o.role AND m.cut IS o.cut AND m.fact IS o.fact",
        ));
    }
    if has("your_roles") {
        tables.push((
            "your_roles",
            "SELECT COUNT(*) FROM old.your_roles",
            "SELECT COUNT(*) FROM main.your_roles",
            "SELECT COUNT(*) FROM old.your_roles o JOIN main.your_roles m ON m.hash = o.hash WHERE m.role IS o.role",
        ));
    }
    if has("your_octaves") {
        tables.push((
            "your_octaves",
            "SELECT COUNT(*) FROM old.your_octaves",
            "SELECT COUNT(*) FROM main.your_octaves",
            "SELECT COUNT(*) FROM old.your_octaves o JOIN main.your_octaves m ON m.hash = o.hash
             WHERE m.octaves IS o.octaves",
        ));
    }
    for (table, same) in [
        ("shapes", "m.shape IS o.shape"),
        ("slots", "m.version IS o.version AND m.data IS o.data"),
        ("about", "m.value IS o.value"),
    ] {
        if has(table) {
            let key = if table == "about" { "name" } else { "notes" };
            extra.push((
                table,
                format!("SELECT COUNT(*) FROM old.{table}"),
                format!("SELECT COUNT(*) FROM main.{table}"),
                format!("SELECT COUNT(*) FROM old.{table} o JOIN main.{table} m ON m.{key} = o.{key} WHERE {same}"),
            ));
        }
    }
    let extra = extra.iter().map(|(what, old, new, same)| (*what, old.as_str(), new.as_str(), same.as_str()));
    for (what, old, new, same) in tables.into_iter().chain(extra) {
        let (old, new, same) = (count(old)?, count(new)?, count(same)?);
        if old != new || same != old {
            return Ok(Err(format!(
                "the copy's {what} don't match ({old} in the index, {new} copied, {same} the same)"
            )));
        }
    }
    // Nothing points at a row that isn't there.
    let loose = {
        let mut st = conn.prepare("PRAGMA main.foreign_key_check")?;
        let mut rows = st.query([])?;
        let mut n = 0;
        while rows.next()?.is_some() {
            n += 1;
        }
        n
    };
    if loose > 0 {
        return Ok(Err(format!("{loose} rows of the copy point at rows that aren't there")));
    }
    Ok(Ok((count("SELECT COUNT(*) FROM main.notes")?, count("SELECT COUNT(*) FROM main.parts")?)))
}

/// `path` with `end` added to its name: `midi-index.db` and "-wal" give `midi-index.db-wal`.
fn with_ending(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    PathBuf::from(name)
}

/// Removes a database and the files SQLite keeps beside it. Fine when there are none.
fn remove_with_sides(path: &Path) -> Result<(), String> {
    for end in ["", "-wal", "-shm", "-journal"] {
        match fs::remove_file(with_ending(path, end)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{} couldn't be removed ({e})", with_ending(path, end).display())),
        }
    }
    Ok(())
}

/// A damaged index is put aside under its name and this ([`MidiStore::make_again`]): `midi-index.db.damaged`. Only
/// one: the one before goes.
const DAMAGED_END: &str = ".damaged";

/// Whether `name` is a damaged index put aside ([`MidiStore::make_again`]), or SQLite's log of one: the start-up sweep
/// removes one after a while (rule 28).
pub fn is_put_aside(name: &str) -> bool {
    name.strip_prefix(FILE_NAME)
        .and_then(|rest| rest.strip_prefix(DAMAGED_END))
        .is_some_and(|end| ["", "-wal", "-journal"].contains(&end))
}

/// What [`MidiStore::make_again`] did with a damaged index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MadeAgain {
    /// Where the damaged one is now.
    pub aside: PathBuf,
    /// How many of the kinds and octaves you gave parts were read out of it and kept.
    pub yours: usize,
    /// Whether some of those couldn't be read.
    pub lost: bool,
}

/// What can still be read of what you said about parts (and when the C# app's corrections were taken in) in the
/// damaged index at `path`: each table's rows up to where it can't be read.
#[derive(Default)]
struct Saved {
    roles: Vec<(String, Option<i64>)>,
    octaves: Vec<(String, Option<i64>)>,
    took_in_old: Option<i64>,
    lost: bool,
}

fn save_what_you_said(path: &Path) -> Saved {
    fn rows(conn: &Connection, sql: &str, into: &mut Vec<(String, Option<i64>)>) -> rusqlite::Result<()> {
        let mut st = conn.prepare(sql)?;
        let mut found = st.query([])?;
        while let Some(row) = found.next()? {
            into.push((row.get(0)?, row.get(1)?));
        }
        Ok(())
    }
    let mut saved = Saved::default();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let read = Connection::open_with_flags(path, flags).and_then(|conn| {
        conn.busy_timeout(WAIT)?;
        // Each on its own: one that can't be read doesn't lose the other.
        let roles = rows(&conn, "SELECT hash, role FROM your_roles", &mut saved.roles);
        let octaves = rows(&conn, "SELECT hash, octaves FROM your_octaves", &mut saved.octaves);
        saved.took_in_old = conn.query_row("SELECT value FROM about WHERE name = ?1", [TOOK_IN_OLD], |r| r.get(0)).ok();
        roles.and(octaves)
    });
    saved.lost = read.is_err();
    saved
}

/// What [`bring_up_to_date`] did, for the log.
#[derive(Debug, Default)]
pub struct BroughtUp {
    /// What was done just now, a line each (none when nothing was needed).
    pub done: Vec<String>,
    /// What couldn't be done, and why, a line each: it's tried again the next time.
    pub later: Vec<String>,
    /// The C# app's corrections, when they're not yet kept in the index (it couldn't be written to): the page counts
    /// them this time, as it read them.
    pub old_roles: HashMap<String, Role>,
    pub old_octaves: HashMap<String, i32>,
}

/// Before the page reads the index at `path`: an index of an older layout is copied into this one's, and the
/// corrections you made in the C# app are taken in from its `midi.db` beside it, once, so `midi.db` isn't opened again.
/// One quick look, read-only, once both are done (or there's no `midi.db`). Nothing to do while there's no index yet:
/// the first reading of your MIDI makes it, and the next look takes the corrections in. Reads and writes files, so
/// never on the window's thread.
pub fn bring_up_to_date(path: &Path) -> BroughtUp {
    let mut up = BroughtUp::default();
    if !path.exists() {
        return up;
    }
    let _one = BRINGING.lock().unwrap_or_else(PoisonError::into_inner);
    let midi_db = MidiIndex::path_beside(path);
    // The old app's corrections are taken in from its midi.db, while there's one beside the index (it may come back,
    // with the data folder put back from a backup): none there is nothing to do yet, not a "none to take in".
    let take_in = match look(path) {
        Ok((layout, took_in)) => {
            let take_in = !took_in && midi_db.exists();
            if layout == LAYOUT && !take_in {
                return up;
            }
            take_in
        }
        Err(e) => {
            up.later.push(format!("The MIDI index couldn't be read: {e}"));
            return up;
        }
    };
    let mut store = match open_for_writing(path) {
        Ok((store, copied)) => {
            if let Some((notes, parts)) = copied {
                up.done.push(format!(
                    "Copied the MIDI index into its new layout, the notes in a table of their own ({notes} sets of \
                     notes, {parts} parts, every row checked)"
                ));
            }
            store
        }
        Err(e) => {
            up.later.push(e.to_string());
            if take_in {
                match old_corrections(&midi_db) {
                    Ok((roles, octaves)) => (up.old_roles, up.old_octaves) = (roles, octaves),
                    Err(e) => up.later.push(format!(
                        "The old app's corrections couldn't be read from midi.db ({e}); they're tried again the next time"
                    )),
                }
            }
            return up;
        }
    };
    if take_in {
        match old_corrections(&midi_db) {
            Ok((roles, octaves)) => match store.take_in_old(&roles, &octaves) {
                Ok((r, o)) => up.done.push(took_in_text(r, o, roles.len() + octaves.len() - r - o)),
                Err(e) => {
                    up.later.push(format!(
                        "The old app's corrections couldn't be kept in the MIDI index ({e}); they count as read this \
                         time, and they're tried again the next time"
                    ));
                    (up.old_roles, up.old_octaves) = (roles, octaves);
                }
            },
            Err(e) => up.later.push(format!(
                "The old app's corrections couldn't be read from midi.db ({e}); they're tried again the next time"
            )),
        }
    }
    up
}

/// The log's line for the C# app's corrections taken in: `roles` kinds and `octaves` octave moves, `kept` left out
/// as this app had its own for those notes.
fn took_in_text(roles: usize, octaves: usize, kept: usize) -> String {
    if roles + octaves + kept == 0 {
        return "The old app's midi.db has no corrections to take in; it isn't opened again".to_owned();
    }
    let n = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut line = format!(
        "Took in {} and {} you gave parts in the old app, from midi.db, which isn't opened again",
        n(roles, "kind", "kinds"),
        n(octaves, "octave move", "octave moves")
    );
    if kept > 0 {
        line.push_str(&format!(
            " ({} given in this app since, which {})",
            n(kept, "was", "were"),
            if kept == 1 { "stays" } else { "stay" }
        ));
    }
    line
}

/// When (Unix seconds) the index at `path` took in the corrections you made in the C# app ([`bring_up_to_date`]):
/// from then on its `midi.db` isn't opened again, so it may be archived (`mo_app::old_databases`). `None` while it
/// hasn't, while the index is of an older layout (it's copied into this one first), or when that can't be told (no
/// index there, one that can't be read just now).
pub fn took_in_old_at(path: &Path) -> Option<i64> {
    if !path.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).ok()?;
    conn.busy_timeout(WAIT).ok()?;
    let layout: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).ok()?;
    if layout != LAYOUT {
        return None;
    }
    conn.query_row("SELECT value FROM about WHERE name = ?1", [TOOK_IN_OLD], |r| r.get(0)).ok()
}

/// The index's layout, and whether the C# app's corrections have been taken in: one look, read-only.
fn look(path: &Path) -> Result<(i64, bool), MidiError> {
    let open_error = |why: String| MidiError::Open { path: path.to_owned(), why };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(|e| open_error(e.to_string()))?;
    conn.busy_timeout(WAIT).map_err(|e| open_error(e.to_string()))?;
    let layout: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let has_about: bool =
        conn.query_row("SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'about'", [], |r| {
            r.get(0)
        })?;
    let took_in = has_about
        && conn.query_row("SELECT COUNT(*) > 0 FROM about WHERE name = ?1", [TOOK_IN_OLD], |r| r.get::<_, bool>(0))?;
    Ok((layout, took_in))
}

/// Kinds and octave moves you gave parts, by note hash.
type Corrections = (HashMap<String, Role>, HashMap<String, i32>);

/// What you said about parts in the C# app, from its `midi.db` (read-only).
fn old_corrections(midi_db: &Path) -> Result<Corrections, MidiError> {
    let old = MidiIndex::open_read_only(midi_db)?;
    Ok((old.your_roles()?, old.your_octaves()?))
}

/// A set of notes whose key is to be read again ([`MidiStore::stale_keys`]).
#[derive(Clone, Debug)]
pub struct StaleKey {
    pub notes_id: i64,
    /// The kind the newest part holding them gives them.
    pub role: Role,
    pub cut: bool,
    pub notes: Vec<NoteEvent>,
}

/// A key read again, to keep ([`MidiStore::save_keys`]).
#[derive(Clone, Debug)]
pub struct ReadKey {
    pub notes_id: i64,
    pub role: Role,
    pub fact: Option<KeyFact>,
    pub features: [f32; analyser::FEATURE_COUNT],
}

/// Bytes a note takes in `notes.data`: start and length (i32), key, velocity (u16), attribute kind and data (u16),
/// little-endian.
pub const NOTE_BYTES: usize = 14;

impl Role {
    /// The number `midi-index.db` keeps a role as.
    pub fn code(self) -> i64 {
        match self {
            Role::Chords => 0,
            Role::Melody => 1,
            Role::Bass => 2,
            Role::Arp => 3,
            Role::Drums => 4,
            Role::Other => 5,
        }
    }

    pub fn from_code(code: i64) -> Role {
        Role::ALL.into_iter().find(|r| r.code() == code).unwrap_or(Role::Other)
    }
}

/// What the indexer read from one file, ready to save.
#[derive(Clone, Debug)]
pub struct FileRead {
    pub path: String,
    pub kind: SourceKind,
    pub mtime: i64,
    pub size: i64,
    pub version: u32,
    pub outcome: Outcome,
}

/// How reading a file went.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// Its parts (none for a file without notes).
    Parts(Vec<Found>),
    /// It couldn't be read; noted once and only tried again when asked.
    Failed(String),
    /// Another program had it open, or it couldn't be reached just now: what was read from it before is kept, and
    /// it's read again next time.
    InUse(String),
}

/// What the index knows of a file, to tell whether to read it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub path: String,
    pub mtime: i64,
    pub size: i64,
    pub version: u32,
    pub failed: bool,
}

/// `midi-index.db`, open for writing (the indexer) or reading (the page).
pub struct MidiStore {
    conn: Connection,
    path: PathBuf,
    /// Whether the index has its `keys` table (always, once the indexer has opened it).
    has_keys: bool,
    /// Whether it has its `shapes` table (the same).
    has_shapes: bool,
    /// Its layout ([`LAYOUT`] once the indexer has opened it; the page reads an older one as it is).
    layout: i64,
    /// Whether what [`MidiStore::save`] makes from a newly read part's notes has tripped since the index was opened.
    tripped: Tripped,
}

/// Whether making a newly read part's shape, and its slots, has tripped yet ([`MidiStore::save`]): the first of each
/// is logged as the crash it is, those after it a line each ([`made`]).
#[derive(Debug, Default)]
struct Tripped {
    shape: AtomicBool,
    slots: AtomicBool,
}

/// Opens the index at `path` for writing, making it (and its tables) when it isn't there yet, and copying it into this
/// app's layout first when it's of an older one ([`copy_to_layout`]): the store, and how many sets of notes and parts
/// the copy holds when it was made just now. The caller holds [`BRINGING`].
fn open_for_writing(path: &Path) -> Result<(MidiStore, Option<(i64, i64)>), MidiError> {
    let open_error = |why: String| MidiError::Open { path: path.to_owned(), why };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|e| open_error(e.to_string()))?;
    }
    let (mut copied, mut tried) = (None, false);
    loop {
        let conn = Connection::open(path).map_err(|e| open_error(e.to_string()))?;
        conn.busy_timeout(WAIT).map_err(|e| open_error(e.to_string()))?;
        // Never another database: the C# app's midi.db (phrases, sources) or anything not made here.
        let id: i64 =
            conn.pragma_query_value(None, "application_id", |r| r.get(0)).map_err(|e| open_error(e.to_string()))?;
        let tables: i64 = conn
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'", [], |r| r.get(0))
            .map_err(|e| open_error(e.to_string()))?;
        if id != APPLICATION_ID && (id != 0 || tables > 0) {
            return Err(open_error("it isn't the Rust app's MIDI index, so it's left as it is".into()));
        }
        let layout: i64 =
            conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(|e| open_error(e.to_string()))?;
        if layout > LAYOUT {
            return Err(open_error("a newer version of the app made it, so this one leaves it as it is".into()));
        }
        if tables > 0 && layout < LAYOUT {
            // The copy reads it on a connection of its own, and needs this one closed.
            drop(conn);
            if std::mem::replace(&mut tried, true) {
                return Err(open_error("it's still of an older layout after being copied into this one".into()));
            }
            match copy_to_layout(path) {
                Ok(Copied::Done { notes, parts }) => copied = Some((notes, parts)),
                Ok(Copied::Already) => {}
                Ok(Copied::NotNow(why)) => {
                    return Err(open_error(format!(
                        "it's to be copied into this app's layout first, which can't be done just now ({why}); \
                         it's tried again the next time"
                    )));
                }
                Err(why) => {
                    return Err(open_error(format!(
                        "it couldn't be copied into this app's layout ({why}); it's tried again the next time"
                    )));
                }
            }
            continue;
        }
        conn.pragma_update(None, "application_id", APPLICATION_ID).map_err(|e| open_error(e.to_string()))?;
        // Any temporary work in memory, as for the page's reads: left to itself SQLite writes it to Windows' temp
        // folder, so keeping what was read failed with "database or disk is full" when drive C: was, though the index
        // is on another drive (the whole-app review of 19 Dec, MX-1).
        conn.execute_batch("PRAGMA temp_store = MEMORY; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")
            .and_then(|()| conn.execute_batch(TABLES))
            .and_then(|()| conn.execute_batch(INDEXES))
            // Files an older reading marked gone mid-reading (a drive away) are read again once: their stamp goes.
            .and_then(|()| {
                conn.execute("UPDATE files SET mtime = -1 WHERE error = ?1", [crate::extract::GONE_BEFORE]).map(|_| ())
            })
            // A new index: of this layout from the start.
            .and_then(|()| if layout == LAYOUT { Ok(()) } else { conn.pragma_update(None, "user_version", LAYOUT) })
            .map_err(|e| open_error(e.to_string()))?;
        let tripped = Tripped::default();
        let store =
            MidiStore { conn, path: path.to_owned(), has_keys: true, has_shapes: true, layout: LAYOUT, tripped };
        return Ok((store, copied));
    }
}

impl MidiStore {
    /// `midi-index.db` in the same folder as the library.
    pub fn path_beside(library: &Path) -> PathBuf {
        library.with_file_name(FILE_NAME)
    }

    /// Where the index at `path` is put aside when it's found damaged ([`MidiStore::make_again`]).
    pub fn put_aside_path(path: &Path) -> PathBuf {
        with_ending(path, DAMAGED_END)
    }

    /// Opens the index for writing, making it (and its tables) when it isn't there yet. One of an older layout is
    /// copied into this app's first; if that can't be done just now (another copy of the app has it open), this fails
    /// and the index stays as it was, for the page to read.
    pub fn open(path: &Path) -> Result<MidiStore, MidiError> {
        let _one = BRINGING.lock().unwrap_or_else(PoisonError::into_inner);
        open_for_writing(path).map(|(store, _)| store)
    }

    /// The index at `path` was found damaged ([`MidiError::is_damaged`]): it's put aside ([`DAMAGED_END`]) and a new one
    /// made, with what can still be read of what you said about parts. The rest is made again by reading your projects
    /// and MIDI files again. Before, a damaged index stopped every reading, at every start, for good (the whole-app
    /// review of 19 Dec, MX-2). Fails, with the index as it was, while something else has it open (Windows).
    pub fn make_again(path: &Path) -> Result<MadeAgain, MidiError> {
        let open_error = |why: String| MidiError::Open { path: path.to_owned(), why };
        let _one = BRINGING.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = save_what_you_said(path);
        let aside = MidiStore::put_aside_path(path);
        remove_with_sides(&aside).map_err(&open_error)?;
        // SQLite's log goes with it, and first: left behind, it would be read into the new one as if it were its own.
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        for end in ["-wal", "-journal", ""] {
            let (from, to) = (with_ending(path, end), with_ending(&aside, end));
            match fs::rename(&from, &to) {
                Ok(()) => moved.push((from, to)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    for (from, to) in moved.iter().rev() {
                        let _ = fs::rename(to, from);
                    }
                    return Err(open_error(format!(
                        "it's damaged, and couldn't be put aside to make it again ({e}): close the app and open it \
                         again"
                    )));
                }
            }
        }
        let _ = fs::remove_file(with_ending(path, "-shm"));
        // The sweep counts from when it was put aside.
        let _ = fs::File::options().write(true).open(&aside).and_then(|f| f.set_modified(SystemTime::now()));
        let (mut store, _) = open_for_writing(path)?;
        let tx = store.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (hash, role) in &saved.roles {
            tx.execute("INSERT OR REPLACE INTO your_roles (hash, role) VALUES (?1, ?2)", params![hash, role])?;
        }
        for (hash, octaves) in &saved.octaves {
            tx.execute("INSERT OR REPLACE INTO your_octaves (hash, octaves) VALUES (?1, ?2)", params![hash, octaves])?;
        }
        if let Some(at) = saved.took_in_old {
            tx.execute("INSERT OR REPLACE INTO about (name, value) VALUES (?1, ?2)", params![TOOK_IN_OLD, at])?;
        }
        tx.commit()?;
        Ok(MadeAgain { aside, yours: saved.roles.len() + saved.octaves.len(), lost: saved.lost })
    }

    /// Opens the index for reading only, for the page: it must already exist. One of an older layout is read as it is.
    pub fn open_read_only(path: &Path) -> Result<MidiStore, MidiError> {
        let open_error = |why: String| MidiError::Open { path: path.to_owned(), why };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        // Not while it's being copied into a new layout here: opened once the copy has its name (or was let be).
        let one = BRINGING.lock().unwrap_or_else(PoisonError::into_inner);
        let conn = Connection::open_with_flags(path, flags).map_err(|e| open_error(e.to_string()))?;
        drop(one);
        conn.busy_timeout(Duration::from_secs(2)).map_err(|e| open_error(e.to_string()))?;
        conn.pragma_update(None, "query_only", true).map_err(|e| open_error(e.to_string()))?;
        // Any temporary work in memory, not in a file on the system's disk, with room to read the list in (32 MB; no
        // memory-mapping, so a bad sector is a "damaged" message, not a crash). The list is sorted in Rust (all()).
        conn.pragma_update(None, "temp_store", "MEMORY").map_err(|e| open_error(e.to_string()))?;
        conn.pragma_update(None, "cache_size", -32_000).map_err(|e| open_error(e.to_string()))?;
        let id: i64 =
            conn.pragma_query_value(None, "application_id", |r| r.get(0)).map_err(|e| open_error(e.to_string()))?;
        if id != APPLICATION_ID {
            return Err(open_error("it isn't the Rust app's MIDI index".into()));
        }
        let layout: i64 =
            conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(|e| open_error(e.to_string()))?;
        // An index made before keys were read (until the indexer next opens it): listed without keys.
        let has_table = |name: &str| {
            conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", [name], |r| {
                r.get(0)
            })
            .map_err(|e| open_error(e.to_string()))
        };
        let has_keys = has_table("keys")?;
        // One made before shapes were kept (until the indexer next opens it): listed with no loop in other keys.
        let has_shapes = has_table("shapes")?;
        Ok(MidiStore { conn, path: path.to_owned(), has_keys, has_shapes, layout, tripped: Tripped::default() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether it's of this app's layout. One of an older one is best not kept open between reads: it can't be
    /// copied into this one while it's open.
    pub fn is_current(&self) -> bool {
        self.layout == LAYOUT
    }

    /// A way to stop this index's current read from another thread (a newer read is wanted, rule 12).
    /// Not [`MidiStore::all`] of a big index, which reads on connections of its own.
    pub fn stopper(&self) -> crate::index::Stopper {
        crate::index::Stopper(self.conn.get_interrupt_handle())
    }

    /// Every file read so far.
    pub fn stamps(&self) -> Result<Vec<Stamp>, MidiError> {
        let mut st = self.conn.prepare("SELECT path, mtime, size, version, error IS NOT NULL FROM files")?;
        let rows = st.query_map([], |r| {
            Ok(Stamp {
                path: r.get(0)?,
                mtime: r.get(1)?,
                size: r.get(2)?,
                version: u32::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                failed: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Saves what was read from some files, each replacing what was there before, in one go.
    ///
    /// Each part's shape and slots are made here, from its notes. Notes that trip what makes either (a bug) are
    /// saved without it, so one new loop never ends the whole reading: the steps after the reading ask for it again,
    /// in this run and every later one ([`MidiStore::unshaped`], [`MidiStore::without_slots`]), until the build that
    /// puts the bug right gives them theirs. (The 19 November 2026 review's MP-11: nothing caught these two here, so
    /// the reading stopped at that loop's file with the batch unsaved, and again at every start, as the file came
    /// up first each time.)
    pub fn save(&mut self, batch: &[FileRead]) -> Result<(), MidiError> {
        self.save_making(batch, analyser::shape_of, fit::slots_of)
    }

    /// Whether making a newly read part's shape, and its slots, has tripped since the index was opened
    /// ([`MidiStore::save`]): the bug is in the log in full then.
    pub(crate) fn tripped(&self) -> (bool, bool) {
        use std::sync::atomic::Ordering::Relaxed;
        (self.tripped.shape.load(Relaxed), self.tripped.slots.load(Relaxed))
    }

    /// [`MidiStore::save`], with what makes a part's shape and its slots handed in (a test hands in ones that trip).
    pub(crate) fn save_making(
        &mut self,
        batch: &[FileRead],
        shape_of: impl Fn(&[NoteEvent]) -> Option<i64>,
        slots_of: impl Fn(&[NoteEvent]) -> Vec<Slot>,
    ) -> Result<(), MidiError> {
        if batch.is_empty() {
            return Ok(());
        }
        let tripped = &self.tripped;
        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO files (path, kind, mtime, size, version, error) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(path) DO UPDATE SET path = ?1, kind = ?2, mtime = ?3, size = ?4, version = ?5, error = ?6
                 RETURNING id",
            )?;
            let mut note_error = tx.prepare_cached(
                "INSERT INTO files (path, kind, mtime, size, version, error) VALUES (?1, ?2, -1, -1, ?3, ?4)
                 ON CONFLICT(path) DO UPDATE SET error = ?4",
            )?;
            let mut clear = tx.prepare_cached("DELETE FROM parts WHERE file = ?1")?;
            // The same notes found again (another file, or read again): the row there is kept; a newer analysis's
            // facts replace the old.
            let mut note = tx.prepare_cached(
                "INSERT INTO notes (sound, hash, count, bars, lowest, highest, chroma, features)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(sound) DO UPDATE SET hash = ?2, count = ?3, bars = ?4, lowest = ?5, highest = ?6,
                     chroma = ?7, features = ?8
                 RETURNING id",
            )?;
            // The notes themselves once: `sound` is their hash, so the same notes found again are already there.
            let mut data =
                tx.prepare_cached("INSERT INTO note_data (notes, data) VALUES (?1, ?2) ON CONFLICT(notes) DO NOTHING")?;
            let mut shape =
                tx.prepare_cached("INSERT INTO shapes (notes, shape) VALUES (?1, ?2) ON CONFLICT(notes) DO NOTHING")?;
            // The same notes found again have the same slots: nothing is written then. Unless another version made
            // the ones there, or they aren't what these notes make (a damaged row): reading the file again puts
            // them right.
            let mut slot = tx.prepare_cached(
                "INSERT INTO slots (notes, version, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(notes) DO UPDATE SET version = ?2, data = ?3 WHERE version <> ?2 OR data <> ?3",
            )?;
            let mut key = tx.prepare_cached(
                "INSERT INTO keys (notes, version, role, cut, fact) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(notes) DO UPDATE SET version = ?2, role = ?3, cut = ?4, fact = ?5",
            )?;
            let mut part = tx.prepare_cached(
                "INSERT INTO parts (file, notes, part, clip, role, why, drums, program, track_name, members)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for f in batch {
                let kind = i64::from(f.kind == SourceKind::File);
                match &f.outcome {
                    // What was read before stays; its stamp stays too (none for a new file), so it's read again.
                    Outcome::InUse(why) => {
                        note_error.execute(params![f.path, kind, f.version, why])?;
                    }
                    Outcome::Failed(why) => {
                        let id: i64 =
                            upsert.query_row(params![f.path, kind, f.mtime, f.size, f.version, why], |r| r.get(0))?;
                        clear.execute([id])?;
                    }
                    Outcome::Parts(found) => {
                        let id: i64 = upsert
                            .query_row(params![f.path, kind, f.mtime, f.size, f.version, None::<String>], |r| {
                                r.get(0)
                            })?;
                        clear.execute([id])?;
                        for p in found {
                            let a = &p.analysis;
                            let encoded = encode_notes(&p.notes);
                            let notes: i64 = note.query_row(
                                params![
                                    sound_of(&encoded),
                                    a.hash,
                                    p.notes.len() as i64,
                                    a.bars,
                                    a.lowest,
                                    a.highest,
                                    analyser::bytes(&a.chroma, true),
                                    analyser::bytes(&a.features, false),
                                ],
                                |r| r.get(0),
                            )?;
                            data.execute(params![notes, encoded])?;
                            // Notes that trip the shape are saved with none, and asked for again after the reading.
                            if let Some(Some(s)) = made(&tripped.shape, || shape_of(&p.notes)) {
                                shape.execute(params![notes, s])?;
                            }
                            // Made here, a few microseconds a part, like the shape above: a part is in a search
                            // as soon as it's saved. Notes that trip the slots keep the ones they had, if any (an
                            // older version's are made again after the reading), or none.
                            if let Some(slots) = made(&tripped.slots, || slots::encode(&slots_of(&p.notes))) {
                                slot.execute(params![notes, fit::SLOTS_VERSION, slots])?;
                            }
                            key.execute(params![
                                notes,
                                keys::VERSION,
                                a.role.code(),
                                p.cut,
                                a.key_fact.map(|f| f.0.to_vec())
                            ])?;
                            let members = (!p.members.is_empty()).then(|| PhraseMember::encode(&p.members));
                            part.execute(params![
                                id,
                                notes,
                                p.part,
                                p.clip,
                                a.role.code(),
                                a.role_why.code(),
                                p.drums,
                                p.program,
                                p.track_name,
                                members
                            ])?;
                        }
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Forgets files that are gone, or no longer in a MIDI folder or the library. Their parts go with them; their
    /// notes go at the next [`MidiStore::tidy`].
    pub fn forget<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) -> Result<usize, MidiError> {
        let tx = self.conn.transaction()?;
        let mut n = 0;
        {
            let mut st = tx.prepare_cached("DELETE FROM files WHERE path = ?1")?;
            for p in paths {
                n += st.execute([p])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    /// How many sets of notes have a key to read again.
    pub fn stale_key_count(&self) -> Result<usize, MidiError> {
        let n: i64 =
            self.conn.query_row("SELECT COUNT(*) FROM keys WHERE version < ?1", [keys::VERSION], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /// Sets of notes whose key is to be read again (an older key finder read it, or the kind it was heard as has
    /// changed) after the set of notes `after` (an id; 0 for the first), in id order, up to `limit`: each with the
    /// kind the newest part holding it gives it now, whether it's a cut piece, and its notes. The caller goes on
    /// from the last one given, so each is given once however its reading goes.
    pub fn stale_keys(&self, after: i64, limit: usize) -> Result<Vec<StaleKey>, MidiError> {
        // The keys in their own order from `after` on (the `+` keeps SQLite off the version index, which would
        // have it sort every key still to read for each batch; `CROSS JOIN` keeps `keys` the table it walks): a
        // few thousand small rows a millisecond, and no more of them than it takes to find `limit`.
        let mut st = self.conn.prepare_cached(
            "SELECT k.notes, k.cut, d.data,
                    (SELECT p.role FROM parts p WHERE p.notes = k.notes ORDER BY p.id DESC LIMIT 1)
             FROM keys k CROSS JOIN note_data d ON d.notes = k.notes
             WHERE k.notes > ?3 AND +k.version < ?1 ORDER BY k.notes LIMIT ?2",
        )?;
        let rows = st.query_map(params![keys::VERSION, limit as i64, after], |r| {
            Ok(StaleKey {
                notes_id: r.get(0)?,
                cut: r.get(1)?,
                notes: decode_notes(&r.get::<_, Vec<u8>>(2)?),
                role: r.get::<_, Option<i64>>(3)?.map_or(Role::Other, Role::from_code),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Keeps keys read again ([`crate::keys::reread`]) with the "more like this" numbers that count from them.
    pub fn save_keys(&mut self, read: &[ReadKey]) -> Result<(), MidiError> {
        let tx = self.conn.transaction()?;
        {
            let mut key = tx.prepare_cached("UPDATE keys SET version = ?2, role = ?3, fact = ?4 WHERE notes = ?1")?;
            let mut features = tx.prepare_cached("UPDATE notes SET features = ?2 WHERE id = ?1")?;
            for k in read {
                key.execute(params![k.notes_id, keys::VERSION, k.role.code(), k.fact.map(|f| f.0.to_vec())])?;
                features.execute(params![k.notes_id, analyser::bytes(&k.features, false)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// How many sets of notes have no shape yet (saved before the `shapes` table was there, or saved without as
    /// theirs tripped): two counts, each read from a small index, so it's quick when there are none.
    pub fn unshaped_count(&self) -> Result<usize, MidiError> {
        let n: i64 =
            self.conn
                .query_row("SELECT (SELECT COUNT(*) FROM notes) - (SELECT COUNT(*) FROM shapes)", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /// Notes with no shape yet after the set of notes `after` (an id; 0 for the first), in id order, up to `limit`:
    /// each with its notes. The caller goes on from the last one given, so each row is looked at once.
    pub fn unshaped(&self, after: i64, limit: usize) -> Result<Vec<(i64, Vec<NoteEvent>)>, MidiError> {
        let mut st = self.conn.prepare_cached(
            "SELECT d.notes, d.data FROM note_data d
             WHERE d.notes > ?1 AND NOT EXISTS (SELECT 1 FROM shapes s WHERE s.notes = d.notes)
             ORDER BY d.notes LIMIT ?2",
        )?;
        let rows =
            st.query_map(params![after, limit as i64], |r| Ok((r.get(0)?, decode_notes(&r.get::<_, Vec<u8>>(1)?))))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Keeps the shapes worked out for [`MidiStore::unshaped`] notes: `None` (no notes) is kept as 0, so the same
    /// notes aren't asked for again.
    pub fn save_shapes(&mut self, shapes: &[(i64, Option<i64>)]) -> Result<(), MidiError> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO shapes (notes, shape) VALUES (?1, ?2) ON CONFLICT(notes) DO UPDATE SET shape = ?2",
            )?;
            for (notes, shape) in shapes {
                st.execute(params![notes, shape.unwrap_or(0)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Drops notes no file has any more: once at the end of each run, not with every batch.
    pub fn tidy(&mut self) -> Result<usize, MidiError> {
        let tx = self.conn.transaction()?;
        let n =
            tx.execute("DELETE FROM notes WHERE NOT EXISTS (SELECT 1 FROM parts p WHERE p.notes = notes.id)", [])?;
        // A key heard as a kind no part gives those notes any more (the file that did was forgotten, or read again
        // as another kind) is read again.
        tx.execute(
            "UPDATE keys SET version = 0 WHERE version > 0
                 AND NOT EXISTS (SELECT 1 FROM parts p WHERE p.notes = keys.notes AND p.role = keys.role)",
            [],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// The files that couldn't be read, and why, by name.
    pub fn failures(&self) -> Result<Vec<crate::Failure>, MidiError> {
        let mut st = self.conn.prepare("SELECT path, kind, error FROM files WHERE error IS NOT NULL")?;
        let mut list = st
            .query_map([], |r| {
                Ok(crate::Failure {
                    path: r.get(0)?,
                    kind: if r.get::<_, i64>(1)? == 1 { SourceKind::File } else { SourceKind::Project },
                    why: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        list.sort_by_cached_key(|f| case::key(f.name()));
        Ok(list)
    }

    /// Every part, newest file first (a date that isn't real last), without its notes, as the page lists them.
    /// `cs_roles` and `cs_octaves` are the C# app's corrections when they're not yet taken in
    /// ([`BroughtUp::old_roles`]), which the index's own win over; empty once they are.
    /// Read as [`MidiStore::read_parts`] says: a made-up index of 359,000 parts took 1.9 s as one read and 0.7 s
    /// in four pieces (19 Nov 2026).
    pub fn all(
        &self,
        cs_roles: &HashMap<String, Role>,
        cs_octaves: &HashMap<String, i32>,
    ) -> Result<Vec<StoredPhrase>, MidiError> {
        let list = self.read_parts(cs_roles, cs_octaves, |_, _| Ok(None))?.0;
        Ok(newest_first(list))
    }

    /// Every part sorted into sets of the same notes, as [`crate::Catalogue::from_grouped`] takes them: the same
    /// catalogue as [`MidiStore::all`]'s list makes, with only the newest copy of each set of notes read in full.
    /// For each other copy only its file is kept, found in a first quick look at every part's id, file and notes:
    /// on a long-used index most parts are older saves of the same notes (146,747 of 358,990 on 26 Nov 2026), and
    /// their names, keys and shapes were read only to be let go again.
    pub fn grouped(
        &self,
        cs_roles: &HashMap<String, Role>,
        cs_octaves: &HashMap<String, i32>,
    ) -> Result<crate::Grouped, MidiError> {
        let dates = RealDates::now();
        let (firsts, groups) =
            self.read_parts(cs_roles, cs_octaves, |conn, sources| Ok(Some(copies_of(conn, sources, &dates)?)))?;
        let Some(Groups { order, others, .. }) = groups else {
            return Ok(crate::Grouped::of(self.all(cs_roles, cs_octaves)?, dates));
        };
        // The newest of each set in the order the quick look found them in.
        let mut read: Vec<Option<StoredPhrase>> = firsts.into_iter().map(Some).collect();
        read.sort_unstable_by_key(|p| p.as_ref().map(|p| p.id));
        let ids: Vec<i64> = read.iter().map(|p| p.as_ref().map_or(i64::MIN, |p| p.id)).collect();
        let mut grouped = crate::Grouped { firsts: Vec::with_capacity(order.len()), others: Vec::new(), dates };
        for (id, copies) in order.into_iter().zip(others) {
            let Some(p) = ids.binary_search(&id).ok().and_then(|at| read.get_mut(at)).and_then(Option::take) else {
                // A part the quick look saw that the full read didn't. It can't be (both looked at one moment of the
                // index, and leave out the same parts), but if a later change made them disagree, every part is
                // read in full as before rather than a set of notes going missing from the list.
                drop((read, grouped));
                return Ok(crate::Grouped::of(self.all(cs_roles, cs_octaves)?, dates));
            };
            grouped.firsts.push(p);
            grouped.others.push(copies);
        }
        Ok(grouped)
    }

    /// The parts [`MidiStore::all`] and [`MidiStore::grouped`] read, in no order, and what `look` found first in
    /// the same moment of the index (with the parts it gives back, [`Groups::keep`], the only ones read in full).
    ///
    /// A big index is read in several pieces at once, each on a connection of its own, on the threads of the pool
    /// it's called in (the page calls it in its low-priority one). The pieces each see the index as it is when
    /// their read starts, so if anything was written to it meanwhile (its reading is going on) it's read again, and
    /// after that as one read: the list is always of one moment, as one statement's is.
    fn read_parts(
        &self,
        cs_roles: &HashMap<String, Role>,
        cs_octaves: &HashMap<String, i32>,
        look: impl Fn(&Connection, &HashMap<i64, Arc<Source>>) -> Result<Option<Groups>, MidiError>,
    ) -> Result<(Vec<StoredPhrase>, Option<Groups>), MidiError> {
        use rayon::prelude::*;
        // Not `self` in what the threads share: its connection is one thread's.
        let (path, has) = (self.path.as_path(), (self.has_keys, self.has_shapes));
        for _ in 0..TRIES_IN_PIECES {
            let before = self.written()?;
            let pieces = pieces_of(&self.part_ids()?, rayon::current_num_threads());
            if pieces.len() < 2 {
                break;
            }
            let sources = self.sources()?;
            let groups = look(&self.conn, &sources)?;
            let keep = groups.as_ref().map(|g| g.keep.as_slice());
            let read: Vec<Result<Vec<StoredPhrase>, MidiError>> = pieces
                .par_iter()
                .map(|&(from, to)| {
                    parts_between(&open_piece(path)?, has, from, to, &sources, (cs_roles, cs_octaves), keep)
                })
                .collect();
            let mut list = Vec::new();
            for piece in read {
                list.append(&mut piece?);
            }
            if self.written()? == before {
                return Ok((list, groups));
            }
        }
        // A small index, or one that kept being written: one read, in one view of it.
        let view = self.conn.unchecked_transaction()?;
        let sources = self.sources()?;
        let groups = look(&self.conn, &sources)?;
        let keep = groups.as_ref().map(|g| g.keep.as_slice());
        let list = parts_between(&self.conn, has, i64::MIN, i64::MAX, &sources, (cs_roles, cs_octaves), keep)?;
        view.commit()?;
        Ok((list, groups))
    }

    /// A number that changes each time another connection writes to the index (SQLite's `data_version`).
    fn written(&self) -> Result<i64, MidiError> {
        Ok(self.conn.pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    /// Every part's id, in order. Quick: SQLite reads them from the smallest index that has them.
    fn part_ids(&self) -> Result<Vec<i64>, MidiError> {
        let mut st = self.conn.prepare("SELECT id FROM parts")?;
        let mut ids = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        ids.sort_unstable();
        Ok(ids)
    }

    /// Every file with its facts, by its id: one shared copy for all its parts.
    fn sources(&self) -> Result<HashMap<i64, Arc<Source>>, MidiError> {
        let mut st = self.conn.prepare("SELECT id, path, kind, mtime, size FROM files")?;
        let mut rows = st.query([])?;
        let mut sources = HashMap::new();
        while let Some(r) = rows.next()? {
            let path: String = r.get(1)?;
            let kind = if r.get::<_, i64>(2)? == 1 { SourceKind::File } else { SourceKind::Project };
            let source = Source {
                daw: daw_of(&path, kind).into(),
                path,
                kind,
                mtime: r.get(3)?,
                size: r.get(4)?,
                // A song's tempo is in library.db.
                tempo: None,
            };
            sources.insert(r.get(0)?, Arc::new(source));
        }
        Ok(sources)
    }

    /// Says what kind of part this is (every copy with the same notes), or `None` to go back to the app's guess.
    pub fn set_your_role(&mut self, hash: &str, role: Option<Role>) -> Result<(), MidiError> {
        // None is kept as a row too, so it wins over a correction made in the C# app.
        self.conn.execute(
            "INSERT INTO your_roles (hash, role) VALUES (?1, ?2) ON CONFLICT(hash) DO UPDATE SET role = ?2",
            params![hash, role.map(Role::code)],
        )?;
        Ok(())
    }

    /// Remembers the octaves you moved these notes by (every copy), or `None` to let the app pick again.
    pub fn set_your_octave(&mut self, hash: &str, octaves: Option<i32>) -> Result<(), MidiError> {
        self.conn.execute(
            "INSERT INTO your_octaves (hash, octaves) VALUES (?1, ?2) ON CONFLICT(hash) DO UPDATE SET octaves = ?2",
            params![hash, octaves],
        )?;
        Ok(())
    }

    /// Keeps octaves you chose on the page in the index at `path` (`said`: a note hash and the octaves, as
    /// [`MidiStore::set_your_octave`] takes them), all or none. For a change made while the page shows the index: it
    /// must be there already and this app's, and nothing is made or copied into a new layout from here (as
    /// [`MidiStore::open`] would: a key press mustn't start that, nor leave an empty index where one was taken away).
    /// Waits while the index is being copied into a new layout, so the copy has it too.
    pub fn keep_your_octaves(path: &Path, said: &[(&str, Option<i32>)]) -> Result<(), MidiError> {
        let open_error = |why: String| MidiError::Open { path: path.to_owned(), why };
        let _one = BRINGING.lock().unwrap_or_else(PoisonError::into_inner);
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut conn = Connection::open_with_flags(path, flags).map_err(|e| open_error(e.to_string()))?;
        conn.busy_timeout(WAIT).map_err(|e| open_error(e.to_string()))?;
        let id: i64 =
            conn.pragma_query_value(None, "application_id", |r| r.get(0)).map_err(|e| open_error(e.to_string()))?;
        if id != APPLICATION_ID {
            return Err(open_error("it isn't the Rust app's MIDI index, so it's left as it is".into()));
        }
        let layout: i64 =
            conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(|e| open_error(e.to_string()))?;
        if layout > LAYOUT {
            return Err(open_error("a newer version of the app made it, so this one leaves it as it is".into()));
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut keep = tx.prepare(
                "INSERT INTO your_octaves (hash, octaves) VALUES (?1, ?2) ON CONFLICT(hash) DO UPDATE SET octaves = ?2",
            )?;
            for (hash, octaves) in said {
                keep.execute(params![hash, octaves])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Takes in the corrections you made in the C# app (`roles`, `octaves`, by note hash), once: one already kept for
    /// the same notes wins (it was made in this app since), and the index notes that they're in, so the C# app's
    /// `midi.db` isn't opened again. One transaction, so they're all in, noted, or none: how many kinds and octave
    /// moves were taken in.
    pub fn take_in_old(
        &mut self,
        roles: &HashMap<String, Role>,
        octaves: &HashMap<String, i32>,
    ) -> Result<(usize, usize), MidiError> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (mut took_roles, mut took_octaves) = (0, 0);
        {
            let mut role =
                tx.prepare("INSERT INTO your_roles (hash, role) VALUES (?1, ?2) ON CONFLICT(hash) DO NOTHING")?;
            let mut octave =
                tx.prepare("INSERT INTO your_octaves (hash, octaves) VALUES (?1, ?2) ON CONFLICT(hash) DO NOTHING")?;
            for (hash, r) in roles {
                took_roles += role.execute(params![hash, r.code()])?;
            }
            for (hash, o) in octaves {
                took_octaves += octave.execute(params![hash, o])?;
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            tx.execute(
                "INSERT INTO about (name, value) VALUES (?1, ?2) ON CONFLICT(name) DO UPDATE SET value = ?2",
                params![TOOK_IN_OLD, now],
            )?;
        }
        tx.commit()?;
        Ok((took_roles, took_octaves))
    }

    /// A part's notes, at [`crate::PPQ`]: the part's own (`id`, while its `hash` still matches, as ids of a file
    /// read again go to new parts), else any copy with the same `hash`; none when no file has them any more.
    pub fn notes(&self, id: i64, hash: &str) -> Result<Vec<NoteEvent>, MidiError> {
        // An index of the older layout the page reads as it is, until it's copied into this one: the notes in `notes`.
        let (own, any) = if self.layout >= 2 {
            (
                "SELECT d.data FROM parts p JOIN notes n ON n.id = p.notes JOIN note_data d ON d.notes = n.id
                 WHERE p.id = ?1 AND n.hash = ?2",
                "SELECT d.data FROM notes n JOIN note_data d ON d.notes = n.id WHERE n.hash = ?1 LIMIT 1",
            )
        } else {
            (
                "SELECT n.data FROM parts p JOIN notes n ON n.id = p.notes WHERE p.id = ?1 AND n.hash = ?2",
                "SELECT data FROM notes WHERE hash = ?1 LIMIT 1",
            )
        };
        let data = match self.conn.query_row(own, params![id, hash], |r| r.get::<_, Vec<u8>>(0)).optional()? {
            Some(d) => Some(d),
            None => self.conn.query_row(any, [hash], |r| r.get(0)).optional()?,
        };
        Ok(data.map(|d| decode_notes(&d)).unwrap_or_default())
    }
}

/// What [`copies_of`] found: which parts are the newest copy of their notes.
struct Groups {
    /// The newest part of each set of notes, newest file first (a date that isn't real last), by id.
    order: Vec<i64>,
    /// Beside each of `order`, every other file with the same notes, newest first.
    others: Vec<Vec<Arc<Source>>>,
    /// `order`'s ids in order: the parts read in full.
    keep: Vec<i64>,
}

/// Every part's id, file and notes, sorted as [`MidiStore::all`] sorts its list (by `real`), into sets of the same
/// notes (the same note hash, as [`crate::Catalogue::new`] sorts them): the newest of each, and the files of the
/// rest. Parts whose file or notes aren't there are left out, as [`parts_between`] leaves them out. Small: three
/// numbers a part while it lasts, and each set's notes by a number, not their hash.
fn copies_of(conn: &Connection, sources: &HashMap<i64, Arc<Source>>, real: &RealDates) -> Result<Groups, MidiError> {
    let mut sets: HashMap<i64, u32> = HashMap::new();
    {
        let mut by_hash: HashMap<SmolStr, u32> = HashMap::new();
        let mut st = conn.prepare("SELECT id, hash FROM notes")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let next = u32::try_from(by_hash.len()).unwrap_or(u32::MAX);
            let set = *by_hash.entry(short_text(r, 1)?).or_insert(next);
            sets.insert(r.get(0)?, set);
        }
    }
    let mut parts: Vec<(i64, u32, &Arc<Source>)> = Vec::new();
    let mut st = conn.prepare("SELECT id, file, notes FROM parts")?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (Some(source), Some(&set)) = (sources.get(&r.get::<_, i64>(1)?), sets.get(&r.get::<_, i64>(2)?)) else {
            continue;
        };
        parts.push((r.get(0)?, set, source));
    }
    drop(sets);
    parts.sort_unstable_by_key(|&(id, _, s)| (!real.seconds(s.mtime), std::cmp::Reverse(s.mtime), id));
    let mut at_set: HashMap<u32, usize> = HashMap::new();
    let (mut order, mut others) = (Vec::new(), Vec::<Vec<Arc<Source>>>::new());
    for (id, set, source) in parts {
        match at_set.get(&set) {
            Some(&at) => {
                if let Some(list) = others.get_mut(at) {
                    list.push(Arc::clone(source));
                }
            }
            None => {
                at_set.insert(set, order.len());
                order.push(id);
                others.push(Vec::new());
            }
        }
    }
    let mut keep = order.clone();
    keep.sort_unstable();
    Ok(Groups { order, others, keep })
}

/// The parts with ids `from` to `to` of the index `conn` has open (with its `keys` and `shapes` tables or not), in
/// no order, each with its file's facts from `sources`; only those in `keep` (ids in order) when it's given.
fn parts_between(
    conn: &Connection,
    (has_keys, has_shapes): (bool, bool),
    from: i64,
    to: i64,
    sources: &HashMap<i64, Arc<Source>>,
    (cs_roles, cs_octaves): (&HashMap<String, Role>, &HashMap<String, i32>),
    keep: Option<&[i64]>,
) -> Result<Vec<StoredPhrase>, MidiError> {
    // A key not read yet (version 0) has no word on whether it's cut.
    let (key_fact, key_cut, keys_join) = if has_keys {
        ("k.fact", "CASE WHEN k.version > 0 THEN k.cut END", "LEFT JOIN keys k ON k.notes = n.id")
    } else {
        ("NULL", "NULL", "")
    };
    let (shape, shapes_join) =
        if has_shapes { ("s.shape", "LEFT JOIN shapes s ON s.notes = n.id") } else { ("NULL", "") };
    let mut st = conn.prepare(&format!(
        "SELECT p.id, p.file, p.part, p.clip, p.role, p.why, y.role, n.hash,
                n.count, n.bars, n.lowest, n.highest, n.chroma, n.features, p.members, o.octaves, p.program,
                p.drums, p.track_name, {key_fact}, y.hash IS NOT NULL, o.hash IS NOT NULL, {shape}, {key_cut}
         FROM parts p JOIN notes n ON n.id = p.notes
              LEFT JOIN your_roles y ON y.hash = n.hash LEFT JOIN your_octaves o ON o.hash = n.hash
              {keys_join} {shapes_join}
         WHERE p.id BETWEEN ?1 AND ?2"
    ))?;
    let mut rows = st.query([from, to])?;
    let mut list = Vec::new();
    while let Some(r) = rows.next()? {
        // A part left out (another copy of notes a newer part has) is passed over before any of its text is read
        // or any of it is held. SQLite has still looked it up with its notes, key and shape: as quick as reading
        // all of them was (bench, 27 Nov 2026), and with half as much held at the height of the read.
        let id: i64 = r.get(0)?;
        if keep.is_some_and(|ids| ids.binary_search(&id).is_err()) {
            continue;
        }
        let Some(source) = sources.get(&r.get::<_, i64>(1)?) else { continue };
        let hash = short_text(r, 7)?;
        let mut chroma = [0u8; 12];
        for (to, from) in chroma.iter_mut().zip(r.get_ref(12)?.as_blob().unwrap_or_default()) {
            *to = *from;
        }
        let key_fact = match r.get_ref(19)? {
            rusqlite::types::ValueRef::Blob(b) => <[u8; 8]>::try_from(b).ok().map(KeyFact),
            _ => None,
        };
        // A Rust row (even one saying "back to the guess") wins; with none, the C# app's correction counts.
        let your_role = if r.get::<_, bool>(20)? {
            r.get::<_, Option<i64>>(6)?.map(Role::from_code)
        } else {
            cs_roles.get(hash.as_str()).copied()
        };
        let your_octave = if r.get::<_, bool>(21)? {
            r.get::<_, Option<i64>>(15)?.map(|o| o.clamp(-10, 10) as i32)
        } else {
            cs_octaves.get(hash.as_str()).copied()
        };
        list.push(StoredPhrase {
            id,
            source: Arc::clone(source),
            part: short_text(r, 2)?,
            clip: short_text(r, 3)?,
            role: Role::from_code(r.get(4)?),
            role_why: role_why(r.get_ref(5)?),
            your_role,
            bars: r.get::<_, i64>(9)?.clamp(0, i64::from(i32::MAX)) as i32,
            notes: r.get::<_, i64>(8)?.clamp(0, i64::from(i32::MAX)) as i32,
            lowest: r.get::<_, i64>(10)?.clamp(0, 255) as u8,
            highest: r.get::<_, i64>(11)?.clamp(0, 255) as u8,
            key: key_fact.as_ref().and_then(keys::sure_key),
            key_fact,
            chroma,
            // The chords come with mo-harmony's chord reader.
            chords: Vec::new(),
            features: features_at(r, 13)?,
            members: short_text(r, 14)?,
            program: r.get::<_, Option<i64>>(16)?.filter(|p| (0..128).contains(p)).map(|p| p as u8),
            drums: r.get(17)?,
            track_name: short_text(r, 18)?,
            hash,
            your_octave,
            // 0: kept for notes with no shape.
            shape: r.get::<_, Option<i64>>(22)?.filter(|s| *s != 0),
            cut: r.get(23)?,
        });
    }
    Ok(list)
}

/// Newest file first, sorted here rather than in SQLite: no index has that order, so SQLite would hold a whole
/// sorted copy of every row in memory beside this list. A date that isn't real (a pack whose files all say
/// 31 Dec 2027) is no clue to when the file was saved, so it comes after every real one: it doesn't top the list,
/// and its file's copy of some notes doesn't stand for the copies with a real date.
fn newest_first(mut list: Vec<StoredPhrase>) -> Vec<StoredPhrase> {
    use rayon::prelude::*;
    let real = RealDates::now();
    list.par_sort_unstable_by_key(|p| (!real.seconds(p.source.mtime), std::cmp::Reverse(p.source.mtime), p.id));
    list
}

/// The fewest parts worth a piece of their own in [`MidiStore::all`]: under this, opening another connection costs
/// more than it saves.
const PIECE_AT_LEAST: usize = 20_000;
/// The most pieces [`MidiStore::all`] reads at once: past this the disk and the memory bus are the limit, not cores.
const MOST_PIECES: usize = 8;
/// Each piece's SQLite cache, in KB. A piece reads its parts in order, once, and the tables beside them (each part's
/// notes, key and shape) in close to the same order, so all a cache does is keep the tables' top pages: 2 MB is
/// plenty, and eight pieces at once no longer hold 64 MB between them while they read (rule 23's spirit: memory the
/// read doesn't need stays the system's).
const PIECE_CACHE_KB: i64 = 2_000;
/// How many times [`MidiStore::all`] reads in pieces before it reads as one, when the index is written meanwhile.
const TRIES_IN_PIECES: usize = 2;

/// The id ranges [`MidiStore::all`] reads at once, on `threads` threads: the parts' `ids` (in order) cut into pieces
/// of the same number of parts, however their ids are spread (a long-used index has old ids close together and
/// re-read projects' far up). Each part is in one range and only one; a small index is one range, none is none.
fn pieces_of(ids: &[i64], threads: usize) -> Vec<(i64, i64)> {
    let pieces = threads.min(MOST_PIECES).min(ids.len() / PIECE_AT_LEAST).max(1);
    ids.chunks(ids.len().div_ceil(pieces).max(1))
        .filter_map(|piece| piece.first().copied().zip(piece.last().copied()))
        .collect()
}

/// Opens the index at `path` for one piece of [`MidiStore::all`]: read-only, as [`MidiStore::open_read_only`] does,
/// with a smaller cache (there are several at once).
fn open_piece(path: &Path) -> Result<Connection, MidiError> {
    let open_error = |e: rusqlite::Error| MidiError::Open { path: path.to_owned(), why: e.to_string() };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(open_error)?;
    conn.busy_timeout(Duration::from_secs(2)).map_err(open_error)?;
    conn.pragma_update(None, "query_only", true).map_err(open_error)?;
    conn.pragma_update(None, "temp_store", "MEMORY").map_err(open_error)?;
    conn.pragma_update(None, "cache_size", -PIECE_CACHE_KB).map_err(open_error)?;
    Ok(conn)
}

/// What a file's DAW is, as the library names it ("Bitwig Studio"); "MIDI" for a `.mid` file.
pub fn daw_of(path: &str, kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::File => "MIDI",
        SourceKind::Project => mo_library::scan::daw_of(path).unwrap_or(""),
    }
}

/// The hash of a set of notes exactly as stored, velocities and attributes too: 16 capital hex letters.
fn sound_of(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().take(8).map(|b| format!("{b:02X}")).collect()
}

/// [`NOTE_BYTES`] a note: start and length (32-bit, held to what fits), key, the 16-bit velocity and the MIDI 2.0
/// attribute, little-endian.
pub fn encode_notes(notes: &[NoteEvent]) -> Vec<u8> {
    let mut data = Vec::with_capacity(notes.len() * NOTE_BYTES);
    for n in notes {
        data.extend(clamp32(n.start).to_le_bytes());
        data.extend(clamp32(n.length).to_le_bytes());
        data.push(n.key);
        data.extend(n.velocity.to_le_bytes());
        data.push(n.attribute.kind);
        data.extend(n.attribute.data.to_le_bytes());
    }
    data
}

fn clamp32(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The notes [`encode_notes`] wrote. A short piece at the end (a damaged row) is left out.
pub fn decode_notes(data: &[u8]) -> Vec<NoteEvent> {
    let (notes, _damaged) = data.as_chunks::<NOTE_BYTES>();
    notes
        .iter()
        .map(|&[s0, s1, s2, s3, l0, l1, l2, l3, key, v0, v1, kind, d0, d1]| NoteEvent {
            start: i64::from(i32::from_le_bytes([s0, s1, s2, s3])),
            length: i64::from(i32::from_le_bytes([l0, l1, l2, l3])),
            key,
            velocity: u16::from_le_bytes([v0, v1]),
            muted: false,
            step: false,
            attribute: NoteAttribute { kind, data: u16::from_le_bytes([d0, d1]) },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MX-1 of the 19 Dec review: keeping what was read used Windows' temp folder, so it failed when C: was full.
    #[test]
    fn writing_the_index_sorts_in_memory_and_a_full_drive_is_said_plainly() {
        let dir = PathBuf::from(std::env!("CARGO_MANIFEST_DIR")).join("../../target/mo-midi-memory");
        let dir = std::env::var_os("CARGO_TARGET_TMPDIR").map_or(dir, PathBuf::from);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("memory-{}.db", std::process::id()));
        let store = MidiStore::open(&path).unwrap();
        // 2 is memory.
        assert_eq!(store.conn.query_row("PRAGMA temp_store", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        drop(store);
        remove_with_sides(&path).unwrap();
        let full = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None);
        let said = MidiError::from(full).to_string();
        assert!(said.contains("a drive has no room left") && !said.contains("read"), "{said}");
    }

    #[test]
    fn the_pieces_a_big_index_is_read_in_hold_every_part_once_and_as_many_each() {
        let even: Vec<i64> = (1..=359_000).collect();
        // A small index is one read; none is none.
        assert_eq!(pieces_of(&even[..500], 32), [(1, 500)]);
        assert_eq!(pieces_of(&[7], 8), [(7, 7)]);
        assert!(pieces_of(&[], 8).is_empty());
        // 359,000 parts on 32 threads: eight pieces at most. Fewer threads, fewer pieces; fewer parts, fewer pieces.
        assert_eq!(pieces_of(&even, 32).len(), 8);
        assert_eq!(pieces_of(&even, 3).len(), 3);
        assert_eq!(pieces_of(&even[..45_000], 32).len(), 2);
        // A long-used index: old ids close together, re-read projects' far up, a gap between.
        let uneven: Vec<i64> = (1..=300_000).chain((2_000_000..2_200_000).map(|i| i * 3)).collect();
        for (ids, threads) in [(&even, 32), (&uneven, 8), (&uneven, 5)] {
            let pieces = pieces_of(ids, threads);
            let held = |&(from, to): &(i64, i64)| ids.iter().filter(|id| (from..=to).contains(*id)).count();
            assert_eq!(pieces.iter().map(held).sum::<usize>(), ids.len(), "every part");
            assert!(pieces.windows(2).all(|w| w[0].1 < w[1].0), "in one piece only: {pieces:?}");
            let sizes: Vec<usize> = pieces.iter().map(held).collect();
            let (most, fewest) = (sizes.iter().max().copied().unwrap(), sizes.iter().min().copied().unwrap());
            assert!(most - fewest <= pieces.len(), "as many in each: {sizes:?}");
        }
    }

    #[test]
    fn notes_keep_midi_2_resolution() {
        let n = NoteEvent {
            start: -48,
            length: i64::MAX,
            key: 131,
            velocity: 40_000,
            muted: false,
            step: false,
            attribute: NoteAttribute { kind: 3, data: 0x3C80 },
        };
        let data = encode_notes(&[n]);
        assert_eq!(data.len(), NOTE_BYTES);
        let back = decode_notes(&data);
        assert_eq!(back, [NoteEvent { length: i64::from(i32::MAX), ..n }]);
        // The same notes played softer are another sound.
        let soft = encode_notes(&[NoteEvent { velocity: 1000, ..n }]);
        assert_ne!(sound_of(&data), sound_of(&soft));
    }
}
