//! Making the app's own song library, `songs.db`, from the C# app's `library.db` (step 2 of the new databases): once,
//! in the background, a little after the app starts, with a card that says how it went. The app switches to it at
//! the next start ([`mo_library::songs_db::at_start`]); until then, and if it can't be made, `library.db` is read as
//! before (one that fails the same way twice waits a week, or for a change: [`songs_db::note_failed`]).
//!
//! And keeping `songs.db`'s one backup copy, once a day at most ([`back_up_daily`]), which the start puts a damaged
//! library back from ([`mo_library::songs_backup`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mo_library::songs::thousands;
use mo_library::songs_backup::{self, BackedUp};
use mo_library::songs_db::{self, Made};

use crate::activity::Feed;
use crate::log;

/// How long after the start it waits, so the pages read what they show first: making it reads the whole of
/// `library.db` (a minute or more on a slow drive).
const WAIT: Duration = Duration::from_secs(45);

/// How long after the start the song library's backup copy is first looked at: the pages have read what they show, and
/// the catch-up with your project folders is kept by then.
const BACK_UP_AFTER: Duration = Duration::from_secs(5 * 60);

/// How often it's looked at while the app stays open: only a few notes are read unless a day has gone by.
const BACK_UP_EVERY: Duration = Duration::from_secs(60 * 60);

/// Room left free on the drive beyond the new file.
const SPARE_ROOM: u64 = 1 << 30;

/// Where the DAWs keep your projects unless told otherwise, below your Documents folder: each DAW's own project
/// folders, the likeliest first (Studio One is Fender Studio Pro since version 8). Live has none: it asks where.
const USUAL_PROJECT_FOLDERS: [(&str, &[&str]); 9] = [
    ("FL Studio", &["Image-Line", "FL Studio", "Projects"]),
    ("Bitwig Studio", &["Bitwig Studio", "Projects"]),
    ("Studio One", &["Studio One", "Songs"]),
    ("Studio One", &["Fender Studio Pro", "Sessions"]),
    ("Studio One", &["Fender Studio Pro", "Songs"]),
    ("Studio One", &["Studio Pro", "Sessions"]),
    ("Studio One", &["Studio Pro", "Songs"]),
    (mo_formats::ableton::DAW, &["Ableton", "Projects"]),
    (mo_formats::ableton::DAW, &["Ableton", "Live Projects"]),
];

/// `daw`'s usual project folders in `documents` that are there.
pub fn usual_project_folders_of(daw: &str, documents: &Path) -> Vec<PathBuf> {
    USUAL_PROJECT_FOLDERS
        .iter()
        .filter(|(d, _)| *d == daw)
        .map(|(_, parts)| parts.iter().fold(documents.to_path_buf(), |p, part| p.join(part)))
        .filter(|p| p.is_dir())
        .collect()
}

/// Makes a new, empty song library in the data folder `dir`, when there's none at all (a beta tester's PC, which never
/// had the C# app: [`songs_db::start_new`]). No folder is in its list yet: the quick start guide opens on it, and asks
/// which are yours before anything is read ([`crate::guide`]). `None` (and a line in the log) when it couldn't be made:
/// the app opens as before, with nothing to keep songs in.
pub fn start_new(dir: &Path) -> Option<songs_db::AtStart> {
    match songs_db::start_new(dir, &[]) {
        Ok(made) => Some(made),
        Err(e) => {
            log::warning("Song library", &format!("Couldn't make a new song library: {e}"));
            None
        }
    }
}

/// Makes `songs.db` in the data folder `dir` from the `library.db` there, on a low-priority thread of its own, after
/// [`WAIT`].
pub fn make_later(dir: PathBuf, feed: Feed) {
    let started = crate::background::spawn("Song library", move || {
        std::thread::sleep(WAIT);
        let _ = make_now(&dir, &feed);
    });
    if let Err(e) = started {
        log::warning("Song library", &format!("Couldn't start making songs.db: {e}"));
    }
}

/// Gives the app's own `songs.db` the indexes the Songs list is read from, if it was made before them
/// ([`songs_db::tune`]): once, straight away, on a low-priority thread of its own, with a line in the log. The pages
/// read as before meanwhile; the list is quicker from the next read on.
pub fn tune_soon(songs: PathBuf) {
    let started = crate::background::spawn("Song library indexes", move || match songs_db::tune(&songs) {
        Ok(Some(took)) => log::info(
            "Song library",
            &format!("Gave songs.db the Songs list's indexes in {} ms (once)", took.as_millis()),
        ),
        Ok(None) => {}
        Err(why) => log::warning(
            "Song library",
            &format!("songs.db couldn't be given the Songs list's indexes ({why}); tried again next start"),
        ),
    });
    if let Err(e) = started {
        log::warning("Song library", &format!("Couldn't start giving songs.db its indexes: {e}"));
    }
}

/// Keeps the backup copy of the app's own library at `songs` up to date while the app is open
/// ([`songs_backup::back_up`]): once a day at most, on a low-priority thread of its own. One found damaged as it's
/// copied is said on a card of `feed`, and put back at the next start.
pub fn back_up_daily(songs: PathBuf, feed: Feed) {
    let started = crate::background::spawn("Song library backup", move || {
        std::thread::sleep(BACK_UP_AFTER);
        while back_up_now(&songs, &feed) {
            std::thread::sleep(BACK_UP_EVERY);
        }
    });
    if let Err(e) = started {
        log::warning("Song library", &format!("Couldn't start keeping songs.db's backup copy: {e}"));
    }
}

/// Makes the backup copy of the library at `songs` if one is due, with a line in the log. Whether to look again later:
/// not once the library was found damaged, as it's put back at the next start.
fn back_up_now(songs: &Path, feed: &Feed) -> bool {
    if !songs_backup::due(songs) {
        return true;
    }
    if let Err(why) = room_to_back_up(songs) {
        log::warning("Song library", &format!("Didn't make songs.db's backup copy: {why}; tried again in an hour"));
        return true;
    }
    match songs_backup::back_up(songs) {
        None => {}
        Some(BackedUp::Made { bytes, took }) => log::info(
            "Song library",
            &format!(
                "Made songs.db's backup copy ({}) and checked it, in {:.1} s",
                mo_space::size_text(bytes),
                took.as_secs_f32()
            ),
        ),
        Some(BackedUp::NotNow(why)) => log::warning(
            "Song library",
            &format!("Couldn't make songs.db's backup copy just now: {why}; tried again in an hour"),
        ),
        Some(BackedUp::Damaged(why)) => {
            say_damaged(&damaged(songs, &why), feed);
            return false;
        }
    }
    true
}

/// Whether the drive has room for a backup copy of the library at `songs`, with [`SPARE_ROOM`] to spare.
fn room_to_back_up(songs: &Path) -> Result<(), String> {
    let needed = std::fs::metadata(songs).map_or(0, |m| m.len()) + SPARE_ROOM;
    match crate::data_move::free_room(songs) {
        Some(free) if free < needed => Err(format!(
            "there isn't room on the drive: it needs about {} and has {} free",
            mo_space::size_text(needed),
            mo_space::size_text(free)
        )),
        _ => Ok(()),
    }
}

/// The card's title when the song library is found damaged while the app is open.
pub const DAMAGED: &str = "Your song library is damaged";

/// The library at `songs` was found damaged (`why`) while the app is open: notes that the next start is to put it back
/// from its backup copy ([`songs_backup::ask_to_mend`]), and gives the words for it. Not for the window's thread: it
/// reads the copy's notes.
pub fn damaged(songs: &Path, why: &str) -> String {
    log::error("Song library", &format!("{} is damaged: {why}", songs.display()));
    match songs_backup::ask_to_mend(songs, why) {
        Some(made) => format!(
            "Close the app and open it again: your library is put back from its backup copy of {}. What's given to \
             songs until then may not be kept.",
            songs_backup::date(made)
        ),
        None => format!(
            "It couldn't be read ({why}), and there's no backup copy of it. It's left as it is: press F12 to send a \
             note about it."
        ),
    }
}

/// Says on a card of `feed`, once a run, that the song library was found damaged (`text`: [`damaged`]).
pub fn say_damaged(text: &str, feed: &Feed) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        feed.notice(DAMAGED, text);
    }
}

/// Makes `songs.db` in `dir` now, saying how on `feed` and in the log: what it made, or why it couldn't.
pub fn make_now(dir: &Path, feed: &Feed) -> Result<Made, String> {
    let library = dir.join(songs_db::OLD_FILE_NAME);
    let songs = dir.join(songs_db::FILE_NAME);
    let job = feed.start("Making the app's own song library", "Reading library.db once, to make songs.db from it");
    let began = Instant::now();
    let mut waits = false;
    let made = room_for(&library, &songs).and_then(|()| {
        songs_db::make(&library, &songs, &mut |done| job.progress(done, None)).map_err(|e| {
            let why = e.to_string();
            // Room may be made before the next start; anything else may well happen every time.
            waits = songs_db::note_failed(dir, &crate::version::version(), &why);
            why
        })
    });
    match &made {
        Ok(made) => {
            let line = made_line(made);
            log::info(
                "Song library",
                &format!(
                    "Made songs.db in {:.1} s ({} rows checked): {line}",
                    began.elapsed().as_secs_f32(),
                    made.rows
                ),
            );
            job.done_as("Made the app's own song library", &line);
        }
        Err(why) => {
            log::warning("Song library", &format!("Couldn't make songs.db: {why}"));
            let when = if waits {
                "It's tried again once library.db or the app changes, or in a week"
            } else {
                "It's tried again next start"
            };
            job.failed_as("Couldn't make the app's own song library", &format!("{why}. {when}."));
        }
    }
    made
}

/// What the card says once it's made: "3,041 saves, 96 MB beside library.db's 720 MB. Songs opens from it at the
/// next start."
pub fn made_line(made: &Made) -> String {
    let saves = if made.saves == 1 { "1 save".to_owned() } else { format!("{} saves", thousands(made.saves as usize)) };
    format!(
        "{saves}, {} beside library.db's {}. The app opens it from the next start.",
        mo_space::size_text(made.bytes),
        mo_space::size_text(made.from_bytes)
    )
}

/// Whether the drive has room for the new file: about half of `library.db` with its `-wal` (the track details
/// compress to a fraction of them) and [`SPARE_ROOM`] to spare. An out-of-step `songs.db` there goes first, so its room
/// counts as free.
fn room_for(library: &Path, songs: &Path) -> Result<(), String> {
    let sizes = |db: &Path, ends: &[&str]| -> u64 {
        ends.iter().filter_map(|end| std::fs::metadata(format!("{}{end}", db.display())).ok()).map(|m| m.len()).sum()
    };
    let needed = sizes(library, &["", "-wal"]) / 2 + SPARE_ROOM;
    let going = sizes(songs, &["", "-wal", "-shm"]);
    match crate::data_move::free_room(library) {
        Some(free) if free.saturating_add(going) < needed => Err(format!(
            "there isn't room on the drive: it needs about {} and has {} free",
            mo_space::size_text(needed),
            mo_space::size_text(free)
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_says_what_was_made_in_plain_words() {
        let made = Made { saves: 3_041, rows: 400_000, bytes: 96 << 20, from_bytes: 720 << 20 };
        let line = made_line(&made);
        assert!(line.starts_with("3,041 saves, "), "{line}");
        assert!(line.ends_with("The app opens it from the next start."), "{line}");
        assert!(made_line(&Made { saves: 1, ..made }).starts_with("1 save, "));
    }

    #[test]
    fn made_now_from_the_library_beside_it_and_said_on_a_card() {
        let dir = std::env::temp_dir().join(format!("mo-song-library-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, mtime INTEGER, info TEXT);
                 INSERT INTO projects VALUES (1, 'C:\\a\\One.flp', 'One', 'FL Studio', 'C:\\a', 1, '{}');",
            )
            .unwrap();
        let feed = Feed::default();
        let made = make_now(&dir, &feed).unwrap();
        assert_eq!(made.saves, 1);
        let cards = feed.visible(Instant::now());
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].title, "Made the app's own song library");
        // Made once: the next start switches to it.
        assert_eq!(songs_db::at_start(&dir, "test").library, dir.join("songs.db"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole-app review of 22 Dec, ZD-6: songs.db had no copy, so a damaged one was lost with all you'd given
    /// your songs.
    #[test]
    fn the_librarys_copy_is_made_and_a_damaged_library_is_said_with_the_copys_date() {
        let dir = std::env::temp_dir().join(format!("mo-song-library-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let songs = songs_db::start_new(&dir, &[]).unwrap().library;
        let feed = Feed::default();
        // Nothing to put it back from yet.
        assert!(damaged(&songs, "malformed").contains("there's no backup copy"));
        assert!(back_up_now(&songs, &feed));
        assert!(songs_backup::backup_of(&songs).is_file());
        assert!(feed.visible(Instant::now()).is_empty(), "a copy made is no card");
        let line = damaged(&songs, "malformed");
        assert!(line.starts_with("Close the app and open it again") && line.contains("backup copy of "), "{line}");
        assert!(dir.join(songs_backup::MEND_NOTE).is_file());
        say_damaged(&line, &feed);
        say_damaged(&line, &feed);
        let cards = feed.visible(Instant::now());
        assert_eq!(cards.len(), 1, "said once a run");
        assert_eq!(cards[0].title, DAMAGED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_that_cant_be_made_is_noted_so_it_isnt_tried_at_every_start() {
        let dir = std::env::temp_dir().join(format!("mo-song-library-failing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, mtime INTEGER, info TEXT);
                 CREATE TABLE mystery (x);",
            )
            .unwrap();
        let feed = Feed::default();
        assert!(make_now(&dir, &feed).is_err());
        assert_eq!(feed.visible(Instant::now())[0].title, "Couldn't make the app's own song library");
        let note = std::fs::read_to_string(dir.join(songs_db::FAILED_NOTE)).unwrap();
        assert!(note.contains("tries: 1") && note.contains("doesn't know"), "{note}");
        assert!(feed.visible(Instant::now())[0].detail.ends_with("tried again next start."));
        // The same again: it waits, and says so.
        assert!(make_now(&dir, &feed).is_err());
        let cards = feed.visible(Instant::now());
        assert!(cards.iter().any(|c| c.detail.ends_with("or in a week.")), "{cards:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
