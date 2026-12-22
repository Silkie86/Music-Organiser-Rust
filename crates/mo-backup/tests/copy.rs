//! Copying to a backup, on folders made in the test build's own fixtures folder under fixed names, never a random temp
//! one and never a real folder.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use mo_backup::copy::{CantStart, OLDER_VERSIONS, Options, Order, Outcome, Step, run, run_telling};
use mo_backup::plan::place_on_backup;
use mo_backup::record::{Entry, Record};
use mo_backup::room::Room;
use mo_space::folder_move::{Drives, SystemDrives};
use mo_space::size::{FileEntry, files};

mod small_drive;
use small_drive::SmallDrive;

fn fixtures(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    // Absolute, as the backup places files by their whole path.
    fs::canonicalize(&dir).unwrap()
}

fn write(path: &Path, bytes: &[u8], secs_ago: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    let when = SystemTime::now() - Duration::from_secs(secs_ago);
    fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

fn of_lines(lines: &[mo_backup::copy::Line], name: &str) -> Outcome {
    lines.iter().find(|l| l.source.ends_with(name)).unwrap().outcome.clone()
}

/// What this program has fetched from storage so far, as Linux counts it (`/proc/self/io`): nothing on other systems.
fn fetched() -> Option<u64> {
    let io = fs::read_to_string("/proc/self/io").ok()?;
    io.lines().find_map(|l| l.strip_prefix("read_bytes:"))?.trim().parse().ok()
}

fn tree(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = files(dir, &AtomicBool::new(false))
        .unwrap()
        .into_iter()
        .map(|f| f.path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    all.sort();
    all
}

#[test]
fn copies_checks_and_keeps_small_older_versions() {
    let root = fixtures("backup-copy");
    let music = root.join("music");
    let backup = root.join("backup");
    write(&music.join("Song/Song.flp"), b"first", 100);
    write(&music.join("Song/Big.wav"), &[1u8; 64], 100);
    let stop = AtomicBool::new(false);
    let options = Options { keep_older_below: 32, ..Options::new("2026-10-31 22.40") };

    fs::create_dir_all(&backup).unwrap();
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    assert!(lines.iter().all(|l| l.outcome == Outcome::New), "{lines:?}");
    let song_copy = place_on_backup(&backup, &music.join("Song/Song.flp")).unwrap();
    assert_eq!(fs::read(&song_copy).unwrap(), b"first");
    assert_eq!(
        fs::metadata(&song_copy).unwrap().modified().unwrap(),
        fs::metadata(music.join("Song/Song.flp")).unwrap().modified().unwrap(),
        "the copy keeps the file's time"
    );

    // Nothing changed: nothing written.
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    assert!(lines.iter().all(|l| l.outcome == Outcome::UpToDate && l.written == 0), "{lines:?}");

    // Both changed: the small one's old copy is kept, the big one's isn't.
    write(&music.join("Song/Song.flp"), b"second", 10);
    write(&music.join("Song/Big.wav"), &[2u8; 64], 10);
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    let of = |name: &str| lines.iter().find(|l| l.source.ends_with(name)).unwrap().outcome.clone();
    assert_eq!(of("Song.flp"), Outcome::Updated { kept_older: true });
    assert_eq!(of("Big.wav"), Outcome::Updated { kept_older: false });
    assert_eq!(fs::read(&song_copy).unwrap(), b"second");
    let rel = song_copy.strip_prefix(&backup).unwrap();
    let older = backup.join(OLDER_VERSIONS).join("2026-10-31 22.40").join(rel);
    assert_eq!(fs::read(older).unwrap(), b"first");
    assert!(!tree(&backup).iter().any(|p| p.ends_with(".mo-part")), "no half copies left");

    // Saved again within the same stamp: the version kept before isn't replaced.
    write(&music.join("Song/Song.flp"), b"third", 5);
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    let older2 = backup.join(OLDER_VERSIONS).join("2026-10-31 22.40").join(rel.with_file_name("Song (2).flp"));
    assert_eq!(fs::read(older2).unwrap(), b"second");
    assert_eq!(fs::read(backup.join(OLDER_VERSIONS).join("2026-10-31 22.40").join(rel)).unwrap(), b"first");

    // Only its time changed: no copy and no older version, the backup's copy just takes the time.
    let versions = tree(&backup).len();
    write(&music.join("Song/Song.flp"), b"third", 1);
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    assert_eq!(of_lines(&lines, "Song.flp"), Outcome::UpToDate);
    assert_eq!(tree(&backup).len(), versions);
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    assert!(lines.iter().all(|l| l.written == 0));

    // The music folder is only read.
    assert_eq!(tree(&music), ["Song/Big.wav", "Song/Song.flp"]);
}

/// Each new copy is read back from the backup drive itself to check it, not from the system's memory of what it just
/// wrote (the whole-app review of 19 Nov, SB-2): where Linux counts what this program fetched from storage, the count
/// grows by at least the copy's size, though the file and its copy were both only just written.
#[test]
fn a_new_copy_is_checked_from_the_drive_itself() {
    let root = fixtures("backup-copy-from-drive");
    let music = root.join("music");
    let backup = root.join("backup");
    let size: usize = 8 << 20;
    let sound: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
    write(&music.join("Song/Big.wav"), &sound, 100);
    fs::create_dir_all(&backup).unwrap();
    let stop = AtomicBool::new(false);
    let options = Options { keep_older_below: 0, ..Options::new("2026-11-21 10.00") };
    let list = files(&music, &stop).unwrap();
    let before = fetched();
    let report = run(&list, &backup, &options, &stop).unwrap();
    let after = fetched();
    assert_eq!(of_lines(&report.lines, "Big.wav"), Outcome::New);
    assert_eq!(fs::read(place_on_backup(&backup, &music.join("Song/Big.wav")).unwrap()).unwrap(), sound);
    // Windows, Linux and a Mac all read past their memory of a file on an ordinary drive.
    let past_memory = cfg!(any(windows, target_os = "linux", target_vendor = "apple"));
    assert_eq!(report.checked_from_memory, !past_memory);
    if let (Some(before), Some(after)) = (before, after) {
        let from_drive = after - before;
        assert!(from_drive >= size as u64, "fetched {from_drive} bytes from the drive, not the copy's {size}");
    }
}

#[test]
fn a_file_that_cant_be_read_fails_alone() {
    let root = fixtures("backup-copy-fail");
    let music = root.join("music");
    let backup = root.join("backup");
    write(&music.join("a.mid"), b"notes", 100);
    let stop = AtomicBool::new(false);
    let mut list = files(&music, &stop).unwrap();
    let mut gone = list[0].clone();
    gone.path = music.join("gone.mid");
    list.push(gone);
    fs::create_dir_all(&backup).unwrap();
    let lines = run(&list, &backup, &Options::new("x"), &stop).unwrap().lines;
    assert_eq!(lines.iter().filter(|l| l.outcome == Outcome::New).count(), 1);
    assert!(matches!(lines.iter().find(|l| l.source.ends_with("gone.mid")).unwrap().outcome, Outcome::Failed(_)));
}

#[test]
fn a_stopped_run_says_so_and_lists_every_file() {
    let root = fixtures("backup-copy-stop");
    let music = root.join("music");
    write(&music.join("a.mid"), b"notes", 100);
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let list = files(&music, &AtomicBool::new(false)).unwrap();
    let report = run(&list, &backup, &Options::new("x"), &AtomicBool::new(true)).unwrap();
    assert!(report.stopped);
    assert_eq!(report.lines.len(), 1);
    assert_eq!(report.lines[0].outcome, Outcome::NotReached);
}

#[test]
fn no_backup_folder_no_run() {
    let root = fixtures("backup-copy-missing");
    let music = root.join("music");
    write(&music.join("a.mid"), b"notes", 100);
    let list = files(&music, &AtomicBool::new(false)).unwrap();
    let backup = root.join("not plugged in");
    assert_eq!(
        run(&list, &backup, &Options::new("x"), &AtomicBool::new(false)),
        Err(CantStart::NoBackupFolder(backup.clone()))
    );
    assert!(!backup.exists(), "nothing is made in its place");
}

#[test]
fn two_files_for_one_place_go_once() {
    let root = fixtures("backup-copy-clash");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    write(&music.join("a.mid"), b"notes", 100);
    let mut list = files(&music, &AtomicBool::new(false)).unwrap();
    let mut other = list[0].clone();
    other.path = music.join("A.MID");
    list.push(other);
    let lines = run(&list, &backup, &Options::new("x"), &AtomicBool::new(false)).unwrap().lines;
    assert_eq!(lines[0].outcome, Outcome::New);
    // Windows and (at first) a Mac ignore letter case in names, so "A.MID" would land on "a.mid"; Linux keeps both.
    let clash = matches!(&lines[1].outcome, Outcome::Failed(why) if why.contains("same place"));
    assert_eq!(clash, cfg!(any(windows, target_os = "macos")), "{:?}", lines[1]);
}

#[test]
fn a_file_named_like_a_half_copy_is_never_mixed_up_with_one() {
    let root = fixtures("backup-copy-part");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    write(&music.join("x.flp"), b"song", 100);
    write(&music.join("x.flp.mo-part"), b"odd", 100);
    let list = files(&music, &AtomicBool::new(false)).unwrap();
    let lines = run(&list, &backup, &Options::new("x"), &AtomicBool::new(false)).unwrap().lines;
    assert_eq!(of_lines(&lines, "x.flp"), Outcome::New);
    assert!(matches!(of_lines(&lines, "x.flp.mo-part"), Outcome::Failed(_)));
}

#[test]
fn the_same_bytes_are_stored_once() {
    let root = fixtures("backup-copy-share");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let kick: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    write(&music.join("Pack/Kick.wav"), &kick, 300);
    let stop = AtomicBool::new(false);
    let report = run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap();
    assert!(report.record_not_saved.is_none(), "{report:?}");

    // A copied folder with the same kick, saved at another time.
    write(&music.join("Song/Samples/Kick.wav"), &kick, 100);
    let lines = run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap().lines;
    let line = lines.iter().find(|l| l.source.ends_with("Song/Samples/Kick.wav")).unwrap();
    assert_eq!(line.outcome, Outcome::New);
    assert_eq!(line.written, 0);
    // Some drives can't share (FAT, exFAT): the test's own drive can on Linux, Mac and Windows (NTFS).
    assert!(line.shared, "{line:?}");
    let copy = place_on_backup(&backup, &music.join("Song/Samples/Kick.wav")).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), kick);

    // Both are up to date next time, though they share one time between them.
    let lines = run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap().lines;
    assert!(lines.iter().all(|l| l.outcome == Outcome::UpToDate && l.written == 0), "{lines:?}");

    // One of them changes: only its place on the backup changes; the other keeps the old bytes.
    let mut louder = kick.clone();
    louder[100] = 0xFF;
    write(&music.join("Song/Samples/Kick.wav"), &louder, 10);
    run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), louder);
    assert_eq!(fs::read(place_on_backup(&backup, &music.join("Pack/Kick.wav")).unwrap()).unwrap(), kick);
}

#[test]
fn a_record_line_that_lies_is_never_used_to_share() {
    let root = fixtures("backup-copy-record-lies");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let bytes: Vec<u8> = (0..100_000u32).map(|i| (i % 7) as u8).collect();
    write(&music.join("a.wav"), &bytes, 300);
    let stop = AtomicBool::new(false);
    run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap();
    // Someone changes the backup's copy by hand (same size): the record still names its old bytes.
    let a_copy = place_on_backup(&backup, &music.join("a.wav")).unwrap();
    fs::write(&a_copy, vec![9u8; bytes.len()]).unwrap();
    // And a line of nonsense.
    let record = backup.join(".mo-backup/record.tsv");
    let mut text = fs::read_to_string(&record).unwrap();
    text.push_str("not a line\n");
    fs::write(&record, text).unwrap();

    write(&music.join("b.wav"), &bytes, 100);
    let lines = run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap().lines;
    let b = lines.iter().find(|l| l.source.ends_with("b.wav")).unwrap();
    assert!(b.written == bytes.len() as u64 || b.shared, "{b:?}");
    assert_eq!(fs::read(place_on_backup(&backup, &music.join("b.wav")).unwrap()).unwrap(), bytes);
    // The changed copy of a.wav isn't taken as up to date: it's put right.
    let a = lines.iter().find(|l| l.source.ends_with("a.wav")).unwrap();
    assert!(matches!(a.outcome, Outcome::Updated { .. }), "{a:?}");
    assert_eq!(fs::read(&a_copy).unwrap(), bytes);
}

#[test]
fn a_lost_record_is_built_again_and_sharing_still_works() {
    let root = fixtures("backup-copy-lost-record");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let bytes: Vec<u8> = (0..100_000u32).map(|i| (i % 13) as u8).collect();
    write(&music.join("a.wav"), &bytes, 300);
    let stop = AtomicBool::new(false);
    run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap();
    fs::remove_file(backup.join(".mo-backup/record.tsv")).unwrap();
    // A run with nothing new records what's there again.
    run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap();
    write(&music.join("copy/a.wav"), &bytes, 100);
    let lines = run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap().lines;
    let copy = lines.iter().find(|l| l.source.ends_with("copy/a.wav")).unwrap();
    assert!(copy.shared, "{copy:?}");
}

#[test]
fn a_record_that_cant_be_read_is_left_alone() {
    let root = fixtures("backup-copy-unreadable-record");
    let music = root.join("music");
    let backup = root.join("backup");
    // Something that can't be read as a file where the record goes.
    fs::create_dir_all(backup.join(".mo-backup/record.tsv")).unwrap();
    write(&music.join("a.mid"), b"notes", 100);
    let stop = AtomicBool::new(false);
    let report = run(&files(&music, &stop).unwrap(), &backup, &Options::new("x"), &stop).unwrap();
    assert_eq!(report.lines[0].outcome, Outcome::New);
    assert!(report.record_not_saved.is_some());
    assert!(backup.join(".mo-backup/record.tsv").is_dir());
}

#[test]
fn a_big_copy_is_kept_when_an_empty_or_cut_short_save_replaces_it() {
    // Review 2026-11-03: a save a crash left at 0 bytes replaced the only good copy of a big project.
    let root = fixtures("backup-copy-cut-short");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let stop = AtomicBool::new(false);
    let options = Options { keep_older_below: 32, ..Options::new("2026-11-04 01.00") };
    write(&music.join("Big.bwproject"), &[1u8; 100], 300);
    write(&music.join("Bigger.bwproject"), &[1u8; 100], 300);
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();

    write(&music.join("Big.bwproject"), b"", 200);
    write(&music.join("Bigger.bwproject"), &[2u8; 80], 200);
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    assert_eq!(of_lines(&lines, "Big.bwproject"), Outcome::Updated { kept_older: true }, "emptied: kept");
    assert_eq!(of_lines(&lines, "Bigger.bwproject"), Outcome::Updated { kept_older: false }, "still most of it");
    let rel = place_on_backup(&backup, &music.join("Big.bwproject")).unwrap();
    let older = backup.join(OLDER_VERSIONS).join("2026-11-04 01.00").join(rel.strip_prefix(&backup).unwrap());
    assert_eq!(fs::read(older).unwrap(), vec![1u8; 100]);
}

#[test]
fn a_quick_save_again_of_the_same_size_is_still_copied() {
    // Review 2026-11-03: saved again within 2 seconds of the copy, at the same size, it was taken as up to date for
    // good. The record says the file's time moved, so its bytes are compared.
    let root = fixtures("backup-copy-quick-resave");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let stop = AtomicBool::new(false);
    let song = music.join("Song.flp");
    write(&song, b"first", 100);
    let options = Options::new("x");
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    let first = fs::metadata(&song).unwrap().modified().unwrap();
    fs::write(&song, b"other").unwrap();
    fs::File::options().write(true).open(&song).unwrap().set_modified(first + Duration::from_secs(1)).unwrap();
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    assert_eq!(of_lines(&lines, "Song.flp"), Outcome::Updated { kept_older: true });
    assert_eq!(fs::read(place_on_backup(&backup, &song).unwrap()).unwrap(), b"other");
    let lines = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap().lines;
    assert_eq!(of_lines(&lines, "Song.flp"), Outcome::UpToDate);
}

#[test]
fn half_copies_a_cut_off_run_left_are_cleared_by_the_next_run() {
    // Review 2026-11-03 (rule 28): a .mo-part left by a crash was cleared only if that same file came up again.
    let root = fixtures("backup-copy-leftovers");
    let backup = root.join("backup");
    let old = 7 * 60 * 60;
    let left = backup.join("I/Stems/Stem.wav.mo-part");
    let placeholder = backup.join(OLDER_VERSIONS).join("2026-11-03 22.00/I/Song (2).flp");
    let kept = backup.join(OLDER_VERSIONS).join("2026-11-03 22.00/I/Song.flp");
    let not_named = backup.join("I/Other.wav.mo-part");
    let recent = backup.join("I/Recent.wav.mo-part");
    write(&left, b"half", old);
    write(&placeholder, b"", old);
    write(&kept, b"old save", old);
    write(&not_named, b"half", old);
    write(&recent, b"half", old);
    let list = backup.join(".mo-backup/parts-1-1.txt");
    write(
        &list,
        b"part\tI/Stems/Stem.wav.mo-part\nempty\tOlder versions/2026-11-03 22.00/I/Song (2).flp\n\
          empty\tOlder versions/2026-11-03 22.00/I/Song.flp\npart\t../outside.mo-part\n",
        old,
    );
    let busy = backup.join(".mo-backup/parts-2-2.txt");
    write(&busy, b"part\tI/Recent.wav.mo-part\n", 10);

    let stop = AtomicBool::new(false);
    run::<FileEntry>(&[], &backup, &Options::new("x"), &stop).unwrap();
    assert!(!left.exists() && !placeholder.exists() && !list.exists(), "cleared");
    assert_eq!(fs::read(&kept).unwrap(), b"old save", "an older version that took its place stays");
    assert!(not_named.exists(), "only what a list names is removed");
    assert!(recent.exists() && busy.exists(), "a list written to in the last hours may be another run's");
    let lists: Vec<String> = tree(&backup.join(".mo-backup")).into_iter().filter(|p| p.starts_with("parts-")).collect();
    assert_eq!(lists, vec!["parts-2-2.txt"], "this run's own list is removed when it ends");
}

/// ZA#3: a crash can leave a save at its full size with nothing but zeros in it. The copy on the backup is then the only
/// good one, so it's kept however big it is, and the run says which save it was.
#[test]
fn a_big_save_that_turns_to_zeros_keeps_its_good_copy() {
    let root = fixtures("backup-copy-spoilt");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let save = music.join("Song/Song.bwproject");
    let mut good = b"BtWg0003".to_vec();
    good.resize(9000, 7);
    write(&save, &good, 100);
    let stop = AtomicBool::new(false);
    let options = Options { keep_older_below: 1000, ..Options::new("2026-12-22 10.00") };
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    // As big as before, and all zeros.
    write(&save, &[0u8; 9000], 50);
    let report = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    assert_eq!(report.lines[0].outcome, Outcome::Updated { kept_older: true });
    assert_eq!(report.doubtful, vec![save.clone()]);
    let there = place_on_backup(&backup, &save).unwrap();
    let kept = backup.join(OLDER_VERSIONS).join("2026-12-22 10.00").join(there.strip_prefix(&backup).unwrap());
    assert_eq!(fs::read(&kept).unwrap(), good);
    // A big one that's still a project goes by its size: not kept.
    good[100] = 8;
    write(&save, &good, 20);
    let options = Options { keep_older_below: 1000, ..Options::new("2026-12-22 11.00") };
    let report = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    assert_eq!(report.lines[0].outcome, Outcome::Updated { kept_older: false });
    assert!(report.doubtful.is_empty());
}

/// ZA#10: a name so long that ".mo-part" or " (2)" doesn't fit after it is backed up all the same.
#[test]
fn a_very_long_name_is_backed_up_and_keeps_its_older_versions() {
    let root = fixtures("backup-copy-long-name");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let one = music.join(format!("{}1.flp", "a".repeat(250)));
    let two = music.join(format!("{}2.flp", "a".repeat(250)));
    let stop = AtomicBool::new(false);
    let options = Options::new("2026-12-22 10.00");
    for n in 0..4u64 {
        write(&one, format!("one {n}").as_bytes(), 400 - n * 60);
        write(&two, format!("two {n}").as_bytes(), 400 - n * 60);
        let report = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
        assert!(report.lines.iter().all(|l| !matches!(l.outcome, Outcome::Failed(_))), "{:?}", report.lines);
    }
    assert_eq!(fs::read(place_on_backup(&backup, &one).unwrap()).unwrap(), b"one 3");
    // Each older version of both, none written over another.
    let mut kept: Vec<Vec<u8>> =
        files(&backup.join(OLDER_VERSIONS), &stop).unwrap().iter().map(|f| fs::read(&f.path).unwrap()).collect();
    kept.sort();
    let want: Vec<Vec<u8>> =
        ["one 0", "one 1", "one 2", "two 0", "two 1", "two 2"].iter().map(|t| t.as_bytes().to_vec()).collect();
    assert_eq!(kept, want);
}

/// ZA#6: the record is written as the run goes, so a run cut off after hours still knows what it copied.
#[test]
fn the_record_is_saved_while_a_long_run_goes_on() {
    let root = fixtures("backup-copy-record-midway");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    for i in 0..3 {
        write(&music.join(format!("{i}.mid")), &[i as u8; 100], 100);
    }
    let stop = AtomicBool::new(false);
    let options = Options { save_record_every: Duration::ZERO, ..Options::new("2026-12-22 10.00") };
    let seen = Mutex::new(0);
    let record = backup.join(".mo-backup/record.tsv");
    let one_at_a_time = rayon_one();
    one_at_a_time.install(|| {
        run_telling(
            &files(&music, &stop).unwrap(),
            &backup,
            &options,
            Order::default(),
            &|_, step| {
                if matches!(step, Step::Done(_)) {
                    let lines = fs::read_to_string(&record).map_or(0, |t| t.lines().count());
                    let mut most = seen.lock().unwrap();
                    *most = lines.max(*most);
                }
            },
            &stop,
        )
        .unwrap()
    });
    assert_eq!(*seen.lock().unwrap(), 2, "the first two were on the record before the third was done");
}

fn rayon_one() -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap()
}

/// Part 4: a run tells each file's bytes as they're written and read back, and nothing but its end for one that's
/// already there.
#[test]
fn a_run_tells_how_each_file_gets_on() {
    let root = fixtures("backup-copy-telling");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    write(&music.join("Old.mid"), b"there", 100);
    let stop = AtomicBool::new(false);
    let options = Options::new("2026-12-22 10.00");
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    write(&music.join("New.wav"), &vec![3u8; 2_500_000], 100);
    let list = files(&music, &stop).unwrap();
    let told = Mutex::new(vec![(0u32, 0u64, 0u64, 0u32); list.len()]);
    let report = run_telling(
        &list,
        &backup,
        &options,
        Order::default(),
        &|i, step| {
            let t = &mut told.lock().unwrap()[i];
            match step {
                Step::Started => t.0 += 1,
                Step::Wrote(n) => t.1 += n,
                Step::Checked(n) => t.2 += n,
                Step::Done(line) => {
                    assert_eq!(line.source, list[i].path);
                    t.3 += 1;
                }
            }
        },
        &stop,
    )
    .unwrap();
    assert!(!report.full);
    let told = told.into_inner().unwrap();
    for (f, t) in list.iter().zip(told) {
        let want = if f.path.ends_with("New.wav") { (1, 2_500_000, 2_500_000, 1) } else { (0, 0, 0, 1) };
        assert_eq!(t, want, "{}", f.path.display());
    }
}

/// A backup drive that fills up part way: what's there is whole, nothing half-done is left, and the rest goes once
/// there's room.
#[test]
fn a_full_drive_stops_the_run_and_leaves_nothing_half_done() {
    let root = fixtures("backup-copy-full");
    let music = root.join("music");
    let Some(drive) = SmallDrive::mount(&root.join("drive"), 1024) else { return };
    let backup = drive.at.join("Backup");
    fs::create_dir_all(&backup).unwrap();
    for i in 0..8u8 {
        write(&music.join(format!("{i}.wav")), &vec![i + 1; 200 << 10], 100);
    }
    let stop = AtomicBool::new(false);
    let options = Options::new("2026-12-22 10.00");
    let report = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    assert!(report.full);
    let there = files(&backup, &stop).unwrap();
    assert!(!there.iter().any(|f| f.path.to_string_lossy().ends_with(".mo-part")), "{there:?}");
    for l in report.lines.iter().filter(|l| l.outcome == Outcome::New) {
        assert_eq!(fs::read(&l.source).unwrap(), fs::read(place_on_backup(&backup, &l.source).unwrap()).unwrap());
    }
    assert!(report.lines.iter().any(|l| l.outcome == Outcome::New));
}

/// A backup drive pulled out part way: the run says so, and never writes to the folder left where it was.
#[test]
fn a_drive_pulled_out_part_way_ends_the_run() {
    let root = fixtures("backup-copy-pulled");
    let music = root.join("music");
    let Some(drive) = SmallDrive::mount(&root.join("drive"), 4096) else { return };
    let backup = &drive.at;
    for i in 0..6u8 {
        write(&music.join(format!("{i}.wav")), &vec![i + 1; 100 << 10], 100);
    }
    let stop = AtomicBool::new(false);
    let pulled = AtomicBool::new(false);
    let report = rayon_one().install(|| {
        run_telling(
            &files(&music, &stop).unwrap(),
            backup,
            &Options::new("2026-12-22 10.00"),
            Order::default(),
            &|_, step| {
                if matches!(step, Step::Done(_)) && !pulled.swap(true, Ordering::Relaxed) {
                    drive.pull_out();
                }
            },
            &stop,
        )
        .unwrap()
    });
    assert!(report.gone, "{report:?}");
    assert!(report.record_not_saved.is_some());
    assert_eq!(report.lines.iter().filter(|l| l.outcome == Outcome::New).count(), 1);
    assert_eq!(fs::read_dir(backup).unwrap().count(), 0, "nothing was written where the drive was");
}

/// Solomon, 22 Dec 2026: a drive that's too small gets what matters most, and is never filled to its last byte: there's
/// always room for the backup's own record, and a file that can't fit isn't begun.
#[test]
fn a_drive_thats_too_small_gets_the_first_files_and_keeps_room_for_the_record() {
    let root = fixtures("backup-copy-small");
    let music = root.join("music");
    let Some(drive) = SmallDrive::mount(&root.join("drive"), 1024) else { return };
    let backup = &drive.at;
    // Not in the list's order: the last file's stage is the first to go.
    for i in 0..8u8 {
        write(&music.join(format!("{i}.wav")), &vec![i + 1; 100 << 10], 100);
    }
    let list = files(&music, &AtomicBool::new(false)).unwrap();
    let stages: Vec<u8> = list
        .iter()
        .map(|f| match f.path.file_stem().unwrap().to_str().unwrap() {
            "7" => 0,
            "6" | "5" => 1,
            _ => 2,
        })
        .collect();
    let free = || SystemDrives.free(backup);
    let leave = 400 << 10;
    let room = Room::new(leave, free);
    let order = Order { stages: Some(&stages), room: Some(&room) };
    let stop = AtomicBool::new(false);
    let options = Options::new("2026-12-22 10.00");
    let begun = Mutex::new(Vec::new());
    let tell = |i: usize, step: Step<'_>| {
        if matches!(step, Step::Started) {
            begun.lock().unwrap().push(stages[i]);
        }
    };
    let report = run_telling(&list, backup, &options, order, &tell, &stop).unwrap();
    assert!(report.full && report.record_not_saved.is_none(), "{report:?}");
    assert!(begun.lock().unwrap().is_sorted(), "{begun:?}");
    assert!(free().unwrap() >= leave, "{:?}", free());
    let went = |report: &mo_backup::copy::Report| {
        report.lines.iter().zip(&stages).filter(|(l, _)| l.outcome == Outcome::New).map(|(_, s)| *s).collect::<Vec<_>>()
    };
    assert_eq!(went(&report).iter().filter(|s| **s < 2).count(), 3);
    assert!(report.lines.iter().all(|l| matches!(l.outcome, Outcome::New | Outcome::NotReached)), "{report:?}");
    let there = files(backup, &stop).unwrap();
    assert!(there.iter().all(|f| f.size == 100 << 10 || f.path.ends_with("record.tsv")), "{there:?}");
    // The record knows them: the next run copies none again, and there's still no room for more.
    let again = run_telling(&list, backup, &options, order, &|_, _| {}, &stop).unwrap();
    assert!(again.full && went(&again).is_empty(), "{again:?}");
}

/// A file over 4 GB with no room for it: the drive's full, not a FAT32 one that can't hold it.
#[test]
fn a_huge_file_that_doesnt_fit_isnt_blamed_on_the_drives_kind() {
    let root = fixtures("backup-copy-huge");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    fs::create_dir_all(&music).unwrap();
    fs::File::create(music.join("Huge.wav")).unwrap().set_len(5 << 30).unwrap();
    let stop = AtomicBool::new(false);
    let room = Room::new(0, || Some(1 << 30));
    let order = Order { stages: None, room: Some(&room) };
    let list = files(&music, &stop).unwrap();
    let report = run_telling(&list, &backup, &Options::new("2026-12-22 10.00"), order, &|_, _| {}, &stop).unwrap();
    assert!(report.full && report.lines[0].outcome == Outcome::NotReached, "{report:?}");
}

/// A record that doesn't fit leaves no half of one, and the one before stays.
#[test]
fn a_record_that_doesnt_fit_leaves_no_half_of_one() {
    let root = fixtures("backup-record-full");
    let Some(drive) = SmallDrive::mount(&root.join("drive"), 256) else { return };
    let backup = &drive.at;
    let entry = |n: u32| Entry { path: format!("I/{n:0200}.wav"), size: 1, time: 1, copy_time: 1, hash: [n as u8; 32] };
    let mut record = Record::default();
    record.set(entry(0).path, entry(0));
    record.save(backup).unwrap();
    let before = fs::read(backup.join(".mo-backup/record.tsv")).unwrap();
    for n in 1..2000 {
        record.set(entry(n).path, entry(n));
    }
    assert_eq!(record.save(backup).unwrap_err().kind(), std::io::ErrorKind::StorageFull);
    let left = files(backup, &AtomicBool::new(false)).unwrap();
    assert_eq!(left.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), [backup.join(".mo-backup/record.tsv")]);
    assert_eq!(fs::read(&left[0].path).unwrap(), before);
}
