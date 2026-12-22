//! Getting a song back from the backup, on folders made in the test build's own fixtures folder under fixed names.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use mo_backup::copy::{Options, run};
use mo_backup::get_back::{
    At, CantGetBack, GotBack, Saved, Wanted, bytes_of, find_files, get_back, is_notes, saves_of, sweep,
};
use mo_backup::gone::Holdings;
use mo_backup::older;
use mo_backup::pack::Packer;
use mo_backup::plan::place_on_backup;
use mo_space::size::files;

mod small_drive;
use small_drive::SmallDrive;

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

fn tree(dir: &Path) -> Vec<String> {
    let all = files(dir, &AtomicBool::new(false)).unwrap();
    let mut all: Vec<String> =
        all.into_iter().map(|f| f.path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
    all.sort();
    all
}

/// What the backup says of song 1, whose saves are all in this folder.
fn saves(backup: &Path, song: &Path) -> Vec<Saved> {
    let stop = AtomicBool::new(false);
    let mut holdings = Holdings::default();
    holdings.refresh(backup, &stop).unwrap();
    let kept = older::read(backup, &stop).unwrap();
    // As the library knows them: "Song_2 (2).flp" is no save of it, but a name the backup gave.
    // Told by its place on the backup, as a test folder's path can be written two ways on Windows.
    let at = |p: &Path| place_on_backup(backup, p);
    let known = |p: &Path| (p.parent().and_then(at) == at(song) && !p.to_string_lossy().contains('(')).then_some(true);
    saves_of(backup, &known, &|zip| zip.song == Some(1), &holdings, &kept)
}

/// Gets one save back with these samples, into `to`.
fn back(backup: &Path, save: &Saved, samples: &[PathBuf], to: &Path, notes: &Path) -> Result<GotBack, CantGetBack> {
    let mut holdings = Holdings::default();
    holdings.refresh(backup, &AtomicBool::new(false)).unwrap();
    let files: Vec<(PathBuf, At, u64, i128)> = samples
        .iter()
        .zip(find_files(backup, 1, samples, &holdings))
        .filter_map(|(was, at)| at.map(|(at, size, time)| (was.clone(), at, size, time)))
        .collect();
    let wanted = Wanted { title: "Night: Drive", save, files: &files, to };
    get_back(wanted, backup, notes, None, &|_, _| {}, &AtomicBool::new(false))
}

struct Fixture {
    root: PathBuf,
    song: PathBuf,
    backup: PathBuf,
    to: PathBuf,
    notes: PathBuf,
}

fn fixture(name: &str) -> Fixture {
    let root = fixtures(name);
    let f = Fixture {
        song: root.join("music/Song"),
        backup: root.join("backup"),
        to: root.join("projects"),
        notes: root.join("app"),
        root,
    };
    for d in [&f.backup, &f.to, &f.notes] {
        fs::create_dir_all(d).unwrap();
    }
    f
}

#[test]
fn every_save_on_the_backup_is_listed_once_newest_first() {
    let f = fixture("backup-get-back-list");
    let stop = AtomicBool::new(false);
    let (one, two) = (f.song.join("Song_1.flp"), f.song.join("Song_2.flp"));
    write(&one, b"FLhd 1", 5000);
    write(&two, b"FLhd 2", 4000);
    write(&f.root.join("music/Other/Other.flp"), b"FLhd other", 100);
    let list = || files(&f.root.join("music"), &stop).unwrap();
    run(&list(), &f.backup, &Options::new("2026-12-20 10.00"), &stop).unwrap();
    // Saved over twice within one run's stamp: the second older version has a number after its name.
    for (text, ago) in [(b"FLhd 2b", 3000), (b"FLhd 2c", 2000)] {
        write(&two, text, ago);
        run(&list(), &f.backup, &Options::new("2026-12-21 10.00"), &stop).unwrap();
    }
    // The zip has the same first save, and an older one gone from the folders, and one more was saved over in it.
    let gone = f.song.join("Song_0.flp");
    write(&gone, b"FLhd 0", 9000);
    let packer = Packer::new(&f.backup).unwrap().keeping_older(Options::new("2026-12-22 10.00"));
    packer.pack_song(&[one.clone(), gone.clone()], "Song.zip", 1, &stop).unwrap();
    fs::remove_file(&gone).unwrap();
    let found = saves(&f.backup, &f.song);
    let what: Vec<(String, u64, bool)> =
        found.iter().map(|s| (s.was.file_name().unwrap().to_string_lossy().into_owned(), s.size, s.older)).collect();
    let want = [
        ("Song_2.flp", 7, false),
        ("Song_2.flp", 7, true),
        ("Song_2.flp", 6, true),
        ("Song_1.flp", 6, false),
        ("Song_0.flp", 6, false),
    ];
    assert_eq!(what, want.map(|(n, s, o)| (n.to_owned(), s, o)));
    assert!(matches!(&found[4].at, At::Zip { inside, .. } if inside.ends_with("Song_0.flp")));
}

/// FIXES2#0: a library made anew numbers its songs afresh, so a zip can name a song that isn't its own any more.
#[test]
fn a_songs_saves_are_found_in_a_zip_that_names_another_song() {
    let f = fixture("backup-get-back-other-zip");
    let stop = AtomicBool::new(false);
    let (one, two) = (f.song.join("Song_1.flp"), f.root.join("music/Other/Other_1.flp"));
    let lost = f.root.join("music/Lost/Lost.flp");
    write(&one, b"FLhd 1", 5000);
    write(&two, b"FLhd other", 4000);
    write(&lost, b"FLhd lost", 3000);
    let packer = Packer::new(&f.backup).unwrap();
    packer.pack_song(&[one.clone(), two.clone(), lost.clone()], "Song.zip", 7, &stop).unwrap();
    let mut holdings = Holdings::default();
    holdings.refresh(&f.backup, &stop).unwrap();
    let kept = older::read(&f.backup, &stop).unwrap();
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    let whose = |p: &Path| match name(p).as_str() {
        "Song_1.flp" => Some(true),
        "Other_1.flp" => Some(false),
        _ => None,
    };
    let found = |its_zip: bool| -> Vec<String> {
        saves_of(&f.backup, &whose, &|_| its_zip, &holdings, &kept).into_iter().map(|s| name(&s.was)).collect()
    };
    assert_eq!(found(false), ["Song_1.flp"], "by what's known of each save, whatever the zip says");
    assert_eq!(found(true), ["Lost.flp", "Song_1.flp"], "and what nobody knows in the song's own zip");
    // What the backup holds, for telling whose it is; and a save read where it lies.
    let mut held: Vec<(String, u64)> = holdings.saves().into_iter().map(|s| (name(&s.was), s.size)).collect();
    held.sort();
    assert_eq!(held, [("Lost.flp", 9), ("Other_1.flp", 10), ("Song_1.flp", 6)].map(|(n, s)| (n.to_owned(), s)));
    assert!(holdings.saves().iter().all(|s| s.zip.is_some_and(|z| z.song == Some(7))) && !holdings.is_empty());
    let save = &saves_of(&f.backup, &whose, &|_| false, &holdings, &kept)[0];
    assert_eq!(bytes_of(&save.at, save.size).unwrap(), b"FLhd 1");
    assert!(bytes_of(&save.at, save.size - 1).is_err(), "more in it than the list says");
}

#[test]
fn a_save_comes_back_with_its_samples_into_a_new_folder() {
    let f = fixture("backup-get-back");
    let stop = AtomicBool::new(false);
    let save = f.song.join("Song.bwproject");
    // One in the project's own folder, two of one name from elsewhere, and one the backup never had.
    let own = f.song.join("samples/drums/Kick.wav");
    let (a, b) = (f.root.join("music/Pack A/Snare.wav"), f.root.join("music/Pack B/Snare.wav"));
    write(&save, b"BtWg0001", 5000);
    write(&own, b"own kick", 6000);
    write(&a, b"snare a", 6000);
    write(&b, b"snare b!", 6000);
    run(&files(&f.root.join("music"), &stop).unwrap(), &f.backup, &Options::new("2026-12-20 10.00"), &stop).unwrap();
    let before = (tree(&f.root.join("music")), tree(&f.backup));
    // The project still names one by the drive letter it had on another PC: found by its name and folder.
    let moved = PathBuf::from("/old drive/Pack B/Snare.wav");
    let samples = [own.clone(), a.clone(), moved, f.root.join("music/Never.wav")];
    let found = saves(&f.backup, &f.song);
    let got = back(&f.backup, &found[0], &samples, &f.to, &f.notes).unwrap();
    assert_eq!(got.folder, f.to.join("Night_ Drive (from backup)"));
    assert_eq!((got.samples, got.bytes, got.lost.len()), (3, 31, 0));
    // In small letters: "Samples" is the project's own "samples" on a drive that ignores letter case, a folder beside it on
    // one that doesn't.
    let mut there: Vec<String> = tree(&got.folder).iter().map(|f| f.to_lowercase()).collect();
    there.sort();
    assert_eq!(there, ["samples/drums/kick.wav", "samples/snare (2).wav", "samples/snare.wav", "song.bwproject"]);
    assert_eq!(fs::read(&got.save).unwrap(), b"BtWg0001");
    assert_eq!(fs::read(got.folder.join("Samples/Snare (2).wav")).unwrap(), b"snare b!");
    let time = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
    let apart = time(&got.save).duration_since(time(&save)).unwrap_or_else(|e| e.duration());
    assert!(apart < Duration::from_millis(1));
    // Again: a folder of its own again, the first one as it was.
    write(&got.save, b"worked on since", 10);
    let again = back(&f.backup, &found[0], &samples, &f.to, &f.notes).unwrap();
    assert_eq!(again.folder, f.to.join("Night_ Drive (from backup) (2)"));
    assert_eq!(fs::read(&got.save).unwrap(), b"worked on since");
    assert_eq!((tree(&f.root.join("music")), tree(&f.backup)), before, "nothing of yours or the backup's changed");
    assert_eq!(fs::read_dir(&f.notes).unwrap().count(), 0, "its notes went");
    // Never into the backup itself, nor into a folder that isn't there.
    assert!(matches!(back(&f.backup, &found[0], &[], &f.backup, &f.notes), Err(CantGetBack::InsideBackup)));
    assert!(matches!(back(&f.backup, &found[0], &[], &f.root.join("no"), &f.notes), Err(CantGetBack::NoFolder)));
}

#[test]
fn a_song_comes_back_from_its_zip_and_a_damaged_sample_is_named() {
    let f = fixture("backup-get-back-zip");
    let stop = AtomicBool::new(false);
    let (save, kick, hat) = (f.song.join("Song.flp"), f.song.join("Kick.wav"), f.song.join("Hat.wav"));
    write(&save, b"FLhd 1", 5000);
    write(&kick, &[7u8; 5000], 5000);
    write(&hat, &[9u8; 4000], 5000);
    Packer::new(&f.backup).unwrap().pack_song(&[save, kick.clone(), hat.clone()], "Song.zip", 1, &stop).unwrap();
    // A byte of the kick (stored as it is) spoilt on the drive.
    let zip = f.backup.join("Songs/Song.zip");
    let mut bytes = fs::read(&zip).unwrap();
    let at = bytes.windows(100).position(|w| w == [7u8; 100]).unwrap();
    bytes[at + 50] = 8;
    fs::write(&zip, &bytes).unwrap();
    let found = saves(&f.backup, &f.song);
    let got = back(&f.backup, &found[0], &[kick.clone(), hat], &f.to, &f.notes).unwrap();
    assert_eq!(got.lost, [kick]);
    assert_eq!(tree(&got.folder), ["Hat.wav", "Song.flp"]);
    assert_eq!(got.samples, 1);
}

/// A zip made to look like a song's, whose list and files name places outside.
#[test]
fn a_path_in_a_zip_never_leads_out_of_the_new_folder() {
    use std::io::Write;
    let f = fixture("backup-get-back-climb");
    fs::create_dir_all(f.backup.join("Songs")).unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create(f.backup.join("Songs/Evil.zip")).unwrap());
    let climb = "../../../climbed.flp";
    zip.start_file(climb, zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(b"FLhd").unwrap();
    zip.start_file("pack.txt", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(format!("song\t1\n4\t0\t{climb}\n4\t0\t/abs.flp\n").as_bytes()).unwrap();
    zip.finish().unwrap();
    assert!(saves(&f.backup, &f.song).is_empty(), "such a line isn't even read");
    // Even handed one straight: the new folder only gets its last name.
    let at = At::Zip { zip: f.backup.join("Songs/Evil.zip"), inside: climb.to_owned() };
    let save = Saved { at: at.clone(), was: PathBuf::from("/x/../../climbed.flp"), size: 4, time: 0, older: false };
    let files = [(PathBuf::from("/x/../../.."), at, 4, 0)];
    let wanted = Wanted { title: "../up", save: &save, files: &files, to: &f.to };
    let got = get_back(wanted, &f.backup, &f.notes, None, &|_, _| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(got.folder.parent(), Some(f.to.as_path()));
    assert_eq!(tree(&f.to).len(), 2);
    assert_eq!(
        tree(&f.root),
        tree(&f.root)
            .into_iter()
            .filter(|p| p.starts_with("backup/") || p.starts_with("projects/"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn stopped_or_out_of_room_it_leaves_nothing() {
    let f = fixture("backup-get-back-stopped");
    let stop = AtomicBool::new(false);
    let (save, big) = (f.song.join("Song.flp"), f.song.join("Big.wav"));
    write(&save, b"FLhd 1", 5000);
    write(&big, &vec![1u8; 3 << 20], 5000);
    run(&files(&f.song, &stop).unwrap(), &f.backup, &Options::new("2026-12-20 10.00"), &stop).unwrap();
    let found = saves(&f.backup, &f.song);
    let mut holdings = Holdings::default();
    holdings.refresh(&f.backup, &stop).unwrap();
    let (at, size, time) = find_files(&f.backup, 1, std::slice::from_ref(&big), &holdings)[0].clone().unwrap();
    let samples = [(big, at, size, time)];
    let wanted = |to| Wanted { title: "Song", save: &found[0], files: &samples, to };
    // Stopped half way through the sample.
    let halfway = |done: u64, _: u64| {
        if done > 1 << 20 {
            stop.store(true, Ordering::Relaxed);
        }
    };
    let ended = get_back(wanted(&f.to), &f.backup, &f.notes, None, &halfway, &stop);
    assert!(matches!(ended, Err(CantGetBack::Stopped)), "{ended:?}");
    stop.store(false, Ordering::Relaxed);
    let nothing = || (fs::read_dir(&f.to).unwrap().count(), fs::read_dir(&f.notes).unwrap().count());
    assert_eq!(nothing(), (0, 0));
    // Told before anything is copied when there isn't room.
    let short = get_back(wanted(&f.to), &f.backup, &f.notes, Some(1 << 20), &|_, _| {}, &stop);
    assert!(matches!(short, Err(CantGetBack::NoRoom { short }) if short == (3 << 20) + 6 + (64 << 20) - (1 << 20)));
    assert_eq!(nothing(), (0, 0));
    // A drive that fills up all the same.
    if let Some(small) = SmallDrive::mount(&f.root.join("small"), 1024) {
        let full = get_back(wanted(&small.at), &f.backup, &f.notes, None, &|_, _| {}, &stop);
        let is_full = |e: &std::io::Error| e.kind() == std::io::ErrorKind::StorageFull;
        assert!(matches!(&full, Err(CantGetBack::Failed(e)) if is_full(e)), "{full:?}");
        assert_eq!(fs::read_dir(&small.at).unwrap().count(), 0);
        assert_eq!(nothing(), (0, 0));
    }
}

#[test]
fn a_backup_drive_pulled_out_part_way_ends_it() {
    let f = fixture("backup-get-back-pulled");
    let stop = AtomicBool::new(false);
    let Some(drive) = SmallDrive::mount(&f.root.join("drive"), 8192) else { return };
    let save = f.song.join("Song.flp");
    let samples: Vec<PathBuf> = (0..3).map(|i| f.song.join(format!("{i}.wav"))).collect();
    write(&save, b"FLhd 1", 5000);
    samples.iter().for_each(|s| write(s, &[5u8; 9000], 5000));
    run(&files(&f.song, &stop).unwrap(), &drive.at, &Options::new("2026-12-20 10.00"), &stop).unwrap();
    let found = saves(&drive.at, &f.song);
    let mut holdings = Holdings::default();
    holdings.refresh(&drive.at, &stop).unwrap();
    let at = find_files(&drive.at, 1, &samples, &holdings);
    let list: Vec<_> = samples.iter().zip(at).map(|(s, a)| a.map(|(a, n, t)| (s.clone(), a, n, t)).unwrap()).collect();
    let pulled = AtomicBool::new(false);
    let pull = |done: u64, _: u64| {
        if done > 9000 && !pulled.swap(true, Ordering::Relaxed) {
            drive.pull_out();
        }
    };
    let wanted = Wanted { title: "Song", save: &found[0], files: &list, to: &f.to };
    let ended = get_back(wanted, &drive.at, &f.notes, None, &pull, &stop);
    assert!(matches!(ended, Err(CantGetBack::BackupGone)), "{ended:?}");
    assert_eq!(fs::read_dir(&f.to).unwrap().count(), 0);
}

const HOUR: Duration = Duration::from_secs(60 * 60);

#[test]
fn what_a_cut_off_one_left_is_cleared_at_the_next_start() {
    let f = fixture("backup-get-back-sweep");
    let half = f.to.join("Song (from backup).mo-part");
    let outside = f.root.join("outside");
    write(&half.join("Song.flp"), b"FLhd", 10);
    write(&half.join("Samples/Kick.wav"), b"kick", 10);
    write(&outside.join("Keep.wav"), b"keep", 10);
    let notes = f.notes.join("backup-get-back-123-0.txt");
    let text = format!(
        "folder\t{}\nfile\tSong.flp\nfile\tSamples/Kick.wav\nfile\t../../outside/Keep.wav\nfile\tLink/Keep.wav\n",
        half.display()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, half.join("Link")).unwrap();
    // One still under way (its notes were touched a moment ago) is left alone.
    write(&notes, text.as_bytes(), 60);
    sweep(&f.notes, HOUR);
    assert!(half.join("Song.flp").exists() && notes.exists());
    write(&notes, text.as_bytes(), 2 * 60 * 60);
    sweep(&f.notes, HOUR);
    assert!(outside.join("Keep.wav").exists(), "never outside it, nor through a link");
    assert!(!half.join("Song.flp").exists() && !half.join("Samples").exists());
    #[cfg(unix)]
    {
        assert!(half.join("Link").symlink_metadata().is_ok() && notes.exists(), "what it didn't make stays");
        fs::remove_file(half.join("Link")).unwrap();
        write(&notes, text.as_bytes(), 2 * 60 * 60);
        sweep(&f.notes, HOUR);
    }
    assert!(!half.exists() && !notes.exists());
    // A folder that isn't one of the app's half-done ones is never touched, whatever the notes say.
    let mine = f.to.join("Mine");
    write(&mine.join("Song.flp"), b"FLhd", 10);
    write(&notes, format!("folder\t{}\nfile\tSong.flp\n", mine.display()).as_bytes(), 2 * 60 * 60);
    sweep(&f.notes, HOUR);
    assert!(mine.join("Song.flp").exists() && !notes.exists());
    for (name, is) in [
        ("backup-get-back-1-2.txt", true),
        ("backup-get-back-1.txt", false),
        ("backup-get-back-1-2.txt.bak", false),
        ("backup-get-back-a-2.txt", false),
    ] {
        assert_eq!(is_notes(name), is, "{name}");
    }
}

/// A plain copy that went bad on the backup (a drive that's failing is just when this is used) isn't given back as good:
/// the backup's record knows what its bytes were. A newer copy the record doesn't know of is given back, and named.
#[test]
fn a_plain_copy_that_went_bad_is_told() {
    let f = fixture("backup-get-back-rot");
    let stop = AtomicBool::new(false);
    let (save, kick, hat) = (f.song.join("Song.flp"), f.song.join("Kick.wav"), f.song.join("Hat.wav"));
    write(&save, b"FLhd 1", 5000);
    write(&kick, b"kick kick", 5000);
    write(&hat, b"hat", 5000);
    run(&files(&f.root.join("music"), &stop).unwrap(), &f.backup, &Options::new("2026-12-20 10.00"), &stop).unwrap();
    let place = |p: &Path| mo_backup::plan::place_on_backup(&f.backup, p).unwrap();
    // Changed as a bad drive does it: the time stays.
    let spoil = |p: &Path, bytes: &[u8]| {
        let time = fs::metadata(place(p)).unwrap().modified().unwrap();
        fs::write(place(p), bytes).unwrap();
        fs::File::options().write(true).open(place(p)).unwrap().set_modified(time).unwrap();
    };
    let found = saves(&f.backup, &f.song);
    let samples = [kick.clone(), hat.clone()];
    // One letter of the sample, then only half of it there.
    for bad in [&b"kick kicK"[..], b"kick"] {
        spoil(&kick, bad);
        let got = back(&f.backup, &found[0], &samples, &f.to, &f.notes).unwrap();
        assert_eq!((got.samples, got.bytes, &got.lost), (1, 9, &vec![kick.clone()]));
        assert_eq!(tree(&got.folder), ["Hat.wav", "Song.flp"]);
    }
    // Written since, by a run that was cut off before it noted it.
    write(&place(&kick), b"a new kick", 10);
    let got = back(&f.backup, &found[0], &samples, &f.to, &f.notes).unwrap();
    assert_eq!((got.samples, got.bytes, got.lost.len(), &got.unsure), (2, 19, 0, &vec![kick]));
    assert_eq!(fs::read(got.folder.join("Kick.wav")).unwrap(), b"a new kick");
    let apart = fs::metadata(got.folder.join("Kick.wav")).unwrap().modified().unwrap().elapsed().unwrap();
    assert!(apart < Duration::from_secs(100), "with its own time");
    // The save itself: another has to be picked, and nothing's left of this one.
    let before = fs::read_dir(&f.to).unwrap().count();
    spoil(&save, b"FLhd 2");
    assert!(matches!(back(&f.backup, &found[0], &samples, &f.to, &f.notes), Err(CantGetBack::SaveDamaged)));
    assert_eq!(fs::read_dir(&f.to).unwrap().count(), before);
}
