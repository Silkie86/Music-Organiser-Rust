//! Reading Bitwig projects: the C# app's `BitwigTests`, on the same made-up files.

// Test files may unwrap: a test that stops there has failed, which is what it should do.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::path::Path;

use common::bitwig::*;
use common::test_dir;
use mo_formats::bitwig::{self, Project};
use mo_formats::{Confidence, NoteAttribute, NoteEvent, PluginKind};

fn decoded(path: &Path) -> Project {
    Project::open(std::fs::read(path).expect("read the file")).unwrap_or_else(|_| panic!("not a Bitwig file"))
}

/// A note as read from Bitwig, its velocity as Bitwig writes it (0 to 1).
fn note(start: i64, length: i64, key: u8, bitwig_velocity: f64) -> NoteEvent {
    let velocity = mo_formats::velocity::from_unit(bitwig_velocity);
    NoteEvent { start, length, key, velocity, muted: false, step: false, attribute: NoteAttribute::NONE }
}

/// The samples a test expects, in the order the C# tests compare them (ordinal).
fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[test]
fn reads_tempo_version_plugins_and_hardware() {
    let path = bitwig_project(&test_dir("bitwig-read-plugins"), "Loop Idea");
    let info = bitwig::read(&path).expect("read");
    assert_eq!(info.confidence, Confidence::Partial);
    assert!(info.warnings.is_empty());
    assert_eq!(info.version, "5.2.4");
    assert_eq!(info.tempo, Some(128.5));
    let plugins: HashMap<&str, _> = info.plugins.iter().map(|p| (p.name.as_str(), p)).collect();
    let keyscape = plugins["Keyscape"];
    assert_eq!(
        (keyscape.vendor.as_str(), keyscape.format.as_str(), keyscape.kind),
        ("Spectrasonics", "VST3", PluginKind::Instrument)
    );
    assert!(keyscape.path.ends_with("Keyscape.vst3"));
    assert_eq!(plugins["FabFilter Pro-L 2"].kind, PluginKind::Effect);
    assert_eq!((plugins["Delay+"].vendor.as_str(), plugins["Delay+"].format.as_str()), ("Bitwig", "Native"));
    assert_eq!(info.details["Hardware I/O"], "Elektron Analog Rytm MKII");
    assert_eq!(info.hardware, ["Elektron Analog Rytm MKII"]);
    assert_eq!(info.details["Notes"], "3");
    assert_eq!(info.details["Stored plugin states"], "2");
    assert!(info.can_extract_midi && info.can_extract_presets);
}

#[test]
fn plugin_settings_cut_off_the_end_of_the_file_are_warned_about() {
    let path = bitwig_project(&test_dir("bitwig-read-zip-cut"), "Loop Idea");
    let raw = std::fs::read(&path).expect("read the file");
    // A save interrupted while Bitwig wrote the plugin settings: the zip is cut short, or gone (the file ends where
    // the header says it starts).
    let zip_at = usize::from_str_radix(std::str::from_utf8(&raw[24..40]).unwrap(), 16).unwrap();
    for end in [raw.len() - 30, raw.len() - 300.min(raw.len() / 4), zip_at] {
        let info = bitwig::read_from(&raw[..end], &path);
        assert!(info.warnings.contains(&bitwig::ZIP_DAMAGED.to_owned()), "{end}: {:?}", info.warnings);
        assert_eq!((info.confidence, info.can_extract_presets), (Confidence::Partial, false), "{end}");
    }
    assert!(bitwig::read_from(&raw, &path).warnings.is_empty());
}

#[test]
fn uses_bitwigs_display_names_for_tracks() {
    let path = bitwig_project(&test_dir("bitwig-read-tracks"), "Loop Idea");
    assert_eq!(bitwig::read(&path).expect("read").tracks, ["Keys Display", "FX 1"]);
}

#[test]
fn finds_samples() {
    let path = bitwig_project(&test_dir("bitwig-read-samples"), "Loop Idea");
    let samples = bitwig::read(&path).expect("read").samples;
    assert!(samples.contains(&r"D:\Splice\Snare 808.wav".to_owned()));
    for end in ["Kick 01.wav", "Pad.multisample", "Recorded Bass.wav"] {
        assert!(samples.iter().any(|s| s.ends_with(end)), "{end} in {samples:?}");
    }
}

#[test]
fn extracts_note_clips() {
    let path = bitwig_project(&test_dir("bitwig-read-midi"), "Loop Idea");
    let clips = decoded(&path).midi();
    assert_eq!(clips.len(), 1);
    let mut clip = clips[0].clone();
    assert_eq!((clip.name.as_str(), clip.ppq), ("Keys Display 1", 960));
    let notes = clip.track("Keys Display").clone();
    assert_eq!(notes, [note(0, 960, 60, 0.5), note(1440, 480, 60, 1.0), note(1920, 960, 64, 0.8)]);
    // As MIDI 1.0 velocities, what the C# app gives.
    assert_eq!(notes.iter().map(NoteEvent::velocity7).collect::<Vec<_>>(), [64, 127, 102]);
}

/// The whole-app review of 26 Nov, CX-1: a note muted in a clip isn't one of its notes, as in FL Studio's reader.
#[test]
fn a_muted_note_is_left_out_of_its_clip() {
    let mut doc = bitwig::decode(bitwig_project_bytes()).expect("a Bitwig file");
    let notes: Vec<bitwig::ObjId> =
        (0..doc.objects.len() as u32).map(bitwig::ObjId).filter(|&o| doc.obj(o).class == 0x66).collect();
    assert_eq!(notes.len(), 3);
    // The second note (on beat 1.5) muted, as Bitwig writes it; the third said not to be.
    doc.obj_mut(notes[1]).set(0x10f8, bitwig::Value::Bool(1));
    doc.obj_mut(notes[2]).set(0x10f8, bitwig::Value::Bool(0));
    let clips = Project::new(doc).midi();
    let mut clip = clips[0].clone();
    assert_eq!(clip.track("Keys Display").clone(), [note(0, 960, 60, 0.5), note(1920, 960, 64, 0.8)]);
}

#[test]
fn extracts_plugin_states_named_by_track() {
    let path = bitwig_project(&test_dir("bitwig-read-presets"), "Loop Idea");
    let presets = decoded(&path).presets();
    let by_plugin: HashMap<&str, _> = presets.iter().map(|p| (p.plugin.as_str(), p)).collect();
    let keys = by_plugin["Keyscape"];
    assert_eq!((keys.name.as_str(), &*keys.extension), ("Keys Display - Keyscape", ".vstpreset"));
    assert_eq!(keys.data, b"VST3 keys state");
    let limiter = by_plugin["FabFilter Pro-L 2"];
    assert_eq!(limiter.name, "Master - FabFilter Pro-L 2");
    // What each plugin is, from its device (here by its category: Synth, Dynamics).
    assert_eq!((keys.kind, limiter.kind), (PluginKind::Instrument, PluginKind::Effect));
}

/// A clip and a plugin say which track they're on by its number, so two tracks of the same name can be told apart.
#[test]
fn a_clip_and_a_plugin_on_one_track_have_its_number() {
    let path = bitwig_project(&test_dir("bitwig-read-tracks"), "Loop Idea");
    let project = decoded(&path);
    let clips = project.midi_on_tracks();
    let on = clips[0].0.clone().expect("the clip is on a track");
    assert_eq!(on.name, "Keys Display");
    let presets = project.presets_on_tracks();
    let track = |plugin: &str| presets.iter().find(|(_, p)| p.plugin == plugin).and_then(|(on, _)| on.clone());
    assert_eq!(track("Keyscape"), Some(on.clone()));
    let master = track("FabFilter Pro-L 2").expect("the limiter is on the master");
    assert_eq!(master.name, "Master");
    assert_ne!(master.number, on.number);
    // The same clips and presets as without the tracks.
    assert_eq!(clips.into_iter().map(|(_, c)| c).collect::<Vec<_>>(), project.midi());
    assert_eq!(presets.into_iter().map(|(_, p)| p).collect::<Vec<_>>(), project.presets());
}

#[test]
fn falls_back_to_a_text_scan_when_the_file_cant_be_decoded() {
    let path = bitwig_undecodable(&test_dir("bitwig-read-scan"), "Loop Idea");
    let info = bitwig::read(&path).expect("read");
    assert_eq!(info.confidence, Confidence::Heuristic);
    assert_eq!(info.version, "5.2.4");
    let names: Vec<&str> = info.plugins.iter().map(|p| p.name.as_str()).collect();
    for name in ["Polymer", "Delay+", "Valhalla Room", "Analog Rytm MKII"] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
    // Not installed, so plain text isn't trusted as a plugin.
    assert!(!names.contains(&"Serum"));
    // From the compressed section.
    assert!(info.samples.contains(&r"D:\Splice\Snare 808.wav".to_owned()));
    assert!(info.samples.iter().any(|s| s.ends_with("Recorded Bass.wav")));
    // What the text scan reads next to a path doesn't stick to it, and bare names aren't files.
    assert!(info.samples.contains(&r"F:\Bitwig Studio\Projects\Loop Idea\recordings\Syntakt 2-1.wav".to_owned()));
    let recorded = path.parent().expect("a folder").join("recordings").join("Untitled Project [0m27s-1m22s].wav");
    assert!(info.samples.contains(&recorded.to_string_lossy().into_owned()), "{:?}", info.samples);
    assert!(!info.samples.iter().any(|s| s.contains("BASSDRUM")));
    assert!(info.samples.iter().all(|s| s.starts_with("D:") || s.starts_with("F:") || Path::new(s).is_absolute()));
    assert!(!info.can_extract_midi);
    assert!(decoded(&path).midi().is_empty());

    let project = decoded(&path);
    let known = bitwig::read_project(Some(&project), &project.doc.raw, &path, &|s| s.eq_ignore_ascii_case("Serum"));
    assert!(known.plugins.iter().any(|p| p.name == "Serum"));
}

#[test]
fn the_text_scan_reads_network_and_accented_paths_whole_and_counts_collected_files_once() {
    // The metadata reads but the body doesn't (a value of a kind this app doesn't know, as 6.1's lists of doubles
    // were).
    let [accented, network, cyrillic, japanese] = SCANNED_PATHS;
    let dir = test_dir("bitwig-read-scan-paths").join("Song");
    std::fs::create_dir_all(&dir).expect("make the folder");
    let path = dir.join("Song.bwproject");
    let bytes = bitwig_scan_paths_bytes();
    std::fs::write(&path, bytes).expect("write");

    let info = bitwig::read(&path).expect("read");
    assert_eq!(info.confidence, Confidence::Heuristic);
    // The recording collected into the project counts once, as its copy there, not again where it was recorded.
    let copy = dir.join("recordings").join("BD 1-2.wav").to_string_lossy().into_owned();
    let expected = [copy.as_str(), network, r"F:\Samples\Drums\Kick 01.wav", accented, cyrillic, japanese];
    assert_eq!(sorted(info.samples), sorted(expected.map(String::from).to_vec()));

    // The same recording in another project's folder may be played from there, which the text scan can't tell: it's
    // listed beside the project's own copy, so Space keeps it (FLBW#1, Dec 2026).
    let (own, other) = (br"Projects\Song\recordings", br"Projects\Gong\recordings");
    let mut bytes = bitwig_scan_paths_bytes();
    let at = bytes.windows(own.len()).position(|w| w == own).expect("where it was recorded");
    bytes[at..at + own.len()].copy_from_slice(other);
    std::fs::write(&path, bytes).expect("write");
    let info = bitwig::read(&path).expect("read");
    let gong = r"F:\Bitwig Studio\Projects\Gong\recordings\BD 1-2.wav";
    assert!(info.samples.iter().any(|s| s == gong) && info.samples.contains(&copy), "{:?}", info.samples);
    assert_eq!(info.samples.len(), expected.len() + 1);
}

#[test]
fn a_file_collected_into_the_project_hides_only_its_own_original() {
    for decodable in [true, false] {
        // Kick-01 and Snare (as "Snare-2", the name being taken) were collected into the project; Kick-02 from the
        // same pack wasn't, so it's still listed where it is.
        let dir = test_dir(&format!("bitwig-read-collected-{decodable}")).join("Song");
        std::fs::create_dir_all(&dir).expect("make the folder");
        let path = dir.join("Song.bwproject");
        let bytes = bitwig_collected_bytes(decodable);
        std::fs::write(&path, bytes).expect("write");

        let info = bitwig::read(&path).expect("read");
        let confidence = if decodable { Confidence::Partial } else { Confidence::Heuristic };
        assert_eq!(info.confidence, confidence);
        let in_project = |name: &str| dir.join("samples").join(name).to_string_lossy().into_owned();
        let expected = vec![in_project("Kick-01.wav"), in_project("Snare-2.wav"), r"D:\Packs\Drums\Kick-02.wav".into()];
        assert_eq!(sorted(info.samples), sorted(expected), "decodable: {decodable}");
    }
}

#[test]
fn survives_files_cut_short() {
    let bytes = bitwig_project_bytes();
    let path = test_dir("bitwig-read-cut").join("cut.bwproject");
    std::fs::write(&path, &bytes[..bytes.len() / 2]).expect("write");
    let info = bitwig::read(&path).expect("read");
    assert_eq!(info.confidence, Confidence::Heuristic);
    assert_eq!(info.version, "5.2.4");
}

#[test]
fn a_file_that_isnt_bitwigs_is_scanned_and_says_so() {
    let path = test_dir("bitwig-read-not").join("not.bwproject");
    std::fs::write(&path, b"Polymer\0\0C:\\Samples\\Kick.wav\0").expect("write");
    let info = bitwig::read(&path).expect("read");
    assert_eq!(info.confidence, Confidence::Heuristic);
    assert!(info.warnings[0].contains("doesn't start with Bitwig's header"));
    assert_eq!(info.samples, [r"C:\Samples\Kick.wav"]);
    assert_eq!(info.plugins[0].name, "Polymer");
}

#[cfg(unix)]
#[test]
fn audio_in_a_linked_folder_beside_the_project_is_found_once_however_it_links_back() {
    let dir = test_dir("bitwig-read-linked");
    let path = bitwig_project(&dir, "Loop Idea");
    let library = dir.join("Sample library");
    std::fs::create_dir_all(&library).expect("make the folder");
    std::fs::write(library.join("Clap.wav"), [0]).expect("write a sample");
    let samples = dir.join("Loop Idea").join("samples");
    std::os::unix::fs::symlink(&library, samples.join("Library")).expect("link the library in");
    // A link back up, which would go round for ever.
    std::os::unix::fs::symlink(&samples, library.join("Back")).expect("link back");
    let found = bitwig::read(&path).expect("read").samples;
    assert_eq!(found.iter().filter(|s| s.ends_with("Clap.wav")).count(), 1, "{found:?}");
    assert_eq!(found.iter().filter(|s| s.ends_with("Recorded Bass.wav")).count(), 1, "{found:?}");
}

/// Adds a sample file (class 0x4a6) to a document's root, in the field `at`: its place inside the project (`inside`: ""
/// when the project keeps no copy, None for a save without the field), the full path it's found by, and one it was found
/// at before.
fn add_sample_file(
    doc: &mut bitwig::Document,
    name: &str,
    inside: Option<&str>,
    path: &str,
    before: &str,
    at: u32,
) -> bitwig::ObjId {
    use mo_formats::bitwig::{Field, Object, Slot, Text, Value};
    let text = |id: u32, t: &str| Field { id, value: Value::Str(Text::new(t)) };
    let root = doc.root.unwrap();
    let mut reference = Object::new(0x2a);
    reference.fields.push(text(0x3b, path));
    let reference = doc.add(reference);
    let mut old = Object::new(0x2a);
    old.fields.push(text(0x3b, before));
    let old = doc.add(old);
    let mut found = Object::new(0xc5a);
    found.fields.push(Field { id: 0xc5b, value: Value::List(vec![Slot::Obj(old)]) });
    let found = doc.add(found);
    let mut file = Object::new(0x4a6);
    file.fields.push(text(0x512, name));
    if let Some(inside) = inside {
        file.fields.push(text(0xd3a, inside));
    }
    file.fields.push(Field { id: 0xd3b, value: Value::Obj(Slot::Obj(reference)) });
    file.fields.push(Field { id: 0x15, value: Value::Obj(Slot::Obj(found)) });
    let file = doc.add(file);
    doc.objects[reference.0 as usize].parent = Some((file, 0xd3b));
    doc.objects[found.0 as usize].parent = Some((file, 0x15));
    doc.objects[old.0 as usize].parent = Some((found, 0xc5b));
    doc.objects[file.0 as usize].parent = Some((root, at));
    doc.obj_mut(root).fields.push(Field { id: at, value: Value::Obj(Slot::Obj(file)) });
    file
}

/// ZC#0 of the whole-app review of Dec 2026: a song that plays a sample from another project's folder says so, though it
/// keeps a file of its own by the same name. Hidden by its name, Space didn't know the sample was in use, and could
/// offer to bin it.
#[test]
fn a_sample_played_from_another_projects_folder_is_listed_beside_this_ones_own_of_the_same_name() {
    // The project keeps samples/Kick-01.wav and samples/Snare-2.wav of its own.
    let mut doc = bitwig::decode(bitwig_collected_bytes(true)).unwrap();
    let kick = r"K:\Bitwig Studio\Projects\Other Song\samples\Kick-01.wav";
    add_sample_file(&mut doc, "Kick-01.wav", Some(""), kick, r"D:\Before\Kick-01.wav", 0x7f20);
    // One with the name the project's own had before Bitwig added "-2" to it, and the very same name.
    let snare = r"K:\Bitwig Studio\Projects\Other Song\samples\Snare.wav";
    add_sample_file(&mut doc, "Snare.wav", Some(""), snare, r"D:\Before\Snare.wav", 0x7f21);
    let snare_2 = "/Users/someone/Bitwig Studio/Projects/Other Song/samples/SNARE-2.WAV";
    add_sample_file(&mut doc, "SNARE-2.WAV", Some(""), snare_2, r"D:\Before\Snare-2.wav", 0x7f22);
    // A place in the project that is a full path isn't one inside it.
    let odd = r"K:\Bitwig Studio\Projects\Third Song\recordings\Kick-01.wav";
    add_sample_file(&mut doc, "Kick-01.wav", Some(odd), odd, r"D:\Before\Kick-01.wav", 0x7f23);
    // The project's own: where it was copied from isn't played.
    add_sample_file(
        &mut doc,
        "Snare-2.wav",
        Some("samples/Snare-2.wav"),
        r"E:\Packs\Snare.wav",
        r"D:\Before\Snare.wav",
        0x7f24,
    );
    // A save without the field can't say, so the name decides, as it always did, but for one in another project's folder:
    // that one counts (FLBW#1 of the same review's second look). Not one in this project's own, on the drive it was on.
    add_sample_file(&mut doc, "Kick-01.wav", None, r"E:\Older\Kick-01.wav", r"D:\Before\Kick-01.wav", 0x7f25);
    let fourth = r"K:\Bitwig Studio\Projects\Fourth Song\samples\Kick-01.wav";
    add_sample_file(&mut doc, "Kick-01.wav", None, fourth, r"K:\Projects\Fifth Song\samples\Kick-01.wav", 0x7f26);
    add_sample_file(
        &mut doc,
        "Kick-01.wav",
        None,
        r"E:\Projects\song\samples\Kick-01.wav",
        r"D:\Before\Kick-01.wav",
        0x7f27,
    );

    let raw = bitwig::encode(&doc, None).unwrap();
    let info = bitwig::read_from(&raw, Path::new("/nowhere/Song/Song.bwproject"));
    assert_eq!(info.confidence, Confidence::Partial);
    let expected = [
        "/nowhere/Song/samples/Kick-01.wav",
        "/nowhere/Song/samples/Snare-2.wav",
        r"D:\Packs\Drums\Kick-02.wav",
        kick,
        snare,
        snare_2,
        odd,
        fourth,
    ];
    // Windows puts its own drive before a path like the project's.
    let plain = |s: String| s.find("nowhere").map_or(s.clone(), |at| format!("/{}", s[at..].replace('\\', "/")));
    assert_eq!(
        sorted(info.samples.into_iter().map(plain).collect()),
        sorted(expected.iter().map(|s| (*s).to_owned()).collect())
    );
}

/// The same when Bitwig defines a sample's file reference somewhere else and only points to it from the sample file.
#[test]
fn a_sample_from_outside_is_listed_when_its_file_reference_is_defined_elsewhere() {
    use mo_formats::bitwig::{Slot, Value};
    let mut doc = bitwig::decode(bitwig_collected_bytes(true)).unwrap();
    // The document's own D:\Packs\Drums\Kick-01.wav, which its name hides (Kick-01 was collected).
    let kick = r"D:\Packs\Drums\Kick-01.wav";
    let of = |doc: &bitwig::Document| {
        bitwig::read_from(&bitwig::encode(doc, None).unwrap(), Path::new("/nowhere/Song/Song.bwproject")).samples
    };
    assert!(!of(&doc).iter().any(|s| s == kick));
    let known = (0..doc.objects.len() as u32)
        .map(bitwig::ObjId)
        .find(|&o| doc.obj(o).class == 0x2a && doc.obj(o).str(0x3b) == kick)
        .unwrap();
    let file = add_sample_file(&mut doc, "Kick-01.wav", Some(""), "unused", r"D:\Before\Kick-01.wav", 0x7f20);
    doc.obj_mut(file).set(0xd3b, Value::Obj(Slot::Obj(known)));
    let samples = of(&doc);
    assert_eq!(samples.iter().filter(|s| *s == kick).count(), 1, "{samples:?}");
}

/// A plugin names its own category, so what it is goes by the kind Bitwig saves with it, where there is one (ZF#5).
#[test]
fn a_plugin_with_a_category_of_its_own_is_listed_as_what_bitwig_says_it_is() {
    use mo_formats::PluginKind;
    use mo_formats::bitwig::{Text, Value};
    let kind_of = |kind: Option<u8>, category: &str| {
        let mut doc = bitwig::decode(bitwig_template(Template::default())).unwrap();
        for o in (0..doc.objects.len() as u32).map(bitwig::ObjId) {
            if doc.obj(o).str(0x9a) == "Serum 2" {
                doc.obj_mut(o).set(0x9c, Value::Str(Text::new(category)));
                match kind {
                    Some(kind) => doc.obj_mut(o).set(0x9d, Value::U8(kind)),
                    None => doc.obj_mut(o).fields.retain(|f| f.id != 0x9d),
                }
            }
        }
        let zip = doc.zip().map(<[u8]>::to_vec);
        let raw = bitwig::encode(&doc, zip.as_deref()).unwrap();
        let info = bitwig::read_from(&raw, Path::new("/nowhere/Song/Song.bwproject"));
        info.plugins.iter().find(|p| p.name == "Serum 2").unwrap().kind
    };
    assert_eq!(kind_of(Some(2), "Generator"), PluginKind::Instrument);
    assert_eq!(kind_of(Some(0), "Synth"), PluginKind::Effect);
    assert_eq!(kind_of(Some(1), "Generator"), PluginKind::NoteEffect);
    // An older save has no kind: its category says it, or it's an effect.
    assert_eq!(kind_of(None, "Synth"), PluginKind::Instrument);
    assert_eq!(kind_of(None, "Generator"), PluginKind::Effect);
}

/// A multisample a sample file finds outside the project by its full path (not collected, so not in `used_files`)
/// is one of the save's samples; a path it was found at before isn't (the whole-app review of 19 Nov, FS-5).
#[test]
fn a_multisample_found_outside_the_project_by_its_full_path_is_one_of_its_samples() {
    let mut doc = bitwig::decode(bitwig_template(Template::default())).unwrap();
    let mut sample = |name: &str, inside: Option<&str>, path: &str, before: &str, at: u32| {
        add_sample_file(&mut doc, name, inside, path, before, at);
    };
    let other = r"K:\Bitwig Studio\Projects\Facebook Garage\multi-samples\Snare 5 Select.multisample";
    sample("Snare 5 Select.multisample", Some(""), other, r"D:\Library\Snare 5 Select.multisample", 0x7f20);
    // One inside the project is the project's own (in `used_files` when Bitwig collected it).
    sample(
        "Kick.multisample",
        Some("multi-samples/Kick.multisample"),
        r"I:\Old\Kick.multisample",
        r"D:\Old.multisample",
        0x7f21,
    );
    // A save without the field (from an older Bitwig, perhaps): outside unless it's in this project's own multi-samples
    // folder by name (saved when the drive had another letter).
    let older = r"K:\Bitwig Studio\Projects\Facebook Garage\multi-samples\Bass.multisample";
    sample("Bass.multisample", None, older, r"D:\Old.multisample", 0x7f22);
    let own = r"I:\Projects\Jazzy Garage\multi-samples\Pad.multisample";
    sample("Pad.multisample", None, own, r"D:\Old.multisample", 0x7f23);
    let zip = doc.zip().map(<[u8]>::to_vec);
    let raw = bitwig::encode(&doc, zip.as_deref()).unwrap();
    let info = bitwig::read_from(&raw, Path::new(r"K:\Bitwig Studio\Projects\jazzy garage\jazzy garage 14.bwproject"));
    assert!(info.samples.iter().any(|s| s == other), "{:?}", info.samples);
    assert!(info.samples.iter().any(|s| s == older), "{:?}", info.samples);
    for not in ["D:\\Library", "I:\\Old\\Kick", "D:\\Old", "I:\\Projects"] {
        assert!(!info.samples.iter().any(|s| s.starts_with(not)), "{not}: {:?}", info.samples);
    }
}

/// Where a save says each file in its own folder was copied from: the full path in the file reference of a sample
/// file with a place inside the project (Solomon's Nuero garage 7, 26 Nov 2026: "samples/Air Trumpets-2.wav" from
/// Loopmasters Khords). Not one outside the project, not a path it was found at before, not a path that isn't full.
#[test]
fn a_save_says_where_each_copy_in_its_folder_was_copied_from() {
    use mo_formats::bitwig::{Field, Object, Slot, Text, Value};
    let mut doc = bitwig::decode(bitwig_template(Template::default())).unwrap();
    let text = |id: u32, t: &str| Field { id, value: Value::Str(Text::new(t)) };
    let root = doc.root.unwrap();
    let mut sample = |inside: &str, path: &str, at: u32| {
        let mut reference = Object::new(0x2a);
        reference.fields.push(text(0x3b, path));
        let reference = doc.add(reference);
        let mut old = Object::new(0x2a);
        old.fields.push(text(0x3b, r"I:\Bitwig Studio\Projects\Nuero garage\samples\Old-2.wav"));
        let old = doc.add(old);
        let mut found = Object::new(0x2b4);
        found.fields.push(Field { id: 0xc5b, value: Value::List(vec![Slot::Obj(old)]) });
        let found = doc.add(found);
        let mut file = Object::new(0x4a6);
        file.fields.push(text(0x512, "x.wav"));
        file.fields.push(text(0xd3a, inside));
        file.fields.push(Field { id: 0xd3b, value: Value::Obj(Slot::Obj(reference)) });
        file.fields.push(Field { id: 0x15, value: Value::Obj(Slot::Obj(found)) });
        let file = doc.add(file);
        doc.objects[reference.0 as usize].parent = Some((file, 0xd3b));
        doc.objects[found.0 as usize].parent = Some((file, 0x15));
        doc.objects[old.0 as usize].parent = Some((found, 0xc5b));
        doc.objects[file.0 as usize].parent = Some((root, at));
        doc.obj_mut(root).fields.push(Field { id: at, value: Value::Obj(Slot::Obj(file)) });
    };
    let khords = r"C:\ProgramData\Loopmasters\Khords\Packs\Ambient Textures\Samples\Minor Feel\Air Trumpets.wav";
    sample("samples/Air Trumpets-2.wav", khords, 0x7f20);
    // The same file used twice is said once.
    sample("samples/Air Trumpets-2.wav", khords, 0x7f21);
    // Outside the project: nothing in its folder.
    sample("", r"D:\Pack\Kick.wav", 0x7f22);
    // A path that isn't full says nothing about where it came from.
    sample("samples/Snare-2.wav", "Snare.wav", 0x7f23);
    let zip = doc.zip().map(<[u8]>::to_vec);
    let raw = bitwig::encode(&doc, zip.as_deref()).unwrap();
    let back = bitwig::decode(raw).unwrap();
    assert_eq!(bitwig::copied_from(&back), vec![("samples/Air Trumpets-2.wav".to_owned(), khords.to_owned())]);
}
