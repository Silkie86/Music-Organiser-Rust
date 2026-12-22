//! The whole page's list: the sounds in many songs' saves, and the preset files in preset folders, read over every
//! core of the current rayon pool (rule 21). Call these from the app's low-priority pool (`mo_app::background::on_pool`),
//! never on the window's thread: they ask the disk.
//!
//! Each save is read once, and its sounds' settings are let go as soon as it's listed (exporting reads it again). A
//! file that can't be read, or that trips a reader, is listed with what went wrong; it never stops the others.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use mo_formats::bitwig::Project;
use mo_formats::fl::events;
use mo_formats::fl::presets::extract_presets;
use mo_formats::fl::song::read_song;
use mo_formats::{PluginKind, paths};
use rayon::prelude::*;

use crate::files::{self, FileFormat, NotAPreset, PresetFile};
use crate::list::{self, SongPreset};
use crate::role::{Basis, Guess, Thresholds, name_clue};

/// The sounds in one save.
#[derive(Clone, Debug, PartialEq)]
pub struct SaveSounds {
    pub path: String,
    /// Its sounds, their settings let go.
    pub sounds: Vec<SongPreset>,
    /// Why it couldn't be read, when it couldn't.
    pub error: Option<String>,
    /// Something off about a save that was still read (an FL save cut short, or with a garbled header: rule 9).
    pub warning: Option<String>,
}

/// The DAW a save is for, by its extension: only FL Studio and Bitwig saves give their plugins' settings.
fn daw_of(path: &str) -> Option<&'static str> {
    let ext = paths::extension(path).trim_start_matches('.');
    if ext.eq_ignore_ascii_case("flp") {
        Some("FL Studio")
    } else if ext.eq_ignore_ascii_case("bwproject") {
        Some("Bitwig Studio")
    } else {
        None
    }
}

/// Reads one save's sounds. `None` for a save whose DAW's projects don't keep readable settings (Studio One).
pub fn read_save(path: &str, limits: &Thresholds) -> Option<SaveSounds> {
    daw_of(path)?;
    let failed =
        |error: String| SaveSounds { path: path.to_owned(), sounds: Vec::new(), error: Some(error), warning: None };
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) => return Some(failed(e.to_string())),
    };
    Some(match sounds_in(path, raw, limits) {
        Ok((mut sounds, warning)) => {
            sounds.iter_mut().for_each(SongPreset::forget_data);
            SaveSounds { path: path.to_owned(), sounds, error: None, warning: warning.map(str::to_owned) }
        }
        Err(e) => failed(e),
    })
}

/// A save's sounds from its bytes, their settings kept, with the warning for a save that was still read (an FL save cut
/// short: rule 9); or what went wrong. Exporting reads a save through this too, so it finds the sounds (and their
/// [`crate::list::place_keys`]) the page listed.
pub(crate) fn sounds_in(
    path: &str,
    raw: Vec<u8>,
    limits: &Thresholds,
) -> Result<(Vec<SongPreset>, Option<&'static str>), String> {
    let daw = daw_of(path).ok_or_else(|| "only FL Studio and Bitwig saves keep their plugins' settings".to_owned())?;
    // A reader that trips over a damaged file is caught here, as the library's scanner does.
    let read = mo_catch::catch(std::panic::AssertUnwindSafe(|| match daw {
        // As `list::read_fl`, keeping the reader's own words for a damaged save and its warning for one read on.
        "FL Studio" => match events::load(&raw) {
            Ok(flp) => Ok((list::from_fl(&read_song(&flp), extract_presets(&flp), limits), flp.warning)),
            Err(_) => Err(events::DAMAGED.to_owned()),
        },
        _ => match Project::open(raw) {
            // A body that didn't decode has no notes to read: its sounds are guessed from their names, and it says so.
            Ok(project) if project.doc.body_error.is_some() => {
                Ok((list::notes_unread(list::from_bitwig(&project, limits)), Some(list::NOTES_UNREAD)))
            }
            Ok(project) => Ok((list::from_bitwig(&project, limits), None)),
            Err(_) => Err("it isn't a Bitwig project that can be decoded".to_owned()),
        },
    }));
    read.unwrap_or_else(|_| Err("the reader stopped on something it didn't expect in this file".into()))
}

/// Reads many saves at once, in the order given; saves of other DAWs are left out.
pub fn read_saves(paths: &[String], limits: &Thresholds) -> Vec<SaveSounds> {
    paths.par_iter().filter_map(|p| read_save(p, limits)).collect()
}

/// A preset file found in a folder.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundPreset {
    pub path: String,
    pub file: Result<PresetFile, NotAPreset>,
}

/// How deep a preset folder is walked: preset libraries nest by maker, plugin, pack and category.
const DEEPEST: usize = 16;

/// Every preset file under `roots`, a level of folders at a time over every core, each file's header read. Folders
/// that are linked in are walked once, however they link back; folders starting with "." are skipped (Bitwig's
/// ".cache"); a root that isn't there is skipped. A file that trips its reader is listed with what went wrong; it
/// never stops the others.
pub fn find_preset_files(roots: &[PathBuf]) -> Vec<FoundPreset> {
    list_preset_files(roots).par_iter().map(|f| read_preset_file(f)).collect()
}

/// Every preset file under `roots`, in order, walked as [`find_preset_files`] walks; none is read.
pub fn list_preset_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    list_preset_files_and_unread(roots).0
}

/// [`list_preset_files`], and the folders under `roots` that couldn't be looked in: one that couldn't be read, and a
/// link to a folder that isn't there now (a folder moved to a drive that's away). What was kept from them is still
/// good: they aren't gone.
pub fn list_preset_files_and_unread(roots: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut level: Vec<PathBuf> = Vec::new();
    for r in roots {
        if r.is_dir() && seen.insert(real_path(r)) {
            level.push(r.clone());
        }
    }
    let mut files: Vec<PathBuf> = Vec::new();
    let mut unread: Vec<PathBuf> = Vec::new();
    for _ in 0..DEEPEST {
        if level.is_empty() {
            break;
        }
        let listed: Vec<_> = level.par_iter().map(|d| list_dir(d)).collect();
        level = Vec::new();
        for (dirs, found, away) in listed {
            files.extend(found);
            unread.extend(away);
            for (d, real) in dirs {
                if seen.insert(real) {
                    level.push(d);
                }
            }
        }
    }
    files.sort();
    (files, unread)
}

/// One preset file's header read, as [`find_preset_files`] reads each.
pub fn read_preset_file(f: &Path) -> FoundPreset {
    // A reader that trips over a damaged file is caught here, as `read_save` does.
    let read = mo_catch::catch(|| files::read(f));
    FoundPreset {
        path: f.to_string_lossy().into_owned(),
        file: match read {
            Ok(Ok(read)) => read,
            Ok(Err(e)) => Err(NotAPreset(e.to_string())),
            Err(_) => Err(NotAPreset("the reader stopped on something it didn't expect in this file".into())),
        },
    }
}

/// Where a folder really is, so a link back to one already walked isn't walked again.
fn real_path(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// A folder's folders (each with where it really is, worked out here on the pool rather than one at a time after)
/// and preset files. Names that aren't Unicode are left out, as the library's scanner does, so a listed path always
/// opens again.
/// Last, the folders that couldn't be looked in: this one when it can't be read, and links in it to nothing now.
fn list_dir(dir: &Path) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>, Vec<PathBuf>) {
    let (mut dirs, mut found, mut unread) = (Vec::new(), Vec::new(), Vec::new());
    let Ok(entries) = std::fs::read_dir(dir) else { return (dirs, found, vec![dir.to_path_buf()]) };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if path.to_str().is_none() {
            continue;
        }
        match entry.file_type() {
            Ok(t) if t.is_dir() || (t.is_symlink() && path.is_dir()) => {
                if !name.starts_with('.') {
                    let real = real_path(&path);
                    dirs.push((path, real));
                }
            }
            // A link to a folder (or a file) that isn't there now: a folder moved to a drive that's away, say.
            Ok(t) if t.is_symlink() && !path.exists() => unread.push(path),
            Ok(_) if FileFormat::of(name).is_some() => found.push(path),
            _ => {}
        }
    }
    (dirs, found, unread)
}

/// Where plugins and DAWs keep presets you saved, on this computer, that are there: the VST3 preset folders, and
/// Bitwig's (Documents\Bitwig Studio, as the C# app looks). `documents` is the Documents folder as the system says it
/// is (`mo_app::bitwig_convert::documents`): on Windows it may have been moved, to OneDrive or another drive.
pub fn default_folders(documents: Option<&Path>) -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let common = std::env::var_os("CommonProgramFiles").map(PathBuf::from);
    let mut out = usual_folders(std::env::consts::OS, documents, home.as_deref(), common.as_deref());
    out.retain(|p| p.is_dir());
    out
}

/// Where the preset folders are on this kind of system (`os`, as [`std::env::consts::OS`] says it), there or not. The
/// Documents folder in the home folder is looked in too, for what stayed there when Documents was moved.
fn usual_folders(os: &str, documents: Option<&Path>, home: Option<&Path>, common: Option<&Path>) -> Vec<PathBuf> {
    let old = home.map(|h| h.join("Documents"));
    let mut places: Vec<&Path> = documents.into_iter().collect();
    places.extend(old.as_deref().filter(|old| Some(*old) != documents));
    let mut out = Vec::new();
    match os {
        "windows" => {
            for documents in places {
                out.push(documents.join("VST3 Presets"));
                out.push(documents.join("Bitwig Studio"));
            }
            out.extend(common.map(|c| c.join("VST3 Presets")));
        }
        "macos" => {
            out.extend(home.map(|h| h.join("Library").join("Audio").join("Presets")));
            out.extend(places.iter().map(|documents| documents.join("Bitwig Studio")));
        }
        _ => {
            out.extend(home.map(|h| h.join(".vst3").join("presets")));
            out.extend(home.map(|h| h.join("Bitwig Studio")));
        }
    }
    out
}

/// Where a row on the page comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A sound inside a song's save. `key` says which sound it is within its save ([`crate::list::place_keys`]), so it
    /// can be found again to export it: two FL channels of one plugin share a name and place. (A fix to its part is
    /// kept by [`PresetRow::hash`] instead.)
    Song { save: String, key: String },
    /// A preset file on disk.
    File { path: String },
}

/// One line on the page, a song's sound or a preset file alike.
#[derive(Clone, Debug, PartialEq)]
pub struct PresetRow {
    pub source: Source,
    pub name: String,
    pub plugin: String,
    pub kind: PluginKind,
    /// One of the DAW's own plugins.
    pub native: bool,
    /// The channel, track or insert it's on in its song; a file's folder.
    pub place: String,
    /// The file type it exports or loads as (".fxp", ".bwpreset"...).
    pub extension: String,
    /// The part it plays: a song's sound is guessed; a preset file has none (it never played in a song), unless its
    /// category or name gives a clue.
    pub guess: Guess,
    pub plays_nothing: bool,
    /// The sound's fingerprint, which a fix to its part is kept by; empty for a preset file (not fixable yet).
    pub hash: String,
    /// The part you set, which wins over [`PresetRow::guess`].
    pub fixed: Option<crate::role::Role>,
}

impl PresetRow {
    /// The texts a search looks in: name, plugin, where it is, and the song's or file's name.
    pub fn search_texts(&self) -> [&str; 4] {
        let (Source::Song { save: path, .. } | Source::File { path }) = &self.source;
        [&self.name, &self.plugin, &self.place, paths::stem(path)]
    }
}

/// The page's rows from saves' sounds and found preset files (files that aren't presets left out).
pub fn rows(saves: &[SaveSounds], found: &[FoundPreset]) -> Vec<PresetRow> {
    let mut out = Vec::new();
    for s in saves {
        let keys = crate::list::place_keys(&s.sounds);
        out.extend(s.sounds.iter().zip(keys).map(|(p, key)| PresetRow {
            source: Source::Song { save: s.path.clone(), key },
            name: p.blob.name.clone(),
            plugin: p.blob.plugin.clone(),
            kind: p.blob.kind,
            native: p.blob.native,
            place: p.track.clone(),
            extension: p.blob.extension.to_string(),
            guess: p.guess.clone(),
            plays_nothing: p.plays_nothing,
            hash: p.hash.clone(),
            fixed: p.fixed,
        }));
    }
    for f in found {
        let Ok(file) = &f.file else { continue };
        let ext = paths::extension(&f.path).to_lowercase();
        let folder = Path::new(&f.path).parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        let clue = [file.category.as_str(), file.name.as_str()]
            .into_iter()
            .find_map(|t| name_clue(t).map(|(role, word)| (role, word, t.to_owned())));
        let guess = match clue {
            Some((role, word, text)) => Guess {
                role: Some(role),
                basis: Basis::Name,
                reason: format!("A preset file: \"{text}\" says {} (\"{word}\")", role.label().to_lowercase()),
                octave_checked: true,
                weak: true,
            },
            None => Guess::none("A preset file: it never played in a song"),
        };
        out.push(PresetRow {
            source: Source::File { path: f.path.clone() },
            name: file.name.clone(),
            plugin: if file.plugin.is_empty() { file.plugin_id.clone() } else { file.plugin.clone() },
            kind: file.kind,
            // A Bitwig preset of one of Bitwig's own devices is the DAW's own, as an FL plugin's state is.
            native: file.format == Some(FileFormat::BwPreset) && !file.wraps_plugin,
            place: folder.unwrap_or_default(),
            extension: ext,
            guess,
            plays_nothing: false,
            hash: String::new(),
            fixed: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fl_and_bitwig_saves_are_read() {
        assert_eq!(daw_of(r"C:\x\Song.FLP"), Some("FL Studio"));
        assert_eq!(daw_of("/x/Song.bwproject"), Some("Bitwig Studio"));
        assert_eq!(daw_of("/x/Song.song"), None);
        assert!(read_save("/x/Song.song", &Thresholds::default()).is_none());
    }

    /// The 21 Dec review's ZN#0: with Documents moved (to OneDrive, or another drive), the presets in it weren't found.
    #[test]
    fn presets_are_looked_for_where_documents_really_is() {
        let folders = |os: &str, documents: Option<&str>| -> Vec<String> {
            usual_folders(os, documents.map(Path::new), Some(Path::new("/u/me")), Some(Path::new("/common")))
                .iter()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect()
        };
        assert_eq!(
            folders("windows", Some("/i/Documents")),
            [
                "/i/Documents/VST3 Presets",
                "/i/Documents/Bitwig Studio",
                // What stayed in the old place is still found.
                "/u/me/Documents/VST3 Presets",
                "/u/me/Documents/Bitwig Studio",
                "/common/VST3 Presets",
            ]
        );
        // Not moved: each folder once.
        let usual = ["/u/me/Documents/VST3 Presets", "/u/me/Documents/Bitwig Studio", "/common/VST3 Presets"];
        assert_eq!(folders("windows", Some("/u/me/Documents")), usual);
        assert_eq!(folders("windows", None), usual);
        assert_eq!(
            folders("macos", Some("/u/me/Documents")),
            ["/u/me/Library/Audio/Presets", "/u/me/Documents/Bitwig Studio"]
        );
        assert_eq!(folders("linux", Some("/u/me/Documents")), ["/u/me/.vst3/presets", "/u/me/Bitwig Studio"]);
    }
}
