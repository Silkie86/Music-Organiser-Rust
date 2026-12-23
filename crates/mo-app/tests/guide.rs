//! The quick start guide against a made-up computer: folders under the test build's own fixtures folder, under fixed
//! names, never a random temp one (sounds in a temp folder aren't listed).

#![expect(clippy::unwrap_used, reason = "tests")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Local;
use mo_app::guide::find::{self, Where};
use mo_app::guide::{self, Added, Found, Guide, Reading, Shown, Step};
use mo_app::sound_scan::{FolderScan, ScanState};
use mo_library::folders::FolderList;

/// A new, empty computer called `name`.
fn computer(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-app-guide").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Its own places: one user's folders, a second drive, and where programs go.
fn places(at: &Path) -> Where {
    let home = at.join("C/Users/Sam");
    let documents = home.join("Documents");
    fs::create_dir_all(&documents).unwrap();
    Where {
        documents: Some(documents),
        own: ["Music", "Desktop", "Downloads"].map(|name| home.join(name)).to_vec(),
        clouds: vec![home.join("OneDrive")],
        home: Some(home),
        drives: vec![at.join("C"), at.join("D")],
        programs: vec![at.join("C/Program Files")],
    }
}

fn files(at: &Path, names: &[&str]) {
    for name in names {
        let path = at.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// Everything the look says of the computer at `at`, given to a guide.
fn looked(at: &Where, first: bool, listed: [Vec<String>; 3]) -> Guide {
    let guide = Mutex::new(Guide::new(first, listed.clone()));
    guide::look(at, &listed, &|| false, &|found| guide.lock().unwrap().take(found));
    guide.into_inner().unwrap()
}

fn shown(guide: &Guide) -> Vec<Shown> {
    guide.shown(Local::now().date_naive())
}

/// Each row as "name | path from the computer's top | tick | count".
fn lines(guide: &Guide, at: &Path) -> Vec<String> {
    let top = format!("{}/", text(at));
    shown(guide)
        .iter()
        .map(|r| {
            let tick = if r.missing {
                "?"
            } else if r.ticked {
                "x"
            } else {
                "-"
            };
            format!(
                "{} | {} | {tick} | {}",
                r.name,
                r.path.replace('\\', "/").replace(&top.replace('\\', "/"), ""),
                r.count
            )
        })
        .collect()
}

/// A computer with four DAWs, songs in the usual places and elsewhere, samples and MIDI packs.
fn full(name: &str) -> PathBuf {
    let at = computer(name);
    let documents = "C/Users/Sam/Documents";
    files(
        &at,
        &[
            "C/Program Files/Image-Line/FL Studio 2025/FL64.exe",
            "C/Program Files/Image-Line/FL Studio 2025/Data/Patches/Packs/Drums/Kick.wav",
            "C/Program Files/Bitwig Studio/Bitwig Studio.exe",
            "C/Program Files/Ableton/Live 12 Suite/Live.exe",
            &format!("{documents}/Image-Line/FL Studio/Projects/Night Drive_3.flp"),
            &format!("{documents}/Image-Line/FL Studio/Projects/Glass.flp"),
            &format!("{documents}/Image-Line/FL Studio/Projects/Backup/Glass (autosaved at 4h10).flp"),
            &format!("{documents}/Splice/Samples/packs/One/hat.wav"),
            &format!("{documents}/Splice/Samples/packs/One/snare.wav"),
            &format!("{documents}/Splice/Presets/one.fxp"),
            "D/Music/Bitwig Studio/Projects/Slow Orbit/Slow Orbit.bwproject",
            "D/Music/Bitwig Studio/Projects/Slow Orbit/samples/kick.wav",
            "D/Samples/Kicks/a.wav",
            "D/Samples/Kicks/b.wav",
            "D/Samples/MIDI Packs/one.mid",
            "D/Samples/MIDI Packs/Deep/two.mid",
            "D/Empty Samples/readme.txt",
            "D/Old Backup/Projects/Glass.flp",
        ],
    );
    at
}

#[test]
fn a_new_pc_s_folders_are_found_and_ticked() {
    let at = full("new");
    let mut guide = looked(&places(&at), true, Default::default());
    assert_eq!(guide.step(), Step::Projects);
    assert_eq!(
        lines(&guide, &at),
        [
            "FL Studio | C/Users/Sam/Documents/Image-Line/FL Studio/Projects | x | 2 projects",
            "Bitwig Studio | D/Music/Bitwig Studio/Projects | x | 1 project",
            "Ableton Live | Installed, but its projects weren't in the usual places | ? | ",
        ]
    );
    let row = shown(&guide).remove(0);
    assert!(row.note == "Newest: Night Drive, today" || row.note == "Newest: Glass, today", "{}", row.note);
    assert_eq!(guide.yes(), "Yes, these are right");
    let changes = guide.changes();
    assert!(changes.iter().all(|c| c.add && c.list == FolderList::Projects));
    let projects: Vec<String> = changes.into_iter().map(|c| c.folder).collect();
    assert_eq!(projects.len(), 2);

    assert_eq!(guide.yes_to().len(), 2);
    assert_eq!(
        lines(&guide, &at),
        [
            "Splice | C/Users/Sam/Documents/Splice/Samples | x | 2 sounds",
            "Samples | D/Samples | x | 2 sounds",
            "FL Studio's own packs | C/Program Files/Image-Line/FL Studio 2025/Data/Patches/Packs | - | 1 sound",
        ],
        "a folder with no sounds in it isn't offered, nor a song's own samples"
    );
    assert_eq!(shown(&guide)[2].note, "Came with FL Studio");

    guide.yes_to();
    assert_eq!(lines(&guide, &at), ["MIDI Packs | D/Samples/MIDI Packs | x | 2 files"]);
    assert_eq!((shown(&guide)[0].note.as_str(), guide.yes()), ("In your sample folder", "Yes, use this one"));
    guide.none_of_them();
    assert!(guide.changes().is_empty());
    assert_eq!(guide.yes(), "Next");
    guide.yes_to();
    assert_eq!(guide.step(), Step::Ready);
    assert_eq!([Step::Projects, Step::Samples, Step::Midi].map(|s| guide.total(s)), [3, 4, 0]);
    assert!(guide.has_daw("Bitwig Studio") && !guide.has_daw("Studio One"));
    guide.back();
    assert_eq!(guide.step(), Step::Midi);
}

#[test]
fn an_answer_can_be_changed_before_and_after_yes() {
    let at = full("changed");
    files(&at, &["D/Sets/One Project/One.als", "D/Sets/Two Project/Two.als"]);
    let mut guide = looked(&places(&at), true, Default::default());
    assert_eq!(lines(&guide, &at)[1], "Ableton Live | D/Sets | x | 2 projects");
    let id = shown(&guide)[0].id;
    let other = text(&at.join("D/Music/FLPs"));
    fs::create_dir_all(&other).unwrap();
    assert_eq!(guide.change(id, other.clone()), Added::New, "to be counted");
    assert_eq!(lines(&guide, &at)[0], "FLPs | D/Music/FLPs | x | Counting\u{2026}", "in the old one's place");
    guide::count(Step::Projects, &other, &|| false, &|_| {});
    let bitwig = shown(&guide)[2].clone();
    guide.tick(bitwig.id, false);
    let added: Vec<String> = guide.changes().into_iter().map(|c| c.folder).collect();
    assert_eq!(added, [other.clone(), text(&at.join("D/Sets"))]);
    assert_eq!(guide.yes_to().len(), 2);
    // Back, and another answer: what's off the list now comes off it, and what's new goes on.
    guide.back();
    guide.tick(shown(&guide)[0].id, false);
    assert_eq!(shown(&guide)[0].note, "Songs already listed stay");
    guide.tick(bitwig.id, true);
    let changes: Vec<(String, bool)> = guide.changes().into_iter().map(|c| (c.folder, c.add)).collect();
    assert_eq!(changes, [(other.clone(), false), (bitwig.path.clone(), true)]);
    // The same folder picked for another row is one row.
    let rows = shown(&guide).len();
    assert_eq!(guide.change(shown(&guide)[0].id, bitwig.path.clone()), Added::There);
    assert_eq!(shown(&guide).len(), rows - 1);
    assert_eq!(guide.add(bitwig.path.clone()), Added::There);
    // One in a ticked folder is read already.
    assert_eq!(guide.add(text(&Path::new(&bitwig.path).join("Slow Orbit"))), Added::Inside(bitwig.path));
}

#[test]
fn opened_again_it_shows_the_folders_in_use_and_only_offers_the_rest() {
    let at = full("again");
    let own = text(&at.join("D/Music/Bitwig Studio/Projects"));
    let gone = text(&at.join("D/Gone"));
    let mut guide = looked(&places(&at), false, [vec![own.clone(), gone.clone()], vec![], vec![]]);
    assert_eq!(
        lines(&guide, &at),
        [
            "Bitwig Studio | D/Music/Bitwig Studio/Projects | x | 1 project",
            "Gone | D/Gone | x | Not there now",
            "FL Studio | C/Users/Sam/Documents/Image-Line/FL Studio/Projects | - | 2 projects",
            "Ableton Live | Installed, but its projects weren't in the usual places | ? | ",
        ]
    );
    assert!(guide.changes().is_empty(), "nothing changes by itself");
    assert!(guide.skipped().is_empty());
    assert!(guide.yes_to().is_empty());
    assert!(shown(&guide).iter().all(|r| !r.ticked));
    // A DAW whose projects you find yourself takes its name.
    guide.back();
    let live = shown(&guide).pop().unwrap();
    assert!(live.missing && guide.change(live.id, text(&at.join("D/Live"))) == Added::New);
    assert_eq!(shown(&guide).last().map(|r| (r.name.clone(), r.missing)), Some(("Ableton Live".into(), false)));
}

#[test]
fn skipping_the_first_question_still_uses_the_daws_own_folders() {
    let at = full("skipped");
    let mut guide = looked(&places(&at), true, Default::default());
    assert_eq!(guide.skipped().len(), 2);
    guide.yes_to();
    assert!(guide.skipped().is_empty(), "nothing of a question that wasn't answered");
}

#[test]
fn an_empty_pc_says_so() {
    let at = computer("empty");
    let guide = looked(&places(&at), true, Default::default());
    assert!(shown(&guide).is_empty());
    assert!(guide.under().contains("couldn't find a DAW") && guide.yes() == "Next", "{}", guide.under());
    assert_eq!(guide.looking(), "");
}

#[test]
fn many_folders_of_songs_beside_each_other_are_the_one_they_are_in() {
    let at = computer("beside");
    files(
        &at,
        &[
            "D/Tunes/2022/a.flp",
            "D/Tunes/2023/b.flp",
            "D/Tunes/2024/c.flp",
            "D/Apart/FL Projects/d.flp",
            "D/Apart/Bitwig Projects/E/E.bwproject",
            "D/Apart/Other Projects/F/F.song",
            "D/loose.flp",
        ],
    );
    let swept = find::sweep(&places(&at), &Default::default(), &|| false);
    let mut found: Vec<String> =
        swept.projects.iter().map(|p| text(p).replace(&format!("{}/", text(&at)), "").replace('\\', "/")).collect();
    found.sort();
    assert_eq!(found, ["D/Apart/Bitwig Projects", "D/Apart/FL Projects", "D/Apart/Other Projects", "D/Tunes"]);
    let known = [vec![text(&at.join("D/Tunes"))], vec![], vec![]];
    assert_eq!(find::sweep(&places(&at), &known, &|| false).projects.len(), 3, "not what's known");
    assert!(find::sweep(&places(&at), &Default::default(), &|| true).cut_short);
}

/// What a look finds of each kind on the computer at `at`, by its place below the top.
fn swept(at: &Path, known: &[Vec<String>; 3]) -> [Vec<String>; 3] {
    let found = find::sweep(&places(at), known, &|| false);
    assert!(!found.cut_short);
    [found.projects, found.samples, found.midi].map(|folders| {
        let below = |p: &PathBuf| p.strip_prefix(at).unwrap().to_str().unwrap().replace('\\', "/");
        let mut found: Vec<String> = folders.iter().map(below).collect();
        found.sort();
        found
    })
}

#[test]
fn a_song_lying_loose_doesn_t_hide_what_s_beside_it() {
    let at = computer("loose");
    files(
        &at,
        &[
            "D/Work/Music/old idea.als",
            "D/Work/Music/Samples/kick.wav",
            "D/Work/Music/MIDI Packs/one.mid",
            // Songs in folders of their own, called like them or with what the DAW makes beside them.
            "D/Songs/Tide/Tide v2.bwproject",
            "D/Songs/Tide/samples/kick.wav",
            "D/Live/First/other name.als",
            "D/Live/First/Ableton Project Info/x.cfg",
            "D/Live/First/Samples/kick.wav",
        ],
    );
    assert_eq!(
        swept(&at, &Default::default()),
        [vec!["D/Live", "D/Songs", "D/Work/Music"], vec!["D/Work/Music/Samples"], vec!["D/Work/Music/MIDI Packs"]]
    );
}

#[test]
fn samples_in_a_folder_of_projects_are_found_again_too() {
    let at = computer("inside");
    files(
        &at,
        &[
            "D/Music/One/One.bwproject",
            "D/Music/Samples/kick.wav",
            "D/Music/2022/a.flp",
            "D/Music/2023/a.flp",
            "D/Music/2024/a.flp",
        ],
    );
    let music = text(&at.join("D/Music"));
    let none: [Vec<String>; 3] = [vec![], vec!["D/Music/Samples".to_owned()], vec![]];
    assert_eq!(swept(&at, &[vec![music], vec![], vec![]]), none);
    // And what's beside a folder in use isn't drawn into the one they're both in, which would hold it.
    let year = text(&at.join("D/Music/2022"));
    let beside = swept(&at, &[vec![year], vec![], vec![]])[0].clone();
    assert_eq!(beside, ["D/Music/2023", "D/Music/2024", "D/Music/One"]);
}

#[test]
fn many_kits_are_one_question() {
    let at = computer("kits");
    let kits = ["Air", "Bass", "Clap", "Dust", "Echo", "Fuzz"];
    let mut names: Vec<String> = kits.iter().map(|k| format!("D/Packs/{k}/MIDI/loop.mid")).collect();
    names.extend(kits.iter().map(|k| format!("D/Drums/{k} Drum Kit/kick.wav")));
    names.extend(kits.iter().map(|k| format!("D/FL/Song {k}/{k}.flp")));
    // Beside your projects they stay apart.
    names.extend(kits.iter().map(|k| format!("D/Mixed/{k} Samples/kick.wav")));
    names.push("D/Mixed/Projects/x.flp".to_owned());
    files(&at, &names.iter().map(String::as_str).collect::<Vec<_>>());
    let [projects, samples, midi] = swept(&at, &Default::default());
    assert_eq!((projects, midi), (vec!["D/FL".into(), "D/Mixed/Projects".into()], vec!["D/Packs".into()]));
    assert_eq!((samples.len(), samples[0].as_str()), (7, "D/Drums"));
}

#[test]
fn everything_you_have_is_never_one_folder() {
    let at = computer("whole");
    let home = "C/Users/Sam";
    files(
        &at,
        &[
            &format!("{home}/Desktop/loose.flp"),
            &format!("{home}/OneDrive/Tide/Tide.als"),
            &format!("{home}/OneDrive/Samples/kick.wav"),
            "C/Windows.old/Users/Sam/Documents/Old Projects/a.flp",
        ],
    );
    let found = swept(&at, &Default::default());
    assert_eq!(found, [vec![format!("{home}/OneDrive/Tide")], vec![format!("{home}/OneDrive/Samples")], vec![]]);
}

#[test]
fn the_newest_fl_studio_s_packs_are_offered() {
    let at = computer("versions");
    let packs = |version: &str| format!("C/Program Files/Image-Line/{version}/Data/Patches/Packs/kick.wav");
    files(&at, &[&packs("FL Studio 20"), &packs("FL Studio 21"), &packs("FL Studio 2025")]);
    assert!(text(&find::fl_packs(&places(&at)).unwrap()).contains("FL Studio 2025"));
}

/// The look's pieces, in the order they were told.
fn pieces(at: &Where, listed: &[Vec<String>; 3]) -> Vec<Found> {
    let told = Mutex::new(Vec::new());
    guide::look(at, listed, &|| false, &|found| told.lock().unwrap().push(found));
    told.into_inner().unwrap()
}

#[test]
fn what_s_found_after_yes_is_offered_and_never_said_to_be_read() {
    let at = full("late");
    let (soon, late): (Vec<_>, Vec<_>) =
        pieces(&places(&at), &Default::default()).into_iter().partition(|f| matches!(f, Found::Usual { .. }));
    let mut guide = Guide::new(true, Default::default());
    soon.into_iter().for_each(|f| guide.take(f));
    assert_eq!(guide.yes(), "Yes, this is right", "FL Studio's own folder");
    let mut kept = 0;
    for _ in 0..3 {
        kept += guide.yes_to().len();
    }
    assert_eq!((guide.step(), kept), (Step::Ready, 1));
    assert_eq!(guide.turned_up(), None);
    late.into_iter().for_each(|f| guide.take(f));
    // Only what was said yes to counts.
    assert_eq!([Step::Projects, Step::Samples, Step::Midi].map(|s| guide.total(s)), [2, 0, 0]);
    assert_eq!(guide.rows_read(&Reading::default()).map(|r| r.words)[1], "No sounds");
    // The last screen says so, and leads back there, where nothing new is ticked.
    let (step, words) = guide.turned_up().unwrap();
    assert_eq!((step, words.as_str()), (Step::Projects, "1 more project folder turned up"));
    guide.go_to(step);
    assert_eq!(shown(&guide).iter().filter(|r| r.ticked).count(), 1);
    assert!(guide.changes().is_empty());
    guide.yes_to();
    assert_eq!(guide.step(), Step::Samples);
    guide.go_to(Step::Ready);
    assert_eq!(guide.turned_up().unwrap().1, "2 more sample folders turned up");
}

#[test]
fn midi_in_a_big_sample_folder_is_waited_for() {
    let at = full("slow-count");
    let mut guide = Guide::new(true, Default::default());
    let (counted, before): (Vec<_>, Vec<_>) =
        pieces(&places(&at), &Default::default()).into_iter().partition(|f| matches!(f, Found::Sounds(..)));
    before.into_iter().for_each(|f| guide.take(f));
    guide.yes_to();
    guide.yes_to();
    assert_eq!((guide.step(), guide.looking()), (Step::Midi, "Looking in your sample folders\u{2026}"));
    assert!(shown(&guide).is_empty());
    // Not "No sounds", either, on the last screen.
    guide.yes_to();
    let sounds = &guide.rows_read(&Reading::default())[1];
    assert_eq!((sounds.words.as_str(), sounds.done), ("Looking\u{2026}", false));
    guide.back();
    counted.into_iter().for_each(|f| guide.take(f));
    assert_eq!(guide.looking(), "");
    assert_eq!(lines(&guide, &at), ["MIDI Packs | D/Samples/MIDI Packs | - | 2 files"], "after its answer: unticked");
}

#[test]
fn change_replaces_its_own_row_and_the_old_folder_stays_away() {
    let at = full("replaced");
    let own = text(&at.join("D/Samples"));
    let mut guide = Guide::new(false, [vec![], vec![own.clone()], vec![]]);
    guide.yes_to();
    let packs = at.join("C/Program Files/Image-Line/FL Studio 2025/Data/Patches/Packs");
    guide.take(Found::Usual { folders: vec![], installed: vec![], packs: Some(packs) });
    // The packs' row is last, and changing it leaves the folder in use alone.
    let row = shown(&guide).pop().unwrap();
    assert_eq!(row.name, "FL Studio's own packs");
    let kicks = text(&at.join("D/Kicks"));
    assert_eq!(guide.change(row.id, kicks.clone()), Added::New);
    let paths = |guide: &Guide| shown(guide).into_iter().map(|r| r.path).collect::<Vec<_>>();
    assert_eq!(paths(&guide), [own.clone(), kicks.clone()]);
    assert!(guide.changes().iter().all(|c| c.add), "nothing comes off");
    // Your songs use the folder that was changed: it isn't put back.
    let id = shown(&guide)[0].id;
    let other = text(&at.join("D/Other"));
    guide.change(id, other.clone());
    guide.take(Found::Used { counts: vec![], more: vec![PathBuf::from(&own)] });
    assert_eq!(paths(&guide), [other, kicks]);
}

#[test]
fn a_folder_that_holds_a_daw_s_own_is_enough() {
    let at = full("holds");
    let documents = text(&at.join("C/Users/Sam/Documents"));
    let guide = looked(&places(&at), false, [vec![documents], vec![], vec![]]);
    let names: Vec<String> = shown(&guide).into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["FL Studio", "Bitwig Studio", "Ableton Live"], "not FL Studio's own folder beside it");
    // Mixed ones are found, whatever the folder is called.
    let mut mixed = Guide::new(true, Default::default());
    mixed.take(Found::Usual { folders: vec![], installed: vec!["FL Studio", "Bitwig Studio"], packs: None });
    mixed.add("D/All".to_owned());
    let daws = vec!["Bitwig Studio", "FL Studio"];
    mixed.take(Found::Projects("D/All".to_owned(), find::Projects { count: 9, daws, ..Default::default() }));
    assert!(shown(&mixed).iter().all(|r| !r.missing));
    assert!(mixed.has_daw("Bitwig Studio"));
}

#[test]
fn the_folders_your_songs_use_are_offered() {
    let at = computer("used");
    let here = places(&at);
    let projects = text(&at.join("D/Music/Projects"));
    let mut used: Vec<String> = (0..6).map(|i| text(&at.join(format!("D/Music/Kicks/Deep/{i}.wav")))).collect();
    used.extend((0..6).map(|i| text(&at.join(format!("D/Music/Projects/Song/{i}.wav")))));
    used.extend((0..6).map(|i| text(&at.join(format!("C/Program Files/Synth/{i}.wav")))));
    used.extend((0..6).map(|i| text(&at.join(format!("D/Gone/{i}.wav")))));
    used.extend((0..3).map(|i| text(&at.join(format!("D/Few/{i}.wav")))));
    used.push("loose.wav".to_owned());
    for folder in ["D/Music/Kicks/Deep", "D/Music/Projects/Song", "C/Program Files/Synth", "D/Few"] {
        fs::create_dir_all(at.join(folder)).unwrap();
    }
    let found = find::from_songs(&here, &used, std::slice::from_ref(&projects));
    assert_eq!(found, [at.join("D/Music/Kicks")], "not the folder that holds the projects too");
    let beside = [projects.clone(), text(&at.join("D/Music/Kicks/Loops"))];
    assert_eq!(find::from_songs(&here, &used, &beside), [at.join("D/Music/Kicks/Deep")], "nor one offered already");
    let kicks = text(&at.join("D/Music/Kicks"));
    assert_eq!(find::used_in(&[kicks.clone(), projects], &used), [6, 6]);

    let mut guide = Guide::new(true, Default::default());
    guide.yes_to();
    guide.take(Found::Used { counts: vec![], more: found });
    guide.take(Found::Used { counts: vec![(kicks.clone(), 6)], more: vec![] });
    guide.take(Found::SoFar(kicks.clone(), 1200));
    assert_eq!(shown(&guide)[0].count, "1,200 so far\u{2026}");
    let counted = find::Sounds { count: 1500, ..find::Sounds::default() };
    guide.take(Found::Sounds(kicks, counted));
    assert_eq!(
        (shown(&guide)[0].count.as_str(), shown(&guide)[0].note.as_str()),
        ("1,500 sounds", "Your songs use 6 of them")
    );
}

#[test]
fn midi_all_over_a_sample_folder_is_offered_as_the_folder() {
    let at = computer("midi");
    files(
        &at,
        &[
            "D/Samples/A/MIDI/a.mid",
            "D/Samples/B/MIDI/b.mid",
            "D/Samples/C/MIDI/c.mid",
            "D/Samples/D/loop.mid",
            "D/Samples/k.wav",
        ],
    );
    let mut guide = looked(&places(&at), true, Default::default());
    guide.yes_to();
    guide.yes_to();
    assert_eq!(lines(&guide, &at), ["Samples | D/Samples | x | 4 files"]);
}

#[test]
fn a_yes_that_couldn_t_be_kept_is_tried_again() {
    let at = full("not-kept");
    let mut guide = looked(&places(&at), true, Default::default());
    assert_eq!(guide.yes_to().len(), 2);
    guide.back();
    assert!(guide.changes().is_empty(), "kept, as far as it knows");
    guide.list_is(FolderList::Projects, Vec::new());
    assert_eq!(guide.yes_to().len(), 2);
}

#[test]
fn a_yes_is_kept_in_the_folder_lists() {
    let at = full("kept");
    let songs = mo_app::song_library::start_new(&at).expect("a new library");
    let library = songs.library;
    assert_eq!(guide::read_lists(&library).unwrap(), [vec![], vec![], Vec::<String>::new()], "nothing before you say");

    let mut guide = looked(&places(&at), true, Default::default());
    let mut said = Vec::new();
    for _ in 0..3 {
        let changes = guide.yes_to();
        said.push(changes.iter().map(|c| c.folder.clone()).collect::<Vec<_>>());
        let kept = guide::keep(&library, changes);
        assert_eq!((kept.done.len(), kept.failed), (said.last().unwrap().len(), vec![]));
    }
    let lists = guide::read_lists(&library).unwrap();
    assert_eq!(lists.to_vec(), said);
    assert!(lists.iter().all(|l| !l.is_empty()), "{lists:?}");

    // Opened again on them: the same Yes changes nothing, and one unticked comes off its list only.
    let mut again = looked(&places(&at), false, lists.clone());
    let first = shown(&again)[0].id;
    again.tick(first, false);
    let gone = guide::keep(&library, again.yes_to());
    assert!(gone.changed(FolderList::Projects, false) && !gone.changed(FolderList::Projects, true));
    assert!(guide::keep(&library, again.yes_to()).done.is_empty());
    let now = guide::read_lists(&library).unwrap();
    assert_eq!((now[0].len(), &now[1..]), (lists[0].len() - 1, &lists[1..]));

    // No library to keep them in: each says so.
    let nowhere = at.join("nowhere/songs.db");
    let add = guide::Change { list: FolderList::Samples, folder: text(&at.join("D/Samples")), add: true };
    let failed = guide::keep(&nowhere, vec![add]).failed;
    assert!(failed.len() == 1 && failed[0].contains("couldn't be added"), "{failed:?}");
}

#[test]
fn the_last_screen_follows_the_reading() {
    let at = full("reading");
    let mut guide = looked(&places(&at), true, Default::default());
    for _ in 0..3 {
        guide.yes_to();
    }
    assert_eq!(guide.step(), Step::Ready);
    let words = |guide: &Guide, now: &Reading| guide.rows_read(now).map(|r| (r.words, r.done));
    let says = |words: &str, done: bool| (words.to_owned(), done);
    // Nothing has begun yet.
    let mut now = Reading { songs_busy: true, midi_waits: true, ..Reading::default() };
    assert_eq!(words(&guide, &now), [says("0 of 3", false), says("0 of 4", false), says("Waiting its turn", false)]);
    // All read, and being put in the list: not back to none.
    now.songs_were_read = true;
    assert_eq!(guide.rows_read(&now)[0].words, "Nearly there\u{2026}");
    now.songs = Some((2, 3));
    now.midi = Some(0.45);
    let folder = text(&at.join("D/Samples"));
    let part = FolderScan { folder, files: 2, to_listen: 2, listened: 1, ..FolderScan::default() };
    now.sounds = Some(ScanState { running: true, folders: vec![part.clone()], ..ScanState::default() });
    assert_eq!(words(&guide, &now), [says("2 of 3", false), says("1 of 4", false), says("45% read", false)]);
    assert!((guide.rows_read(&now)[1].level - 0.25).abs() < 0.001);
    let splice = text(&at.join("C/Users/Sam/Documents/Splice/Samples"));
    let all = |folder: String| FolderScan { folder, files: 2, ..FolderScan::default() };
    let done = Reading {
        sounds: Some(ScanState { folders: vec![all(part.folder), all(splice)], ..ScanState::default() }),
        ..Reading::default()
    };
    assert_eq!(words(&guide, &done), [says("3 projects", true), says("4 sounds", true), says("2 files", true)]);
    assert!(guide.rows_read(&done).iter().all(|r| r.level >= 1.0));
    // A scan that ended early says so.
    let half = |folder: &str| FolderScan { files: 2, to_listen: 1, ..all(text(&at.join(folder))) };
    let folders = vec![half("D/Samples"), half("C/Users/Sam/Documents/Splice/Samples")];
    let stopped = ScanState { folders, stopped: Some("the library is locked".into()), ..ScanState::default() };
    let sounds = &guide.rows_read(&Reading { sounds: Some(stopped), ..Reading::default() })[1];
    assert_eq!((sounds.words.as_str(), sounds.done), ("Stopped at 2 of 4", false));
    // Opened again with nothing added there's nothing to wait for, whatever the scan says.
    let own = text(&at.join("D/Samples"));
    let again = looked(&places(&at), false, [vec![], vec![own], vec![]]);
    let none = Reading::default();
    assert_eq!(words(&again, &none), [says("No projects", true), says("2 sounds", true), says("No files", true)]);
}

#[test]
fn with_no_packs_the_midi_comes_from_the_songs() {
    let at = full("no-packs");
    let mut guide = looked(&places(&at), true, Default::default());
    guide.yes_to();
    guide.yes_to();
    guide.none_of_them();
    guide.yes_to();
    let mut now = Reading { songs_busy: true, ..Reading::default() };
    assert_eq!(guide.rows_read(&now)[2].words, "After your songs");
    now.songs_busy = false;
    let midi = &guide.rows_read(&now)[2];
    assert_eq!((midi.words.as_str(), midi.done), ("From your songs", true));
}
