//! The app's own files, on a folder made in the test build's own fixtures folder.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use mo_space::app_files::{
    DAMAGED_SONG_LIBRARY, OLD_DATABASES, SONG_LIBRARY_BACKUP, databases, measure, old_databases, song_library_copies,
};

#[test]
fn databases_count_with_their_journals_and_the_rest_by_top_folder() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-space-app-files");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("logs")).unwrap();
    fs::create_dir_all(dir.join("models/clap")).unwrap();
    fs::write(dir.join("library.db"), [0; 100]).unwrap();
    fs::write(dir.join("library.db-wal"), [0; 20]).unwrap();
    fs::write(dir.join("sounds.db"), [0; 50]).unwrap();
    fs::write(dir.join("logs/today.txt"), [0; 5]).unwrap();
    fs::write(dir.join("models/clap/model.onnx"), [0; 300]).unwrap();
    fs::write(dir.join("template.bwproject"), [0; 7]).unwrap();
    let dbs = databases(dir.join("library.db"), dir.join("sounds.db"), dir.join("midi.db"));
    let stop = AtomicBool::new(false);
    let parts: Vec<(&str, u64)> = measure(&dir, &dbs, &stop).unwrap().iter().map(|p| (p.name, p.bytes)).collect();
    assert_eq!(
        parts,
        [("Search models", 300), ("Your library", 120), ("Sound Lab", 50), ("Everything else", 7), ("Logs", 5)]
    );

    // The app's folder can't be read: the databases still count.
    let elsewhere = measure(&dir.join("not there"), &dbs, &stop).unwrap();
    assert_eq!(elsewhere.iter().map(|p| p.bytes).sum::<u64>(), 170);
}

#[test]
fn the_old_apps_databases_count_on_their_own_once_the_app_reads_its_own() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-space-app-files-old");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("songs.db"), [0; 40]).unwrap();
    fs::write(dir.join("library.db"), [0; 100]).unwrap();
    fs::write(dir.join("library.db-wal"), [0; 20]).unwrap();
    // Its own sound library isn't made yet: the old one is still the one read.
    fs::write(dir.join("sounds.db"), [0; 50]).unwrap();
    fs::write(dir.join("midi.db"), [0; 30]).unwrap();
    fs::write(dir.join("midi-index.db"), [0; 8]).unwrap();
    let mut dbs = databases(dir.join("songs.db"), dir.join("sounds.db"), dir.join("midi-index.db"));
    dbs.extend(old_databases(&dir));
    let stop = AtomicBool::new(false);
    let parts: Vec<(&str, u64)> = measure(&dir, &dbs, &stop).unwrap().iter().map(|p| (p.name, p.bytes)).collect();
    assert_eq!(parts, [(OLD_DATABASES, 150), ("Sound Lab", 50), ("Your library", 40), ("MIDI parts", 8)]);
}

#[test]
fn the_song_librarys_backup_and_damaged_ones_are_parts_of_their_own() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-space-app-files-songs");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("songs.db"), [0; 40]).unwrap();
    // A copy being made counts with the library.
    fs::write(dir.join("songs.db.new-12"), [0; 5]).unwrap();
    fs::write(dir.join("songs.db.backup"), [0; 38]).unwrap();
    fs::write(dir.join("songs.db.damaged"), [0; 20]).unwrap();
    fs::write(dir.join("songs.db.damaged-2"), [0; 10]).unwrap();
    let mut dbs = databases(dir.join("songs.db"), dir.join("sounds.db"), dir.join("midi-index.db"));
    dbs.extend(song_library_copies(
        dir.join("songs.db.backup"),
        [dir.join("songs.db.damaged"), dir.join("songs.db.damaged-2")],
    ));
    let stop = AtomicBool::new(false);
    let parts: Vec<(&str, u64)> = measure(&dir, &dbs, &stop).unwrap().iter().map(|p| (p.name, p.bytes)).collect();
    assert_eq!(parts, [("Your library", 45), (SONG_LIBRARY_BACKUP, 38), (DAMAGED_SONG_LIBRARY, 30)]);
}
