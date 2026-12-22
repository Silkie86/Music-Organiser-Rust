//! The backup list: what goes and what's left out. Only made-up paths: nothing here reads or writes a folder.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use mo_backup::folders::{Folder, Mode};
use mo_backup::plan::{BigSaves, Folders, LeftOut, Level, Listed, Rules, SongInfo, Used, place_on_backup, plan};
use mo_formats::dates::RealDates;
use mo_space::size::FileEntry;
use mo_space::song::{CompactItem, CompactKind, SongSave, SongSpaceReport};

const MB: u64 = 1 << 20;

/// The backup somewhere none of the test's files are, and no folder marked "always".
fn nowhere() -> Folders<'static> {
    static NONE: std::sync::LazyLock<Listed> = std::sync::LazyLock::new(Listed::default);
    Folders { backup: Path::new("/backup"), listed: &NONE }
}

/// A folder list, in its order.
fn listed(list: &[(&str, Mode)]) -> Listed {
    let list: Vec<Folder> = list.iter().map(|(p, mode)| Folder { path: PathBuf::from(p), mode: *mode }).collect();
    Listed::new(&list)
}

/// A save, written `hours` after noon on 14 March 2026.
fn save(path: &str, hours: i64) -> SongSave {
    SongSave {
        path: path.to_owned(),
        size: 0,
        modified: NaiveDate::from_ymd_opt(2026, 3, 14).unwrap().and_hms_opt(12, 0, 0).unwrap()
            + chrono::TimeDelta::hours(hours),
    }
}

fn file(path: &str, size: u64) -> FileEntry {
    FileEntry {
        path: PathBuf::from(path),
        size,
        modified: NaiveDate::from_ymd_opt(2026, 3, 14).unwrap().and_hms_opt(12, 0, 0).unwrap(),
    }
}

fn item(kind: CompactKind, path: &str) -> CompactItem {
    CompactItem { kind, path: path.to_owned(), bytes: 0, modified: None, same_as: None }
}

fn why(p: &mo_backup::plan::Plan, path: &str) -> Option<LeftOut> {
    p.left_out.iter().find(|s| s.file.path == Path::new(path)).map(|s| s.why)
}

fn goes(p: &mo_backup::plan::Plan, path: &str) -> bool {
    p.copy.iter().any(|f| f.path == Path::new(path))
}

#[test]
fn big_saves_from_the_middle_of_a_sitting_stay_out_small_ones_go() {
    let report = SongSpaceReport {
        items: vec![
            item(CompactKind::ThinnedSave, "/music/Song/Song 2.flp"),
            item(CompactKind::ThinnedSave, "/music/Song/Song 3.flp"),
        ],
        ..SongSpaceReport::default()
    };
    // In name order, not newest first: the newest is found by when it was saved.
    let saves = [
        save("/music/Song/Song 2.flp", 1),
        save("/music/Song/Song 3.flp", 2),
        save("/music/Song/Song 4.flp", 30),
        save("/music/Song/Song.flp", 0),
    ];
    let files = vec![
        file("/music/Song/Song.flp", 6 * MB),
        file("/music/Song/Song 2.flp", 6 * MB),
        file("/music/Song/Song 3.flp", MB),
        file("/music/Song/Song 4.flp", 6 * MB),
    ];
    let songs = [SongInfo { report: &report, saves: &saves, milestones: &[] }];
    let p = plan(files.clone(), &songs, &Used::default(), nowhere(), Rules::default());
    assert!(goes(&p, "/music/Song/Song.flp"), "the first save goes");
    assert_eq!(why(&p, "/music/Song/Song 2.flp"), Some(LeftOut::MidSittingSave));
    assert!(goes(&p, "/music/Song/Song 3.flp"), "a small save goes even from the middle of a sitting");
    assert!(goes(&p, "/music/Song/Song 4.flp"), "the newest goes");
    assert_eq!(p.copy_bytes(), 13 * MB);
    assert_eq!(p.left_out_bytes(), 6 * MB);

    let newest_only = Rules { big_saves: BigSaves::NewestOnly, ..Rules::default() };
    let p = plan(files, &songs, &Used::default(), nowhere(), newest_only);
    assert_eq!(why(&p, "/music/Song/Song.flp"), Some(LeftOut::OlderBigSave));
    assert!(goes(&p, "/music/Song/Song 3.flp"), "small saves still go");
    assert!(goes(&p, "/music/Song/Song 4.flp"));
}

/// A save written at a date that isn't real (mo_formats::dates): 31 Dec 2099, or none (1970).
fn dated(path: &str, when: chrono::NaiveDateTime) -> SongSave {
    SongSave { path: path.to_owned(), size: 0, modified: when }
}

#[test]
fn a_save_with_no_real_date_is_never_the_newest_nor_left_out_as_older() {
    // Song 9 says 2099 and Song 0 has no date: neither says when it was written. The newest is Song 4, the first
    // Song.
    let to_come = NaiveDate::from_ymd_opt(2099, 12, 31).unwrap().and_hms_opt(12, 0, 0).unwrap();
    let saves = [
        save("/music/Song/Song.flp", 0),
        save("/music/Song/Song 2.flp", 1),
        save("/music/Song/Song 4.flp", 30),
        dated("/music/Song/Song 9.flp", to_come),
        dated("/music/Song/Song 0.flp", chrono::NaiveDateTime::default()),
    ];
    let real = RealDates::now();
    assert_eq!(mo_backup::plan::newest_save(&saves, &real).map(|s| s.path.as_str()), Some("/music/Song/Song 4.flp"));
    let mut m: Vec<String> = mo_backup::plan::milestones(&saves, &[], &real).into_iter().collect();
    m.sort();
    // The first (with a real date), the newest, the last of each sitting, and each save with no real date.
    assert_eq!(
        m,
        [
            "/MUSIC/SONG/SONG 0.FLP",
            "/MUSIC/SONG/SONG 2.FLP",
            "/MUSIC/SONG/SONG 4.FLP",
            "/MUSIC/SONG/SONG 9.FLP",
            "/MUSIC/SONG/SONG.FLP"
        ]
    );
    // With none real, the newest is of all of them.
    let none_real = [dated("/s/a.flp", chrono::NaiveDateTime::default()), dated("/s/b.flp", to_come)];
    assert_eq!(mo_backup::plan::newest_save(&none_real, &real).map(|s| s.path.as_str()), Some("/s/b.flp"));

    // Only the newest of the big saves: Song 4, not the one dated 2099; and the ones with no real date go too.
    let report = SongSpaceReport::default();
    let songs = [SongInfo { report: &report, saves: &saves, milestones: &[] }];
    let files: Vec<FileEntry> = saves.iter().map(|s| file(&s.path, 6 * MB)).collect();
    let newest_only = Rules { big_saves: BigSaves::NewestOnly, ..Rules::default() };
    let p = plan(files, &songs, &Used::default(), nowhere(), newest_only);
    for kept in ["Song 4.flp", "Song 9.flp", "Song 0.flp"] {
        assert!(goes(&p, &format!("/music/Song/{kept}")), "{kept}");
    }
    assert_eq!(why(&p, "/music/Song/Song.flp"), Some(LeftOut::OlderBigSave));
    assert_eq!(why(&p, "/music/Song/Song 2.flp"), Some(LeftOut::OlderBigSave));
    // But a byte-for-byte copy of a save that goes stays out, as any copy does.
    let copy = SongSpaceReport { items: vec![item(CompactKind::SameSave, "/music/Song/Song 9.flp")], ..report };
    let songs = [SongInfo { report: &copy, saves: &saves, milestones: &[] }];
    let files: Vec<FileEntry> = saves.iter().map(|s| file(&s.path, 6 * MB)).collect();
    let p = plan(files, &songs, &Used::default(), nowhere(), newest_only);
    assert_eq!(why(&p, "/music/Song/Song 9.flp"), Some(LeftOut::SameSave));
    assert!(goes(&p, "/music/Song/Song 0.flp"));
}

#[test]
fn copies_old_autosaves_and_caches_stay_out_at_any_size() {
    let report = SongSpaceReport {
        items: vec![
            item(CompactKind::SameSave, "/music/S1/Tune copy.song"),
            item(CompactKind::Backup, "/music/Backup/Tune overwritten at 1.flp"),
            item(CompactKind::Cache, "/music/S1/Cache"),
        ],
        ..SongSpaceReport::default()
    };
    let saves = [save("/music/S1/Tune.song", 0), save("/music/S1/Tune copy.song", 0)];
    let files = vec![
        file("/music/S1/Tune.song", 100),
        file("/music/S1/Tune copy.song", 100),
        file("/music/Backup/Tune overwritten at 1.flp", 100),
        file("/music/S1/Cache/waves/a.cache", 100),
        file("/music/S1/Cachet.txt", 100),
    ];
    let p = plan(
        files,
        &[SongInfo { report: &report, saves: &saves, milestones: &[] }],
        &Used::default(),
        nowhere(),
        Rules::default(),
    );
    assert_eq!(why(&p, "/music/S1/Tune copy.song"), Some(LeftOut::SameSave));
    assert_eq!(why(&p, "/music/Backup/Tune overwritten at 1.flp"), Some(LeftOut::OldAutosave));
    assert_eq!(why(&p, "/music/S1/Cache/waves/a.cache"), Some(LeftOut::Cache));
    assert!(goes(&p, "/music/S1/Cachet.txt"), "only what's inside the cache folder");
    assert!(goes(&p, "/music/S1/Tune.song"));
}

#[test]
fn big_sounds_go_only_when_a_project_uses_them() {
    // Projects keep paths from the PC that saved them: a sample counts as used by name too.
    let used = Used::new(["C:/Old PC/Samples/Big Pad.wav", "/samples/Used Loop.WAV"]);
    let files = vec![
        file("/samples/Big Pad.wav", 50 * MB),
        file("/samples/used loop.wav", 50 * MB),
        file("/samples/Unused Stem.wav", 50 * MB),
        file("/samples/Small Unused.wav", MB),
        file("/samples/Library.nkx", 50 * MB),
        file("/videos/Gig.mp4", 500 * MB),
        file("/music/Huge.flp", 80 * MB),
    ];
    let p = plan(files.clone(), &[], &used, nowhere(), Rules::default());
    assert!(goes(&p, "/samples/Big Pad.wav"), "used by name");
    assert!(goes(&p, "/samples/used loop.wav"), "letter case aside");
    assert_eq!(why(&p, "/samples/Unused Stem.wav"), Some(LeftOut::UnusedSound));
    assert!(goes(&p, "/samples/Small Unused.wav"), "small unused sounds still go");
    assert!(goes(&p, "/samples/Library.nkx"), "a plugin uses sample libraries: they go unless you say");
    assert!(goes(&p, "/videos/Gig.mp4"), "a big file of a kind that isn't a sound goes");
    assert!(goes(&p, "/music/Huge.flp"), "a big project is never taken for a sound");

    let lean = Rules { leave_out_unused_libraries: true, ..Rules::default() };
    let p = plan(files, &[], &used, nowhere(), lean);
    assert_eq!(why(&p, "/samples/Library.nkx"), Some(LeftOut::UnusedSound));
    assert_eq!(p.left_out[0].file.path, Path::new("/samples/Library.nkx"), "biggest first, then by path");
}

#[test]
fn a_songs_own_audio_goes_even_when_no_project_names_it() {
    // A mixdown, a stem or a recording beside a save, or anywhere in a song's own folder, is your music.
    let report = SongSpaceReport { own_folder: true, folder: "/music/Song".to_owned(), ..SongSpaceReport::default() };
    let saves = [save("/music/Song/Song.flp", 0), save("/projects/Other.flp", 0)];
    let files = vec![
        file("/music/Song/Bounces/Final.wav", 40 * MB),
        file("/projects/Other mixdown.wav", 40 * MB),
        file("/projects/Samples/Unused.wav", 40 * MB),
        file("/exports/Old master.wav", 40 * MB),
    ];
    let songs = [SongInfo { report: &report, saves: &saves, milestones: &[] }];
    let p = plan(files.clone(), &songs, &Used::default(), nowhere(), Rules::default());
    assert!(goes(&p, "/music/Song/Bounces/Final.wav"));
    assert!(goes(&p, "/projects/Other mixdown.wav"), "right beside a save");
    assert_eq!(why(&p, "/projects/Samples/Unused.wav"), Some(LeftOut::UnusedSound), "only right beside a save");
    assert_eq!(why(&p, "/exports/Old master.wav"), Some(LeftOut::UnusedSound));

    let whole = listed(&[("/exports", Mode::Whole)]);
    let p = plan(
        files,
        &songs,
        &Used::default(),
        Folders { backup: Path::new("/backup"), listed: &whole },
        Rules::default(),
    );
    assert!(goes(&p, "/exports/Old master.wav"), "a folder you mark always goes");
}

/// The whole-app review of 19 Dec, AB-3: Live keeps old sets in its Backup folder, which made the backup take an Ableton
/// song's folder for a shared one and leave out a long recording the set doesn't use now. Those sets, the saves you made
/// before, go too, at every level.
#[test]
fn an_ableton_songs_recordings_go_beside_lives_own_backups() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-backup-ableton");
    let _ = std::fs::remove_dir_all(&root);
    let song = root.join("Night Project");
    for (rel, bytes) in [("Night.als", 7), ("Backup/Night [2026-12-01 101500].als", 4), ("Samples/Recorded/A.wav", 9)] {
        let at = song.join(rel);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, vec![0u8; bytes]).unwrap();
    }
    let path = |rel: &str| song.join(rel).to_string_lossy().into_owned();
    let saves = [save(&path("Night.als"), 0)];
    let roots = [root.to_string_lossy().into_owned()];
    let never = std::sync::atomic::AtomicBool::new(false);
    let kept = path("Backup/Night [2026-12-01 101500].als");
    for (level, keep_backups) in [(Level::Slim, 5), (Level::Essentials, 0)] {
        // As the backup asks at each level.
        let settings = mo_space::song::CompactSettings { keep_backups, ..Default::default() };
        let report = mo_space::song::measure(&saves, &roots, &[], settings, None, &never).unwrap();
        let songs = [SongInfo { report: &report, saves: &saves, milestones: &[] }];
        let files = vec![file(&path("Night.als"), 7), file(&kept, 4), file(&path("Samples/Recorded/A.wav"), 40 * MB)];
        let p = plan(files, &songs, &Used::default(), nowhere(), Rules { level, ..Rules::default() });
        assert!(goes(&p, &path("Samples/Recorded/A.wav")), "{:?}", p.left_out);
        assert!(goes(&p, &kept), "{:?}", p.left_out);
    }
}

#[test]
fn the_newest_save_goes_whatever_another_songs_list_says() {
    let a = SongSpaceReport::default();
    let b = SongSpaceReport {
        items: vec![item(CompactKind::ThinnedSave, "/music/Song.flp"), item(CompactKind::SameSave, "/music/Song.flp")],
        ..SongSpaceReport::default()
    };
    let a_saves = [save("/music/Song.flp", 5)];
    let b_saves = [save("/music/Song.flp", 5), save("/music/Song 9.flp", 9)];
    let songs = [
        SongInfo { report: &a, saves: &a_saves, milestones: &[] },
        SongInfo { report: &b, saves: &b_saves, milestones: &[] },
    ];
    let p = plan(vec![file("/music/Song.flp", 50 * MB)], &songs, &Used::default(), nowhere(), Rules::default());
    assert!(goes(&p, "/music/Song.flp"));
}

#[test]
fn the_backup_never_copies_itself() {
    let files = vec![file("/music/Backup of music/music/a.wav", 10), file("/music/a.wav", 10)];
    let folders = Folders { backup: Path::new("/music/Backup of music"), ..nowhere() };
    let p = plan(files, &[], &Used::default(), folders, Rules::default());
    assert_eq!(p.copy.len(), 1);
    assert!(goes(&p, "/music/a.wav"));
    assert!(p.left_out.is_empty());
}

#[test]
fn a_file_met_twice_goes_once() {
    let files = vec![file("/music/a.mid", 10), file("/music/a.mid", 10), file("/music/A.MID", 10)];
    let p = plan(files, &[], &Used::default(), nowhere(), Rules::default());
    // Windows ignores letter case in names; a Mac or Linux can hold both.
    assert_eq!(p.copy.len(), if cfg!(windows) { 1 } else { 2 });
}

#[test]
fn place_on_backup_keeps_the_path_under_the_drive() {
    #[cfg(windows)]
    {
        assert_eq!(
            place_on_backup(Path::new(r"E:\Music Backup"), Path::new(r"i:\Fl Studio Data\x.flp")),
            Some(PathBuf::from(r"E:\Music Backup\I\Fl Studio Data\x.flp"))
        );
        assert_eq!(
            place_on_backup(Path::new(r"E:\B"), Path::new(r"\\nas\music\a.wav")),
            Some(PathBuf::from(r"E:\B\Network\nas\music\a.wav"))
        );
        assert_eq!(place_on_backup(Path::new(r"E:\B"), Path::new(r"I:\a\..\b.wav")), None);
    }
    assert_eq!(
        place_on_backup(Path::new("/backup"), Path::new("/home/me/x.flp")),
        if cfg!(windows) { None } else { Some(PathBuf::from("/backup/home/me/x.flp")) }
    );
    assert_eq!(place_on_backup(Path::new("/backup"), Path::new("relative/x.flp")), None);
    assert_eq!(place_on_backup(Path::new("/backup"), Path::new("/a/../b")), None);
}

#[test]
fn essentials_keeps_only_milestone_saves_and_full_keeps_everything() {
    let report = SongSpaceReport {
        items: vec![
            item(CompactKind::ThinnedSave, "/music/Song/Song 2.flp"),
            item(CompactKind::Backup, "/music/Backup/Song old.flp"),
        ],
        ..SongSpaceReport::default()
    };
    // Day 1: saves at 0 h, 1 h, 2 h; day 2 (24 h on): 25 h and 26 h; the newest at 50 h.
    let saves = [
        save("/music/Song/Song.flp", 0),
        save("/music/Song/Song 2.flp", 1),
        save("/music/Song/Song 3.flp", 2),
        save("/music/Song/Song 4.flp", 25),
        save("/music/Song/Song 5.flp", 26),
        save("/music/Song/Song 6.flp", 50),
    ];
    let marked = ["/music/Song/Song 4.flp".to_owned()];
    let mut files: Vec<FileEntry> = saves.iter().map(|s| file(&s.path, MB)).collect();
    files.push(file("/music/Backup/Song old.flp", MB));
    files.push(file("/samples/Unused.wav", 50 * MB));
    let songs = [SongInfo { report: &report, saves: &saves, milestones: &marked }];

    let essentials = Rules { level: Level::Essentials, ..Rules::default() };
    let p = plan(files.clone(), &songs, &Used::default(), nowhere(), essentials);
    for kept in ["Song.flp", "Song 3.flp", "Song 4.flp", "Song 5.flp", "Song 6.flp"] {
        assert!(goes(&p, &format!("/music/Song/{kept}")), "{kept}: first, last of each day, marked, newest");
    }
    assert_eq!(why(&p, "/music/Song/Song 2.flp"), Some(LeftOut::NotMilestone), "even a small save");
    assert_eq!(why(&p, "/music/Backup/Song old.flp"), Some(LeftOut::OldAutosave));
    assert_eq!(why(&p, "/samples/Unused.wav"), Some(LeftOut::UnusedSound));

    let full = Rules { level: Level::Full, ..Rules::default() };
    let p = plan(files, &songs, &Used::default(), nowhere(), full);
    assert!(p.left_out.is_empty());
    assert_eq!(p.copy.len(), 8);
}

#[test]
fn a_sitting_past_midnight_gives_one_milestone() {
    // Noon + 11.5 h = 23:30, then 23:50, 00:10 and 01:00: one sitting, so only 01:00 (and the first save) count.
    let at = |m: i64| SongSave {
        path: format!("/s/{m}.flp"),
        size: 0,
        modified: NaiveDate::from_ymd_opt(2026, 3, 14).unwrap().and_hms_opt(12, 0, 0).unwrap()
            + chrono::TimeDelta::minutes(m),
    };
    let saves = [at(0), at(690), at(710), at(730), at(780)];
    let m = mo_backup::plan::milestones(&saves, &[], &RealDates::now());
    let mut got: Vec<&str> = m.iter().map(String::as_str).collect();
    got.sort();
    assert_eq!(got, ["/S/0.FLP", "/S/780.FLP"]);
}

#[test]
fn a_marked_save_goes_at_any_level() {
    let report = SongSpaceReport {
        items: vec![item(CompactKind::ThinnedSave, "/music/Song 2.flp")],
        ..SongSpaceReport::default()
    };
    let saves = [save("/music/Song.flp", 0), save("/music/Song 2.flp", 1), save("/music/Song 3.flp", 2)];
    let marked = ["/music/Song 2.flp".to_owned()];
    let songs = [SongInfo { report: &report, saves: &saves, milestones: &marked }];
    let p = plan(vec![file("/music/Song 2.flp", 50 * MB)], &songs, &Used::default(), nowhere(), Rules::default());
    assert!(goes(&p, "/music/Song 2.flp"));
}

#[test]
fn big_changes_are_where_the_song_grew_or_lost_a_lot() {
    use mo_backup::plan::{SaveShape, big_changes};
    let shape = |n: i64, tracks: u32, samples: u32, beats: Option<f64>| SaveShape {
        path: format!("/s/{n}.flp"),
        modified: NaiveDate::from_ymd_opt(2026, 3, 14).unwrap().and_hms_opt(12, 0, 0).unwrap()
            + chrono::TimeDelta::hours(n),
        tracks: Some(tracks),
        plugins: 4,
        samples,
        length_beats: beats,
    };
    let saves = [
        shape(0, 4, 10, Some(64.0)),
        shape(1, 5, 11, Some(64.0)),  // small tweaks
        shape(2, 9, 11, Some(64.0)),  // four tracks added: big
        shape(3, 9, 11, Some(128.0)), // twice as long: big
        shape(4, 9, 12, Some(136.0)), // 8 beats more: small
        shape(5, 9, 2, Some(136.0)),  // ten samples taken away: the save before keeps them
        shape(6, 9, 2, None),         // length not known: no change counted
    ];
    let mut got = big_changes(&saves);
    got.sort();
    assert_eq!(got, ["/s/2.flp", "/s/3.flp", "/s/4.flp"]);

    // Up a lot, then down a lot: the save in the middle once.
    let up_down = [shape(0, 4, 10, None), shape(1, 9, 10, None), shape(2, 2, 10, None)];
    assert_eq!(big_changes(&up_down), ["/s/1.flp"]);

    // A save whose tracks aren't known is no big change in tracks.
    let mut unknown = [shape(0, 4, 10, None), shape(1, 9, 10, None)];
    unknown[0].tracks = None;
    assert!(big_changes(&unknown).is_empty());
}

#[test]
fn everything_in_a_whole_folder_goes_whatever_the_level() {
    // Review 2026-11-03 (high): a Whole folder kept only its unused sounds; its saves, autosaves and caches were still
    // left out by the level.
    let report = SongSpaceReport {
        items: vec![
            item(CompactKind::SameSave, "/bitwig/Projects/Tune/Tune copy.bwproject"),
            item(CompactKind::ThinnedSave, "/bitwig/Projects/Tune/Tune 2.bwproject"),
            item(CompactKind::Backup, "/bitwig/Projects/Tune/autosave/Tune 1.bwproject"),
            item(CompactKind::Cache, "/bitwig/Projects/Tune/Cache"),
        ],
        ..SongSpaceReport::default()
    };
    let saves = [
        save("/bitwig/Projects/Tune/Tune.bwproject", 0),
        save("/bitwig/Projects/Tune/Tune 2.bwproject", 1),
        save("/bitwig/Projects/Tune/Tune copy.bwproject", 2),
        save("/bitwig/Projects/Tune/Tune 3.bwproject", 30),
    ];
    let files = vec![
        file("/bitwig/Projects/Tune/Tune.bwproject", 6 * MB),
        file("/bitwig/Projects/Tune/Tune 2.bwproject", 6 * MB),
        file("/bitwig/Projects/Tune/Tune copy.bwproject", 6 * MB),
        file("/bitwig/Projects/Tune/Tune 3.bwproject", 6 * MB),
        file("/bitwig/Projects/Tune/autosave/Tune 1.bwproject", 6 * MB),
        file("/bitwig/Projects/Tune/Cache/a.cache", 100),
        file("/bitwig/Projects/Tune/Unused take.wav", 40 * MB),
    ];
    let songs = [SongInfo { report: &report, saves: &saves, milestones: &[] }];
    let list = listed(&[("/bitwig/Projects", Mode::Whole)]);
    let whole = Folders { backup: Path::new("/backup"), listed: &list };
    for level in [Level::Slim, Level::Essentials] {
        let rules = Rules { level, big_saves: BigSaves::NewestOnly, ..Rules::default() };
        let p = plan(files.clone(), &songs, &Used::default(), whole, rules);
        assert!(p.left_out.is_empty(), "{level:?}: {:?}", p.left_out);
        assert_eq!(p.copy.len(), files.len());
        // The same files outside a Whole folder are left out, so the test means something.
        let p = plan(files.clone(), &songs, &Used::default(), nowhere(), rules);
        assert!(!p.left_out.is_empty(), "{level:?}");
    }
}

#[test]
fn a_slimmed_folder_inside_a_whole_one_keeps_its_choice() {
    let report = SongSpaceReport {
        items: vec![item(CompactKind::Backup, "/music/Backup/Song overwritten at 1.flp")],
        ..SongSpaceReport::default()
    };
    let saves = [save("/music/Songs/Song.flp", 0)];
    let files = vec![
        file("/music/Songs/Song.flp", MB),
        file("/music/Backup/Song overwritten at 1.flp", MB),
        file("/music/Samples/Unused Stem.wav", 50 * MB),
        file("/music/Samples/Keep/Unused Pad.wav", 50 * MB),
        file("/music/Loose Stem.wav", 50 * MB),
    ];
    let songs = [SongInfo { report: &report, saves: &saves, milestones: &[] }];
    let list = listed(&[
        ("/music/Backup", Mode::Slimmed),
        ("/music", Mode::Whole),
        ("/music/Samples", Mode::Slimmed),
        ("/music/Samples/Keep", Mode::Whole),
        // A folder listed twice: the first line counts, whatever its spelling.
        ("/music/Backup/", Mode::Whole),
    ]);
    let folders = Folders { backup: Path::new("/backup"), listed: &list };
    let p = plan(files, &songs, &Used::default(), folders, Rules::default());
    assert_eq!(why(&p, "/music/Backup/Song overwritten at 1.flp"), Some(LeftOut::OldAutosave));
    assert_eq!(why(&p, "/music/Samples/Unused Stem.wav"), Some(LeftOut::UnusedSound), "the Whole folder above it");
    assert!(goes(&p, "/music/Samples/Keep/Unused Pad.wav"), "a Whole folder inside a Slimmed one");
    assert!(goes(&p, "/music/Loose Stem.wav"));
    assert!(goes(&p, "/music/Songs/Song.flp"));
}

#[test]
fn a_whole_drive_counts_as_a_whole_folder() {
    let list = listed(&[(if cfg!(windows) { r"K:\" } else { "/" }, Mode::Whole)]);
    let path = if cfg!(windows) { r"K:\Stems\Unused Stem.wav" } else { "/Stems/Unused Stem.wav" };
    let folders = Folders { backup: Path::new("/backup"), listed: &list };
    let p = plan(vec![file(path, 50 * MB)], &[], &Used::default(), folders, Rules::default());
    assert!(goes(&p, path));
}

#[test]
fn sounds_go_plain_in_the_zip_format() {
    use mo_backup::plan::goes_plain;
    assert!(goes_plain(Path::new(r"K:\Projects\garage roar\samples\kick.wav")));
    assert!(goes_plain(Path::new(r"K:\Projects\garage roar\multi-samples\Chh 1 Select-2.multisample")));
    assert!(goes_plain(Path::new(r"K:\Bitwig Studio\Library\Multisamples\Chh 1 Select.multisample")));
    assert!(goes_plain(Path::new(r"K:\Projects\a\wavetables\Saw.wt")));
    assert!(goes_plain(Path::new(r"K:\Projects\a\Strings.nki.ncw")));
    // Anything else stays in the song's zip, however big (a video bounce, an archive).
    assert!(!goes_plain(Path::new(r"K:\Projects\a\Song render.mp4")));
    assert!(!goes_plain(Path::new(r"K:\Projects\TEKA TEK\TEKA TEK dubstep 24.bwproject")));
    assert!(!goes_plain(Path::new(r"K:\Projects\a\notes.txt")));
}
