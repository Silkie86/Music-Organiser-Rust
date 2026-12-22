//! Your part fixes in presets.db, made and changed in a folder of the test's own (never the real file).

// Test files may unwrap: a test that stops there has failed, which is what it should do.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::PathBuf;

use mo_presets::Role;
use mo_presets::fixes::{RoleFixes, sound_hash};

fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-presets-fixes").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn fixes_are_kept_changed_and_taken_away() {
    let path = folder("keep").join("MusicOrganiser").join("presets.db");
    let wobble = sound_hash(b"wobble settings");
    {
        let fixes = RoleFixes::open(&path).unwrap();
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            // The open database's own write-ahead files.
            .filter(|n| !n.ends_with("-wal") && !n.ends_with("-shm"))
            .collect();
        assert_eq!(left, ["presets.db"], "made, then put in place, nothing else left");
        assert!(fixes.all().unwrap().is_empty());
        fixes.set(&wobble, Role::Lead).unwrap();
        fixes.set(&wobble, Role::Bass).unwrap();
        assert!(fixes.set("", Role::Bass).is_err());
    }
    // Opened again: still there, once.
    let fixes = RoleFixes::open(&path).unwrap();
    assert_eq!(fixes.get(&wobble).unwrap(), Some(Role::Bass));
    assert_eq!(fixes.all().unwrap().len(), 1);
    fixes.clear(&wobble).unwrap();
    assert_eq!(fixes.get(&wobble).unwrap(), None);
}

/// The 22 Dec review's LISTS#3: a part set by hand for a sound on one of two Bitwig tracks of the same name was lost
/// when each track's notes became its own.
#[test]
fn a_part_you_set_goes_on_to_a_sounds_new_fingerprint_once() {
    let path = folder("go-on").join("presets.db");
    // Made by the app as it was: without the table that says which have had theirs.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("CREATE TABLE your_preset_roles (hash TEXT PRIMARY KEY NOT NULL, role TEXT NOT NULL)").unwrap();
    conn.execute("INSERT INTO your_preset_roles VALUES ('old', 'lead')", []).unwrap();
    drop(conn);
    let sound = |was: Option<&str>, hash: &str| {
        let blob = mo_formats::presets::PresetBlob::new("Serum - A", "Serum", ".fxb", vec![1]);
        let mut sounds = mo_presets::list::from_bitwig_parts(vec![(None, blob)], &[], &Default::default());
        let mut sound = sounds.remove(0);
        (sound.was, sound.hash) = (was.map(str::to_owned), hash.to_owned());
        sound
    };
    let go_on = |sounds: &[mo_presets::list::SongPreset]| {
        let mut took = mo_presets::fixes::go_on(&path, sounds).unwrap();
        took.sort_by(|a, b| a.0.cmp(&b.0));
        took
    };
    // The one you've set since keeps yours; one whose old fingerprint had no part gets none.
    RoleFixes::open(&path).unwrap().set("low", Role::Bass).unwrap();
    let sounds = [
        sound(Some("old"), "high"),
        sound(Some("old"), "low"),
        sound(Some("old"), "mid"),
        sound(Some("never set"), "pad"),
        sound(None, "keys"),
    ];
    assert_eq!(go_on(&sounds), [("high".to_owned(), Role::Lead), ("mid".to_owned(), Role::Lead)]);
    let fixes = RoleFixes::open(&path).unwrap();
    let get = |hash: &str| fixes.get(hash).unwrap();
    assert_eq!(
        ["old", "high", "low", "mid", "pad"].map(get),
        [Some(Role::Lead), Some(Role::Lead), Some(Role::Bass), Some(Role::Lead), None]
    );
    // Taken away or changed since: that stands, however often the save is read again.
    fixes.clear("high").unwrap();
    fixes.clear("low").unwrap();
    fixes.set("mid", Role::Pad).unwrap();
    assert_eq!(go_on(&sounds), []);
    assert_eq!(["high", "low", "mid"].map(get), [None, None, Some(Role::Pad)]);
    // Nothing to give: no database is even made.
    let none = folder("go-on-none").join("presets.db");
    assert_eq!(mo_presets::fixes::go_on(&none, &sounds[4..]).unwrap(), []);
    assert!(!none.exists());
}

#[test]
fn a_part_a_newer_app_wrote_is_left_alone() {
    let path = folder("newer").join("presets.db");
    let fixes = RoleFixes::open(&path).unwrap();
    fixes.set("aa", Role::Pad).unwrap();
    drop(fixes);
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute("INSERT INTO your_preset_roles (hash, role) VALUES ('bb', 'vocal chop')", []).unwrap();
    // Rows this app would never write: no fingerprint (it would match every preset file), and a part that isn't text.
    conn.execute("INSERT INTO your_preset_roles (hash, role) VALUES ('', 'bass')", []).unwrap();
    conn.execute("INSERT INTO your_preset_roles (hash, role) VALUES ('dd', x'00')", []).unwrap();
    drop(conn);
    let fixes = RoleFixes::open(&path).unwrap();
    fixes.set("ee", Role::Arp).unwrap();
    fixes.clear("ee").unwrap();
    assert_eq!(fixes.all().unwrap().into_iter().collect::<Vec<_>>(), [("aa".to_owned(), Role::Pad)]);
    assert_eq!(fixes.get("bb").unwrap(), None);
    assert_eq!(fixes.get("").unwrap(), None);
    assert_eq!(fixes.get("dd").unwrap(), None, "passed over, as all() does, not an error");
    drop(fixes);
    // Left alone: still there for the newer app.
    let conn = rusqlite::Connection::open(&path).unwrap();
    let kept: String =
        conn.query_row("SELECT role FROM your_preset_roles WHERE hash = 'bb'", [], |r| r.get(0)).unwrap();
    assert_eq!(kept, "vocal chop");
}

#[test]
fn a_file_that_isnt_a_database_is_never_replaced() {
    let path = folder("not-a-db").join("presets.db");
    let junk = vec![b'x'; 4096];
    std::fs::write(&path, &junk).unwrap();
    assert!(RoleFixes::open(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), junk, "your file is as it was");
}

#[test]
fn a_half_made_database_from_a_crash_is_removed_and_an_old_journal_not_replayed() {
    let dir = folder("crash");
    let path = dir.join("presets.db");
    let old = dir.join("presets.db.new-1");
    std::fs::write(&old, b"half made").unwrap();
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&old).unwrap().set_modified(hour_ago).unwrap();
    // Another copy of the app making it now. Its number, and those below, are bigger than any process's number can be
    // (4294967295 at most, on every system), so none is ever this test's own half-made file.
    let fresh = dir.join("presets.db.new-9999999902");
    std::fs::write(&fresh, b"another copy making it now").unwrap();
    std::fs::write(dir.join("presets.db-journal"), b"left by a deleted database").unwrap();
    // SQLite's own file beside a half-made one goes with it; a file only named like one, and a folder, never (rule 28).
    let old_wal = dir.join("presets.db.new-1-wal");
    let yours = dir.join("presets.db.new-12.bak");
    let folder = dir.join("presets.db.new-9999999903");
    std::fs::create_dir_all(&folder).unwrap();
    for file in [&old_wal, &yours] {
        std::fs::write(file, b"old").unwrap();
        std::fs::File::options().write(true).open(file).unwrap().set_modified(hour_ago).unwrap();
    }
    // A link of that name (to a file of yours elsewhere) isn't a half-made database either: it stays, and so does
    // what it leads to. (The folder and the link are made just now, so the minute's wait would keep them here anyway:
    // the test in src/fixes.rs looks at them an hour on.)
    #[cfg(unix)]
    let link = {
        let elsewhere = folder.join("Song.flp");
        std::fs::write(&elsewhere, b"yours").unwrap();
        let link = dir.join("presets.db.new-9999999904");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        link
    };
    RoleFixes::open(&path).unwrap().set("cc", Role::Drums).unwrap();
    assert!(!old.exists() && fresh.exists());
    assert!(!dir.join("presets.db-journal").exists());
    assert!(!old_wal.exists() && yours.exists() && folder.is_dir());
    #[cfg(unix)]
    assert!(std::fs::symlink_metadata(&link).is_ok() && folder.join("Song.flp").exists());
    assert_eq!(RoleFixes::open(&path).unwrap().get("cc").unwrap(), Some(Role::Drums));
}
