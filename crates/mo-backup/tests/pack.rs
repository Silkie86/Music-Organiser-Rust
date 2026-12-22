//! One zip per song, on folders made in the test build's own fixtures folder under fixed names, never a random temp
//! one and never a real folder.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use mo_backup::copy::{OLDER_VERSIONS, Options};
use mo_backup::pack::{Damaged, Packed, Packer, Plain, SONGS, lists, owners, pack_names, settle_names};
use mo_backup::room::Room;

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
    set_time(path, secs_ago);
}

fn set_time(path: &Path, secs_ago: u64) {
    let when = SystemTime::now() - Duration::from_secs(secs_ago);
    fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

fn names_in(zip: &Path) -> Vec<String> {
    let zip = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    let mut names: Vec<String> = zip.file_names().map(|n| String::from(n.expect("a name"))).collect();
    names.sort();
    names
}

fn read_in(zip: &Path, inside: &str) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    let mut bytes = Vec::new();
    zip.by_name(inside).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

fn list_in(zip: &Path) -> String {
    String::from_utf8(read_in(zip, "pack.txt")).unwrap()
}

#[test]
fn a_song_packs_once_and_again_only_when_it_changes() {
    let root = fixtures("backup-pack");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let save = music.join("Song/Song.flp");
    let kick = music.join("Samples/Kick.wav");
    let other_kick = music.join("Other/Kick.wav");
    write(&save, &[7u8; 5000], 100);
    write(&kick, &[1u8; 3000], 100);
    write(&other_kick, &[2u8; 3000], 100);
    let files = vec![save.clone(), kick.clone(), other_kick.clone()];
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();

    let name = &pack_names(&[("Song", 1)], &HashMap::new())[0];
    assert!(matches!(packer.pack_song(&files, name, 1, &stop).unwrap(), Packed::Written { .. }));
    // Read back from the drive itself (the whole-app review of 19 Nov, SB-2): Windows, Linux and a Mac all can.
    assert_eq!(packer.checked_from_memory(), !cfg!(any(windows, target_os = "linux", target_vendor = "apple")));
    let zip_path = backup.join(SONGS).join(name);
    let names = names_in(&zip_path);
    assert_eq!(names.len(), 4, "three files and the list");
    // Two samples with the same name keep their own paths.
    assert!(names.iter().any(|n| n.ends_with("Samples/Kick.wav")));
    assert!(names.iter().any(|n| n.ends_with("Other/Kick.wav")));
    let save_name = names.iter().find(|n| n.ends_with("Song.flp")).unwrap().clone();
    let mut zip = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
    let mut entry = zip.by_name(&save_name).unwrap();
    // Each file keeps its date (a zip without one says 1980).
    assert!(entry.last_modified().unwrap().year() >= 2026);
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, vec![7u8; 5000]);
    drop(entry);
    drop(zip);

    assert_eq!(packer.pack_song(&files, name, 1, &stop).unwrap(), Packed::UpToDate { kept: 0 });
    // Only the time moved (the clocks changed on a FAT drive): the bytes are compared, and the zip is made again from
    // its own bytes so its list carries the new time (the next run doesn't read every file again).
    let kick_name = names.iter().find(|n| n.ends_with("Samples/Kick.wav")).unwrap().clone();
    let kick_zip_time = || {
        let mut zip = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
        zip.by_name(&kick_name).unwrap().last_modified().unwrap()
    };
    let time_before = kick_zip_time();
    set_time(&kick, 3700);
    assert_eq!(packer.pack_song(&files, name, 1, &stop).unwrap(), Packed::UpToDate { kept: 0 });
    // The file's own time in the zip moved too, so the zip agrees with its list.
    assert_ne!(kick_zip_time(), time_before);
    let kick_time = fs::metadata(&kick).unwrap().modified().unwrap().duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let list = list_in(&zip_path);
    assert!(list.contains(&format!("3000\t{}\t", kick_time.as_nanos())), "{list}");
    assert_eq!(read_in(&zip_path, &save_name), vec![7u8; 5000]);
    assert_eq!(fs::read_dir(backup.join(SONGS)).unwrap().count(), 1);
    assert_eq!(packer.pack_song(&files, name, 1, &stop).unwrap(), Packed::UpToDate { kept: 0 });
    assert_eq!(list_in(&zip_path), list);
    write(&save, &[8u8; 5000], 10);
    assert!(matches!(packer.pack_song(&files, name, 1, &stop).unwrap(), Packed::Written { .. }));
    // No half-made zip is left.
    assert_eq!(fs::read_dir(backup.join(SONGS)).unwrap().count(), 1);
}

#[test]
fn a_missing_file_leaves_the_old_zip_as_it_was_and_names_the_file() {
    let root = fixtures("backup-pack-missing");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let save = root.join("music/Song.flp");
    write(&save, b"song", 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    let name = "Song.zip";
    packer.pack_song(std::slice::from_ref(&save), name, 1, &stop).unwrap();
    let before = fs::read(backup.join(SONGS).join(name)).unwrap();
    let err = packer.pack_song(&[save.clone(), root.join("music/gone.wav")], name, 1, &stop).unwrap_err();
    assert!(err.to_string().contains("gone.wav"), "{err}");
    // An empty list doesn't empty the zip either.
    assert!(packer.pack_song(&[], name, 1, &stop).is_err());
    assert_eq!(fs::read(backup.join(SONGS).join(name)).unwrap(), before);
    assert_eq!(fs::read_dir(backup.join(SONGS)).unwrap().count(), 1);
}

#[test]
fn a_zip_of_another_song_is_never_written_over() {
    let root = fixtures("backup-pack-other");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let a = root.join("music/A.flp");
    let b = root.join("music/B.flp");
    write(&a, b"a", 100);
    write(&b, b"b", 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    packer.pack_song(std::slice::from_ref(&a), "Beat.zip", 1, &stop).unwrap();
    let err = packer.pack_song(std::slice::from_ref(&b), "Beat.zip", 2, &stop).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(names_in(&backup.join(SONGS).join("Beat.zip")).iter().any(|n| n.ends_with("A.flp")));
    // Names that would lead outside the Songs folder are refused.
    for bad in ["../x.zip", "C:x.zip", "a/b.zip", "song.txt"] {
        assert!(packer.pack_song(std::slice::from_ref(&a), bad, 1, &stop).is_err(), "{bad}");
    }
}

#[test]
fn zip_names_are_safe_and_never_shared() {
    let songs = [("Beat?", 5), ("Beat*", 3), ("beat_", 9), ("con", 1), ("", 2), (&"x".repeat(300), 4)];
    let names = pack_names(&songs, &HashMap::new());
    assert_eq!(names[1], "Beat_.zip", "the older song keeps the plain name");
    assert_eq!(names[0], "Beat_ (2).zip");
    assert_eq!(names[2], "beat_ (3).zip");
    assert_eq!(names[3], "_con.zip");
    assert_eq!(names[4], "untitled.zip");
    assert!(names[5].len() < 200);
}

fn bytes_in(zip: &Path, ends: &str) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    let name =
        zip.file_names().map(|n| String::from(n.expect("a name"))).find(|n| n.ends_with(ends)).expect("in the zip");
    let mut bytes = Vec::new();
    zip.by_name(&name).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn a_file_gone_from_your_folders_stays_in_the_songs_zip() {
    let root = fixtures("backup-pack-gone");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let save = root.join("music/Song/Song.flp");
    let kick = root.join("music/Samples/Kick.wav");
    let snare = root.join("music/Samples/Snare.wav");
    write(&save, &[7u8; 500], 100);
    write(&kick, &[1u8; 3000], 100);
    write(&snare, &[2u8; 3000], 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    let zip = backup.join(SONGS).join("Song.zip");
    let packed = packer.pack_song(&[save.clone(), kick.clone(), snare.clone()], "Song.zip", 1, &stop).unwrap();
    assert!(matches!(packed, Packed::Written { kept: 0, .. }), "{packed:?}");

    // The snare is deleted: the song no longer lists it, and its zip is up to date with the snare still in it.
    fs::remove_file(&snare).unwrap();
    let now = [save.clone(), kick.clone()];
    assert_eq!(packer.pack_song(&now, "Song.zip", 1, &stop).unwrap(), Packed::UpToDate { kept: 1 });
    // The song changes: packed again, and the snare goes along, its bytes as they were.
    write(&save, &[8u8; 500], 10);
    let packed = packer.pack_song(&now, "Song.zip", 1, &stop).unwrap();
    assert!(matches!(&packed, Packed::Written { kept: 1, damaged, .. } if damaged.is_empty()), "{packed:?}");
    assert_eq!(bytes_in(&zip, "Samples/Snare.wav"), vec![2u8; 3000]);
    assert_eq!(bytes_in(&zip, "Song/Song.flp"), vec![8u8; 500]);

    // The kick is no longer the song's, but it's still in your folders: it goes from the zip (you still have it).
    write(&save, &[9u8; 500], 5);
    let packed = packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    assert!(matches!(packed, Packed::Written { kept: 1, .. }), "{packed:?}");
    let names = names_in(&zip);
    assert_eq!(names.len(), 3, "the save, the kept snare and the list: {names:?}");
    assert!(names.iter().any(|n| n.ends_with("Samples/Snare.wav")));
    assert!(!names.iter().any(|n| n.ends_with("Samples/Kick.wav")));

    // Every song zip's list, as the warning about gone files reads them.
    let found = lists(&backup, &stop).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].zip, zip);
    let mut inside: Vec<(u64, &str)> = found[0].files.iter().map(|(size, _, at)| (*size, at.as_str())).collect();
    inside.sort();
    assert_eq!(inside.len(), 2);
    assert!(inside[0].0 == 500 && inside[0].1.ends_with("Song/Song.flp"), "{inside:?}");
    assert!(inside[1].0 == 3000 && inside[1].1.ends_with("Samples/Snare.wav"), "{inside:?}");
}

/// A zip's bytes for one entry as they're stored (a sound is stored as it is, so these are its own bytes).
fn stored_in(zip: &Path, ends: &str) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    let names: Vec<String> = zip.file_names().map(|n| String::from(n.expect("a name"))).collect();
    let index = zip.index_for_name(names.iter().find(|n| n.ends_with(ends)).expect("in the zip")).unwrap();
    let mut bytes = Vec::new();
    zip.by_index_raw(index).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn a_kept_file_damaged_in_the_zip_before_is_kept_as_it_was_and_named() {
    let root = fixtures("backup-pack-damaged");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let save = root.join("music/Song/Song.flp");
    let snare = root.join("music/Samples/Snare.wav");
    write(&save, &[7u8; 500], 100);
    write(&snare, &[2u8; 3000], 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    let zip = backup.join(SONGS).join("Song.zip");
    packer.pack_song(&[save.clone(), snare.clone()], "Song.zip", 1, &stop).unwrap();
    fs::remove_file(&snare).unwrap();
    // A sound is stored as it is: one byte of it changed in the zip is damage its check number finds.
    let mut bytes = fs::read(&zip).unwrap();
    let at = bytes.windows(3000).position(|w| w.iter().all(|&b| b == 2)).expect("the snare's bytes");
    bytes[at + 1500] = 3;
    fs::write(&zip, &bytes).unwrap();
    let damaged_snare = stored_in(&zip, "Samples/Snare.wav");

    write(&save, &[8u8; 500], 10);
    let packed = packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    let Packed::Written { kept, damaged, .. } = packed else { panic!("packed again: {packed:?}") };
    assert_eq!(kept, 1);
    assert_eq!(damaged.len(), 1);
    assert!(damaged[0].kept && damaged[0].inside.ends_with("Samples/Snare.wav"), "{damaged:?}");
    // Its bytes are just as they were (nothing more lost), and the rest of the zip is whole.
    assert_eq!(stored_in(&zip, "Samples/Snare.wav"), damaged_snare);
    assert_eq!(names_in(&zip).len(), 3);
    assert_eq!(bytes_in(&zip, "Song/Song.flp"), vec![8u8; 500]);
    // And up to date the next time.
    assert_eq!(
        packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap(),
        Packed::UpToDate { kept: 1 }
    );
}

#[test]
fn a_kept_file_its_zip_doesnt_have_is_named_and_left_off_the_list() {
    let root = fixtures("backup-pack-not-in-zip");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let save = root.join("music/Song/Song.flp");
    let snare = root.join("music/Samples/Snare.wav");
    write(&save, &[7u8; 500], 100);
    write(&snare, &[2u8; 3000], 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    let zip_path = backup.join(SONGS).join("Song.zip");
    packer.pack_song(&[save.clone(), snare.clone()], "Song.zip", 1, &stop).unwrap();
    fs::remove_file(&snare).unwrap();
    // The zip loses the snare, while its list still names it.
    let mut old = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
    let mut out = zip::ZipWriter::new(fs::File::create(root.join("cut.zip")).unwrap());
    for i in 0..old.len() {
        let entry = old.by_index_raw(i).unwrap();
        if !entry.name().is_ok_and(|n| n.ends_with("Snare.wav")) {
            out.raw_copy_file(entry).unwrap();
        }
    }
    out.finish().unwrap();
    drop(old);
    fs::rename(root.join("cut.zip"), &zip_path).unwrap();

    write(&save, &[8u8; 500], 10);
    let packed = packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    let Packed::Written { kept, damaged, .. } = packed else { panic!("packed again: {packed:?}") };
    assert_eq!(kept, 0);
    assert!(matches!(damaged.as_slice(), [Damaged { kept: false, inside }] if inside.ends_with("Snare.wav")));
    let found = lists(&backup, &stop).unwrap();
    assert_eq!(found[0].files.len(), 1, "only the save is listed now");
}

#[test]
fn a_zip_whose_list_cant_be_read_is_never_packed_over() {
    let root = fixtures("backup-pack-unreadable");
    let backup = root.join("backup");
    let songs = backup.join(SONGS);
    fs::create_dir_all(&songs).unwrap();
    let save = root.join("music/Song.flp");
    write(&save, b"song", 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    // Not a whole zip (damaged, cut short), and a zip that isn't one of the app's (no list in it).
    fs::write(songs.join("Broken.zip"), b"PK\x03\x04 not much of a zip").unwrap();
    let mut theirs = zip::ZipWriter::new(fs::File::create(songs.join("Theirs.zip")).unwrap());
    theirs.start_file("notes.txt", zip::write::SimpleFileOptions::default()).unwrap();
    theirs.write_all(b"mine").unwrap();
    theirs.finish().unwrap();
    for name in ["Broken.zip", "Theirs.zip"] {
        let before = fs::read(songs.join(name)).unwrap();
        let err = packer.pack_song(std::slice::from_ref(&save), name, 1, &stop).unwrap_err();
        assert!(err.to_string().contains("left as it is"), "{err}");
        assert_eq!(fs::read(songs.join(name)).unwrap(), before, "{name} is as it was");
    }
    // Neither is listed for the warning; both keep their names from songs.
    let found = lists(&backup, &stop).unwrap();
    assert!(found.iter().all(|l| l.song.is_none() && l.files.is_empty()));
    let names = pack_names(&[("Broken", 1), ("Theirs", 2)], &owners(&found));
    assert_eq!(names, ["Broken (2).zip", "Theirs (2).zip"]);
}

#[test]
fn a_deleted_songs_zip_keeps_its_name_to_itself() {
    let root = fixtures("backup-pack-deleted-song");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let a = root.join("music/A/Beat.flp");
    let b = root.join("music/B/Beat.flp");
    write(&a, b"a", 100);
    write(&b, b"b", 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    let names = pack_names(&[("Beat", 1), ("Beat", 2)], &owners(&lists(&backup, &stop).unwrap()));
    assert_eq!(names, ["Beat.zip", "Beat (2).zip"]);
    packer.pack_song(std::slice::from_ref(&a), &names[0], 1, &stop).unwrap();
    packer.pack_song(std::slice::from_ref(&b), &names[1], 2, &stop).unwrap();

    // The first song's folder is deleted: its zip stays, and the other song keeps its own zip's name.
    fs::remove_dir_all(root.join("music/A")).unwrap();
    let names = pack_names(&[("Beat", 2)], &owners(&lists(&backup, &stop).unwrap()));
    assert_eq!(names, ["Beat (2).zip"]);
    assert_eq!(packer.pack_song(std::slice::from_ref(&b), &names[0], 2, &stop).unwrap(), Packed::UpToDate { kept: 0 });
    // A new song of that title gets a name of its own too.
    let names = pack_names(&[("Beat", 2), ("Beat", 3)], &owners(&lists(&backup, &stop).unwrap()));
    assert_eq!(names, ["Beat (2).zip", "Beat (3).zip"]);
}

#[test]
fn a_kept_file_in_the_large_zip_form_copies_over_whole() {
    // A file of 4 GB or so is written in a zip's large-file form; one that small is written so here, to try it.
    let root = fixtures("backup-pack-large-form");
    let backup = root.join("backup");
    let songs = backup.join(SONGS);
    fs::create_dir_all(&songs).unwrap();
    let save = root.join("music/Song/Song.flp");
    let stem = root.join("music/Stems/Take.wav");
    write(&save, &[7u8; 500], 100);
    write(&stem, &[5u8; 4000], 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    packer.pack_song(&[save.clone(), stem.clone()], "Song.zip", 1, &stop).unwrap();
    // The same zip again, its stem in the large form.
    let zip_path = songs.join("Song.zip");
    let mut old = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
    let mut out = zip::ZipWriter::new(fs::File::create(root.join("large.zip")).unwrap());
    for i in 0..old.len() {
        let mut entry = old.by_index(i).unwrap();
        let name = entry.name().unwrap().to_string();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(entry.compression())
            .large_file(name.ends_with("Take.wav"));
        out.start_file(name, options).unwrap();
        out.write_all(&bytes).unwrap();
    }
    out.finish().unwrap();
    drop(old);
    fs::rename(root.join("large.zip"), &zip_path).unwrap();

    fs::remove_file(&stem).unwrap();
    write(&save, &[8u8; 500], 10);
    let packed = packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    assert!(matches!(&packed, Packed::Written { kept: 1, damaged, .. } if damaged.is_empty()), "{packed:?}");
    assert_eq!(bytes_in(&zip_path, "Stems/Take.wav"), vec![5u8; 4000]);
    assert_eq!(bytes_in(&zip_path, "Song/Song.flp"), vec![8u8; 500]);
    // And once more, from a zip that was itself made by a copy.
    write(&save, &[9u8; 500], 5);
    let packed = packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    assert!(matches!(&packed, Packed::Written { kept: 1, damaged, .. } if damaged.is_empty()), "{packed:?}");
    assert_eq!(bytes_in(&zip_path, "Stems/Take.wav"), vec![5u8; 4000]);
}

#[test]
fn a_big_save_shrinks_in_the_zip_and_a_big_sound_is_stored() {
    let root = fixtures("backup-pack-big-save");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    // Over 16 MB, which would count as a sound by its size alone: a Bitwig save is mostly an uncompressed document.
    let save = music.join("Song/Song 24.bwproject");
    let sound = music.join("Song/bounce/Mix.wav");
    let big: Vec<u8> = (0..(17usize << 20)).map(|i| (i / 64 % 7) as u8).collect();
    write(&save, &big, 100);
    write(&sound, &big, 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    let name = &pack_names(&[("Song", 1)], &HashMap::new())[0];
    assert!(matches!(packer.pack_song(&[save, sound], name, 1, &stop).unwrap(), Packed::Written { .. }));
    let zip_path = backup.join(SONGS).join(name);
    let mut zip = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
    let save_name = names_in(&zip_path).into_iter().find(|n| n.ends_with("Song 24.bwproject")).unwrap();
    let sound_name = names_in(&zip_path).into_iter().find(|n| n.ends_with("Mix.wav")).unwrap();
    assert_eq!(zip.by_name(&save_name).unwrap().compression(), zip::CompressionMethod::Deflated);
    assert!(zip.by_name(&save_name).unwrap().compressed_size() < (1 << 20));
    assert_eq!(zip.by_name(&sound_name).unwrap().compression(), zip::CompressionMethod::Stored);
    assert_eq!(read_in(&zip_path, &save_name), big);
}

#[test]
fn a_zip_keeps_what_it_holds_from_a_folder_turned_off() {
    use mo_backup::folders::{Folder, Mode};
    use mo_backup::plan::Listed;
    let root = fixtures("backup-pack-off");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let new = music.join("Projects/Track_3.flp");
    let old = music.join("Old/Track_1.flp");
    write(&new, &[1u8; 900], 100);
    write(&old, &[2u8; 800], 100);
    let stop = AtomicBool::new(false);
    let name = &pack_names(&[("Track", 1)], &HashMap::new())[0];
    let packer = Packer::new(&backup).unwrap();
    assert!(matches!(packer.pack_song(&[new.clone(), old.clone()], name, 1, &stop).unwrap(), Packed::Written { .. }));
    // Old is turned off: only the new save is packed now, and the old one stays in the zip though it's still there.
    let listed = Listed::new(&[Folder { path: music.join("Old"), mode: Mode::Off }]);
    let packer = Packer::new(&backup).unwrap().keeping_off(listed);
    let packed = packer.pack_song(&[new], name, 1, &stop).unwrap();
    assert!(matches!(packed, Packed::UpToDate { kept: 1 }), "{packed:?}");
    assert!(names_in(&backup.join(SONGS).join(name)).iter().any(|n| n.ends_with("Old/Track_1.flp")));
}

#[test]
fn a_sound_a_zip_held_stays_until_its_plain_copy_is_on_the_backup() {
    let root = fixtures("backup-pack-sounds-plain");
    let music = root.join("music");
    let backup = root.join("backup");
    fs::create_dir_all(&backup).unwrap();
    let save = music.join("Song/Song.flp");
    let kick = music.join("Song/samples/Kick.wav");
    write(&save, &[7u8; 5000], 100);
    write(&kick, &[1u8; 3000], 100);
    let stop = AtomicBool::new(false);
    let name = &pack_names(&[("Song", 1)], &HashMap::new())[0];
    let zip = backup.join(SONGS).join(name);
    // Packed the old way, with its sample.
    Packer::new(&backup).unwrap().pack_song(&[save.clone(), kick.clone()], name, 1, &stop).unwrap();
    // Now sounds go plain: the zip lists only the save. The sample's plain copy failed: it stays in the zip.
    let none = Packer::new(&backup).unwrap().keeping_until_placed(|_| Plain::No);
    none.pack_song(std::slice::from_ref(&save), name, 1, &stop).unwrap();
    assert!(names_in(&zip).iter().any(|n| n.ends_with("Kick.wav")));
    // Once it's safely on the backup as a plain file, it goes from the zip.
    let packer = Packer::new(&backup).unwrap().keeping_until_placed(|_| Plain::Placed);
    packer.pack_song(std::slice::from_ref(&save), name, 1, &stop).unwrap();
    assert!(!names_in(&zip).iter().any(|n| n.ends_with("Kick.wav")));
}

/// Bytes that don't shrink in a zip.
fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 8) as u8
        })
        .collect()
}

/// The place of a file under its drive on the backup, as Older versions keeps it.
fn older(backup: &Path, stamp: &str, path: &Path) -> PathBuf {
    let place = mo_backup::plan::place_on_backup(backup, path).unwrap();
    backup.join(OLDER_VERSIONS).join(stamp).join(place.strip_prefix(backup).unwrap())
}

/// BK-6: with a zip per song, a save you saved over goes to Older versions, as with plain folders.
#[test]
fn a_save_saved_over_goes_from_its_zip_to_older_versions() {
    let root = fixtures("backup-pack-older");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let (save, notes) = (music.join("Song/Song.flp"), music.join("Song/Notes.txt"));
    write(&save, b"FLhd the good one", 1000);
    write(&notes, b"notes", 1000);
    let before = fs::metadata(&save).unwrap().modified().unwrap();
    let list = [save.clone(), notes.clone()];
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap().keeping_older(Options::new("2026-12-22 10.00"));
    let first = packer.pack_telling(&list, "Song.zip", 1, &|_, _| {}, &stop).unwrap();
    assert_eq!(first.older, 0);
    write(&save, b"FLhd saved over it", 500);
    let mut told = Vec::new();
    let tell = std::cell::RefCell::new(&mut told);
    let again =
        packer.pack_telling(&list, "Song.zip", 1, &|done, of| tell.borrow_mut().push((done, of)), &stop).unwrap();
    assert_eq!((again.older, again.waiting), (1, 0));
    assert!(told.is_sorted() && told.last().is_some_and(|(done, of)| done == of && *of == 46), "{told:?}");
    let kept = older(&backup, "2026-12-22 10.00", &save);
    assert_eq!(fs::read(&kept).unwrap(), b"FLhd the good one");
    let time = fs::metadata(&kept).unwrap().modified().unwrap();
    assert!(time.duration_since(before).unwrap_or_else(|e| e.duration()) < Duration::from_millis(1));
    // Only the save: what didn't change isn't kept twice, and neither is one whose time alone moved.
    assert!(!older(&backup, "2026-12-22 10.00", &notes).exists());
    set_time(&save, 100);
    let third = Packer::new(&backup).unwrap().keeping_older(Options::new("2026-12-22 11.00"));
    assert_eq!(third.pack_telling(&list, "Song.zip", 1, &|_, _| {}, &stop).unwrap().older, 0);
    assert!(!backup.join(OLDER_VERSIONS).join("2026-12-22 11.00").exists());
}

/// Big ones by the plain folders' rule: not kept, unless what replaces it is far smaller or looks spoilt (ZA#3).
#[test]
fn a_big_save_in_a_zip_is_kept_only_when_what_replaces_it_looks_wrong() {
    let root = fixtures("backup-pack-older-big");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let save = music.join("Song/Song.bwproject");
    let project = |fill: u8| {
        let mut bytes = b"BtWg0003".to_vec();
        bytes.resize(9000, fill);
        bytes
    };
    let stop = AtomicBool::new(false);
    let pack = |stamp: &str| {
        let options = Options { keep_older_below: 1000, ..Options::new(stamp) };
        let packer = Packer::new(&backup).unwrap().keeping_older(options);
        packer.pack_telling(std::slice::from_ref(&save), "Song.zip", 1, &|_, _| {}, &stop).unwrap()
    };
    write(&save, &project(1), 1000);
    pack("2026-12-22 10.00");
    write(&save, &project(2), 900);
    assert_eq!(pack("2026-12-22 11.00").older, 0);
    write(&save, &[0u8; 9000], 800);
    let spoilt = pack("2026-12-22 12.00");
    assert_eq!((spoilt.older, spoilt.doubtful), (1, vec![save.clone()]));
    assert_eq!(fs::read(older(&backup, "2026-12-22 12.00", &save)).unwrap(), project(2));
    write(&save, &project(3), 700);
    pack("2026-12-22 13.00");
    write(&save, b"BtWg", 600);
    let short = pack("2026-12-22 14.00");
    assert_eq!(short.older, 1);
    assert_eq!(fs::read(older(&backup, "2026-12-22 14.00", &save)).unwrap(), project(3));
}

/// A save the level leaves out now just goes from the zip while you have it as it was (big ones, one for each backup
/// made in the middle of a day, filled the drive). One you saved over since goes to Older versions, by the rule every
/// save goes there by.
#[test]
fn a_save_the_zip_no_longer_lists_is_kept_when_you_dont_have_it_any_more() {
    let root = fixtures("backup-pack-dropped");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let (new, old) = (music.join("Song/Song_2.flp"), music.join("Song/Song_1.flp"));
    write(&new, b"FLhd two", 100);
    write(&old, b"FLhd one", 200);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap().keeping_older(Options::new("2026-12-22 10.00"));
    packer.pack_song(&[new.clone(), old.clone()], "Song.zip", 1, &stop).unwrap();
    let again = packer.pack_telling(std::slice::from_ref(&new), "Song.zip", 1, &|_, _| {}, &stop).unwrap();
    assert_eq!(again.older, 0);
    assert_eq!(names_in(&backup.join("Songs/Song.zip")).len(), 2, "the save and the list");
    assert!(!backup.join(OLDER_VERSIONS).exists());
    // Saved over since: small, it's kept; big, only when what's there now looks wrong.
    let options = |small| Options { keep_older_below: small, ..Options::new("2026-12-22 10.30") };
    for (small, now, kept) in [(5000, &b"FLhd 1b"[..], 1), (5, b"FLhd 1b", 0), (5, b"zeros??", 1), (5, b"FL", 1)] {
        write(&old, b"FLhd one", 200);
        packer.pack_song(&[new.clone(), old.clone()], "Song.zip", 1, &stop).unwrap();
        write(&old, now, 150);
        let packer = Packer::new(&backup).unwrap().keeping_older(options(small));
        let done = packer.pack_telling(std::slice::from_ref(&new), "Song.zip", 1, &|_, _| {}, &stop).unwrap();
        assert_eq!(done.older, kept, "{small} {}", String::from_utf8_lossy(now));
        let there = older(&backup, "2026-12-22 10.30", &old);
        if kept == 1 {
            assert_eq!(fs::read(&there).unwrap(), b"FLhd one");
            fs::remove_dir_all(backup.join(OLDER_VERSIONS)).unwrap();
        }
    }
    write(&old, b"FLhd one", 200);
    // One that goes as a plain file now stays in the zip until it's there, then leaves no second copy.
    packer.pack_song(&[new.clone(), old.clone()], "Song.zip", 1, &stop).unwrap();
    let options = Options::new("2026-12-22 11.00");
    let waits = Packer::new(&backup).unwrap().keeping_older(options.clone()).keeping_until_placed(|_| Plain::Waiting);
    let waiting = waits.pack_telling(std::slice::from_ref(&new), "Song.zip", 1, &|_, _| {}, &stop).unwrap();
    assert_eq!((waiting.waiting, waiting.older, waiting.packed), (1, 0, Packed::UpToDate { kept: 1 }));
    let there = Packer::new(&backup).unwrap().keeping_older(options).keeping_until_placed(|_| Plain::Placed);
    let placed = there.pack_telling(std::slice::from_ref(&new), "Song.zip", 1, &|_, _| {}, &stop).unwrap();
    assert_eq!((placed.waiting, placed.older), (0, 0));
    assert!(!names_in(&backup.join("Songs/Song.zip")).iter().any(|n| n.ends_with("Song_1.flp")));
}

/// A save that has to be kept but is damaged in the zip: the whole zip goes to Older versions, nothing in it lost.
#[test]
fn a_zip_whose_old_save_is_damaged_is_kept_whole() {
    let root = fixtures("backup-pack-older-damaged");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let save = music.join("Song/Song.wav.txt");
    // Bytes that don't shrink, so one can be found in the zip and spoilt.
    let old = noise(1, 4000);
    write(&save, &old, 1000);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap().keeping_older(Options::new("2026-12-22 10.00"));
    packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    let zip = backup.join("Songs/Song.zip");
    let mut bytes = fs::read(&zip).unwrap();
    bytes[2000] ^= 0x5a;
    fs::write(&zip, &bytes).unwrap();
    write(&save, b"new", 500);
    let done = packer.pack_telling(std::slice::from_ref(&save), "Song.zip", 1, &|_, _| {}, &stop).unwrap();
    assert_eq!(done.older, 1);
    assert_eq!(fs::read(backup.join(OLDER_VERSIONS).join("2026-12-22 10.00/Songs/Song.zip")).unwrap(), bytes);
    let inside = names_in(&zip).into_iter().find(|n| n.ends_with(".txt") && n != "pack.txt").unwrap();
    assert_eq!(read_in(&zip, &inside), b"new");
}

/// A drive that fills up while a song is packed again: the zip before stays as it was, and nothing half-done is left.
#[test]
fn a_full_drive_leaves_the_zip_before_as_it_was() {
    let root = fixtures("backup-pack-full");
    let music = root.join("music");
    let Some(drive) = SmallDrive::mount(&root.join("drive"), 1024) else { return };
    let backup = &drive.at;
    let save = music.join("Song/Song.dat");
    write(&save, &noise(1, 300 << 10), 1000);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(backup).unwrap().keeping_older(Options::new("2026-12-22 10.00"));
    packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    let zip = backup.join("Songs/Song.zip");
    let before = fs::read(&zip).unwrap();
    // Too big for the zip itself, then small enough for it but not for the older version beside it.
    for (len, secs) in [(900 << 10, 500), (450 << 10, 400)] {
        write(&save, &noise(2, len), secs);
        let e = packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::StorageFull, "{e}");
        assert_eq!(fs::read(&zip).unwrap(), before);
        let left = mo_space::size::files(backup, &stop).unwrap();
        assert!(left.iter().all(|f| f.path == zip || f.path.starts_with(backup.join(".mo-backup"))), "{left:?}");
    }
}

/// ZA#5: a song whose title changed keeps its zip, renamed, with what only it holds.
#[test]
fn a_song_with_a_new_title_keeps_its_zip_under_the_new_name() {
    let root = fixtures("backup-pack-renamed");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let (save, gone) = (music.join("Song/Song.flp"), music.join("Song/Gone.flp"));
    write(&save, b"FLhd one", 100);
    write(&gone, b"FLhd gone", 100);
    let stop = AtomicBool::new(false);
    let packer = Packer::new(&backup).unwrap();
    let names = settle_names(&[("Old title", 1)], &lists(&backup, &stop).unwrap());
    packer.pack_song(&[save.clone(), gone.clone()], &names[0], 1, &stop).unwrap();
    fs::remove_file(&gone).unwrap();
    let names = settle_names(&[("New title", 1)], &lists(&backup, &stop).unwrap());
    assert_eq!(names, vec!["New title.zip"]);
    let packed = packer.pack_song(std::slice::from_ref(&save), &names[0], 1, &stop).unwrap();
    assert_eq!(packed, Packed::UpToDate { kept: 1 });
    let zips: Vec<_> = fs::read_dir(backup.join(SONGS)).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(zips, vec!["New title.zip"]);
    // A name another song's zip has is never taken.
    write(&music.join("Other.flp"), b"FLhd", 100);
    packer.pack_song(&[music.join("Other.flp")], "Taken.zip", 2, &stop).unwrap();
    let names = settle_names(&[("Taken", 1)], &lists(&backup, &stop).unwrap());
    assert_eq!(names, vec!["Taken (2).zip"]);
    assert!(backup.join(SONGS).join("Taken.zip").exists());
}

/// A song that doesn't fit in the room a run may use: neither its zip nor the older version it loses is half made, and
/// the zip before stays.
#[test]
fn a_song_that_doesnt_fit_leaves_its_zip_as_it_was() {
    let root = fixtures("backup-pack-room");
    let (music, backup) = (root.join("music"), root.join("backup"));
    fs::create_dir_all(&backup).unwrap();
    let save = music.join("Song/Song.dat");
    let stop = AtomicBool::new(false);
    // As if the drive held 1000 KB, of which 100 are left alone.
    let used = || mo_space::size::files(&backup, &AtomicBool::new(false)).unwrap().iter().map(|f| f.size).sum::<u64>();
    let room = Room::new(100 << 10, || Some((1000u64 << 10).saturating_sub(used())));
    let packer = Packer::new(&backup).unwrap().keeping_older(Options::new("2026-12-22 10.00")).within(&room);
    write(&save, &noise(1, 300 << 10), 1000);
    packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
    let zip = backup.join("Songs/Song.zip");
    let before = fs::read(&zip).unwrap();
    // Too big for the zip itself, then small enough for it but not for the older version beside it.
    for (len, secs) in [(650 << 10, 500), (400 << 10, 400)] {
        write(&save, &noise(2, len), secs);
        let e = packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::StorageFull, "{e}");
        assert_eq!(fs::read(&zip).unwrap(), before);
        let left = mo_space::size::files(&backup, &stop).unwrap();
        assert!(left.iter().all(|f| f.path == zip || f.path.starts_with(backup.join(".mo-backup"))), "{left:?}");
    }
    write(&save, &noise(3, 200 << 10), 300);
    packer.pack_song(std::slice::from_ref(&save), "Song.zip", 1, &stop).unwrap();
}
