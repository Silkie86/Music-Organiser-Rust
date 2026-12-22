//! A song from any DAW the app reads, as a new project for another DAW: its arrangement (tempo, time signature,
//! markers, tracks, notes, audio clips) as the readers give it, written by that DAW's writer in `mo-formats`.
//!
//! Safety, the same as every export: the song is only read. The new project goes in the export folder under a name no
//! file has yet ("Name", then "Name (2)"...). It's written under a temporary name first, read back from the disk with
//! the app's own reader and checked (every note and every audio clip there), and only then given its name, in a way
//! that fails when a file has that name ([`crate::save`]). A copy that doesn't check out is taken away again, so a
//! half-written or wrong file is never left behind. Nothing is ever written over.

use std::path::{Path, PathBuf};

use mo_formats::arrangement::{self, Arrangement};
use mo_formats::paths;

use crate::save::{LONGEST_FILE_NAME, cut, safe_file_name, save_checked_new};

/// A DAW the app writes new projects for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Daw {
    FlStudio,
    StudioOne,
    AbletonLive,
}

impl Daw {
    /// Its name, as the library names its saves.
    pub fn name(self) -> &'static str {
        match self {
            Daw::FlStudio => mo_formats::fl::DAW,
            Daw::StudioOne => mo_formats::studio_one::DAW,
            Daw::AbletonLive => mo_formats::ableton::DAW,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Daw::FlStudio => "flp",
            Daw::StudioOne => "song",
            Daw::AbletonLive => "als",
        }
    }

    /// Whether `project` is already this DAW's (there's nothing to convert).
    pub fn owns(self, project: &Path) -> bool {
        project.extension().is_some_and(|e| e.eq_ignore_ascii_case(self.extension()))
    }

    /// The song as a project for this DAW, to go in `folder`; what couldn't go across; and the notes and audio clips
    /// it must read back with, as its writer counted them: fewer than the song's own where something is left out on
    /// purpose, which is said (FL Studio holds 500 tracks and 999 patterns; Studio One's other takes don't go to Live).
    fn write(self, song: &Arrangement, title: &str, folder: &Path) -> (Vec<u8>, Vec<String>, (usize, usize)) {
        // What Studio One and Live keep about each audio file, from its header, when it's on this computer.
        let format = |path: &str| {
            crate::sample::format_of(Path::new(path)).map(|(rate, channels, seconds)| {
                mo_formats::studio_one::write::SampleFormat { rate, channels, seconds }
            })
        };
        match self {
            Daw::FlStudio => {
                let w = mo_formats::fl::write::write(song, title, delphi_now());
                (w.bytes, w.left_out, (w.notes, w.audio))
            }
            Daw::StudioOne => {
                let w = mo_formats::studio_one::write::write(song, title, &format);
                (w.bytes, w.left_out, (w.notes, w.audio))
            }
            // A set has no title of its own: its file's name is its name.
            Daw::AbletonLive => {
                let w = mo_formats::ableton::write::write(song, &format, Some(&folder.to_string_lossy()));
                (w.bytes, w.left_out, (w.notes, w.audio))
            }
        }
    }

    /// Whether a copy for it holds a track's other takes, muted ([`arrangement::PreviewLane::layer`]): the Studio One
    /// and Live writers leave them out.
    fn keeps_takes(self) -> bool {
        self == Daw::FlStudio
    }
}

/// A new project written.
#[derive(Clone, Debug, PartialEq)]
pub struct Exported {
    pub file: PathBuf,
    /// What of the song couldn't go across, in plain words.
    pub left_out: Vec<String>,
    /// What the card says.
    pub message: String,
}

/// Where a project's copy for `daw` goes: `<export root>/<song>/<DAW>/<name>.<ending>`.
pub fn file_for(project: &Path, export_root: &Path, daw: Daw, name: &str) -> PathBuf {
    let song = safe_file_name(paths::stem(&project.to_string_lossy()));
    export_root.join(song).join(daw.name()).join(format!("{}.{}", safe_file_name(name), daw.extension()))
}

/// The names a copy may have: the song's own, then "Name (2)", "Name (3)"... A long name is shortened to leave room
/// for the number, so each number is its own file.
fn names(stem: &str) -> impl Iterator<Item = String> + '_ {
    (1..1000).map(move |n| {
        if n == 1 {
            safe_file_name(stem)
        } else {
            let number = format!(" ({n})");
            format!("{}{number}", cut(stem, LONGEST_FILE_NAME - number.len()))
        }
    })
}

/// Reads `project` and writes it as a new project for `daw` in the export folder, never over a file that's there.
/// `find` says where a sample the song names is on this computer (it may have moved, or be named from the song's
/// folder): the new project names the file there. Reads and writes the disk: never on the window's thread.
pub fn copy_for(
    project: &Path,
    export_root: &Path,
    daw: Daw,
    find: &dyn Fn(&str) -> Option<String>,
) -> Result<Exported, String> {
    if daw.owns(project) {
        return Err(format!("This is already a {} project.", daw.name()));
    }
    let raw = std::fs::read(project).map_err(|e| format!("Couldn't read the song: {e}"))?;
    let mut views = arrangement::read_bytes(project, &raw);
    // The first view, unless it holds no notes or audio and another does: an FL song played in pattern mode has no
    // patterns in its playlist (an automation clip may be there on its own), and its second view lays its patterns out
    // one after another, as it opens in Bitwig (1,743 of Solomon's FL saves in the real-song test of 27 Nov 2026
    // couldn't be copied before). Muted notes count: a song whose channels are all switched off is still copied.
    let plays =
        |v: &Arrangement| v.lanes.iter().flat_map(|l| &l.clips).any(|c| !c.notes.is_empty() || !c.audio.is_empty());
    let chosen = if views.first().is_some_and(plays) { 0 } else { views.iter().position(plays).unwrap_or(0) };
    // One whose playlist couldn't be read isn't empty: its own notes say why its patterns are laid out in a row.
    let unread = |v: &&Arrangement| v.notes.iter().any(|n| n == mo_formats::fl::song::PLAYLIST_UNREAD);
    let first_view = views.first().filter(|v| !unread(v)).map(|v| v.view);
    if views.is_empty() {
        return Err("The app can't read this kind of project's arrangement.".into());
    }
    let mut song = views.swap_remove(chosen);
    let why_not_first = first_view
        .filter(|_| chosen > 0)
        .map(|first| format!("The song's {first} is empty, so the copy is laid out \"{}\".", song.view));
    if song.lanes.is_empty() && !song.notes.is_empty() {
        return Err(song.notes.join(" "));
    }
    let missing = find_samples(&mut song, daw, find);
    let stem = paths::stem(&project.to_string_lossy()).to_owned();
    let folder = file_for(project, export_root, daw, &stem).parent().map(Path::to_path_buf).unwrap_or_default();
    let (bytes, mut left_out, wanted) = daw.write(&song, &stem, &folder);
    if bytes.is_empty() {
        return Err("The new project couldn't be put together.".into());
    }
    if !missing.is_empty() {
        left_out.push(format!(
            "Samples not found on this computer (the copy names them as the song does): {}.",
            missing.join(", ")
        ));
    }
    // Read back as the app reads that DAW's projects, from the disk: every note and audio clip written must be there.
    let check = |file: &Path, written: &[u8]| -> Option<String> {
        let back = arrangement::read_bytes(file, written);
        match back.first() {
            None => Some("it didn't read back".into()),
            Some(a) if a.notes.iter().any(|n| n.contains("couldn't be read")) => Some("it didn't read back".into()),
            Some(a) if counts(a) != wanted => Some("it didn't read back as it was written".into()),
            Some(_) => None,
        }
    };
    for name in names(&stem) {
        let file = file_for(project, export_root, daw, &name);
        if file.exists() {
            continue;
        }
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(|e| format!("Couldn't make {}: {e}", folder.display()))?;
        }
        // False when the name was taken while this saved (a second press, another program): the next name is tried.
        if save_checked_new(&file, &bytes, |b| check(&file, b))? {
            let mut message = format!("Saved a copy for {} as {}.", daw.name(), file.display());
            // The only layout the app writes a set in: an older Live says it can't open it, but not why.
            if daw == Daw::AbletonLive {
                message.push_str(" It's a Live 12 set: Live 11 and older can't open it.");
            }
            // Why the copy is laid out as it is, before what didn't go across.
            if let Some(why) = &why_not_first {
                message.push(' ');
                message.push_str(why);
            }
            if !left_out.is_empty() {
                message.push_str(" Not carried over: ");
                message.push_str(&left_out.join(" "));
            }
            return Ok(Exported { file, left_out, message });
        }
    }
    Err("Every name for the copy is taken.".into())
}

/// The song's notes that play and its audio clips, as a written copy must keep them.
fn counts(song: &Arrangement) -> (usize, usize) {
    (song.note_count(), song.audio_count())
}

/// Points each audio clip `daw`'s copy will hold at its sample where it is on this computer; the samples that aren't
/// anywhere, by name.
fn find_samples(song: &mut Arrangement, daw: Daw, find: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    let lanes = song.lanes.iter_mut().filter(|l| daw.keeps_takes() || !l.layer);
    for part in lanes.flat_map(|l| &mut l.clips).flat_map(|c| &mut c.audio) {
        match find(&part.path) {
            Some(found) => part.path = found,
            None => {
                let name = paths::file_name(&part.path).to_owned();
                if !missing.contains(&name) {
                    missing.push(name);
                }
            }
        }
    }
    missing
}

/// Now as FL Studio's dates count: days since 30 December 1899, in the computer's own time (as FL dates a project).
fn delphi_now() -> f64 {
    let now = chrono::Local::now();
    let seconds = now.timestamp() as f64 + f64::from(now.timestamp_subsec_millis()) / 1000.0;
    let local = seconds + f64::from(now.offset().local_minus_utc());
    // 1 January 1970 is day 25569.
    25_569.0 + local / 86_400.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mo-convert-export-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Every sample where the song names it.
    fn as_named(sample: &str) -> Option<String> {
        Some(sample.to_owned())
    }

    #[test]
    fn a_file_thats_there_is_never_written_over() {
        let d = dir("not-over");
        let song = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mo-formats/tests/fixtures/recipe/studio-one/MO Recipe 02 notes.song");
        let root = d.join("Exports");
        let there = file_for(&song, &root, Daw::FlStudio, "MO Recipe 02 notes");
        std::fs::create_dir_all(there.parent().unwrap()).unwrap();
        std::fs::write(&there, b"mine").unwrap();
        let copy = copy_for(&song, &root, Daw::FlStudio, &as_named).unwrap();
        assert_eq!(copy.file.file_name().unwrap(), "MO Recipe 02 notes (2).flp");
        assert_eq!(std::fs::read(&there).unwrap(), b"mine");
        // Nothing of the save's temporary name is left.
        let left: Vec<_> =
            std::fs::read_dir(there.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }

    #[test]
    fn a_long_name_is_shortened_to_leave_room_for_its_number() {
        let long = "x".repeat(200);
        let all: Vec<String> = names(&long).take(3).collect();
        assert_eq!(all[0].chars().count(), LONGEST_FILE_NAME);
        assert!(all[1].ends_with(" (2)") && all[1].chars().count() == LONGEST_FILE_NAME);
        assert_ne!(all[1], all[2]);
    }

    #[test]
    fn a_sample_found_elsewhere_is_named_where_it_is_and_one_found_nowhere_is_said() {
        let d = dir("samples");
        let song = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mo-formats/tests/fixtures/recipe/studio-one/MO Recipe 04 audio clip.song");
        let nowhere = copy_for(&song, &d, Daw::FlStudio, &|_| None).unwrap();
        assert!(nowhere.left_out.iter().any(|l| l.starts_with("Samples not found")), "{:?}", nowhere.left_out);
        let found = copy_for(&song, &d, Daw::FlStudio, &|_| Some(r"D:\Found\Loop.wav".to_owned())).unwrap();
        assert!(!found.left_out.iter().any(|l| l.starts_with("Samples not found")));
        let info = mo_formats::fl::read_bytes(&std::fs::read(&found.file).unwrap());
        assert!(
            !info.samples.is_empty() && info.samples.iter().all(|s| s == r"D:\Found\Loop.wav"),
            "{:?}",
            info.samples
        );
    }

    /// The whole-app review of Dec 2026, WR-1: a copy past what FL Studio holds was checked against the whole song, so
    /// every one was turned down.
    #[test]
    fn a_song_with_more_tracks_than_fl_studio_holds_is_copied_without_the_rest_and_says_so() {
        use mo_formats::arrangement::{LaneKind, PreviewClip, PreviewLane, PreviewNote, TimeSignature};
        let d = dir("past-fl");
        let lanes = (0..502u32)
            .map(|i| {
                let mut lane = PreviewLane::new(format!("Track {i}"), LaneKind::Instrument);
                let note = PreviewNote {
                    start: 0.0,
                    length: 1.0,
                    key: (i % 100) as u8,
                    velocity: 40_000,
                    muted: false,
                    step: false,
                    part: 0,
                };
                lane.clips = vec![PreviewClip { length: 4.0, notes: vec![note], ..PreviewClip::default() }];
                lane
            })
            .collect();
        let song = Arrangement {
            view: "too many tracks",
            tempo: 120.0,
            signature: TimeSignature::FOUR_FOUR,
            lanes,
            markers: Vec::new(),
            notes: Vec::new(),
        };
        let file = d.join("Big.als");
        std::fs::write(&file, mo_formats::ableton::write::write(&song, &|_| None, None).bytes).unwrap();
        assert_eq!(arrangement::read(&file).unwrap()[0].note_count(), 502);
        let copy = copy_for(&file, &d.join("Exports"), Daw::FlStudio, &as_named).unwrap();
        assert!(copy.message.contains("Tracks after the first 500"), "{}", copy.message);
        assert_eq!(arrangement::read(&copy.file).unwrap()[0].note_count(), 500);
        let _ = std::fs::remove_dir_all(d);
    }

    /// A Studio One song whose one audio track has two takes, each playing a sample of its own.
    fn two_take_song(dir: &Path) -> PathBuf {
        use mo_formats::arrangement::{AudioPart, LaneKind, PreviewClip, PreviewLane, TimeSignature};
        let part = |path: &str| AudioPart {
            path: path.into(),
            length: 4.0,
            seconds_per_beat: Some(0.5),
            ..AudioPart::default()
        };
        let clip = |path: &str| PreviewClip { length: 4.0, audio: vec![part(path)], ..PreviewClip::default() };
        let mut vox = PreviewLane::new("Vox", LaneKind::Audio);
        vox.clips = vec![clip(r"C:\Takes\Keeper.wav"), PreviewClip { start: 8.0, ..clip(r"C:\Takes\First try.wav") }];
        let song = Arrangement {
            view: "one take",
            tempo: 120.0,
            signature: TimeSignature::FOUR_FOUR,
            lanes: vec![vox],
            markers: Vec::new(),
            notes: Vec::new(),
        };
        let bytes = mo_formats::studio_one::write::write(&song, "Takes", &|_| None).bytes;
        // Its second event is put in a layer of its own, as Studio One keeps a track's takes.
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&bytes[..])).unwrap();
        let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut data).unwrap();
            if name == "Song/song.xml" {
                let xml = String::from_utf8(data).unwrap();
                let second = xml.match_indices("<AudioEvent ").nth(1).unwrap().0;
                let ends = second + xml[second..].find("</List>").unwrap();
                let layered = format!(
                    "{}</List></Attributes><Attributes id=\"1\" layerName=\"First try\"><List x:id=\"Events\">{}</List>\
                     </Attributes></List>{}",
                    &xml[..second],
                    &xml[second..ends],
                    &xml[ends + "</List>".len()..]
                );
                let events = layered.find("<AudioEvent ").unwrap();
                let list = layered[..events].rfind("<List x:id=\"Events\">").unwrap();
                data = format!(
                    "{}<List x:id=\"Layers\"><Attributes id=\"0\">{}",
                    layered[..list]
                        .replace("mediaType=\"Audio\"", "layerCount=\"2\" activeLayer=\"0\" mediaType=\"Audio\""),
                    &layered[list..]
                )
                .into_bytes();
            }
            out.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut out, &data).unwrap();
        }
        let file = dir.join("Takes.song");
        std::fs::write(&file, out.finish().unwrap().into_inner()).unwrap();
        file
    }

    /// The whole-app review of 22 Dec, ZG-1: Live's copy leaves a track's other takes out on purpose, but was checked
    /// as if they were in it, so it was turned down every time.
    #[test]
    fn a_studio_one_song_with_two_takes_is_copied_to_live_without_the_one_that_doesnt_play() {
        let d = dir("takes");
        let file = two_take_song(&d);
        let song = arrangement::read(&file).unwrap().remove(0);
        let layers: Vec<(bool, usize)> = song
            .lanes
            .iter()
            .filter(|l| l.kind == mo_formats::arrangement::LaneKind::Audio)
            .map(|l| (l.layer, l.audio_count()))
            .collect();
        assert_eq!(layers, [(false, 1), (true, 1)]);
        let only_the_keeper = |sample: &str| sample.contains("Keeper").then(|| sample.to_owned());
        let copy = copy_for(&file, &d.join("Exports"), Daw::AbletonLive, &only_the_keeper).unwrap();
        assert_eq!(arrangement::read(&copy.file).unwrap()[0].audio_count(), 1);
        assert!(copy.message.contains("Takes that don't play"), "{}", copy.message);
        // The take's sample isn't in the copy, so it isn't one to miss.
        assert!(!copy.message.contains("Samples not found"), "{}", copy.message);
        // AB-6: an older Live can't open it, and doesn't say why.
        assert!(copy.message.contains("Live 11 and older can't open it"), "{}", copy.message);
        // FL's copy keeps the take, muted, so its sample is.
        let fl = copy_for(&file, &d.join("Exports"), Daw::FlStudio, &only_the_keeper).unwrap();
        assert_eq!(arrangement::read(&fl.file).unwrap()[0].audio_count(), 2);
        assert!(fl.message.contains("First try.wav") && !fl.message.contains("Live 11"), "{}", fl.message);
        let _ = std::fs::remove_dir_all(d);
    }

    /// Recipe save 02 with no playlist, or this one in its place: without one, FL plays its pattern in pattern mode.
    fn flp_with_playlist(dir: &Path, playlist: Option<&[u8]>) -> PathBuf {
        let raw = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../mo-formats/tests/fixtures/recipe/fl/MO Recipe 02 notes.flp"),
        )
        .unwrap();
        let flp = mo_formats::fl::events::load(&raw).unwrap();
        let mut body = Vec::new();
        for e in &flp.events {
            let data: &[u8] = match (e.id, playlist) {
                (mo_formats::fl::events::EV_PLAYLIST, None) => continue,
                (mo_formats::fl::events::EV_PLAYLIST, Some(other)) => other,
                _ => &e.data,
            };
            body.push(e.id);
            if e.id >= 192 {
                let mut n = data.len();
                while n >= 0x80 {
                    body.push((n & 0x7f) as u8 | 0x80);
                    n >>= 7;
                }
                body.push(n as u8);
            }
            body.extend_from_slice(data);
        }
        // The header as it was (FLhd, its 6 bytes, FLdt), then the events' new length.
        let mut out = raw[..18].to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        let file = dir.join("Pattern Mode.flp");
        std::fs::write(&file, out).unwrap();
        file
    }

    #[test]
    fn a_song_in_fls_pattern_mode_is_copied_as_it_opens_in_bitwig() {
        // 1,743 of Solomon's FL saves are played in pattern mode (real-song test, 27 Nov 2026): their playlist is
        // empty, so a copy from it had nothing in it and wasn't made.
        let d = dir("pattern-mode");
        let flp = flp_with_playlist(&d, None);
        let views = arrangement::read(&flp).unwrap();
        assert!(views[0].lanes.is_empty() && views[1].note_count() > 0, "{views:?}");
        let copy = copy_for(&flp, &d.join("Exports"), Daw::StudioOne, &as_named).unwrap();
        assert!(copy.message.contains("so the copy is laid out \"As it opens in Bitwig\""), "{}", copy.message);
        assert!(!copy.left_out.iter().any(|l| l.contains("laid out")), "{:?}", copy.left_out);
        let back = arrangement::read(&copy.file).unwrap().remove(0);
        assert_eq!(back.note_count(), views[1].note_count());
    }

    /// FLBW#4 of the Dec 2026 review's second look: a playlist the app can't read isn't called empty.
    #[test]
    fn a_song_whose_playlist_cant_be_read_isnt_said_to_have_an_empty_one() {
        let d = dir("playlist-unread");
        let flp = flp_with_playlist(&d, Some(&[7u8; 100]));
        let views = arrangement::read(&flp).unwrap();
        assert!(views[0].lanes.is_empty() && views[1].note_count() > 0, "{views:?}");
        let copy = copy_for(&flp, &d.join("Exports"), Daw::StudioOne, &as_named).unwrap();
        assert!(!copy.message.contains("is empty"), "{}", copy.message);
        assert_eq!(copy.message.matches(mo_formats::fl::song::PLAYLIST_UNREAD).count(), 1, "{}", copy.message);
        assert_eq!(arrangement::read(&copy.file).unwrap()[0].note_count(), views[1].note_count());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_studio_one_song_becomes_an_fl_project_beside_the_last_copy() {
        let d = dir("copy-for");
        let song = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mo-formats/tests/fixtures/recipe/studio-one/MO Recipe 02 notes.song");
        let root = d.join("Exports");
        let first = copy_for(&song, &root, Daw::FlStudio, &as_named).unwrap();
        assert_eq!(first.file, root.join("MO Recipe 02 notes").join("FL Studio").join("MO Recipe 02 notes.flp"));
        let second = copy_for(&song, &root, Daw::FlStudio, &as_named).unwrap();
        assert_eq!(second.file.file_name().unwrap(), "MO Recipe 02 notes (2).flp");
        let back = arrangement::read(&first.file).unwrap().remove(0);
        let original = arrangement::read(&song).unwrap().remove(0);
        assert_eq!(back.note_count(), original.note_count());
        assert!(back.note_count() > 0);
        assert!(
            copy_for(&first.file, &root, Daw::FlStudio, &as_named).is_err(),
            "an FL project isn't converted for FL"
        );
        // And the FL copy, as a Studio One song: the same notes again.
        let song_copy = copy_for(&first.file, &root, Daw::StudioOne, &as_named).unwrap();
        assert_eq!(song_copy.file.extension().unwrap(), "song");
        assert_eq!(arrangement::read(&song_copy.file).unwrap().remove(0).note_count(), original.note_count());
        // And as a Live set, which reads back the same too.
        let set = copy_for(&song, &root, Daw::AbletonLive, &as_named).unwrap();
        assert_eq!(set.file, root.join("MO Recipe 02 notes").join("Ableton Live").join("MO Recipe 02 notes.als"));
        assert_eq!(arrangement::read(&set.file).unwrap().remove(0).note_count(), original.note_count());
        assert!(
            copy_for(&set.file, &root, Daw::AbletonLive, &as_named).is_err(),
            "a Live set isn't converted for Live"
        );
    }

    #[test]
    fn a_bitwig_song_s_audio_goes_into_a_live_set_by_its_path_and_from_the_set_s_folder() {
        let d = dir("copy-for-live");
        let song = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mo-formats/tests/fixtures/recipe/bitwig/MO Recipe 12 gain and fades.bwproject");
        let root = d.join("Exports");
        let sample = d.join("Samples").join("Tone.wav");
        let found = sample.to_string_lossy().into_owned();
        let set = copy_for(&song, &root, Daw::AbletonLive, &|_| Some(found.clone())).unwrap();
        let back = arrangement::read(&set.file).unwrap().remove(0);
        let parts: Vec<_> = back.lanes.iter().flat_map(|l| &l.clips).flat_map(|c| &c.audio).collect();
        assert!(!parts.is_empty());
        assert!(parts.iter().all(|p| Path::new(&p.path) == sample), "{parts:?}");
        let mut xml = String::new();
        std::io::Read::read_to_string(
            &mut flate2::read::GzDecoder::new(&std::fs::read(&set.file).unwrap()[..]),
            &mut xml,
        )
        .unwrap();
        assert!(xml.contains("<RelativePath Value=\"../../../Samples/Tone.wav\" />"), "{xml}");
    }
}
