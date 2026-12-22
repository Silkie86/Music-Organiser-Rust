//! The song library's backup copy: one checked copy of the app's own `songs.db`, kept beside it as `songs.db.backup`
//! (the whole-app review of 22 Dec, ZD-6), as the sound library has one (`mo_sounds::compact::backup`).
//!
//! Your statuses, stars, tags, notes, to-dos and folder lists are in `songs.db` alone, and `library.db` it was made
//! from is put away: a damaged one couldn't be made again.
//!
//! - **Made** ([`back_up`]) once a day at most, in the background, by SQLite itself (`VACUUM INTO`: one read of the
//!   library at one moment, into a file of its own), checked whole (`integrity_check`, and as many saves as the
//!   library), put on the disk, and only then given the backup's name, in place of the one before. There's only ever
//!   one (rule 28). A library that hasn't changed since is copied again after a week, so the copy is never one that
//!   lay unread for long. A library found damaged as it's copied never takes the place of the copy.
//! - **Put back** ([`put_back`]) as the app starts, before anything has the library open ([`crate::songs_db::at_start`]):
//!   when `songs.db` can't be read because it's damaged (looked at twice, a moment apart), when it isn't there though
//!   its copy is, or when the app found it damaged in an earlier run ([`ask_to_mend`], a note in the data folder) and
//!   SQLite's check says so too. A read that only failed isn't damage without that note: the drive may not have
//!   answered just then. The copy is checked again, copied beside the library and given its name.
//! - **The damaged one** is put aside under a name of its own ([`damaged_ones`]) and never removed by the app: it holds
//!   what changed since the copy was made. [`MOST_PUT_ASIDE`] of them at most, so they can't fill the drive either:
//!   past that nothing is put back until you've moved them.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::db::is_damage;
use crate::list_copy::{stamp_of, with_ending};
use crate::songs_db::{APPLICATION_ID, FILE_NAME, Found, Part, VERSION, look, new_path, open_read_only, unix_now};

/// The backup copy's name ends so, after the library's: `songs.db.backup`.
pub(crate) const BACKUP_END: &str = ".backup";

/// A damaged library is put aside under its name and this (then `-2`, `-3` and on): `songs.db.damaged`.
const DAMAGED_END: &str = ".damaged";

/// How many damaged libraries are put aside at most: each is as big as the library was.
pub const MOST_PUT_ASIDE: usize = 5;

/// The note, in the data folder, that the library was found damaged while the app had it open ([`ask_to_mend`]): the
/// next start looks at all of it, and puts it back from its copy if it is. Removed once that's done.
pub const MEND_NOTE: &str = "songs-db-mend.txt";

/// How old the copy may be before a library that changed is copied again.
const A_DAY: i64 = 24 * 60 * 60;

/// How old the copy may be before one that didn't change is.
const A_WEEK: i64 = 7 * A_DAY;

/// The keys in the copy's `songs_info` that hold when it was made (Unix seconds), and how the library's files looked
/// then ([`stamp_of`]).
const BACKED_UP_AT: &str = "backed_up_at";
const BACKED_UP_FROM: &str = "backed_up_from";

/// Where the backup copy of the library at `songs` is kept: beside it.
pub fn backup_of(songs: &Path) -> PathBuf {
    with_ending(songs, BACKUP_END)
}

/// The names the damaged libraries put aside can have, beside the library at `songs`, whether or not they're there.
pub fn damaged_ones(songs: &Path) -> Vec<PathBuf> {
    (1..=MOST_PUT_ASIDE)
        .map(|n| with_ending(songs, &if n == 1 { DAMAGED_END.to_owned() } else { format!("{DAMAGED_END}-{n}") }))
        .collect()
}

/// What [`back_up`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackedUp {
    /// Made: how big it is, in bytes, and how long making and checking it took.
    Made { bytes: u64, took: Duration },
    /// Not made this time, and why. The copy before, if there is one, stays as it was.
    NotNow(String),
    /// Not made, as the library itself is damaged, and why: it wants mending ([`ask_to_mend`]). The copy before stays
    /// as it was.
    Damaged(String),
}

/// Whether the library at `songs` wants its backup copy made: it's the app's own, and the copy is missing, unusable,
/// or a day old (a week, when the library hasn't changed since). Only a look at a few notes.
pub fn due(songs: &Path) -> bool {
    if crate::songs_db::own_since(songs).is_none() {
        return false;
    }
    let Some((at, from)) = notes(&backup_of(songs)) else { return true };
    // A time ahead of now (the clock was put back) doesn't count as recent.
    let age = unix_now() - at;
    let made_within = |most: i64| (0..most).contains(&age);
    !(made_within(A_DAY) || made_within(A_WEEK) && from.is_some() && from == stamp_of(songs))
}

/// Makes the backup copy of the library at `songs` when it's [`due`]; `None` when it isn't. Reads the whole library and
/// writes about its size, so it's for the background, at low priority.
pub fn back_up(songs: &Path) -> Option<BackedUp> {
    if !due(songs) {
        return None;
    }
    let began = Instant::now();
    Some(match make(songs) {
        Ok(bytes) => BackedUp::Made { bytes, took: began.elapsed() },
        Err(not) => not,
    })
}

/// When the copy at `backup` was made and what of, when it's a backup copy of the app's own library.
fn notes(backup: &Path) -> Option<(i64, Option<String>)> {
    if !matches!(look(backup), Ok(Found::Songs { own: Some(_), .. })) {
        return None;
    }
    let conn = open_read_only(backup).ok()?;
    let at: i64 = conn.query_row("SELECT value FROM songs_info WHERE key = ?1", [BACKED_UP_AT], |r| r.get(0)).ok()?;
    let from = conn.query_row("SELECT value FROM songs_info WHERE key = ?1", [BACKED_UP_FROM], |r| r.get(0));
    Some((at, from.ok()))
}

fn make(songs: &Path) -> Result<u64, BackedUp> {
    let not_now = |why: String| BackedUp::NotNow(why);
    let part = new_path(songs);
    // Removed again, with what an earlier try left of it, unless it's put in place.
    let mut half_made = Part::new(part.clone());
    let name = part.to_str().ok_or_else(|| not_now("its folder's name can't be given to SQLite".to_owned()))?;
    // How the library looks before it's read: a change made meanwhile counts as one since the copy.
    let from = stamp_of(songs);
    let saves = (|| -> rusqlite::Result<i64> {
        let conn = open_read_only(songs)?;
        let saves = count_saves(&conn)?;
        conn.execute("VACUUM INTO ?1", [name])?;
        Ok(saves)
    })()
    .map_err(|e| if is_damage(&e) { BackedUp::Damaged(e.to_string()) } else { not_now(e.to_string()) })?;
    (|| -> rusqlite::Result<()> {
        let conn = open_to_write(&part)?;
        conn.execute(
            "INSERT OR REPLACE INTO songs_info (key, value) VALUES (?1, ?2), (?3, ?4)",
            params![BACKED_UP_AT, unix_now(), BACKED_UP_FROM, from],
        )?;
        conn.close().map_err(|(_, e)| e)
    })()
    .map_err(|e| not_now(format!("it couldn't be noted ({e})")))?;
    check(&part, "integrity_check", Some(saves)).map_err(not_now)?;
    sync(&part).map_err(|e| not_now(e.to_string()))?;
    let backup = backup_of(songs);
    fs::rename(&part, &backup).map_err(|e| not_now(format!("it couldn't be given its name ({e})")))?;
    half_made.kept();
    Ok(fs::metadata(&backup).map_or(0, |m| m.len()))
}

fn count_saves(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
}

fn open_to_write(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
}

/// Puts the file at `path` on the disk (Windows only flushes a file for a program that may write to it).
fn sync(path: &Path) -> std::io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.sync_all()
}

/// Checks the copy at `path` with SQLite's own `how` (`integrity_check`, or the quicker `quick_check`): whole, the
/// app's own library of this layout, with `saves` saves when that's known. Why not, if it isn't.
fn check(path: &Path, how: &str, saves: Option<i64>) -> Result<(), String> {
    let said = (|| -> rusqlite::Result<Result<(), String>> {
        let conn = open_read_only(path)?;
        let said: String = conn.query_row(&format!("PRAGMA {how}"), [], |r| r.get(0))?;
        if said != "ok" {
            return Ok(Err(format!("SQLite's check of it failed ({said})")));
        }
        let id: i32 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let own: Option<i64> =
            conn.query_row("SELECT value FROM songs_info WHERE key = 'own_since'", [], |r| r.get(0)).optional()?;
        if id != APPLICATION_ID || version != VERSION || own.is_none() {
            return Ok(Err("it isn't a whole copy of the app's own song library".to_owned()));
        }
        let held = count_saves(&conn)?;
        Ok(match saves.filter(|&s| s != held) {
            // Saves were taken in between the count and the copy: the next try has them.
            Some(saves) => Err(format!("it holds {held} saves, not {saves}")),
            None => Ok(()),
        })
    })();
    said.map_err(|e| e.to_string())?
}

/// The library at `songs` was found damaged (`why`) while the app had it open: notes that the next start is to put it
/// back from its copy, and gives when that was made, for a card. `None`, and nothing noted, when it isn't the app's own
/// `songs.db` or has no copy.
pub fn ask_to_mend(songs: &Path, why: &str) -> Option<i64> {
    if songs.file_name().is_none_or(|n| n != FILE_NAME) {
        return None;
    }
    let (made, _) = notes(&backup_of(songs))?;
    let why: String = why.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let text = format!("songs.db was found damaged, and is looked at when the app starts next.\nwhy: {why}\n");
    fs::write(songs.with_file_name(MEND_NOTE), text).is_ok().then_some(made)
}

/// Why the library at `songs` is to be put back from its backup copy as the app starts, if it is: `found` is what a
/// look at it just now gave. Reads the whole library only when an earlier run found it damaged ([`ask_to_mend`]).
pub(crate) fn wanted(songs: &Path, found: Seen<'_>) -> Option<String> {
    let note = songs.with_file_name(MEND_NOTE);
    let has_copy = fs::symlink_metadata(backup_of(songs)).is_ok_and(|m| m.is_file());
    let why = match found {
        _ if !has_copy => None,
        // Surely not there, rather than a folder that can't be looked in just now.
        Seen::Nothing => fs::symlink_metadata(songs)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            .then(|| "it wasn't there".to_owned()),
        Seen::Damaged(why) => Some(format!("it was damaged: {why}")),
        Seen::Own | Seen::NoAnswer if note.exists() => {
            let whole = open_read_only(songs)
                .and_then(|conn| conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)));
            match whole {
                Ok(said) if said == "ok" => None,
                Ok(said) => Some(format!("it was damaged: {said}")),
                Err(e) if is_damage(&e) => Some(format!("it was damaged: {e}")),
                // Held just now: asked again at the next start.
                Err(_) => return None,
            }
        }
        // It can't be told just now (another program holds it): asked again at the next start.
        Seen::Other => return None,
        Seen::Own | Seen::NoAnswer => None,
    };
    if why.is_none() {
        let _ = fs::remove_file(note);
    }
    why
}

/// What a look at `songs.db` gave, as far as [`wanted`] asks.
pub(crate) enum Seen<'a> {
    Nothing,
    /// The app's own library, as far as its own notes go.
    Own,
    /// It can't be read, and that's the file itself.
    Damaged(&'a str),
    /// The disk couldn't read it ([`crate::db::is_failed_read`]), which may be the drive just then and not the file.
    NoAnswer,
    /// Anything else: another program holding it, a newer layout, one that isn't the app's own yet.
    Other,
}

/// What [`put_back`] did: when the copy was made (Unix seconds), and what the damaged library is called now (`None`
/// when there was none).
#[derive(Debug)]
pub(crate) struct PutBack {
    pub made: i64,
    pub aside: Option<String>,
}

/// Puts the library at `songs` back from its backup copy, for one that's damaged or gone. The copy is checked, copied
/// beside the library and put on the disk; then the damaged library is put aside with SQLite's log of it, and the new
/// one given its name. Why not, if it couldn't be: everything is as it was then.
///
/// Only as the app starts, before it has opened the library: Windows moves no file that's open (another copy of the
/// app holding it makes this fail, and nothing changes).
pub(crate) fn put_back(songs: &Path) -> Result<PutBack, String> {
    let backup = backup_of(songs);
    let Some((made, _)) = notes(&backup) else {
        return Err("the copy isn't a whole copy of the app's own song library".to_owned());
    };
    check(&backup, "quick_check", None).map_err(|why| format!("the copy can't be used: {why}"))?;
    let there = |path: &Path| fs::symlink_metadata(path).is_ok();
    // SQLite's log of a library that has gone would be played onto the one put in its place: it's put aside as well.
    let any = |path: &Path| MOVED_WITH_IT.iter().any(|end| there(&with_ending(path, end)));
    let aside = match any(songs) {
        false => None,
        true => Some(damaged_ones(songs).into_iter().find(|p| !any(p)).ok_or_else(|| {
            format!(
                "{MOST_PUT_ASIDE} damaged ones are already put aside in the app's data folder ({FILE_NAME}{DAMAGED_END} \
                 and on): move them somewhere else first"
            )
        })?),
    };
    let part = new_path(songs);
    let mut half_made = Part::new(part.clone());
    let copied = fs::copy(&backup, &part).map_err(|e| e.to_string()).and_then(|_| {
        (|| -> rusqlite::Result<()> {
            let conn = open_to_write(&part)?;
            // The library isn't a copy of itself, and works in WAL mode, as it was made.
            conn.execute("DELETE FROM songs_info WHERE key IN (?1, ?2)", [BACKED_UP_AT, BACKED_UP_FROM])?;
            conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
            conn.close().map_err(|(_, e)| e)
        })()
        .map_err(|e| e.to_string())?;
        sync(&part).map_err(|e| e.to_string())
    });
    copied.map_err(|why| format!("the copy couldn't be copied ({why})"))?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let swapped = (|| -> std::io::Result<()> {
        if let Some(aside) = &aside {
            for end in MOVED_WITH_IT {
                let (from, to) = (with_ending(songs, end), with_ending(aside, end));
                if there(&from) {
                    fs::rename(&from, &to)?;
                    moved.push((from, to));
                }
            }
        }
        // Only SQLite's index of the log, made again when it's wanted.
        match fs::remove_file(with_ending(songs, "-shm")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        fs::rename(&part, songs)
    })();
    if let Err(e) = swapped {
        for (from, to) in moved.iter().rev() {
            let _ = fs::rename(to, from);
        }
        return Err(format!("it couldn't be put in place ({e})"));
    }
    half_made.kept();
    let _ = fs::remove_file(songs.with_file_name(MEND_NOTE));
    let aside = aside.and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    Ok(PutBack { made, aside })
}

/// What's put aside of a damaged library, by how each file's name ends: SQLite's logs first, the library last, so a
/// start cut off part way still finds a library to put back.
const MOVED_WITH_IT: [&str; 3] = ["-wal", "-journal", ""];

/// When a copy was made (Unix seconds), as a card says it, in the computer's own time: "21 Dec 14:05".
pub fn date(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%-d %b %H:%M").to_string())
        .unwrap_or_default()
}
