//! Exporting a song's sounds as preset files a plugin (or another DAW) can load, as the C# `Exporter.Presets` does:
//! into `<export folder>\<song's save name>\Presets`, each named "Plugin - Name (Where).ext". Exporting again writes
//! the same names over the last export, so exporting one plugin after another builds one folder without copies.
//!
//! Two saves can have the same name in different folders ("Demo.flp" in two project folders). A small text file in
//! the folder ([`FROM_FILE`]) says which save it's for, so the second one gets a folder of its own ("Demo (2)") and
//! never writes over the first one's presets. A folder from before there were such files is only gone on with when
//! nothing in it could be lost; else it's left as it is, and the song gets a numbered folder too ([`own_folder`]).
//!
//! Each sound's name is worked out among all its save's sounds, so it's the same whichever of them are exported: the
//! second of two "Serum" channels is "Serum 2.fxp" even when it's exported on its own, and never takes the first one's
//! file (the C# app named only what was exported, so it did).
//!
//! Each file is written beside its place under a name of its own, made sure of on the disk, read back and checked, then
//! renamed into place (copy, check, rename), so a half-written preset never sits under the real name.
//!
//! Given Bitwig templates ([`crate::bitwig`]), a sound whose plugin has one also gets a Bitwig preset beside its
//! plugin preset ("Serum - Wobble.bwpreset"), as the C# export does. Each sound's `.bwpreset` name is kept for it
//! whether or not one is made, so names never shift when a template is added. A preset that
//! can't be written is listed with why, and the others still go. Nothing here touches a project or a preset you made:
//! only the export folder is written to.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use mo_formats::presets::PresetBlob;
use mo_formats::{PluginKind, paths};

use crate::bitwig::{self, Templates};
use crate::files;
use crate::filter::Choice;
use crate::names;
use crate::role::Thresholds;

/// A preset's file name without its extension: "Plugin - Name", or the name alone when it's the plugin's, then where
/// it sits in brackets ("Insert 3 Vocals"), made safe.
pub fn file_label(p: &PresetBlob) -> String {
    let mut label =
        if !p.plugin.is_empty() && p.plugin != p.name { format!("{} - {}", p.plugin, p.name) } else { p.name.clone() };
    if !p.place.is_empty() {
        label += &format!(" ({})", p.place.replace(" · ", " "));
    }
    names::safe_file_name(&label)
}

/// A preset's file ending, made safe as a name is: a Bitwig project names its plugin states' files itself.
pub(crate) fn safe_extension(ext: &str) -> String {
    let cleaned: String = ext.chars().map(|c| if names::unsafe_in_file_name(c) { '_' } else { c }).collect();
    cleaned.trim_end_matches([' ', '.']).to_owned()
}

/// Each preset's file name, in order: "label.ext", then "label 2.ext", "label 3.ext"... for later ones whose name is
/// taken. Letter case aside, as Windows and .NET's `OrdinalIgnoreCase` see names (both by capitals, so "ı" is "i").
/// Each name's Bitwig preset ([`bitwig_name`]) is kept for it too, so "Pad.fxp" and "Pad.vstpreset" never share
/// "Pad.bwpreset".
pub fn file_names(presets: &[PresetBlob]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    presets
        .iter()
        .map(|p| {
            let label = file_label(p);
            let ext = safe_extension(&p.extension);
            let mut name = format!("{label}{ext}");
            let mut n = 2;
            loop {
                let keys = [name.to_uppercase(), bitwig_name(&name, &ext).to_uppercase()];
                if keys.iter().all(|k| !used.contains(k)) {
                    used.extend(keys);
                    break;
                }
                name = format!("{label} {n}{ext}");
                n += 1;
            }
            name
        })
        .collect()
}

/// The Bitwig preset's name beside an exported preset, from its name and (safe) ending: "Serum - Wobble.fxp" gives
/// "Serum - Wobble.bwpreset". Only the ending is taken off, never what's after a dot in the sound's own name.
pub(crate) fn bitwig_name(file_name: &str, extension: &str) -> String {
    format!("{}.bwpreset", file_name.strip_suffix(extension).unwrap_or(file_name))
}

/// What an export wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    pub folder: PathBuf,
    /// The files' names in the folder, in the order written.
    pub files: Vec<String>,
    /// What couldn't be exported, each with why ("Serum - Lead.fxp: ..."); everything else still was.
    pub failed: Vec<String>,
    /// Something off about the save the sounds came from, which was still read (an FL save cut short: rule 9).
    pub warning: Option<String>,
    /// When the presets went to a numbered folder ("Demo (2)"): the name without a number ("Demo"), which another
    /// song's presets or an older export had.
    pub beside: Option<String>,
}

impl Exported {
    /// The name of the song's folder the presets are in ("Demo (2)").
    pub fn song_folder(&self) -> String {
        let folder = self.folder.parent().and_then(Path::file_name);
        folder.map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// The folder a save's presets go to: `<root>\<save's name>\Presets`, unless another save of the same name has it
/// ([`own_folder`]).
pub fn folder_for(export_root: &Path, save: &str) -> PathBuf {
    numbered_folder(export_root, &folder_name(save), 1)
}

/// A save's name as its export folder has it.
fn folder_name(save: &str) -> String {
    names::safe_file_name(paths::stem(paths::file_name(save)))
}

/// The `n`th folder for saves of this name ([`folder_name`]): `<name>\Presets`, then `<name> (2)\Presets`...
fn numbered_folder(export_root: &Path, name: &str, n: usize) -> PathBuf {
    export_root.join(if n < 2 { name.to_owned() } else { format!("{name} ({n})") }).join("Presets")
}

/// The folders there are for saves of this name, each with its number, the lowest first: whatever numbers are missing
/// between them. None when the export folder isn't there yet, or can't be listed.
fn folders_there(export_root: &Path, name: &str) -> Vec<(usize, PathBuf)> {
    // Letter case aside, as Windows sees names. Where it counts, the note in a folder still says whose it is.
    let name = name.to_lowercase();
    let number = |folder: &str| -> Option<usize> {
        match folder.to_lowercase().strip_prefix(name.as_str())? {
            "" => Some(1),
            rest => rest.strip_prefix(" (")?.strip_suffix(')')?.parse().ok(),
        }
    };
    let Ok(entries) = std::fs::read_dir(export_root) else { return Vec::new() };
    let mut there: Vec<(usize, PathBuf)> =
        entries.flatten().filter_map(|e| Some((number(e.file_name().to_str()?)?, e.path().join("Presets")))).collect();
    there.sort();
    there
}

/// The text file in an export folder that says which save its presets are from.
pub const FROM_FILE: &str = "Exported from.txt";

/// How many folders for saves of one name are looked through before giving up.
const MOST_FOLDERS: usize = 1_000;

/// Files Finder and Explorer make by themselves in a folder you open: never a preset.
const NOT_YOURS: [&str; 3] = [".DS_Store", "desktop.ini", "Thumbs.db"];

/// Whether an export folder's note names this save. Its first line is the save's path; letter case doesn't count on
/// Windows, as it doesn't there.
fn is_from(note: &str, save: &str) -> bool {
    let from = note.trim_start_matches('\u{feff}').lines().next().unwrap_or("").trim();
    if cfg!(windows) { from.to_lowercase() == save.trim().to_lowercase() } else { from == save.trim() }
}

/// What an export folder's note ([`FROM_FILE`]) says.
#[derive(PartialEq)]
enum Note {
    ThisSave,
    /// Another save's, or a note that can't be read: never written into.
    Another,
    /// There's no note: a folder that isn't there yet, or one from before there were notes.
    Missing,
}

fn note_in(folder: &Path, save: &str) -> Note {
    match std::fs::read(folder.join(FROM_FILE)) {
        Ok(text) if is_from(&String::from_utf8_lossy(&text), save) => Note::ThisSave,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Note::Missing,
        _ => Note::Another,
    }
}

/// A save's own export folder, as [`own_folder`] found or made it.
struct OwnFolder {
    folder: PathBuf,
    /// Its place among the folders for saves of this name, from 1.
    number: usize,
    /// Whether its note was written now.
    noted_now: bool,
}

/// Finds this save's own export folder, or makes it: the one whose note ([`FROM_FILE`]) names the save, whatever its
/// number; only when there's none, the first one that's free, where the note is written. A folder that another save has
/// is passed over, and so is one whose note can't be read.
///
/// A folder with no note was made before there were notes, so nothing says which save it's from. Once it has this
/// save's note, every later export goes over what's in it: so it's only taken when nothing there can ever be lost by
/// that ([`only_this_saves`]). `sounds` are all of the save's, not just those exported now.
fn own_folder(sounds: &[(&PresetBlob, String)], save: &str, export_root: &Path) -> io::Result<OwnFolder> {
    let name = folder_name(save);
    let first = numbered_folder(export_root, &name, 1);
    // The usual case, without listing the export folder.
    if note_in(&first, save) == Note::ThisSave {
        return Ok(OwnFolder { folder: first, number: 1, noted_now: false });
    }
    for (number, folder) in folders_there(export_root, &name) {
        if note_in(&folder, save) == Note::ThisSave {
            return Ok(OwnFolder { folder, number, noted_now: false });
        }
    }
    for number in 1..=MOST_FOLDERS {
        let folder = numbered_folder(export_root, &name, number);
        match note_in(&folder, save) {
            // One the list didn't have (the export folder couldn't be listed).
            Note::ThisSave => return Ok(OwnFolder { folder, number, noted_now: false }),
            Note::Another => continue,
            Note::Missing if !only_this_saves(&folder, sounds) => continue,
            Note::Missing => {}
        }
        std::fs::create_dir_all(&folder)?;
        // Only ever a new file: when another export wrote its note here meanwhile, this folder is that one's.
        let note = folder.join(FROM_FILE);
        let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&note) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let text = format!(
            "{save}\r\n\r\nThe presets here are from this song. Another song with the same name gets a folder of its \
             own, so neither replaces the other's presets.\r\n"
        );
        if let Err(e) = file.write_all(text.as_bytes()).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&note);
            return Err(e);
        }
        return Ok(OwnFolder { folder, number, noted_now: true });
    }
    Err(io::Error::other("there are too many export folders with this song's name"))
}

/// Whether a folder with no note holds nothing but this save's own presets as they are now, so none of its exports, of
/// all its sounds or a few, can put something else in the place of a file there: the folder isn't there or is empty, or
/// every file in it is one of `sounds` (all of the save's, with their files' names) with the very same settings, or the
/// Bitwig preset beside such a one, which is made from them. One file that isn't, or can't be looked at, and it's
/// another song's or an older export.
fn only_this_saves(folder: &Path, sounds: &[(&PresetBlob, String)]) -> bool {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    // By capitals, as the names were given ([`file_names`]).
    let by_name: HashMap<String, &PresetBlob> = sounds.iter().map(|(p, name)| (name.to_uppercase(), *p)).collect();
    let bitwig_of: HashMap<String, String> = sounds
        .iter()
        .map(|(p, name)| (bitwig_name(name, &safe_extension(&p.extension)).to_uppercase(), name.to_uppercase()))
        .collect();
    // Names and sizes first: another song's folder is told by those, without reading its files.
    let mut there: HashMap<String, (PathBuf, &PresetBlob)> = HashMap::new();
    let mut made_from: Vec<&String> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let (Ok(meta), Ok(file)) = (entry.metadata(), entry.file_name().into_string()) else { return false };
        // A folder in it is never written into; a half-written file isn't anyone's preset yet.
        let by_itself = NOT_YOURS.iter().any(|name| file.eq_ignore_ascii_case(name));
        if meta.is_dir() || by_itself || is_half_written(&file) {
            continue;
        }
        // A link isn't something an export makes.
        if !meta.is_file() {
            return false;
        }
        let file = file.to_uppercase();
        if let Some(p) = by_name.get(&file).filter(|p| meta.len() == p.data.len() as u64) {
            there.insert(file, (entry.path(), *p));
        } else if let Some(from) = bitwig_of.get(&file).filter(|_| !by_name.contains_key(&file)) {
            made_from.push(from);
        } else {
            return false;
        }
    }
    made_from.iter().all(|from| there.contains_key(*from))
        && there.values().all(|(path, p)| std::fs::read(path).is_ok_and(|bytes| bytes == p.data))
}

/// Writes presets for the save at `save` (its path, for the folder's name) into the export folder, each with a Bitwig
/// preset beside it when `templates` has one for its plugin ([`bitwig::templates`]; `None` when Send to Bitwig is
/// off). A preset that can't be written is listed in
/// [`Exported::failed`] and the rest still go; it's an error when none could be.
///
/// `presets` must be all of the save's sounds, as names are worked out among them: to export only some, use
/// [`export_from_save`] with their keys, so the second "Serum" is still "Serum 2".
pub fn export(
    presets: &[PresetBlob],
    save: &str,
    export_root: &Path,
    templates: Option<&Templates>,
) -> io::Result<Exported> {
    let sounds: Vec<(&PresetBlob, String)> = presets.iter().zip(file_names(presets)).collect();
    write_all(&sounds, sounds.iter().collect(), Vec::new(), save, export_root, templates)
}

/// Writes each `chosen` preset under its name, after `failed` (what was missed before writing). `sounds` are all of the
/// save's, those chosen among them: they say which folder is the save's ([`own_folder`]). An export that wrote nothing
/// and missed something is an error.
fn write_all(
    sounds: &[(&PresetBlob, String)],
    chosen: Vec<&(&PresetBlob, String)>,
    mut failed: Vec<String>,
    save: &str,
    export_root: &Path,
    templates: Option<&Templates>,
) -> io::Result<Exported> {
    if chosen.is_empty() && !failed.is_empty() {
        return Err(io::Error::other(failed.join("; ")));
    }
    let OwnFolder { folder, number, noted_now } = own_folder(sounds, save, export_root)?;
    let mut files = Vec::new();
    // Each template's file, read once for the whole export.
    let mut template_bytes: HashMap<PathBuf, Result<Vec<u8>, String>> = HashMap::new();
    for (p, name) in chosen {
        // Settings let go once listed (`SongPreset::forget_data`) are never written as an empty file over the last
        // export: a reader never gives a sound with none.
        let written = if p.data.is_empty() {
            Err(io::Error::other("its settings were let go after it was listed, so it's exported from its save"))
        } else {
            write_checked(&folder.join(name), &p.data)
        };
        match written {
            Ok(()) => {
                let bw = bitwig_name(name, &safe_extension(&p.extension));
                files.push(name.clone());
                // Send to Bitwig: only beside a plugin preset that was written.
                let Some(templates) = templates else { continue };
                let made = bitwig_bytes(p, "", templates, &mut template_bytes)
                    .map(|built| built.map_err(io::Error::other).and_then(|b| write_checked(&folder.join(&bw), &b)));
                match made {
                    Some(Ok(())) => files.push(bw),
                    Some(Err(e)) => failed.push(stale(&folder, &bw, &e.to_string())),
                    // No template for its plugin now, but one was made last time: it no longer matches.
                    None if folder.join(&bw).exists() => {
                        failed.push(stale(&folder, &bw, "no preset Bitwig saved for a plugin of its format was found"))
                    }
                    None => {}
                }
            }
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    // The newest file just written says what time it is by the clock that stamps this folder's files (a network
    // drive's own), so a leftover's age is measured on that clock too.
    if let Some(now) =
        files.iter().filter_map(|f| std::fs::metadata(folder.join(f)).and_then(|m| m.modified()).ok()).max()
    {
        clear_half_written(&folder, now);
    }
    // Nothing of this save's went in, so the folder isn't its own: the note this export wrote goes again.
    if files.is_empty() && noted_now {
        let _ = std::fs::remove_file(folder.join(FROM_FILE));
    }
    if files.is_empty() && !failed.is_empty() {
        return Err(io::Error::other(failed.join("; ")));
    }
    let beside = (number > 1).then(|| folder_name(save));
    Ok(Exported { folder, files, failed, warning: None, beside })
}

/// A sound's Bitwig preset, made from its plugin's own template (found by `plugin_id`, the id its settings give, else
/// by its name), else a stand-in of the same format that becomes its plugin; `None` when `templates` has neither. The
/// caller's `plugin_id` is used when it has one (a preset file's, read already), else it's read from the settings (a
/// song's sound, which Bitwig or FL may name otherwise than Bitwig's preset of it). Each template's file is read once
/// into `read` (for a whole export).
pub(crate) fn bitwig_bytes(
    p: &PresetBlob,
    plugin_id: &str,
    templates: &Templates,
    read: &mut HashMap<PathBuf, Result<Vec<u8>, String>>,
) -> Option<Result<Vec<u8>, String>> {
    let format = bitwig::state_format(&p.extension);
    let plugin_id = match plugin_id {
        "" if !format.is_empty() => files::plugin_id_of(&p.data, &p.extension),
        id => id.to_owned(),
    };
    // One found by name is the plugin's own only when it's for this plugin's id too: one for another plugin of the
    // same name (another build, another maker's) can't be built from as it is, so a stand-in is used instead (PR-4).
    let own = bitwig::template_by_id(&plugin_id, format, templates).or_else(|| {
        bitwig::template_for(p, templates)
            .filter(|t| plugin_id.is_empty() || t.plugin_id.is_empty() || t.plugin_id == plugin_id)
    });
    let (template, other) =
        own.map(|t| (t, false)).or_else(|| bitwig::stand_in_for(p, templates).map(|t| (t, true)))?;
    let raw = read
        .entry(template.path.clone())
        .or_insert_with(|| std::fs::read(&template.path).map_err(|e| format!("its template couldn't be read: {e}")))
        .as_deref()
        .map_err(|e| e.clone());
    // A template changed since it was found could trip the reader: that's this one's failure.
    Some(raw.and_then(|raw| {
        mo_catch::catch(|| match other {
            false => bitwig::build(raw, &template.path, p, &p.name),
            true => bitwig::build_for_other(raw, &template.path, p, &p.name),
        })
        .unwrap_or_else(|_| Err("its template stopped the reader".into()))
    }))
}

/// Reads a save again and writes the sound with this key ([`crate::list::place_keys`]) as a Bitwig preset straight to
/// `to`, a file of the caller's own (an audition's in Temp): no export folder and no plugin preset are written, so
/// nothing is left behind but `to` if the app stops part way (the 10 Nov review's D-4). `kind` is what the page says
/// the sound is ([`kind_for`]). Gives the name the sound's `.bwpreset` would have in an export, without ".bwpreset",
/// or `None` when `templates` has no template for its plugin.
pub fn bitwig_preset_from_save(
    save: &str,
    key: &str,
    kind: PluginKind,
    templates: &Templates,
    to: &Path,
) -> io::Result<Option<String>> {
    let Some((name, bytes)) = bitwig_preset_bytes_from_save(save, key, kind, templates)? else { return Ok(None) };
    write_new(to, &bytes)?;
    Ok(Some(name))
}

/// [`bitwig_preset_from_save`]'s name and Bitwig preset, kept in memory (for a drag's own folder): nothing is written.
pub fn bitwig_preset_bytes_from_save(
    save: &str,
    key: &str,
    kind: PluginKind,
    templates: &Templates,
) -> io::Result<Option<(String, Vec<u8>)>> {
    let (p, name) = sound_in_save(save, key, kind)?;
    let Some(built) = bitwig_bytes(&p, "", templates, &mut HashMap::new()) else { return Ok(None) };
    let bytes = built.map_err(io::Error::other)?;
    let bw = bitwig_name(&name, &safe_extension(&p.extension));
    Ok(Some((bw.strip_suffix(".bwpreset").unwrap_or(&bw).to_owned(), bytes)))
}

/// A plugin's preset file (a VST2 `.fxp`/`.fxb` or a VST3 `.vstpreset`) for `plugin` (as the list names it; `kind`
/// what it is) as a Bitwig preset written straight to `to`, a file of the caller's own: Bitwig takes a `.bwpreset`
/// dropped on a track, where it refuses the plugin's own files (Solomon, 13 Nov: "dragging preset from plugin doesnt
/// work unless its a bitwigpreset"). Built from the plugin's template, or another plugin's of the same format
/// ([`bitwig::stand_in_for`]). `None` when `templates` has none for it; an error when the file doesn't read as a
/// preset. The file itself is only read.
pub fn bitwig_preset_from_file(
    path: &Path,
    plugin: &str,
    kind: mo_formats::PluginKind,
    templates: &Templates,
    to: &Path,
) -> io::Result<Option<()>> {
    let Some(bytes) = bitwig_preset_bytes_from_file(path, plugin, kind, templates)? else { return Ok(None) };
    write_new(to, &bytes)?;
    Ok(Some(()))
}

/// [`bitwig_preset_from_file`]'s Bitwig preset, kept in memory (for a drag's own folder): nothing is written.
pub fn bitwig_preset_bytes_from_file(
    path: &Path,
    plugin: &str,
    kind: mo_formats::PluginKind,
    templates: &Templates,
) -> io::Result<Option<Vec<u8>>> {
    let raw = std::fs::read(path)?;
    let name = paths::file_name(&path.to_string_lossy()).to_owned();
    let file =
        files::read_bytes(&raw, &name).map_err(|e| io::Error::other(format!("it doesn't read as a preset: {e}")))?;
    let extension = paths::extension(&name).to_lowercase();
    let mut p = PresetBlob::new(paths::stem(&name), plugin, extension, raw);
    p.kind = kind_for(kind, file.kind);
    // Its template found by the plugin's id its settings give first: a VST2 file names its plugin only by that id.
    let Some(built) = bitwig_bytes(&p, &file.plugin_id, templates, &mut HashMap::new()) else { return Ok(None) };
    built.map(Some).map_err(io::Error::other)
}

/// Writes `bytes` to `to`, a new file of the caller's own (so nothing is written over), then reads it back and checks
/// it; on a failure nothing is left there.
fn write_new(to: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = std::fs::write(to, bytes).and_then(|()| match std::fs::read(to)? == bytes {
        true => Ok(()),
        false => Err(io::Error::other("the file didn't read back as it was written")),
    });
    if written.is_err() {
        let _ = std::fs::remove_file(to);
    }
    written
}

/// What a sound is, for the Bitwig preset made of it (so a synth's goes onto an instrument track): as the page says
/// (`page`: what its file or save says, with what the library knows of its plugin put in, `mo_app`'s `KnownPlugins`),
/// else as its file or save says when read again (`own`).
pub(crate) fn kind_for(page: PluginKind, own: PluginKind) -> PluginKind {
    if page == PluginKind::Unknown { own } else { page }
}

/// Reads a save again and gives the sound with this key ([`crate::list::place_keys`]) with the name an export gives
/// its plugin preset ("Serum - Lead.fxp", worked out among all the save's sounds), and what the page says it is
/// (`kind`, [`kind_for`]). An error when the save can't be read, the sound isn't in it any more, or its settings don't
/// read back as a preset (as an export only writes one that does).
pub(crate) fn sound_in_save(save: &str, key: &str, kind: PluginKind) -> io::Result<(PresetBlob, String)> {
    let raw = std::fs::read(save)?;
    let (sounds, _) = crate::library::sounds_in(save, raw, &Thresholds::default()).map_err(io::Error::other)?;
    let keys = crate::list::place_keys(&sounds);
    let blobs: Vec<PresetBlob> = sounds.into_iter().map(|s| s.blob).collect();
    // Named among all the save's sounds, as an export names it.
    let names = file_names(&blobs);
    let Some(((mut p, name), _)) = blobs.into_iter().zip(names).zip(&keys).find(|(_, k)| k.as_str() == key) else {
        return Err(io::Error::other("the sound isn't in the save any more (was it saved again since?)"));
    };
    p.kind = kind_for(kind, p.kind);
    if p.data.is_empty() {
        return Err(io::Error::other("its settings were let go after it was listed"));
    }
    // Only settings that read back as a preset go to Bitwig, as an export only makes a Bitwig preset beside a plugin
    // preset that read back.
    if files::FileFormat::of(&name).is_some()
        && let Err(e) = files::read_bytes(&p.data, &name)
    {
        return Err(io::Error::other(format!("its settings don't read as a preset: {e}")));
    }
    Ok((p, name))
}

/// Why a Bitwig preset wasn't made, saying when one from an earlier export is still there with older settings.
fn stale(folder: &Path, bw: &str, why: &str) -> String {
    if folder.join(bw).exists() {
        format!("{bw}: {why} (the one from an earlier export is still there, with the settings it had then)")
    } else {
        format!("{bw}: {why}")
    }
}

/// What [`write_checked`] puts after a file's name while writing it: "Serum - Lead.fxp.mo-part-<app>-<write>".
const PART: &str = ".mo-part-";

/// How old a half-written file must be before it's taken as left behind by a crash: no export takes this long to
/// write one file, so one another export is still writing is left alone.
const LEFT_BEHIND: Duration = Duration::from_secs(10 * 60);

/// Clears half-written files ([`write_checked`]'s, named with [`PART`]) a crash left in an export folder, once
/// they're [`LEFT_BEHIND`] older than `now` (the time by the clock that stamps this folder's files). Only names of
/// exactly that shape are touched, in this folder only (not inside others); one that can't be cleared is left for
/// next time.
pub(crate) fn clear_half_written(folder: &Path, now: SystemTime) {
    clear_left_behind(folder, now, &is_half_written);
}

/// Removes the plain files in `folder` (never a link or a folder, nor anything inside another folder) whose whole
/// name `ours` says the app gave, once they're [`LEFT_BEHIND`] older than `now`.
pub(crate) fn clear_left_behind(folder: &Path, now: SystemTime, ours: &dyn Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !kind.is_file() || !ours(name) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age >= LEFT_BEHIND);
        if old {
            remove_part(&entry.path());
        }
    }
}

/// Removes a half-written file, read-only or not (on Windows a read-only file can't be removed until it's made
/// writable again, as mo-backup's own leftovers).
fn remove_part(path: &Path) {
    #[cfg(windows)]
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.is_file()
        && meta.permissions().readonly()
    {
        let mut permissions = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
    let _ = std::fs::remove_file(path);
}

/// A half-written file's name: something, then [`PART`], digits, "-", digits, and nothing after. The app's start-up
/// sweep (rule 28) uses this too, to clear one a crash left among the curve files.
pub fn is_half_written(name: &str) -> bool {
    let Some((before, tail)) = name.rsplit_once(PART) else { return false };
    let Some((app, write)) = tail.split_once('-') else { return false };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    !before.is_empty() && digits(app) && digits(write)
}

/// Which write [`write_checked`] is on in this copy of the app, for its own names.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Writes `data` to `path` under a name of its own first, makes sure it's on the disk, reads it back, checks it's the
/// same (and, for a plugin preset, that it still reads as one), then renames it into place over any older export.
pub fn write_checked(path: &Path, data: &[u8]) -> io::Result<()> {
    write_checked_with(path, data, &NEXT)
}

/// [`write_checked`], counting its writes with `next`.
fn write_checked_with(path: &Path, data: &[u8], next: &AtomicU64) -> io::Result<()> {
    // Its own name for each write (this copy of the app, then which write in it), so two exports at once never write
    // into one file and put the other's half-written bytes in place.
    // A name already taken (a crash's leftover from an earlier run that had this one's process number, or another
    // computer's export into a shared folder) is passed over for the next, and never touched.
    let mut tries = 0;
    let (temp, mut file) = loop {
        let mut temp = path.as_os_str().to_owned();
        temp.push(format!("{PART}{}-{}", std::process::id(), next.fetch_add(1, Ordering::Relaxed)));
        let temp = PathBuf::from(temp);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            Err(e) => return Err(e),
        }
    };
    // From here the file is this write's own, so it's removed if anything goes wrong.
    let result = (|| {
        {
            file.write_all(data)?;
            // On the disk before it takes the real name, so a power cut can't leave an empty file there.
            file.sync_all()?;
            drop(file);
        }
        let back = std::fs::read(&temp)?;
        if back != data {
            return Err(io::Error::other("the file didn't read back as it was written"));
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if files::FileFormat::of(&name).is_some()
            && let Err(e) = files::read_bytes(&back, &name)
        {
            return Err(io::Error::other(format!("the preset doesn't read back as one: {e}")));
        }
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Reads a save again and exports its sounds that `choice` lets through, or only those with these
/// keys ([`crate::list::place_keys`]) when `only` is given (one sound, or the rows picked on the page). Picked sounds that
/// aren't in the save any more (it was saved again since it was listed) are told in [`Exported::failed`]. `kinds` is
/// what the page says the sounds are, by key ([`kind_for`]; empty for none).
pub fn export_from_save(
    save: &str,
    choice: Choice,
    only: Option<&[String]>,
    kinds: &HashMap<String, PluginKind>,
    export_root: &Path,
    templates: Option<&Templates>,
) -> io::Result<Exported> {
    let raw = std::fs::read(save)?;
    // Read as the page lists it, so the keys match; a damaged save gives nothing to write.
    let (sounds, warning) = crate::library::sounds_in(save, raw, &Thresholds::default()).map_err(io::Error::other)?;
    let keys = crate::list::place_keys(&sounds);
    let mut blobs: Vec<PresetBlob> = sounds.into_iter().map(|s| s.blob).collect();
    for (blob, key) in blobs.iter_mut().zip(&keys) {
        blob.kind = kind_for(kinds.get(key).copied().unwrap_or(PluginKind::Unknown), blob.kind);
    }
    // Named among all the save's sounds, so each keeps its name whichever are exported.
    let names = file_names(&blobs);
    let wanted: Option<HashSet<&str>> = only.map(|keys| keys.iter().map(String::as_str).collect());
    let mut failed = Vec::new();
    if let Some(wanted) = &wanted {
        let found: HashSet<&str> = keys.iter().map(String::as_str).collect();
        let gone = wanted.iter().filter(|k| !found.contains(*k)).count();
        if gone > 0 {
            failed.push(format!(
                "{gone} of the sounds picked {} in the save any more (was it saved again since?)",
                if gone == 1 { "isn't" } else { "aren't" }
            ));
        }
    }
    let sounds: Vec<(&PresetBlob, String)> = blobs.iter().zip(names).collect();
    let chosen: Vec<&(&PresetBlob, String)> = sounds
        .iter()
        .zip(&keys)
        .filter(|((blob, _), key)| match &wanted {
            Some(wanted) => wanted.contains(key.as_str()),
            None => choice.matches_blob(blob),
        })
        .map(|(chosen, _)| chosen)
        .collect();
    let mut exported = write_all(&sounds, chosen, failed, save, export_root, templates)?;
    exported.warning = warning.map(str::to_owned);
    Ok(exported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pages_word_for_what_a_sound_is_comes_first() {
        use PluginKind::{Effect, Instrument, Unknown};
        assert_eq!(kind_for(Instrument, Effect), Instrument);
        assert_eq!(kind_for(Unknown, Effect), Effect);
        assert_eq!(kind_for(Unknown, Unknown), Unknown);
    }

    #[test]
    fn a_taken_part_name_is_passed_over_and_left_as_it_was() {
        let dir = std::env::temp_dir().join(format!("mo-presets-taken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Not a preset's ending, so the bytes needn't read back as one.
        let path = dir.join("Lead.txt");
        // A counter of its own, so the names taken are exactly the next ones tried.
        let next = AtomicU64::new(0);
        let taken: Vec<PathBuf> =
            (0..5).map(|n| PathBuf::from(format!("{}{PART}{}-{n}", path.display(), std::process::id()))).collect();
        for p in &taken {
            std::fs::write(p, b"someone else's").unwrap();
        }
        write_checked_with(&path, b"mine", &next).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
        assert!(taken.iter().all(|p| std::fs::read(p).unwrap() == b"someone else's"));
        assert_eq!(next.load(Ordering::Relaxed), 6, "five passed over, the sixth taken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn knows_a_half_written_name() {
        assert!(is_half_written("Serum - Lead.fxp.mo-part-1234-0"));
        assert!(is_half_written("a.mo-part-1-22"));
        let not = [
            "Serum - Lead.fxp",
            "x.mo-part-12",
            "x.mo-part-12-",
            "x.mo-part-1a-2",
            ".mo-part-1-2",
            "x.mo-part-1-2.fxp",
        ];
        for name in not.into_iter().chain(["Lead.part-1-2", "Body mo-part-1-2"]) {
            assert!(!is_half_written(name), "{name}");
        }
    }

    #[test]
    fn a_label_is_plugin_name_and_place() {
        let mut p = PresetBlob::new("Wobble", "Serum", ".fxp", vec![]);
        assert_eq!(file_label(&p), "Serum - Wobble");
        p.place = "Insert 3 · Vocals".into();
        assert_eq!(file_label(&p), "Serum - Wobble (Insert 3 Vocals)");
        let q = PresetBlob::new("Pro-Q 3", "Pro-Q 3", ".fxp", vec![]);
        assert_eq!(file_label(&q), "Pro-Q 3");
    }

    #[test]
    fn names_are_numbered_letter_case_aside_and_endings_made_safe() {
        let blob = |name: &str, ext: &'static str| PresetBlob::new(name, "", ext, vec![]);
        let names = file_names(&[blob("Pad", ".fxp"), blob("PAD", ".FXP"), blob("Odd", ".fx:p"), blob("kır", ".fxp")]);
        assert_eq!(names, ["Pad.fxp", "PAD 2.FXP", "Odd.fx_p", "kır.fxp"]);
        // Windows and .NET take "ı" and "i" for one letter once in capitals.
        assert_eq!(file_names(&[blob("kır", ".fxp"), blob("kir", ".fxp")]), ["kır.fxp", "kir 2.fxp"]);
    }
}
