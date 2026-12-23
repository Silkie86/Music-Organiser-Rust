//! The app keeping what it reads in its own songs.db: saves read, read again, moved and gone missing, each batch all
//! or nothing, only ever in the app's own songs.db, and no save's row ever removed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use mo_library::song_fields::{self, Change, KeepCopy, Kept, SaveRow};
use mo_library::song_writes::{self, Batch, BitwigReread, Missing, Put};
use mo_library::songs::{ChoiceRows, Kind, Say};
use mo_library::songs_db::{self, State};
use mo_library::{Library, PluginKind, ProjectPlugin, ProjectSample, Save, SaveDetail, Todo};
use rusqlite::Connection;

/// A data folder holding a library.db with one save (id 1), and the songs.db made from it, the app's own.
fn library(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-song-writes").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Connection::open(dir.join("library.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE roots (path TEXT PRIMARY KEY);
             CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                 name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT,
                 status TEXT DEFAULT 'Idea', rating INTEGER DEFAULT 0, notes TEXT DEFAULT '', last_opened INTEGER);
             CREATE TABLE tags (project_id INTEGER REFERENCES projects(id) ON DELETE CASCADE, tag TEXT,
                 UNIQUE(project_id, tag));
             INSERT INTO projects (id, path, name, daw, folder, size, mtime, status, rating, notes, last_opened)
                 VALUES (1, 'C:\\Music\\Night\\Night_11.flp', 'Night_11', 'FL Studio', 'C:\\Music\\Night', 10, 100,
                     'Mixing', 4, 'louder kick', 1700000000);
             INSERT INTO tags VALUES (1, 'dark');",
        )
        .unwrap();
    let songs = dir.join(songs_db::FILE_NAME);
    songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
    assert_eq!(songs_db::at_start(&dir, "test").state, State::Switched);
    songs
}

/// A save as the reader gives it, with two plugins, three missing samples, its tracks and details.
fn read(id: i64, path: &str) -> SaveDetail {
    let (folder, name) = path.rsplit_once('\\').unwrap();
    let save = Save {
        id,
        path: path.to_owned(),
        name: name.trim_end_matches(".flp").to_owned(),
        daw: "FL Studio".into(),
        folder: folder.into(),
        size: 2_000,
        mtime: 1_700_000_500,
        tempo: Some(128.0),
        version: "24.1.1".into(),
        hardware: vec!["Digitakt".into()],
        tags: vec!["digitakt".into()],
        track_count: 2,
        ..Save::default()
    };
    SaveDetail {
        save,
        title: "Night".into(),
        plugins: vec![
            ProjectPlugin {
                name: "Serum".into(),
                vendor: "Xfer".into(),
                kind: PluginKind::Instrument,
                format: "VST3".into(),
                path: "C:\\VST3\\Serum.vst3".into(),
                installed: true,
            },
            ProjectPlugin {
                name: "Pro-Q 3".into(),
                vendor: "FabFilter".into(),
                kind: PluginKind::Effect,
                format: "VST3".into(),
                path: String::new(),
                installed: false,
            },
        ],
        // One with all its notes muted, one with none, one played: each kept as it is (the muted one isn't played).
        samples: vec![
            ProjectSample { path: "C:\\Samples\\hat.wav".into(), found: false, unplayed: false, muted: true },
            ProjectSample { path: "C:\\Samples\\kick \"1\".wav".into(), found: false, unplayed: true, muted: false },
            ProjectSample { path: "C:\\Samples\\snare.wav".into(), found: false, unplayed: false, muted: false },
        ],
        tracks: vec!["Lead".into(), "Drums".into()],
        details: vec![("Time signature".into(), "4/4".into()), ("Bars".into(), "64".into())],
        warnings: vec!["A plugin's state couldn't be read".into()],
        can_extract_midi: true,
        can_extract_presets: false,
    }
}

/// The save in `detail`, known to the library by the path `known_as` (`None`: never kept).
fn put(detail: SaveDetail, known_as: Option<&str>) -> Batch {
    Batch { put: vec![Put { detail, known_as: known_as.map(str::to_owned) }], ..Batch::default() }
}

/// The path the library made for these tests has its save 1 at.
const ONE: &str = "C:\\Music\\Night\\Night_11.flp";

#[test]
fn a_save_read_is_kept_and_reads_back_as_it_was_read() {
    let songs = library("new");
    let mut new = read(2, "C:\\Music\\Night\\Night_12.flp");
    new.save.status = "Mixing".into();
    let written = song_writes::write(&songs, &put(new.clone(), None)).unwrap();
    assert_eq!((written.put, written.ids.clone()), (1, Vec::new()));
    let lib = Library::open_read_only(&songs).unwrap();
    let back = lib.detail(2).unwrap().unwrap();
    assert_eq!(back.save.path, new.save.path);
    assert_eq!((back.save.size, back.save.mtime, back.save.tempo), (2_000, 1_700_000_500, Some(128.0)));
    assert_eq!((back.save.status.as_str(), back.save.hardware.clone()), ("Mixing", vec!["Digitakt".to_owned()]));
    assert_eq!((back.save.plugin_count, back.save.missing_plugins), (2, 1));
    assert_eq!((back.save.sample_count, back.save.missing_samples), (3, 3));
    assert_eq!(back.save.tags, vec!["digitakt".to_owned()]);
    assert_eq!((back.save.track_count, back.save.note_count), (2, -1));
    assert_eq!(back.title, "Night");
    assert_eq!(back.plugins, new.plugins);
    assert_eq!(back.samples, new.samples);
    // As the C# app keeps them: 1 has no notes, 2 has all its notes muted, 0 plays.
    let conn = Connection::open(&songs).unwrap();
    let mut st = conn.prepare("SELECT path, unplayed FROM samples WHERE project_id = 2 ORDER BY path").unwrap();
    let uses: Vec<(String, i64)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
    let uses: Vec<(&str, i64)> = uses.iter().map(|(p, u)| (p.rsplit('\\').next().unwrap(), *u)).collect();
    assert_eq!(uses, [("hat.wav", 2), ("kick \"1\".wav", 1), ("snare.wav", 0)]);
    assert_eq!(back.tracks, new.tracks);
    assert_eq!(back.details, new.details, "the details keep their order");
    assert_eq!(back.warnings, new.warnings);
    assert!(back.can_extract_midi && !back.can_extract_presets);
    assert_eq!(lib.saves().unwrap().len(), 2);
}

#[test]
fn a_save_read_again_is_the_same_row_with_what_you_gave_it_and_when_you_opened_it() {
    let songs = library("again");
    let mut again = read(1, "C:\\Music\\Night\\Night_11.flp");
    // As the watch hands it over: your fields kept from the save as it was.
    again.save.status = "Mixing".into();
    again.save.rating = 4;
    again.save.notes = "louder kick".into();
    again.save.tags = vec!["dark".into(), "digitakt".into()];
    again.plugins.truncate(1);
    song_writes::write(&songs, &put(again, Some(ONE))).unwrap();
    let lib = Library::open_read_only(&songs).unwrap();
    let saves = lib.saves().unwrap();
    assert_eq!(saves.len(), 1);
    let s = &saves[0];
    assert_eq!((s.id, s.rating, s.notes.as_str(), s.plugin_count, s.size), (1, 4, "louder kick", 1, 2_000));
    assert_eq!(s.tags, vec!["dark".to_owned(), "digitakt".to_owned()]);
    assert!(s.last_opened.is_some(), "when you last opened it isn't the file's to change");
}

#[test]
fn a_moved_save_keeps_its_row_and_a_file_the_library_has_keeps_its_id() {
    let songs = library("moved");
    // Moved to another folder: the same save, in its new place.
    let moved = read(1, "D:\\Music\\Night_11.flp");
    let written = song_writes::write(&songs, &put(moved, Some(ONE))).unwrap();
    assert!(written.ids.is_empty());
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.saves().unwrap()[0].path, "D:\\Music\\Night_11.flp");
    drop(lib);
    // Given a new id, but the library has its file already (in other capitals): it's that save.
    let known = read(9, "d:\\music\\NIGHT_11.flp");
    let written = song_writes::write(&songs, &put(known, None)).unwrap();
    assert_eq!(written.ids, vec![(9, 1)]);
    // Given an id another save has meanwhile (another copy of the app): the next free one.
    let other = read(1, "D:\\Music\\Day_1.flp");
    let written = song_writes::write(&songs, &put(other, None)).unwrap();
    assert_eq!(written.ids, vec![(1, 2)]);
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.saves().unwrap().len(), 2);
    drop(lib);
    // Moved, as another copy of the app knew it (by a path its row no longer has, as id 2 is another save's here):
    // kept as a save of its own, and the other save is left as it was.
    let stale = read(2, "E:\\Music\\Dusk_1.flp");
    let written = song_writes::write(&songs, &put(stale, Some("C:\\Music\\Dusk_1.flp"))).unwrap();
    assert_eq!(written.ids, vec![(2, 3)]);
    let lib = Library::open_read_only(&songs).unwrap();
    let paths: Vec<String> = lib.saves().unwrap().into_iter().map(|s| s.path).collect();
    assert!(paths.contains(&"D:\\Music\\Day_1.flp".to_owned()) && paths.len() == 3, "{paths:?}");
}

#[test]
fn a_gone_save_is_marked_missing_and_keeps_all_it_had() {
    let songs = library("gone");
    song_writes::write(&songs, &put(read(2, "C:\\Music\\Night\\Night_12.flp"), None)).unwrap();
    let missing = |id: i64, path: &str| Missing { id, path: path.to_owned() };
    // Only the row with both its id and its path: one that's another save's by now is left alone.
    let batch = Batch {
        missing: vec![missing(2, "c:\\music\\night\\NIGHT_12.flp"), missing(1, "C:\\Somewhere\\Else.flp")],
        ..Batch::default()
    };
    let written = song_writes::write(&songs, &batch).unwrap();
    assert_eq!(written.missing, 1);
    let lib = Library::open_read_only(&songs).unwrap();
    let saves = lib.saves().unwrap();
    assert_eq!(saves.len(), 2);
    let night_12 = saves.iter().find(|s| s.id == 2).unwrap();
    assert!(night_12.file_missing);
    assert_eq!((night_12.plugin_count, night_12.sample_count), (2, 3), "a missing save keeps what it had");
    assert!(!saves.iter().find(|s| s.id == 1).unwrap().file_missing);
}

#[test]
fn only_the_apps_own_songs_db_is_written_and_a_busy_one_is_left_as_it_was() {
    let songs = library("refused");
    let dir = songs.parent().unwrap();
    // library.db, and a songs.db not yet the app's own: never written.
    let why = song_writes::write(&dir.join("library.db"), &put(read(2, "C:\\a.flp"), None)).unwrap_err();
    assert!(why.to_string().contains("isn't the app's own"), "{why}");
    let not_own = dir.join("other").join(songs_db::FILE_NAME);
    std::fs::create_dir_all(not_own.parent().unwrap()).unwrap();
    songs_db::make(&dir.join("library.db"), &not_own, &mut |_| {}).unwrap();
    assert!(song_writes::write(&not_own, &put(read(2, "C:\\a.flp"), None)).is_err());
    assert_eq!(Library::open_read_only(&not_own).unwrap().saves().unwrap().len(), 1);
    // Another copy of the app writing meanwhile: busy, nothing changed, and it can be tried again.
    let holder = Connection::open(&songs).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let busy = song_writes::write(&songs, &put(read(2, "C:\\a.flp"), None)).unwrap_err();
    assert!(busy.is_busy(), "{busy}");
    holder.execute_batch("ROLLBACK;").unwrap();
    drop(holder);
    assert_eq!(Library::open_read_only(&songs).unwrap().saves().unwrap().len(), 1);
    song_writes::write(&songs, &put(read(2, "C:\\a.flp"), None)).unwrap();
    assert_eq!(Library::open_read_only(&songs).unwrap().saves().unwrap().len(), 2);
}

/// A save the app read again though its file hadn't changed (one marked missing that came back, say) is read again
/// too when its samples aren't as the C# app kept them: fewer muted, or some where the C# app couldn't read it (review
/// findings G-1, X1-4). Not one the app couldn't read itself: it would be tried at every start.
#[test]
fn saves_read_again_unchanged_are_mended_by_their_samples() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-song-writes").join("mend-samples");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let library_db = dir.join("library.db");
    // The C# app's layout: the details, then what it found wrong (only what comes before the details is read).
    Connection::open(&library_db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE roots (path TEXT PRIMARY KEY);
             CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                 name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT,
                 error TEXT, file_missing INTEGER DEFAULT 0);
             CREATE TABLE samples (project_id INTEGER, path TEXT, found INTEGER, unplayed INTEGER);
             INSERT INTO projects (id, path, name, daw, folder, size, mtime, error) VALUES
                 (1, 'C:\\M\\Lost.flp', 'Lost', 'FL Studio', 'C:\\M', 10, 100, NULL),
                 (2, 'C:\\M\\Kept.flp', 'Kept', 'FL Studio', 'C:\\M', 10, 100, NULL),
                 (3, 'C:\\M\\Unread.flp', 'Unread', 'FL Studio', 'C:\\M', 10, 100, 'an FL 25 event'),
                 (4, 'C:\\M\\Broken.flp', 'Broken', 'FL Studio', 'C:\\M', 10, 100, NULL);
             INSERT INTO samples VALUES (1, 'C:\\s\\a.wav', 1, 2), (1, 'C:\\s\\b.wav', 1, 0),
                 (2, 'C:\\s\\a.wav', 1, 2), (4, 'C:\\s\\a.wav', 1, 2);",
        )
        .unwrap();
    let songs = dir.join(songs_db::FILE_NAME);
    songs_db::make(&library_db, &songs, &mut |_| {}).unwrap();
    assert_eq!(songs_db::at_start(&dir, "test").state, State::Switched);
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(Vec::new()));
    // Read again unchanged: Lost by an earlier build (its muted mark lost), Kept by this one, Unread for the first
    // time (the C# app couldn't), and Broken couldn't be read (kept with what it had).
    Connection::open(&songs)
        .unwrap()
        .execute_batch(
            "UPDATE samples SET unplayed = 0 WHERE project_id = 1;
             UPDATE projects SET error = NULL WHERE id = 3;
             INSERT INTO samples (project_id, path, found, unplayed) VALUES (3, 'C:\\s\\c.wav', 1, 0);
             UPDATE projects SET error = 'damaged' WHERE id = 4;
             DELETE FROM samples WHERE project_id = 4;",
        )
        .unwrap();
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![1, 3]));
    // An older C# app that kept no muted marks: only how many samples each has.
    Connection::open(&library_db).unwrap().execute_batch("ALTER TABLE samples DROP COLUMN unplayed;").unwrap();
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![3]));
}

#[test]
fn the_fl_studio_saves_the_app_kept_are_read_again_once_for_their_muted_samples() {
    let songs = library("mend");
    let dir = songs.parent().unwrap();
    // Only the app's own songs.db has any to mend: not library.db, nor a songs.db that isn't its own yet.
    assert_eq!(song_writes::to_mend(&dir.join("library.db")).unwrap(), None);
    let not_own = dir.join("other").join(songs_db::FILE_NAME);
    std::fs::create_dir_all(not_own.parent().unwrap()).unwrap();
    songs_db::make(&dir.join("library.db"), &not_own, &mut |_| {}).unwrap();
    assert_eq!(song_writes::to_mend(&not_own).unwrap(), None);
    // Just made from library.db: none of its rows the app's.
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(Vec::new()));
    // Read again (changed since), changed lately, two months ago, a Bitwig save, and one gone.
    let now = chrono::Local::now().timestamp();
    let day = 24 * 60 * 60;
    let mut again = read(1, "C:\\Music\\Night\\Night_11.flp");
    again.save.mtime = now - 90 * day;
    let mut lately = read(2, "C:\\Music\\Night\\Night_12.flp");
    lately.save.mtime = now - 20 * day;
    let mut long_ago = read(3, "C:\\Music\\Night\\Night_10.flp");
    long_ago.save.mtime = now - 60 * day;
    let mut bitwig = read(4, "C:\\Music\\Night\\Night.bwproject");
    bitwig.save.daw = "Bitwig Studio".into();
    bitwig.save.mtime = now - day;
    let mut gone = read(5, "C:\\Music\\Night\\Night_13.flp");
    gone.save.mtime = now - day;
    gone.save.file_missing = true;
    let put = [(again, Some(ONE)), (lately, None), (long_ago, None), (bitwig, None), (gone, None)]
        .into_iter()
        .map(|(detail, known_as)| Put { detail, known_as: known_as.map(str::to_owned) })
        .collect();
    song_writes::write(&songs, &Batch { put, ..Batch::default() }).unwrap();
    // The FL Studio ones that aren't in library.db as they are, whenever they changed; and every Bitwig save, once,
    // for the samples it finds outside its folder (FS-5, ZC#0).
    let mut ids = song_writes::to_mend(&songs).unwrap().unwrap();
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3, 4]);
    assert_eq!(song_writes::bitwig_reread(&songs), BitwigReread::Waiting);
    // With library.db gone: a guess, those changed since a month before the library became the app's own.
    std::fs::rename(dir.join("library.db"), dir.join("library.db.away")).unwrap();
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![2, 4]));
    // Read again but for two that couldn't be: noted with them, and only those still FL Studio saves there are
    // given after that (one since gone missing, one no longer in the library); the Bitwig one was read.
    assert!(!song_writes::mend_noted(&songs), "library.db is still wanted for the mend");
    let noted = song_writes::write(&songs, &Batch { mended: true, owed: vec![2, 5, 99], ..Batch::default() }).unwrap();
    assert!(noted.mended);
    assert!(song_writes::mend_noted(&songs), "from here on library.db isn't looked at");
    assert!(!song_writes::mend_noted(&dir.join("no-songs.db")));
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![2]));
    assert_eq!(song_writes::bitwig_reread(&songs), BitwigReread::Done);
    // A Bitwig save owed keeps Free the space from what it may use till it's read.
    song_writes::write(&songs, &Batch { mended: true, owed: vec![4], ..Batch::default() }).unwrap();
    let owed = |of: BitwigReread| match of {
        BitwigReread::Owed(saves) => saves.into_iter().map(|s| s.path).collect(),
        other => vec![format!("{other:?}")],
    };
    assert_eq!(owed(song_writes::bitwig_reread(&songs)), ["C:\\Music\\Night\\Night.bwproject"]);
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![4]));
    // Once they're read again, a batch notes it (on its own too): none after that.
    let noted = song_writes::write(&songs, &Batch { mended: true, ..Batch::default() }).unwrap();
    assert!(noted.mended);
    assert_eq!(song_writes::to_mend(&songs).unwrap(), None);
    assert_eq!(song_writes::bitwig_reread(&songs), BitwigReread::Done);
    // One read again in the batch that noted the rest that the library then wouldn't take: owed after all, once.
    song_writes::owe(&songs, &[4, 2, 4]).unwrap();
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![2, 4]));
    assert_eq!(owed(song_writes::bitwig_reread(&songs)), ["C:\\Music\\Night\\Night.bwproject"]);
    song_writes::write(&songs, &Batch { mended: true, ..Batch::default() }).unwrap();
    // Not the app's own library: never read again here.
    assert_eq!(song_writes::bitwig_reread(&not_own), BitwigReread::NotOwn);
}

/// ZC#0 of the whole-app review of Dec 2026: a library whose Bitwig saves were read again for their multisamples (FS-5)
/// is read again once more for single samples, and Free the space waits for it. Its FL Studio saves aren't.
#[test]
fn bitwig_saves_read_again_for_their_multisamples_are_read_again_once_more_for_their_samples() {
    let songs = library("mend-bitwig-samples");
    let mut bitwig = read(4, "C:\\Music\\Night\\Night.bwproject");
    bitwig.save.daw = "Bitwig Studio".into();
    let mut away = read(5, "E:\\Music\\Away\\Away.bwproject");
    away.save.daw = "Bitwig Studio".into();
    away.samples = ["E:\\Music\\Away\\samples\\Snare-2.wav", "F:\\Packs\\Hat.wav"]
        .map(|path| ProjectSample { path: path.into(), found: true, unplayed: false, muted: false })
        .into();
    let put = [bitwig, away].map(|detail| Put { detail, known_as: None }).into();
    song_writes::write(&songs, &Batch { put, mended: true, ..Batch::default() }).unwrap();
    assert_eq!(song_writes::bitwig_reread(&songs), BitwigReread::Done);
    // As a build from before this one left it: the note under its older name.
    Connection::open(&songs)
        .unwrap()
        .execute(
            "UPDATE songs_info SET key = 'bitwig_outside_multisamples_mended' WHERE key = 'bitwig_outside_samples_mended'",
            [],
        )
        .unwrap();
    assert!(song_writes::mend_noted(&songs));
    assert_eq!(song_writes::bitwig_reread(&songs), BitwigReread::Waiting);
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![4, 5]));
    // Read again but for one on a drive that's away: until it's read, that one keeps Free the space from what it may use
    // with the library not saying so (FLBW#0): any multisample, and a sample by a name of its own files, now or before.
    song_writes::write(&songs, &Batch { mended: true, owed: vec![5], ..Batch::default() }).unwrap();
    let owed = || {
        let BitwigReread::Owed(owed) = song_writes::bitwig_reread(&songs) else { panic!("one owed") };
        assert_eq!(owed.len(), 1);
        owed.into_iter().next().unwrap()
    };
    let away = owed();
    assert_eq!(away.path, "E:\\Music\\Away\\Away.bwproject");
    for (copy, may) in [
        ("K:\\Song\\samples\\snare-2.wav", true),
        ("K:/Song/samples/Snare.wav", true),
        ("K:\\Song\\multi-samples\\Keys.multisample", true),
        ("K:\\Song\\samples\\Snare-3.wav", false),
        ("K:\\Song\\samples\\Kick.wav", false),
    ] {
        assert_eq!(away.may_use(copy), may, "{copy}");
    }
    // One whose last read failed: the library has no samples of it, so it may use any.
    let set = |error: Option<&str>| {
        let conn = Connection::open(&songs).unwrap();
        conn.execute("UPDATE projects SET error = ?1 WHERE id = 5", [error]).unwrap();
    };
    set(Some("denied"));
    assert!(owed().may_use("K:\\Song\\samples\\Kick.wav"));
    set(None);
    assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![5]));
    song_writes::write(&songs, &Batch { mended: true, ..Batch::default() }).unwrap();
    assert_eq!(song_writes::bitwig_reread(&songs), BitwigReread::Done);
    assert_eq!(song_writes::to_mend(&songs).unwrap(), None);
}

/// The path the tests' second save is at.
const TWO: &str = "C:\\Music\\Night\\Night_12.flp";

/// Saves as [`song_fields::set`] is told of them: by id and the path the library keeps each under.
fn rows(saves: &[(i64, &str)]) -> Vec<SaveRow> {
    saves.iter().map(|(id, path)| SaveRow { id: *id, path: (*path).to_owned() }).collect()
}

/// What you gave the save `id`, as the library at `songs` reads it: status, stars, heart and tags (in order).
fn yours(songs: &std::path::Path, id: i64) -> (String, i32, bool, Vec<String>) {
    let lib = Library::open_read_only(songs).unwrap();
    let s = lib.saves().unwrap().into_iter().find(|s| s.id == id).unwrap();
    let mut tags = s.tags;
    tags.sort();
    (s.status, s.rating, s.favourite, tags)
}

#[test]
fn what_you_give_a_song_is_kept_for_every_save_of_it_and_reads_back() {
    let songs = library("fields");
    song_writes::write(&songs, &put(read(2, TWO), None)).unwrap();
    let both = rows(&[(1, ONE), (2, TWO)]);
    let set = |change: Change| song_fields::set(&songs, &both, &change).unwrap();
    assert_eq!(set(Change::Status("Finished".into())), Kept { saves: vec![1, 2], unknown: vec![] });
    set(Change::Rating(5));
    set(Change::Favourite(true));
    // A tag is kept trimmed, in small letters, once.
    set(Change::AddTag("  Techno ".into()));
    set(Change::AddTag("techno".into()));
    let tags = |list: &[&str]| list.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
    assert_eq!(yours(&songs, 1), ("Finished".into(), 5, true, tags(&["dark", "techno"])));
    assert_eq!(yours(&songs, 2), ("Finished".into(), 5, true, tags(&["digitakt", "techno"])));
    // Taken off whatever its letter case, also where an older library spelt it otherwise; one that isn't on is fine.
    Connection::open(&songs).unwrap().execute("UPDATE tags SET tag = 'Dark' WHERE tag = 'dark'", []).unwrap();
    set(Change::AddTag("dark".into()));
    assert_eq!(yours(&songs, 1).3, tags(&["Dark", "techno"]), "the same tag in other letters isn't put on twice");
    set(Change::RemoveTag("DARK".into()));
    set(Change::Favourite(false));
    set(Change::Rating(0));
    assert_eq!(yours(&songs, 1), ("Finished".into(), 0, false, tags(&["techno"])));
    assert_eq!(yours(&songs, 2), ("Finished".into(), 0, false, tags(&["digitakt", "techno"])));
    // A save the library doesn't have is said so, one asked twice counts once, and the rest is kept. An id the
    // library has under another path is another save's: it's left alone. Paths are the same in any letter case.
    let asked = rows(&[(2, "c:\\music\\night\\NIGHT_12.flp"), (77, "C:\\x.flp"), (2, TWO), (1, "C:\\other.flp")]);
    let kept = song_fields::set(&songs, &asked, &Change::Rating(3)).unwrap();
    assert_eq!(kept, Kept { saves: vec![2], unknown: vec![77, 1] });
    assert_eq!((yours(&songs, 1).1, yours(&songs, 2).1), (0, 3));
    // Your key and notes, as you write them (a key without the spaces around it); empty takes them off.
    set(Change::Key(" F# minor ".into()));
    set(Change::Notes("louder kick\nthen bounce".into()));
    let lib = Library::open_read_only(&songs).unwrap();
    for s in lib.saves().unwrap() {
        assert_eq!((s.musical_key.as_str(), s.notes.as_str()), ("F# minor", "louder kick\nthen bounce"));
    }
    drop(lib);
    set(Change::Key(String::new()));
    assert_eq!(Library::open_read_only(&songs).unwrap().saves().unwrap()[0].musical_key, "");
    // A tag an older library holds that couldn't be put on now (too long, spaces around it) can still be taken off.
    let long = "x".repeat(70);
    let c = Connection::open(&songs).unwrap();
    c.execute("INSERT INTO tags VALUES (1, ?1), (1, ' Loose ')", [&long]).unwrap();
    drop(c);
    set(Change::RemoveTag(long));
    set(Change::RemoveTag("loose".into()));
    assert_eq!(yours(&songs, 1).3, tags(&["techno"]));
    // Nothing else of the save is touched: its plugins, samples, details and when it was opened.
    let lib = Library::open_read_only(&songs).unwrap();
    let two = lib.detail(2).unwrap().unwrap();
    assert_eq!((two.plugins.len(), two.samples.len(), two.tracks.len()), (2, 3, 2));
    assert!(lib.saves().unwrap().iter().find(|s| s.id == 1).unwrap().last_opened.is_some());
}

#[test]
fn several_changes_are_kept_together_or_not_at_all() {
    let songs = library("fields-together");
    song_writes::write(&songs, &put(read(2, TWO), None)).unwrap();
    let both = rows(&[(1, ONE), (2, TWO)]);
    let tags = |list: &[&str]| list.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
    // The tags a song shows, from one of its saves, given to every save with a new one, in one go (review SG-1).
    let shown_and_new = [Change::AddTag("Dark".into()), Change::AddTag("live".into())];
    let kept = song_fields::set_all(&songs, &both, &shown_and_new).unwrap();
    assert_eq!(kept, Kept { saves: vec![1, 2], unknown: vec![] });
    assert_eq!(yours(&songs, 1).3, tags(&["dark", "live"]));
    assert_eq!(yours(&songs, 2).3, tags(&["dark", "digitakt", "live"]));
    // One of them that can't be kept: none of them is.
    let refused = [Change::AddTag("vocal".into()), Change::Rating(9)];
    assert!(song_fields::set_all(&songs, &both, &refused).is_err());
    assert_eq!((yours(&songs, 2).1, yours(&songs, 2).3), (0, tags(&["dark", "digitakt", "live"])));
    // Made in order: a tag put on and then taken off is off.
    let undone = [Change::AddTag("vocal".into()), Change::RemoveTag("Vocal".into())];
    song_fields::set_all(&songs, &both, &undone).unwrap();
    assert_eq!(yours(&songs, 1).3, tags(&["dark", "live"]));
}

/// Review SS-1: the copy a song is shown from, of the same file in several places, noted with a change given to it;
/// noting another copy of the file takes the first one's note off; and the note moves with its save.
#[test]
fn the_copy_a_song_is_shown_from_is_noted_with_a_change_and_moves_with_its_save() {
    let songs = library("kept");
    song_writes::write(&songs, &put(read(2, TWO), None)).unwrap();
    let both = rows(&[(1, ONE), (2, TWO)]);
    let noted = || -> Vec<String> {
        let c = Connection::open(&songs).unwrap();
        let mut st = c.prepare("SELECT a FROM song_choices WHERE kind = 'kept' ORDER BY a").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let keep = |shown: &str, copy: &str| [KeepCopy { shown: shown.to_owned(), copies: vec![copy.to_owned()] }];
    let mixing = [Change::Status("Mixing".into())];
    song_fields::set_all_keeping(&songs, &both, &mixing, &keep(ONE, TWO)).unwrap();
    assert_eq!(noted(), [ONE.to_lowercase()]);
    assert_eq!(yours(&songs, 2).0, "Mixing", "the change is kept with it");
    // Noted the other way round: only the new one stays noted.
    song_fields::set_all_keeping(&songs, &both, &[Change::Rating(2)], &keep(TWO, ONE)).unwrap();
    assert_eq!(noted(), [TWO.to_lowercase()]);
    // Moved to another folder, as the folder watch keeps it: the note goes with it.
    let moved = "D:\\Music\\Night_12.flp";
    song_writes::write(&songs, &put(read(2, moved), Some(TWO))).unwrap();
    assert_eq!(noted(), [moved.to_lowercase()]);
    // Read again where it is: nothing moves.
    song_writes::write(&songs, &put(read(2, moved), Some(moved))).unwrap();
    assert_eq!(noted(), [moved.to_lowercase()]);
    // A save the library didn't have yet when it moved: its note goes with the batch.
    let again = "E:\\Music\\Night_12.flp";
    let notes = Batch { moved_notes: vec![(moved.to_owned(), again.to_owned())], ..Batch::default() };
    assert!(!notes.is_empty());
    song_writes::write(&songs, &notes).unwrap();
    assert_eq!(noted(), [again.to_lowercase()]);
    // A library without song_choices keeps the change alone, and no table is made for the note.
    Connection::open(&songs).unwrap().execute_batch("DROP TABLE song_choices;").unwrap();
    song_fields::set_all_keeping(&songs, &both, &[Change::Rating(5)], &keep(ONE, TWO)).unwrap();
    assert_eq!(yours(&songs, 1).1, 5);
    let tables: i64 = Connection::open(&songs)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'song_choices'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tables, 0);
    song_writes::write(&songs, &put(read(2, TWO), Some(moved))).unwrap();
}

#[test]
fn a_save_read_again_cant_undo_what_you_gave_it() {
    let songs = library("fields-read-again");
    for change in [
        Change::Status("Released".into()),
        Change::Rating(2),
        Change::Favourite(true),
        Change::AddTag("techno".into()),
        Change::RemoveTag("dark".into()),
    ] {
        song_fields::set(&songs, &rows(&[(1, ONE)]), &change).unwrap();
    }
    // An older library spelt the hardware's tag its own way: it isn't put on again beside it.
    Connection::open(&songs).unwrap().execute("INSERT INTO tags VALUES (1, 'Digitakt')", []).unwrap();
    // The folder watch hands the save over as it knew it a moment before: the old status, stars and tags.
    let mut again = read(1, ONE);
    again.save.status = "Mixing".into();
    again.save.rating = 4;
    again.save.favourite = false;
    again.save.notes = "something else".into();
    again.save.tags = vec!["dark".into(), "digitakt".into()];
    song_writes::write(&songs, &put(again, Some(ONE))).unwrap();
    // Yours as you left them; the file's as read; the tag for its hardware put on, as ever.
    assert_eq!(yours(&songs, 1), ("Released".into(), 2, true, vec!["Digitakt".to_owned(), "techno".to_owned()]));
    let lib = Library::open_read_only(&songs).unwrap();
    let one = lib.saves().unwrap().into_iter().find(|s| s.id == 1).unwrap();
    assert_eq!((one.size, one.notes.as_str(), one.plugin_count), (2_000, "louder kick", 2));
}

#[test]
fn a_change_that_cant_be_kept_changes_nothing() {
    let songs = library("fields-refused");
    let dir = songs.parent().unwrap();
    let before = yours(&songs, 1);
    let one = rows(&[(1, ONE)]);
    for (change, why) in [
        (Change::Status("Done".into()), "isn't one of the app's statuses"),
        (Change::Status("finished".into()), "isn't one of the app's statuses"),
        (Change::Rating(6), "isn't between 0 and 5"),
        (Change::Rating(-1), "isn't between 0 and 5"),
        (Change::AddTag("   ".into()), "a tag needs a name"),
        (Change::AddTag("a\u{1f}b".into()), "can't be shown"),
        (Change::AddTag("x".repeat(65)), "64 characters at most"),
        (Change::RemoveTag(String::new()), "a tag needs a name"),
        (Change::Key("x".repeat(33)), "32 characters at most"),
        (Change::Key("A\tminor".into()), "can't be shown"),
        (Change::Notes("x".repeat(20_001)), "20000 characters at most"),
    ] {
        let refused = song_fields::set(&songs, &one, &change).unwrap_err().to_string();
        assert!(refused.contains(why), "{change:?}: {refused}");
        assert!(!change.apply(&mut Save::default()), "{change:?}");
    }
    assert_eq!(yours(&songs, 1), before);
    // library.db, and a songs.db not yet the app's own: never written.
    let why = song_fields::set(&dir.join("library.db"), &one, &Change::Rating(1)).unwrap_err().to_string();
    assert!(why.contains("isn't the app's own"), "{why}");
    let not_own = dir.join("other").join(songs_db::FILE_NAME);
    std::fs::create_dir_all(not_own.parent().unwrap()).unwrap();
    songs_db::make(&dir.join("library.db"), &not_own, &mut |_| {}).unwrap();
    assert!(song_fields::set(&not_own, &one, &Change::Rating(1)).is_err());
    assert_eq!(yours(&not_own, 1).1, 4);
    assert!(song_fields::set(&dir.join("none.db"), &one, &Change::Rating(1)).is_err());
    assert!(!dir.join("none.db").exists());
    // Another write holding the library: busy, nothing changed, and it can be tried again.
    let holder = Connection::open(&songs).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let busy = song_fields::set(&songs, &one, &Change::Rating(1)).unwrap_err();
    assert!(busy.is_busy(), "{busy}");
    holder.execute_batch("ROLLBACK;").unwrap();
    drop(holder);
    assert_eq!(yours(&songs, 1), before);
    song_fields::set(&songs, &one, &Change::Rating(1)).unwrap();
    assert_eq!(yours(&songs, 1).1, 1);
}

#[test]
fn the_same_change_made_to_a_save_in_memory_is_what_the_library_keeps() {
    let songs = library("fields-memory");
    let mut held = Library::open_read_only(&songs).unwrap().saves().unwrap().remove(0);
    for change in [
        Change::Status("Arranging".into()),
        Change::Rating(1),
        Change::Favourite(true),
        Change::AddTag(" Techno".into()),
        Change::RemoveTag("Dark".into()),
    ] {
        song_fields::set(&songs, &rows(&[(1, ONE)]), &change).unwrap();
        assert!(change.apply(&mut held), "{change:?}");
        assert!(!change.apply(&mut held), "{change:?}: the same change again changes nothing");
        held.tags.sort();
        assert_eq!(yours(&songs, 1), (held.status.clone(), held.rating, held.favourite, held.tags.clone()));
    }
    assert_eq!(held.tags, vec!["techno".to_owned()]);
}

#[test]
fn a_new_save_doesnt_take_on_tags_an_older_library_left_under_its_id() {
    let songs = library("leftover-tags");
    // Tags of a save the C# app removed, copied over with the rest: no save has id 2 yet.
    let c = Connection::open(&songs).unwrap();
    c.execute_batch("PRAGMA foreign_keys = OFF; INSERT INTO tags VALUES (2, 'someone elses');").unwrap();
    drop(c);
    song_writes::write(&songs, &put(read(2, TWO), None)).unwrap();
    assert_eq!(yours(&songs, 2).3, vec!["digitakt".to_owned()]);
}

/// The to-dos the library reads for the save `id`.
fn todos(songs: &std::path::Path, id: i64) -> Vec<Todo> {
    Library::open_read_only(songs).unwrap().saves().unwrap().into_iter().find(|s| s.id == id).unwrap().todos
}

fn todo(text: &str, done: bool, added: i64) -> Todo {
    Todo { text: text.to_owned(), done, added }
}

#[test]
fn a_songs_to_dos_are_kept_for_every_save_in_their_order_and_a_new_save_starts_with_them() {
    let songs = library("todos");
    // A library made before to-dos reads none, and gets their table with its first write.
    let c = Connection::open(&songs).unwrap();
    c.execute_batch("DROP TABLE todos;").unwrap();
    drop(c);
    assert!(todos(&songs, 1).is_empty());
    song_writes::write(&songs, &put(read(2, TWO), None)).unwrap();
    let both = rows(&[(1, ONE), (2, TWO)]);
    let list = vec![todo("  Redo the bass ", false, 10), todo("Clap too loud", true, 20), todo("Vocal chop", false, 5)];
    song_fields::set(&songs, &both, &Change::Todos(list)).unwrap();
    let kept = vec![todo("Redo the bass", false, 10), todo("Clap too loud", true, 20), todo("Vocal chop", false, 5)];
    assert_eq!(todos(&songs, 1), kept, "trimmed, in your order, done kept");
    assert_eq!(todos(&songs, 2), kept);
    // The whole list goes each time: one taken off is gone from every save.
    song_fields::set(&songs, &both, &Change::Todos(kept[1..].to_vec())).unwrap();
    assert_eq!(todos(&songs, 2), kept[1..].to_vec());
    song_fields::set(&songs, &both, &Change::Todos(Vec::new())).unwrap();
    assert!(todos(&songs, 1).is_empty() && todos(&songs, 2).is_empty());
    // One without words, with a character that can't be shown, or too long can't be kept, and nothing changes.
    for bad in ["   ", "a\u{1f}b", &"x".repeat(201)] {
        assert!(song_fields::set(&songs, &both, &Change::Todos(vec![todo(bad, false, 1)])).is_err(), "{bad:?}");
    }
    // A list over the most (an older app's) is the song's already: it's kept, so it can still be ticked and made
    // shorter (review SZ-2); a to-do added to a song with the most is refused before it's given.
    let many: Vec<Todo> = (0..=song_fields::MOST_TODOS as i64).map(|n| todo("x", false, n)).collect();
    song_fields::set(&songs, &both, &Change::Todos(many.clone())).unwrap();
    assert_eq!(todos(&songs, 1).len(), song_fields::MOST_TODOS + 1);
    let full = &many[..song_fields::MOST_TODOS];
    let one_more = Change::AddTodo(todo("y", false, 999));
    assert!(one_more.has_room(full).is_err() && one_more.has_room(&many).is_err());
    assert!(one_more.has_room(&many[1..song_fields::MOST_TODOS]).is_ok());
    assert!(Change::AddTodo(todo("x", false, 3)).has_room(&many).is_ok(), "one that's there isn't added twice");
    assert!(Change::RemoveTodo { text: "x".into(), added: 3 }.has_room(&many).is_ok());
    // A new save kept with the song's to-dos (the list takes them over) has them; a save read again keeps its own.
    song_fields::set(&songs, &both, &Change::Todos(kept.clone())).unwrap();
    let mut three = read(3, "C:\\Music\\Night\\Night_13.flp");
    three.save.todos = vec![todo("from the song", false, 30)];
    song_writes::write(&songs, &put(three, None)).unwrap();
    assert_eq!(todos(&songs, 3), vec![todo("from the song", false, 30)]);
    let mut again = read(2, TWO);
    again.save.todos = Vec::new();
    song_writes::write(&songs, &put(again, None)).unwrap();
    assert_eq!(todos(&songs, 2), kept, "a read never sets your to-dos on a save the library has");
    // The same change made in memory is what the library keeps.
    let mut held = Save::default();
    assert!(Change::Todos(vec![todo(" a ", false, 1)]).apply(&mut held));
    assert_eq!(held.todos, vec![todo("a", false, 1)]);
    assert!(!Change::Todos(vec![todo("a", false, 1)]).apply(&mut held));
}

#[test]
fn a_to_do_is_added_ticked_and_taken_off_by_its_words_and_time_on_every_save() {
    let songs = library("todo-changes");
    song_writes::write(&songs, &put(read(2, TWO), None)).unwrap();
    let both = rows(&[(1, ONE), (2, TWO)]);
    let set = |change: Change| song_fields::set(&songs, &both, &change).unwrap();
    set(Change::AddTodo(todo(" Redo the bass ", false, 10)));
    set(Change::AddTodo(todo("Clap", false, 20)));
    set(Change::AddTodo(todo("Clap", false, 20)));
    let two = vec![todo("Redo the bass", false, 10), todo("Clap", false, 20)];
    assert_eq!(todos(&songs, 1), two, "trimmed, at the end, not twice");
    assert_eq!(todos(&songs, 2), two);
    set(Change::TickTodo { text: "Clap".into(), added: 20, done: true });
    assert_eq!(todos(&songs, 2)[1], todo("Clap", true, 20));
    set(Change::RemoveTodo { text: "Redo the bass".into(), added: 10 });
    set(Change::AddTodo(todo("Vocal chop", false, 30)));
    assert_eq!(todos(&songs, 1), vec![todo("Clap", true, 20), todo("Vocal chop", false, 30)], "still in order");
    // One that isn't there changes nothing, and one with no words can't be kept.
    set(Change::RemoveTodo { text: "Clap".into(), added: 99 });
    assert_eq!(todos(&songs, 1).len(), 2);
    assert!(song_fields::set(&songs, &both, &Change::AddTodo(todo("  ", false, 1))).is_err());
}

#[test]
fn a_new_save_doesnt_take_on_to_dos_an_older_library_left_under_its_id() {
    let songs = library("leftover-todos");
    let c = Connection::open(&songs).unwrap();
    c.execute_batch("PRAGMA foreign_keys = OFF; INSERT INTO todos VALUES (2, 0, 'someone elses', 0, 1);").unwrap();
    drop(c);
    song_writes::write(&songs, &put(read(2, TWO), None)).unwrap();
    assert!(todos(&songs, 2).is_empty());
}

#[test]
fn a_saves_shape_is_kept_until_its_file_is_read_again() {
    use mo_formats::shape::{Found, Shape};
    use mo_formats::sketch::{Row, Sketch};
    use song_writes::ShapeRead;
    let songs = library("shapes");
    // Save 1's file as the library has it: 100, 10. A shape of another file (or a save it doesn't have) is left out.
    let shape = Shape {
        seconds: 232.5,
        bars: 120.0,
        markers: 5,
        automation: 14,
        tracks: 12,
        eq: 9,
        compressed: 7,
        sends: 2,
        master: vec!["Pro-Q 3".into(), "Pro-L 2".into()],
    };
    let sketch = Sketch { bars: 120.0, rows: vec![Row { colour: 0xFF_80_00, blocks: 0xFF00 }] };
    let full = Found { shape: Some(shape), sketch: Some(sketch) };
    let reads = [
        ShapeRead { id: 1, mtime: 100, size: 10, found: full.clone() },
        ShapeRead { id: 1, mtime: 99, size: 10, found: Found::default() },
        ShapeRead { id: 7, mtime: 100, size: 10, found: Found::default() },
    ];
    assert_eq!(song_writes::keep_shapes(&songs, &reads).unwrap(), 1);
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.shapes(&[1, 7]).unwrap(), [(1, full.clone())].into());
    drop(lib);

    // A save read with no shape is kept so, and not read again.
    let new = read(2, "C:\\Music\\Night\\Night_12.flp");
    song_writes::write(&songs, &put(new.clone(), None)).unwrap();
    let none = ShapeRead { id: 2, mtime: new.save.mtime, size: new.save.size, found: Found::default() };
    assert_eq!(song_writes::keep_shapes(&songs, std::slice::from_ref(&none)).unwrap(), 1);
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.shapes(&[2]).unwrap(), [(2, Found::default())].into());
    drop(lib);

    // A shape read by another version of the reader no longer counts (rule 7): it's read afresh.
    Connection::open(&songs).unwrap().execute("UPDATE shapes SET version = 0 WHERE project_id = 2", []).unwrap();
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.shapes(&[1, 2]).unwrap(), [(1, full.clone())].into());
    drop(lib);
    assert_eq!(song_writes::keep_shapes(&songs, &[none]).unwrap(), 1);

    // Read again with nothing arranged: the old sketch goes.
    let bare = Found { sketch: None, ..full.clone() };
    let read_again = ShapeRead { id: 1, mtime: 100, size: 10, found: bare.clone() };
    assert_eq!(song_writes::keep_shapes(&songs, &[read_again]).unwrap(), 1);
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.shapes(&[1]).unwrap(), [(1, bare)].into());
    drop(lib);

    // Save 1 read again (its file changed): its shape was of the old file, so it's read afresh.
    let mut again = read(1, ONE);
    again.save.status = "Mixing".into();
    song_writes::write(&songs, &put(again, Some(ONE))).unwrap();
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.shapes(&[1, 2]).unwrap(), [(2, Found::default())].into());
}

/// A library whose shapes were kept by a build before sketches opens, and those are read afresh.
#[test]
fn a_library_with_shapes_and_no_sketches_is_read() {
    let songs = library("no-sketches");
    let found = mo_formats::shape::Found::default();
    let one = song_writes::ShapeRead { id: 1, mtime: 100, size: 10, found };
    song_writes::keep_shapes(&songs, std::slice::from_ref(&one)).unwrap();
    Connection::open(&songs).unwrap().execute("DROP TABLE sketches", []).unwrap();
    let lib = Library::open_read_only(&songs).unwrap();
    assert_eq!(lib.shapes(&[1]).unwrap(), [(1, one.found.clone())].into());
    drop(lib);
    assert_eq!(song_writes::keep_shapes(&songs, &[one]).unwrap(), 1, "the table is made again");
}

#[test]
fn a_library_before_shapes_has_none() {
    let songs = library("no-shapes");
    let lib = Library::open_read_only(&songs).unwrap();
    assert!(lib.shapes(&[1]).unwrap().is_empty());
}

/// Which saves are one song, as you say it: kept, undone, and gone with a save that moves, all of it or none.
#[test]
fn what_you_say_of_which_saves_are_one_song_is_kept() {
    let songs = library("choices");
    let read_back = || Library::open_read_only(&songs).unwrap().song_choices().unwrap();
    // A save the C# app split off, its path as it was written.
    let conn = Connection::open(&songs).unwrap();
    conn.execute("INSERT INTO song_choices VALUES ('split', ?1, '')", [ONE]).unwrap();
    conn.execute("INSERT INTO song_choices VALUES ('kept', 'c:\\x.flp', '')", []).unwrap();
    let rows = || conn.query_row("SELECT COUNT(*) FROM song_choices", [], |r| r.get::<_, i64>(0)).unwrap();

    let choices = read_back();
    let join = choices.rows_for(&Say::Join { song: "demo".into(), into: "night".into() });
    let undo = choices.undo_of(&join);
    song_fields::keep_choices(&songs, &join).unwrap();
    assert_eq!(read_back().follow("demo"), "night");
    song_fields::keep_choices(&songs, &join).unwrap();
    assert_eq!(rows(), 3, "said twice, it's there once");
    song_fields::keep_choices(&songs, &undo).unwrap();
    assert_eq!((read_back().follow("demo"), rows()), ("demo".to_owned(), 2));

    // Put back, whatever the letters its path was kept in, and only that row.
    song_fields::keep_choices(&songs, &choices.rows_for(&Say::Back { save: ONE.into() })).unwrap();
    assert_eq!((read_back().is_split(ONE), rows()), (false, 1));

    // With a batch of saves, as what was said goes with a save that moved.
    let batch = Batch {
        choices: ChoiceRows { out: Vec::new(), put: vec![(Kind::Split, "d:\\new.flp".into(), String::new())] },
        ..Batch::default()
    };
    assert!(!batch.is_empty());
    song_writes::write(&songs, &batch).unwrap();
    assert!(read_back().is_split("D:\\New.flp"));

    // A library without the table is refused, and none is made.
    conn.execute_batch("DROP TABLE song_choices;").unwrap();
    assert!(song_fields::keep_choices(&songs, &join).is_err());
}
