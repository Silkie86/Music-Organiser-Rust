//! songs.db's backup copy: made once a day, checked, and the library put back from it as the app starts when it's
//! damaged or gone, with the damaged one kept.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use mo_library::songs_backup::{self, BackedUp};
use mo_library::songs_db::{self, State};
use mo_library::{Library, songs_backup::MOST_PUT_ASIDE};
use rusqlite::Connection;

/// A data folder of its own, with the app's own songs.db holding `saves` saves, each with a long note (so the library
/// is many pages).
fn data(name: &str, saves: usize) -> (PathBuf, PathBuf) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-songs-backup").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let songs = songs_db::start_new(&dir, &[]).unwrap().library;
    let c = Connection::open(&songs).unwrap();
    for i in 0..saves {
        c.execute(
            "INSERT INTO projects (path, name, daw, notes) VALUES (?1, ?2, 'FL Studio', ?3)",
            [format!("C:\\beats\\{i}.flp"), format!("Song {i}"), "a drop ".repeat(200)],
        )
        .unwrap();
    }
    (dir, songs)
}

fn rate(songs: &Path, stars: i64) {
    Connection::open(songs).unwrap().execute("UPDATE projects SET rating = ?1 WHERE id = 1", [stars]).unwrap();
}

fn stars(songs: &Path) -> i64 {
    Connection::open(songs).unwrap().query_row("SELECT rating FROM projects WHERE id = 1", [], |r| r.get(0)).unwrap()
}

/// Makes the backup copy at `backup` look as if it was made `days` ago.
fn age(backup: &Path, days: i64) {
    let c = Connection::open(backup).unwrap();
    let back = days * 24 * 60 * 60;
    c.execute("UPDATE songs_info SET value = value - ?1 WHERE key = 'backed_up_at'", [back]).unwrap();
}

/// The files in the data folder, but for the two SQLite keeps beside a library that was only read.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "songs.db-shm" && n != "songs.db-wal")
        .collect();
    names.sort();
    names
}

/// Spoils the library's second half, as a failing drive does: its first pages still read.
fn spoil(songs: &Path) {
    let mut bytes = fs::read(songs).unwrap();
    let half = bytes.len() / 2;
    bytes[half..].fill(0xA5);
    fs::write(songs, bytes).unwrap();
}

fn made(what: Option<BackedUp>) -> bool {
    matches!(what, Some(BackedUp::Made { .. }))
}

#[test]
fn the_backup_copy_is_made_once_a_day_and_an_unchanged_library_once_a_week() {
    let (dir, songs) = data("daily", 40);
    let backup = songs_backup::backup_of(&songs);
    rate(&songs, 3);
    assert!(made(songs_backup::back_up(&songs)));
    assert_eq!(names(&dir), ["songs.db", "songs.db.backup"]);
    assert_eq!(stars(&backup), 3);
    // Changed since, but it was copied today.
    rate(&songs, 5);
    assert_eq!(songs_backup::back_up(&songs), None);
    // A day later it's copied again, in place of the one before.
    age(&backup, 1);
    assert!(made(songs_backup::back_up(&songs)));
    assert_eq!(stars(&backup), 5);
    // Nothing changed since: again only after a week.
    age(&backup, 2);
    assert_eq!(songs_backup::back_up(&songs), None);
    age(&backup, 6);
    assert!(made(songs_backup::back_up(&songs)));
    // A copy that isn't one (cut short) is made again at once.
    fs::write(&backup, b"SQLite").unwrap();
    assert!(made(songs_backup::back_up(&songs)));
    assert_eq!(names(&dir), ["songs.db", "songs.db.backup"]);
    // library.db, or nothing at all, gets none.
    assert_eq!(songs_backup::back_up(&dir.join("library.db")), None);
    assert_eq!(songs_backup::back_up(&dir.join("none.db")), None);
    assert_eq!(songs_db::at_start(&dir, "test").state, State::Own);
}

#[test]
fn a_damaged_library_is_put_back_as_the_app_starts_and_the_damaged_one_kept() {
    let (dir, songs) = data("damaged", 40);
    rate(&songs, 4);
    assert!(made(songs_backup::back_up(&songs)));
    // Not a database at all, then an empty file, then the app's own without a table it always has.
    let wrecks: [&dyn Fn(); 3] =
        [&|| fs::write(&songs, vec![b'x'; 9000]).unwrap(), &|| fs::write(&songs, b"").unwrap(), &|| {
            Connection::open(&songs).unwrap().execute_batch("DROP TABLE songs_info;").unwrap();
        }];
    for (i, wreck) in wrecks.iter().enumerate() {
        wreck();
        let wrecked = fs::read(&songs).unwrap();
        let start = songs_db::at_start(&dir, "test");
        let aside_name = if i == 0 { "songs.db.damaged".to_owned() } else { format!("songs.db.damaged-{}", i + 1) };
        assert!(
            matches!(&start.state, State::PutBack { aside: Some(aside), .. } if *aside == aside_name),
            "{i}: {start:?}"
        );
        assert_eq!(start.library, songs);
        assert!(start.is_songs_db() && !start.make_wanted() && !start.none_yet());
        let notice = start.notice().unwrap();
        assert!(notice.contains(&aside_name) && notice.contains("as they were on "), "{notice}");
        assert_eq!(fs::read(dir.join(&aside_name)).unwrap(), wrecked, "kept just as it was");
        assert_eq!(stars(&songs), 4);
        assert_eq!(Library::open_read_only(&songs).unwrap().saves().unwrap().len(), 40);
        // From then on it's the app's own as before, and the copy is still there.
        assert_eq!(songs_db::at_start(&dir, "test").state, State::Own);
        assert!(songs_backup::backup_of(&songs).is_file());
    }
    // With as many put aside as are kept, nothing more is put back, and nothing is touched.
    for n in 4..=MOST_PUT_ASIDE {
        fs::write(dir.join(format!("songs.db.damaged-{n}")), b"an older one").unwrap();
    }
    fs::write(&songs, vec![b'x'; 9000]).unwrap();
    let before = names(&dir);
    let start = songs_db::at_start(&dir, "test");
    assert!(matches!(&start.state, State::NotPutBack { not, .. } if not.contains("move them")), "{start:?}");
    assert!(start.is_songs_db() && start.notice().is_some_and(|n| n.contains("Nothing was changed")), "{start:?}");
    assert_eq!((names(&dir), fs::read(&songs).unwrap()), (before, vec![b'x'; 9000]));
}

#[test]
fn a_library_found_damaged_while_the_app_is_open_is_put_back_at_the_next_start() {
    let (dir, songs) = data("while-open", 200);
    rate(&songs, 2);
    assert!(made(songs_backup::back_up(&songs)));
    let backup = songs_backup::backup_of(&songs);
    let note = dir.join(songs_backup::MEND_NOTE);
    // Noted for nothing (a drive that dropped out for a moment): looked at, found whole, and left.
    assert!(songs_backup::ask_to_mend(&songs, "it couldn't be read").is_some());
    assert!(note.is_file());
    assert_eq!(songs_db::at_start(&dir, "test").state, State::Own);
    assert!(!note.exists());
    spoil(&songs);
    age(&backup, 1);
    let copy = fs::read(&backup).unwrap();
    // Its first pages read, so the start doesn't see it; the page and the daily copy do.
    assert_eq!(songs_db::at_start(&dir, "test").state, State::Own);
    let read = Library::open_read_only(&songs).and_then(|l| l.saves()).unwrap_err();
    assert!(read.is_damaged(), "{read}");
    assert!(matches!(songs_backup::back_up(&songs), Some(BackedUp::Damaged(_))));
    assert_eq!(fs::read(&backup).unwrap(), copy, "a good copy is never replaced from a damaged library");
    assert!(songs_backup::ask_to_mend(&songs, "malformed").is_some());
    let start = songs_db::at_start(&dir, "test");
    assert!(matches!(&start.state, State::PutBack { why, .. } if why.starts_with("it was damaged")), "{start:?}");
    assert!(!note.exists());
    assert_eq!(stars(&songs), 2);
    assert_eq!(songs_db::at_start(&dir, "test").state, State::Own);
}

#[test]
fn a_library_that_has_gone_is_put_back_and_never_a_new_or_an_old_one_made_instead() {
    let (dir, songs) = data("gone", 40);
    rate(&songs, 4);
    assert!(made(songs_backup::back_up(&songs)));
    fs::remove_file(&songs).unwrap();
    // No new, empty one while there's a copy.
    assert!(songs_db::start_new(&dir, &[]).is_err());
    assert!(!songs.exists());
    // SQLite's log of the one that went is never played onto the one put back.
    fs::write(dir.join("songs.db-wal"), b"the old one's log").unwrap();
    // The C# app's library is from long before.
    fs::write(dir.join("library.db"), b"old").unwrap();
    let start = songs_db::at_start(&dir, "test");
    assert!(matches!(&start.state, State::PutBack { why, .. } if why.contains("wasn't there")), "{start:?}");
    assert_eq!(stars(&songs), 4);
    assert_eq!(fs::read(dir.join("songs.db.damaged-wal")).unwrap(), b"the old one's log");
    fs::remove_file(dir.join("songs.db.damaged-wal")).unwrap();
    assert_eq!(names(&dir), ["library.db", "songs.db", "songs.db.backup"]);
}

#[test]
fn with_the_copy_damaged_too_everything_is_left_as_it_is() {
    let (dir, songs) = data("both", 200);
    assert!(made(songs_backup::back_up(&songs)));
    spoil(&songs_backup::backup_of(&songs));
    fs::write(&songs, vec![b'x'; 9000]).unwrap();
    let start = songs_db::at_start(&dir, "test");
    assert!(matches!(&start.state, State::NotPutBack { .. }), "{start:?}");
    assert_eq!(fs::read(&songs).unwrap(), vec![b'x'; 9000]);
    assert_eq!(names(&dir), ["songs.db", "songs.db.backup"]);
}

/// Another program holding the library isn't damage: it's never put back over then, and is the app's own as before
/// once it's let go.
#[test]
fn a_library_held_by_another_program_is_never_put_back_over() {
    let (dir, songs) = data("held", 40);
    assert!(made(songs_backup::back_up(&songs)));
    rate(&songs, 5);
    songs_backup::ask_to_mend(&songs, "malformed").unwrap();
    let holder = Connection::open(&songs).unwrap();
    holder
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; UPDATE projects SET rating = rating;")
        .unwrap();
    let start = songs_db::at_start(&dir, "test");
    assert!(matches!(&start.state, State::Only { .. }), "{start:?}");
    holder.execute_batch("ROLLBACK;").unwrap();
    drop(holder);
    assert_eq!(songs_db::at_start(&dir, "test").state, State::Own);
    assert_eq!(stars(&songs), 5);
}
