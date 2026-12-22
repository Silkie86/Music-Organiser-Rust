//! The backup screen's work from start to end, on folders and a small library made in the test build's own folder:
//! never a real music folder or drive.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use mo_app::backup::{Choices, Format, Prepared, Settings, There, prepare_on, run, run_on};
use mo_backup::folders::{Folder, Mode};
use mo_backup::pack::SONGS;
use mo_backup::plan::{LeftOut, Level};
use mo_library::Library;
use mo_space::folder_move::{Drives, SystemDrives};
use mo_space::prints::Prints;
use rusqlite::Connection;

#[path = "../../mo-backup/tests/small_drive/mod.rs"]
mod small_drive;
use small_drive::SmallDrive;

fn fixtures(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// The backup on another drive than everything else, with this much room left (`None`: can't be told). The test folders
/// are all on one.
struct Elsewhere {
    free: Option<u64>,
}

impl Drives for Elsewhere {
    fn same(&self, _: &Path, _: &Path) -> bool {
        false
    }
    fn free(&self, _: &Path) -> Option<u64> {
        self.free
    }
}

fn prepare(lib: &Library, settings: &Settings, prints: Option<&Prints>, stop: &AtomicBool) -> Result<Prepared, String> {
    prepare_on(lib, settings, prints, &Elsewhere { free: None }, stop)
}

/// The same place however it's written: a test folder's path starts with `\\?\` on Windows, and one read from the backup
/// doesn't.
fn same_place(a: &Path, b: &Path) -> bool {
    mo_space::key(&a.to_string_lossy()) == mo_space::key(&b.to_string_lossy())
}

/// Where the first song's newest save is.
fn newest_of(prepared: &Prepared) -> &Path {
    &prepared.plan.copy[prepared.picks[0].newest_at.unwrap()].path
}

/// What goes, by the ticks.
fn going<'a>(prepared: &'a Prepared, settings: &Settings) -> Vec<&'a Path> {
    Choices::of(prepared, settings).going().map(|i| prepared.plan.copy[i].path.as_path()).collect()
}

/// The files the first song's zip holds.
fn in_zip(prepared: &Prepared) -> Vec<&Path> {
    prepared.songs[0].files.iter().map(|&i| prepared.plan.copy[i].path.as_path()).collect()
}

fn library(dir: &Path, save1: &Path, save2: &Path, kick: &Path) -> Library {
    let db = dir.join("library.db");
    let c = Connection::open(&db).unwrap();
    let folder = save1.parent().unwrap().display().to_string();
    c.execute_batch(
        "CREATE TABLE song_choices (kind TEXT, a TEXT, b TEXT, PRIMARY KEY (kind, a));
         CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE, name TEXT NOT NULL,
             daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, file_missing INTEGER DEFAULT 0);
         CREATE TABLE samples (project_id INTEGER, path TEXT, found INTEGER);",
    )
    .unwrap();
    c.execute(
        "INSERT INTO projects (id, path, name, daw, folder, size, mtime) VALUES (1, ?1, 'Song', 'FL Studio', ?3, 5, 1700000000),
             (2, ?2, 'Song_2', 'FL Studio', ?3, 5, 1750000000)",
        rusqlite::params![save1.display().to_string(), save2.display().to_string(), folder],
    )
    .unwrap();
    c.execute("INSERT INTO samples (project_id, path, found) VALUES (2, ?1, 1)", [kick.display().to_string()]).unwrap();
    drop(c);
    Library::open_read_only(&db).unwrap()
}

#[test]
fn a_song_goes_with_the_sample_it_uses_from_outside_the_folders() {
    let root = fixtures("backup-screen");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let kick = root.join("elsewhere").join("Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    // A preset no song owns.
    let preset = music.join("Presets").join("Lead.fxp");
    write(&preset, b"preset");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);

    let mut settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![
            Folder { path: music.clone(), mode: Mode::Slimmed },
            Folder { path: root.join("unplugged"), mode: Mode::Whole },
        ],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    // The song's folder is measured from the walk of the folders, not walked again (the whole-app review of 19 Nov,
    // SB-3).
    assert_eq!(prepared.from_walk, 1);
    let going: Vec<&Path> = prepared.plan.copy.iter().map(|f| f.path.as_path()).collect();
    assert!(going.contains(&kick.as_path()), "the sample the song uses goes, though its folder isn't on the list");
    assert!(going.contains(&save1.as_path()) && going.contains(&save2.as_path()));
    assert_eq!(prepared.missing, vec![root.join("unplugged")]);
    assert_eq!(prepared.songs.len(), 1);

    let ran = run(&prepared, &settings, &stop, &|_| {});
    let last = &ran.last;
    // The song's newest save went (its id is its first save's).
    assert_eq!(ran.went, vec![(1, prepared.picks[0].newest.unwrap())]);
    assert_eq!(newest_of(&prepared), save2);
    assert!(last.line.starts_with("4 checked · 4 new or changed"), "{}", last.line);
    assert!(!last.ok, "a folder wasn't plugged in");
    assert_eq!(ran.kept_older, 0, "nothing was there to replace");
    let copies = fs::read_dir(&backup).unwrap().count();
    assert!(copies >= 1);

    settings.format = Format::Zips;
    let ran = run(&prepared, &settings, &stop, &|_| {});
    let last = &ran.last;
    assert_eq!(ran.went.len(), 1, "a zipped song went too");
    // The preset is no song's, and the sample is a sound (stored once, shared by every song that uses it): both still
    // go as plain files (up to date from the first run); the song's saves are zipped.
    assert!(last.line.starts_with("3 checked · 1 new or changed"), "{}", last.line);
    // Their plain copies from the format before went to Older versions, now that they're safe in the zip (BK-7).
    assert!(last.line.contains("the copies in the format before are in Older versions"), "{}", last.line);
    assert_eq!(ran.kept_older, 2);
    assert!(!mo_backup::plan::place_on_backup(&backup, &save2).unwrap().exists());
    assert!(in_zip(&prepared).iter().all(|f| !f.ends_with("Kick.wav")), "the sample isn't in the song's zip");
    let zips: Vec<_> = fs::read_dir(backup.join(SONGS)).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(zips.len(), 1);

    // The preset changes: the copy it replaces is kept in Older versions, and the run says so (the Older versions
    // card is read again only then).
    write(&preset, b"preset, changed");
    settings.format = Format::Folders;
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.last.line.starts_with("4 checked · 3 new or changed"), "{}", ran.last.line);
    // The preset it replaced, and the song's zip: its saves are plain files again.
    assert_eq!(ran.kept_older, 2);
    assert!(!backup.join(SONGS).exists());
    assert_eq!(fs::read(mo_backup::plan::place_on_backup(&backup, &save2).unwrap()).unwrap(), b"save2");
}

#[test]
fn a_save_the_kept_prints_call_a_copy_is_read_again_before_the_plan_leaves_it_out() {
    // The plan leaves a save that's the same as another out of the backup. Its kept print is only as good as the
    // save's size and time, which a save written again can keep (a tool that puts the time back).
    let root = fixtures("backup-screen-same-save");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let kick = root.join("elsewhere").join("Kick.wav");
    write(&save1, b"same!");
    write(&save2, b"same!");
    write(&kick, b"kick");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let settings = Settings {
        drive: Some(backup),
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prints = Prints::default();
    let left_out = || -> Vec<(PathBuf, LeftOut)> {
        let prepared = prepare(&lib, &settings, Some(&prints), &stop).unwrap();
        prepared.plan.left_out.into_iter().map(|s| (s.file.path, s.why)).collect()
    };
    // The older of the two is the copy: the save the song opens stays.
    assert_eq!(left_out(), [(save1.clone(), LeftOut::SameSave)]);
    let when = fs::metadata(&save1).unwrap().modified().unwrap();
    write(&save1, b"diff!");
    fs::File::options().write(true).open(&save1).unwrap().set_modified(when).unwrap();
    assert!(left_out().is_empty(), "read again, it isn't a copy any more: it goes");
}

#[test]
fn a_song_whose_zip_cant_be_made_still_goes_as_plain_folders() {
    // Review 2026-11-03: when a song's zip failed (a save renamed after the plan was made), none of its files went.
    let root = fixtures("backup-screen-unzipped");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let kick = root.join("elsewhere").join("Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        format: Format::Zips,
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    fs::rename(&save1, music.join("Song").join("Song old.flp")).unwrap();

    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.last.line.contains("1 song went as plain folders"), "{}", ran.last.line);
    assert_eq!(ran.went.len(), 1, "its newest save went");
    assert!(!ran.last.ok, "not as asked, and the renamed save couldn't go");
    assert!(ran.last.line.contains("1 couldn't go"), "{}", ran.last.line);
    for f in [&save2, &kick] {
        let place = mo_backup::plan::place_on_backup(&backup, f).unwrap();
        assert!(place.is_file(), "{} went as a plain file", f.display());
    }
}

/// A folder link, as Windows has them (a junction) or a symbolic link elsewhere.
fn folder_link(target: &Path, at: &Path) {
    #[cfg(windows)]
    junction::create(target, at).unwrap();
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[test]
fn a_sample_named_through_a_link_goes_once_from_where_it_really_is() {
    // Review 2026-11-03: Space moved the samples folder and left a link; projects still name the old place, so each
    // sample went twice (once under each path).
    let root = fixtures("backup-screen-linked-sample");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let moved = root.join("I").join("Samples");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&moved.join("Kick.wav"), b"kick");
    folder_link(&moved, &root.join("Samples"));
    let old_place = root.join("Samples").join("Kick.wav");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &old_place);
    let settings = Settings {
        drive: Some(backup),
        folders: vec![
            Folder { path: music.clone(), mode: Mode::Slimmed },
            Folder { path: moved.clone(), mode: Mode::Slimmed },
        ],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &AtomicBool::new(false)).unwrap();
    let kicks: Vec<&Path> =
        prepared.plan.copy.iter().map(|f| f.path.as_path()).filter(|p| p.ends_with("Kick.wav")).collect();
    assert_eq!(kicks, vec![moved.join("Kick.wav").as_path()]);
    // A sound goes plain, not in the song's zip (once, from where it really is: above).
    assert!(!in_zip(&prepared).iter().any(|f| f.ends_with("Kick.wav")), "{:?}", in_zip(&prepared));
}

#[test]
fn settings_are_written_whole_and_old_half_written_ones_are_cleared() {
    let root = fixtures("backup-screen-settings-file");
    let path = root.join("backup.txt");
    let left = root.join("backup.txt.mo-part");
    let left_too = root.join("backup.txt.999-0.mo-part");
    let other = root.join("backup-songs.txt.mo-part");
    for p in [&left, &left_too, &other] {
        write(p, b"half");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options().write(true).open(p).unwrap().set_modified(old).unwrap();
    }
    let settings = Settings { drive: Some(root.join("drive")), ..Settings::default() };
    settings.save(&path).unwrap();
    assert_eq!(Settings::load(&path), settings);
    assert!(!left.exists() && !left_too.exists(), "this file's leftovers are cleared");
    assert!(other.exists(), "another file's are its own");
    let names: Vec<String> =
        fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n.starts_with("backup.txt.") && n.ends_with(".mo-part")), "{names:?}");
}

#[test]
fn a_sample_named_where_it_really_is_matches_a_listed_link() {
    // The other way round: the folder on the list is the link, and the project names where the sample really is.
    let root = fixtures("backup-screen-listed-link");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let real = root.join("I").join("Samples");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&real.join("Kick.wav"), b"kick");
    let linked = root.join("Samples");
    folder_link(&real, &linked);
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &real.join("Kick.wav"));
    let settings = Settings {
        drive: Some(backup),
        folders: vec![
            Folder { path: music.clone(), mode: Mode::Slimmed },
            Folder { path: linked.clone(), mode: Mode::Slimmed },
        ],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &AtomicBool::new(false)).unwrap();
    let kicks: Vec<&Path> =
        prepared.plan.copy.iter().map(|f| f.path.as_path()).filter(|p| p.ends_with("Kick.wav")).collect();
    assert_eq!(kicks.len(), 1, "{kicks:?}");
}

/// A library in `root` with one song of big FL Studio saves in music/Song: each save's name and when it was written,
/// in seconds after a fixed time, as the library lists it, with its file written. Gives the library, the music folder
/// and the saves' files.
fn one_song(root: &Path, saves: &[(&str, i64)]) -> (Library, PathBuf, Vec<PathBuf>) {
    const BIG: usize = 6 << 20;
    let music = root.join("music");
    let song = music.join("Song");
    let db = root.join("library.db");
    let c = Connection::open(&db).unwrap();
    c.execute_batch(
        "CREATE TABLE song_choices (kind TEXT, a TEXT, b TEXT, PRIMARY KEY (kind, a));
         CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE, name TEXT NOT NULL,
             daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, file_missing INTEGER DEFAULT 0);
         CREATE TABLE samples (project_id INTEGER, path TEXT, found INTEGER);",
    )
    .unwrap();
    let mut files = Vec::new();
    for (id, (name, seconds)) in (1i64..).zip(saves) {
        let path = song.join(format!("{name}.flp"));
        write(&path, &vec![u8::try_from(id).unwrap(); BIG]);
        c.execute(
            "INSERT INTO projects (id, path, name, daw, folder, size, mtime) VALUES (?1, ?2, ?3, 'FL Studio', ?4, ?5, ?6)",
            rusqlite::params![
                id,
                path.display().to_string(),
                name,
                song.display().to_string(),
                BIG as i64,
                1_760_000_000 + seconds
            ],
        )
        .unwrap();
        files.push(path);
    }
    drop(c);
    (Library::open_read_only(&db).unwrap(), music, files)
}

/// What a backup of `music` at `level` takes, to a drive in `root`.
fn backed_up(lib: &Library, root: &Path, music: &Path, level: Level) -> Vec<PathBuf> {
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let settings = Settings {
        drive: Some(backup),
        level,
        folders: vec![Folder { path: music.to_owned(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    prepare(lib, &settings, None, &AtomicBool::new(false)).unwrap().plan.copy.into_iter().map(|f| f.path).collect()
}

#[test]
fn the_save_a_song_opens_goes_even_when_by_time_its_from_the_middle_of_a_sitting() {
    let root = fixtures("backup-screen-opens");
    // Three big saves in one sitting, ten minutes apart. The one the song opens is its highest-numbered one, but its
    // second was saved again after it, so by time alone the third is from the middle of the sitting.
    let (lib, music, saves) = one_song(&root, &[("Song", 0), ("Song_3", 600), ("Song_2", 1200)]);
    let (opens, newest) = (&saves[1], &saves[2]);
    for level in [Level::Slim, Level::Essentials] {
        let going = backed_up(&lib, &root, &music, level);
        assert!(going.contains(opens), "{level:?}: the save the song opens goes");
        assert!(going.contains(newest), "{level:?}: the newest save goes");
    }
}

#[test]
fn a_slim_backup_takes_every_save_a_copy_wrote_at_once() {
    let root = fixtures("backup-screen-copied");
    // A copied folder: the copy wrote the song's four big saves a second apart, so their times can't say which were
    // from the middle of a sitting. Slim leaves out only big saves from the middle of one, so all four go.
    let (lib, music, saves) = one_song(&root, &[("Song", 0), ("Song_2", 1), ("Song_3", 2), ("Song_4", 3)]);
    let going = backed_up(&lib, &root, &music, Level::Slim);
    for save in &saves {
        assert!(going.contains(save), "{} goes", save.display());
    }
}

/// Two songs in `music`: "Song" (two saves, ids 1 and 2) uses `kick` and `only`, and has `snare` from the folders;
/// "Other" (one save, id 3) uses `kick` too, and names a `Pad.wav` where it was on another PC.
fn two_songs(dir: &Path, song: [&Path; 2], other: &Path, kick: &Path, only: &Path, snare: &Path) -> Library {
    let db = dir.join("library.db");
    let c = Connection::open(&db).unwrap();
    c.execute_batch(
        "CREATE TABLE song_choices (kind TEXT, a TEXT, b TEXT, PRIMARY KEY (kind, a));
         CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE, name TEXT NOT NULL,
             daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, file_missing INTEGER DEFAULT 0);
         CREATE TABLE samples (project_id INTEGER, path TEXT, found INTEGER);",
    )
    .unwrap();
    let folder = |p: &Path| p.parent().unwrap().display().to_string();
    let text = |p: &Path| p.display().to_string();
    c.execute(
        "INSERT INTO projects (id, path, name, daw, folder, size, mtime) VALUES
             (1, ?1, 'Song', 'FL Studio', ?2, 5, 1700000000),
             (2, ?3, 'Song_2', 'FL Studio', ?2, 5, 1750000000),
             (3, ?4, 'Other', 'FL Studio', ?5, 5, 1760000000)",
        rusqlite::params![text(song[0]), folder(song[0]), text(song[1]), text(other), folder(other)],
    )
    .unwrap();
    let elsewhere = Path::new("/another pc/Pad.wav");
    for (id, sample) in [(2, kick), (2, only), (2, snare), (3, kick), (3, elsewhere)] {
        c.execute(
            "INSERT INTO samples (project_id, path, found) VALUES (?1, ?2, 1)",
            rusqlite::params![id, text(sample)],
        )
        .unwrap();
    }
    drop(c);
    Library::open_read_only(&db).unwrap()
}

#[test]
fn an_unticked_song_leaves_out_only_what_no_ticked_song_has() {
    use mo_app::backup::{PlanState, SongView, look, new_files, song_list};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-songs-picked");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let bounce = music.join("Song").join("Song bounce.wav");
    let other = music.join("Other").join("Other.flp");
    let snare = music.join("Samples").join("Snare.wav");
    let kick = root.join("elsewhere").join("Kick.wav");
    let only = root.join("elsewhere").join("Only.wav");
    // In the song's own folder: a pad "Other" names by its name, and a preset (not a sound of the song's).
    let pad = music.join("Song").join("Pad.wav");
    let preset = music.join("Song").join("Lead.fxp");
    for (p, b) in [
        (&pad, &b"pad"[..]),
        (&preset, b"preset"),
        (&save1, b"save1"),
        (&save2, b"save2"),
        (&bounce, b"bounce"),
        (&other, b"other"),
        (&snare, b"snare"),
        (&kick, b"kick"),
        (&only, b"only"),
    ] {
        write(p, b);
    }
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = two_songs(&root, [&save1, &save2], &other, &kick, &only, &snare);
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let titles: Vec<&str> = prepared.picks.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, ["Other", "Song"], "every song in the folders, A to Z");
    let now = chrono::Local::now().naive_local();
    let list = song_list(&settings, PlanState::Ready(&prepared), None, None, &SongView::default(), now);
    assert_eq!(list.line, "All 2 songs go");
    assert!(list.all_on);

    // "Song" unticked: its saves, its bounce and the sample only it uses stay out; the sample "Other" uses too, and
    // the one in the folders, still go.
    settings.set_songs([1], false);
    let choices = Choices::of(&prepared, &settings);
    assert_eq!(choices.left_out().count(), 4, "two saves, the bounce and the sample only it uses");
    let going = going(&prepared, &settings);
    for out in [&save1, &save2, &bounce, &only] {
        assert!(!going.contains(&out.as_path()), "{} stays out", out.display());
        assert!(
            choices.left_out().any(|(i, why)| prepared.plan.copy[i].path == *out && why == LeftOut::SongOff),
            "{} is left out as a song you unticked",
            out.display()
        );
    }
    for goes in [&other, &kick, &snare, &pad, &preset] {
        assert!(going.contains(&goes.as_path()), "{} still goes", goes.display());
    }
    let list = song_list(&settings, PlanState::Ready(&prepared), None, None, &SongView::default(), now);
    assert_eq!(list.line, "1 of 2 songs left out");
    assert!(!list.all_on && list.some_on);
    let off = SongView { only_off: true, ..SongView::default() };
    let list = song_list(&settings, PlanState::Ready(&prepared), None, None, &off, now);
    assert_eq!(list.rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Song"]);
    let search = SongView { search: "oth".to_owned(), ..SongView::default() };
    let list = song_list(&settings, PlanState::Ready(&prepared), None, None, &search, now);
    assert_eq!(list.rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Other"]);

    // The run takes only "Other": one zip, and only it counts as backed up.
    settings.format = Format::Zips;
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert_eq!(ran.went.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [3]);
    let zips: Vec<_> = fs::read_dir(backup.join(SONGS)).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(zips.len(), 1, "{zips:?}");
    // The preset in "Song"'s folder went too, as a plain file (the song has no zip): it isn't called new again.
    let news = look(&prepared, &settings, &mut Holdings::default(), &Elsewhere { free: None }, &stop).unwrap();
    assert!(on_backup(&backup, "Lead.fxp"));
    assert_eq!(new_files(&prepared, &settings, &news, 10).0, []);

    // Both unticked: the sample they share stays out too; the one in the folders still goes.
    settings.set_songs([3], false);
    let both_off = self::going(&prepared, &settings);
    assert!(!both_off.contains(&kick.as_path()) && both_off.contains(&snare.as_path()));
    assert!(run(&prepared, &settings, &stop, &|_| {}).went.is_empty());

    // Ticked again, everything goes.
    settings.set_songs([1, 3], true);
    assert_eq!(Choices::of(&prepared, &settings).left_out().count(), 0);
}

/// Whether a file of this name is anywhere on the backup (as a plain file).
fn on_backup(backup: &Path, name: &str) -> bool {
    fn walk(dir: &Path, name: &str) -> bool {
        fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
            let p = e.path();
            if p.is_dir() { walk(&p, name) } else { p.file_name().is_some_and(|n| n == name) }
        })
    }
    walk(backup, name)
}

#[test]
fn a_sample_in_a_folder_thats_off_stays_out_though_a_song_uses_it() {
    // Solomon, 19 Dec 2026: "turning off folders doesn't actually stop them being backed up". A song in a folder
    // that's on used a sample in one that's off, and the sample still went.
    let root = fixtures("backup-screen-off-sample");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let samples = root.join("samples");
    let kick = samples.join("Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    for format in [Format::Folders, Format::Zips] {
        let settings = Settings {
            drive: Some(backup.clone()),
            folders: vec![
                Folder { path: music.clone(), mode: Mode::Slimmed },
                Folder { path: samples.clone(), mode: Mode::Off },
            ],
            format,
            level: Level::Full,
            ..Settings::default()
        };
        let prepared = prepare(&lib, &settings, None, &stop).unwrap();
        assert!(!prepared.plan.copy.iter().any(|f| f.path == kick), "{format:?}: the sample stays out");
        assert!(
            prepared.plan.left_out.iter().any(|s| s.file.path == kick && s.why == LeftOut::FolderOff),
            "{format:?}: and is shown as left out, so nothing is hidden"
        );
        assert!(prepared.plan.copy.iter().any(|f| f.path == save2), "the song itself still goes");
        run(&prepared, &settings, &stop, &|_| {});
        assert!(!on_backup(&backup, "Kick.wav"), "{format:?}: nothing of the folder that's off reaches the drive");
    }
}

#[test]
fn a_sample_in_a_folder_thats_off_stays_out_when_named_through_a_link() {
    // The folder that's off is listed by its link; the project names where the sample really is.
    let root = fixtures("backup-screen-off-linked");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let save2 = music.join("Song").join("Song_2.flp");
    let real = root.join("I").join("Samples");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&real.join("Kick.wav"), b"kick");
    let linked = root.join("Samples");
    folder_link(&real, &linked);
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &real.join("Kick.wav"));
    let settings = Settings {
        drive: Some(backup),
        folders: vec![
            Folder { path: music.clone(), mode: Mode::Slimmed },
            Folder { path: linked.clone(), mode: Mode::Off },
        ],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &AtomicBool::new(false)).unwrap();
    assert!(!prepared.plan.copy.iter().any(|f| f.path.ends_with("Kick.wav")), "{:?}", prepared.plan.copy);
}

#[test]
fn a_save_in_a_folder_thats_off_adds_nothing_to_its_song() {
    // A song with a save in a folder that's on and one in a folder that's off: the one that's off doesn't bring its
    // samples along (the whole-app review of 19 Dec, BK-4).
    let root = fixtures("backup-screen-off-save");
    let music = root.join("music");
    let save1 = music.join("Song").join("Song.flp");
    let old = music.join("Song").join("Old");
    let save2 = old.join("Song_2.flp");
    let kick = old.join("Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    // Only save2 names the kick.
    let lib = library(&root, &save1, &save2, &kick);
    let settings = Settings {
        drive: Some(backup),
        folders: vec![
            Folder { path: music.clone(), mode: Mode::Slimmed },
            Folder { path: old.clone(), mode: Mode::Off },
        ],
        level: Level::Full,
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &AtomicBool::new(false)).unwrap();
    let going: Vec<&Path> = prepared.plan.copy.iter().map(|f| f.path.as_path()).collect();
    assert!(going.contains(&save1.as_path()), "{going:?}");
    assert!(!going.contains(&save2.as_path()) && !going.contains(&kick.as_path()), "{going:?}");
    assert_eq!(prepared.picks.len(), 1);
    assert_eq!(newest_of(&prepared), save1, "the save that's off can't be the song's newest");
}

/// ZA#0: with a zip per song the songs went last, so on a drive that filled up with samples no song was backed up. Now
/// they go first, and a run that ends early says how many did.
#[test]
fn the_songs_go_before_the_samples_on_a_drive_that_fills_up() {
    let root = fixtures("backup-screen-full");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = music.join("Samples/Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    // More than the drive holds.
    write(&kick, &vec![1u8; 3 << 20]);
    let Some(drive) = SmallDrive::mount(&root.join("drive"), 2048) else { return };
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let settings = Settings {
        drive: Some(drive.at.clone()),
        format: Format::Zips,
        folders: vec![Folder { path: music, mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    // One whose room can't be told (or that something else fills meanwhile).
    let ran = run_on(&prepared, &settings, &Elsewhere { free: None }, &stop, &|_| {});
    assert_eq!(ran.last.line, "The backup drive is full · the 1 song's saves are on it · 3 MB didn't fit");
    assert!(!ran.last.ok && !ran.finished && ran.problems.is_empty());
    assert_eq!(ran.didnt_fit, Some(3 << 20));
    assert_eq!(ran.went.len(), 1, "the song counts as backed up");
    assert!(drive.at.join(SONGS).join("Song.zip").is_file());
    // Nothing half-done is left of the sample.
    assert!(!on_backup(&drive.at, "Kick.wav") && !on_backup(&drive.at, "Kick.wav.mo-part"));
}

/// Bytes that don't get smaller in a zip.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// One song whose zip doesn't fit doesn't keep the saves of the songs after it off the backup.
#[test]
fn a_song_too_big_for_the_drive_doesnt_keep_the_others_out() {
    let root = fixtures("backup-screen-big-song");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let other = music.join("Zz/Other.flp");
    let (kick, only, snare) = (music.join("Samples/Kick.wav"), root.join("Only.wav"), music.join("Samples/Snare.wav"));
    for path in [&save1, &save2, &kick, &only, &snare] {
        write(path, path.file_name().unwrap().as_encoded_bytes());
    }
    // The song worked on last, so it's the first to go.
    write(&other, &noise(3 << 20));
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
        .unwrap();
    let lib = two_songs(&root, [&save1, &save2], &other, &kick, &only, &snare);
    let Some(drive) = SmallDrive::mount(&root.join("drive"), 10 << 10) else { return };
    let stop = AtomicBool::new(false);
    let settings = Settings {
        drive: Some(drive.at.clone()),
        format: Format::Zips,
        folders: vec![Folder { path: music, mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert_eq!(prepared.parts[0].id, 3, "the one that doesn't fit comes first: {:?}", prepared.parts);
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(
        ran.last.line.starts_with("The backup drive is full · 1 of 2 songs' saves are on it · 3 MB didn't fit"),
        "{}",
        ran.last.line
    );
    assert_eq!(ran.went.iter().map(|w| w.0).collect::<Vec<_>>(), [prepared.parts[1].id]);
    let zips: Vec<_> = fs::read_dir(drive.at.join(SONGS)).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(zips, ["Song.zip"], "nothing half-made is left");
}

/// Solomon, 22 Dec 2026: a drive that's too small never refuses a backup. What it's short is said before it, then the
/// songs' saves go, then what they use, then the rest, until the drive is nearly full, and the run says what it holds.
#[test]
fn a_drive_thats_too_small_gets_the_songs_first_and_says_what_didnt_fit() {
    use mo_app::backup::{DriveRoom, Facts, PlanState, State, look, overview};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-small-drive");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let other = music.join("Zz/Other.flp");
    // The sample two songs use comes last in the plan's order, and what no song uses first.
    let (kick, only, snare) = (music.join("Samples/z Kick.wav"), root.join("Only.wav"), music.join("Samples/y.wav"));
    let mib = 1usize << 20;
    // Each with bytes of its own: two files the same are stored once, so one that takes no room could still go on a full
    // drive, or not, by which of them was looked at first.
    let files = [(&save1, 100), (&save2, 100), (&other, 100), (&kick, mib), (&only, mib), (&snare, mib)];
    for (byte, (path, len)) in (100u8..).zip(files) {
        write(path, &vec![byte; len]);
    }
    for i in 0..9u8 {
        write(&music.join(format!("A pack/{i}.wav")), &vec![i; mib]);
    }
    let lib = two_songs(&root, [&save1, &save2], &other, &kick, &only, &snare);
    let stop = AtomicBool::new(false);
    for (n, format) in [Format::Folders, Format::Zips].into_iter().enumerate() {
        // Room for the songs and what they use beside the 8 MB that stay free, and for some of the rest.
        let Some(drive) = SmallDrive::mount(&root.join(format!("drive-{n}")), 14 << 10) else { return };
        let settings = Settings {
            drive: Some(drive.at.clone()),
            format,
            level: Level::Full,
            folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
            ..Settings::default()
        };
        let prepared = prepare(&lib, &settings, None, &stop).unwrap();
        let free = || SystemDrives.free(&drive.at).unwrap();
        let news = look(&prepared, &settings, &mut Holdings::default(), &SystemDrives, &stop).unwrap();
        let before = overview(&Facts {
            settings: &settings,
            there: Some(There::Here),
            was_gone: false,
            room: Some(DriveRoom { free: free(), total: 14 << 20 }),
            plan: PlanState::Ready(&prepared),
            news: Some(&news),
            look_failed: None,
            running: None,
            now: chrono::Local::now().naive_local(),
        })
        .status;
        assert_eq!((before.state, before.can_run), (State::NoRoom, true), "{before:?}");
        assert!(before.line.ends_with(" MB short · songs go first"), "{}", before.line);

        let ran = run(&prepared, &settings, &stop, &|_| {});
        let line = &ran.last.line;
        assert!(
            line.starts_with("The backup drive is full · all 2 songs are on it, with their samples · "),
            "{format:?}: {line}"
        );
        assert!(line.ends_with(" MB didn't fit") && !ran.finished && ran.problems.is_empty(), "{line}");
        assert_eq!(ran.went.len(), 2);
        for sample in ["z Kick.wav", "Only.wav", "y.wav"] {
            assert!(on_backup(&drive.at, sample), "{format:?}: {sample}");
        }
        let rest = (0..9).filter(|i| on_backup(&drive.at, &format!("{i}.wav"))).count();
        // Nearly 6 MB may be used, and the songs' samples take 3: no file is refused that would have fitted.
        assert_eq!(rest, 2, "{format:?}: {line}");
        assert_eq!(ran.didnt_fit, Some(((9 - rest) * mib) as u64));
        assert!(free() >= 8 << 20, "{}", free());
        let left = mo_space::size::files(&drive.at, &stop).unwrap();
        assert!(!left.iter().any(|f| f.path.to_string_lossy().ends_with(".mo-part")), "{left:?}");
        // Again, with nothing of it new but what doesn't fit: the same, and nothing is copied twice.
        let again = run(&prepared, &settings, &stop, &|_| {});
        assert_eq!((&again.last.line, again.kept_older), (line, 0));
    }
}

/// ZA#4: a save in a folder turned to Whole goes as a plain file from then on. Its copy in the song's zip only goes
/// once the plain one is safely there, in the same run.
#[test]
fn a_save_that_goes_plain_leaves_its_zip_only_once_its_there() {
    let root = fixtures("backup-screen-zip-to-plain");
    let music = root.join("music");
    let (save1, save2) = (music.join("Old/Song.flp"), music.join("New/Song_2.flp"));
    let kick = music.join("Samples/Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup.clone()),
        format: Format::Zips,
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let zip = || {
        let lists = mo_backup::pack::lists(&backup, &AtomicBool::new(false)).unwrap();
        lists[0].files.iter().map(|(_, _, inside)| inside.rsplit('/').next().unwrap().to_owned()).collect::<Vec<_>>()
    };
    run(&prepare(&lib, &settings, None, &stop).unwrap(), &settings, &stop, &|_| {});
    assert_eq!(zip(), ["Song_2.flp", "Song.flp"], "both saves in the zip (by folder, New before Old)");
    settings.folders.push(Folder { path: music.join("Old"), mode: Mode::Whole });
    // Its plain place is taken by something that isn't a file, so the plain copy fails: the zip keeps it.
    let place = mo_backup::plan::place_on_backup(&backup, &save1).unwrap();
    fs::create_dir_all(&place).unwrap();
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.last.line.contains("1 couldn't go"), "{}", ran.last.line);
    assert_eq!(zip(), ["Song_2.flp", "Song.flp"]);
    fs::remove_dir(&place).unwrap();
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.last.ok, "{}", ran.last.line);
    assert_eq!(fs::read(&place).unwrap(), b"save1");
    assert_eq!(zip(), ["Song_2.flp"], "there as a plain file, it left the zip");
    assert_eq!(ran.kept_older, 0, "and it isn't kept twice");
}

/// BK-15: a song in a Whole folder goes whatever its tick says, so the list and the run both say so.
#[test]
fn a_song_in_a_whole_folder_always_goes_whatever_its_tick() {
    use mo_app::backup::{PlanState, SongView, song_goes, song_list};
    let root = fixtures("backup-screen-always");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = music.join("Samples/Kick.wav");
    // A multisample in the song's own folder is the song's, as its bounces are.
    let keys = music.join("Song/Keys.multisample");
    for p in [&save1, &save2, &kick, &keys] {
        write(p, b"12345");
    }
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup),
        folders: vec![Folder { path: music.clone(), mode: Mode::Whole }],
        ..Settings::default()
    };
    settings.set_songs([1], false);
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let now = chrono::Local::now().naive_local();
    let list = song_list(&settings, PlanState::Ready(&prepared), None, None, &SongView::default(), now);
    assert!(list.rows[0].on && list.rows[0].always);
    assert_eq!(list.ticks(), [None], "its tick can't be changed");
    assert_eq!(list.line, "The 1 song goes");
    assert!(song_goes(&settings, 1, &save2));
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert_eq!(ran.went.len(), 1);
    // Slimmed, the tick counts, and the multisample stays out with the song.
    settings.folders[0].mode = Mode::Slimmed;
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert!(!prepared.picks[0].always && !song_goes(&settings, 1, &save2));
    let list = song_list(&settings, PlanState::Ready(&prepared), None, None, &SongView::default(), now);
    assert_eq!(list.ticks(), [Some(1)]);
    assert_eq!(going(&prepared, &settings), [kick.as_path()]);
}

/// LAST#0: a song in a Whole folder is shown as going whatever its tick says, so what it uses from elsewhere goes as
/// well, and is said when it can't be had. Unticked before its folder was Whole, its samples stayed out without a word.
#[test]
fn a_song_that_always_goes_takes_what_it_uses_from_elsewhere_whatever_its_tick() {
    use mo_app::backup::{Facts, PlanState, State, StaysOut, look, overview};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-always-elsewhere");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = root.join("elsewhere/Kick.wav");
    // In a folder of the song's own with a choice of its own: with a zip per song, they go in the song's.
    let extras = music.join("Song/Extras");
    let (lead, bass) = (extras.join("Lead.fxp"), extras.join("Bass.fst"));
    for p in [&save1, &save2, &kick, &lead, &bass] {
        write(p, p.to_string_lossy().as_bytes());
    }
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup.clone()),
        format: Format::Zips,
        folders: vec![Folder { path: music, mode: Mode::Whole }, Folder { path: extras, mode: Mode::Slimmed }],
        ..Settings::default()
    };
    settings.set_songs([1], false);
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert!(prepared.picks[0].always);
    assert_eq!(in_zip(&prepared).len(), 2, "{:?}", in_zip(&prepared));
    let choices = Choices::of(&prepared, &settings);
    assert!(choices.song_goes(1));
    assert_eq!(choices.left_out().count(), 0);

    // The run does as it's shown, and nothing is new after it.
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.last.ok && on_backup(&backup, "Kick.wav"), "{}", ran.last.line);
    assert_eq!(fs::read_dir(backup.join(SONGS)).unwrap().count(), 1, "the song's zip");
    assert!(!on_backup(&backup, "Lead.fxp") && !on_backup(&backup, "Bass.fst"), "in the zip, not beside it");
    settings.note_run(&backup, &ran);
    let page = |settings: &Settings| {
        let news = look(&prepared, settings, &mut Holdings::default(), &Elsewhere { free: None }, &stop).unwrap();
        assert_eq!(news.room_needed(&prepared, &Choices::of(&prepared, settings), settings), Some(0));
        let facts = Facts {
            settings,
            there: Some(There::Here),
            was_gone: false,
            room: None,
            plan: PlanState::Ready(&prepared),
            news: Some(&news),
            look_failed: None,
            running: None,
            now: ran.last.when,
        };
        overview(&facts)
    };
    let shown = page(&settings);
    assert_eq!(shown.status.state, State::AllBackedUp);
    assert!(shown.left_out.iter().all(|l| l.why != LeftOut::SongOff), "{:?}", shown.left_out);
    // A folder that's off stays off, for this song too, and that's said.
    settings.set_outside(kick.parent().unwrap(), false);
    assert!(!going(&prepared, &settings).contains(&kick.as_path()));
    let shown = page(&settings);
    let out = format!("1 sample in {} stays out (folder off)", kick.parent().unwrap().display());
    assert_eq!((shown.status.state, shown.status.stays_out), (State::NotAll, out));

    // On a drive that isn't plugged in, the sample is missed by a song that goes.
    let splice = Path::new(if cfg!(windows) { r"Q:\No Such Drive\Splice" } else { "/mnt/mo-no-such-drive/Splice" });
    let away = root.join("away");
    fs::create_dir_all(&away).unwrap();
    let lib = library(&away, &save1, &save2, &splice.join("Kick.wav"));
    settings.outside_seen.insert(splice.to_path_buf());
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let stays = StaysOut::of(&prepared, &Choices::of(&prepared, &settings));
    assert_eq!(stays.words(), [format!("1 sample in {} not plugged in", splice.display())]);
}

/// BK-17 and ZA#1: what isn't backed up is never missing without a word: a listed folder inside the backup's own place,
/// and a link to a folder that isn't on the list.
#[test]
fn a_folder_inside_the_backup_and_a_link_are_said() {
    use mo_app::backup::{Facts, IN_BACKUP, PlanState, RowMark, overview, place_for};
    let root = fixtures("backup-screen-in-backup");
    let music = root.join("music");
    let backup = root.join("backup");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = backup.join("samples/Kick.wav");
    for p in [&save1, &save2, &kick] {
        write(p, b"12345");
    }
    let elsewhere = root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    #[cfg(windows)]
    let linked = false;
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&elsewhere, music.join("Link")).is_ok();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![
            Folder { path: music, mode: Mode::Slimmed },
            Folder { path: backup.join("samples"), mode: Mode::Slimmed },
        ],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert_eq!(prepared.in_backup, vec![backup.join("samples")]);
    let now = chrono::Local::now().naive_local();
    let shown = overview(&Facts {
        settings: &settings,
        there: Some(There::Here),
        was_gone: false,
        room: None,
        plan: PlanState::Ready(&prepared),
        news: None,
        look_failed: None,
        running: None,
        now,
    });
    assert_eq!((shown.folders[1].mark, shown.folders[1].tip.as_str()), (RowMark::InBackup, IN_BACKUP));
    if linked {
        let link = shown.left_out.iter().find(|l| l.title == "Links to other folders").unwrap();
        assert_eq!((link.note.ends_with("· 1 link"), link.size.as_str()), (true, ""), "{link:?}");
    }
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(!ran.last.ok);
    assert!(ran.last.line.contains("1 folder is inside the backup, so not backed up"), "{}", ran.last.line);
    // A plain folder is used as picked; a drive's top gets a folder of the app's own, unless a backup is there already.
    assert_eq!(place_for(&backup), backup);
    let top = Path::new(if cfg!(windows) { r"Q:\" } else { "/" });
    assert_eq!(place_for(top), top.join(format!("{} backup", mo_app::product::NAME)));
}

/// BK-5: a folder outside the list that songs use samples from is a line of its own, with its own tick, and nothing
/// goes from one that's off, whichever song uses it.
#[test]
fn a_folder_outside_the_list_has_its_own_tick() {
    use mo_app::backup::{Facts, PlanState, State, look, overview, prepare as prepare_here};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-outside");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = root.join("elsewhere/Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![Folder { path: music, mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let [line] = prepared.outside.as_slice() else { panic!("{:?}", prepared.outside) };
    assert_eq!(
        (line.path.as_path(), line.files, line.bytes, line.on_backup_drive),
        (kick.parent().unwrap(), 1, 4, false)
    );
    assert!(going(&prepared, &settings).contains(&kick.as_path()));
    settings.set_outside(&line.path, false);
    assert!(!going(&prepared, &settings).contains(&kick.as_path()), "off: at once, on the same plan");
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.finished && !on_backup(&backup, "Kick.wav"));
    // Kept, and read back; a file from before it had such lines has everything on.
    let file = root.join("backup.txt");
    settings.save(&file).unwrap();
    assert_eq!(Settings::load(&file).outside, settings.outside);
    settings.set_outside(&line.path, true);
    assert!(going(&prepared, &settings).contains(&kick.as_path()));

    // On the backup's own drive (really so here), it starts off, until it's ticked.
    settings.outside.clear();
    let prepared = prepare_here(&lib, &settings, None, &stop).unwrap();
    assert!(prepared.outside[0].on_backup_drive);
    assert!(!going(&prepared, &settings).contains(&kick.as_path()));
    // Then neither the run nor the page says everything is on the backup, though nothing's new.
    let ran = run(&prepared, &settings, &stop, &|_| {});
    let out = format!("1 sample in {} stays out (same drive)", kick.parent().unwrap().display());
    assert!(ran.last.ok && ran.last.line.ends_with(&format!(" · {out}")), "{}", ran.last.line);
    settings.note_run(&backup, &ran);
    let stands = |settings: &Settings| {
        let news = look(&prepared, settings, &mut Holdings::default(), &Elsewhere { free: None }, &stop).unwrap();
        let facts = Facts {
            settings,
            there: Some(There::Here),
            was_gone: false,
            room: None,
            plan: PlanState::Ready(&prepared),
            news: Some(&news),
            look_failed: None,
            running: None,
            now: ran.last.when,
        };
        let s = overview(&facts).status;
        (s.state, s.line, s.stays_out)
    };
    let of = |state, line: &str, out: &str| (state, line.to_owned(), out.to_owned());
    assert_eq!(stands(&settings), of(State::NotAll, "Everything that goes is on the backup", &out));
    // Used only by a song that's unticked, it isn't missed by any that goes.
    settings.set_songs([1], false);
    assert_eq!(stands(&settings), of(State::AllBackedUp, "Everything is on the backup", ""));
    settings.set_songs([1], true);
    settings.set_outside(&prepared.outside[0].path, true);
    assert!(going(&prepared, &settings).contains(&kick.as_path()));
}

/// BK-10: what a run would copy is known before it runs, in all, by line and by song, and it's what the run copies.
#[test]
fn whats_new_is_counted_before_a_run() {
    use mo_app::backup::{News, SongState, look};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-news");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = root.join("elsewhere/Kick.wav");
    let preset = music.join("Presets/Lead.fxp");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    write(&preset, b"preset");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    for format in [Format::Folders, Format::Zips] {
        let mut settings = Settings {
            drive: Some(backup.clone()),
            format,
            folders: vec![
                Folder { path: music.clone(), mode: Mode::Slimmed },
                Folder { path: music.join("Presets"), mode: Mode::Whole },
            ],
            ..Settings::default()
        };
        let prepared = prepare(&lib, &settings, None, &stop).unwrap();
        let mut holdings = Holdings::default();
        let mut news = |settings: &Settings| -> News {
            look(&prepared, settings, &mut holdings, &Elsewhere { free: None }, &stop).unwrap()
        };
        let count = |news: &News, settings: &Settings| {
            let c = news.count(&prepared, &Choices::of(&prepared, settings));
            let rows: Vec<(usize, u64)> = c.rows.iter().map(|n| (n.new_files, n.new_bytes)).collect();
            (c.total.new_files, c.total.new_bytes, rows)
        };
        let before = news(&settings);
        if format == Format::Folders {
            // The folder with everything in it, the one in it, and the one outside the list.
            assert_eq!(count(&before, &settings), (4, 20, vec![(3, 16), (1, 6), (1, 4)]));
        } else {
            assert_eq!(count(&before, &settings), (2, 10, vec![(2, 10), (0, 0), (0, 0)]), "only the saves: into a zip");
        }
        // The second time round it's there as plain files already: copied into its zip, but no new save.
        let zips = format == Format::Zips;
        assert_eq!(
            before.song(&prepared.picks[0], &settings),
            if zips { SongState::BackedUp } else { SongState::NewSave }
        );
        let total = before.count(&prepared, &Choices::of(&prepared, &settings)).total;
        assert_eq!(total.other_format, if zips { 2 } else { 0 });
        assert!(before.room_needed(&prepared, &Choices::of(&prepared, &settings), &settings).unwrap() > 64 << 20);
        settings.set_songs([1], false);
        assert_eq!(before.song(&prepared.picks[0], &settings), SongState::Off);
        settings.set_songs([1], true);
        run(&prepared, &settings, &stop, &|_| {});
        let after = news(&settings);
        assert_eq!(count(&after, &settings).0, 0);
        assert_eq!(after.song(&prepared.picks[0], &settings), SongState::BackedUp);
        assert_eq!(after.room_needed(&prepared, &Choices::of(&prepared, &settings), &settings), Some(0));
        assert!(after.holds >= 10, "{}", after.holds);
        assert_eq!((after.kept[1], after.kept[2]), (6, 4), "what the backup keeps of each line");
        assert_eq!(after.kept[0], 16);
    }
}

/// BK-9: a run says how far it is, never backwards, and ends with everything done.
#[test]
fn a_run_says_how_far_it_is_live() {
    use mo_app::backup::{Live, Progress, RowState};
    let root = fixtures("backup-screen-live");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = root.join("elsewhere/Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, &vec![1u8; 5 << 20]);
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let settings = Settings {
        drive: Some(backup),
        format: Format::Zips,
        folders: vec![Folder { path: music, mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let told = std::sync::Mutex::new(Vec::new());
    run(&prepared, &settings, &stop, &|p| told.lock().unwrap().push(p));
    let told = told.into_inner().unwrap();
    assert_eq!(told[0], Progress::Looking);
    let live: Vec<&Live> = told
        .iter()
        .filter_map(|p| match p {
            Progress::Going(live) => Some(live),
            Progress::Looking | Progress::Looked(_) => None,
        })
        .collect();
    assert_eq!((live[0].files_done, live[0].files_of, live[0].bytes_of), (0, 3, (5 << 20) + 10));
    assert!(live.iter().map(|l| l.bytes_done).is_sorted());
    let last = live.last().unwrap();
    assert_eq!((last.files_done, last.bytes_done), (3, last.bytes_of));
    assert!(last.rows.iter().all(|r| r.state() == RowState::Done), "{:?}", last.rows);
    assert_eq!(told.last().unwrap().line(), "Backing up, 100% · 3 of 3 new files · 5 of 5 MB");
    // Nothing new: the lines have nothing to show.
    let told = std::sync::Mutex::new(Vec::new());
    run(&prepared, &settings, &stop, &|p| told.lock().unwrap().push(p));
    let Some(Progress::Going(live)) = told.into_inner().unwrap().pop() else { panic!() };
    assert!(live.files_of == 0 && live.rows.iter().all(|r| r.state() == RowState::Nothing));
}

/// BK-16: a run that didn't get to its end is kept apart from the last one that did; and what's kept is about the
/// backup it was on, not one picked since.
#[test]
fn a_try_that_failed_never_hides_the_last_good_backup() {
    use mo_app::backup::Ran;
    let when = |d| chrono::NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(17, 53, 0).unwrap();
    let here = PathBuf::from("/mnt/backup");
    let mut s = Settings { drive: Some(here.clone()), ..Settings::default() };
    let good = Ran { finished: true, ..Ran::not_looked(when(20), "3 checked · 1 new or changed") };
    s.note_run(&here, &good);
    s.note_held(&here, 700);
    s.note_run(&here, &Ran::not_looked(when(21), "Stopped"));
    assert_eq!(s.last_here().unwrap().when, when(20));
    assert_eq!(s.tried_here().unwrap().when, when(21));
    let again = {
        let root = fixtures("backup-screen-tries");
        s.save(&root.join("backup.txt")).unwrap();
        Settings::load(&root.join("backup.txt"))
    };
    assert_eq!((again.last_here(), again.tried_here(), again.held_here()), (s.last_here(), s.tried_here(), Some(700)));
    // Another drive: nothing of it is about that one.
    s.drive = Some(PathBuf::from("/mnt/other"));
    assert_eq!((s.last_here(), s.tried_here(), s.held_here()), (None, None, None));
    s.note_run(Path::new("/mnt/other"), &good);
    assert!(s.last_here().is_some() && s.tried_here().is_none());
    // A file from before they were apart: its last run was one that stopped.
    let root = fixtures("backup-screen-old-try");
    let file = root.join("backup.txt");
    fs::write(&file, "drive\t/mnt/backup\nlast\t2026-12-18 10:00:00\t0\tStopped \u{b7} 12 files checked\n").unwrap();
    let old = Settings::load(&file);
    assert!(old.last_here().is_none() && old.tried_here().is_some());
    // Nor from before it was kept which drive it was on: another one picked now never had a backup.
    fs::write(&file, "drive\t/mnt/backup\nlast\t2026-12-07 10:00:00\t1\t12 checked\n").unwrap();
    let mut old = Settings::load(&file);
    assert_eq!(old.last_here().unwrap().when, when(7).date().and_hms_opt(10, 0, 0).unwrap());
    old.drive = Some(PathBuf::from("/mnt/other"));
    assert!(old.last_here().is_none());
    old.note_run(Path::new("/mnt/other"), &Ran::not_looked(when(22), "Stopped"));
    assert!(old.last_here().is_none() && old.tried_here().is_some());
}

/// ZA#2: a settings file that's there but can't be read isn't written over with the defaults: it's set aside first.
#[test]
fn a_settings_file_that_cant_be_read_is_never_lost() {
    let root = fixtures("backup-screen-unread");
    let file = root.join("backup.txt");
    // A letter spoilt in it: only its own line suffers.
    fs::write(&file, b"drive\t/mnt/backup\nfolder\twhole\t/mu\xffsic\nskip\t7\n").unwrap();
    let s = Settings::load(&file);
    assert!(s.skip_songs.contains(&7) && s.drive.is_some());
    // Something that can't be read at all (a folder in its place, here).
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    fs::write(file.join("mine.txt"), b"mine").unwrap();
    assert_eq!(Settings::load(&file), Settings::default());
    s.save(&file).unwrap();
    assert_eq!(Settings::load(&file).skip_songs, s.skip_songs);
    assert_eq!(fs::read(root.join("backup.txt.unread/mine.txt")).unwrap(), b"mine");
}

/// BK-8: the saves of a song the backup holds are listed newest first, and one comes back with its samples into a new
/// folder, from either format, with nothing of yours touched.
#[test]
fn a_song_comes_back_from_the_backup() {
    use mo_app::backup::{get_back, new_folder, saves_on_backup};
    use mo_backup::gone::Holdings;
    use std::time::{Duration, SystemTime};
    let root = fixtures("backup-screen-get-back");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = root.join("elsewhere/Kick.wav");
    let dated = |path: &Path, bytes: &[u8], secs: u64| {
        write(path, bytes);
        let when = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    };
    let to = root.join("projects");
    let data = root.join("app");
    for d in [&to, &data] {
        fs::create_dir_all(d).unwrap();
    }
    let stop = AtomicBool::new(false);
    let elsewhere = Elsewhere { free: None };
    for (n, format) in [Format::Folders, Format::Zips].into_iter().enumerate() {
        dated(&save1, b"save1", 1_700_000_000);
        dated(&save2, b"old 2", 1_740_000_000);
        write(&kick, b"kick");
        let backup = root.join(format!("backup-{n}"));
        fs::create_dir_all(&backup).unwrap();
        let _ = fs::remove_file(root.join("library.db"));
        let lib = library(&root, &save1, &save2, &kick);
        let settings = Settings {
            drive: Some(backup.clone()),
            format,
            level: Level::Full,
            folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
            ..Settings::default()
        };
        let go = || run(&prepare(&lib, &settings, None, &stop).unwrap(), &settings, &stop, &|_| {});
        assert!(go().finished);
        dated(&save2, b"save2", 1_750_000_000);
        let ran = go();
        assert!(ran.finished && ran.kept_older == 1, "{ran:?}");
        // Gone from your folders since, the lot.
        for f in [&save1, &save2, &kick] {
            fs::remove_file(f).unwrap();
        }

        let mut holdings = Holdings::default();
        let song = saves_on_backup(&lib, &backup, 1, None, &mut holdings, None, &stop).unwrap();
        assert_eq!((song.title.as_str(), song.line.as_str()), ("Song", "FL Studio · 1 sample"));
        let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap().and_hms_opt(9, 0, 0).unwrap();
        let lines: Vec<(String, String, bool)> =
            song.lines(now).into_iter().map(|l| (l.name, l.when[l.when.len() - 4..].to_owned(), l.older)).collect();
        let want = [("Song_2", "2025", false), ("Song_2", "2025", true), ("Song", "2023", false)];
        assert_eq!(lines, want.map(|(n, w, o)| (n.to_owned(), w.to_owned(), o)), "{format:?}");
        assert!(same_place(&song.goes_in(&song.saves[0]), &music));
        // Its folder may be gone too: then the nearest one over it that's still there.
        assert!(same_place(&song.starts_in(&song.saves[0]).unwrap(), &music));
        fs::rename(&music, root.join("music-gone")).unwrap();
        assert!(same_place(&song.starts_in(&song.saves[0]).unwrap(), &root));
        fs::rename(root.join("music-gone"), &music).unwrap();

        let mut back = |at: usize| {
            let save = &song.saves[at];
            get_back(&lib, &backup, &song, save, &to, &data, &mut holdings, &elsewhere, &|_, _| {}, &stop)
        };
        let folder = new_folder(&to, "Song");
        let newest = back(0).unwrap();
        assert_eq!((newest.line().as_str(), &newest.back.folder), ("Song_2 is back, with 1 sample", &folder));
        assert_eq!(fs::read(folder.join("Song_2.flp")).unwrap(), b"save2");
        assert_eq!(fs::read(folder.join("Samples/Kick.wav")).unwrap(), b"kick");
        let older = back(1).unwrap();
        assert_eq!(
            older.back.folder,
            to.join(if n == 0 { "Song (from backup) (2)" } else { "Song (from backup) (4)" })
        );
        assert_eq!(fs::read(&older.back.save).unwrap(), b"old 2");
        // The first save uses no samples.
        assert_eq!(back(2).unwrap().line(), "Song is back");
        fs::remove_dir_all(to.join("Song (from backup) (3)")).unwrap();
        assert!(!save1.exists() && !save2.exists() && !kick.exists(), "never put back in place by itself");
        assert_eq!(fs::read_dir(&data).unwrap().count(), 0, "its notes are gone");
        // With its folder gone it says so, and not that the drive isn't plugged in.
        let away = root.join(format!("away-{n}"));
        fs::rename(&backup, &away).unwrap();
        let why = back(0).unwrap_err();
        assert!(why.ends_with(&format!("backup-{n} isn't there any more")), "{why}");
    }
}

/// Part 8: the page's top card says one state at a time, in short words, and each folder's line what goes and what's
/// new (BK-11, BK-13, BK-16).
#[test]
fn the_page_says_where_the_backup_stands() {
    use mo_app::backup::{Bar, DriveRoom, Facts, PlanState, Progress, Ran, RowMark, State, Tone, look, overview};
    use mo_backup::gone::Holdings;
    use std::sync::Mutex;
    let root = fixtures("backup-screen-status");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = root.join("elsewhere/Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    let packs = root.join("packs");
    write(&packs.join("Old.fxp"), b"old preset");
    let away = root.join("away");
    write(&away.join("Gone.fxp"), &[7u8; 2000]);
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let elsewhere = Elsewhere { free: None };
    let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap().and_hms_opt(12, 0, 0).unwrap();
    let mut settings = Settings::default();
    let facts = |settings: &Settings, there| {
        let (room, plan) = (None, PlanState::Waiting);
        let facts =
            Facts { settings, there, was_gone: false, room, plan, news: None, look_failed: None, running: None, now };
        let s = overview(&facts).status;
        (s.state, s.head, s.line, s.can_run, s.why_not)
    };
    let said = |state, head: &str, line: &str, why: &str| {
        (state, head.to_owned(), line.to_owned(), why.is_empty(), why.to_owned())
    };
    assert_eq!(
        facts(&settings, None),
        said(
            State::NoDrive,
            "No backup drive yet",
            "Pick a drive for the copy of your music",
            "Pick a backup drive first"
        )
    );
    settings.drive = Some(backup.clone());
    assert_eq!(
        facts(&settings, Some(There::Here)),
        said(State::NoFolders, "Not backed up yet", "Add a folder to back up", "Add a folder first")
    );
    settings.folders = [&music, &packs, &away]
        .map(|p| Folder { path: p.clone(), mode: if *p == music { Mode::Slimmed } else { Mode::Whole } })
        .to_vec();
    assert_eq!(
        facts(&settings, Some(There::Here)),
        said(State::Looking, "Not backed up yet", "Looking for what's new…", "")
    );
    assert_eq!(
        facts(&settings, Some(There::NoDrive)),
        said(State::NotThere, "backup isn't plugged in", "Plug it in, or pick another drive", "Plug backup in first"),
        "the page looks for it every few seconds, and the button comes on once it's there"
    );
    // The drive is there, the folder isn't: plugging something in wouldn't help (BACKUP2#4).
    let gone = facts(&settings, Some(There::NoFolder));
    assert!(gone.1.ends_with("backup isn't there any more"), "{}", gone.1);
    assert_eq!(
        gone,
        said(
            State::FolderGone,
            &gone.1,
            "Is backup the right drive? If so, make the folder again, or pick another",
            "Pick a backup folder first"
        )
    );

    // Never backed up: everything is new. A drive too small says so, before anything is copied.
    let mut prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let mut holdings = Holdings::default();
    let mut news = look(&prepared, &settings, &mut holdings, &elsewhere, &stop).unwrap();
    let room = |free| Some(DriveRoom { free, total: 1 << 40 });
    let over = |s: &Settings, p: &Prepared, news: Option<&mo_app::backup::News>, free, running: Option<&Progress>| {
        let there = Some(There::Here);
        let (room, plan) = (room(free), PlanState::Ready(p));
        overview(&Facts { settings: s, there, was_gone: false, room, plan, news, look_failed: None, running, now })
    };
    let first = over(&settings, &prepared, Some(&news), 1 << 30, None);
    assert_eq!((first.status.state, first.status.line.as_str()), (State::New, "5 files to back up"));
    assert_eq!((first.status.right.number.as_str(), first.total.as_str()), ("1.98 KB", "1.98 KB"));
    assert_eq!(first.status.free, "1 GB free");
    assert_eq!((first.status.lamp.sign, first.status.lamp.tone), ("backup", Tone::Care), "nothing is backed up yet");
    let full = over(&settings, &prepared, Some(&news), 1 << 20, None).status;
    assert_eq!((full.state, full.head.as_str(), full.can_run), (State::NoRoom, "Not enough room on backup", true));
    assert!(full.line.ends_with(" short · songs go first") && full.bar.short > 0.0, "{full:?}");
    // What's on the backup can't be read: said, not looked for for ever, and a run may still go.
    let cant = overview(&Facts {
        settings: &settings,
        there: Some(There::Here),
        was_gone: false,
        room: None,
        plan: PlanState::Ready(&prepared),
        news: None,
        look_failed: Some("a bad sector"),
        running: None,
        now,
    });
    assert_eq!(
        (cant.status.state, cant.status.line.as_str(), cant.status.can_run),
        (State::CantLook, "Couldn't read what's on the backup: a bad sector", true)
    );

    // While it runs, each line says how far it is.
    let told = Mutex::new(Vec::new());
    let ran = run(&prepared, &settings, &stop, &|p| told.lock().unwrap().push(p));
    let told = told.into_inner().unwrap();
    let looked = told.iter().find_map(|p| if let Progress::Looked(n) = p { Some(n.clone()) } else { None });
    assert_eq!(looked.as_deref(), Some(&news), "the page is told what's new as the run finds it");
    let last = told.last().unwrap();
    let running = over(&settings, &prepared, Some(&news), 1 << 30, Some(last));
    assert_eq!((running.status.head.as_str(), running.status.line.as_str()), ("Backing up, 100%", "5 of 5 new files"));
    assert_eq!((running.folders[2].new.as_str(), running.folders[2].all_there), ("1.95 KB", true));
    assert!(!running.status.can_run);
    // Between, only where the run is changes, without counting what goes again: just as it'd be worked out whole.
    let mut following = first.clone();
    for p in told.iter().filter(|p| matches!(p, Progress::Going(_))) {
        let (there, plan) = (Some(There::Here), PlanState::Ready(&prepared));
        let facts = Facts {
            settings: &settings,
            there,
            was_gone: false,
            room: room(1 << 30),
            plan,
            news: Some(&news),
            look_failed: None,
            running: Some(p),
            now,
        };
        following.go_on(&facts);
        assert_eq!(following, overview(&facts));
    }
    settings.note_run(&backup, &Ran { last: mo_app::backup::LastRun { when: now, ..ran.last.clone() }, ..ran });

    // All of it there; then one folder is off, one isn't plugged in, and there's a new save.
    news = look(&prepared, &settings, &mut holdings, &elsewhere, &stop).unwrap();
    let done = over(&settings, &prepared, Some(&news), 1 << 30, None);
    assert_eq!((done.status.state, done.status.head.as_str()), (State::AllBackedUp, "Backed up today 12:00"));
    assert_eq!(done.status.bar.done, 1.0);
    assert_eq!((done.status.lamp.sign, done.status.lamp.tone), ("tick", Tone::Good));
    assert!(done.folders.iter().chain(&done.outside).all(|r| r.all_there && r.new.is_empty()));
    fs::rename(&away, root.join("away-now")).unwrap();
    settings.folders[1].mode = Mode::Off;
    write(&save2, b"save2 again");
    let old = overview(&Facts {
        settings: &settings,
        there: Some(There::Here),
        was_gone: false,
        room: None,
        plan: PlanState::Old(&prepared),
        news: Some(&news),
        look_failed: None,
        running: None,
        now,
    });
    assert!(
        old.updating && old.folders[0].size == "10 bytes",
        "the plan from before is still shown: {:?}",
        old.folders
    );
    // It has nothing new, but it's from before the change: that says nothing of what's new now.
    assert_eq!((old.status.state, old.status.line.as_str()), (State::Looking, "Looking for what's new…"));
    assert_eq!((old.status.lamp.tone, old.status.bar), (Tone::Quiet, Bar::default()));
    prepared = prepare(&lib, &settings, None, &stop).unwrap();
    news = look(&prepared, &settings, &mut holdings, &elsewhere, &stop).unwrap();
    let view = over(&settings, &prepared, Some(&news), 1 << 30, None);
    assert_eq!((view.status.state, view.status.line.as_str()), (State::New, "1 new file since then"));
    let [song, off, gone] = view.folders.as_slice() else { panic!() };
    assert_eq!((song.new.as_str(), song.size.as_str(), song.all_there), ("+11 bytes", "16 bytes", false));
    assert_eq!((off.on, off.note.as_str(), off.size.as_str()), (false, "Off", ""));
    assert_eq!(off.tip, "10 bytes of it is still on the backup from before");
    assert_eq!((gone.mark, gone.size.as_str()), (RowMark::Unplugged, "1.95 KB"));
    assert_eq!((view.outside[0].note.as_str(), view.outside[0].on), ("1 sample", true));
    // With that save there too, nothing's new: but a folder that isn't plugged in wasn't looked at.
    assert!(run(&prepared, &settings, &stop, &|_| {}).finished);
    let news_now = look(&prepared, &settings, &mut holdings, &elsewhere, &stop).unwrap();
    let away_now = over(&settings, &prepared, Some(&news_now), 1 << 30, None).status;
    assert_eq!(
        (away_now.state, away_now.line.as_str(), away_now.stays_out.as_str()),
        (State::NotAll, "Nothing new in the folders that could be read", "1 folder not plugged in")
    );
    assert_eq!((away_now.lamp.sign, away_now.lamp.tone), ("warn", Tone::Care), "never green while something stays out");

    // A try that fails is said apart from the last backup.
    settings.note_run(&backup, &Ran::not_looked(now, "Stopped"));
    let tried = over(&settings, &prepared, Some(&news), 1 << 30, None).status;
    assert_eq!(tried.head, "Backed up today 12:00");
    assert_eq!(tried.trouble, "Today 12:00: Stopped before anything was copied");
    assert_eq!(tried.lamp.tone, Tone::Care, "a try that failed since isn't all well");
    // Unplugged, what's kept from the last look is said.
    settings.note_held(&backup, 5 << 30);
    let unplugged = Facts {
        settings: &settings,
        there: Some(There::NoDrive),
        was_gone: false,
        room: None,
        plan: PlanState::Ready(&prepared),
        news: None,
        look_failed: None,
        running: None,
        now,
    };
    let left = overview(&unplugged).status.left;
    assert_eq!((left.number.as_str(), left.words.as_str()), ("5 GB", "on the backup, today 12:00"));
    let gone = overview(&Facts { there: Some(There::NoFolder), ..unplugged }).status;
    assert_eq!((gone.state, gone.left.number.as_str()), (State::FolderGone, ""), "it isn't there to hold anything");
}

/// BACKUP2#3: samples your songs use on a drive that isn't plugged in have their line, and the page and a run say they
/// weren't looked at, instead of that everything is on the backup.
#[test]
fn samples_on_a_drive_thats_not_plugged_in_are_said() {
    use mo_app::backup::{Facts, PlanState, RowMark, State, look, overview};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-away-samples");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let (other, snare) = (music.join("Other/Other.flp"), music.join("Samples/Snare.wav"));
    for (p, b) in [(&save1, &b"save1"[..]), (&save2, b"save2"), (&other, b"other"), (&snare, b"snare")] {
        write(p, b);
    }
    let splice = Path::new(if cfg!(windows) { r"Q:\No Such Drive\Splice" } else { "/mnt/mo-no-such-drive/Splice" });
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    // "Song" and "Other" use the kick, "Song" the other one too.
    let lib = two_songs(&root, [&save1, &save2], &other, &splice.join("Kick.wav"), &splice.join("Only.wav"), &snare);
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    // Never heard of that folder: they could have been gone for years, as old projects' samples are.
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert!(prepared.outside.is_empty() && prepared.outside_seen.is_empty(), "{:?}", prepared.outside);

    // A plan from when it was plugged in met it. That's kept with your choices, and stays known until it's looked in.
    let unused = root.join("unused");
    fs::create_dir_all(&unused).unwrap();
    settings.outside_seen.extend([splice.to_path_buf(), unused]);
    let file = root.join("backup.txt");
    settings.save(&file).unwrap();
    assert_eq!(Settings::load(&file).outside_seen, settings.outside_seen);
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert_eq!(prepared.outside_seen.iter().collect::<Vec<_>>(), [splice], "the other is there, and nothing uses it");
    let [line] = prepared.outside.as_slice() else { panic!("{:?}", prepared.outside) };
    assert_eq!((line.path.as_path(), line.files, line.bytes), (splice, 2, 0));
    assert_eq!(line.away, [vec![1], vec![1, 3]]);

    let ran = run(&prepared, &settings, &stop, &|_| {});
    let out = format!("2 samples in {} not plugged in", splice.display());
    assert!(ran.finished && !ran.last.ok && ran.last.line.ends_with(&format!(" · {out}")), "{}", ran.last.line);
    settings.note_run(&backup, &ran);
    let page = |settings: &Settings, prepared: &Prepared| {
        let news = look(prepared, settings, &mut Holdings::default(), &Elsewhere { free: None }, &stop).unwrap();
        let facts = Facts {
            settings,
            there: Some(There::Here),
            was_gone: false,
            room: None,
            plan: PlanState::Ready(prepared),
            news: Some(&news),
            look_failed: None,
            running: None,
            now: ran.last.when,
        };
        overview(&facts)
    };
    let view = page(&settings, &prepared);
    assert_eq!((view.status.state, &view.status.stays_out), (State::NotAll, &out));
    assert_eq!(view.status.line, "Nothing new in the folders that could be read");
    let row = &view.outside[0];
    assert_eq!((row.mark, row.note.as_str(), row.all_there), (RowMark::Unplugged, "2 samples", false));
    assert_eq!(row.tip, "Not plugged in. What the backup has of it stays");
    // Only what the songs that go use.
    settings.set_songs([1], false);
    let one = page(&settings, &prepared).status.stays_out;
    assert_eq!(one, format!("1 sample in {} not plugged in", splice.display()));
    settings.set_songs([1], true);
    // Off, they'd stay out plugged in too.
    settings.set_outside(splice, false);
    let off = page(&settings, &prepared);
    assert_eq!(off.status.stays_out, format!("2 samples in {} stay out (folder off)", splice.display()));
    assert_eq!((off.outside[0].on, off.outside[0].note.as_str()), (false, "Off · 2 samples"));
    settings.outside.clear();

    // On the folder list: the folder itself is said to be away, or its samples to be in one that's off.
    // The whole drive, that is.
    let drive = Path::new(if cfg!(windows) { r"Q:\" } else { "/mnt/mo-no-such-drive" });
    settings.folders.push(Folder { path: drive.to_path_buf(), mode: Mode::Slimmed });
    let listed = prepare(&lib, &settings, None, &stop).unwrap();
    assert!(listed.outside.is_empty() && listed.missing == [drive]);
    assert_eq!(listed.outside_seen.len(), 2, "with a folder not read, nothing's forgotten");
    settings.folders[1].mode = Mode::Off;
    let listed = prepare(&lib, &settings, None, &stop).unwrap();
    assert_eq!(listed.plan.left_out.iter().filter(|s| s.why == LeftOut::FolderOff).count(), 2);
    assert_eq!(page(&settings, &listed).status.stays_out, "2 samples your songs use stay out (folders off)");

    // One of your sample folders is known without a plan before it.
    settings.folders.pop();
    settings.outside_seen.clear();
    drop(lib);
    let db = root.join("library.db");
    let c = Connection::open(&db).unwrap();
    c.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);").unwrap();
    let folders = serde_json::to_string(&[splice]).unwrap();
    c.execute("INSERT INTO settings VALUES ('sample_folders', ?1)", [folders]).unwrap();
    drop(c);
    let known = prepare(&Library::open_read_only(&db).unwrap(), &settings, None, &stop).unwrap();
    assert_eq!(known.outside, prepared.outside);
}

/// The song list says which songs have a save that isn't on the backup, and the files behind a count can be listed
/// (BK-14).
#[test]
fn the_song_list_says_which_songs_have_a_new_save() {
    use mo_app::backup::{
        FilesCard, PlanState, SongOrder, SongState, SongView, left_out_files, look, new_files, song_list,
    };
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-song-states");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let kick = root.join("elsewhere/Kick.wav");
    write(&save1, b"save1");
    write(&save2, b"save2");
    write(&kick, b"kick");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &kick);
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup),
        folders: vec![Folder { path: music, mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let mut holdings = Holdings::default();
    let news = look(&prepared, &settings, &mut holdings, &Elsewhere { free: None }, &stop).unwrap();
    let now = chrono::Local::now().naive_local();
    let only_new = SongView { only_new: true, order: SongOrder::of("Backed up"), ..SongView::default() };
    let list = song_list(&settings, PlanState::Ready(&prepared), Some(&news), None, &only_new, now);
    assert_eq!((list.of, list.new_saves, list.left_out, list.rows.len()), (1, 1, 0, 1));
    assert_eq!(list.rows[0].state, SongState::NewSave);
    assert!(list.rows[0].saved.ends_with(" 2025"), "{}", list.rows[0].saved);
    let (files, of) = new_files(&prepared, &settings, &news, 2);
    assert_eq!((files.len(), of, files[0].bytes), (2, 3, 5));
    let card = FilesCard::new_since(&prepared, &settings, &news);
    assert_eq!((card.line.as_str(), card.more.as_str()), ("3 files not on the backup yet", ""));
    assert_eq!((card.rows[0].name.as_str(), card.rows[0].size.as_str()), ("Song.flp", "5 bytes"));
    assert_eq!(card.rows[0].note, save1.parent().unwrap().display().to_string());

    settings.set_songs([1], false);
    let list = song_list(&settings, PlanState::Old(&prepared), Some(&news), None, &only_new, now);
    assert_eq!((list.new_saves, list.left_out, list.rows.len()), (0, 1, 0));
    let (files, of) = left_out_files(&prepared, &settings, LeftOut::SongOff, 10);
    let names: Vec<_> = files.iter().map(|f| f.path.clone()).collect();
    assert_eq!((of, names), (3, vec![save1, save2, kick]));
}

/// An FL Studio project with one sampler that plays `sample`, as big as FL's smallest.
fn flp(sample: &Path) -> Vec<u8> {
    let mut events: Vec<u8> = vec![64, 0, 0];
    let text: Vec<u8> = sample.display().to_string().encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    events.push(196);
    let mut len = text.len();
    while len > 127 {
        events.push(len as u8 & 127 | 128);
        len >>= 7;
    }
    events.push(len as u8);
    events.extend(text);
    let mut out = b"FLhd".to_vec();
    out.extend([6, 0, 0, 0, 0, 0, 1, 0, 96, 0]);
    out.extend(b"FLdt");
    out.extend((events.len() as u32).to_le_bytes());
    out.extend(events);
    out
}

/// A library made anew: it has only "Other", numbered as "Song" was before.
fn made_anew(dir: &Path, other: &Path, root: &Path) -> Library {
    fs::create_dir_all(dir).unwrap();
    let c = Connection::open(dir.join("library.db")).unwrap();
    c.execute_batch(
        "CREATE TABLE song_choices (kind TEXT, a TEXT, b TEXT, PRIMARY KEY (kind, a));
         CREATE TABLE roots (path TEXT PRIMARY KEY);
         CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE, name TEXT NOT NULL,
             daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, file_missing INTEGER DEFAULT 0);
         CREATE TABLE samples (project_id INTEGER, path TEXT, found INTEGER);",
    )
    .unwrap();
    c.execute("INSERT INTO roots VALUES (?1)", [root.display().to_string()]).unwrap();
    c.execute(
        "INSERT INTO projects (id, path, name, daw, folder, size, mtime)
             VALUES (1, ?1, 'Other', 'FL Studio', ?2, 5, 1760000000)",
        [other.display().to_string(), other.parent().unwrap().display().to_string()],
    )
    .unwrap();
    drop(c);
    Library::open_read_only(&dir.join("library.db")).unwrap()
}

/// FIXES2#0: the day a song is deleted, or its drive dies, is the day it's looked for on this page. It's on the song
/// list as one that's only on the backup, and comes back from its card with its samples, from either format, whether
/// the library still knows it or not.
#[test]
fn a_song_thats_only_on_the_backup_is_on_the_list_and_comes_back() {
    use mo_app::backup::{
        HeldSong, Lost, NotGoing, OnBackup, PlanState, SongList, SongOrder, SongView, get_back, look, saves_on_backup,
        song_list,
    };
    use mo_backup::gone::Holdings;
    let stop = AtomicBool::new(false);
    let elsewhere = Elsewhere { free: None };
    let now = chrono::Local::now().naive_local();
    for (n, format) in [Format::Folders, Format::Zips].into_iter().enumerate() {
        let root = fixtures(&format!("backup-screen-held-{n}"));
        let music = root.join("music");
        let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
        let other = music.join("Other/Other.flp");
        let (kick, only) = (root.join("elsewhere/Kick.wav"), root.join("elsewhere/Only.wav"));
        let snare = music.join("Samples/Snare.wav");
        write(&save1, &flp(&only));
        write(&save2, &flp(&kick));
        for (p, b) in [(&other, &b"other"[..]), (&kick, b"kick"), (&only, b"only"), (&snare, b"snare")] {
            write(p, b);
        }
        let lib = two_songs(&root, [&save1, &save2], &other, &kick, &only, &snare);
        let (backup, data) = (root.join("backup"), root.join("app"));
        for folder in [&backup, &data] {
            fs::create_dir_all(folder).unwrap();
        }
        let mut settings = Settings {
            drive: Some(backup.clone()),
            format,
            level: Level::Full,
            folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
            ..Settings::default()
        };
        let before = prepare(&lib, &settings, None, &stop).unwrap();
        let mut holdings = Holdings::default();
        let news = look(&before, &settings, &mut holdings, &elsewhere, &stop).unwrap();
        assert!(news.songs.is_empty() && news.nothing_there(), "nothing's on the backup yet");
        let ran = run(&before, &settings, &stop, &|_| {});
        assert!(ran.last.ok && ran.was_empty, "{ran:?}");
        let mut held = |lib: &Library, settings: &Settings| -> (Prepared, Vec<HeldSong>) {
            let prepared = prepare(lib, settings, None, &stop).unwrap();
            let news = look(&prepared, settings, &mut holdings, &elsewhere, &stop).unwrap();
            assert!(!news.nothing_there());
            (prepared, news.songs.to_vec())
        };
        let what = |songs: &[HeldSong]| songs.iter().map(|s| (s.title.clone(), s.why)).collect::<Vec<_>>();
        let is = |title: &str, why| (title.to_owned(), why);
        assert_eq!(held(&lib, &settings).1, [], "all of it goes");

        // Its folder in the bin.
        fs::rename(music.join("Song"), root.join("binned")).unwrap();
        let (prepared, songs) = held(&lib, &settings);
        assert_eq!(what(&songs), [is("Song", NotGoing::Gone)], "{format:?}");
        assert_eq!(songs[0].id, 1, "the library's own");
        let list = |view: &SongView| -> SongList {
            let news = None;
            song_list(&settings, PlanState::Ready(&prepared), news, Some(&songs), view, now)
        };
        let all = list(&SongView::default());
        let rows: Vec<_> = all.rows.iter().map(|r| (r.title.as_str(), r.held, r.on)).collect();
        assert_eq!(rows, [("Other", None, true), ("Song", Some(NotGoing::Gone), false)]);
        assert_eq!((all.of, all.gone, all.left_out, all.line.as_str()), (2, 1, 0, "The 1 song goes"));
        assert!(all.all_on, "the tick over them is about the ones that go");
        assert_eq!(all.ticks(), [Some(3), None], "there's nothing to tick, so nothing to leave out or send to the bin");
        let gone = list(&SongView { only_gone: true, ..SongView::default() });
        assert_eq!((gone.rows.len(), gone.rows[0].id, gone.some_on), (1, 1, false));
        assert_eq!(list(&SongView { search: "son".to_owned(), ..SongView::default() }).rows.len(), 1);
        assert_eq!(list(&SongView { only_off: true, ..SongView::default() }).rows.len(), 0);
        let by_state = SongView { order: SongOrder::of("Backed up"), ..SongView::default() };
        assert_eq!(list(&by_state).rows[0].title, "Song", "one that's gone is among the first");
        // A plan worked out since that has it again: it's there once, as one that goes.
        let again = song_list(&settings, PlanState::Ready(&before), None, Some(&songs), &SongView::default(), now);
        assert_eq!((again.rows.len(), again.gone), (2, 0));

        // It comes back where its folder was: as the library knows it, and as only the backup does.
        let card = |lib: &Library, song: &HeldSong| -> OnBackup {
            let lost = Lost { key: song.key.clone(), title: song.title.clone() };
            let mut holdings = Holdings::default();
            saves_on_backup(lib, &backup, song.id, Some(&lost), &mut holdings, None, &stop).unwrap()
        };
        let known = card(&lib, &songs[0]);
        assert_eq!((known.title.as_str(), known.saves.len(), &known.lost), ("Song", 2, &None));
        let newer = made_anew(&root.join("anew"), &other, &music);
        let (_, lost) = held(&newer, &settings);
        assert_eq!(what(&lost), [is("Song", NotGoing::Gone)], "{format:?}: the zip's number is another song's now");
        assert!(lost[0].id > u64::from(u32::MAX), "none of the library's: {}", lost[0].id);
        let on = card(&newer, &lost[0]);
        assert_eq!((on.title.as_str(), on.saves.len(), on.line.as_str()), ("Song", 2, "FL Studio · 1 sample"));
        assert!(same_place(&on.starts_in(&on.saves[0]).unwrap(), &music));
        fs::rename(root.join("elsewhere"), root.join("elsewhere-gone")).unwrap();
        let at = on.saves.iter().position(|s| s.was.ends_with("Song_2.flp")).unwrap();
        let back = get_back(
            &newer,
            &backup,
            &on,
            &on.saves[at],
            &music,
            &data,
            &mut Holdings::default(),
            &elsewhere,
            &|_, _| {},
            &stop,
        )
        .unwrap();
        assert_eq!(back.line(), "Song_2 is back, with 1 sample");
        assert_eq!(back.back.folder, music.join("Song (from backup)"));
        assert_eq!(fs::read(back.back.folder.join("Samples/Kick.wav")).unwrap(), b"kick");
        assert!(!music.join("Song").exists(), "never put in its old place by itself");
        fs::remove_dir_all(&back.back.folder).unwrap();
        fs::rename(root.join("elsewhere-gone"), root.join("elsewhere")).unwrap();
        // Without its folder's drive, it goes with your other songs.
        let nowhere = if cfg!(windows) { r"Q:\No Such Drive\Song" } else { "/mnt/mo-no-such-drive/Song" };
        let mut away = on.saves[0].clone();
        away.was = Path::new(nowhere).join("Song.flp");
        assert!(same_place(&on.starts_in(&away).unwrap(), &music));

        // Moved, not gone: each of its saves is in your folders still.
        fs::rename(root.join("binned"), music.join("Moved")).unwrap();
        assert_eq!(held(&newer, &settings).1, [], "{format:?}");
        // And saved over since: the backup's older saves of it are still there to get back, but it isn't gone (LAST1#0).
        let (now_at, before_that) = (music.join("Moved/Song_2.flp"), root.join("as it was.flp"));
        fs::rename(&now_at, &before_that).unwrap();
        write(&now_at, b"worked on in its new folder");
        let (prepared, songs) = held(&newer, &settings);
        assert_eq!(what(&songs), [is("Song", NotGoing::Moved)], "{format:?}");
        let list = song_list(&settings, PlanState::Ready(&prepared), None, Some(&songs), &SongView::default(), now);
        assert_eq!((list.gone, list.rows.iter().filter(|r| r.held.is_some()).count()), (0, 1));
        fs::rename(&before_that, &now_at).unwrap();
        fs::rename(music.join("Moved"), music.join("Song")).unwrap();

        // Its folder off, or off the list: where it was, but the backup has it all the same.
        settings.folders[0].mode = Mode::Off;
        let (prepared, off) = held(&lib, &settings);
        assert!(prepared.picks.is_empty() && prepared.plan.copy.is_empty());
        assert_eq!(what(&off), [is("Other", NotGoing::FolderOff), is("Song", NotGoing::FolderOff)]);
        let list = song_list(&settings, PlanState::Ready(&prepared), None, Some(&off), &SongView::default(), now);
        assert_eq!((list.rows.len(), list.gone, list.of, list.some_on), (2, 0, 2, false), "they're not lost");
        settings.folders.clear();
        assert_eq!(what(&held(&lib, &settings).1), what(&off));
        // Gone from a folder that isn't on the list any more: still told.
        fs::rename(music.join("Song"), root.join("binned")).unwrap();
        assert_eq!(what(&held(&lib, &settings).1), [is("Other", NotGoing::FolderOff), is("Song", NotGoing::Gone)]);

        // The whole folder isn't there, and nothing else of yours is on its drive: it may not be plugged in.
        settings.folders = vec![Folder { path: music.clone(), mode: Mode::Slimmed }];
        fs::rename(&music, root.join("music-gone")).unwrap();
        let (prepared, away) = held(&lib, &settings);
        assert_eq!(what(&away), [is("Other", NotGoing::Away), is("Song", NotGoing::Away)]);
        let list = song_list(&settings, PlanState::Ready(&prepared), None, Some(&away), &SongView::default(), now);
        assert_eq!((list.rows.len(), list.gone, list.missing), (2, 2, true));
        // Something else of yours is on that drive: the folder is gone from it.
        write(&root.join("packs/Old.fxp"), b"preset");
        settings.add_folder(root.join("packs"));
        assert_eq!(what(&held(&lib, &settings).1), [is("Other", NotGoing::Gone), is("Song", NotGoing::Gone)]);
        fs::rename(root.join("music-gone"), &music).unwrap();
    }
}

/// A plain copy that isn't on the backup any more, whatever its list says, isn't offered; nor is anything of a backup
/// that was wiped, of which nothing is said any more either (FIXES2#3).
#[test]
fn nothing_is_said_to_be_on_a_backup_that_was_wiped() {
    use mo_app::backup::{BackedUp, Facts, PlanState, State, Tone, look, overview};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-wiped");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let (other, snare) = (music.join("Other/Other.flp"), music.join("Samples/Snare.wav"));
    let kick = root.join("elsewhere/Kick.wav");
    for (p, b) in [(&save1, &b"save1"[..]), (&save2, b"save2"), (&other, b"other"), (&snare, b"snare"), (&kick, b"k")] {
        write(p, b);
    }
    let lib = two_songs(&root, [&save1, &save2], &other, &kick, &kick, &snare);
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let stop = AtomicBool::new(false);
    let elsewhere = Elsewhere { free: None };
    let mut settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let ran = run(&prepared, &settings, &stop, &|_| {});
    settings.note_run(&backup, &ran);
    settings.note_held(&backup, 500);
    let mut backed = BackedUp::default();
    backed.add(&backup, &ran.went, ran.last.when);

    // The song is gone from your folders, and its copies were cleared from the backup in Explorer.
    let on_it = |file: &Path| mo_backup::plan::place_on_backup(&backup, file).unwrap();
    fs::remove_dir_all(music.join("Song")).unwrap();
    let mut holdings = Holdings::default();
    let after = prepare(&lib, &settings, None, &stop).unwrap();
    let mut songs = || {
        let news = look(&after, &settings, &mut holdings, &elsewhere, &stop).unwrap();
        assert!(!news.nothing_there());
        news.songs.iter().map(|s| s.title.clone()).collect::<Vec<_>>()
    };
    assert_eq!(songs(), ["Song"]);
    fs::remove_file(on_it(&save2)).unwrap();
    assert_eq!(songs(), ["Song"], "one of its saves is there still");
    fs::remove_file(on_it(&save1)).unwrap();
    assert_eq!(songs(), <[&str; 0]>::default());

    // Everything in it was deleted, but for the app's own hidden folder; then that too, or the folder was made again.
    for entry in fs::read_dir(&backup).unwrap().map(Result::unwrap) {
        if entry.file_name() != ".mo-backup" {
            fs::remove_dir_all(entry.path()).unwrap();
        }
    }
    for left_behind in [true, false] {
        if !left_behind {
            fs::remove_dir_all(&backup).unwrap();
            fs::create_dir(&backup).unwrap();
        }
        let news = look(&after, &settings, &mut Holdings::default(), &elsewhere, &stop).unwrap();
        assert!(news.nothing_there() && news.holds == 0 && news.songs.is_empty(), "{news:?}");
        assert_eq!(news.kept, vec![0; news.kept.len()]);
    }
    let news = look(&after, &settings, &mut Holdings::default(), &elsewhere, &stop).unwrap();
    let page = |settings: &Settings, news, was_gone| {
        let facts = Facts {
            settings,
            there: Some(There::Here),
            was_gone,
            room: None,
            plan: PlanState::Ready(&after),
            news,
            look_failed: None,
            running: None,
            now: ran.last.when,
        };
        overview(&facts).status
    };
    // Until it has been looked at, nothing's said of what's in a folder that was gone and is there again.
    let unsure = page(&settings, None, true);
    assert_eq!((unsure.state, unsure.lamp.sign, unsure.lamp.tone), (State::Looking, "backup", Tone::Quiet));
    assert!(unsure.head.ends_with("is there again") && unsure.line == "Looking for what's on it…", "{unsure:?}");
    assert_eq!((unsure.left.number.as_str(), unsure.trouble.as_str()), ("", ""));
    // Then it's a new one.
    assert!(settings.note_empty(&backup) && backed.forget(&backup));
    assert!(!settings.note_empty(&backup) && !backed.forget(&backup), "once");
    let fresh = page(&settings, Some(&news), false);
    assert_eq!((fresh.head.as_str(), fresh.line.as_str()), ("Not backed up yet", "3 files to back up"));
    assert_eq!((fresh.state, fresh.lamp.tone), (State::New, Tone::Care));
    let now = ran.last.when;
    assert_eq!(backed.song_line(Some(&backup), 1, now, now), "Not backed up yet");
    // A try that failed since stays said: it says nothing of what's there.
    settings.note_run(&backup, &mo_app::backup::Ran::not_looked(now, "Stopped"));
    assert!(!settings.note_empty(&backup) && settings.tried_here().is_some());
}

/// FIXES2#2 and #7: a sample folder whose drive is gone for good can be forgotten, so the page doesn't miss it for ever;
/// one deleted from a drive that's there is forgotten by itself.
#[test]
fn a_sample_folder_thats_gone_for_good_can_be_forgotten() {
    use mo_app::backup::{Facts, LastRun, PlanState, Ran, State, StaysOut, Tone, look, overview};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-forgotten");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    write(&save1, b"save1");
    write(&save2, b"save2");
    let splice = Path::new(if cfg!(windows) { r"Q:\No Such Drive\Splice" } else { "/mnt/mo-no-such-drive/Splice" });
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let lib = library(&root, &save1, &save2, &splice.join("Kick.wav"));
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup.clone()),
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    // One deleted from a drive that's there, one whose drive isn't, and a drive where nothing of yours is now.
    let deleted = root.join("deleted loops");
    settings.outside_seen.extend([splice.to_path_buf(), deleted.clone()]);
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert_eq!(prepared.outside_seen.iter().collect::<Vec<_>>(), [splice], "the other isn't waited for");
    assert_eq!(prepared.not_plugged_in(), [splice]);
    // With no folder on, nothing of yours is known to be on that drive: nothing's forgotten.
    let none_on = Settings { folders: Vec::new(), ..settings.clone() };
    let empty = prepare(&lib, &none_on, None, &stop).unwrap();
    assert_eq!(empty.outside_seen, settings.outside_seen);

    let page = |settings: &Settings, prepared: &Prepared| {
        let news = look(prepared, settings, &mut Holdings::default(), &Elsewhere { free: None }, &stop).unwrap();
        overview(&Facts {
            settings,
            there: Some(There::Here),
            was_gone: false,
            room: None,
            plan: PlanState::Ready(prepared),
            news: Some(&news),
            look_failed: None,
            running: None,
            now: chrono::Local::now().naive_local(),
        })
    };
    // With new files too, what isn't plugged in is said, and the light isn't green.
    let when = chrono::Local::now().naive_local();
    settings.last_run = Some(LastRun { when, ok: true, only_away: false, line: String::new() });
    settings.last_on = Some(backup.clone());
    let out = format!("1 sample in {} not plugged in", splice.display());
    let new = page(&settings, &prepared).status;
    assert_eq!((new.state, &new.stays_out, new.lamp.tone), (State::New, &out, Tone::Care));
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(!ran.last.ok && ran.last.only_away && ran.last.line.ends_with(&out), "{:?}", ran.last);
    settings.note_run(&backup, &ran);
    // Said once: as it is now, not as the last run had it.
    let shown = page(&settings, &prepared);
    assert_eq!((shown.status.state, shown.status.trouble.as_str()), (State::NotAll, ""));
    assert_eq!(shown.status.stays_out, out);
    assert!(shown.outside[0].can_forget);
    // Unticked it can be forgotten too, but until it is, its samples aren't on the backup.
    settings.set_outside(splice, false);
    let off = page(&settings, &prepared);
    assert!(off.outside[0].can_forget && off.status.state == State::NotAll);
    settings.set_outside(splice, true);

    // The × on its line: gone at once, before the plan is made again, and after.
    settings.forget_outside(splice);
    let settled = page(&settings, &prepared);
    assert!(settled.outside.is_empty() && settled.status.stays_out.is_empty(), "{settled:?}");
    assert_eq!((settled.status.state, settled.status.lamp.tone), (State::AllBackedUp, Tone::Good));
    assert!(StaysOut::of(&prepared, &Choices::of(&prepared, &settings)).is_empty());
    let file = root.join("backup.txt");
    settings.save(&file).unwrap();
    let mut settings = Settings::load(&file);
    assert_eq!(settings.forgotten.iter().collect::<Vec<_>>(), [splice]);
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert!(prepared.outside.is_empty() && prepared.outside_seen.is_empty(), "{:?}", prepared.outside);
    assert!(prepared.not_plugged_in().is_empty() && prepared.forgotten == settings.forgotten);
    assert!(run(&prepared, &settings, &stop, &|_| {}).last.ok, "the next backup doesn't miss it");

    // Back after all: known again by itself.
    let kick = root.join("elsewhere/Kick.wav");
    write(&kick, b"kick");
    let here = root.join("here");
    fs::create_dir_all(&here).unwrap();
    let lib = library(&here, &save1, &save2, &kick);
    settings.forget_outside(kick.parent().unwrap());
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert_eq!(prepared.outside[0].path, kick.parent().unwrap());
    assert!(prepared.outside_seen.contains(kick.parent().unwrap()));
    assert_eq!(prepared.forgotten.iter().collect::<Vec<_>>(), [splice]);
    assert_eq!(page(&settings, &prepared).outside.len(), 1);
    // A run that ended short for another reason is still said.
    let short = Ran { last: LastRun { ok: false, only_away: false, line: "1 couldn't go".into(), ..ran.last }, ..ran };
    settings.note_run(&backup, &short);
    assert_eq!(page(&settings, &prepared).status.trouble, "1 couldn't go");
}

/// FIXES2#5: a change of format copies the songs again, but nothing's new since the last backup.
#[test]
fn songs_to_copy_in_the_other_format_arent_news() {
    use mo_app::backup::{Facts, FilesCard, PlanState, SongState, SongView, State, look, overview, song_list};
    use mo_backup::gone::Holdings;
    let root = fixtures("backup-screen-other-format");
    let music = root.join("music");
    let (save1, save2) = (music.join("Song/Song.flp"), music.join("Song/Song_2.flp"));
    let (other, snare) = (music.join("Other/Other.flp"), music.join("Samples/Snare.wav"));
    for (p, b) in [(&save1, &b"save1"[..]), (&save2, b"save2"), (&other, b"other"), (&snare, b"snare")] {
        write(p, b);
    }
    let lib = two_songs(&root, [&save1, &save2], &other, &snare, &snare, &snare);
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let stop = AtomicBool::new(false);
    let mut settings = Settings {
        drive: Some(backup.clone()),
        level: Level::Full,
        folders: vec![Folder { path: music.clone(), mode: Mode::Slimmed }],
        ..Settings::default()
    };
    let page = |settings: &Settings, prepared: &Prepared| {
        let news = look(prepared, settings, &mut Holdings::default(), &Elsewhere { free: None }, &stop).unwrap();
        let now = chrono::Local::now().naive_local();
        let plan = PlanState::Ready(prepared);
        let list = song_list(settings, plan, Some(&news), Some(&news.songs), &SongView::default(), now);
        let states: Vec<SongState> = list.rows.iter().map(|r| r.state).collect();
        let facts = Facts {
            settings,
            there: Some(There::Here),
            was_gone: false,
            room: None,
            plan,
            news: Some(&news),
            look_failed: None,
            running: None,
            now,
        };
        (overview(&facts).status, states, FilesCard::new_since(prepared, settings, &news))
    };
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.last.ok, "{:?}", ran.last);
    settings.note_run(&backup, &ran);
    settings.format = Format::Zips;
    let (status, states, files) = page(&settings, &prepared);
    assert_eq!((status.state, status.line.as_str()), (State::New, "3 files to copy as zips"));
    assert_eq!(status.right.words, "to copy");
    assert_eq!(states, [SongState::BackedUp; 2], "they're on the backup");
    assert_eq!((files.title.as_str(), files.rows.len()), ("Files to copy", 3));
    assert_eq!(files.line, "3 files · all of them on the backup in the other format");
    // A save since is news.
    write(&save2, b"save2 again");
    let changed = prepare(&lib, &settings, None, &stop).unwrap();
    let (status, states, files) = page(&settings, &changed);
    assert_eq!(status.line, "1 new file since then · 2 to copy as zips");
    assert_eq!(states, [SongState::BackedUp, SongState::NewSave]);
    assert_eq!(files.line, "3 files · 2 of them on the backup in the other format");
    // The run does it, and the other way round is the same.
    let ran = run(&changed, &settings, &stop, &|_| {});
    assert!(ran.last.ok, "{:?}", ran.last);
    assert_eq!(page(&settings, &changed).0.state, State::AllBackedUp);
    settings.format = Format::Folders;
    let (status, states, _) = page(&settings, &changed);
    assert_eq!(status.line, "3 files to copy as plain folders");
    assert_eq!(states, [SongState::BackedUp; 2]);
}
