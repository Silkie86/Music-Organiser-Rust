//! Changing between plain folders and a zip per song: the other format's copies go to Older versions, only once the new
//! ones are there. On folders made in the test build's own fixtures folder under fixed names.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use mo_backup::copy::{OLDER_VERSIONS, Options, Outcome, run};
use mo_backup::gone::Holdings;
use mo_backup::pack::Packer;
use mo_backup::plan::place_on_backup;
use mo_backup::switch::{Switched, also_plain, plain_to_older, zips_to_older};
use mo_space::size::files;

fn fixtures(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    let when = SystemTime::now() - Duration::from_secs(1000);
    fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

fn older(backup: &Path, stamp: &str, path: &Path) -> PathBuf {
    let place = place_on_backup(backup, path).unwrap();
    backup.join(OLDER_VERSIONS).join(stamp).join(place.strip_prefix(backup).unwrap())
}

#[test]
fn plain_copies_go_to_older_versions_once_their_song_is_zipped() {
    let root = fixtures("backup-switch-to-zips");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let (save, touched, kick) = (music.join("Song/A.flp"), music.join("Song/B.flp"), music.join("Kick.wav"));
    write(&save, b"FLhd one");
    write(&touched, b"FLhd two");
    write(&kick, b"kick");
    let stop = AtomicBool::new(false);
    let options = Options::new("2026-12-22 10.00");
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    // Changed on the backup by hand: not the app's copy any more.
    let by_hand = place_on_backup(&backup, &touched).unwrap();
    fs::write(&by_hand, b"by hand").unwrap();
    let zipped = [save.as_path(), touched.as_path()];
    Packer::new(&backup).unwrap().pack_song(&[save.clone(), touched.clone()], "Song.zip", 1, &stop).unwrap();

    let mut holdings = Holdings::default();
    holdings.refresh(&backup, &stop).unwrap();
    assert_eq!(also_plain(&backup, &zipped, &holdings), [0, 1]);
    let done = plain_to_older(&backup, &zipped, &options, &stop).unwrap();
    assert_eq!(done, Switched { moved: 1, bytes: 8, left: 1 });
    assert_eq!(fs::read(older(&backup, "2026-12-22 10.00", &save)).unwrap(), b"FLhd one");
    assert!(!place_on_backup(&backup, &save).unwrap().exists());
    assert_eq!(fs::read(&by_hand).unwrap(), b"by hand");
    assert!(place_on_backup(&backup, &kick).unwrap().exists(), "a sample stays");
    // The record forgot it, so the next look has nothing more to move but the one changed by hand.
    holdings.refresh(&backup, &stop).unwrap();
    assert_eq!(also_plain(&backup, &zipped, &holdings), [1]);
    // And back to plain folders, it's copied again.
    let report = run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    let line = report.lines.iter().find(|l| l.source == save).unwrap();
    assert_eq!(line.outcome, Outcome::New);
}

#[test]
fn a_songs_zip_goes_to_older_versions_and_loses_nothing() {
    let root = fixtures("backup-switch-to-folders");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let (save, gone, other) = (music.join("Song/A.flp"), music.join("Song/Gone.flp"), music.join("Other/O.flp"));
    write(&save, b"FLhd one");
    write(&gone, b"FLhd gone");
    write(&other, b"FLhd other");
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    packer.pack_song(&[save.clone(), gone.clone()], "Song.zip", 1, &stop).unwrap();
    packer.pack_song(std::slice::from_ref(&other), "Other.zip", 2, &stop).unwrap();
    let zip = fs::read(backup.join("Songs/Song.zip")).unwrap();
    fs::remove_file(&gone).unwrap();
    let options = Options::new("2026-12-22 11.00");
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();

    // Only song 1 goes now ("Other" is unticked, say): its zip moves, the other stays.
    let done = zips_to_older(&backup, &HashSet::from([1]), &options, None, &stop).unwrap();
    assert_eq!((done.moved, done.left), (1, 0));
    assert!(!backup.join("Songs/Song.zip").exists() && backup.join("Songs/Other.zip").exists());
    assert_eq!(fs::read(backup.join(OLDER_VERSIONS).join("2026-12-22 11.00/Songs/Song.zip")).unwrap(), zip);
    // The save only the zip had is a plain file now, and the backup's record knows it: it's still found as gone.
    let place = place_on_backup(&backup, &gone).unwrap();
    assert_eq!(fs::read(&place).unwrap(), b"FLhd gone");
    let mut holdings = Holdings::default();
    let listed = mo_backup::plan::Listed::default();
    let found = mo_backup::gone::find(&backup, &[&save, &other], &[], &listed, &mut holdings, &stop).unwrap();
    // By its place on the backup: a test folder's path can be written two ways on Windows.
    assert_eq!(found.iter().map(|g| place_on_backup(&backup, &g.was)).collect::<Vec<_>>(), [Some(place)]);
}

#[test]
fn a_zip_stays_when_something_is_in_the_way_of_what_only_it_has() {
    let root = fixtures("backup-switch-in-the-way");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let save = music.join("Song/A.flp");
    write(&save, b"FLhd one");
    let stop = AtomicBool::new(false);
    Packer::new(&backup).unwrap().pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    let place = place_on_backup(&backup, &save).unwrap();
    write(&place, b"something else");
    let options = Options::new("2026-12-22 11.00");
    let songs = HashSet::from([1]);
    assert_eq!(
        zips_to_older(&backup, &songs, &options, None, &stop).unwrap(),
        Switched { moved: 0, bytes: 0, left: 1 }
    );
    assert_eq!(fs::read(&place).unwrap(), b"something else");
    assert!(backup.join("Songs/Song.zip").exists());
    // The same bytes there, only not recorded (a run cut off at the wrong moment): taken as its copy.
    write(&place, b"FLhd one");
    assert_eq!(zips_to_older(&backup, &songs, &options, None, &stop).unwrap().moved, 1);
    assert!(!backup.join("Songs").exists(), "the empty folder went");
    // Damaged where it keeps something only it has: it stays as it is.
    let noise: Vec<u8> = (0..3000u32)
        .scan(7u32, |x, _| {
            *x ^= *x << 13;
            *x ^= *x >> 17;
            *x ^= *x << 5;
            Some((*x >> 8) as u8)
        })
        .collect();
    let lost = music.join("Song/Lost.dat");
    write(&lost, &noise);
    Packer::new(&backup).unwrap().pack_song(std::slice::from_ref(&lost), "Song.zip", 1, &stop).unwrap();
    let zip = backup.join("Songs/Song.zip");
    let mut bytes = fs::read(&zip).unwrap();
    bytes[1500] ^= 1;
    fs::write(&zip, &bytes).unwrap();
    assert_eq!(zips_to_older(&backup, &songs, &options, None, &stop).unwrap().left, 1);
    assert_eq!(fs::read(&zip).unwrap(), bytes);
    assert!(!place_on_backup(&backup, &lost).unwrap().exists());
}

/// Folders, then zips, then folders again: a save gone from your folders whose newest version is in the zip, with an
/// older plain copy left from the first time, ends up in its place as the newest one, and the older one in Older
/// versions. A copy that's what your folders have now stays, however old.
#[test]
fn the_newest_version_of_a_gone_save_takes_its_place_back() {
    let root = fixtures("backup-switch-twice");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let dated = |path: &Path, bytes: &[u8], secs_ago: u64| {
        write(path, bytes);
        let when = SystemTime::now() - Duration::from_secs(secs_ago);
        fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    };
    let (gone, back, on) = (music.join("Song/Gone.flp"), music.join("Song/Back.flp"), music.join("Song/On.flp"));
    let all = [&gone, &back, &on];
    let stop = AtomicBool::new(false);
    let options = Options::new("2026-12-22 11.00");
    all.iter().for_each(|p| dated(p, b"FLhd one", 9000));
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    all.iter().for_each(|p| dated(p, b"FLhd two!", 5000));
    Packer::new(&backup).unwrap().pack_song(&all.map(Clone::clone), "Song.zip", 1, &stop).unwrap();
    // One is deleted, one put back as it was at first, and one worked on: that one's plain copy is newer than the zip's.
    fs::remove_file(&gone).unwrap();
    let first = fs::metadata(place_on_backup(&backup, &back).unwrap()).unwrap().modified().unwrap();
    write(&back, b"FLhd one");
    fs::File::options().write(true).open(&back).unwrap().set_modified(first).unwrap();
    dated(&on, b"FLhd three", 100);
    run(&files(&music, &stop).unwrap(), &backup, &options, &stop).unwrap();
    let _ = fs::remove_dir_all(backup.join(OLDER_VERSIONS));

    let done = zips_to_older(&backup, &HashSet::from([1]), &options, None, &stop).unwrap();
    assert_eq!((done.moved, done.left), (1, 0));
    let there = |p: &Path| fs::read(place_on_backup(&backup, p).unwrap()).unwrap();
    assert_eq!((there(&gone), there(&back)), (b"FLhd two!".to_vec(), b"FLhd one".to_vec()));
    assert_eq!(there(&on), b"FLhd three");
    assert_eq!(fs::read(older(&backup, "2026-12-22 11.00", &gone)).unwrap(), b"FLhd one");
    // The record has it as it is: a look finds the newest version, not the one before.
    let mut holdings = Holdings::default();
    let listed = mo_backup::plan::Listed::default();
    let found = mo_backup::gone::find(&backup, &[&back, &on], &[], &listed, &mut holdings, &stop).unwrap();
    let what: Vec<_> = found.iter().map(|g| (place_on_backup(&backup, &g.was), g.size)).collect();
    assert_eq!(what, [(place_on_backup(&backup, &gone), 9)]);
}
