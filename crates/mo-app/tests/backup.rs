//! The backup screen's work from start to end, on folders and a small library made in the test build's own folder:
//! never a real music folder or drive.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use mo_app::backup::{Choices, Format, Prepared, Settings, prepare_on, run, run_on};
use mo_backup::folders::{Folder, Mode};
use mo_backup::pack::SONGS;
use mo_backup::plan::{LeftOut, Level};
use mo_library::Library;
use mo_space::folder_move::Drives;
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
    use mo_app::backup::{PlanState, SongView, song_list};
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
    let list = song_list(&settings, PlanState::Ready(&prepared), &SongView::default(), now);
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
    let list = song_list(&settings, PlanState::Ready(&prepared), &SongView::default(), now);
    assert_eq!(list.line, "1 of 2 songs left out");
    assert!(!list.all_on && list.some_on);
    let off = SongView { only_off: true, ..SongView::default() };
    let list = song_list(&settings, PlanState::Ready(&prepared), &off, now);
    assert_eq!(list.rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Song"]);
    let search = SongView { search: "oth".to_owned(), ..SongView::default() };
    let list = song_list(&settings, PlanState::Ready(&prepared), &search, now);
    assert_eq!(list.rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Other"]);

    // The run takes only "Other": one zip, and only it counts as backed up.
    settings.format = Format::Zips;
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert_eq!(ran.went.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [3]);
    let zips: Vec<_> = fs::read_dir(backup.join(SONGS)).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(zips.len(), 1, "{zips:?}");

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
    // Its room is told before anything is copied, and nothing is.
    let short = run(&prepared, &settings, &stop, &|_| {});
    assert!(short.last.line.starts_with("Not enough room on drive · "), "{}", short.last.line);
    assert!(short.short.is_some() && !short.finished && short.went.is_empty());
    assert!(!drive.at.join(SONGS).exists());
    // One whose room can't be told (or that something else fills meanwhile).
    let ran = run_on(&prepared, &settings, &Elsewhere { free: None }, &stop, &|_| {});
    assert_eq!(ran.last.line, "The backup drive is full · 1 of 1 song went");
    assert!(!ran.last.ok && !ran.finished);
    assert_eq!(ran.went.len(), 1, "the song counts as backed up");
    assert!(drive.at.join(SONGS).join("Song.zip").is_file());
    // Nothing half-done is left of the sample.
    assert!(!on_backup(&drive.at, "Kick.wav") && !on_backup(&drive.at, "Kick.wav.mo-part"));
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
    let list = song_list(&settings, PlanState::Ready(&prepared), &SongView::default(), now);
    assert!(list.rows[0].on && list.rows[0].always);
    assert_eq!(list.line, "The 1 song goes");
    assert!(song_goes(&settings, 1, &save2));
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert_eq!(ran.went.len(), 1);
    // Slimmed, the tick counts, and the multisample stays out with the song.
    settings.folders[0].mode = Mode::Slimmed;
    let prepared = prepare(&lib, &settings, None, &stop).unwrap();
    assert!(!prepared.picks[0].always && !song_goes(&settings, 1, &save2));
    assert_eq!(going(&prepared, &settings), [kick.as_path()]);
}

/// BK-17 and ZA#1: what isn't backed up is never missing without a word: a listed folder inside the backup's own place,
/// and a link to a folder that isn't on the list.
#[test]
fn a_folder_inside_the_backup_and_a_link_are_said() {
    use mo_app::backup::{IN_BACKUP, PlanState, page_lines, place_for};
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
    let lines = page_lines(&settings, None, PlanState::Ready(&prepared), now);
    assert_eq!(lines.folders[1].size, IN_BACKUP);
    if linked {
        let link = lines.left_out.iter().find(|l| l.0 == "Links to other folders").unwrap();
        assert_eq!((link.1.ends_with("· 1 link"), link.2.as_str()), (true, ""), "{link:?}");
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
    use mo_app::backup::prepare as prepare_here;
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
        assert_eq!(before.song(&prepared.picks[0], &settings), SongState::NewSave);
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
            Progress::Looking => None,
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
    let good = Ran { finished: true, holds: Some(700), ..Ran::not_looked(when(20), "3 checked · 1 new or changed") };
    s.note_run(&here, &good);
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
