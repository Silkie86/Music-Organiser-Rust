//! The C# app's song tests (LibraryTests, SongVersions), case for case, so saves group into songs exactly as there.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::{Days, NaiveDate, NaiveDateTime};
use mo_formats::dates::RealDates;
use mo_library::songs::{self, Kind, Likeness, Say, SongChoices, split_key};
use mo_library::{Save, Song};

fn day(y: i32, m: u32, d: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(0, 0, 0).unwrap()
}

/// A save in `folder`, written on `saved`.
fn at(name: &str, folder: &str, ext: &str, daw: &str, saved: NaiveDateTime) -> Save {
    Save {
        name: name.into(),
        path: format!("{}\\{name}.{ext}", folder.trim_end_matches('\\')),
        daw: daw.into(),
        folder: folder.into(),
        modified: saved,
        ..Save::default()
    }
}

fn fl(name: &str, folder: &str, saved: NaiveDateTime) -> Save {
    at(name, folder, "flp", "FL Studio", saved)
}

fn bitwig(name: &str, folder: &str, saved: NaiveDateTime) -> Save {
    at(name, folder, "bwproject", "Bitwig Studio", saved)
}

fn group(saves: &[Save]) -> Vec<Song> {
    grouped(saves, &SongChoices::default())
}

/// The songs, by the real dates of now.
fn grouped(saves: &[Save], choices: &SongChoices) -> Vec<Song> {
    songs::group_songs(saves, choices, &RealDates::now())
}

fn names<'a>(saves: impl IntoIterator<Item = &'a Save>) -> Vec<&'a str> {
    saves.into_iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn splits_numbered_saves() {
    let cases: &[(&str, &str, i32)] = &[
        ("Didums_70", "Didums", 70),
        ("Didums", "Didums", 1),
        ("Beauty bitch (orch)_9", "Beauty bitch (orch)", 9),
        ("a_2_3", "a_2", 3),
        ("130", "130", 1),
        ("_5", "_5", 1),
        ("civil war_5 (fixed)", "civil war", 5),
        ("Didums (Fixed 2)", "Didums", 1),
        ("Didums_70 (fixed) (fixed)", "Didums", 70),
        ("Proj_5[1]", "Proj_5[1]", 1),
        ("Track 2", "Track", 2),
        ("track2", "track", 2),
        ("track nd 1", "track nd", 1),
        ("song-3", "song", 3),
        ("song - 3", "song", 3),
        ("analog full set nb 36", "analog full set nb", 36),
        ("MO Live Test 1", "MO Live Test", 1),
        ("Swu 10 year oct 2026", "Swu 10 year oct 2026", 1),
        ("Untitled 3", "Untitled 3", 1),
        ("Untitled_2", "Untitled", 2),
        ("fleck athens FLP19", "fleck athens FLP", 19),
        ("fleck athens FLP", "fleck athens FLP", 1),
        ("fleck athens flp_15", "fleck athens flp", 15),
        ("Night Drive v2", "Night Drive", 2),
        ("Night Drive_V3", "Night Drive", 3),
        ("Night Drive v2.1", "Night Drive", 2),
        ("Night DriveV4", "Night Drive", 4),
        ("Night Drive take 4", "Night Drive", 4),
        ("Night Drive - mix 2", "Night Drive", 2),
        ("Night Drive rev7", "Night Drive", 7),
        ("Night Drive final", "Night Drive", 1_000_000),
        ("Night Drive FINAL FINAL", "Night Drive", 1_000_000),
        ("Night Drive final2", "Night Drive", 1_000_002),
        ("Night Drive v2 final v3", "Night Drive", 1_000_003),
        ("Night Drive - Copy", "Night Drive", 1),
        ("Night Drive_12 - Copy (2)", "Night Drive", 12),
        ("Night Drive (2)", "Night Drive", 1),
        ("Night Drive wip", "Night Drive", 1),
        ("Night Drive 2024-03-01", "Night Drive", 1),
        ("Night Drive_20240301", "Night Drive", 1),
        ("Track final", "Track", 1_000_000),
        ("Untitled final", "Untitled final", 1),
        ("Swu oct 2026", "Swu oct 2026", 1),
    ];
    for &(name, song, number) in cases {
        assert_eq!(songs::split(name), (song.to_owned(), number), "{name}");
    }
}

#[test]
fn groups_numbered_saves_under_the_newest() {
    let p = |name: &str, folder: &str, d: u32| fl(name, folder, day(2020, 1, d));
    let groups = group(&[
        p("Didums", r"C:\dub", 9),
        p("Didums_10", r"C:\dub", 2),
        p("Didums_2", r"C:\dub", 3),
        p("Night Drive", r"C:\dub", 1),
        p("Didums_3", r"C:\other", 1),
    ]);
    assert_eq!(groups.len(), 3);
    let didums: Vec<_> = groups.iter().filter(|g| g.name == "Didums" && g.latest.folder == r"C:\dub").collect();
    assert_eq!(didums.len(), 1);
    assert_eq!(didums[0].latest.name, "Didums_10");
    assert_eq!(names(&didums[0].older), ["Didums_2", "Didums"]);
}

#[test]
fn bitwig_saves_each_in_a_folder_of_its_own_name_are_one_song() {
    let projects = r"K:\Bitwig Studio\Projects";
    let p = |name: &str, folder: String| bitwig(name, &folder, day(2020, 1, 1));
    let groups = group(&[
        p("bored_57", format!(r"{projects}\bored_57")),
        p("bored_58", format!(r"{projects}\bored_58")),
        p("bored", format!(r"{projects}\bored")),
        p("bored_59", format!(r"{projects}\bored")),
        p("MO Live Test 1", format!(r"{projects}\MO Live Test 1")),
        p("bored_2", format!(r"{projects}\Old\bored stuff")),
    ]);
    assert_eq!(groups.len(), 3);
    let bored = groups.iter().find(|g| g.latest.name == "bored_59").unwrap();
    assert_eq!(names(&bored.older), ["bored_58", "bored_57", "bored"]);
    // A folder named otherwise is a song of its own.
    assert!(groups.iter().any(|g| g.latest.name == "bored_2"));
}

#[test]
fn saves_numbered_flp1_to_flp20_join_the_unnumbered_flp_save_as_one_song() {
    let folder = r"K:\Bitwig Studio\Projects\fleck athens";
    let p = |name: String, d: u64, own: Option<String>| {
        bitwig(&name, own.as_deref().unwrap_or(folder), day(2025, 3, 1).checked_add_days(Days::new(d)).unwrap())
    };
    let mut saves: Vec<Save> = (1..=19).map(|n| p(format!("fleck athens FLP{n}"), n, None)).collect();
    saves.push(p("fleck athens FLP".into(), 0, None));
    saves.push(p("fleck athens FLP20".into(), 20, Some(format!(r"{folder}\fleck athens FLP20"))));
    let groups = group(&saves);
    assert_eq!(groups.len(), 1);
    let song = &groups[0];
    assert_eq!(song.name, "fleck athens FLP");
    assert_eq!(song.latest.name, "fleck athens FLP20");
    assert_eq!(song.older.len(), 20);
    assert_eq!(song.older.last().unwrap().name, "fleck athens FLP");
}

#[test]
fn saves_named_alike_apart_from_their_number_are_one_song_only_in_the_same_folder() {
    let groups = group(&[
        fl("track1", r"C:\beats", day(2025, 3, 1)),
        fl("track2", r"C:\beats", day(2025, 3, 2)),
        fl("track nd 1", r"C:\beats", day(2025, 3, 3)),
        fl("track3", r"C:\other", day(2025, 3, 4)),
    ]);
    assert_eq!(groups.len(), 3);
    let track = groups.iter().find(|g| g.latest.folder == r"C:\beats" && g.name == "track").unwrap();
    assert_eq!(track.latest.name, "track2");
    assert_eq!(names(&track.older), ["track1"]);
}

fn song(name: &str, folder: &str, d: u32) -> Save {
    fl(name, folder, day(2025, 3, d))
}

#[test]
fn songs_whose_names_are_close_are_asked_about_but_not_ones_you_said_are_different() {
    let groups = group(&[
        song("track nd 1", r"C:\beats", 1),
        song("track 2", r"C:\beats", 2),
        song("Sunrise", r"C:\beats", 3),
        song("Sunrize", r"C:\beats", 4),
        song("Sunrise", r"C:\other", 5),
        song("bass", r"C:\beats", 6),
        song("bossa", r"C:\beats", 7),
        song("Untitled", r"C:\beats", 8),
        song("Untitled 2", r"C:\beats", 9),
    ]);
    let none = SongChoices::default();
    let doubts = songs::doubts(&groups, &none, false, 200);
    assert_eq!(doubts.len(), 2);
    assert_eq!((doubts[0].a.name.as_str(), doubts[0].b.name.as_str()), ("Sunrize", "Sunrise"));
    assert_eq!(doubts[0].why, "The names are one letter apart");
    assert_eq!((doubts[1].a.name.as_str(), doubts[1].b.name.as_str()), ("track", "track nd"));
    assert_eq!(doubts[1].why, "The names differ only by \u{201c}nd\u{201d}");

    // Across folders only when asked for.
    assert!(songs::doubts(&groups, &none, true, 200).iter().any(|d| d.why == "Same name in different folders"));

    let apart = songs::pair(&doubts[1].a.key, &doubts[1].b.key);
    let choices = SongChoices::from_rows([("apart", apart.as_str(), "")]);
    let left: Vec<_> = songs::doubts(&groups, &choices, false, 200).into_iter().map(|d| d.a.name).collect();
    assert_eq!(left, ["Sunrize"]);
}

#[test]
fn an_old_final_save_doesnt_open_over_newer_saves_and_the_app_asks_about_it() {
    let p = |name: &str, saved| fl(name, r"C:\beats", saved);
    let mut saves = vec![p("Night Drive final", day(2023, 5, 1)), p("Night Drive_70 - Copy", day(2025, 6, 1))];
    saves.extend(
        (2..=14).map(|n| p(&format!("Night Drive_{n}"), day(2025, 1, 1).checked_add_days(Days::new(n)).unwrap())),
    );
    saves.push(p("Night Drive_70", day(2025, 6, 1)));
    let groups = group(&saves);
    assert_eq!(groups.len(), 1);
    let one = &groups[0];
    // The newest by date; its copy, saved with it, comes after.
    assert_eq!(one.latest.name, "Night Drive_70");

    let none = SongChoices::default();
    let asked = songs::doubts(std::slice::from_ref(one), &none, false, 200);
    let mut asked_names: Vec<_> = asked.iter().map(|d| d.b.name.as_str()).collect();
    asked_names.sort();
    assert_eq!(asked_names, ["Night Drive final", "Night Drive_70 - Copy"]);
    assert!(asked.iter().all(|d| d.one_save));
    assert!(asked.iter().any(|d| d.why == "It was put with Night Drive because its name adds \u{201c}final\u{201d}"));

    // Answered: final is a save of the song (not asked again); the copy is its own song.
    let final_key = &asked.iter().find(|d| d.b.name == "Night Drive final").unwrap().b.key;
    let apart = songs::pair(&one.key, final_key);
    let copy_path = saves[1].path.clone();
    let choices = SongChoices::from_rows([("apart", apart.as_str(), ""), ("split", copy_path.as_str(), "")]);
    let regrouped = grouped(&saves, &choices);
    assert!(songs::doubts(&regrouped, &choices, false, 200).is_empty());
    assert_eq!(regrouped.len(), 2);

    // Saves that all carry the same mark have nothing to ask.
    let marked = group(&[p("Dub v2", day(2025, 1, 1)), p("Dub v3", day(2025, 2, 1))]);
    assert!(songs::doubts(&marked, &none, false, 200).is_empty());
}

#[test]
fn a_save_with_no_real_date_is_never_the_one_saved_last() {
    // Not one of the C# cases. A save dated still to come, or with no date, is no clue to when it was saved: a song
    // whose saves aren't all one name numbered opens its newest with a real date, as Space and the backup take it.
    let p = |name: &str, saved| fl(name, r"C:\beats", saved);
    let opens = |saves: &[Save]| {
        let groups = group(saves);
        assert_eq!(groups.len(), 1, "{:?}", names(saves));
        groups[0].latest.name.clone()
    };
    let mixed = [
        p("Night Drive final", day(2099, 1, 1)),
        p("Night Drive_2", day(2025, 6, 1)),
        p("Night Drive", day(2025, 1, 1)),
    ];
    assert_eq!(opens(&mixed), "Night Drive_2");
    // With no real date at all, the newest of them, as before.
    assert_eq!(opens(&[p("Dub final", day(2099, 1, 1)), p("Dub", NaiveDateTime::default())]), "Dub final");
    // Two saves with the same number: the one with a real date was saved after the other.
    let fixed =
        [p("Didums_5", day(2099, 1, 1)), p("Didums_5 (fixed)", day(2025, 6, 1)), p("Didums_4", day(2025, 5, 1))];
    assert_eq!(opens(&fixed), "Didums_5 (fixed)");
    // The highest number still opens whatever its date.
    assert_eq!(opens(&[p("Loop_3", day(2099, 1, 1)), p("Loop_2", day(2025, 6, 1))]), "Loop_3");
}

#[test]
fn saves_at_a_drives_root_group_with_ones_in_a_folder_of_their_own_name() {
    let groups = group(&[bitwig("beat", r"C:\beat", day(2025, 1, 1)), bitwig("beat_2", r"C:\", day(2025, 1, 1))]);
    assert_eq!(groups.len(), 1);
}

#[test]
fn a_name_ending_in_a_non_english_digit_is_a_name_not_a_crash() {
    assert_eq!(songs::split("beat_٢"), ("beat_٢".to_owned(), 1));
    assert_eq!(songs::split("曲１"), ("曲１".to_owned(), 1));
}

#[test]
fn you_can_join_songs_split_a_save_off_and_move_a_save_and_reset_undoes_it() {
    let saves = [
        song("track nd 1", r"C:\beats", 1),
        song("track 2", r"C:\beats", 2),
        song("track 3", r"C:\beats", 3),
        song("bossa", r"C:\beats", 4),
    ];
    let start = group(&saves);
    let key_of = |groups: &[Song], name: &str| groups.iter().find(|g| g.name == name).unwrap().key.clone();
    let (track, nd) = (key_of(&start, "track"), key_of(&start, "track nd"));

    // "track nd" goes under "track": one song, called track, newest track 3.
    let joined = SongChoices::from_rows([("join", nd.as_str(), track.as_str())]);
    let groups = grouped(&saves, &joined);
    assert_eq!(groups.len(), 2);
    let t = groups.iter().find(|g| g.name == "track").unwrap();
    assert_eq!(names(&t.older), ["track 2", "track nd 1"]);
    assert!(joined.changed(&t.key, t.saves().map(|s| s.path.as_str())));
    // Joining back would make a loop: following either key ends at track.
    assert_eq!(joined.follow(&nd), track);

    // track 2 split off into a song of its own, then moved under bossa.
    let split_path = saves[1].path.clone();
    let split = SongChoices::from_rows([("join", nd.as_str(), track.as_str()), ("split", split_path.as_str(), "")]);
    assert_eq!(grouped(&saves, &split).len(), 3);
    let bossa = key_of(&start, "bossa");
    let own = split_key(&saves[1].path);
    let moved = SongChoices::from_rows([
        ("join", nd.as_str(), track.as_str()),
        ("split", split_path.as_str(), ""),
        ("join", own.as_str(), bossa.as_str()),
    ]);
    let groups = grouped(&saves, &moved);
    let b = groups.iter().find(|g| g.name == "bossa").unwrap();
    // Saved last, whatever the numbers.
    assert_eq!((b.latest.name.as_str(), names(&b.older)), ("bossa", vec!["track 2"]));

    // With no choices it's the guess again.
    let groups = group(&saves);
    assert_eq!(groups.len(), 3);
    assert_eq!(names(&groups.iter().find(|g| g.name == "track").unwrap().older), ["track 2"]);
}

#[test]
fn bitwig_saves_numbered_with_a_space_are_one_song() {
    let p = |name: String| bitwig(&name, &format!(r"K:\Bitwig Studio\Projects\{name}"), day(2026, 10, 2));
    let mut saves: Vec<Save> = (26..=36).map(|n| p(format!("analog full set nb {n}"))).collect();
    saves.extend(["Swu 10 year oct 2026", "Untitled 1", "Untitled 2"].map(|n| p(n.into())));
    let groups = group(&saves);
    assert_eq!(groups.len(), 4);
    let s = groups.iter().find(|g| g.name == "analog full set nb").unwrap();
    assert_eq!(s.latest.name, "analog full set nb 36");
    assert_eq!(s.older.len(), 10);
}

/// A save of Didums with its counts, as the C# tests make them.
fn counted(name: &str, saved: NaiveDateTime) -> Save {
    Save {
        note_count: 100,
        length_bars: 32,
        track_count: 6,
        plugin_names: vec!["Serum".into(), "Fruity Reverb 2".into()],
        ..fl(name, r"C:\dub", saved)
    }
}

#[test]
fn saves_three_months_apart_start_a_new_run() {
    let saves = [
        Save { note_count: 400, length_bars: 96, ..counted("Didums_77", day(2024, 8, 3)) },
        Save { note_count: 20, ..counted("Didums", day(2019, 1, 10)) },
        counted("Didums_12", day(2019, 2, 2)),
        counted("Didums_13", day(2019, 4, 30)),
        Save { note_count: 380, length_bars: 90, ..counted("Didums_40", day(2024, 7, 20)) },
    ];
    let runs = songs::runs(&saves, songs::DEFAULT_RUN_GAP_MONTHS, &RealDates::now());
    let got: Vec<_> = runs.iter().map(|r| (r.label(), r.last.name.as_str(), r.saves)).collect();
    assert_eq!(got, [("2019 original".to_owned(), "Didums_13", 3), ("2024 rework".to_owned(), "Didums_77", 2)]);
    assert_eq!(runs[1].details(), "Didums_77 · 3 Aug 2024 · 2 saves");
}

#[test]
fn a_save_with_no_real_date_is_in_no_run() {
    // Not one of the C# cases. Dated still to come, or with no date: no clue to when it was worked on, so it starts no
    // run of its own, and the one dated 2099 makes no "2099 rework".
    let real = RealDates::now();
    let saves = [
        counted("Didums", day(2019, 1, 10)),
        counted("Didums_12", day(2019, 2, 2)),
        Save { note_count: 400, length_bars: 96, ..counted("Didums_77", day(2099, 1, 1)) },
        counted("Didums_2", NaiveDateTime::default()),
    ];
    let runs = songs::runs(&saves, songs::DEFAULT_RUN_GAP_MONTHS, &real);
    let got: Vec<_> = runs.iter().map(|r| (r.label(), r.last.name.as_str(), r.saves)).collect();
    assert_eq!(got, [("2019 original".to_owned(), "Didums_12", 2)]);
    // A song with no real date has none.
    assert!(songs::runs(&saves[2..], songs::DEFAULT_RUN_GAP_MONTHS, &real).is_empty());
}

#[test]
fn a_shorter_gap_from_settings_splits_saves_into_more_versions() {
    let saves = [
        counted("Didums", day(2019, 1, 10)),
        counted("Didums_12", day(2019, 2, 20)),
        counted("Didums_13", day(2019, 4, 30)),
    ];
    let real = RealDates::now();
    assert_eq!(songs::runs(&saves, 3, &real).len(), 1);
    assert_eq!(songs::runs(&saves, 2, &real).len(), 2);
    assert_eq!(songs::runs(&saves, 1, &real).len(), 3);
}

#[test]
fn resaving_in_a_newer_daw_is_not_a_rework() {
    let original = counted("Didums_12", day(2019, 2, 2));
    let resaved = Save {
        note_count: 104,
        length_bars: 34,
        plugin_names: vec!["Serum 2".into(), "Fruity Reverb 2 (x64)".into()],
        ..counted("Didums_13", day(2024, 8, 3))
    };
    assert!(!songs::is_reworked(&original, &resaved));
    assert_eq!(songs::runs([&original, &resaved], 3, &RealDates::now())[1].label(), "2024 re-save");

    let x = || counted("x", NaiveDateTime::default());
    let three = vec!["Serum".into(), "Fruity Reverb 2".into(), "Vital".into()];
    assert!(songs::is_reworked(&original, &Save { plugin_names: three, ..x() }));
    assert!(songs::is_reworked(&original, &Save { track_count: 7, ..x() }));
    assert!(songs::is_reworked(&original, &Save { note_count: 121, ..x() }));
    assert!(!songs::is_reworked(&original, &Save { note_count: 120, ..x() }));
    assert!(songs::is_reworked(&original, &Save { length_bars: 41, ..x() }));
    assert!(!songs::is_reworked(&original, &Save { note_count: -1, length_bars: -1, ..x() }));
}

#[test]
fn plugin_versions_are_the_same_plugin() {
    for (name, family) in [
        ("Serum 2", "serum"),
        ("Serum (x64)", "serum"),
        ("Pro-Q 3", "pro-q"),
        ("Kontakt 7.10.1", "kontakt"),
        ("Sylenth1_x64", "sylenth"),
        ("Tau", "tau"),
        ("3x Osc", "3x osc"),
        ("808", "808"),
    ] {
        assert_eq!(songs::plugin_family(name), family, "{name}");
    }
}

#[test]
fn a_song_is_as_old_as_its_first_save_or_the_date_its_file_keeps() {
    let real = RealDates::now();
    let saves = [counted("Didums_77", day(2024, 8, 3)), counted("Didums", day(2019, 1, 10))];
    assert_eq!(songs::first_made(&saves, &real), Some(day(2019, 1, 10)));
    // Every save was re-saved in 2024, but FL Studio kept the day it was made.
    let kept = Save { created: Some(day(2018, 11, 5)), ..counted("Didums", day(2024, 8, 3)) };
    assert_eq!(songs::first_made([&kept], &real), Some(day(2018, 11, 5)));
    // A save with no date (1970) or one still to come says nothing of when the song was made: nor does a date its
    // file keeps that's still to come.
    let none = counted("Didums_2", NaiveDateTime::default());
    let to_come = Save { created: Some(day(2099, 1, 1)), ..counted("Didums_3", day(2099, 12, 31)) };
    assert_eq!(songs::first_made([&none, &to_come, &saves[0]], &real), Some(day(2024, 8, 3)));
    assert_eq!(songs::first_made([&none, &to_come], &real), None);
}

// Beyond the C# app (Solomon, 2026-10-31: improvements 2 and 3).

/// A save with its size and counts, so it can be told apart from other files.
fn sized(name: &str, folder: &str, size: i64, saved: NaiveDateTime) -> Save {
    Save { size, note_count: 50, track_count: 4, ..fl(name, folder, saved) }
}

#[test]
fn the_same_file_in_a_copied_folder_is_one_save_kept_aside_not_a_second_song() {
    let saves = [
        Save { id: 5, ..sized("Didums_3", r"D:\Backup\dub", 300, day(2025, 5, 1)) },
        Save { id: 1, ..sized("Didums_3", r"C:\dub", 300, day(2025, 4, 1)) },
        Save { id: 2, ..sized("Didums_2", r"C:\dub", 200, day(2025, 3, 1)) },
        Save { id: 6, ..sized("Didums_2", r"D:\Backup\dub", 200, day(2025, 5, 1)) },
        // Same name, but a different file: still a save of its own folder's song.
        sized("Other", r"C:\dub", 10, day(2025, 1, 1)),
        sized("Other", r"D:\Backup\dub", 11, day(2025, 1, 1)),
    ];
    let groups = group(&saves);
    let didums: Vec<_> = groups.iter().filter(|g| g.name == "Didums").collect();
    assert_eq!(didums.len(), 1);
    let d = didums[0];
    assert_eq!((d.save_count(), d.copies.len()), (2, 2));
    // The one the library found first stays, though the backup's copy is dated later.
    assert_eq!((d.latest.name.as_str(), d.latest.folder.as_str()), ("Didums_3", r"C:\dub"));
    assert_eq!(groups.iter().filter(|g| g.name == "Other").count(), 2);

    // The two "Other" songs sit in folders that are copies of each other, so the app asks about them.
    let asked = songs::doubts(&groups, &SongChoices::default(), false, 200);
    assert_eq!(asked.len(), 1);
    assert_eq!((asked[0].a.name.as_str(), asked[0].why.as_str()), ("Other", "Same name in a copied folder"));
}

#[test]
fn the_save_you_organised_is_the_one_kept() {
    let saves = [
        Save { id: 1, ..sized("Didums_3", r"C:\dub", 300, day(2025, 4, 1)) },
        Save { id: 9, rating: 4, ..sized("Didums_3", r"D:\Backup\dub", 300, day(2025, 4, 1)) },
    ];
    let groups = group(&saves);
    assert_eq!(groups.len(), 1);
    assert_eq!((groups[0].latest.rating, groups[0].copies.len()), (4, 1));
}

/// Review SS-1: once a change you gave the song went to every copy (so each is as organised as the others), the copy
/// it was shown from stays, whichever the library found first; noting another copy moves it there.
#[test]
fn the_copy_a_song_is_shown_from_stays_once_noted() {
    let saves = [
        Save { id: 1, status: "Mixing".into(), ..sized("Didums_3", r"C:\dub", 300, day(2025, 4, 1)) },
        Save { id: 9, status: "Mixing".into(), rating: 4, ..sized("Didums_3", r"D:\Backup\dub", 300, day(2025, 4, 1)) },
    ];
    // Both organised: the one found first, though the other has stars.
    assert_eq!(group(&saves)[0].latest.id, 1);
    // Noted as the one shown (any letter case): it stays, with its stars, and the other is its copy.
    let mut kept = SongChoices::from_rows([("kept", r"d:\backup\DUB\Didums_3.flp", "")]);
    let groups = grouped(&saves, &kept);
    assert_eq!(groups.len(), 1);
    assert_eq!((groups[0].latest.id, groups[0].latest.rating, groups[0].copies[0].id), (9, 4, 1));
    // Noting the other copy takes the note off this one.
    kept.keep(r"C:\dub\Didums_3.flp", [r"D:\Backup\dub\Didums_3.flp"]);
    assert!(!kept.is_kept(r"D:\Backup\dub\Didums_3.flp"));
    assert_eq!(grouped(&saves, &kept)[0].latest.id, 1);
}

#[test]
fn files_that_cant_be_told_apart_never_join() {
    let saves = [
        // Gone, empty, not read, or a DAW's name for a new project (one template, many songs).
        Save { file_missing: true, ..sized("Song", r"C:\a", 5, day(2025, 1, 1)) },
        sized("Song", r"C:\b", 5, day(2025, 1, 1)),
        sized("Tune", r"C:\a", 0, day(2025, 1, 1)),
        sized("Tune", r"C:\b", 0, day(2025, 1, 1)),
        Save { note_count: -1, ..sized("Beat", r"C:\a", 7, day(2025, 1, 1)) },
        Save { note_count: -1, ..sized("Beat", r"C:\b", 7, day(2025, 1, 1)) },
        sized("Untitled", r"C:\a", 9, day(2025, 1, 1)),
        sized("Untitled", r"C:\b", 9, day(2025, 1, 1)),
        // Same name and size, but another tempo: not the same file.
        Save { tempo: Some(120.0), ..sized("Loop", r"C:\a", 3, day(2025, 1, 1)) },
        Save { tempo: Some(121.0), ..sized("Loop", r"C:\b", 3, day(2025, 1, 1)) },
    ];
    assert_eq!(group(&saves).len(), 10);
}

/// The whole-app review of 19 Dec, ZD-1: the app doesn't count notes, so a save it read first went by nothing, and a
/// copied project folder listed every song twice.
#[test]
fn a_save_whose_notes_werent_counted_goes_by_when_the_file_was_changed() {
    let read = |id: i64, name: &str, folder: &str, mtime: i64| Save {
        id,
        mtime,
        note_count: -1,
        length_bars: -1,
        ..sized(name, folder, 300, day(2026, 12, 1))
    };
    // A copied folder keeps its files' times.
    let copied = [read(1, "Night_3", r"C:\dub", 500), read(2, "Night_3", r"D:\Copy\dub", 500)];
    let groups = group(&copied);
    assert_eq!((groups.len(), groups[0].latest.id, groups[0].copies.len()), (1, 1, 1));
    // Changed since: not the same file.
    assert_eq!(group(&[read(1, "Night_3", r"C:\dub", 500), read(2, "Night_3", r"D:\Copy\dub", 501)]).len(), 2);

    // The old C# app counted the first, and this app read its copies: the same file, whichever comes first. A copy
    // it counted too whose time was reset is still one of them.
    let counted = Save { mtime: 500, ..sized("Night_3", r"C:\dub", 300, day(2026, 12, 1)) };
    let reset = Save { mtime: 900, ..sized("Night_3", r"E:\Old\dub", 300, day(2026, 12, 1)) };
    let all = [read(2, "Night_3", r"D:\Copy\dub", 500), counted.clone(), reset, read(4, "Night_3", r"F:\dub", 500)];
    let groups = group(&all);
    assert_eq!((groups.len(), groups[0].save_count(), groups[0].copies.len()), (1, 1, 3));
    // Two files that alike with other notes in them: nothing says which of the two the copy is of.
    let other = Save {
        note_count: 51,
        folder: r"E:\Other\dub".into(),
        path: r"E:\Other\dub\Night_3.flp".into(),
        ..counted.clone()
    };
    assert_eq!(group(&[read(2, "Night_3", r"D:\Copy\dub", 500), counted, other]).len(), 3);
}

#[test]
fn your_choices_win_over_copies() {
    let saves = [
        sized("Didums_3", r"C:\dub", 300, day(2025, 4, 1)),
        sized("Didums_2", r"C:\dub", 200, day(2025, 3, 1)),
        sized("Didums_3", r"D:\Backup\dub", 300, day(2025, 5, 1)),
        sized("Didums_2", r"D:\Backup\dub", 200, day(2025, 5, 1)),
    ];
    // A save split off takes its copy with it, rather than the copy going back into the song.
    let split = SongChoices::from_rows([("split", r"C:\dub\Didums_3.flp", "")]);
    let groups = grouped(&saves, &split);
    assert_eq!(groups.len(), 2);
    let own_key = songs::split_key(r"C:\dub\Didums_3.flp");
    let own = groups.iter().find(|g| g.key == own_key).unwrap();
    assert_eq!((own.save_count(), own.copies.len()), (1, 1));
    let rest = groups.iter().find(|g| g.key != own_key).unwrap();
    assert!(rest.saves().chain(&rest.copies).all(|s| s.name == "Didums_2"));

    // Songs kept apart stay apart, even through a third that holds copies of both.
    let e = r"E:\Old\dub";
    let three = [
        sized("Didums_3", r"C:\dub", 300, day(2025, 4, 1)),
        sized("Didums_3", r"D:\Backup\dub", 300, day(2025, 5, 1)),
        sized("Didums_2", r"D:\Backup\dub", 200, day(2025, 5, 1)),
        sized("Didums_2", e, 200, day(2025, 6, 1)),
    ];
    let (c, e) = (songs::key(r"C:\dub", "FL Studio", "Didums"), songs::key(e, "FL Studio", "Didums"));
    assert_eq!(group(&three).len(), 1);
    let apart = songs::pair(&c, &e);
    let groups = grouped(&three, &SongChoices::from_rows([("apart", apart.as_str(), "")]));
    assert_eq!(groups.len(), 2);
    assert!(
        groups
            .iter()
            .all(|g| !(g.saves().any(|s| s.folder == r"C:\dub") && g.saves().any(|s| s.folder == r"E:\Old\dub")))
    );
}

#[test]
fn a_renamed_save_is_asked_about_when_its_plugins_channels_tempo_and_notes_match() {
    let with = |name: &str, d: u32, tempo: f64, tracks: i32, plugins: &[&str]| Save {
        tempo: Some(tempo),
        track_count: tracks,
        note_count: 300,
        plugin_names: plugins.iter().map(|p| (*p).to_owned()).collect(),
        ..song(name, r"C:\beats", d)
    };
    let kit = ["Serum", "Vital", "Pro-Q 3", "Fruity Reverb 2", "Kickstart"];
    let groups = group(&[
        with("Untitled_5", 1, 140.0, 8, &kit),
        with("Sunset", 2, 140.0, 9, &["Serum 2", "Vital", "Pro-Q 3", "Fruity Reverb 2", "Kickstart"]),
        // Another tempo, or other plugins: a different song.
        with("Rain", 3, 128.0, 8, &kit),
        with("Storm", 4, 140.0, 8, &["Massive", "Sylenth1", "Ozone 11"]),
    ]);
    let asked = songs::doubts(&groups, &SongChoices::default(), false, 200);
    assert_eq!(asked.len(), 1);
    assert_eq!((asked[0].a.name.as_str(), asked[0].b.name.as_str()), ("Sunset", "Untitled"));
    assert_eq!(asked[0].why, "They use nearly the same plugins, channels, tempo and notes");

    // Songs made from one template look alike in a crowd: not asked about.
    let template: Vec<Save> = ["Alpha", "Bravo", "Charlie", "Delta", "Echo"]
        .iter()
        .enumerate()
        .map(|(i, n)| with(n, i as u32 + 1, 140.0, 8, &kit))
        .collect();
    assert!(songs::doubts(&group(&template), &SongChoices::default(), false, 200).is_empty());
}

#[test]
fn a_save_that_couldnt_be_read_isnt_judged_a_rework_by_its_plugins() {
    // Not one of the C# cases: the C# app compared a damaged save's empty plugin list and called it a rework.
    let mut earlier = fl("Didums_1", "K:\\Music", day(2023, 1, 1));
    earlier.plugin_names = vec!["Serum".into(), "Pro-Q 3".into()];
    let mut damaged = fl("Didums_77", "K:\\Music", day(2024, 8, 3));
    damaged.error = Some("Couldn't read it".into());
    assert!(!songs::is_reworked(&earlier, &damaged));
    // A save that was read, with other plugins, still is.
    let mut read = fl("Didums_78", "K:\\Music", day(2024, 8, 4));
    read.plugin_names = vec!["Vital".into()];
    assert!(songs::is_reworked(&earlier, &read));
}

#[test]
fn files_made_for_trying_the_app_out_are_told_by_name() {
    // Not one of the C# cases: Solomon's F12 note of 25 Nov 2026, "anything with mo recipe shouldnt turn up in the
    // app". Every save, preset, multisample and tone the recipe made is one, as each of his names has it.
    let recipe = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mo-formats/tests/fixtures/recipe");
    let mut seen = 0;
    let mut folders: Vec<_> = ["bitwig", "fl", "studio-one"].map(|daw| recipe.join(daw)).into();
    while let Some(folder) = folders.pop() {
        for file in std::fs::read_dir(folder).unwrap() {
            let path = file.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.file_stem().unwrap().to_string_lossy().into_owned();
                assert!(songs::made_for_tests(&name), "{name}");
                seen += 1;
            }
        }
    }
    assert!(seen > 50, "only {seen} recipe files");
    let made_for_tests = [
        "MO Recipe 02 notes (fixed)",
        "mo recipe 09b stretch old",
        "MO_Recipe_3",
        "MORecipe",
        "MO Recipe",
        "Copy of MO Recipe 02 notes",
        "  MO Recipe 01 empty",
        "MO Live Test",
        "MO Live Test automation",
        "MO Live Test 1",
        "mo-live-test 2",
        "MO Tone A",
        "MO Tone C",
        "mo_tone_b",
        "MO Tone B (2)",
    ];
    for name in made_for_tests {
        assert!(songs::made_for_tests(name), "{name}");
        // Of them, the live tests' projects, which Fits my song still offers (review SZ-1).
        let live = name.to_lowercase().replace(['-', '_'], " ").contains("mo live test");
        assert_eq!(songs::made_for_live_tests(name), live, "{name}");
    }
    // A name that only has the letters in it isn't one.
    let yours = [
        "Demo Recipe",
        "Sumo Recipe",
        "MO Recipes",
        "Recipe 2",
        "MO Live Testament",
        "MO Tones",
        "MO Tone",
        "MO Tone Bass",
        "Demo Tone A",
        "Mono Tone A",
        "Night Drive",
    ];
    for name in yours {
        assert!(!songs::made_for_tests(name), "{name}");
        assert!(!songs::made_for_live_tests(name), "{name}");
    }
}

/// Says it of `choices`, and gives what puts it back.
fn say(choices: &mut SongChoices, say: &Say) -> songs::ChoiceRows {
    let rows = choices.rows_for(say);
    let undo = choices.undo_of(&rows);
    choices.change(&rows);
    undo
}

fn found<'a>(groups: &'a [Song], name: &str) -> &'a Song {
    groups.iter().find(|g| g.name == name).unwrap_or_else(|| panic!("no {name}"))
}

#[test]
fn a_save_made_a_song_of_its_own_goes_by_its_whole_name_and_can_go_back() {
    let saves =
        [song("Night_13", r"C:\beats", 1), song("Night_14", r"C:\beats", 2), song("Night final", r"C:\beats", 3)];
    let mut choices = SongChoices::default();
    let night = group(&saves)[0].key.clone();
    let asked = |c: &SongChoices| songs::doubts(&grouped(&saves, c), c, false, 9).len();
    assert_eq!(asked(&choices), 1, "a mark put it there, so it's asked about");

    let undo = say(&mut choices, &Say::Own { save: saves[2].path.clone(), song: night.clone() });
    let groups = grouped(&saves, &choices);
    assert_eq!(groups.len(), 2);
    assert_eq!(found(&groups, "Night final").key, split_key(&saves[2].path));
    assert_eq!(asked(&choices), 0, "you said, so it isn't asked again");
    // Undo leaves nothing behind: it's asked about again.
    let mut undone = choices.clone();
    undone.change(&undo);
    assert_eq!((grouped(&saves, &undone).len(), asked(&undone)), (1, 1));
    // Put back later, it's where it was, and you've said where it goes.
    say(&mut choices, &Say::Back { save: saves[2].path.clone() });
    assert_eq!((grouped(&saves, &choices).len(), asked(&choices)), (1, 0));

    // "No" to the question keeps it in and stops the asking.
    let mut no = SongChoices::default();
    say(&mut no, &Say::Belongs { save: saves[2].path.clone(), song: night });
    assert_eq!((grouped(&saves, &no).len(), asked(&no)), (1, 0));
}

#[test]
fn a_song_joined_to_another_comes_out_again_with_all_that_came_with_it() {
    let saves = [
        song("Night_14", r"C:\beats", 9),
        song("Demo_1", r"C:\beats", 2),
        song("Demo_2", r"C:\beats", 3),
        song("Sketch", r"C:\beats", 1),
    ];
    let start = group(&saves);
    let key = |name: &str| found(&start, name).key.clone();
    let mut choices = SongChoices::default();
    // The sketch into the demo, then the demo into the night.
    say(&mut choices, &Say::Join { song: key("Sketch"), into: key("Demo") });
    let undo = say(&mut choices, &Say::Join { song: key("Demo"), into: key("Night") });
    let groups = grouped(&saves, &choices);
    assert_eq!((groups.len(), groups[0].name.as_str(), groups[0].save_count()), (1, "Night", 4));
    assert_eq!(groups[0].joined.len(), 3, "all but the night's own");
    // Joining the night back into what's in it would make a loop: nothing changes.
    assert!(choices.rows_for(&Say::Join { song: key("Night"), into: key("Sketch") }).is_empty());
    assert!(choices.rows_for(&Say::Join { song: key("Night"), into: key("Night") }).is_empty());

    // Any of its saves takes the demo out, the sketch with it.
    assert_eq!(choices.joined_with(&saves[3]), Some(key("Demo")));
    assert_eq!(choices.joined_with(&saves[0]), None);
    let mut undone = choices.clone();
    undone.change(&undo);
    assert_eq!(grouped(&saves, &undone).len(), 2);
    assert!(!undone.apart(&key("Demo"), &key("Night")));
    say(&mut choices, &Say::Leave { song: key("Demo") });
    let groups = grouped(&saves, &choices);
    assert_eq!((groups.len(), found(&groups, "Demo").save_count()), (2, 3));
    assert!(choices.apart(&key("Demo"), &key("Night")), "so it isn't asked again");
    // Joined again, it isn't kept apart any more.
    say(&mut choices, &Say::Join { song: key("Demo"), into: key("Night") });
    assert!(!choices.apart(&key("Demo"), &key("Night")));

    // A save split off, joined to a song, then split off again: its own once more.
    let mut own = SongChoices::default();
    let demo = saves[2].path.clone();
    say(&mut own, &Say::Own { save: demo.clone(), song: key("Demo") });
    say(&mut own, &Say::Join { song: split_key(&demo), into: key("Night") });
    assert_eq!(found(&grouped(&saves, &own), "Night").save_count(), 2);
    say(&mut own, &Say::Own { save: demo.clone(), song: key("Night") });
    assert_eq!(found(&grouped(&saves, &own), "Demo_2").save_count(), 1);
}

#[test]
fn what_you_said_goes_with_a_save_and_a_song_that_move() {
    let (night, demo) = (songs::key(r"C:\beats", "FL Studio", "Night"), songs::key(r"C:\beats", "FL Studio", "Demo"));
    let new_night = songs::key(r"D:\beats", "FL Studio", "Night");
    let mut choices = SongChoices::default();
    say(&mut choices, &Say::Join { song: demo.clone(), into: night.clone() });
    say(&mut choices, &Say::Own { save: r"C:\Beats\Night final.flp".into(), song: night.clone() });
    assert!(choices.speaks_of(&night) && !choices.speaks_of(&new_night));

    let rows = choices.moved(r"C:\Beats\Night final.flp", r"D:\Beats\Night final.flp");
    assert!(choices.is_split(r"D:\beats\night final.flp") && !choices.is_split(r"C:\beats\night final.flp"));
    assert!(rows.out.contains(&(Kind::Split, r"c:\beats\night final.flp".into())));
    assert!(choices.apart(&night, &split_key(r"D:\Beats\Night final.flp")));
    choices.moved_song(&night, &new_night);
    assert_eq!(choices.follow(&demo), new_night);
    assert!(choices.apart(&new_night, &split_key(r"D:\Beats\Night final.flp")) && !choices.speaks_of(&night));
    // The demo moved beside it too.
    let new_demo = songs::key(r"D:\beats", "FL Studio", "Demo");
    choices.moved_song(&demo, &new_demo);
    assert_eq!((choices.follow(&new_demo), choices.follow(&demo)), (new_night, demo));
    // Nothing said of it: nothing to keep.
    assert!(choices.moved(r"C:\a.flp", r"C:\b.flp").is_empty());
}

#[test]
fn the_likeliest_song_is_the_one_named_or_made_like_it() {
    let kit = ["Serum", "Vital", "Pro-Q 3", "Kickstart"].map(str::to_owned).to_vec();
    let with = |name: &str, folder: &str, tempo: f64, plugins: &[String]| Save {
        tempo: Some(tempo),
        plugin_names: plugins.to_vec(),
        ..song(name, folder, 1)
    };
    let groups = group(&[
        with("Night Drive_14", r"C:\beats", 140.0, &kit),
        with("Untitled_3", r"C:\beats", 140.0, &kit),
        with("Night Drive bitwig", r"D:\b", 128.0, &[]),
        with("Nite Drive", r"C:\beats", 90.0, &[]),
        with("Glass Harbour", r"C:\beats", 140.0, &["Massive".to_owned()]),
        with("Slow", r"C:\beats", 90.0, &kit),
    ]);
    let night = Likeness::new(found(&groups, "Night Drive"));
    let of = |name: &str| night.of(found(&groups, name));
    assert!(of("Night Drive bitwig").name && !of("Night Drive bitwig").inside);
    assert!(of("Untitled").inside && !of("Untitled").name, "the same plugins at the same tempo, no real name");
    assert!(of("Nite Drive").name);
    assert_eq!((of("Glass Harbour").score, of("Slow").score), (0, 0), "a folder alone says nothing");
}

/// The code review of 23 Dec: joining a song asked about its saves, and about the ones that all carry one mark.
#[test]
fn a_joined_song_s_saves_aren_t_asked_about() {
    let saves = [
        Save { id: 1, ..song("Night v1", r"C:\beats", 1) },
        Save { id: 2, ..song("Night v2", r"C:\beats", 2) },
        Save { id: 3, ..song("Night v3", r"C:\beats", 3) },
        Save { id: 4, ..song("Sketch final", r"C:\beats", 4) },
    ];
    let start = group(&saves);
    let mut choices = SongChoices::default();
    let asked = |c: &SongChoices| songs::doubts(&grouped(&saves, c), c, false, 9).len();
    assert_eq!((start.len(), asked(&choices)), (2, 0));
    let (sketch, night) = (found(&start, "Sketch").key.clone(), found(&start, "Night").key.clone());
    say(&mut choices, &Say::Join { song: sketch, into: night });
    assert_eq!((grouped(&saves, &choices).len(), asked(&choices)), (1, 0));
}

/// The code review of 23 Dec: a song with a copy of its folder goes by the copy last saved in, and its answers were
/// kept under the other's key.
#[test]
fn an_answer_holds_when_the_song_s_copy_is_worked_on() {
    let mut id = 0;
    let mut same = |name: &str, folder: &str, d: u32| {
        id += 1;
        Save { id, size: 1000 + i64::from(d), mtime: i64::from(d), track_count: 3, ..song(name, folder, d) }
    };
    let mut saves = vec![
        same("Night_1", r"C:\beats", 1),
        same("Night final", r"C:\beats", 2),
        same("Nights_1", r"C:\beats", 3),
        same("Night_1", r"D:\copy", 1),
        same("Night final", r"D:\copy", 2),
    ];
    let start = grouped(&saves, &SongChoices::default());
    let night = found(&start, "Night");
    assert_eq!((night.save_count(), night.copies.len()), (2, 2));
    let mut choices = SongChoices::default();
    let asked = |saves: &[Save], c: &SongChoices| {
        songs::doubts(&grouped(saves, c), c, false, 9)
            .into_iter()
            .map(|d| d.b.name + "/" + &d.a.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(asked(&saves, &choices).len(), 2);
    let last = night.saves().find(|s| s.name == "Night final").unwrap();
    say(&mut choices, &Say::Belongs { save: last.path.clone(), song: night.key.clone() });
    say(&mut choices, &Say::Different { a: night.key.clone(), b: found(&start, "Nights").key.clone() });
    assert_eq!(asked(&saves, &choices), [""; 0]);
    // Saved in the copy next, which the list now has first.
    saves.insert(0, same("Night_2", r"D:\copy", 9));
    let now = grouped(&saves, &choices);
    assert_ne!(found(&now, "Night").key, night.key, "it goes by the copy's key");
    assert_eq!(asked(&saves, &choices), [""; 0]);
}

/// The code review of 23 Dec: a song renamed to one that was joined into it, by way of another, would have been joined
/// to itself.
#[test]
fn a_rename_never_joins_a_song_to_itself() {
    let mut choices = SongChoices::default();
    say(&mut choices, &Say::Join { song: "a".into(), into: "b".into() });
    say(&mut choices, &Say::Join { song: "b".into(), into: "c".into() });
    choices.moved_song("c", "a");
    assert_eq!((choices.follow("a"), choices.follow("b")), ("b".to_owned(), "b".to_owned()));
}

/// A song joined to a save you split off, then the save made a song of its own again: both are songs.
#[test]
fn a_save_on_its_own_can_let_go_of_what_was_joined_to_it() {
    let saves = [song("Night_1", r"C:\beats", 1), song("Night final", r"C:\beats", 2)];
    let night = group(&saves)[0].key.clone();
    let own = split_key(&saves[1].path);
    let mut choices = SongChoices::default();
    say(&mut choices, &Say::Own { save: saves[1].path.clone(), song: night.clone() });
    say(&mut choices, &Say::Join { song: night, into: own.clone() });
    assert_eq!(grouped(&saves, &choices).len(), 1);
    say(&mut choices, &Say::Own { save: saves[1].path.clone(), song: own });
    assert_eq!(grouped(&saves, &choices).len(), 2);
}
