//! What a run would copy, told from the backup's own lists, checked against what a run then does. On folders made in
//! the test build's own fixtures folder under fixed names.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use mo_backup::copy::{Options, Outcome, run};
use mo_backup::gone::Holdings;
use mo_backup::news::{News, State, Way, kept_of, look};
use mo_backup::pack::Packer;
use mo_backup::plan::place_on_backup;
use mo_space::size::{FileEntry, files};

fn fixtures(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}

fn write(path: &Path, bytes: &[u8], secs_ago: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    let when = SystemTime::now() - Duration::from_secs(secs_ago);
    fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

fn walk(folder: &Path) -> Vec<FileEntry> {
    let mut all = files(folder, &AtomicBool::new(false)).unwrap();
    all.sort_by(|a, b| a.path.cmp(&b.path));
    all
}

/// A fresh look at the backup, with everything going as plain files.
fn looked(backup: &Path, list: &[FileEntry], shares: bool) -> News {
    let stop = AtomicBool::new(false);
    let mut holdings = Holdings::default();
    holdings.refresh(backup, &stop).unwrap();
    look(backup, list, &|_| Way::Plain, &holdings, shares, &stop).unwrap()
}

fn states(news: &News, list: &[FileEntry]) -> Vec<(String, State)> {
    let name = |f: &FileEntry| f.path.file_name().unwrap().to_string_lossy().into_owned();
    list.iter().enumerate().map(|(i, f)| (name(f), news.state(i))).collect()
}

#[test]
fn only_new_and_changed_files_are_news_and_the_run_agrees() {
    let root = fixtures("backup-news");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    for (name, len) in [("A.flp", 100), ("B.wav", 200_000), ("Song/C.mid", 30)] {
        write(&music.join(name), &vec![1u8; len], 1000);
    }
    let stop = AtomicBool::new(false);
    let list = walk(&music);
    let news = looked(&backup, &list, true);
    assert!((0..list.len()).all(|i| news.state(i) == State::New), "nothing there yet");
    assert_eq!(news.bytes(1, list[1].size), 200_000);
    run(&list, &backup, &Options::new("2026-12-22 10.00"), &stop).unwrap();
    let news = looked(&backup, &list, true);
    assert!((0..list.len()).all(|i| !news.is_new(i)), "{:?}", states(&news, &list));

    // One saved over, one new, and one more with the bytes of a file that's there.
    write(&music.join("A.flp"), &[2u8; 100], 500);
    write(&music.join("D.flp"), &[3u8; 50], 500);
    write(&music.join("Copy/B.wav"), &vec![1u8; 200_000], 500);
    let list = walk(&music);
    let news = looked(&backup, &list, true);
    let want = [
        ("A.flp", State::New),
        ("B.wav", State::There),
        ("B.wav", State::Shared),
        ("D.flp", State::New),
        ("C.mid", State::There),
    ];
    assert_eq!(states(&news, &list), want.map(|(n, s)| (n.to_owned(), s)));
    // On a drive that can't share bytes, it's copied.
    assert_eq!(looked(&backup, &list, false).state(2), State::New);
    let report = run(&list, &backup, &Options::new("2026-12-22 11.00"), &stop).unwrap();
    for (i, l) in report.lines.iter().enumerate() {
        assert_eq!(l.outcome != Outcome::UpToDate, news.is_new(i), "{}: {:?}", l.source.display(), l.outcome);
    }
    #[cfg(unix)]
    assert!(report.lines[2].shared);
}

#[test]
fn a_lost_record_or_a_folder_removed_by_hand_is_noticed() {
    let root = fixtures("backup-news-by-hand");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    write(&music.join("A.flp"), b"FLhd", 1000);
    let list = walk(&music);
    let stop = AtomicBool::new(false);
    run(&list, &backup, &Options::new("2026-12-22 10.00"), &stop).unwrap();
    fs::remove_file(backup.join(".mo-backup/record.tsv")).unwrap();
    assert!(!looked(&backup, &list, true).is_new(0), "found by its folder's list");
    run(&list, &backup, &Options::new("2026-12-22 10.00"), &stop).unwrap();
    // The whole copy moved away by hand: its first folders aren't there any more.
    let first = place_on_backup(&backup, &music).unwrap();
    let top = first.strip_prefix(&backup).unwrap().components().next().unwrap();
    fs::rename(backup.join(top), root.join("moved away")).unwrap();
    assert!(looked(&backup, &list, true).is_new(0));
}

#[test]
fn a_file_in_a_zip_is_there_only_in_its_own_songs_zip() {
    let root = fixtures("backup-news-zips");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    write(&music.join("A.flp"), b"FLhd one", 1000);
    write(&music.join("B.flp"), b"FLhd two", 1000);
    let list = walk(&music);
    let stop = AtomicBool::new(false);
    Packer::new(&backup).unwrap().pack_song(&[list[0].path.clone()], "A.zip", 1, &stop).unwrap();
    let mut holdings = Holdings::default();
    holdings.refresh(&backup, &stop).unwrap();
    let zips = |song: u64| look(&backup, &list, &|_| Way::Zip(song), &holdings, true, &stop).unwrap();
    assert_eq!((zips(1).state(0), zips(1).state(1)), (State::There, State::New));
    assert_eq!(zips(2).state(0), State::New, "another song's zip doesn't count");
    // Going as plain files again, it's copied, but it's no news: the backup has it as it is now.
    let plain = look(&backup, &list, &|_| Way::Plain, &holdings, true, &stop).unwrap();
    assert_eq!([0, 1].map(|i| (plain.is_new(i), plain.has(i))), [(true, true), (true, false)]);
    // What the backup keeps of a folder, for one that isn't plugged in now.
    assert_eq!(kept_of(&backup, &[&music, &root.join("other")], &holdings), [8, 0]);
    assert!(holdings.bytes(true) > 8);
}

#[test]
fn a_plain_file_that_goes_in_a_zip_now_is_copied_but_is_no_news() {
    let root = fixtures("backup-news-other-format");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    write(&music.join("A.flp"), b"FLhd one", 1000);
    write(&music.join("B.flp"), b"FLhd two", 1000);
    let stop = AtomicBool::new(false);
    run(&walk(&music), &backup, &Options::new("2026-12-22 10.00"), &stop).unwrap();
    // One is saved over since: that one is news in any format.
    write(&music.join("B.flp"), b"FLhd two, more", 500);
    let list = walk(&music);
    let mut holdings = Holdings::default();
    holdings.refresh(&backup, &stop).unwrap();
    let zips = look(&backup, &list, &|_| Way::Zip(1), &holdings, true, &stop).unwrap();
    assert_eq!([0, 1].map(|i| (zips.is_new(i), zips.has(i))), [(true, true), (true, false)]);
    let plain = look(&backup, &list, &|_| Way::Plain, &holdings, true, &stop).unwrap();
    assert_eq!([0, 1].map(|i| (plain.is_new(i), plain.has(i))), [(false, true), (true, false)]);
}
