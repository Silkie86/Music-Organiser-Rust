//! Exporting presets, into a folder of the test's own (never a real export folder or a project's).

// Test files may unwrap: a test that stops there has failed, which is what it should do.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::HashMap;
use std::path::PathBuf;

use mo_formats::PluginKind;
use mo_formats::presets::{PresetBlob, fxp};
use mo_presets::export;
use mo_presets::filter::{Choice, Type};

fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-presets-export").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn serum(name: &str, place: &str) -> PresetBlob {
    let data = fxp::wrap_chunk(&[1, 2, 3], "Serum", i32::from_be_bytes(*b"XfsX"));
    PresetBlob { place: place.into(), ..PresetBlob::new(name, "Serum", ".fxp", data) }
}

/// What's in a folder, but for the note that says which save its presets are from.
fn names(dir: &std::path::Path) -> Vec<String> {
    let mut n: Vec<_> =
        std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    n.retain(|n| n != export::FROM_FILE);
    n.sort();
    n
}

#[test]
fn exports_into_the_songs_presets_folder_and_overwrites_the_last_export() {
    let root = folder("plain");
    let presets = [serum("Wobble", ""), serum("Wobble", ""), serum("Lead", "Insert 2 · Synths")];
    let first = export::export(&presets, r"C:\Songs\My: Song.flp", &root, None).unwrap();
    assert_eq!(first.folder, root.join("My_ Song").join("Presets"));
    assert_eq!(first.files, ["Serum - Wobble.fxp", "Serum - Wobble 2.fxp", "Serum - Lead (Insert 2 Synths).fxp"]);
    assert_eq!(std::fs::read(first.folder.join("Serum - Wobble.fxp")).unwrap(), presets[0].data);

    // Again, with the sound changed: the same names, written over, no copies, nothing half-written left.
    let changed =
        PresetBlob { data: fxp::wrap_chunk(&[4, 5], "Serum", i32::from_be_bytes(*b"XfsX")), ..serum("Wobble", "") };
    export::export(std::slice::from_ref(&changed), r"C:\Songs\My: Song.flp", &root, None).unwrap();
    assert_eq!(
        names(&first.folder),
        ["Serum - Lead (Insert 2 Synths).fxp", "Serum - Wobble 2.fxp", "Serum - Wobble.fxp"]
    );
    assert_eq!(std::fs::read(first.folder.join("Serum - Wobble.fxp")).unwrap(), changed.data);
}

/// The 21 Dec review's ZN#3: two songs whose saves have the same name went into one folder, the second one's presets
/// over the first one's.
#[test]
fn two_songs_with_the_same_name_never_replace_each_others_presets() {
    let root = folder("same-name");
    let settings = |n: u8| fxp::wrap_chunk(&[n], "Serum", i32::from_be_bytes(*b"XfsX"));
    let bass = |n: u8| PresetBlob { data: settings(n), ..serum("Bass", "") };
    let first = export::export(&[bass(1)], "/Trap/Demo.flp", &root, None).unwrap();
    let second = export::export(&[bass(2)], "/House/Demo.flp", &root, None).unwrap();
    assert_eq!(first.folder, root.join("Demo").join("Presets"));
    assert_eq!(second.folder, root.join("Demo (2)").join("Presets"));
    let read = |folder: &std::path::Path| std::fs::read(folder.join("Serum - Bass.fxp")).unwrap();
    assert_eq!((read(&first.folder), read(&second.folder)), (settings(1), settings(2)));

    // Each one's next export goes over its own, whichever comes first.
    let again = export::export(&[bass(4)], "/House/Demo.flp", &root, None).unwrap();
    assert_eq!(again.folder, second.folder);
    let again = export::export(&[bass(3)], "/Trap/Demo.flp", &root, None).unwrap();
    assert_eq!(again.folder, first.folder);
    assert_eq!((read(&first.folder), read(&second.folder)), (settings(3), settings(4)));

    // A save really called "Demo (2)" doesn't take the second song's folder either.
    let third = export::export(&[bass(5)], "/House/Demo (2).flp", &root, None).unwrap();
    assert_eq!(third.folder, root.join("Demo (2) (2)").join("Presets"));
    assert_eq!(names(&root), ["Demo", "Demo (2)", "Demo (2) (2)"]);
}

/// A folder exported before folders said which song they're from: it's only gone on with while nothing in it would be
/// replaced by other settings.
#[test]
fn a_folder_from_before_the_notes_is_only_taken_when_nothing_is_lost() {
    let root = folder("no-note");
    let old = export::folder_for(&root, "Demo.flp");
    std::fs::create_dir_all(&old).unwrap();
    let lead = serum("Lead", "");
    std::fs::write(old.join("Serum - Lead.fxp"), &lead.data).unwrap();
    // The very same sound: the same folder, now with its note.
    let same = export::export(std::slice::from_ref(&lead), "/a/Demo.flp", &root, None).unwrap();
    assert_eq!(same.folder, old);
    std::fs::remove_file(old.join(export::FROM_FILE)).unwrap();
    // Other settings under the name: they may be another song's, so they stay as they are.
    let other = PresetBlob { data: fxp::wrap_chunk(&[9], "Serum", i32::from_be_bytes(*b"XfsX")), ..serum("Lead", "") };
    let new = export::export(std::slice::from_ref(&other), "/b/Demo.flp", &root, None).unwrap();
    assert_eq!(new.folder, root.join("Demo (2)").join("Presets"));
    assert_eq!(std::fs::read(old.join("Serum - Lead.fxp")).unwrap(), lead.data);
}

/// The 22 Dec review's LISTS#0: exporting a sound that wasn't in such a folder yet took it, and the next export went
/// over the older presets in it.
#[test]
fn a_new_sound_doesnt_take_a_folder_with_older_presets() {
    let root = folder("no-note-part");
    let old = export::folder_for(&root, "Demo.flp");
    std::fs::create_dir_all(&old).unwrap();
    let settings = |n: u8| fxp::wrap_chunk(&[n], "Serum", i32::from_be_bytes(*b"XfsX"));
    let sound = |name: &str, n: u8| PresetBlob { data: settings(n), ..serum(name, "") };
    std::fs::write(old.join("Serum - Lead.fxp"), settings(1)).unwrap();
    let pluck = export::export(&[sound("Pluck", 5)], "/a/Demo.flp", &root, None).unwrap();
    assert_eq!(pluck.folder, root.join("Demo (2)").join("Presets"));
    assert_eq!((pluck.song_folder().as_str(), pluck.beside.as_deref()), ("Demo (2)", Some("Demo")));
    let both = export::export(&[sound("Lead", 2), sound("Pluck", 5)], "/a/Demo.flp", &root, None).unwrap();
    assert_eq!(both.folder, pluck.folder);
    assert_eq!(names(&old), ["Serum - Lead.fxp"]);
    assert_eq!(std::fs::read(old.join("Serum - Lead.fxp")).unwrap(), settings(1));
    assert!(!old.join(export::FROM_FILE).exists(), "and it isn't said to be this save's");

    // One of a save's sounds exported on its own (Send to Bitwig): another of them has other settings there.
    let save = concat!(env!("CARGO_MANIFEST_DIR"), "/../mo-formats/tests/fixtures/recipe/fl/MO Recipe 08 sampler.flp");
    let sounds = mo_presets::library::read_save(save, &mo_presets::Thresholds::default()).unwrap().sounds;
    let keys = mo_presets::list::place_keys(&sounds);
    let none = HashMap::new();
    let export_in = |root: &std::path::Path, only: Option<&[String]>| {
        export::export_from_save(save, Choice::default(), only, &none, root, None).unwrap()
    };
    let now = export_in(&root.join("Now"), None);
    assert_eq!((now.files.len(), now.beside.as_deref()), (2, None));
    let root = root.join("Then");
    let then = export::folder_for(&root, save);
    std::fs::create_dir_all(&then).unwrap();
    std::fs::write(then.join(&now.files[1]), b"last month's").unwrap();
    let one = export_in(&root, Some(&keys[..1]));
    assert_eq!((one.files.as_slice(), one.beside.as_deref()), (&now.files[..1], Some("MO Recipe 08 sampler")));
    let all = export_in(&root, None);
    assert_eq!((all.files.len(), &all.folder), (2, &one.folder));
    assert_eq!(names(&then), [now.files[1].clone()]);
    assert_eq!(std::fs::read(then.join(&now.files[1])).unwrap(), b"last month's");
}

/// The rest of LISTS#0: a song with a folder of its own went back to a lower number that was free.
#[test]
fn a_song_goes_back_to_its_own_folder_whatever_numbers_are_free() {
    let root = folder("own-first");
    let bass = [serum("Bass", "")];
    for (save, folder) in [("/a/Demo.flp", "Demo"), ("/b/Demo.flp", "Demo (2)"), ("/c/Demo.flp", "Demo (3)")] {
        assert_eq!(export::export(&bass, save, &root, None).unwrap().song_folder(), folder);
    }
    std::fs::remove_dir_all(root.join("Demo (2)")).unwrap();
    assert_eq!(export::export(&bass, "/c/Demo.flp", &root, None).unwrap().song_folder(), "Demo (3)");
    // The first folder without its note, as one from before: its own still comes first.
    std::fs::remove_file(root.join("Demo").join("Presets").join(export::FROM_FILE)).unwrap();
    assert_eq!(export::export(&bass, "/c/Demo.flp", &root, None).unwrap().song_folder(), "Demo (3)");
    assert_eq!(names(&root), ["Demo", "Demo (3)"], "nothing is made on the way");
    // Another one takes the number that's free.
    std::fs::write(root.join("Demo").join("Presets").join("Serum - Bass.fxp"), b"older").unwrap();
    assert_eq!(export::export(&bass, "/d/Demo.flp", &root, None).unwrap().song_folder(), "Demo (2)");
}

/// What may be in a folder with no note that this save goes on with: its own presets as they are now, Bitwig presets
/// beside them, and what isn't anyone's preset.
#[test]
fn a_folder_with_no_note_is_this_saves_only_when_all_in_it_is() {
    let lead = serum("Lead", "");
    let pad = serum("Pad", "");
    let goes_to = |name: &str, files: &[(&str, &[u8])]| {
        let root = folder(name);
        let old = export::folder_for(&root, "Demo.flp");
        std::fs::create_dir_all(old.join("Mine")).unwrap();
        for (file, bytes) in files {
            std::fs::write(old.join(file), bytes).unwrap();
        }
        let out = export::export(&[lead.clone(), pad.clone()], "/a/Demo.flp", &root, None).unwrap();
        for (file, bytes) in files {
            assert_eq!(std::fs::read(old.join(file)).unwrap(), *bytes, "{name}: {file}");
        }
        out.song_folder()
    };
    let own: [(&str, &[u8]); 4] = [
        ("Serum - Lead.fxp", &lead.data),
        ("serum - lead.bwpreset", b"made from it"),
        (".DS_Store", b"how it showed"),
        ("Serum - Pad.fxp.mo-part-1-2", b"half"),
    ];
    assert_eq!(goes_to("own-only", &own), "Demo");
    assert_eq!(goes_to("own-empty", &[]), "Demo");
    // A Bitwig preset whose sound isn't beside it, a sound this save doesn't have, and the same size with other
    // settings: any of them may be another song's.
    let mut other = lead.data.clone();
    *other.last_mut().unwrap() ^= 1;
    assert_eq!(goes_to("own-bitwig", &[("Serum - Lead.bwpreset", b"of what?")]), "Demo (2)");
    assert_eq!(goes_to("own-more", &[own[0], ("Serum - Keys.fxp", b"x")]), "Demo (2)");
    assert_eq!(goes_to("own-changed", &[("Serum - Lead.fxp", &other)]), "Demo (2)");
}

#[test]
fn a_preset_that_doesnt_read_back_isnt_put_in_place() {
    let root = folder("broken");
    let broken = PresetBlob::new("Odd", "Serum", ".fxp", b"not a preset".to_vec());
    assert!(export::export(&[broken], "Song.flp", &root, None).is_err());
    let empty = export::folder_for(&root, "Song.flp");
    assert!(names(&empty).is_empty(), "nothing left, not even the part-written file");
    assert!(!empty.join(export::FROM_FILE).exists(), "nor the note: nothing here is the song's");
    // FL's own plugins' raw states have no layout to check: written as they are.
    let raw = PresetBlob::new("Fruity Limiter", "Fruity Limiter", ".flstate", vec![9, 9]);
    assert_eq!(export::export(&[raw], "Song.flp", &root, None).unwrap().files, ["Fruity Limiter.flstate"]);

    // One that doesn't read back doesn't stop the others, and is told; the last good export of it stays.
    let good = serum("Wobble", "");
    let folder = export::export(std::slice::from_ref(&good), "Song.flp", &root, None).unwrap().folder;
    let bad = PresetBlob::new("Wobble", "Serum", ".fxp", b"not a preset".to_vec());
    let lead = serum("Lead", "");
    let both = export::export(&[bad, lead], "Song.flp", &root, None).unwrap();
    assert_eq!(both.files, ["Serum - Lead.fxp"]);
    assert_eq!(both.failed.len(), 1);
    assert!(both.failed[0].starts_with("Serum - Wobble.fxp: "), "{:?}", both.failed);
    assert_eq!(std::fs::read(folder.join("Serum - Wobble.fxp")).unwrap(), good.data);
}

#[test]
fn settings_let_go_after_listing_are_never_written_as_an_empty_file() {
    let root = folder("forgotten");
    let good = serum("Wobble", "");
    let folder = export::export(std::slice::from_ref(&good), "Song.flp", &root, None).unwrap().folder;
    let forgotten = PresetBlob { data: Vec::new(), ..good.clone() };
    assert!(export::export(&[forgotten], "Song.flp", &root, None).is_err());
    assert_eq!(std::fs::read(folder.join("Serum - Wobble.fxp")).unwrap(), good.data);
    let raw = PresetBlob::new("Fruity Limiter", "Fruity Limiter", ".flstate", Vec::new());
    assert!(export::export(&[raw], "Song.flp", &root, None).is_err());
    assert_eq!(names(&folder), ["Serum - Wobble.fxp"]);
}

#[test]
fn a_save_that_cant_be_read_exports_nothing() {
    let root = folder("save");
    let save = root.join("Damaged.flp");
    std::fs::write(&save, b"FLhd not really").unwrap();
    assert!(
        export::export_from_save(
            save.to_str().unwrap(),
            Choice::default(),
            None,
            &HashMap::new(),
            &root.join("out"),
            None
        )
        .is_err()
    );
    assert!(!root.join("out").exists());
}

#[test]
fn half_written_files_a_crash_left_are_cleared() {
    let root = folder("left-behind");
    // The song's own folder, from an export before.
    let presets = export::export(&[serum("Lead", "")], "Song.flp", &root, None).unwrap().folder;
    std::fs::create_dir_all(presets.join("Kept.fxp.mo-part-1-1")).unwrap();
    let old = presets.join("Serum - Lead.fxp.mo-part-99-3");
    let fresh = presets.join("Serum - Pad.fxp.mo-part-98-0");
    let yours = presets.join("Lead.part-1-2");
    for f in [&old, &fresh, &yours] {
        std::fs::write(f, b"x").unwrap();
    }
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for f in [&old, &yours] {
        std::fs::File::options().write(true).open(f).unwrap().set_modified(hour_ago).unwrap();
    }
    // A folder and a link named like half-written files, as old: never removed, nor what the link points at.
    #[cfg(unix)]
    let outside = {
        std::fs::File::open(presets.join("Kept.fxp.mo-part-1-1")).unwrap().set_modified(hour_ago).unwrap();
        let outside = root.join("Outside.fxp");
        std::fs::write(&outside, b"yours").unwrap();
        std::os::unix::fs::symlink(&outside, presets.join("x.fxp.mo-part-1-2")).unwrap();
        // The link's own time, not its target's (GNU's and BSD's touch both take -h -t).
        let touched = std::process::Command::new("touch")
            .args(["-h", "-t", "202001010000"])
            .arg(presets.join("x.fxp.mo-part-1-2"))
            .status()
            .unwrap();
        assert!(touched.success());
        outside
    };
    export::export(&[serum("Lead", "")], "Song.flp", &root, None).unwrap();
    // Only the old one of the export's own shape goes; one still being written, other files and folders stay.
    #[allow(unused_mut)]
    let mut kept = vec!["Kept.fxp.mo-part-1-1", "Lead.part-1-2", "Serum - Lead.fxp", "Serum - Pad.fxp.mo-part-98-0"];
    #[cfg(unix)]
    {
        kept.push("x.fxp.mo-part-1-2");
        assert_eq!(std::fs::read(&outside).unwrap(), b"yours");
    }
    assert_eq!(names(&presets), kept);
}

#[test]
fn a_leftover_with_the_same_name_is_passed_over_not_touched() {
    let root = folder("taken");
    let path = root.join("Serum - Lead.fxp");
    // The names this run could take first are already there.
    let mut taken = Vec::new();
    for n in 0..5 {
        let p = PathBuf::from(format!("{}.mo-part-{}-{n}", path.display(), std::process::id()));
        std::fs::write(&p, b"someone else's").unwrap();
        taken.push(p);
    }
    let data = fxp::wrap_chunk(&[1], "Lead", 1);
    export::write_checked(&path, &data).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), data);
    for p in taken {
        assert_eq!(std::fs::read(p).unwrap(), b"someone else's");
    }
}

#[test]
fn an_auditions_bitwig_preset_writes_only_its_own_file() {
    // The 10 Nov review's D-4: nothing but the file asked for is ever written, also when it can't be made.
    let root = folder("audition");
    let to = root.join("MO Play 1-1.bwpreset");
    let templates = mo_presets::bitwig::Templates::default();
    let damaged = root.join("Damaged.flp");
    std::fs::write(&damaged, b"FLhd not really").unwrap();
    let unknown = PluginKind::Unknown;
    assert!(export::bitwig_preset_from_save(damaged.to_str().unwrap(), "x", unknown, &templates, &to).is_err());
    let save = concat!(env!("CARGO_MANIFEST_DIR"), "/../mo-formats/tests/fixtures/recipe/fl/MO Recipe 08 sampler.flp");
    let gone = export::bitwig_preset_from_save(save, "no such sound", unknown, &templates, &to).unwrap_err();
    assert!(gone.to_string().contains("isn't in the save"), "{gone}");
    assert_eq!(names(&root), ["Damaged.flp"]);
}

#[test]
fn what_the_page_says_a_sound_is_goes_with_its_export() {
    // The page puts in what the library knows of a sound's plugin (the installed plugin's own word) where its save
    // doesn't say, so a Bitwig preset made of it is a synth's or an effect's as the page lists it. Here the page's
    // word is put over the save's, to see that it's the one used: FL Keys taken for an effect.
    let root = folder("kinds");
    let save = concat!(env!("CARGO_MANIFEST_DIR"), "/../mo-formats/tests/fixtures/recipe/fl/MO Recipe 08 sampler.flp");
    let sounds = mo_presets::library::read_save(save, &mo_presets::Thresholds::default()).unwrap().sounds;
    let keys = mo_presets::list::place_keys(&sounds);
    let kinds: Vec<(&str, PluginKind)> = sounds.iter().map(|s| (s.blob.plugin.as_str(), s.blob.kind)).collect();
    assert_eq!(kinds, [("FL Keys", PluginKind::Instrument), ("Fruity Reeverb 2", PluginKind::Effect)]);
    let effects = Choice { kind: Type::Effects, ..Choice::default() };
    let saved = export::export_from_save(save, effects, None, &HashMap::new(), &root, None).unwrap().files;
    assert_eq!(saved.len(), 1, "{saved:?}");
    let page = HashMap::from([(keys[0].clone(), PluginKind::Effect)]);
    let as_page = export::export_from_save(save, effects, None, &page, &root, None).unwrap().files;
    assert_eq!(as_page.len(), 2, "{as_page:?}");
    assert!(as_page.contains(&saved[0]));
}
