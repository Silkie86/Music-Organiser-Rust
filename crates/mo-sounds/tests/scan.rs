//! Walking real sample folders and planning a scan. The folders are made in the test build's own fixtures folder,
//! under a fixed name, never a random temp one.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use mo_library::scan::{Found, FoundFile};
use mo_sounds::scan::{FolderNow, GONE_FOR, LeftFor, OnDrive, Sifted, find_sounds, heard_better, plan, sift_gone};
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
    let gone = known.iter().filter(|k| !there.contains(&k.id)).map(|k| k.path.clone()).collect();
    let folder = FolderNow { folder: r"E:\", drive: drive.map(str::to_owned), noted: noted.to_vec() };
    sift_gone(gone, known, &[folder], now)
}

fn ids(range: std::ops::RangeInclusive<i64>) -> Vec<i64> {
    range.collect()
}

/// What was left, and whether it's told.
fn left(s: &Sifted) -> Vec<(usize, LeftFor, bool)> {
    s.left.iter().map(|l| (l.sounds, l.why, l.news)).collect()
}

fn on(drive: Option<&str>, from: i64, gone_since: Option<i64>) -> OnDrive {
    OnDrive { drive: drive.map(str::to_owned), from, gone_since }
}

#[test]
fn another_drive_with_the_letter_forgets_nothing() {
    let known = on_e(1..=1000);
    // His drive: a deleted sound is forgotten, and the drive is noted.
    let s = sifted(&known, &ids(1..=999), Some("{a}"), &[], 0);
    assert_eq!(s.forget, [r"E:\Kick 1000.wav"]);
    assert_eq!(s.notes, [(r"E:\".to_owned(), vec![on(Some("{a}"), 0, None)])]);
    let noted = s.notes[0].1.clone();
    // Another drive in its place, even with a sound of the same name: everything else is left, and told.
    let s = sifted(&known, &[7], Some("{b}"), &noted, 0);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(999, LeftFor::OtherDrive, true)]));
    let noted = s.notes[0].1.clone();
    assert_eq!(noted, [on(Some("{a}"), 0, None), on(Some("{b}"), 1001, None)]);
    // The scan took in more sounds from it than the first had: still left, but not told again.
    let known = on_e(1..=3000);
    let s = sifted(&known, &ids(1001..=3000), Some("{b}"), &noted, 0);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(1000, LeftFor::OtherDrive, false)]));
    assert_eq!(s.notes[0].1, noted);
    // One deleted from the other drive is forgotten.
    let s = sifted(&known, &ids(1001..=2999), Some("{b}"), &noted, 0);
    assert_eq!(s.forget, [r"E:\Kick 3000.wav"]);
    // The first drive is back: now it's the other one's sounds that are left.
    let s = sifted(&known, &ids(1..=1000), Some("{a}"), &noted, 0);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(2000, LeftFor::OtherDrive, false)]));
    let back = s.notes[0].1.clone();
    assert_eq!(back, [on(Some("{a}"), 0, None), on(Some("{b}"), 1001, None), on(Some("{a}"), 3001, None)]);
    // And in turns, with nothing new on either: nothing more is noted.
    let s = sifted(&known, &ids(1001..=3000), Some("{b}"), &back, 0);
    assert_eq!((s.forget.len(), &s.notes[0].1), (0, &noted));
    // Even one the computer can't name takes nothing.
    let s = sifted(&known, &[], None, &noted, 0);
    assert_eq!(s.forget.len(), 0);
}

#[test]
fn a_copy_of_the_drive_takes_its_place() {
    let known = on_e(1..=1000);
    let s = sifted(&known, &ids(1..=1000), Some("{new}"), &[on(Some("{a}"), 0, None)], 0);
    assert_eq!(s.notes[0].1, [on(Some("{new}"), 0, None)]);
    // What's deleted from it later is forgotten.
    let s = sifted(&known, &ids(1..=900), Some("{new}"), &s.notes[0].1, 0);
    assert_eq!((s.forget.len(), s.left.len()), (100, 0));
}

#[test]
fn a_folder_really_emptied_is_forgotten_after_a_week() {
    let known = on_e(1..=1000);
    let noted = [on(Some("{a}"), 0, None)];
    let s = sifted(&known, &[], Some("{a}"), &noted, 500);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(1000, LeftFor::AWeek, true)]));
    let noted = s.notes[0].1.clone();
    assert_eq!(noted, [on(Some("{a}"), 0, Some(500))]);
    let s = sifted(&known, &[], Some("{a}"), &noted, 499 + GONE_FOR);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(1000, LeftFor::AWeek, false)]));
    let s = sifted(&known, &[], Some("{a}"), &noted, 500 + GONE_FOR);
    assert_eq!((s.forget.len(), s.long_gone, s.left.len()), (1000, 1000, 0));
    assert_eq!(s.notes[0].1, [on(Some("{a}"), 0, None)]);
    // Back before the week is over: nothing is noted of it any more.
    let s = sifted(&known, &ids(1..=1000), Some("{a}"), &noted, 600);
    assert_eq!(s.notes[0].1, [on(Some("{a}"), 0, None)]);
    // A small folder, or a pack that's less than half of it, is forgotten at once.
    let s = sifted(&known[..100], &[], Some("{a}"), &[on(Some("{a}"), 0, None)], 0);
    assert_eq!((s.forget.len(), s.long_gone), (100, 0));
    let s = sifted(&known, &ids(1..=500), Some("{a}"), &[on(Some("{a}"), 0, None)], 0);
    assert_eq!((s.forget.len(), s.long_gone), (500, 0));
}

#[test]
fn where_drives_have_no_name_most_of_a_folder_is_left() {
    let known = on_e(1..=1000);
    // As on a Mac or Linux, and at the first scan that notes drives.
    let s = sifted(&known, &[], None, &[], 50);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(1000, LeftFor::Unsure, true)]));
    let noted = s.notes[0].1.clone();
    assert_eq!(noted, [on(None, 0, Some(50)), on(None, 1001, None)]);
    // What's found there meanwhile doesn't make the first ones a small part of it.
    let known = on_e(1..=3000);
    let s = sifted(&known, &ids(1001..=3000), None, &noted, 60);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(1000, LeftFor::Unsure, false)]));
    let s = sifted(&known, &ids(1..=1000), None, &noted, 60);
    assert_eq!((s.forget.len(), left(&s)), (0, vec![(2000, LeftFor::Unsure, true)]));
    // Everything there again: one drive, for all it can tell.
    let s = sifted(&known, &ids(1..=3000), None, &noted, 60);
    assert_eq!(s.notes[0].1, [on(None, 0, None)]);
    // A pack deleted is forgotten.
    let s = sifted(&known, &ids(1..=2000), None, &[on(None, 0, None)], 60);
    assert_eq!((s.forget.len(), s.left.len()), (1000, 0));
}

#[test]
fn what_the_app_hears_better_now_is_listened_to_again() {
    let file = |path: &str| FoundFile { path: path.to_owned(), size: 1, mtime: 1 };
    let paths = ["/s/Drum Loops/Beat.wav", "/s/Kick.mp3", "/s/Kick.wav", "/s/One.mp3", "/s/Tune.M4A"];
    let found = Found { files: paths.map(file).to_vec(), ..Found::default() };
    let heard = paths.map(|path| HeardSound { path: path.to_owned(), is_loop: false, key: None });
    let names = |again: Vec<FoundFile>| again.into_iter().map(|f| f.path).collect::<Vec<_>>();
    // The loop that was taken for a one-shot, by its folder.
    assert_eq!(names(heard_better(&found, &heard, &[], &[], None)), [paths[0]]);
    // And the kinds read otherwise now, but not one that's listened to anyway.
    let kinds = ["mp3", "m4a"];
    assert_eq!(names(heard_better(&found, &heard, &[file(paths[3])], &kinds, None)), [paths[0], paths[1], paths[4]]);
    // Goes on where it stopped.
    assert_eq!(names(heard_better(&found, &heard, &[], &kinds, Some(paths[1]))), [paths[0], paths[3], paths[4]]);
}
