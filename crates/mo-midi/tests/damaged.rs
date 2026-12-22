//! A damaged MIDI index: put aside, and a new one made with what you said about parts (the whole-app review of 19 Dec,
//! MX-2).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use mo_midi::store::{self, MidiStore};
use rusqlite::Connection;

fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-midi-damaged").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Note hashes, each with what you said.
type Said = Vec<(String, Option<i64>)>;

/// What the index at `path` keeps of what you said about parts: kinds, then octaves.
fn said(path: &Path) -> (Said, Said) {
    let conn = Connection::open(path).unwrap();
    let rows = |sql: &str| {
        let mut st = conn.prepare(sql).unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
    };
    (rows("SELECT hash, role FROM your_roles ORDER BY 1"), rows("SELECT hash, octaves FROM your_octaves ORDER BY 1"))
}

#[test]
fn a_damaged_index_is_put_aside_and_what_you_said_kept_in_a_new_one() {
    let dir = folder("pages");
    let path = dir.join(store::FILE_NAME);
    drop(MidiStore::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "INSERT INTO your_roles VALUES ('a', 2), ('b', NULL);
         INSERT INTO your_octaves VALUES ('a', -1);
         INSERT INTO about VALUES ('took_in_old_corrections', 1700000000);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
         INSERT INTO files (path, kind, mtime, size, version) SELECT 'C:\\midi\\' || i || '.mid', 1, i, i, 1 FROM n;",
    )
    .unwrap();
    drop(conn);
    let kept = said(&path);
    // The list of files spoilt, as a failing drive does; the first pages still read.
    let mut bytes = fs::read(&path).unwrap();
    let half = bytes.len() / 2;
    bytes[half..].fill(0xA5);
    fs::write(&path, &bytes).unwrap();
    let failed = MidiStore::open(&path).and_then(|s| s.stamps()).unwrap_err();
    assert!(failed.is_damaged(), "{failed}");
    let made = MidiStore::make_again(&path).unwrap();
    assert_eq!((made.yours, made.lost), (3, false));
    assert_eq!(fs::metadata(&made.aside).unwrap().len(), bytes.len() as u64);
    assert_eq!(said(&path), kept);
    assert_eq!(store::took_in_old_at(&path), Some(1_700_000_000));
    let made_new = MidiStore::open(&path).unwrap();
    assert!(made_new.stamps().unwrap().is_empty(), "every file is read again");
    drop(made_new);

    // Not a database any more: nothing to keep, and only the newest damaged one stays.
    fs::write(&path, vec![b'x'; 9000]).unwrap();
    for end in ["-wal", "-shm"] {
        let _ = fs::remove_file(dir.join(format!("{}{end}", store::FILE_NAME)));
    }
    let failed = MidiStore::open(&path).map(|_| ()).unwrap_err();
    assert!(failed.is_damaged(), "{failed}");
    let made = MidiStore::make_again(&path).unwrap();
    assert_eq!((made.yours, made.lost), (0, true));
    assert_eq!(fs::read(&made.aside).unwrap(), vec![b'x'; 9000]);
    assert!(MidiStore::open(&path).unwrap().stamps().unwrap().is_empty());
    let aside = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap());
    assert_eq!(aside.filter(|n| store::is_put_aside(n)).count(), 1);
}

#[test]
fn only_a_damaged_index_counts_as_one() {
    let dir = folder("others");
    // One that isn't there, and another app's: never put aside.
    let none = MidiStore::open_read_only(&dir.join("none.db")).map(|_| ()).unwrap_err();
    assert!(!none.is_damaged(), "{none}");
    let other = dir.join("other.db");
    Connection::open(&other).unwrap().execute_batch("CREATE TABLE things (a);").unwrap();
    let not_ours = MidiStore::open(&other).map(|_| ()).unwrap_err();
    assert!(!not_ours.is_damaged(), "{not_ours}");
    assert!(store::is_put_aside("midi-index.db.damaged") && store::is_put_aside("midi-index.db.damaged-wal"));
    for name in ["midi-index.db", "midi-index.db-wal", "midi-index.db.damaged-old", "songs.db.damaged"] {
        assert!(!store::is_put_aside(name), "{name}");
    }
}
