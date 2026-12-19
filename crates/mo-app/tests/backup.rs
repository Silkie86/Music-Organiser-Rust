//! The backup screen's work from start to end, on folders and a small library made in the test build's own folder:
//! never a real music folder or drive.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use mo_app::backup::{Format, Settings, prepare, run};
use mo_backup::folders::{Folder, Mode};
use mo_backup::pack::SONGS;
use mo_backup::plan::{LeftOut, Level};
use mo_library::Library;
use mo_space::prints::Prints;
use rusqlite::Connection;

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
    assert_eq!(ran.went, vec![(1, prepared.newest[0].2)]);
    assert_eq!(prepared.newest[0].1, save2);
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
    assert!(prepared.songs[0].files.iter().all(|f| !f.ends_with("Kick.wav")), "the sample isn't in the song's zip");
    let zips: Vec<_> = fs::read_dir(backup.join(SONGS)).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(zips.len(), 1);

    // The preset changes: the copy it replaces is kept in Older versions, and the run says so (the Older versions
    // card is read again only then).
    write(&preset, b"preset, changed");
    settings.format = Format::Folders;
    let ran = run(&prepared, &settings, &stop, &|_| {});
    assert!(ran.last.line.starts_with("4 checked · 1 new or changed"), "{}", ran.last.line);
    assert_eq!(ran.kept_older, 1);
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
    assert!(!prepared.songs[0].files.iter().any(|f| f.ends_with("Kick.wav")), "{:?}", prepared.songs[0].files);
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
    use mo_app::backup::{PlanState, SongView, song_list, songs_left_out, with_songs_left_out};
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
    let (files, bytes) = songs_left_out(&prepared, &settings.skip_songs);
    assert_eq!(files, 4, "two saves, the bounce and the sample only it uses");
    let picked = with_songs_left_out(&prepared, &settings.skip_songs);
    assert_eq!(picked.plan.copy_bytes(), prepared.plan.copy_bytes() - bytes);
    let going: Vec<&Path> = picked.plan.copy.iter().map(|f| f.path.as_path()).collect();
    for out in [&save1, &save2, &bounce, &only] {
        assert!(!going.contains(&out.as_path()), "{} stays out", out.display());
        assert!(
            picked.plan.left_out.iter().any(|s| s.file.path == *out && s.why == LeftOut::SongOff),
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
    let picked = with_songs_left_out(&prepared, &settings.skip_songs);
    let going: Vec<&Path> = picked.plan.copy.iter().map(|f| f.path.as_path()).collect();
    assert!(!going.contains(&kick.as_path()) && going.contains(&snare.as_path()));
    assert!(picked.songs.is_empty() && picked.newest.is_empty());

    // Ticked again: nothing is copied, the plan is borrowed as it is.
    settings.set_songs([1, 3], true);
    assert!(matches!(with_songs_left_out(&prepared, &settings.skip_songs), std::borrow::Cow::Borrowed(_)));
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
    assert_eq!(prepared.newest.len(), 1);
    assert_eq!(prepared.newest[0].1, save1, "the save that's off can't be the song's newest");
}
