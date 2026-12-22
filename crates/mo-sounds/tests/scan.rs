//! Walking real sample folders and planning a scan. The folders are made in the test build's own fixtures folder,
//! under a fixed name, never a random temp one.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use mo_library::scan::{Found, FoundFile};
use mo_sounds::scan::{
    FolderNow, GONE_FOR, LeftFor, OnDrive, READS, Sifted, find_sounds, heard_better, may_hear_better, plan, sift_gone,
};
use mo_sounds::{HeardSound, KnownSound};

fn folder(name: &str, files: &[(&str, usize)]) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    // A scan lists nothing in a temp folder, so neither may the build's own be in one.
    assert!(!mo_sounds::scan::in_temp_folder(dir.to_str().unwrap()), "the build folder is in a temp folder: {dir:?}");
    let _ = fs::remove_dir_all(&dir);
    for (path, bytes) in files {
        let p = dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![0u8; *bytes]).unwrap();
    }
    dir
}

fn rel(root: &str, path: &str) -> String {
    path[root.len() + 1..].replace('\\', "/")
}

#[test]
fn finds_sounds_leaving_out_shadows_hidden_folders_and_other_files() {
    let dir = folder(
        "mo-sounds-find",
        &[
            ("Kicks/Kick 1.wav", 3),
            ("Kicks/Kick 2.AIF", 3),
            ("Loops/Groove.flac", 3),
            ("Loops/._Groove.flac", 1),
            ("__MACOSX/Loops/Groove.flac", 1),
            (".cache/x.wav", 1),
            ("Docs/readme.txt", 1),
            ("Old/Song.opus", 1),
            ("Old/Tune.wma", 3),
            ("Kicks/Empty.wav", 0),
        ],
    );
    let root = dir.to_str().unwrap().to_owned();
    let (found, empty) = find_sounds(std::slice::from_ref(&root));
    let names: Vec<String> = found.files.iter().map(|f| rel(&root, &f.path)).collect();
    // The empty one apart, never among the sounds.
    assert_eq!(empty.iter().map(|f| rel(&root, &f.path)).collect::<Vec<_>>(), ["Kicks/Empty.wav"]);
    let mut expected = vec!["Kicks/Kick 1.wav", "Kicks/Kick 2.AIF", "Loops/Groove.flac"];
    // Windows decodes WMA; a Mac or Linux can't, so leaves it out.
    if cfg!(windows) {
        expected.push("Old/Tune.wma");
    }
    assert_eq!(names, expected);
    assert!(found.files.iter().all(|f| f.size == 3 && f.mtime > 0));
}

#[test]
fn plans_what_to_listen_to_follow_and_forget() {
    let dir = folder(
        "mo-sounds-plan",
        &[
            ("Pack 2/Kick.wav", 4),
            ("Pack 2/Pad 90bpm.wav", 5),
            ("New.wav", 6),
            ("Same.wav", 7),
            ("Song.opus", 8),
            ("Empty.wav", 0),
            ("Rendering.wav", 0),
            ("Still rendering.wav", 0),
        ],
    );
    let root = dir.to_str().unwrap().to_owned();
    let (found, empty) = find_sounds(std::slice::from_ref(&root));
    let stamp = |name: &str| found.files.iter().find(|f| f.path.ends_with(name)).map(|f| (f.size, f.mtime)).unwrap();
    let at = |name: &str| dir.join(name).to_str().unwrap().to_owned();
    let known = |path: String, (size, mtime): (i64, i64)| KnownSound {
        path,
        size,
        mtime,
        has_clap: false,
        empty: false,
        id: 1,
    };
    let unplugged = r"Z:\Unplugged".to_owned();
    let known = [
        // Renamed folder: follows, and isn't listened to again.
        known(at("Pack/Kick.wav"), stamp("Kick.wav")),
        // Renamed with a tempo now in its name: follows, and is listened to again.
        known(at("Pack/Pad.wav"), stamp("Pad 90bpm.wav")),
        // Unchanged.
        known(at("Same.wav"), stamp("Same.wav")),
        // Gone for good.
        known(at("Gone.wav"), (1, 1)),
        // Still there but known only as empty (0 bytes: a copy that never finished): forgotten.
        known(at("Empty.wav"), (0, 1)),
        // Had a sound, and its file is empty just now (a render over it): kept, and listened to so its row says it's
        // empty and no list shows it (the whole-app review of 26 Nov, ST-3).
        known(at("Rendering.wav"), (9, 1)),
        // Its row says so already: nothing to do while it stays empty.
        KnownSound { empty: true, ..known(at("Still rendering.wav"), (0, 2)) },
        // A file the app can't read, still there: kept.
        known(at("Song.opus"), (8, 1)),
        // On a drive that isn't plugged in: kept.
        known(format!(r"{unplugged}\Far.wav"), (1, 1)),
        // Outside every listed folder: kept, unlike the C# app.
        known(r"Q:\Elsewhere\Kick.wav".to_owned(), (4, 4)),
    ];
    let p = plan(&found, &empty, &known, &[root.clone(), unplugged.clone()]);
    let listen: Vec<String> = p.listen.iter().map(|f| rel(&root, &f.path)).collect();
    assert_eq!(listen, ["New.wav", "Pack 2/Pad 90bpm.wav", "Rendering.wav"]);
    assert_eq!(p.listen[2].size, 0);
    let moves: Vec<(String, String)> = p.moves.iter().map(|(f, t)| (rel(&root, f), rel(&root, t))).collect();
    assert_eq!(moves.len(), 2);
    assert!(moves.contains(&("Pack/Kick.wav".into(), "Pack 2/Kick.wav".into())));
    assert!(moves.contains(&("Pack/Pad.wav".into(), "Pack 2/Pad 90bpm.wav".into())));
    assert_eq!(p.forget, [at("Gone.wav"), at("Empty.wav")]);
    // A sound kept while its file was empty, once it's filled again: a changed file, listened to again.
    fs::write(dir.join("Still rendering.wav"), [0u8; 12]).unwrap();
    let (found, empty) = find_sounds(std::slice::from_ref(&root));
    let p = plan(&found, &empty, &known, &[root.clone(), unplugged]);
    assert!(p.listen.iter().any(|f| f.path == at("Still rendering.wav") && f.size == 12));
    assert!(!p.forget.contains(&at("Still rendering.wav")) && !p.forget.contains(&at("Rendering.wav")));
}

/// A sample folder that holds a user's temp folder (his whole user folder, say): the files programs leave there, as FL
/// Studio's blank renders, aren't listed, and one an older scan took in is forgotten though its file is still there
/// (Solomon, 12 Nov 2026: "shouldnt be looking in temp and they are blank"). A folder of his own called Temp is his.
#[test]
fn leaves_out_the_files_in_a_temp_folder_and_forgets_the_ones_taken_in_before() {
    let dir = folder(
        "mo-sounds-temp",
        &[("AppData/Local/Temp/Image-Line/{1FD56D3D}_U.wav", 3), ("Music/Samples/Temp/Kick.wav", 3)],
    );
    let root = dir.to_str().unwrap().to_owned();
    let (found, empty) = find_sounds(std::slice::from_ref(&root));
    let names: Vec<String> = found.files.iter().map(|f| rel(&root, &f.path)).collect();
    assert_eq!(names, ["Music/Samples/Temp/Kick.wav"]);
    let render = dir.join("AppData/Local/Temp/Image-Line/{1FD56D3D}_U.wav").to_str().unwrap().to_owned();
    let known = [KnownSound { path: render.clone(), size: 99, mtime: 1, has_clap: false, empty: false, id: 1 }];
    assert_eq!(plan(&found, &empty, &known, std::slice::from_ref(&root)).forget, [render]);
}

/// The sounds numbered `ids` in E:\, as the library knows them.
fn on_e(ids: std::ops::RangeInclusive<i64>) -> Vec<KnownSound> {
    ids.map(|id| KnownSound {
        path: format!(r"E:\Kick {id}.wav"),
        size: id,
        mtime: 1,
        has_clap: false,
        empty: false,
        id,
    })
    .collect()
}

/// A scan at `now` of E:\, with the drive `drive` in it, holding only the sounds numbered `there`.
fn sifted(known: &[KnownSound], there: &[i64], drive: Option<&str>, noted: &[OnDrive], now: i64) -> Sifted {
    let there: HashSet<i64> = there.iter().copied().collect();
    let gone = known.iter().filter(|k| !there.contains(&k.id)).map(|k| k.path.clone()).collect();
    let folder = FolderNow { folder: r"E:\", drive: drive.map(str::to_owned), noted: noted.to_vec() };
    sift_gone(gone, known, &[folder], now)
}

fn ids(range: std::ops::RangeInclusive<i64>) -> Vec<i64> {
    range.collect()
}

/// The drives a scan notes: each one's name, the first number of its sounds, and how many wait to be forgotten.
fn noted(s: &Sifted) -> Vec<(Option<&str>, i64, usize)> {
    s.notes[0].1.iter().map(|d| (d.drive.as_deref(), d.from, d.gone)).collect()
}

/// One start of the app: on which day, the drive E:\ is, and the numbers of the sounds on it, from and to (new ones are
/// added by the scan). Then how many sounds it forgets, and how many it leaves for what, and whether that's told.
type Start<'a> = (i64, Option<&'a str>, &'a [(i64, i64)], usize, &'a [(usize, LeftFor, bool)]);

/// What becomes of the sounds of a sample folder over the days ([`sift_gone`]): his hearts, tags, own types and plays
/// go with a sound that's forgotten.
#[test]
fn sounds_are_forgotten_only_when_theyre_really_gone() {
    use LeftFor::{AWeek, OtherDrive, Unsure};
    let (a, b) = (Some("{a}"), Some("{b}"));
    let table: &[(&str, &[Start<'_>])] = &[
        (
            "a pack really deleted, up to half the folder: at once",
            &[(0, a, &[(1, 1000)], 0, &[]), (1, a, &[(1, 500)], 500, &[]), (2, a, &[(1, 500)], 0, &[])],
        ),
        ("a small folder emptied: at once", &[(0, a, &[(1, 100)], 0, &[]), (1, a, &[], 100, &[])]),
        (
            "most of it really deleted: after a week, told once",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, a, &[(1, 10)], 0, &[(990, AWeek, true)]),
                (7, a, &[(1, 10)], 0, &[(990, AWeek, false)]),
                (8, a, &[(1, 10)], 990, &[]),
                (9, a, &[(1, 5)], 5, &[]),
            ],
        ),
        (
            "moved to a folder that isn't on the list, and new sounds copied in the next day",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, a, &[], 0, &[(1000, AWeek, true)]),
                (2, a, &[(1001, 2500)], 0, &[(1000, AWeek, false)]),
                (7, a, &[(1001, 2500)], 0, &[(1000, AWeek, false)]),
                (8, a, &[(1001, 2500)], 1000, &[]),
            ],
        ),
        (
            "moved, and half of it put back",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, a, &[], 0, &[(1000, AWeek, true)]),
                (2, a, &[(1, 600)], 0, &[(400, AWeek, false)]),
                (3, a, &[(1, 600)], 0, &[(400, AWeek, false)]),
                (8, a, &[(1, 600)], 400, &[]),
            ],
        ),
        (
            "moved, and all of it put back: a pack deleted later goes at once",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, a, &[], 0, &[(1000, AWeek, true)]),
                (2, a, &[(1, 1000)], 0, &[]),
                (30, a, &[(1, 800)], 200, &[]),
            ],
        ),
        (
            "more moved six days after the first: those have their week too, and it's told",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, a, &[(1, 300)], 0, &[(700, AWeek, true)]),
                (7, a, &[], 0, &[(1000, AWeek, true)]),
                (13, a, &[], 0, &[(1000, AWeek, false)]),
                (14, a, &[], 1000, &[]),
            ],
        ),
        (
            "a bigger disk copied from the old one, less a few: they go after a week, and what he deletes later at once",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, b, &[(4, 1000)], 0, &[(3, AWeek, true)]),
                (5, b, &[(4, 1100)], 0, &[(3, AWeek, false)]),
                (8, b, &[(4, 1100)], 3, &[]),
                (9, b, &[(4, 900), (1001, 1100)], 100, &[]),
            ],
        ),
        (
            "a bigger disk with all of it",
            &[(0, a, &[(1, 1000)], 0, &[]), (1, b, &[(1, 1000)], 0, &[]), (2, b, &[(1, 700)], 300, &[])],
        ),
        (
            "two drives in turn: nothing is forgotten, however long one is away",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, b, &[(1001, 3000)], 0, &[(1000, OtherDrive, true)]),
                (40, b, &[(1001, 3000)], 0, &[(1000, OtherDrive, false)]),
                (41, a, &[(1, 1000)], 0, &[(2000, OtherDrive, false)]),
                (90, a, &[(1, 1000), (3001, 3010)], 0, &[(2000, OtherDrive, false)]),
                (91, b, &[(1001, 3000)], 0, &[(1000, OtherDrive, false), (10, OtherDrive, false)]),
                (99, a, &[(1, 1000), (3001, 3010)], 0, &[(2000, OtherDrive, false)]),
            ],
        ),
        (
            "two drives in turn, a pack deleted from one: it goes a week later, whichever was in meanwhile",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, b, &[(1001, 3000)], 0, &[(1000, OtherDrive, true)]),
                (2, a, &[(1, 950)], 0, &[(50, AWeek, true), (2000, OtherDrive, false)]),
                (3, b, &[(1001, 3000)], 0, &[(1000, OtherDrive, false)]),
                (9, a, &[(1, 950)], 50, &[(2000, OtherDrive, false)]),
            ],
        ),
        (
            "two drives in turn, and a sound moved onto the second, which keeps its number",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, b, &[(1001, 3000)], 0, &[(1000, OtherDrive, true)]),
                (2, b, &[(1001, 3000), (7, 7)], 0, &[(999, OtherDrive, false)]),
                (3, a, &[(1, 6), (8, 1000)], 0, &[(1, AWeek, true), (2000, OtherDrive, false)]),
                (4, b, &[(1001, 3000), (7, 7)], 0, &[(999, OtherDrive, false)]),
                (10, a, &[(1, 6), (8, 1000)], 0, &[(1, AWeek, true), (2000, OtherDrive, false)]),
            ],
        ),
        (
            "a backup in turn with the drive it was copied from, each with sounds of its own",
            &[
                (0, a, &[(1, 1000)], 0, &[]),
                (1, b, &[(1, 1000)], 0, &[]),
                (2, b, &[(1, 1050)], 0, &[]),
                (3, a, &[(1, 1000)], 0, &[(50, OtherDrive, true)]),
                (60, a, &[(1, 1000)], 0, &[(50, OtherDrive, false)]),
                (61, b, &[(1, 1050)], 0, &[]),
            ],
        ),
        (
            "a drive that can't be named, unplugged from the folder it's mounted in, and plugged back",
            &[
                (0, None, &[(1, 1000)], 0, &[]),
                (1, None, &[], 0, &[(1000, Unsure, true)]),
                (50, None, &[], 0, &[(1000, Unsure, false)]),
                (51, None, &[(1001, 1500)], 0, &[(1000, Unsure, false)]),
                (52, None, &[(1, 1500)], 0, &[]),
                (53, None, &[(1, 1300)], 200, &[]),
            ],
        ),
        (
            "one that can't be named, most of it gone for long, half of it back: the rest have a week from then",
            &[
                (0, None, &[(1, 1000)], 0, &[]),
                (1, None, &[], 0, &[(1000, Unsure, true)]),
                (50, None, &[(1, 600)], 0, &[(400, AWeek, true)]),
                (56, None, &[(1, 600)], 0, &[(400, AWeek, false)]),
                (57, None, &[(1, 600)], 400, &[]),
            ],
        ),
        (
            "a small stick replaced by a network folder, and back",
            &[
                (0, a, &[(1, 80)], 0, &[]),
                (1, None, &[(81, 120)], 0, &[(80, OtherDrive, true)]),
                (2, a, &[(1, 80)], 0, &[(40, Unsure, true)]),
                (30, None, &[(81, 120)], 0, &[(80, OtherDrive, false)]),
            ],
        ),
    ];
    for (story, starts) in table {
        let mut known: Vec<KnownSound> = Vec::new();
        let mut drives: Vec<OnDrive> = Vec::new();
        for (day, drive, there, forgot, left) in *starts {
            let there: Vec<i64> = there.iter().flat_map(|&(from, to)| from..=to).collect();
            let s = sifted(&known, &there, *drive, &drives, 1_000 + day * GONE_FOR / 7);
            let got: Vec<_> = s.left.iter().map(|l| (l.sounds, l.why, l.news)).collect();
            assert_eq!((s.forget.len(), got.as_slice()), (*forgot, *left), "{story}, day {day}");
            // As the scan does then: the gone ones go, and the new ones are numbered after all there were.
            let newest = known.iter().map(|k| k.id).max().unwrap_or(0);
            known.retain(|k| !s.forget.contains(&k.path));
            known.extend(on_e(1..=3010).into_iter().filter(|k| k.id > newest && there.contains(&k.id)));
            drives = s.notes[0].1.clone();
        }
    }
}

/// What's noted of the drives a folder has been on, and that a week's wait counts apart ([`Sifted::long_gone`]).
#[test]
fn the_drives_of_a_folder_are_noted() {
    let known = on_e(1..=1000);
    // Before anything is noted: his drive, as far as can be told, and a sound deleted from it.
    let s = sifted(&known, &ids(1..=999), Some("{a}"), &[], 0);
    assert_eq!(s.forget, [r"E:\Kick 1000.wav"]);
    assert_eq!(noted(&s), [(Some("{a}"), 0, 0)]);
    // Nothing noted, and most of it gone: it may be another drive already.
    let first = sifted(&known, &[], Some("{b}"), &[], 5);
    assert_eq!((first.forget.len(), first.left[0].why), (0, LeftFor::Unsure));
    assert_eq!(noted(&first), [(None, 0, 1000), (Some("{b}"), 1001, 0)]);
    // Another drive, that brings sounds of its own, and in turns: no more than that is noted.
    let on_a = s.notes[0].1.clone();
    let s = sifted(&known, &[7], Some("{b}"), &on_a, 0);
    assert_eq!(noted(&s), [(Some("{a}"), 0, 0), (Some("{b}"), 1001, 0)]);
    let known = on_e(1..=3000);
    let both = s.notes[0].1.clone();
    let back = sifted(&known, &ids(1..=1000), Some("{a}"), &both, 0).notes[0].1.clone();
    let s = sifted(&known, &ids(1001..=3000), Some("{b}"), &back, 0);
    assert_eq!((back.len(), &s.notes[0].1), (3, &both));
    // A copy takes its drive's place, and what it brings is told apart.
    let known = on_e(1..=1000);
    let s = sifted(&known, &ids(1..=1000), Some("{b}"), &on_a, 0);
    assert_eq!(noted(&s), [(Some("{b}"), 0, 0), (Some("{b}"), 1001, 0)]);
    let again = sifted(&known, &ids(1..=1000), Some("{b}"), &s.notes[0].1, 0);
    assert_eq!(again.notes, s.notes);
    // The ones left for a week are counted; a clock set back starts it again.
    let gone = sifted(&known, &[], Some("{a}"), &on_a, 500).notes[0].1.clone();
    assert_eq!(gone[0].gone_since, Some(500));
    assert_eq!(sifted(&known, &[], Some("{a}"), &gone, 499).notes[0].1[0].gone_since, Some(499));
    let s = sifted(&known, &[], Some("{a}"), &gone, 500 + GONE_FOR);
    assert_eq!((s.forget.len(), s.long_gone), (1000, 1000));
    assert_eq!(noted(&s), [(Some("{a}"), 0, 0)]);
}

#[test]
fn what_the_app_hears_better_now_is_listened_to_again() {
    let file = |path: &str| FoundFile { path: path.to_owned(), size: 1, mtime: 1 };
    let paths = ["/s/Drum Loops/Beat.wav", "/s/Kick.mp3", "/s/Kick.wav", "/s/One.mp3", "/s/Tune.M4A"];
    let found = Found { files: paths.map(file).to_vec(), ..Found::default() };
    let heard: Vec<HeardSound> = (1..)
        .zip(paths)
        .map(|(id, path)| HeardSound { id, path: path.to_owned(), is_loop: false, key: None })
        .collect();
    let on = |drive: &str, from, reads, to: Option<&str>| OnDrive {
        drive: Some(drive.to_owned()),
        from,
        reads,
        heard_to: to.map(str::to_owned),
        ..OnDrive::default()
    };
    let none = HashMap::new();
    // What's listened to again for a folder noted so: which files, and for which of its drives; and what's noted.
    let better = |listen: &[FoundFile], missed: &HashMap<String, u32>, drives: &[OnDrive]| {
        let mut notes = [("/s".to_owned(), drives.to_vec())];
        assert_eq!(
            may_hear_better(&notes),
            drives.iter().any(|d| d.reads < READS && d.drive == drives.last().unwrap().drive)
        );
        let again = heard_better(&found, &heard, listen, missed, &mut notes);
        let names: Vec<(i64, Vec<String>)> =
            again.into_iter().map(|h| (h.from, h.files.into_iter().map(|f| f.path).collect())).collect();
        (names, notes[0].1.iter().map(|d| d.reads).collect::<Vec<_>>())
    };
    let some = |from: i64, at: &[usize]| (from, at.iter().map(|i| paths[*i].to_owned()).collect::<Vec<_>>());
    // The loop that was taken for a one-shot, by its folder, and the kinds read otherwise now, but not one that's
    // listened to anyway.
    let before = [on("{a}", 0, 0, None)];
    assert_eq!(better(&[file(paths[3])], &none, &before), (vec![some(0, &[0, 1, 4])], vec![0]));
    // Goes on where it stopped, for both.
    assert_eq!(better(&[], &none, &[on("{a}", 0, 0, Some(paths[1]))]), (vec![some(0, &[3, 4])], vec![0]));
    // Once; but one that couldn't be reached then is tried again.
    assert_eq!(better(&[], &none, &[on("{a}", 0, READS, None)]), (vec![], vec![READS]));
    let missed = HashMap::from([(paths[1].to_ascii_lowercase(), 1)]);
    assert_eq!(better(&[], &missed, &[on("{a}", 0, READS, None)]), (vec![some(0, &[1])], vec![READS]));
    // Those of the drive that's there; the other one's wait till it is.
    let two = [on("{b}", 0, 0, None), on("{a}", 4, 0, None)];
    assert_eq!(better(&[], &none, &two), (vec![some(4, &[3, 4])], vec![0, 0]));
    // None to listen to again: noted as done, before anything new is kept there.
    let new = [on("{a}", 0, READS, None), on("{b}", 6, 0, None)];
    assert_eq!(better(&[], &none, &new), (vec![], vec![READS, READS]));
    // A folder inside another on the list: each file once, and none for a part of one that's done.
    let mut notes = [("/s", 0), ("/s/Drum Loops", 0)].map(|(f, reads)| (f.to_owned(), vec![on("{a}", 0, reads, None)]));
    let again = heard_better(&found, &heard, &[], &none, &mut notes);
    assert_eq!(again.iter().map(|h| (h.folder.as_str(), h.files.len())).collect::<Vec<_>>(), [("/s", 4)]);
    let mut notes =
        [("/s", READS), ("/s/Drum Loops", 0)].map(|(f, reads)| (f.to_owned(), vec![on("{a}", 0, reads, None)]));
    assert_eq!(heard_better(&found, &heard, &[], &none, &mut notes), []);
}
