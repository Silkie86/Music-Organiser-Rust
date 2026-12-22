//! Pointing a Bitwig project's multisample copies back at the Library, on a made-up project in the test build's own
//! fixtures folder.

// Test files may unwrap: a test that stops there has failed, which is what it should do.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
#[path = "../../mo-formats/tests/common/bitwig.rs"]
mod fixtures;

use std::path::{Path, PathBuf};

use mo_convert::relink::{Relink, fix_bitwig_project, fixed_file, still_named};
use mo_formats::bitwig::{self, Blob, Field, Object, Slot, Text, Value};

fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mo-convert").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn text(id: u32, t: &str) -> Field {
    Field { id, value: Value::Str(Text::new(t)) }
}

/// A project whose root holds a multisample reference laid out as Solomon's are: the copy's name, its relative and
/// absolute paths, and a child naming the Library file it came from (gone since).
fn project_with_copy(dir: &Path, copy: &str) -> PathBuf {
    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    let mut origin = Object::new(0x7f01);
    origin.fields.push(text(
        0x7f02,
        r"C:\Users\someone\Documents\Bitwig Studio\Library\Multisamples\Kicks 1 Select.multisample",
    ));
    // The same copy in another project it was copied from (gone since), as Bitwig keeps it beside the copy.
    origin.fields.push(text(0x7f08, &format!(r"Q:\Bitwig Studio\Projects\jingle garage\multi-samples\{copy}")));
    let origin = doc.add(origin);
    let mut file = Object::new(0x7f00);
    file.fields.push(text(0x7f03, copy));
    file.fields.push(text(0x7f04, &format!("multi-samples/{copy}")));
    // Saved on another drive, in a folder with this project's name.
    let folder = dir.file_name().unwrap().to_string_lossy();
    file.fields.push(text(0x7f05, &format!(r"I:\Bitwig Studio\Projects\{folder}\multi-samples\{copy}")));
    file.fields.push(Field { id: 0x7f06, value: Value::Obj(Slot::Obj(origin)) });
    let file = doc.add(file);
    doc.objects[origin.0 as usize].parent = Some((file, 0x7f06));
    // Bitwig lists the files a project uses in its metadata.
    for (k, v) in &mut doc.meta {
        if k.as_str() == "used_files" {
            *v = Value::Strings(vec![Text::new(&format!("multi-samples/{copy}"))]);
        }
    }
    let root = doc.root.unwrap();
    doc.objects[file.0 as usize].parent = Some((root, 0x7f10));
    doc.obj_mut(root).fields.push(Field { id: 0x7f10, value: Value::Obj(Slot::Obj(file)) });
    let zip = doc.zip().map(<[u8]>::to_vec);
    let bytes = bitwig::encode(&doc, zip.as_deref()).unwrap();
    std::fs::create_dir_all(dir.join("multi-samples")).unwrap();
    std::fs::write(dir.join("multi-samples").join(copy), b"<multisample/>").unwrap();
    let path = dir.join("Song.bwproject");
    std::fs::write(&path, bytes).unwrap();
    path
}

/// Every text in a project, its metadata's included.
fn texts(path: &Path) -> Vec<String> {
    let doc = bitwig::decode(std::fs::read(path).unwrap()).unwrap();
    assert_eq!(doc.body_error, None);
    let fields = doc.objects.iter().flat_map(|o| &o.fields).map(|f| &f.value);
    doc.meta
        .iter()
        .map(|(_, v)| v)
        .chain(fields)
        .flat_map(|v| match v {
            Value::Str(t) => vec![t.as_str().to_owned()],
            Value::Strings(ts) => ts.iter().map(|t| t.as_str().to_owned()).collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// A Library file on disk for the copies to point at.
fn library(dir: &Path, name: &str) -> PathBuf {
    let folder = dir.join("Library").join("Multisamples");
    std::fs::create_dir_all(&folder).unwrap();
    let file = std::path::absolute(folder.join(name)).unwrap();
    std::fs::write(&file, b"<multisample/>").unwrap();
    file
}

fn relink(dir: &Path, copy: &str, library: &Path) -> Relink {
    Relink { copy: dir.join("multi-samples").join(copy), library: library.to_path_buf() }
}

const COPY: &str = "Kicks 1 Select-3-2-2.multisample";

#[test]
fn every_reference_to_a_copy_points_at_the_library_file() {
    let dir = folder("relink");
    let project = project_with_copy(&dir, COPY);
    let before = std::fs::read(&project).unwrap();
    let library = library(&dir, "Kicks 1 Select.multisample");
    let relinks = [relink(&dir, COPY, &library)];
    let fixed = fix_bitwig_project(&project, &relinks).unwrap();

    assert_eq!(fixed.file, dir.join("Song (fixed).bwproject"));
    assert_eq!(fixed.changed, relinks);
    assert!(fixed.left.is_empty(), "{:?}", fixed.left);
    assert_eq!(std::fs::read(&project).unwrap(), before, "the original is never changed");
    let t = texts(&fixed.file);
    let full = library.to_string_lossy().into_owned();
    assert!(t.contains(&"Kicks 1 Select.multisample".to_owned()));
    assert_eq!(
        t.iter().filter(|x| **x == full).count(),
        4,
        "relative, absolute, the old Library path and the other project's copy: {t:?}"
    );
    // The used files list holds only files inside the project's folder, as Bitwig's does: the copy leaves it.
    let doc = bitwig::decode(std::fs::read(&fixed.file).unwrap()).unwrap();
    let used = doc.meta.iter().find(|(k, _)| k.as_str() == "used_files").map(|(_, v)| v.clone());
    assert_eq!(used, Some(Value::Strings(Vec::new())));
    assert!(!t.iter().any(|x| x.contains("-3-2-2")), "{t:?}");
    // Asked again: the first fixed project is kept, the new one is numbered, and the copy is still free to go.
    assert_eq!(fixed_file(&project), Some(dir.join("Song (fixed 2).bwproject")));
    let again = fix_bitwig_project(&project, &relinks).unwrap();
    assert_eq!(again.file, dir.join("Song (fixed 2).bwproject"));
    assert_eq!(again.changed, relinks);
}

#[test]
fn a_copy_still_named_elsewhere_isnt_offered_for_the_bin() {
    let dir = folder("relink kept");
    // A plugin keeping the copy's name in its own settings, where this doesn't change it.
    let project = project_with_copy(&dir, COPY);
    let mut doc = bitwig::decode(std::fs::read(&project).unwrap()).unwrap();
    let root = doc.root.unwrap();
    let settings: Vec<u8> = format!("path={COPY}").encode_utf16().flat_map(u16::to_be_bytes).collect();
    doc.obj_mut(root).fields.push(Field { id: 0x7f20, value: Value::Blob(Box::new(Blob::new(&settings))) });
    std::fs::write(&project, bitwig::encode(&doc, None).unwrap()).unwrap();

    let relinks = [relink(&dir, COPY, &library(&dir, "Kicks 1 Select.multisample"))];
    let err = fix_bitwig_project(&project, &relinks).unwrap_err();
    assert!(err.contains("Kicks 1 Select-3-2-2.multisample: the project still names it"), "{err}");
    assert!(!dir.join("Song (fixed).bwproject").exists());
}

#[test]
fn a_copy_another_project_in_the_folder_uses_is_kept() {
    let dir = folder("relink sibling");
    let project = project_with_copy(&dir, COPY);
    std::fs::copy(&project, dir.join("Song older.bwproject")).unwrap();
    let relinks = [relink(&dir, COPY, &library(&dir, "Kicks 1 Select.multisample"))];
    // The fixed project is still written (it plays from the Library), but the copy isn't offered for the bin.
    let fixed = fix_bitwig_project(&project, &relinks).unwrap();
    assert!(fixed.changed.is_empty());
    assert!(
        fixed.left[0].contains("Song older.bwproject in the project's folder may still use it"),
        "{:?}",
        fixed.left
    );
    // The app's Fix doesn't read the other saves (FX-3): the copy is only no longer named in the fixed project, and
    // the bin step asks again, which keeps it.
    std::fs::remove_file(&fixed.file).unwrap();
    let quick = mo_convert::relink::fix_bitwig_project_in(&project, &relinks, &[]).unwrap();
    assert_eq!(quick.changed, relinks, "{:?}", quick.left);
    assert!(still_named(&project, &relinks[0]).is_some());
}

#[test]
fn a_copy_named_as_its_library_file_is_matched_by_its_folder() {
    let dir = folder("relink same name");
    let name = "Kicks 1 Select.multisample";
    let project = project_with_copy(&dir, name);
    let library = library(&dir, name);
    let fixed = fix_bitwig_project(&project, &[relink(&dir, name, &library)]).unwrap();
    assert_eq!(fixed.changed.len(), 1, "{:?}", fixed.left);
    let t = texts(&fixed.file);
    // The bare name was already the Library file's; the paths into the project's folder now lead to the Library.
    assert!(!t.iter().any(|x| x.to_lowercase().contains("multi-samples")), "{t:?}");
}

#[test]
fn bad_lists_and_unused_copies_write_nothing() {
    let dir = folder("relink none");
    let project = project_with_copy(&dir, "Kicks 1 Select-3.multisample");
    let library = library(&dir, "Other.multisample");
    let err = |relinks: &[Relink]| fix_bitwig_project(&project, relinks).unwrap_err();
    // Not used by this project.
    std::fs::write(dir.join("multi-samples").join("Other-2.multisample"), b"<multisample/>").unwrap();
    assert!(err(&[relink(&dir, "Other-2.multisample", &library)]).contains("uses none"));
    // Somewhere else, or a Library file that isn't there.
    let elsewhere = Relink { copy: dir.join("Kicks 1 Select-3.multisample"), library: library.clone() };
    assert!(err(&[elsewhere]).contains("isn't in this project's multi-samples or samples folder"));
    let missing = dir.join("Library").join("Gone.multisample");
    assert!(err(&[relink(&dir, "Kicks 1 Select-3.multisample", &missing)]).contains("isn't there now"));
    assert!(!dir.join("Song (fixed).bwproject").exists());
}

/// A zip with one deflated file in it, as Bitwig keeps plugin settings.
fn zip_with(name: &str, data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    out.start_file(name, options).unwrap();
    out.write_all(data).unwrap();
    out.finish().unwrap().into_inner()
}

#[test]
fn a_copy_named_in_packed_plugin_settings_or_an_auto_backup_is_kept() {
    let dir = folder("relink zip");
    let project = project_with_copy(&dir, COPY);
    let doc = bitwig::decode(std::fs::read(&project).unwrap()).unwrap();
    let state: Vec<u8> = COPY.encode_utf16().flat_map(u16::to_le_bytes).collect();
    std::fs::write(&project, bitwig::encode(&doc, Some(&zip_with("plugin-states/1.state", &state))).unwrap()).unwrap();
    let relinks = [relink(&dir, COPY, &library(&dir, "Kicks 1 Select.multisample"))];
    let err = fix_bitwig_project(&project, &relinks).unwrap_err();
    assert!(err.contains("still names it"), "{err}");

    // An auto-backup in a folder below names it too.
    let dir = folder("relink backup");
    let project = project_with_copy(&dir, COPY);
    std::fs::create_dir_all(dir.join("auto-backups")).unwrap();
    std::fs::copy(&project, dir.join("auto-backups").join("Song-1.bwproject")).unwrap();
    let relinks = [relink(&dir, COPY, &library(&dir, "Kicks 1 Select.multisample"))];
    let fixed = fix_bitwig_project(&project, &relinks).unwrap();
    assert!(fixed.changed.is_empty());
    assert!(fixed.left[0].contains("Song-1.bwproject"), "{:?}", fixed.left);
}

/// An older save in the folder that names the copy only inside a zlib-packed part (as some Bitwig versions keep parts
/// of a project) still keeps it (the whole-app review of 19 Nov, FS-24).
#[test]
fn a_copy_named_only_in_a_zlib_packed_part_is_kept() {
    use std::io::Write;
    let dir = folder("relink zlib");
    let project = project_with_copy(&dir, COPY);
    let relink = relink(&dir, COPY, &library(&dir, "Kicks 1 Select.multisample"));
    assert_eq!(still_named(&project, &relink), None, "only the original names it");
    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    let named: Vec<u8> = format!(r"multi-samples\{COPY}").encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    packed.write_all(&named).unwrap();
    let packed = packed.finish().unwrap();
    assert!(!packed.windows(COPY.len()).any(|w| w.eq_ignore_ascii_case(COPY.as_bytes())), "packed out of sight");
    let root = doc.root.unwrap();
    doc.obj_mut(root).fields.push(Field { id: 0x7f20, value: Value::Blob(Box::new(Blob::new(&packed))) });
    std::fs::write(dir.join("Song old.bwproject"), bitwig::encode(&doc, None).unwrap()).unwrap();
    let why = still_named(&project, &relink).unwrap();
    assert!(why.contains("Song old.bwproject"), "{why}");
}

#[test]
fn an_accented_copy_is_found_in_any_letter_case() {
    let dir = folder("relink accents");
    let copy = "Über Bass-2.multisample";
    let project = project_with_copy(&dir, copy);
    // Another project names it in capitals.
    let mut doc = bitwig::decode(std::fs::read(&project).unwrap()).unwrap();
    let root = doc.root.unwrap();
    doc.obj_mut(root).fields.push(Field { id: 0x7f21, value: Value::Str(Text::new(&copy.to_uppercase())) });
    std::fs::write(dir.join("Other.bwproject"), bitwig::encode(&doc, None).unwrap()).unwrap();
    let relinks = [relink(&dir, copy, &library(&dir, "Über Bass.multisample"))];
    let fixed = fix_bitwig_project(&project, &relinks).unwrap();
    assert!(fixed.changed.is_empty(), "{:?}", fixed.left);
    assert!(fixed.left[0].contains("Other.bwproject"), "{:?}", fixed.left);
    assert!(!texts(&fixed.file).iter().any(|t| t.contains("-2")), "the fixed project itself points at the Library");
}

#[test]
fn an_edited_copy_is_left_alone() {
    let dir = folder("relink edited");
    let project = project_with_copy(&dir, COPY);
    let library = library(&dir, "Kicks 1 Select.multisample");
    std::fs::write(dir.join("multi-samples").join(COPY), b"<multisample edited/>").unwrap();
    let err = fix_bitwig_project(&project, &[relink(&dir, COPY, &library)]).unwrap_err();
    assert!(err.contains("isn't the same as its Library file"), "{err}");
    assert!(!dir.join("Song (fixed).bwproject").exists());
}

#[test]
fn a_copy_is_asked_about_again_before_the_bin() {
    let dir = folder("relink still named");
    let project = project_with_copy(&dir, COPY);
    let relink = relink(&dir, COPY, &library(&dir, "Kicks 1 Select.multisample"));
    let fixed = fix_bitwig_project(&project, std::slice::from_ref(&relink)).unwrap();
    assert_eq!(still_named(&project, &relink), None, "only the original names it");
    // Saved again in Bitwig since, and the new save uses the copy again.
    std::fs::copy(&project, &fixed.file).unwrap();
    let why = still_named(&project, &relink).unwrap();
    assert!(why.starts_with("Song (fixed).bwproject still uses Kicks 1 Select-3-2-2.multisample"), "{why}");
    // The Library file gone: the copy stays.
    std::fs::write(&fixed.file, b"").unwrap();
    std::fs::remove_file(&relink.library).unwrap();
    assert!(still_named(&project, &relink).unwrap().contains("isn't on disk"));
}

/// A file reference (0x2a) to a path.
fn file_ref(doc: &mut bitwig::Document, path: &str) -> bitwig::ObjId {
    let mut r = Object::new(0x2a);
    r.fields.push(text(0x38, "PC"));
    r.fields.push(text(0x3a, "user"));
    r.fields.push(text(0x3b, path));
    doc.add(r)
}

/// A sample file (0x4a6) laid out as Bitwig saves one: its name, where it is inside the project (or ""), its file
/// reference, the files it was found at before, and its size.
fn sample_file(
    doc: &mut bitwig::Document,
    name: &str,
    inside: &str,
    path: &str,
    found: &[&str],
    size: i32,
) -> bitwig::ObjId {
    let file = file_ref(doc, path);
    let before: Vec<Slot> = found.iter().map(|p| Slot::Obj(file_ref(doc, p))).collect();
    let mut location = Object::new(0x2b4);
    location.fields.push(Field { id: 0xc5b, value: Value::List(before.clone()) });
    let location = doc.add(location);
    let mut o = Object::new(0x4a6);
    o.fields.push(text(0x512, name));
    o.fields.push(text(0xd3a, inside));
    o.fields.push(text(0xcd4, ""));
    o.fields.push(Field { id: 0xd3b, value: Value::Obj(Slot::Obj(file)) });
    o.fields.push(Field { id: 0x15, value: Value::Obj(Slot::Obj(location)) });
    o.fields.push(Field { id: 0x17, value: Value::I32(size) });
    let o = doc.add(o);
    doc.objects[file.0 as usize].parent = Some((o, 0xd3b));
    doc.objects[location.0 as usize].parent = Some((o, 0x15));
    for s in before {
        if let Slot::Obj(r) = s {
            doc.objects[r.0 as usize].parent = Some((location, 0xc5b));
        }
    }
    let root = doc.root.unwrap();
    doc.objects[o.0 as usize].parent = Some((root, 0x7f10));
    doc.obj_mut(root).fields.push(Field { id: 0x7f10, value: Value::Obj(Slot::Obj(o)) });
    o
}

fn path_of(doc: &bitwig::Document, r: bitwig::ObjId) -> String {
    match doc.obj(r).get(0x3b) {
        Some(Value::Str(t)) => t.as_str().to_owned(),
        other => panic!("no path: {other:?}"),
    }
}

/// The texts of the nth sample file in the fixed project (in the order they were added): its name, where it is inside the project, its file reference and
/// the files it was found at before.
fn sample_file_texts(doc: &bitwig::Document, nth: usize) -> (String, String, String, Vec<String>) {
    let root = doc.root.unwrap();
    let added: Vec<Slot> = doc
        .obj(root)
        .fields
        .iter()
        .filter(|f| f.id == 0x7f10)
        .filter_map(|f| match f.value {
            Value::Obj(s) => Some(s),
            _ => None,
        })
        .collect();
    let o = doc.resolve(added[nth]).unwrap();
    let s = |id| match doc.obj(o).get(id) {
        Some(Value::Str(t)) => t.as_str().to_owned(),
        other => panic!("no text {id:#x}: {other:?}"),
    };
    let file = doc.field_obj(o, 0xd3b).unwrap();
    let location = doc.field_obj(o, 0x15).unwrap();
    let before = doc.field_list(location, 0xc5b).into_iter().map(|r| path_of(doc, r)).collect();
    (s(0x512), s(0xd3a), path_of(doc, file), before)
}

/// Solomon's neon rmx 40 (fixed) showed its multisamples as missing in Bitwig: the Library path had gone where Bitwig
/// keeps a path inside the project's folder, and the file reference still named the old drive. Now a copy's sample
/// file is written as Bitwig writes a Library file it didn't copy, and files whose folder moved (Bitwig Studio's folder
/// from I: to here, Bitwig's Library from Documents) are found where they are now, when the size is the same.
#[test]
fn a_copy_becomes_a_library_file_as_bitwig_writes_one_and_moved_files_are_found() {
    let root = folder("relink layout");
    let dir = root.join("Bitwig Studio").join("Projects").join("Song");
    std::fs::create_dir_all(dir.join("multi-samples")).unwrap();
    std::fs::write(dir.join("multi-samples").join(COPY), b"<multisample/>").unwrap();
    let library = library(&root.join("Bitwig Studio"), "Kicks 1 Select.multisample");
    let full = library.to_string_lossy().into_owned();
    // A wavetable in the Library, and a Library multisample a template's copy named, both saved on old drives.
    let tables = root.join("Bitwig Studio").join("Library").join("Wavetables").join("Analog");
    std::fs::create_dir_all(&tables).unwrap();
    std::fs::write(tables.join("Basic Shapes.wt"), [0u8; 12]).unwrap();
    std::fs::write(
        root.join("Bitwig Studio").join("Library").join("Multisamples").join("Snare 2 Select.multisample"),
        [0u8; 20],
    )
    .unwrap();
    std::fs::write(tables.join("Wrong Size.wt"), [0u8; 5]).unwrap();

    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    sample_file(
        &mut doc,
        COPY,
        &format!("multi-samples/{COPY}"),
        r"I:\Bitwig Studio\Projects\Garage Project\multi-samples\Kicks 1 Select-3-2.multisample",
        &[&format!(r"I:\Bitwig Studio\Projects\Song\multi-samples\{COPY}")],
        14,
    );
    // A sample file that names the copy only among the files it was found at before.
    sample_file(
        &mut doc,
        "Kicks 1 Select.multisample",
        "",
        r"I:\Bitwig Studio\Projects\Facebook Garage\multi-samples\Kicks 1 Select-2.multisample",
        &[
            &format!(r"I:\Bitwig Studio\Projects\Song\multi-samples\{COPY}"),
            r"D:\Library\Multisamples\Kicks 1 Select.multisample",
        ],
        14,
    );
    sample_file(
        &mut doc,
        "Basic Shapes.wt",
        "",
        r"I:\Bitwig Studio\Library\Wavetables\Analog\Basic Shapes.wt",
        &[],
        12,
    );
    sample_file(
        &mut doc,
        "Snare 2 Select.multisample",
        "",
        r"C:\Users\someone\Documents\Bitwig Studio\Library\Multisamples\Snare 2 Select.multisample",
        &[r"F:\Bitwig Studio\Library\Templates\Keys.bwtemplate\project\multi-samples\Snare 2 Select-3-2.multisample"],
        20,
    );
    sample_file(&mut doc, "Wrong Size.wt", "", r"I:\Bitwig Studio\Library\Wavetables\Analog\Wrong Size.wt", &[], 9);
    // Another file kept inside the project, though it was once found where the copy is: it stays as it is.
    sample_file(
        &mut doc,
        "Other.multisample",
        "multi-samples/Other.multisample",
        r"I:\Bitwig Studio\Projects\Song\multi-samples\Other.multisample",
        &[&format!(r"I:\Bitwig Studio\Projects\Song\multi-samples\{COPY}")],
        3,
    );
    for (k, v) in &mut doc.meta {
        if k.as_str() == "used_files" {
            *v = Value::Strings(vec![Text::new(&format!("multi-samples/{COPY}")), Text::new("samples/Kick.wav")]);
        }
    }
    let zip = doc.zip().map(<[u8]>::to_vec);
    let project = dir.join("Song.bwproject");
    std::fs::write(&project, bitwig::encode(&doc, zip.as_deref()).unwrap()).unwrap();

    let relinks = [relink(&dir, COPY, &library)];
    let fixed = fix_bitwig_project(&project, &relinks).unwrap();
    assert_eq!(fixed.changed, relinks, "{:?}", fixed.left);
    let back = bitwig::decode(std::fs::read(&fixed.file).unwrap()).unwrap();
    assert_eq!(back.body_error, None);
    let lib = "Kicks 1 Select.multisample".to_owned();
    assert_eq!(sample_file_texts(&back, 0), (lib.clone(), String::new(), full.clone(), vec![full.clone()]));
    assert_eq!(sample_file_texts(&back, 1), (lib, String::new(), full.clone(), vec![full.clone(), full.clone()]));
    let shapes = tables.join("Basic Shapes.wt").to_string_lossy().into_owned();
    assert_eq!(sample_file_texts(&back, 2).2, shapes, "moved with Bitwig Studio's folder");
    let snare_now = root.join("Bitwig Studio").join("Library").join("Multisamples").join("Snare 2 Select.multisample");
    let snare_now = snare_now.to_string_lossy().into_owned();
    let (_, _, file, before) = sample_file_texts(&back, 3);
    assert_eq!(file, snare_now, "found in the Library now");
    assert_eq!(before, vec![snare_now], "and the template's copy that's gone names it too");
    assert_eq!(
        sample_file_texts(&back, 4).2,
        r"I:\Bitwig Studio\Library\Wavetables\Analog\Wrong Size.wt",
        "another size isn't the same file"
    );
    let other = sample_file_texts(&back, 5);
    assert_eq!((other.0.as_str(), other.1.as_str()), ("Other.multisample", "multi-samples/Other.multisample"));
    assert_eq!(fixed.found.len(), 2, "{:?}", fixed.found);
    let used = back.meta.iter().find(|(k, _)| k.as_str() == "used_files").map(|(_, v)| v.clone());
    assert_eq!(used, Some(Value::Strings(vec![Text::new("samples/Kick.wav")])));
}

/// A single sample Bitwig copied into the project's `samples` folder (Solomon's Selector Grid snares, 15 Nov 2026:
/// "ukg_snr_blazecombo-2-2-3.wav", copied from another project's copy) is pointed at the sample it was copied from,
/// written as Bitwig writes a sample outside the project: no path inside it, its file reference the original.
#[test]
fn a_sample_copy_in_the_samples_folder_points_at_its_original() {
    let root = folder("relink sample copy");
    let dir = root.join("Projects").join("707 house");
    let copy = "ukg_snr_blaze-2-2-3.wav";
    std::fs::create_dir_all(dir.join("samples")).unwrap();
    std::fs::write(dir.join("samples").join(copy), b"RIFF snare").unwrap();
    let pack = root.join("Samples").join("snares and claps");
    std::fs::create_dir_all(&pack).unwrap();
    let original = pack.join("ukg_snr_blaze.wav");
    std::fs::write(&original, b"RIFF snare").unwrap();
    let full = original.to_string_lossy().into_owned();

    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    sample_file(
        &mut doc,
        copy,
        &format!("samples/{copy}"),
        r"I:\Bitwig Studio\Projects\Garage Project\samples\ukg_snr_blaze-2-2.wav",
        &[&format!(r"I:\Bitwig Studio\Projects\707 house\samples\{copy}")],
        10,
    );
    for (k, v) in &mut doc.meta {
        if k.as_str() == "used_files" {
            *v = Value::Strings(vec![Text::new(&format!("samples/{copy}")), Text::new("bounce/Kick-bounce-1.wav")]);
        }
    }
    let zip = doc.zip().map(<[u8]>::to_vec);
    let project = dir.join("707 house.bwproject");
    std::fs::write(&project, bitwig::encode(&doc, zip.as_deref()).unwrap()).unwrap();

    let relinks = [Relink { copy: dir.join("samples").join(copy), library: original.clone() }];
    let fixed = mo_convert::relink::fix_bitwig_project_in(&project, &relinks, &[]).unwrap();
    assert_eq!(fixed.changed, relinks, "{:?}", fixed.left);
    let back = bitwig::decode(std::fs::read(&fixed.file).unwrap()).unwrap();
    assert_eq!(back.body_error, None);
    assert_eq!(
        sample_file_texts(&back, 0),
        ("ukg_snr_blaze.wav".to_owned(), String::new(), full.clone(), vec![full.clone()])
    );
    let used = back.meta.iter().find(|(k, _)| k.as_str() == "used_files").map(|(_, v)| v.clone());
    assert_eq!(used, Some(Value::Strings(vec![Text::new("bounce/Kick-bounce-1.wav")])));
    assert!(!texts(&fixed.file).iter().any(|t| t.contains(copy)), "nothing names the copy any more");

    // A copy anywhere else in the project (its bounce folder, say) is never one Fix points elsewhere.
    let bounce = dir.join("bounce");
    std::fs::create_dir_all(&bounce).unwrap();
    std::fs::write(bounce.join(copy), b"RIFF snare").unwrap();
    let err = mo_convert::relink::fix_bitwig_project_in(
        &project,
        &[Relink { copy: bounce.join(copy), library: original }],
        &[],
    )
    .unwrap_err();
    assert!(err.contains("isn't in this project's multi-samples or samples folder"), "{err}");
}

/// A sample copy whose file reference still names where Bitwig copied it from, as Solomon's Nuero garage 7 keeps its
/// Loopmasters Khords samples (26 Nov 2026): Fix points it there, nothing in the project's folder, and drops the old
/// place inside the project from where it was found before.
#[test]
fn a_sample_copy_whose_reference_names_its_original_points_there() {
    let root = folder("relink sample saved path");
    let dir = root.join("Projects").join("Nuero garage");
    let copy = "Air Trumpets-2.wav";
    std::fs::create_dir_all(dir.join("samples")).unwrap();
    std::fs::write(dir.join("samples").join(copy), b"RIFF pad").unwrap();
    let pack = root.join("ProgramData").join("Loopmasters").join("Khords").join("Minor Feel");
    std::fs::create_dir_all(&pack).unwrap();
    let original = pack.join("Air Trumpets.wav");
    std::fs::write(&original, b"RIFF pad").unwrap();
    let full = original.to_string_lossy().into_owned();

    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    sample_file(
        &mut doc,
        copy,
        &format!("samples/{copy}"),
        &full,
        &[&format!(r"I:\Bitwig Studio\Projects\Nuero garage\samples\{copy}")],
        8,
    );
    for (k, v) in &mut doc.meta {
        if k.as_str() == "used_files" {
            *v = Value::Strings(vec![Text::new(&format!("samples/{copy}"))]);
        }
    }
    let zip = doc.zip().map(<[u8]>::to_vec);
    let project = dir.join("Nuero garage 7.bwproject");
    std::fs::write(&project, bitwig::encode(&doc, zip.as_deref()).unwrap()).unwrap();

    let relinks = [Relink { copy: dir.join("samples").join(copy), library: original.clone() }];
    let fixed = mo_convert::relink::fix_bitwig_project_in(&project, &relinks, &[]).unwrap();
    assert_eq!(fixed.changed, relinks, "{:?}", fixed.left);
    let back = bitwig::decode(std::fs::read(&fixed.file).unwrap()).unwrap();
    assert_eq!(back.body_error, None);
    assert_eq!(
        sample_file_texts(&back, 0),
        ("Air Trumpets.wav".to_owned(), String::new(), full.clone(), vec![full.clone()])
    );
    let used = back.meta.iter().find(|(k, _)| k.as_str() == "used_files").map(|(_, v)| v.clone());
    assert_eq!(used, Some(Value::Strings(Vec::new())));
    assert!(!texts(&fixed.file).iter().any(|t| t.contains(copy)), "nothing names the copy any more");
}

#[test]
fn a_same_named_sample_copy_is_told_from_its_original_in_a_samples_folder() {
    let root = folder("relink same-named sample");
    let dir = root.join("Projects").join("Night");
    std::fs::create_dir_all(dir.join("samples")).unwrap();
    // Bitwig keeps a sample's own name the first time it copies it in.
    std::fs::write(dir.join("samples").join("Snare.wav"), b"RIFF snare").unwrap();
    std::fs::write(dir.join("samples").join("Clap-2.wav"), b"RIFF clap").unwrap();
    // The originals sit in a folder called Samples: "samples/Snare.wav" is in the original's own path.
    let pack = root.join("Samples");
    std::fs::create_dir_all(&pack).unwrap();
    let snare = pack.join("Snare.wav");
    std::fs::write(&snare, b"RIFF snare").unwrap();
    // A pack sample the project uses as it is, named like the copy "Clap-2.wav": never the copy.
    let pack_clap = pack.join("Clap-2.wav").to_string_lossy().into_owned();
    std::fs::write(&pack_clap, b"RIFF other clap").unwrap();

    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    sample_file(&mut doc, "Snare.wav", "samples/Snare.wav", r"I:\Old\Night\samples\Snare.wav", &[], 10);
    sample_file(&mut doc, "Clap-2.wav", "", &pack_clap, &[], 15);
    let zip = doc.zip().map(<[u8]>::to_vec);
    let project = dir.join("Night.bwproject");
    std::fs::write(&project, bitwig::encode(&doc, zip.as_deref()).unwrap()).unwrap();

    let relinks = [
        Relink { copy: dir.join("samples").join("Snare.wav"), library: snare.clone() },
        // Its original's drive can't be read now: that one is left alone, the rest is still fixed.
        Relink { copy: dir.join("samples").join("Clap-2.wav"), library: root.join("Gone").join("Clap.wav") },
    ];
    let fixed = mo_convert::relink::fix_bitwig_project_in(&project, &relinks, &[]).unwrap();
    assert_eq!(fixed.changed, relinks[..1], "{:?}", fixed.left);
    assert!(
        fixed.left.iter().any(|l| l.starts_with("Clap-2.wav: ") && l.contains("isn't there now")),
        "{:?}",
        fixed.left
    );
    let back = bitwig::decode(std::fs::read(&fixed.file).unwrap()).unwrap();
    let full = snare.to_string_lossy().into_owned();
    assert_eq!(sample_file_texts(&back, 0), ("Snare.wav".to_owned(), String::new(), full, Vec::new()));
    assert_eq!(sample_file_texts(&back, 1).2, pack_clap, "the pack's own sample is left as it is");
}

/// Another pack's sample named like a renamed copy ("Clap-2.wav", copied from Pack A's "Clap.wav") keeps its own name
/// in the sample that holds it (0x4a9's 0x129f): only the copy is pointed at Pack A (the whole-app review of 19 Nov,
/// FS-22).
#[test]
fn another_samples_name_the_same_as_a_renamed_copy_is_left_alone() {
    let root = folder("relink other clap");
    let dir = root.join("Projects").join("Night");
    std::fs::create_dir_all(dir.join("samples")).unwrap();
    std::fs::write(dir.join("samples").join("Clap-2.wav"), b"RIFF clap a").unwrap();
    std::fs::write(dir.join("samples").join("Snare.wav"), b"RIFF snare").unwrap();
    let pack_a = root.join("Pack A");
    std::fs::create_dir_all(&pack_a).unwrap();
    std::fs::write(pack_a.join("Clap.wav"), b"RIFF clap a").unwrap();
    std::fs::write(pack_a.join("Snare.wav"), b"RIFF snare").unwrap();
    let pack_b = root.join("Pack B");
    std::fs::create_dir_all(&pack_b).unwrap();
    let other = pack_b.join("Clap-2.wav").to_string_lossy().into_owned();
    std::fs::write(&other, b"RIFF clap b").unwrap();

    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    sample_file(&mut doc, "Clap-2.wav", "samples/Clap-2.wav", r"I:\Old\Night\samples\Clap-2.wav", &[], 10);
    let held = sample_file(&mut doc, "Clap-2.wav", "", &other, &[], 11);
    sample_file(&mut doc, "Snare.wav", "samples/Snare.wav", r"I:\Old\Night\samples\Snare.wav", &[], 12);
    // The sample that holds Pack B's file, with its own name.
    let mut sample = Object::new(0x4a9);
    sample.fields.push(Field { id: 0x129e, value: Value::Obj(Slot::Obj(held)) });
    sample.fields.push(text(0x129f, "Clap-2.wav"));
    let sample = doc.add(sample);
    // In a device of its own, as a sampler holds it (not beside the copy's sample file).
    let mut device = Object::new(0x7f30);
    device.fields.push(Field { id: 0x7f31, value: Value::Obj(Slot::Obj(sample)) });
    let device = doc.add(device);
    doc.objects[sample.0 as usize].parent = Some((device, 0x7f31));
    let root_id = doc.root.unwrap();
    doc.objects[device.0 as usize].parent = Some((root_id, 0x7f12));
    doc.obj_mut(root_id).fields.push(Field { id: 0x7f12, value: Value::Obj(Slot::Obj(device)) });
    let zip = doc.zip().map(<[u8]>::to_vec);
    let project = dir.join("Night.bwproject");
    std::fs::write(&project, bitwig::encode(&doc, zip.as_deref()).unwrap()).unwrap();

    let relinks = [
        Relink { copy: dir.join("samples").join("Clap-2.wav"), library: pack_a.join("Clap.wav") },
        Relink { copy: dir.join("samples").join("Snare.wav"), library: pack_a.join("Snare.wav") },
    ];
    let fixed = mo_convert::relink::fix_bitwig_project_in(&project, &relinks, &[]).unwrap();
    // The clap copy stays: Pack B's "Clap-2.wav" still names it, as far as a name can tell (on the safe side).
    assert_eq!(fixed.changed, relinks[1..], "{:?}", fixed.left);
    let back = bitwig::decode(std::fs::read(&fixed.file).unwrap()).unwrap();
    assert_eq!(sample_file_texts(&back, 1).2, other, "Pack B's own sample is left as it is");
    let names: Vec<String> = back
        .objects
        .iter()
        .filter(|o| o.class == 0x4a9)
        .filter_map(|o| match o.get(0x129f) {
            Some(Value::Str(t)) => Some(t.as_str().to_owned()),
            _ => None,
        })
        .collect();
    assert!(names.iter().any(|n| n == "Clap-2.wav") && !names.iter().any(|n| n == "Clap.wav"), "{names:?}");
}

/// The whole-app review of 22 Dec, ZC-5: a song in "2025/Untitled" also uses a kick kept in "2024/Untitled", a project
/// folder of the same name with another sound under the same file name. Only this project's own copy is pointed at the
/// original: the other one keeps its path, whether it's there now or only its size tells it apart.
#[test]
fn a_sample_in_another_folder_of_the_same_name_is_left_alone() {
    let root = folder("relink same-named folder");
    let (dir, other) = (root.join("2025").join("Untitled"), root.join("2024").join("Untitled"));
    let pack = root.join("Pack");
    for d in [&dir.join("samples"), &other.join("samples"), &pack] {
        std::fs::create_dir_all(d).unwrap();
    }
    let write = |path: PathBuf, bytes: &[u8]| {
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    };
    for (copy, original) in [("Kick-2.wav", "Kick.wav"), ("Snare-2.wav", "Snare.wav"), ("Hat-2.wav", "Hat.wav")] {
        write(dir.join("samples").join(copy), format!("RIFF {original}").as_bytes());
        write(pack.join(original), format!("RIFF {original}").as_bytes());
    }
    // As long as this project's kick, so only its bytes tell them apart.
    let other_kick = write(other.join("samples").join("Kick-2.wav"), b"RIFF kick.wav");
    // The other folder's snare is the same sound as this one's.
    let same_snare = write(other.join("samples").join("Snare-2.wav"), b"RIFF Snare.wav");
    let (kick, snare) = (pack.join("Kick.wav"), pack.join("Snare.wav"));
    let here = |name: &str| dir.join("samples").join(name).to_string_lossy().into_owned();

    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    // This project's own.
    sample_file(&mut doc, "Kick-2.wav", "samples/Kick-2.wav", r"I:\2025\Untitled\samples\Kick-2.wav", &[], 13);
    sample_file(&mut doc, "Snare-2.wav", "samples/Snare-2.wav", &here("Snare-2.wav"), &[], 14);
    // The other folder's kick, by its path, and with an older place of it that's gone.
    let gone_kick = r"I:\2024\Untitled\samples\Kick-2.wav";
    sample_file(&mut doc, "Kick-2.wav", "", &other_kick, &[], 13);
    sample_file(&mut doc, "Kick-2.wav", "", &other_kick, &[gone_kick], 13);
    // Its drive isn't there now: another size than this project's kick.
    sample_file(&mut doc, "Kick-2.wav", "", gone_kick, &[], 99);
    // The same bytes, and a place that's gone with the copy's size (this project, saved on another drive): the copy.
    sample_file(&mut doc, "Snare-2.wav", "", &same_snare, &[], 14);
    sample_file(&mut doc, "Hat-2.wav", "", r"I:\2025\Untitled\samples\Hat-2.wav", &[], 12);
    // Named by a text of another kind (a layout not known here).
    let mut unknown = Object::new(0x7f20);
    unknown.fields.push(text(0x7f21, &other_kick));
    unknown.fields.push(text(0x7f22, &here("Kick-2.wav")));
    let unknown = doc.add(unknown);
    let root_id = doc.root.unwrap();
    doc.objects[unknown.0 as usize].parent = Some((root_id, 0x7f23));
    doc.obj_mut(root_id).fields.push(Field { id: 0x7f23, value: Value::Obj(Slot::Obj(unknown)) });
    let zip = doc.zip().map(<[u8]>::to_vec);
    let project = dir.join("Untitled.bwproject");
    std::fs::write(&project, bitwig::encode(&doc, zip.as_deref()).unwrap()).unwrap();

    let relinks = [
        Relink { copy: dir.join("samples").join("Kick-2.wav"), library: kick.clone() },
        Relink { copy: dir.join("samples").join("Snare-2.wav"), library: snare.clone() },
        Relink { copy: dir.join("samples").join("Hat-2.wav"), library: pack.join("Hat.wav") },
    ];
    let fixed = mo_convert::relink::fix_bitwig_project_in(&project, &relinks, &[]).unwrap();
    let back = bitwig::decode(std::fs::read(&fixed.file).unwrap()).unwrap();
    let original = |p: &Path| {
        let full = p.to_string_lossy().into_owned();
        (p.file_name().unwrap().to_string_lossy().into_owned(), String::new(), full, Vec::<String>::new())
    };
    let left = |path: &str, before: &[&str]| {
        ("Kick-2.wav".to_owned(), String::new(), path.to_owned(), before.iter().map(|b| (*b).to_owned()).collect())
    };
    assert_eq!(sample_file_texts(&back, 0), original(&kick), "this project's own kick");
    assert_eq!(sample_file_texts(&back, 1), original(&snare));
    assert_eq!(sample_file_texts(&back, 2), left(&other_kick, &[]), "the other project's kick");
    assert_eq!(sample_file_texts(&back, 3), left(&other_kick, &[gone_kick]), "by an older place too");
    assert_eq!(sample_file_texts(&back, 4), left(gone_kick, &[]), "its drive isn't there");
    assert_eq!(sample_file_texts(&back, 5), original(&snare), "the same sound");
    assert_eq!(sample_file_texts(&back, 6), original(&pack.join("Hat.wav")), "saved on another drive");
    let unknown = back.objects.iter().find(|o| o.class == 0x7f20).unwrap();
    let text_of = |id| match unknown.get(id) {
        Some(Value::Str(t)) => t.as_str().to_owned(),
        other => panic!("no text {id:#x}: {other:?}"),
    };
    assert_eq!((text_of(0x7f21), text_of(0x7f22)), (other_kick, kick.to_string_lossy().into_owned()));
    // The kick copy stays: the fixed project still has its name in the other kick's path (on the safe side).
    assert_eq!(fixed.changed, relinks[1..], "{:?}", fixed.left);
}

/// What a Fix cut off by the app closing left half-written, under any "(fixed N)" name of the save, is cleared when
/// the save is fixed again, once it's old: another save's, or one still being written, is left (the whole-app review
/// of 19 Nov, FS-9).
#[test]
fn a_half_written_fixed_project_left_by_a_close_is_cleared_at_the_next_fix() {
    let dir = folder("relink left behind");
    let project = project_with_copy(&dir, COPY);
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 60);
    let old = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"half a project").unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(hour_ago).unwrap();
        path
    };
    // Another letter case is the same name only where the disk ignores it (Windows).
    let other_case = old("song (FIXED).bwproject.8812-3.saving");
    let (gone, kept) = (
        [old("Song (fixed 2).bwproject.8812-4.saving"), old("Song (fixed).bwproject.8812-8.saving")],
        [
            old("Other (fixed).bwproject.8812-5.saving"),
            old("Song (fixed 2) copy.bwproject.8812-6.saving"),
            old("Song (fixed 02).bwproject.8812-9.saving"),
        ],
    );
    let fresh = dir.join("Song (fixed 3).bwproject.8812-7.saving");
    std::fs::write(&fresh, b"still being written").unwrap();
    let relinks = [relink(&dir, COPY, &library(&dir, "Kicks 1 Select.multisample"))];
    mo_convert::relink::fix_bitwig_project_in(&project, &relinks, &[]).unwrap();
    for g in &gone {
        assert!(!g.exists(), "{}", g.display());
    }
    for k in kept.iter().chain([&fresh]) {
        assert!(k.exists(), "{}", k.display());
    }
    assert_eq!(other_case.exists(), !cfg!(windows));
}

#[test]
fn a_fixed_project_that_still_uses_a_copy_found_later_is_fixed_again_from_itself() {
    // The whole-app review of 19 Nov, FS-3: Fix ran while one snare's original wasn't known; the Sounds library learns
    // it later. The next fixed project is written from the first one, named from the save.
    let root = folder("relink fixed again");
    let dir = root.join("Projects").join("neon");
    std::fs::create_dir_all(dir.join("samples")).unwrap();
    let pack = root.join("Samples").join("garage");
    std::fs::create_dir_all(&pack).unwrap();
    let (a, b) = ("ukg_snr_blaze-2.wav", "ukg_clap_tight-3.wav");
    std::fs::write(dir.join("samples").join(a), b"RIFF snare").unwrap();
    std::fs::write(dir.join("samples").join(b), b"RIFF clap").unwrap();
    let (oa, ob) = (pack.join("ukg_snr_blaze.wav"), pack.join("ukg_clap_tight.wav"));
    std::fs::write(&oa, b"RIFF snare").unwrap();
    std::fs::write(&ob, b"RIFF clap").unwrap();
    let mut doc = bitwig::decode(fixtures::bitwig_template(fixtures::Template::default())).unwrap();
    for (n, copy) in [a, b].into_iter().enumerate() {
        let inside = format!("samples/{copy}");
        let full = format!(r"I:\Bitwig Studio\Projects\neon\samples\{copy}");
        sample_file(&mut doc, copy, &inside, &full, &[], 10 + n as i32);
    }
    let zip = doc.zip().map(<[u8]>::to_vec);
    let project = dir.join("neon.bwproject");
    std::fs::write(&project, bitwig::encode(&doc, zip.as_deref()).unwrap()).unwrap();
    let ra = Relink { copy: dir.join("samples").join(a), library: oa.clone() };
    let rb = Relink { copy: dir.join("samples").join(b), library: ob.clone() };
    let both = [ra.clone(), rb.clone()];

    let first = mo_convert::relink::fix_bitwig_project_in(&project, std::slice::from_ref(&ra), &[]).unwrap();
    assert_eq!(first.file, dir.join("neon (fixed).bwproject"));
    assert_eq!(mo_convert::relink::could_point(&project, &both), 2);
    assert_eq!(mo_convert::relink::could_point(&first.file, &both), 1, "only the clap is still a copy");
    assert_eq!(mo_convert::relink::could_point(&first.file, std::slice::from_ref(&ra)), 0);

    let stop = std::sync::atomic::AtomicBool::new(false);
    let before = std::fs::read(&first.file).unwrap();
    let again = mo_convert::relink::fix_bitwig_project_from(&project, &first.file, &both, &[], &stop).unwrap();
    assert_eq!(again.file, dir.join("neon (fixed 2).bwproject"), "named from the save, not \"(fixed) (fixed)\"");
    assert_eq!(again.changed, vec![rb], "{:?}", again.left);
    assert_eq!(std::fs::read(&first.file).unwrap(), before, "the fixed project it's written from isn't changed");
    let t = texts(&again.file);
    assert!(!t.iter().any(|x| x.contains(a) || x.contains(b)), "neither copy is named: {t:?}");
    for original in [&oa, &ob] {
        assert!(t.contains(&original.to_string_lossy().into_owned()), "{t:?}");
    }
    assert_eq!(mo_convert::relink::could_point(&again.file, &both), 0);

    // Only from a fixed project beside the save.
    let elsewhere = root.join("elsewhere (fixed).bwproject");
    std::fs::copy(&first.file, &elsewhere).unwrap();
    let err = mo_convert::relink::fix_bitwig_project_from(&project, &elsewhere, &both, &[], &stop).unwrap_err();
    assert!(err.contains("isn't beside"), "{err}");
    // And only from one of this save's own fixed projects, never another song's.
    let other = dir.join("remix (fixed).bwproject");
    std::fs::copy(&first.file, &other).unwrap();
    let err = mo_convert::relink::fix_bitwig_project_from(&project, &other, &both, &[], &stop).unwrap_err();
    assert!(err.contains("isn't a fixed project of"), "{err}");
}
