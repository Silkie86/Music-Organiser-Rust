//! The Presets page's logic and every word on it (spec 3.4a), tested without a window. Two sections:
//!
//! - **Sounds**: one list of every sound made inside your songs (each plugin's saved settings, by song and channel or
//!   track: the newest save of each song) and the preset files on disk (`.fxp`, `.fxb`, `.vstpreset`, `.bwpreset`),
//!   with the part each one plays guessed from its notes. Your fix to a part wins, and is kept in the app's own
//!   `presets.db` (`mo_presets::fixes`).
//! - **Curves** (Solomon, 2026-11-02): the shapes settings were moved in, from FL knob moves, Bitwig automation clips
//!   and Bitwig's curves library, kept once per shape (`mo_presets::curves`), to drop onto a Bitwig lane.
//!
//! The engine is `mo-presets`; this file only picks, sorts and words what it finds.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use mo_formats::PluginKind;
use mo_formats::bitwig::curve::CurvePoint;
use mo_library::Save;
use mo_library::songs::{Song, made_for_tests};
use mo_presets::curves::{Curve, SourceKind};
use mo_presets::export::Exported;
use mo_presets::filter::{self, Choice, Maker, Type};

use crate::curve_groups::{self, Feel, Groups, Rhythm, Shape};
use crate::filters::{self as chips, Filter};
use mo_presets::library::{PresetRow, Source};
use mo_presets::role::Role;

/// The page's two sections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Sounds,
    Curves,
}

impl Section {
    pub const ALL: [Section; 2] = [Section::Sounds, Section::Curves];

    pub fn name(self) -> &'static str {
        match self {
            Section::Sounds => "Sounds",
            Section::Curves => "Curves",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Option<Section> {
        Section::ALL.get(i).copied()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Where the sounds come from

/// A save the page lists the sounds of: the newest save of one song.
#[derive(Clone, Debug, PartialEq)]
pub struct SongSave {
    pub path: String,
    /// The song's name, as the Songs page shows it.
    pub song: String,
    /// When the save was last written (seconds since 1970), for its year and for newest first.
    pub modified: i64,
}

/// Whether a save keeps its plugins' settings where the page can read them (FL Studio and Bitwig; Studio One's
/// reader doesn't take them out).
pub fn keeps_settings(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.ends_with(".flp") || lower.ends_with(".bwproject")
}

/// The saves the Sounds section reads: the newest save of each song that keeps its settings, newest first, leaving
/// out saves that have gone, the converter's own copies in the export folder (they'd show every sound twice) and the
/// songs made for trying the app out, as the Songs page does ([`Song::made_for_tests`]: Solomon's F12 note, 25 Nov
/// 2026).
pub fn newest_saves(songs: &[Song], export_root: Option<&Path>) -> Vec<SongSave> {
    // Each song gives its own name: no looking it up again among every song (H-14).
    let mut out: Vec<SongSave> = songs
        .iter()
        .filter(|s| !s.latest.file_missing && keeps_settings(&s.latest.path) && !s.made_for_tests())
        .filter(|s| !mo_presets::curves::is_export(Path::new(&s.latest.path), export_root))
        .map(|s| SongSave { path: s.latest.path.clone(), song: s.name.clone(), modified: s.latest.mtime })
        .collect();
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));
    out
}

/// The saves the Curves section looks in: every save of every song that keeps its settings (a knob move may be in an
/// older save only), once each, without the export folder's copies or the saves made for trying the app out
/// ([`made_for_tests`]). `curves.db` reads each again only when it changes, so this is quick after the first time.
pub fn curve_saves(saves: &[Save], export_root: Option<&Path>) -> Vec<String> {
    let mut seen = HashSet::new();
    saves
        .iter()
        .filter(|s| !s.file_missing && keeps_settings(&s.path) && !made_for_tests(&s.name))
        .filter(|s| !mo_presets::curves::is_export(Path::new(&s.path), export_root))
        .filter(|s| seen.insert(s.path.clone()))
        .map(|s| s.path.clone())
        .collect()
}

/// Bitwig's own folders ("…\Bitwig Studio", which holds Projects and Library), the one Bitwig uses first: your
/// Bitwig Studio folder as Settings › DAWs has it (`chosen`), then any a Bitwig save sits in (so a Bitwig folder on
/// another drive is found without the setting; Solomon's is on K:), and last the one in Documents where it's there
/// (`defaults`, from `mo_presets::library::default_folders`): Bitwig makes that one when it's installed, and it's
/// often a leftover beside the real one (the 19 Nov 2026 review's CU-2). Each folder once.
pub fn bitwig_folders(
    chosen: Option<&Path>,
    defaults: &[PathBuf],
    bitwig_saves: impl IntoIterator<Item = impl AsRef<str>>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> =
        chosen.filter(|c| !c.as_os_str().is_empty()).map(Path::to_path_buf).into_iter().collect();
    for save in bitwig_saves {
        let save = save.as_ref();
        if !save.to_lowercase().ends_with(".bwproject") {
            continue;
        }
        let path = Path::new(save);
        if let Some(found) = path.ancestors().skip(1).find(|a| is_bitwig_folder(a))
            && !out.iter().any(|o| same_folder(o, found))
        {
            out.push(found.to_path_buf());
        }
    }
    for d in defaults.iter().filter(|d| is_bitwig_folder(d)) {
        if !out.iter().any(|o| same_folder(o, d)) {
            out.push(d.clone());
        }
    }
    out
}

fn is_bitwig_folder(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("Bitwig Studio"))
}

fn same_folder(a: &Path, b: &Path) -> bool {
    is_inside(a, b) && is_inside(b, a)
}

/// The folders preset files are looked for in: the plugins' and Bitwig's usual ones, and every Bitwig folder found.
pub fn preset_folders(defaults: &[PathBuf], bitwig: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for f in defaults.iter().chain(bitwig) {
        if !out.iter().any(|o| same_folder(o, f) || is_inside(f, o)) {
            out.retain(|o| !is_inside(o, f));
            out.push(f.clone());
        }
    }
    out
}

/// Whether `inner` is `outer` or a folder inside it.
fn is_inside(inner: &Path, outer: &Path) -> bool {
    // The library's own test, whichever way the slashes lean.
    mo_library::scan::is_inside(&inner.to_string_lossy(), &outer.to_string_lossy())
}

/// Where a curve goes in Bitwig's curves library: `<Bitwig Studio>\Library\Curves` in the first of `bitwig`
/// ([`bitwig_folders`]) that has a Library folder (`is_folder` asks the disk: off the window's thread). Bitwig makes
/// its Library itself, so a folder without one isn't the one it uses (a folder that only holds old projects, a
/// drive picked by mistake), and none is made there. None when no folder has one.
pub fn bitwig_curves_folder(bitwig: &[PathBuf], is_folder: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    bitwig.iter().map(|b| b.join("Library")).find(|library| is_folder(library)).map(|library| library.join("Curves"))
}

/// The curve files (`.bwcurve`) under `roots`, for the Curves section (Bitwig's curves library). Folders starting
/// with "." are skipped, as the preset finder does; asks the disk, so never on the window's thread.
pub fn curve_files(roots: &[PathBuf]) -> Looked {
    files_ending(roots, |name| name.ends_with(".bwcurve"))
}

/// Where Xfer's plugins keep their LFO shapes: Serum 2's and Serum 1's `LFO Shapes` (Serum 2 keeps a copy of Serum
/// 1's too) and LFOTool's presets, which hold its shapes and graphs. On Windows they're in `Documents\Xfer`; on a Mac
/// Serum 2's are there too, and Serum 1's and LFOTool's in the audio presets folder (`~/Library/Audio/Presets/Xfer
/// Records`), so both places are looked in. Only the folders that are there, each once.
pub fn shape_folders(documents: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut xfer: Vec<PathBuf> = documents.map(|d| d.join("Xfer")).into_iter().collect();
    xfer.extend(home.map(|h| h.join("Library").join("Audio").join("Presets").join("Xfer Records")));
    let mut out: Vec<PathBuf> = Vec::new();
    for x in xfer {
        let serum2 = x.join("Serum 2 Presets").join("LFO Shapes");
        for f in [serum2, x.join("Serum Presets").join("LFO Shapes"), x.join("LFOTool Presets")] {
            if f.is_dir() && !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

/// Where Vital keeps its shapes and presets: the data folder its settings name (`Vital.config`'s `data_directory`, as
/// when it's been moved to another drive), else where it starts out: `Documents\Vital`, `~/Music/Vital` on a Mac, or
/// `~/.local/share/vital` on Linux. The settings are looked for in `app_data` (`%APPDATA%` on Windows) and a Mac's and
/// Linux's places under `home`. Only the folders that are there, each once. Asks the disk, so never on the window's
/// thread.
pub fn vital_folders(documents: Option<&Path>, home: Option<&Path>, app_data: Option<&Path>) -> Vec<PathBuf> {
    let mut configs: Vec<PathBuf> = app_data.map(|a| a.join("vital")).into_iter().collect();
    if let Some(h) = home {
        configs.push(h.join("Library").join("Application Support").join("vital"));
        configs.push(h.join(".config").join("vital"));
        configs.push(h.join(".vital"));
    }
    let mut wanted: Vec<PathBuf> = configs
        .iter()
        .filter_map(|c| std::fs::read(c.join("Vital.config")).ok())
        .filter_map(|raw| vital_data_directory(&raw))
        .collect();
    // Where it starts out only counts when the settings name no folder that's there (Vital has moved away from it).
    if !wanted.iter().any(|f| f.is_dir()) {
        wanted.extend(documents.map(|d| d.join("Vital")));
        if let Some(h) = home {
            wanted.push(h.join("Music").join("Vital"));
            wanted.push(h.join(".local").join("share").join("vital"));
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for f in wanted {
        if f.is_dir() && !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// The data folder Vital's settings file (`Vital.config`, JSON) names, if it names one.
fn vital_data_directory(raw: &[u8]) -> Option<PathBuf> {
    let json: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let dir = json.get("data_directory")?.as_str()?.trim();
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

/// Where Devious Machines' Duck keeps its shapes and presets: its `DeviousMachines` folder's `Duck` and `Duck 2`, in
/// `program_data` (`%ProgramData%` on Windows), and on a Mac in `/Library/Application Support` and the one under
/// `home`. Only the folders that are there, each once. Asks the disk, so never on the window's thread.
pub fn duck_folders(program_data: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = program_data.map(Path::to_path_buf).into_iter().collect();
    if cfg!(target_os = "macos") {
        places.push(PathBuf::from("/Library/Application Support"));
        places.extend(home.map(|h| h.join("Library").join("Application Support")));
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for p in places {
        for duck in ["Duck", "Duck 2"] {
            let f = p.join("DeviousMachines").join(duck);
            if f.is_dir() && !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

/// The plugins' shape files under `roots` ([`shape_folders`], [`vital_folders`], [`duck_folders`]): Serum's
/// `.XferShape` and `.shp`, LFOTool's presets (`.fxp`), Vital's `.vitallfo` and presets (`.vital`), and Duck's
/// `.dmlfo` and presets. Asks the disk, so never on the window's thread.
pub fn shape_files(roots: &[PathBuf]) -> Looked {
    use mo_formats::{duck, serum, vital};
    // A name is checked in small letters, so Duck's presets are known by their folder: the whole path is checked.
    let mut out = files_ending(roots, |name| {
        serum::is_shape_file(name)
            || vital::is_shape_file(name)
            || name.ends_with(".dmlfo")
            || name.ends_with(".preset")
    });
    out.files.retain(|p| !p.to_lowercase().ends_with(".preset") || duck::is_shape_file(p));
    out
}

/// What a look through some folders for files found ([`curve_files`], [`shape_files`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Looked {
    /// The files, sorted.
    pub files: Vec<String>,
    /// The roots whose own listing was read: the folders looked through (`mo_presets::curves::Folders`).
    pub listed: Vec<PathBuf>,
    /// Every folder (a root, or a folder under one) that couldn't be listed, or not to its end, and why: gone away
    /// since it was found, a link that leads nowhere, no permission. Its files may be missing from `files`, so
    /// what was found under it before is kept.
    pub unlisted: Vec<(PathBuf, String)>,
}

/// The files under `roots` whose name (in small letters) `wanted` takes, sorted, each folder once (a link back up isn't
/// followed round), at most 16 folders deep; folders starting with "." are skipped. With them, which roots were
/// listed and which folders couldn't be ([`Looked`]).
fn files_ending(roots: &[PathBuf], wanted: impl Fn(&str) -> bool) -> Looked {
    let mut out = Looked::default();
    // Each folder listed, as the disk names it, and whether that went well: a root that is another root's folder (or
    // inside one) is looked through once, and counts as listed when that listing was read.
    let mut seen: HashMap<PathBuf, bool> = HashMap::new();
    let mut todo: Vec<(PathBuf, usize)> = roots.iter().map(|r| (r.clone(), 0)).collect();
    while let Some((dir, depth)) = todo.pop() {
        let real = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if let Some(&went_well) = seen.get(&real) {
            if depth == 0 && went_well && !out.listed.contains(&dir) {
                out.listed.push(dir);
            }
            continue;
        }
        if depth > 16 {
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                seen.insert(real, false);
                out.unlisted.push((dir, e.to_string()));
                continue;
            }
        };
        seen.insert(real, true);
        if depth == 0 && !out.listed.contains(&dir) {
            out.listed.push(dir.clone());
        }
        for e in entries {
            // (No further once a listing fails: asked again, a drive that dropped can give the same error for ever.)
            let kind = e.and_then(|e| e.file_type().map(|kind| (e.path(), kind)));
            let (path, kind) = match kind {
                Ok(found) => found,
                Err(e) => {
                    out.unlisted.push((dir.clone(), e.to_string()));
                    break;
                }
            };
            // A link is what it leads to; one that leads nowhere now may be a folder whose drive is away.
            let is_dir = if kind.is_symlink() {
                match std::fs::metadata(&path) {
                    Ok(m) => m.is_dir(),
                    Err(e) => {
                        out.unlisted.push((path, e.to_string()));
                        continue;
                    }
                }
            } else {
                kind.is_dir()
            };
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if is_dir {
                if !name.starts_with('.') {
                    todo.push((path, depth + 1));
                }
            } else if wanted(&name.to_lowercase())
                && let Some(p) = path.to_str()
            {
                out.files.push(p.to_owned());
            }
        }
    }
    out.files.sort();
    out
}

// ---------------------------------------------------------------------------------------------------------------------
// The Sounds section's list

/// One line of the list: a sound or a preset file, with its song (or "" for a file) and the year it's from.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub row: PresetRow,
    /// The song's name; "" for a preset file.
    pub song: String,
    /// The save's or file's year, for the year strip.
    pub year: Option<i32>,
    /// What a search looks in, in lower case, worked out once (the page searches every line on each key).
    words: String,
    /// A preset file's path in lower case, which the list sorts the files by, worked out once; "" for a song's sound.
    file_key: String,
    /// The plugin's format, worked out once.
    pub format: Format,
    /// When its save or file was last written (seconds since 1970; 0 when not known), for the plugins' Last used
    /// order.
    pub when: i64,
}

impl Item {
    pub fn new(row: PresetRow, song: String, year: Option<i32>) -> Item {
        let [name, plugin, place, file] = row.search_texts();
        let words = [name, plugin, place, file, &song].join("\u{1f}").to_lowercase();
        let file_key = match &row.source {
            Source::File { path } => path.to_lowercase(),
            Source::Song { .. } => String::new(),
        };
        let format = Format::of(&row);
        Item { row, song, year, words, file_key, format, when: 0 }
    }

    /// Your part for the line with `fixes` laid over it: a fix made since the line was read wins.
    pub fn fixed_with(&self, fixes: &Fixes) -> Option<Role> {
        fixes.get(&self.row.hash).copied().unwrap_or(self.row.fixed)
    }

    /// The part shown with `fixes` laid over the line ([`Item::role`]).
    pub fn role_with(&self, fixes: &Fixes) -> Option<Role> {
        self.fixed_with(fixes).or(self.row.guess.role)
    }

    /// The line as it shows with `fixes` laid over it: itself, unless a fix changes its part (then a copy of it).
    pub fn as_fixed<'a>(&'a self, fixes: &Fixes) -> Cow<'a, Item> {
        let fixed = self.fixed_with(fixes);
        if fixed == self.row.fixed {
            return Cow::Borrowed(self);
        }
        let mut i = self.clone();
        i.row.fixed = fixed;
        Cow::Owned(i)
    }

    /// Every word of a search (already in lower case) is in the line's texts or its part.
    /// `role`: the part shown ([`Item::role_with`]).
    fn found(&self, search: &[String], role: Option<Role>) -> bool {
        // The part's words only when a word isn't in the line's own: this runs for every line, several times a key.
        let in_part = |w: &str| role.is_some_and(|r| r.label().to_lowercase().contains(w));
        search.iter().all(|w| self.words.contains(w.as_str()) || in_part(w))
    }

    /// The part shown: yours when you set one, else the guess.
    pub fn role(&self) -> Option<Role> {
        self.row.fixed.or(self.row.guess.role)
    }

    pub fn is_file(&self) -> bool {
        matches!(self.row.source, Source::File { .. })
    }

    /// The file the line stands for: the song's save, or the preset file.
    pub fn path(&self) -> &str {
        match &self.row.source {
            Source::Song { save, .. } => save,
            Source::File { path } => path,
        }
    }
}

/// What the library knows of the plugins: what each is (a synth or an effect) and its name, by the id it's saved
/// under and by its name. A preset file often doesn't say what its plugin is (a VST2 `.fxp` never does, nor names it),
/// and a song's Bitwig plugin doesn't either; the installed plugin's own file and your songs do (Solomon, 13 Nov:
/// "things that are obviously not synths are labeled synth", "I can see more synths in the app's plugin page").
#[derive(Clone, Debug, Default)]
pub struct KnownPlugins {
    /// By the id the scanner read from the installed plugin (in small letters, no dashes): its name and kind.
    by_id: HashMap<String, (String, PluginKind)>,
    /// By name key, as the scanner read the installed plugin.
    scanned: HashMap<String, PluginKind>,
    /// By name key, as your songs' saves have it most often.
    in_songs: HashMap<String, PluginKind>,
}

impl KnownPlugins {
    /// Read from the library: the plugins the scanner found, and every plugin your saves use. What can't be read is
    /// left out (the lines keep what they say).
    pub fn read(lib: &mo_library::Library) -> KnownPlugins {
        let mut known = KnownPlugins::default();
        for (id, name, kind) in lib.scanned_kinds().unwrap_or_default() {
            let kind = scanned_kind(&kind);
            if kind == PluginKind::Unknown {
                continue;
            }
            known.scanned.entry(mo_formats::plugins::name_key(&name)).or_insert(kind);
            if !id.is_empty() {
                known.by_id.entry(id_key(&id)).or_insert((name, kind));
            }
        }
        let mut tally: HashMap<mo_library::SmolStr, [usize; 3]> = HashMap::new();
        for used in lib.plugin_uses().unwrap_or_default() {
            let at = match used.kind {
                PluginKind::Instrument => 0,
                PluginKind::Effect => 1,
                PluginKind::NoteEffect => 2,
                PluginKind::Unknown => continue,
            };
            tally.entry(used.key).or_default()[at] += 1;
        }
        for (key, [synth, effect, note]) in tally {
            let kind = if synth >= effect && synth >= note {
                PluginKind::Instrument
            } else if effect >= note {
                PluginKind::Effect
            } else {
                PluginKind::NoteEffect
            };
            known.in_songs.insert(key.into(), kind);
        }
        known
    }

    /// Puts what's known of `row`'s plugin in: the installed plugin's own kind wins over what a preset file says (it
    /// knows best), and fills in a song's that its save doesn't say; your songs' fill in what's left unknown. A file
    /// named only by its plugin's id gets the plugin's name.
    pub fn fill(&self, row: &mut PresetRow) {
        // Only a preset file can be named by its plugin's id: a song's plugin is always named (PR-5).
        let is_file = matches!(row.source, Source::File { .. });
        let by_id = if is_file { self.by_id.get(&id_key(&row.plugin)) } else { None };
        if let Some((name, _)) = by_id
            && !name.is_empty()
        {
            row.plugin = name.clone();
        }
        let key = mo_formats::plugins::name_key(&row.plugin);
        let scanned = by_id.map(|(_, k)| *k).or_else(|| self.scanned.get(&key).copied());
        match scanned {
            Some(kind) if is_file || row.kind == PluginKind::Unknown => row.kind = kind,
            _ if row.kind == PluginKind::Unknown => {
                row.kind = self.in_songs.get(&key).copied().unwrap_or(PluginKind::Unknown);
            }
            _ => {}
        }
    }
}

/// A plugin id to match by: a VST3's class id (32 hex digits) in small letters with no dashes or braces, as it's
/// written both ways; a VST2's four letters as they are, as "abcd" and "ABCD" are two plugins (PR-5).
fn id_key(id: &str) -> String {
    let bare: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if bare.len() == 32 && bare.chars().all(|c| c.is_ascii_hexdigit()) { bare.to_ascii_lowercase() } else { bare }
}

/// The scanner's word for what a plugin is.
fn scanned_kind(kind: &str) -> PluginKind {
    match kind {
        "instrument" => PluginKind::Instrument,
        "effect" | "analyzer" => PluginKind::Effect,
        "note-effect" => PluginKind::NoteEffect,
        _ => PluginKind::Unknown,
    }
}

/// The list's lines for preset files found (`mo_presets::file_store`'s `files`, with when each was last changed, in
/// the same order), each with its year, in the list's order ([`sort_files`]). Files that aren't presets are left out,
/// and so are the presets made for trying the app out, by the file's name or their own ([`made_for_tests`]: "MO
/// Recipe Polysynth.bwpreset").
pub fn file_items(found: &[mo_presets::library::FoundPreset], modified: &[Option<std::time::SystemTime>]) -> Vec<Item> {
    file_items_with(found, modified, &KnownPlugins::default())
}

/// [`file_items`], with what the library knows of their plugins put in ([`KnownPlugins::fill`]).
pub fn file_items_with(
    found: &[mo_presets::library::FoundPreset],
    modified: &[Option<std::time::SystemTime>],
    known: &KnownPlugins,
) -> Vec<Item> {
    let times: HashMap<&str, Option<std::time::SystemTime>> =
        found.iter().zip(modified).map(|(f, at)| (f.path.as_str(), *at)).collect();
    let mut items: Vec<Item> = mo_presets::library::rows(&[], found)
        .into_iter()
        .filter(|row| {
            let Source::File { path } = &row.source else { return true };
            !made_for_tests(mo_formats::paths::stem(mo_formats::paths::file_name(path))) && !made_for_tests(&row.name)
        })
        .map(|mut row| {
            known.fill(&mut row);
            let at = match &row.source {
                Source::File { path } => times.get(path.as_str()).copied().flatten(),
                Source::Song { .. } => None,
            };
            let mut item = Item::new(row, String::new(), at.and_then(year_of_time));
            item.when = at.and_then(seconds_of).unwrap_or(0);
            item
        })
        .collect();
    sort_files(&mut items);
    items
}

/// A time in seconds since 1970, or `None` for one before it.
fn seconds_of(m: std::time::SystemTime) -> Option<i64> {
    i64::try_from(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()
}

/// The year of a time, or `None` for one before 1970 or not a real date.
pub fn year_of_time(m: std::time::SystemTime) -> Option<i32> {
    let seconds = m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    year_of(i64::try_from(seconds).ok()?)
}

/// The year of a time in seconds since 1970 (UTC), or `None` for one that's not a real date.
pub fn year_of(seconds: i64) -> Option<i32> {
    use chrono::Datelike as _;
    chrono::DateTime::from_timestamp(seconds, 0).map(|d| d.year()).filter(|y| *y > 1980)
}

/// The page's lines for a song's sounds as they're read.
pub fn song_items(rows: Vec<PresetRow>, song: &SongSave) -> Vec<Item> {
    let year = year_of(song.modified);
    rows.into_iter().map(|row| Item { when: song.modified, ..Item::new(row, song.song.clone(), year) }).collect()
}

/// Where the lines come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum From {
    #[default]
    All,
    /// Sounds inside your songs.
    Songs,
    /// Preset files on disk.
    Files,
}

impl From {
    pub const ALL: [From; 3] = [From::All, From::Songs, From::Files];

    pub fn label(self) -> &'static str {
        match self {
            From::All => "",
            From::Songs => "My songs",
            From::Files => "Preset files",
        }
    }

    pub fn from_label(l: &str) -> From {
        From::ALL.into_iter().find(|f| f.label() == l).unwrap_or_default()
    }
}

/// The part chip: any part, one part, or the sounds with no guess.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PartPick {
    #[default]
    Any,
    Role(Role),
    NoGuess,
}

/// The chip's words for "no part".
pub const NO_PART: &str = "No guess";

impl PartPick {
    pub fn label(self) -> &'static str {
        match self {
            PartPick::Any => "",
            PartPick::Role(r) => r.label(),
            PartPick::NoGuess => NO_PART,
        }
    }

    pub fn from_label(l: &str) -> PartPick {
        if l == NO_PART {
            return PartPick::NoGuess;
        }
        Role::ALL.into_iter().find(|r| r.label() == l).map_or(PartPick::Any, PartPick::Role)
    }

    pub fn choices() -> Vec<&'static str> {
        Role::ALL.iter().map(|r| r.label()).chain([NO_PART]).collect()
    }

    fn matches(self, role: Option<Role>) -> bool {
        match self {
            PartPick::Any => true,
            PartPick::Role(r) => role == Some(r),
            PartPick::NoGuess => role.is_none(),
        }
    }
}

/// Picks or unpicks a one-or-none filter's choice, kept as a value whose default (All) means none picked.
fn toggle_one<T: Copy + Default + PartialEq>(
    value: &mut T,
    choice: &str,
    words: impl Fn(T) -> &'static str,
    from_words: impl Fn(&str) -> T,
) {
    let mut picked: Vec<T> = if *value == T::default() { Vec::new() } else { vec![*value] };
    chips::toggle_as(&mut picked, choice, false, words, |w| Some(from_words(w)).filter(|v| *v != T::default()));
    *value = picked.first().copied().unwrap_or_default();
}

/// The plugin's format (Solomon's note, 5 Nov 2026: "filter by plugin type", which he said is the format). A sound's format comes from the file it exports as; one of the DAW's own plugins (FL Studio's, Bitwig's
/// devices) is Native whatever its file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Format {
    Vst2,
    Vst3,
    Clap,
    Au,
    Native,
    /// A format the file doesn't say (a Bitwig preset of a plugin, say).
    #[default]
    Other,
}

impl Format {
    /// In the order the chips show them.
    pub const ALL: [Format; 6] = [Format::Vst2, Format::Vst3, Format::Clap, Format::Au, Format::Native, Format::Other];

    pub fn of(row: &PresetRow) -> Format {
        if row.native {
            return Format::Native;
        }
        let ext = row.extension.trim_start_matches('.').to_ascii_lowercase();
        match ext.as_str() {
            "fxp" | "fxb" => Format::Vst2,
            "vstpreset" | "vst3state" => Format::Vst3,
            "aupreset" => Format::Au,
            e if e.starts_with("clap") => Format::Clap,
            _ => Format::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Format::Vst2 => "VST2",
            Format::Vst3 => "VST3",
            Format::Clap => "CLAP",
            Format::Au => "AU",
            Format::Native => "Native",
            Format::Other => "Other",
        }
    }

    fn from_label(l: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|f| f.label().eq_ignore_ascii_case(l))
    }

    fn index(self) -> usize {
        Format::ALL.iter().position(|f| *f == self).unwrap_or(0)
    }
}

pub fn type_label(t: Type) -> &'static str {
    match t {
        Type::All => "",
        Type::Synths => "Synths",
        Type::Effects => "Effects",
    }
}

pub fn type_from(l: &str) -> Type {
    [Type::Synths, Type::Effects].into_iter().find(|t| type_label(*t) == l).unwrap_or_default()
}

/// What the list goes by: as it was found (songs newest first, each song's sounds as its save has them, then the
/// preset files by folder and name), or one of its columns, picked by a click on the column's heading (the UX review
/// of 10 Nov, B5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Found,
    Name,
    Part,
    From,
    Kind,
    Format,
}

impl Order {
    pub const COLUMNS: [Order; 5] = [Order::Name, Order::Part, Order::From, Order::Kind, Order::Format];

    /// The column's heading; "" for the order no column stands for.
    pub fn column(self) -> &'static str {
        match self {
            Order::Found => "",
            Order::Name => "Sound",
            Order::Part => "Part",
            Order::From => "Song or folder",
            Order::Kind => "Kind",
            Order::Format => "File",
        }
    }

    pub fn from_column(column: &str) -> Option<Order> {
        Order::COLUMNS.into_iter().find(|o| o.column() == column)
    }
}

/// What the list is filtered by, and the order it's in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filters {
    /// The column the list goes by, and whether that order is turned round (Z to A).
    pub order: Order,
    pub reversed: bool,
    pub search: String,
    pub choice: Choice,
    /// Only these parts' sounds (any of them); every part when none is picked. Never holds [`PartPick::Any`].
    pub parts: Vec<PartPick>,
    pub from: From,
    /// Only these formats' sounds (any of them); every format when none is picked.
    pub formats: Vec<Format>,
    /// Only these plugins' sounds (any of them), as the list names them; every plugin when none is picked.
    pub plugins: Vec<String>,
    /// Only one song's sounds (a song's Presets tab), by its save's path.
    pub song: Option<String>,
    /// Only these years, first to last.
    pub years: Option<(i32, i32)>,
    /// Show synths whose channel or track plays no notes (tucked away otherwise, as the C# window did).
    pub unused: bool,
    /// The order the Plugin filter's menu lists the plugins in (not a filter: Clear filters keeps it).
    pub plugin_order: PluginOrder,
}

/// The orders the Plugin filter's menu can list the plugins in (Solomon, 25 Nov 2026: "alphabetically or by last used
/// date or how often used").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PluginOrder {
    /// The most lines first: the order it always had.
    #[default]
    MostUsed,
    /// By name, A to Z.
    Name,
    /// The plugin in the newest save or file first.
    LastUsed,
}

impl PluginOrder {
    pub const ALL: [PluginOrder; 3] = [PluginOrder::MostUsed, PluginOrder::Name, PluginOrder::LastUsed];

    pub fn label(self) -> &'static str {
        match self {
            PluginOrder::MostUsed => "Most used",
            PluginOrder::Name => "A-Z",
            PluginOrder::LastUsed => "Last used",
        }
    }

    pub fn from_label(l: &str) -> Option<PluginOrder> {
        PluginOrder::ALL.into_iter().find(|o| o.label() == l)
    }

    /// Every order's words, for the menu's chips.
    pub fn labels() -> Vec<&'static str> {
        PluginOrder::ALL.iter().map(|o| o.label()).collect()
    }
}

impl Filters {
    /// Whether anything narrows the list that Clear filters takes off: a chip, or words in the search box (Clear
    /// filters shows then). The unused synths are an option, not a filter.
    pub fn any(&self) -> bool {
        !self.search.trim().is_empty()
            || self.choice != Choice::default()
            || !self.formats.is_empty()
            || !self.parts.is_empty()
            || self.from != From::All
            || !self.plugins.is_empty()
            || self.song.is_some()
            || self.years.is_some()
    }

    /// Picks or unpicks `choice` (as its chip or menu line says it) on the filter `chip` ([`PART`], [`PLUGIN`],
    /// [`FORMAT`], [`TYPE`], [`FROM`]). More than one part, plugin or format can be picked; the type and where the
    /// sounds are from are one or none, as each has only two choices.
    pub fn toggle(&mut self, chip: &str, choice: &str) {
        let part = |l: &str| Some(PartPick::from_label(l)).filter(|p| *p != PartPick::Any);
        match chip {
            PART => chips::toggle_as(&mut self.parts, choice, true, PartPick::label, part),
            PLUGIN => chips::toggle(&mut self.plugins, choice, true),
            FORMAT => chips::toggle_as(&mut self.formats, choice, true, Format::label, Format::from_label),
            TYPE => toggle_one(&mut self.choice.kind, choice, type_label, type_from),
            FROM => toggle_one(&mut self.from, choice, From::label, From::from_label),
            _ => {}
        }
    }

    /// Picks nothing on the filter `chip`: its menu's Any.
    pub fn clear_chip(&mut self, chip: &str) {
        match chip {
            PART => self.parts.clear(),
            PLUGIN => self.plugins.clear(),
            FORMAT => self.formats.clear(),
            TYPE => self.choice.kind = Type::All,
            FROM => self.from = From::All,
            _ => {}
        }
    }

    /// Every chip off and the search gone, as Clear filters leaves them on every page; the option and the order kept.
    /// A search left in the box went on narrowing the list unseen (Solomon, 12 Nov 2026, on Sounds: "same issue").
    pub fn cleared(&self) -> Filters {
        Filters { unused: self.unused, ..self.only_order() }
    }

    /// No filter at all, in this one's order: the order isn't a filter, so it outlives them.
    pub fn only_order(&self) -> Filters {
        Filters { order: self.order, reversed: self.reversed, plugin_order: self.plugin_order, ..Filters::default() }
    }

    /// A click on a column's heading: A to Z by that column, a second click Z to A, a third back to the list as it
    /// was found.
    pub fn order_by(&mut self, order: Order) {
        (self.order, self.reversed) = match (self.order == order, self.reversed) {
            (true, false) => (order, true),
            (true, true) => (Order::Found, false),
            (false, _) => (order, false),
        };
    }

    /// The search's words, in lower case, once for a whole pass over the list.
    fn words(&self) -> Vec<String> {
        self.search.split_whitespace().map(str::to_lowercase).collect()
    }

    /// Everything but the five chips lets `i` through: the unused synths, the song, the years and the search. `words`
    /// is [`Filters::words`].
    fn passes_others(&self, i: &Item, words: &[String], role: Option<Role>) -> bool {
        (self.unused || !i.row.plays_nothing)
            && self.song.as_ref().is_none_or(|s| !i.is_file() && i.path() == s)
            && self.years.is_none_or(|(a, b)| i.year.is_some_and(|y| y >= a && y <= b))
            && i.found(words, role)
    }

    /// Which of the five chips let `i` through: the format, the type, the part, where it's from and the plugin.
    fn chips_pass(&self, i: &Item, role: Option<Role>) -> [bool; 5] {
        let kind = Choice { maker: Maker::All, ..self.choice };
        [
            self.formats.is_empty() || self.formats.contains(&i.format),
            kind.matches(i.row.native, i.row.kind),
            self.parts.is_empty() || self.parts.iter().any(|p| p.matches(role)),
            match self.from {
                From::All => true,
                From::Songs => !i.is_file(),
                From::Files => i.is_file(),
            },
            self.plugins.is_empty() || self.plugins.iter().any(|p| i.row.plugin.eq_ignore_ascii_case(p)),
        ]
    }

    fn passes_with(&self, i: &Item, words: &[String]) -> bool {
        self.chips_pass(i, i.role()) == [true; 5] && self.passes_others(i, words, i.role())
    }

    /// Whether the filters let `i` through, as it was read (no part fixes laid over it: the page uses
    /// [`filtered_with`]).
    pub fn passes(&self, i: &Item) -> bool {
        self.passes_with(i, &self.words())
    }
}

/// The lines shown, as places in `items`, in the list's order: songs newest first (as they came), each song's sounds
/// in the order its save has them, then the preset files by folder and name.
pub fn shown(items: &[Item], f: &Filters) -> Vec<usize> {
    filtered(items, f).shown
}

/// How many lines each choice of each filter would show, with the other filters as they are: the numbers beside the
/// choices, so each filter says what its choices hold (Solomon's note, 4 Nov 2026).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChoiceCounts {
    /// By format, in [`Format::ALL`]'s order.
    pub formats: [usize; 6],
    pub synths: usize,
    pub effects: usize,
    /// By part, in [`PartPick::choices`]' order: each part, then no guess.
    pub parts: Vec<usize>,
    pub songs: usize,
    pub files: usize,
    /// By plugin, its name in lower case (ASCII letters only, as the plugin filter matches).
    pub plugins: HashMap<String, usize>,
}

/// Counts every filter's choices in one pass. A line counts beside every filter when all five let it through, and
/// beside the one that doesn't when only one doesn't: picking another choice there could show it.
pub fn counts(items: &[Item], f: &Filters) -> ChoiceCounts {
    filtered(items, f).counts
}

/// What the filters make of the list, worked out in one pass (the page does it off the window's thread): the lines
/// shown ([`shown`]), the year strip's counts ([`year_counts`]) and every filter's choices' counts ([`counts`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filtered {
    pub shown: Vec<usize>,
    pub years: Vec<(i32, usize)>,
    pub counts: ChoiceCounts,
}

/// [`filtered_with`] the lines as they were read, no part fixes laid over them.
pub fn filtered(items: &[Item], f: &Filters) -> Filtered {
    filtered_with(items, f, &Fixes::new())
}

/// Your part fixes made since the lines were read, by the sound's fingerprint (None: the fix was taken away). They're
/// laid over the lines rather than written into them: the page shares its lines with other threads (the filtering,
/// Ctrl+K), and changing one line would mean copying them all.
pub type Fixes = HashMap<String, Option<Role>>;

/// Part fixes on their way to presets.db, by the sound's fingerprint: which was the newest asked for, and the part
/// that's in the file while they're on their way. So one that couldn't be kept puts back what the file has, and only
/// while no newer one was made since.
#[derive(Clone, Debug, Default)]
pub struct FixesOnTheirWay {
    asked: u64,
    waiting: HashMap<String, (u64, Option<Role>)>,
}

impl FixesOnTheirWay {
    /// A fix is asked for, over `before` as it's shown now. Its number, to say how it went.
    pub fn ask(&mut self, hash: &str, before: Option<Role>) -> u64 {
        self.asked += 1;
        // Another is on its way already: what's shown is that one, not what the file has.
        self.waiting.entry(hash.to_owned()).or_insert((0, before)).0 = self.asked;
        self.asked
    }

    /// Fix `number` is in the file, as `role`.
    pub fn kept(&mut self, hash: &str, number: u64, role: Option<Role>) {
        match self.waiting.get_mut(hash) {
            Some((newest, _)) if *newest <= number => drop(self.waiting.remove(hash)),
            Some((_, in_file)) => *in_file = role,
            None => {}
        }
    }

    /// Fix `number` couldn't be kept: the part to show again, or None when a newer one was asked for since.
    pub fn failed(&mut self, hash: &str, number: u64) -> Option<Option<Role>> {
        let (newest, in_file) = *self.waiting.get(hash)?;
        (newest <= number).then(|| {
            self.waiting.remove(hash);
            in_file
        })
    }
}

/// [`filtered`] with `fixes` laid over the lines.
pub fn filtered_with(items: &[Item], f: &Filters, fixes: &Fixes) -> Filtered {
    let words = f.words();
    let without_years = Filters { years: None, ..f.clone() };
    let mut tally = Tally::new();
    let mut shown: Vec<usize> = Vec::new();
    let mut by_year: BTreeMap<i32, usize> = BTreeMap::new();
    for (n, i) in items.iter().enumerate() {
        // Worked out once: each fix laid over the line is found by its fingerprint.
        let role = i.role_with(fixes);
        if !without_years.passes_others(i, &words, role) {
            continue;
        }
        let ok = f.chips_pass(i, role);
        let all = ok == [true; 5];
        // The year strip counts the years with every other filter on.
        if all && let Some(y) = i.year {
            *by_year.entry(y).or_default() += 1;
        }
        if !f.years.is_none_or(|(a, b)| i.year.is_some_and(|y| y >= a && y <= b)) {
            continue;
        }
        tally.add(i, ok, role);
        if all {
            shown.push(n);
        }
    }
    // Files after the songs; files among themselves by folder, then name. The sort is stable, so songs keep theirs.
    // The page keeps its lines in this order already ([`sort_files`]), so the sort is only a check then.
    let order = |&a: &usize, &b: &usize| {
        let (a, b) = (&items[a], &items[b]);
        (a.is_file(), &a.file_key).cmp(&(b.is_file(), &b.file_key))
    };
    if !shown.is_sorted_by(|a, b| order(a, b).is_le()) {
        shown.sort_by(order);
    }
    put_in_order(items, &mut shown, f, fixes);
    Filtered { shown, years: crate::year_strip::strip(by_year), counts: tally.done() }
}

/// Puts the lines shown in the picked column's order, as the column shows it, lines the same there staying as they
/// were found. A line with nothing in that column (no part guessed, a kind not known) comes last either way round.
fn put_in_order(items: &[Item], shown: &mut Vec<usize>, f: &Filters, fixes: &Fixes) {
    if f.order == Order::Found {
        return;
    }
    let key = |n: usize| {
        let i = &items[n];
        match f.order {
            Order::Found => String::new(),
            Order::Name => i.row.name.to_lowercase(),
            Order::Part => i.role_with(fixes).map(|r| r.label().to_lowercase()).unwrap_or_default(),
            Order::From => if i.is_file() { &i.row.place } else { &i.song }.to_lowercase(),
            Order::Kind => kind_word(i.row.kind).to_owned(),
            Order::Format => i.row.extension.trim_start_matches('.').to_lowercase(),
        }
    };
    let mut keyed: Vec<(String, usize)> = shown.iter().map(|&n| (key(n), n)).collect();
    // Stable sorts: equal lines keep the order they were found in (turned round with the rest).
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    if f.reversed {
        keyed.reverse();
    }
    keyed.sort_by_key(|(k, _)| k.is_empty());
    *shown = keyed.into_iter().map(|(_, n)| n).collect();
}

/// Puts preset files in the list's order (by folder, then name), so the filtering finds them in order and doesn't have
/// to sort them each time.
pub fn sort_files(files: &mut [Item]) {
    files.sort_by(|a, b| a.file_key.cmp(&b.file_key));
}

/// Counts every filter's choices. A line counts beside every filter when all five let it through, and beside the one
/// that doesn't when only one doesn't: picking another choice there could show it.
struct Tally<'a> {
    c: ChoiceCounts,
    by_plugin: HashMap<&'a str, usize>,
}

impl<'a> Tally<'a> {
    fn new() -> Tally<'a> {
        Tally {
            c: ChoiceCounts { parts: vec![0; Role::ALL.len() + 1], ..ChoiceCounts::default() },
            by_plugin: HashMap::new(),
        }
    }

    /// A line the other filters let through, with which of the five chips let it through.
    fn add(&mut self, i: &'a Item, ok: [bool; 5], role: Option<Role>) {
        let synths = Choice { kind: Type::Synths, ..Choice::default() };
        let effects = Choice { kind: Type::Effects, ..Choice::default() };
        let c = &mut self.c;
        let fails = ok.iter().filter(|&&o| !o).count();
        let counts_on = |chip: usize| fails == 0 || (fails == 1 && !ok[chip]);
        if counts_on(0) {
            c.formats[i.format.index()] += 1;
        }
        if counts_on(1) {
            c.synths += usize::from(synths.matches(i.row.native, i.row.kind));
            c.effects += usize::from(effects.matches(i.row.native, i.row.kind));
        }
        if counts_on(2) {
            let no_guess = Role::ALL.len();
            let at = role.and_then(|r| Role::ALL.iter().position(|&x| x == r)).unwrap_or(no_guess);
            c.parts[at] += 1;
        }
        if counts_on(3) {
            *if i.is_file() { &mut c.files } else { &mut c.songs } += 1;
        }
        if counts_on(4) && !i.row.plugin.is_empty() {
            *self.by_plugin.entry(i.row.plugin.as_str()).or_default() += 1;
        }
    }

    fn done(mut self) -> ChoiceCounts {
        for (name, n) in self.by_plugin {
            *self.c.plugins.entry(name.to_ascii_lowercase()).or_default() += n;
        }
        self.c
    }
}

/// The filters' names, as the page calls them when one is picked.
pub const PART: &str = "part";
pub const PLUGIN: &str = "plugin";
pub const FORMAT: &str = "format";
pub const TYPE: &str = "type";
pub const FROM: &str = "from";
/// The Curves section's Found in filter.
pub const FOUND_IN: &str = "found-in";

/// The format filter's choices, each with how many lines it would show: ("VST3", "120"). VST2, VST3, CLAP and Native
/// are always there; AU and Other only when some line has them.
pub fn format_choices(c: &ChoiceCounts) -> Vec<(String, String)> {
    Format::ALL
        .into_iter()
        .zip(c.formats)
        .filter(|(f, n)| *n > 0 || !matches!(f, Format::Au | Format::Other))
        .map(|(f, n)| (f.label().to_owned(), thousands(n)))
        .collect()
}

/// The type filter's choices, each with how many lines it would show.
pub fn type_choices(c: &ChoiceCounts) -> Vec<(String, String)> {
    [(Type::Synths, c.synths), (Type::Effects, c.effects)]
        .into_iter()
        .map(|(t, n)| (type_label(t).to_owned(), thousands(n)))
        .collect()
}

/// The page's filters as their chips and menus show them, with what's picked and how many lines each choice would
/// show: the format, the type and where the sounds are from (a few choices each, so chips of their own), the part and
/// the plugin (menus that scroll). More than one part, plugin or format can be picked. `plugins` is [`plugins`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterChips {
    pub format: Filter,
    pub kind: Filter,
    pub from: Filter,
    pub part: Filter,
    pub plugin: Filter,
}

pub fn filter_chips(c: &ChoiceCounts, plugins: &[PluginUse], f: &Filters) -> FilterChips {
    let one = |label: &str| if label.is_empty() { Vec::new() } else { vec![label.to_owned()] };
    let from = [(From::Songs, c.songs), (From::Files, c.files)].map(|(w, n)| (w.label().to_owned(), thousands(n)));
    let parts: Vec<(String, String)> =
        PartPick::choices().into_iter().zip(&c.parts).map(|(l, n)| (l.to_owned(), thousands(*n))).collect();
    // In the order picked, worked out over every line (as `plugins` has them): an order the other filters don't change,
    // so a line doesn't move under the mouse when they do.
    let by_plugin: Vec<(String, usize)> = in_order(plugins, f.plugin_order)
        .into_iter()
        .map(|u| (u.name.clone(), c.plugins.get(&u.name.to_ascii_lowercase()).copied().unwrap_or(0)))
        .collect();
    FilterChips {
        format: chips::show(&format_choices(c), &f.formats.iter().map(|x| x.label().to_owned()).collect::<Vec<_>>()),
        kind: chips::show(&type_choices(c), &one(type_label(f.choice.kind))),
        from: chips::show(&from, &one(f.from.label())),
        part: chips::show(&parts, &f.parts.iter().map(|p| p.label().to_owned()).collect::<Vec<_>>()),
        plugin: chips::show(
            &by_plugin.into_iter().map(|(name, n)| (name, thousands(n))).collect::<Vec<_>>(),
            &f.plugins,
        ),
    }
}

/// One plugin in the list: its name, how many lines it has, and when the newest save or file it's in was written
/// (seconds since 1970; 0 when none says).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginUse {
    pub name: String,
    pub lines: usize,
    pub newest: i64,
}

/// The plugins in the list, most used first (ties by name); for the plugin chip. Names that differ only in ASCII
/// capitals are one plugin, as the plugin filter matches them.
pub fn plugins(items: &[Item]) -> Vec<PluginUse> {
    let mut by: HashMap<String, PluginUse> = HashMap::new();
    for i in items.iter().filter(|i| !i.row.plugin.is_empty()) {
        let u = by.entry(i.row.plugin.to_ascii_lowercase()).or_insert_with(|| PluginUse {
            name: i.row.plugin.clone(),
            lines: 0,
            newest: 0,
        });
        u.lines += 1;
        u.newest = u.newest.max(i.when);
    }
    let mut out: Vec<PluginUse> = by.into_values().collect();
    out.sort_by(|a, b| b.lines.cmp(&a.lines).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// `plugins` (as [`plugins`] gives them) in `order`, ties by name.
pub fn in_order(plugins: &[PluginUse], order: PluginOrder) -> Vec<&PluginUse> {
    let mut out: Vec<&PluginUse> = plugins.iter().collect();
    let name = |u: &PluginUse| u.name.to_lowercase();
    match order {
        PluginOrder::MostUsed => {}
        PluginOrder::Name => out.sort_by_key(|u| name(u)),
        PluginOrder::LastUsed => out.sort_by(|a, b| b.newest.cmp(&a.newest).then_with(|| name(a).cmp(&name(b)))),
    }
    out
}

/// How many lines each year has with the other filters as they are (not the years themselves), newest first.
pub fn year_counts(items: &[Item], f: &Filters) -> Vec<(i32, usize)> {
    filtered(items, f).years
}

pub use crate::songs::thousands;

/// The line under the page's title.
pub fn summary(total: usize, shown: usize, songs: usize, files: usize, reading: bool) -> String {
    if total == 0 {
        return if reading { "Reading the sounds in your songs…".into() } else { String::new() };
    }
    let what = format!(
        "{} sound{} from {} song{}, {} preset file{}",
        thousands(total - files),
        if total - files == 1 { "" } else { "s" },
        thousands(songs),
        if songs == 1 { "" } else { "s" },
        thousands(files),
        if files == 1 { "" } else { "s" }
    );
    // Shown counts preset files too, so it's set against everything listed, not the sounds alone: "Showing 62,318 of
    // 61,725 sounds..." read as more shown than there are.
    if shown == total { what } else { format!("Showing {} of {}: {what}", thousands(shown), thousands(total)) }
}

/// The list's words when it shows nothing: a title and a line, or ("", "") when there are lines. `filtering`: what's
/// shown is still being worked out. "No sounds match" only shows once it's sure: not while songs are still being read
/// or a filtering is on its way (H-9).
pub fn empty_words(
    total: usize,
    shown: usize,
    reading: bool,
    filtering: bool,
    any_filter: bool,
    failed: Option<&str>,
) -> (String, String) {
    if let Some(why) = failed {
        return ("Couldn't read your songs".into(), why.to_owned());
    }
    if shown > 0 {
        return (String::new(), String::new());
    }
    if total == 0 {
        return if reading {
            ("Reading your songs".into(), "The sounds show here as each song is read.".into())
        } else {
            (
                "No sounds yet".into(),
                "Only FL Studio and Bitwig songs keep their plugins' settings where they can be read. Add the folders \
                 your projects are in on Settings › Folders. Preset files in your VST3 and Bitwig folders show here \
                 too."
                    .into(),
            )
        };
    }
    if reading {
        return ("Reading your songs".into(), "The sounds that match show here as each song is read.".into());
    }
    if filtering {
        return (String::new(), String::new());
    }
    (
        "No sounds match".into(),
        if any_filter { "Try fewer filters or other words.".into() } else { "Try other words.".into() },
    )
}

/// The list's words when a song's sounds are asked for and none were read from it: why, in a few words.
pub fn song_not_read(save: &str) -> (String, String) {
    let text = if keeps_settings(save) {
        "Its newest save has no plugin sounds the page can read, or it's a copy in the Bitwig export folder."
    } else {
        "Only FL Studio and Bitwig songs keep their plugins' settings where they can be read."
    };
    ("No sounds from this song".into(), text.into())
}

/// One line of the list, in words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub name: String,
    /// The plugin, and where it sits: "Serum · Bass".
    pub under: String,
    /// The part shown, "Bass", with "?" for a weak guess and nothing for no guess.
    pub part: String,
    /// The part's colour (a place in the Sounds page's type colours), or -1.
    pub colour: i32,
    /// Why: the guess's reason, or that you set it.
    pub part_tip: String,
    pub fixed: bool,
    /// The song's name, or the preset file's folder.
    pub from: String,
    /// "Synth", "Effect", or "".
    pub kind: String,
    /// The file type: "fxp", "bwpreset".
    pub format: String,
}

/// A part's colour among the Sounds page's type colours (studio.slint `sound-types`), so a bass is the same blue
/// everywhere.
pub fn role_colour(role: Option<Role>) -> i32 {
    match role {
        Some(Role::Drums) => 0,
        Some(Role::Bass) => 8,
        Some(Role::Lead) => 9,
        Some(Role::Pad) => 10,
        Some(Role::Arp) => 11,
        Some(Role::Stabs) => 12,
        Some(Role::Chords) => 13,
        Some(Role::Fx) => 15,
        None => -1,
    }
}

pub fn kind_word(kind: PluginKind) -> &'static str {
    match kind {
        PluginKind::Instrument => "Synth",
        PluginKind::Effect | PluginKind::NoteEffect => "Effect",
        PluginKind::Unknown => "",
    }
}

/// Why the part is what it is, for the hover text and the card.
pub fn part_reason(i: &Item) -> String {
    match (i.row.fixed, i.row.guess.role) {
        (Some(f), Some(g)) if f != g => {
            format!("You set this to {}. The guess was {}: {}", f.label(), g.label().to_lowercase(), i.row.guess.reason)
        }
        (Some(f), Some(_)) => format!("You set this to {}. The guess said the same: {}", f.label(), i.row.guess.reason),
        (Some(f), None) => format!("You set this to {}. There was no guess: {}", f.label(), i.row.guess.reason),
        (None, _) => i.row.guess.reason.clone(),
    }
}

pub fn line(i: &Item) -> Line {
    let role = i.role();
    let weak = i.row.fixed.is_none() && i.row.guess.weak && role.is_some();
    // A preset file's folder is where it's from, which the line says already.
    let track = if i.is_file() { "" } else { i.row.place.as_str() };
    let under = [i.row.plugin.as_str(), track]
        .into_iter()
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&i.row.name))
        .fold(Vec::<&str>::new(), |mut out, s| {
            // A track is often named after its plugin: "Vital · Vital" says it once.
            if !out.iter().any(|o| o.eq_ignore_ascii_case(s)) {
                out.push(s);
            }
            out
        })
        .join(" · ");
    Line {
        name: i.row.name.clone(),
        under,
        part: role.map(|r| if weak { format!("{}?", r.label()) } else { r.label().to_owned() }).unwrap_or_default(),
        colour: role_colour(role),
        part_tip: part_reason(i),
        fixed: i.row.fixed.is_some(),
        from: if i.is_file() { i.row.place.clone() } else { i.song.clone() },
        kind: kind_word(i.row.kind).to_owned(),
        format: i.row.extension.trim_start_matches('.').to_lowercase(),
    }
}

/// The picked line's card, in words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    /// What it is, after its part: "Vital · synth · in a song".
    pub about: String,
    pub name: String,
    /// The part shown, with "?" for a weak guess, or "" for none; and its colour.
    pub part: String,
    pub colour: i32,
    /// The part as the card's menu has it ([`part_choices`]): with no "?".
    pub picked_part: String,
    pub reason: String,
    /// You set the part.
    pub yours: bool,
    /// What it is, in pairs: ("Song", "Didums"), ("Track", "Insert 3 · Vocals")…
    pub facts: Vec<(String, String)>,
    /// Where a file of its type loads.
    pub hint: String,
    /// The save or file it's in.
    pub path: String,
    /// The part can be fixed (a preset file has no fingerprint to keep a fix by yet).
    pub fixable: bool,
}

pub fn card(i: &Item) -> Card {
    let role = i.role();
    let ext = i.row.extension.to_lowercase();
    let mut about: Vec<String> = Vec::new();
    if !i.row.plugin.is_empty() && !i.row.plugin.eq_ignore_ascii_case(&i.row.name) {
        about.push(i.row.plugin.clone());
    }
    if !kind_word(i.row.kind).is_empty() {
        about.push(kind_word(i.row.kind).to_lowercase());
    }
    if i.row.native {
        about.push(
            if ext == ".bwpreset" || i.path().to_lowercase().ends_with(".bwproject") {
                "Bitwig device"
            } else {
                "FL Studio plugin"
            }
            .to_owned(),
        );
    }
    about.push(if i.is_file() { "preset file" } else { "in a song" }.to_owned());
    let mut facts: Vec<(String, String)> = Vec::new();
    if i.is_file() {
        facts.push(("Folder".into(), i.row.place.clone()));
    } else {
        facts.push(("Song".into(), i.song.clone()));
        if !i.row.place.is_empty() {
            facts.push(("Track".into(), i.row.place.clone()));
        }
    }
    facts.push(("File".into(), ext.trim_start_matches('.').to_owned()));
    if let Some(y) = i.year {
        facts.push(("Year".into(), y.to_string()));
    }
    // A capital first where the plugin's name, which has its own way of writing, doesn't lead.
    if (i.row.plugin.is_empty() || i.row.plugin.eq_ignore_ascii_case(&i.row.name))
        && let Some(first) = about.first_mut()
    {
        let mut c = first.chars();
        *first = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    }
    Card {
        about: about.join(" · "),
        name: i.row.name.clone(),
        part: line(i).part,
        colour: role_colour(role),
        picked_part: role.map(|r| r.label().to_owned()).unwrap_or_default(),
        reason: part_reason(i),
        yours: i.row.fixed.is_some(),
        facts,
        hint: load_hint(&ext),
        path: i.path().to_owned(),
        fixable: !i.row.hash.is_empty(),
    }
}

/// The most lines each of the card's lists of other sounds shows; its count says how many there are.
pub const RELATED_UP_TO: usize = 50;

/// One of the card's lists of other sounds: from the picked one's song (or folder), or of its plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Related {
    /// "More from Didums", "More Vital".
    pub head: String,
    /// How many there are, those past [`RELATED_UP_TO`] too.
    pub count: usize,
    pub lines: Vec<RelatedLine>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelatedLine {
    /// Its place among the items, for picking it.
    pub at: usize,
    pub name: String,
    pub colour: i32,
    /// What the list doesn't say of it already: its plugin (or where it sits), or its song or folder.
    pub side: String,
}

/// The sounds related to the one at `at`: the others from its song (for a preset file, its folder), then the others
/// made with its plugin. A list with nothing in it is left out. Synths that play nothing aren't in them, as they
/// aren't in the list until asked for.
pub fn related(items: &[Item], fixes: &Fixes, at: usize) -> Vec<Related> {
    let Some(picked) = items.get(at) else { return Vec::new() };
    let home = |i: &Item| if i.is_file() { folder_of(i.path()).to_owned() } else { i.path().to_owned() };
    let its_home = home(picked);
    let same_home = |i: &Item| {
        i.is_file() == picked.is_file()
            && if i.is_file() { folder_of(i.path()) == its_home } else { i.path() == its_home }
    };
    let plugin = picked.row.plugin.as_str();
    let from = line(picked).from;
    let others = |head: String, with: &dyn Fn(&Item) -> bool, side: &dyn Fn(&Line, &Item) -> String| {
        let mut list = Related { head, ..Related::default() };
        for (i, item) in items.iter().enumerate() {
            if i == at || item.row.plays_nothing || !with(item) {
                continue;
            }
            list.count += 1;
            if list.lines.len() < RELATED_UP_TO {
                let l = line(&item.as_fixed(fixes));
                list.lines.push(RelatedLine { at: i, side: side(&l, item), name: l.name, colour: l.colour });
            }
        }
        list
    };
    let mut lists = Vec::new();
    lists.push(others(format!("More from {}", short(&from)), &same_home, &|l, item| {
        // A device named as its plugin is says where it sits instead.
        if item.row.plugin.is_empty() || item.row.plugin.eq_ignore_ascii_case(&l.name) {
            item.row.place.clone()
        } else {
            item.row.plugin.clone()
        }
    }));
    if !plugin.is_empty() {
        let same = |i: &Item| i.row.plugin.eq_ignore_ascii_case(plugin);
        lists.push(others(format!("More {}", short(plugin)), &same, &|l, _| l.from.clone()));
    }
    lists.retain(|l| l.count > 0);
    lists
}

/// The folder a file is in, whichever system wrote its path.
fn folder_of(path: &str) -> &str {
    path.rfind(['\\', '/']).map_or("", |at| &path[..at])
}

/// A name cut to fit on a tab.
fn short(name: &str) -> String {
    const MOST: usize = 24;
    if name.chars().count() <= MOST {
        return name.to_owned();
    }
    let cut: String = name.chars().take(MOST - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Where a file of a type can be loaded, as a sentence.
pub fn load_hint(extension: &str) -> String {
    let hint = filter::load_hint(extension);
    if hint.is_empty() {
        return String::new();
    }
    let mut c = hint.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect::<String>() + ".").unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------------------------
// What can be done with a line

/// The Sounds section's actions, by their shortcut ids (see `shortcuts::PRESETS_ACTIONS`).
pub mod act {
    pub const EXPORT: &str = "presets.export";
    pub const TO_BITWIG: &str = "presets.toBitwig";
    /// Audition in Bitwig (a preset on a track of its own, playing a part), and Stop in Bitwig while it plays.
    pub const AUDITION: &str = "presets.audition";
    /// Keep an audition in Bitwig: its track stays, as Send to Bitwig would have left it.
    pub const KEEP: &str = "presets.keepAudition";
    pub const EXPORT_SHOWN: &str = "presets.exportShown";
    /// Put a Serum 1 sound in Serum 2's user presets (Serum 2 loads Serum 1's `.fxp` files as they are).
    pub const TO_SERUM2: &str = "presets.toSerum2";
    /// The same for every Serum 1 sound shown.
    pub const SERUM2_SHOWN: &str = "presets.serum2Shown";
    pub const REVEAL: &str = "presets.reveal";
    /// The sound's song on the Songs page (Show in Songs, as Plugins has it).
    pub const SHOW_IN_SONGS: &str = "presets.showInSongs";
    pub const COPY_PATH: &str = "presets.copyPath";
    pub const USE_GUESS: &str = "presets.useGuess";
    /// A part fix: this, then the part's key ("presets.part.bass").
    pub const PART: &str = "presets.part.";
}

/// One thing the card or the right-click menu offers: its words, its id, and whether it can be used now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub text: String,
    pub id: &'static str,
    pub enabled: bool,
}

fn offer(text: &str, id: &'static str, enabled: bool) -> Offer {
    Offer { text: text.into(), id, enabled }
}

/// Whether the picked line is being auditioned in Bitwig: not, starting (its track going in), or playing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hearing {
    #[default]
    Off,
    Starting,
    Playing,
}

/// What the picked line offers, in the card's order. `busy` while an export runs; `hearing` says whether this line is
/// being auditioned (then Audition is Stop in Bitwig, and Keep in Bitwig shows beside it once it plays).
pub fn offers(i: &Item, busy: bool, hearing: Hearing) -> Vec<Offer> {
    let ext = i.row.extension.to_lowercase();
    let file = i.is_file();
    // A Bitwig preset file, or a sound or plugin preset file a Bitwig preset can be made from (a song's waits for an
    // export to finish). A .fxp, .fxb or .vstpreset file goes as a Bitwig preset made from it, as a drag does (PR-3).
    let bitwig = (file && ext == ".bwpreset") || can_be_bitwig(&ext);
    // Every card's order (the UX review of 10 Nov, B2): hearing it first (the lit button), then into the DAW, then
    // showing and copying.
    let mut out = Vec::new();
    match hearing {
        // Stop always works, so a part never plays on with no way to stop it from here.
        Hearing::Starting => out.push(offer("Stop in Bitwig", act::AUDITION, true)),
        Hearing::Playing => {
            out.push(offer("Stop in Bitwig", act::AUDITION, true));
            out.push(offer("Keep in Bitwig", act::KEEP, true));
        }
        Hearing::Off => out.push(offer("Audition in Bitwig", act::AUDITION, bitwig && (file || !busy))),
    }
    // A preset file is already a file: send a Bitwig one into Bitwig, show it, copy where it is. A song's sound can
    // be exported as one too.
    out.push(offer("Send to Bitwig", act::TO_BITWIG, bitwig && !busy));
    if !file {
        out.push(offer("Export", act::EXPORT, !busy));
        if is_serum_1(i) {
            out.push(offer("Put in Serum 2", act::TO_SERUM2, !busy));
        }
    }
    if file {
        out.push(offer("Show in folder", act::REVEAL, true));
        out.push(offer("Copy path", act::COPY_PATH, true));
    } else {
        out.push(offer("Show in Songs", act::SHOW_IN_SONGS, true));
        out.push(offer("Show the song's file", act::REVEAL, true));
        out.push(offer("Copy the song's path", act::COPY_PATH, true));
    }
    out
}

/// Whether a line is a song's Serum 1 sound, which Serum 2 can load once it's in its presets folder. A preset file
/// isn't: Serum 2 finds Serum 1's own presets folder by itself.
pub fn is_serum_1(i: &Item) -> bool {
    !i.is_file() && mo_presets::serum2::is_serum_1(&i.row.plugin)
}

/// How many of the lines shown are songs' Serum 1 sounds ([`is_serum_1`]).
pub fn serum_1_count(items: &[Item], shown: &[usize]) -> usize {
    shown.iter().filter(|&&n| items.get(n).is_some_and(is_serum_1)).count()
}

/// What To Serum 2 puts in for the lines shown: each save with its song's name and its Serum 1 sounds ([`is_serum_1`]),
/// each with its part (your fix in `fixes`, else the line's), songs in list order; and how many sounds that is.
pub fn serum2_plan(
    items: &[Item],
    shown: &[usize],
    fixes: &Fixes,
) -> (Vec<(String, String, Vec<mo_presets::serum2::Pick>)>, usize) {
    let mut plan: Vec<(String, String, Vec<mo_presets::serum2::Pick>)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut count = 0;
    for i in shown.iter().filter_map(|&n| items.get(n)).filter(|i| is_serum_1(i)) {
        let Source::Song { save, key } = &i.row.source else { continue };
        let pick = mo_presets::serum2::Pick { key: key.clone(), part: i.role_with(fixes) };
        let n = *at.entry(save.as_str()).or_insert_with(|| {
            plan.push((save.clone(), i.song.clone(), Vec::new()));
            plan.len() - 1
        });
        plan[n].2.push(pick);
        count += 1;
    }
    (plan, count)
}

/// What a put in Serum 2 says when it's done: how many went (or were there already), where, and what couldn't go.
/// `picked` is how many sounds the saves it read were asked for: the ones that didn't go are those not in `done`'s
/// files, since one line of trouble can stand for many sounds (a save where none could go, or picks gone from a save
/// read again: the whole-app review of 26 Nov, PZ-5).
pub fn serum2_summary(done: &[Exported], failed_saves: &[String], picked: usize) -> String {
    let files: usize = done.iter().map(|e| e.files.len()).sum();
    let mut text = if files == 0 {
        "No Serum 1 sounds went into Serum 2.".to_owned()
    } else {
        format!(
            "{} Serum 1 {} in Serum 2's presets, under User › {}, a folder for each part: load {} from Serum 2's \
             browser.",
            thousands(files),
            if files == 1 { "sound is" } else { "sounds are" },
            mo_presets::serum2::FROM_SONGS,
            if files == 1 { "it" } else { "them" },
        )
    };
    let failed: Vec<&String> = done.iter().flat_map(|e| &e.failed).chain(failed_saves).collect();
    if !failed.is_empty() {
        // Every line of trouble is at least one sound.
        let sounds = picked.saturating_sub(files).max(failed.len());
        text += &format!(
            " {} couldn't go: {}",
            thousands(sounds),
            failed.iter().map(|f| f.as_str()).collect::<Vec<_>>().join("; ")
        );
        if !text.ends_with('.') {
            text.push('.');
        }
    }
    text
}

/// Which line an audition is of, however the list is filtered or sorted meanwhile: its song's save and the sound's key
/// there, or the preset file.
pub fn audition_id(i: &Item) -> String {
    match &i.row.source {
        Source::Song { save, key } => format!("{save}\0{key}"),
        Source::File { .. } => i.path().to_owned(),
    }
}

/// Whether `id` is the line's [`audition_id`], worked out without making it (Ctrl+K looks through every line, PR-1).
pub fn has_audition_id(i: &Item, id: &str) -> bool {
    match &i.row.source {
        Source::Song { save, key } => id.split_once('\0').is_some_and(|(s, k)| s == save && k == key),
        Source::File { .. } => !id.contains('\0') && i.path() == id,
    }
}

/// Whether a sound's settings can go into a Bitwig preset: a VST2 or VST3 plugin's (not an FL plugin's own state).
pub fn can_be_bitwig(extension: &str) -> bool {
    !mo_presets::bitwig::state_format(extension).is_empty()
}

/// The part fixes on the right-click menu and the card: each part (the one set marked), then Use the guess.
pub fn part_offers(i: &Item) -> Vec<(String, String, bool)> {
    let mut out: Vec<(String, String, bool)> = Role::ALL
        .iter()
        .map(|r| (r.label().to_owned(), format!("{}{}", act::PART, r.key()), i.row.fixed == Some(*r)))
        .collect();
    if i.row.fixed.is_some() {
        out.push(("Use the guess".into(), act::USE_GUESS.into(), false));
    }
    out
}

/// The parts the card's menu lists.
pub fn part_choices() -> Vec<&'static str> {
    Role::ALL.iter().map(|r| r.label()).collect()
}

/// The fix a pick on the card's part menu asks for: that part, or the guess again for "".
pub fn part_pick_id(label: &str) -> Option<String> {
    if label.is_empty() {
        return Some(act::USE_GUESS.to_owned());
    }
    Role::ALL.iter().find(|r| r.label() == label).map(|r| format!("{}{}", act::PART, r.key()))
}

/// The part a fix id names ("presets.part.bass" is Bass).
pub fn part_of(id: &str) -> Option<Role> {
    Role::from_key(id.strip_prefix(act::PART)?)
}

/// What to export for the lines shown (Export these): each save with the keys of its sounds shown, songs in list
/// order. Preset files aren't exported (they're files already), and are counted.
pub fn export_plan(items: &[Item], shown: &[usize]) -> (Vec<(String, Vec<String>)>, usize) {
    let mut order: Vec<String> = Vec::new();
    let mut by: HashMap<String, Vec<String>> = HashMap::new();
    let mut files = 0;
    for &i in shown {
        match &items[i].row.source {
            Source::Song { save, key } => by
                .entry(save.clone())
                .or_insert_with(|| {
                    order.push(save.clone());
                    Vec::new()
                })
                .push(key.clone()),
            Source::File { .. } => files += 1,
        }
    }
    (order.into_iter().map(|s| (by.remove(&s).unwrap_or_default(), s)).map(|(k, s)| (s, k)).collect(), files)
}

/// The free room an export of the sounds shown leaves on the drive it writes to, as a folder move keeps (PS-3): his C:
/// is nearly full, and Windows and his DAWs' autosaves need room there too.
pub const EXPORT_HEADROOM: u64 = 2 << 30;

/// Whether an export of the sounds shown may write its next save, from the free room on the export folder's drive
/// (`None` when it can't be told, which doesn't stop it). `Err` is the card's line saying why it stopped, or didn't
/// start, with what was written so far (`done`, saves) when it had begun.
pub fn export_room(free: Option<u64>, folder: &str, done: usize) -> Result<(), String> {
    match free {
        Some(free) if free < EXPORT_HEADROOM => {
            let so_far = if done == 0 {
                "Nothing was exported".to_owned()
            } else {
                format!("It stopped after {} saves", crate::backup::thousands(done))
            };
            Err(format!(
                "{so_far}: only {} is free on the drive of {folder}, and an export keeps {} free. Make room there, or \
                 pick an export folder on another drive in Settings.",
                crate::data_move::size_text(free),
                crate::data_move::size_text(EXPORT_HEADROOM)
            ))
        }
        _ => Ok(()),
    }
}

/// Whether To Serum 2 may write its next save's sounds, from the free room on the drive of the Documents folder
/// (`folder`) Serum 2's presets are in (`None` when it can't be told, which doesn't stop it). As [`export_room`]: his
/// C: is nearly full, so it keeps [`EXPORT_HEADROOM`] free (the whole-app review of 26 Nov, PZ-4). `Err` is the card's
/// line saying why it stopped, or didn't start, with how many saves it had done (`done`).
pub fn serum2_room(free: Option<u64>, folder: &str, done: usize) -> Result<(), String> {
    match free {
        Some(free) if free < EXPORT_HEADROOM => {
            let so_far = if done == 0 {
                "No sounds went into Serum 2".to_owned()
            } else {
                format!("It stopped after {} saves", crate::backup::thousands(done))
            };
            Err(format!(
                "{so_far}: only {} is free on the drive of {folder}, where Serum 2 keeps its presets, and the app \
                 keeps {} free there. Make room on that drive, then try again.",
                crate::data_move::size_text(free),
                crate::data_move::size_text(EXPORT_HEADROOM)
            ))
        }
        _ => Ok(()),
    }
}

/// The card's line about an export: what was written, how many also as Bitwig presets, what failed, and which
/// plugins could get a Bitwig preset after one save in Bitwig (the C# `ExportSummary`). `without` is those plugins.
/// `picked` is how many sounds the saves it read were asked for: as in [`serum2_summary`], one line of trouble can
/// stand for many sounds (a whole save on a drive that's unplugged).
pub fn export_summary(done: &[Exported], without: &[String], failed_saves: &[String], picked: usize) -> String {
    let files: Vec<&String> = done.iter().flat_map(|e| &e.files).collect();
    // A .bwpreset made beside a sound's own file (same name, another ending) is the extra; a Bitwig device's sound is
    // a .bwpreset on its own, and counts as a preset.
    let is_bw = |f: &str| f.to_lowercase().ends_with(".bwpreset");
    let stem = |f: &str| f.rsplit_once('.').map_or(f, |(s, _)| s).to_lowercase();
    let own: HashSet<String> = done
        .iter()
        .flat_map(|e| e.files.iter().filter(|f| !is_bw(f)).map(move |f| (e.folder.clone(), stem(f))))
        .map(|(folder, s)| format!("{}|{s}", folder.display()))
        .collect();
    let bitwig = done
        .iter()
        .flat_map(|e| e.files.iter().filter(|f| is_bw(f)).map(move |f| format!("{}|{}", e.folder.display(), stem(f))))
        .filter(|k| own.contains(k))
        .count();
    let plain = files.len() - bitwig;
    let beside = beside(done);
    // Every one of them in a numbered folder: said in the same breath.
    let into = match beside.as_slice() {
        [(folder, _)] if done.len() == 1 => format!(" into \"{folder}\""),
        _ => String::new(),
    };
    let mut text = if files.is_empty() {
        "Nothing was exported.".to_owned()
    } else if files.len() == 1 {
        format!("Exported {}{into}.", files[0])
    } else {
        format!("Exported {} preset{}{into}", thousands(plain), if plain == 1 { "" } else { "s" })
    };
    if bitwig > 0 {
        let how_many = if bitwig == plain { "all".to_owned() } else { thousands(bitwig) };
        text += &format!(", {how_many} also as Bitwig presets (.bwpreset) that load in Bitwig with their settings.");
    } else if !text.ends_with('.') {
        text.push('.');
    }
    if done.len() > 1 {
        match beside.as_slice() {
            [] => {}
            [(folder, _)] => text += &format!(" One song's are in \"{folder}\"."),
            [(folder, _), ..] => {
                text += &format!(" {} songs' are in numbered folders, like \"{folder}\".", thousands(beside.len()))
            }
        }
    }
    let failed: Vec<&String> = done.iter().flat_map(|e| &e.failed).chain(failed_saves).collect();
    if !failed.is_empty() {
        // Every line of trouble is at least one sound (or its Bitwig preset).
        let missing = picked.saturating_sub(plain).max(failed.len());
        text += &format!(
            " {} couldn't be: {}{}",
            thousands(missing),
            failed.iter().take(2).map(|s| s.as_str()).collect::<Vec<_>>().join("; "),
            if failed.len() > 2 { format!(" and {} more.", failed.len() - 2) } else { ".".into() }
        );
    }
    if let Some(w) = done.iter().find_map(|e| e.warning.as_deref()) {
        text += &format!(" {w}");
    }
    if !without.is_empty() {
        let more = if without.len() > 3 { format!(" and {} more", without.len() - 3) } else { String::new() };
        text += &format!(
            " For a Bitwig preset of {}{more}, save a preset of any plugin of the same kind (VST2 or VST3) once in \
             Bitwig, then export again.",
            without.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
        );
    }
    text
}

/// The saves whose presets went to a numbered folder: its name ("Demo (2)"), and the name without the number.
fn beside(done: &[Exported]) -> Vec<(String, &str)> {
    let went = done.iter().filter(|e| !e.files.is_empty());
    went.filter_map(|e| Some((e.song_folder(), e.beside.as_deref()?))).collect()
}

/// Why an export's presets went to a numbered folder ([`export_summary`] says which), for the "i" beside that line; ""
/// when none did.
pub fn export_why(done: &[Exported]) -> String {
    match beside(done).as_slice() {
        [] => String::new(),
        [(_, first)] => format!(
            "\"{first}\" had another song's presets or an older export in it, so it was left as it is. Exports of this \
             song go to its own folder from now on."
        ),
        _ => "The folders with just the songs' names had other songs' presets or older exports in them, so they were \
              left as they are. Exports of these songs go to their own folders from now on."
            .to_owned(),
    }
}

/// The card's line once a preset is in Bitwig.
pub fn sent_words(name: &str) -> String {
    format!("{name} is in Bitwig, on a new track.")
}

/// The card's line when a preset couldn't go into Bitwig: why, and that it's shown to drag in instead.
pub fn send_failed(why: &str) -> String {
    format!(
        "Couldn't put it into Bitwig: {}. The Bitwig preset is shown in its folder: drag it onto a track.",
        said(why)
    )
}

/// The card's line when a Bitwig preset made from a plugin's own preset file (in Temp, as `temp_name`) couldn't go
/// into Bitwig (PS-2). `kept` is the name it was kept under to drag in by hand, when it could be kept: that name
/// stands in for the Temp one in `why`. When it couldn't, the plugin's own file is no use on a track, so it says so.
pub fn made_send_failed(why: &str, temp_name: &str, kept: Option<&str>) -> String {
    match kept {
        Some(kept) => send_failed(&why.replace(temp_name, kept)),
        None => format!(
            "Couldn't put it into Bitwig: {}. No Bitwig preset could be kept to drag in: press Send to Bitwig again \
             once Bitwig is open.",
            said(&why.replace(temp_name, "the Bitwig preset"))
        ),
    }
}

/// `why` as the middle of a sentence's words: no full stop, a capital first letter.
fn said(why: &str) -> String {
    let why = why.trim_end_matches('.');
    let mut c = why.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------------------------
// The Curves section

/// The Curves section's actions, by their shortcut ids (see `shortcuts::CURVES_ACTIONS`).
pub mod curve_act {
    pub const TO_BITWIG: &str = "curves.toBitwig";
    pub const REVEAL: &str = "curves.reveal";
    pub const RENAME: &str = "curves.rename";
    pub const HIDE: &str = "curves.hide";
    pub const OPEN_SONG: &str = "curves.revealSong";
    pub const SHOW_IN_SONGS: &str = "curves.showInSongs";
    pub const HEAR: &str = "curves.hear";
    pub const UNDO: &str = "curves.undo";
    pub const REDO: &str = "curves.redo";
    pub const SAVE_AS_NEW: &str = "curves.saveAsNew";
    pub const REVERSE: &str = "curves.reverse";
    pub const FLIP: &str = "curves.flip";
    pub const STEPS: &str = "curves.steps";
    pub const KEEP_CLIP: &str = "curves.keepClip";
    pub const CUT_TIME: &str = "curves.cutTime";
    pub const HIGHLIGHT_ALL: &str = "curves.highlightAll";
    pub const NUDGE_LEFT: &str = "curves.nudgeLeft";
    pub const NUDGE_RIGHT: &str = "curves.nudgeRight";
    pub const QUANTISE: &str = "curves.quantise";
    pub const REMOVE_POINTS: &str = "curves.removePoints";
    pub const RANDOMISE: &str = "curves.randomise";
    pub const METRONOME: &str = "curves.metronome";
    pub const FASTER: &str = "curves.faster";
    pub const SLOWER: &str = "curves.slower";
}

/// What the curves list is filtered by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CurveFilters {
    pub search: String,
    /// Only curves found in one of these ways; none for every way.
    pub kinds: Vec<SourceKind>,
    /// Only curves of these shapes, rhythms and feels ([`curve_groups`]); none for any.
    pub shapes: Vec<Shape>,
    pub rhythms: Vec<Rhythm>,
    pub feels: Vec<Feel>,
    /// "Other speeds too": the rhythms picked let through curves that go at them played at half or double speed
    /// ([`curve_groups::OTHER_SPEEDS`]); they're sent stretched.
    pub other_speeds: bool,
    /// Show the curves you hid.
    pub hidden: bool,
}

/// The name a curve saved from the editor starts with: the name of the curve it was made from, marked as edited
/// once ("Riser (edited)", and again "Riser (edited)", not "Riser (edited) (edited)").
pub fn edited_name(from: &str) -> String {
    const MARK: &str = " (edited)";
    let from = from.trim();
    if from.is_empty() {
        "New curve".to_owned()
    } else if from.ends_with(MARK) {
        from.to_owned()
    } else {
        format!("{from}{MARK}")
    }
}

/// The curves list's filters by what kind of curve it is, by their chip ids.
pub const CURVE_SHAPE: &str = "curve-shape";
pub const CURVE_RHYTHM: &str = "curve-rhythm";
pub const CURVE_FEEL: &str = "curve-feel";

pub fn kind_label(k: SourceKind) -> &'static str {
    match k {
        SourceKind::FlKnobMoves => "FL knob moves",
        SourceKind::BitwigClip => "Bitwig clips",
        SourceKind::BitwigCurve => "Bitwig's library",
        SourceKind::PluginShape => "Plugin shapes",
        SourceKind::Made => "Made in the editor",
    }
}

pub const KINDS: [SourceKind; 5] = [
    SourceKind::FlKnobMoves,
    SourceKind::BitwigClip,
    SourceKind::BitwigCurve,
    SourceKind::PluginShape,
    SourceKind::Made,
];

pub fn kind_from(l: &str) -> Option<SourceKind> {
    KINDS.into_iter().find(|k| kind_label(*k) == l)
}

impl CurveFilters {
    /// Whether it was found in one of the ways picked (or none is picked).
    fn found_in(&self, c: &Curve) -> bool {
        self.kinds.is_empty() || c.sources.iter().any(|s| self.kinds.contains(&s.kind))
    }

    pub fn any(&self) -> bool {
        !self.kinds.is_empty() || !self.shapes.is_empty() || !self.rhythms.is_empty() || !self.feels.is_empty()
    }

    /// "Clear filters": nothing is picked in Found in, Shape, Rhythm and Feel. The search and the ticks stay.
    pub fn clear(&mut self) {
        self.kinds.clear();
        self.shapes.clear();
        self.rhythms.clear();
        self.feels.clear();
    }

    /// Picks or unpicks a way curves are found, by its words: more than one can be picked.
    pub fn toggle_kind(&mut self, label: &str) {
        chips::toggle_as(&mut self.kinds, label, true, kind_label, kind_from);
    }

    /// Picks or unpicks a shape, rhythm or feel (by its chip id and words): more than one of each can be picked.
    pub fn toggle_group(&mut self, chip: &str, label: &str) {
        match chip {
            CURVE_SHAPE => chips::toggle_as(&mut self.shapes, label, true, |s| s.label(), Shape::from_label),
            CURVE_RHYTHM => chips::toggle_as(&mut self.rhythms, label, true, |r| r.label(), Rhythm::from_label),
            CURVE_FEEL => chips::toggle_as(&mut self.feels, label, true, |f| f.label(), Feel::from_label),
            _ => {}
        }
    }

    /// Takes off a shape, rhythm or feel filter's picks, by its chip id.
    pub fn clear_group(&mut self, chip: &str) {
        match chip {
            CURVE_SHAPE => self.shapes.clear(),
            CURVE_RHYTHM => self.rhythms.clear(),
            CURVE_FEEL => self.feels.clear(),
            _ => {}
        }
    }

    /// Whether its shape, rhythm and feel let it through, leaving out the filter `but` (to count that one's choices).
    fn groups_pass(&self, g: &Groups, but: Option<&str>) -> bool {
        (but == Some(CURVE_SHAPE) || self.shapes.is_empty() || self.shapes.contains(&g.shape))
            && (but == Some(CURVE_RHYTHM) || self.speed(g).is_some())
            && (but == Some(CURVE_FEEL) || self.feels.is_empty() || self.feels.contains(&g.feel))
    }

    /// The speed a curve is shown at for the rhythms picked: 1 at its own (or when none is picked), half or double
    /// with "Other speeds too" when that's how it goes at one; None when it doesn't go at any.
    pub fn speed(&self, g: &Groups) -> Option<f64> {
        if self.rhythms.is_empty() || self.rhythms.iter().any(|r| g.goes_at(*r)) {
            return Some(1.0);
        }
        if !self.other_speeds {
            return None;
        }
        curve_groups::OTHER_SPEEDS.into_iter().find(|&s| self.rhythms.iter().any(|r| goes_at_speed(g, *r, s)))
    }
}

fn curve_texts(c: &Curve) -> Vec<String> {
    let mut out = vec![c.name.clone()];
    for s in &c.sources {
        out.extend([s.song.clone(), s.device.clone(), s.setting.clone(), s.name.clone()]);
    }
    out
}

/// What the curves list searches and sorts a curve by, worked out once when the curves are read or one changes, so a
/// key typed in the search makes no copies (H-5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CurveKey {
    /// Every text a search looks in, in lower case, joined.
    words: String,
    /// Its newest place's time.
    newest: i64,
    /// Its name in lower case.
    name: String,
    /// What kind of curve it is.
    pub groups: Groups,
}

impl CurveKey {
    /// Draws the curve to sort it into its kinds ([`curve_groups::of`]), so not on the window's thread for many.
    pub fn of(c: &Curve) -> CurveKey {
        CurveKey {
            words: curve_texts(c).iter().map(|t| t.to_lowercase()).collect::<Vec<_>>().join("\u{1f}"),
            newest: c.sources.iter().map(|s| s.modified).max().unwrap_or(0),
            name: c.name.to_lowercase(),
            groups: curve_groups::of(
                &c.points,
                c.length_beats,
                c.sources.iter().any(|s| s.kind == SourceKind::PluginShape),
            ),
        }
    }

    /// Every curve's, side by side on the shared threads. Not on the window's thread.
    pub fn all(curves: &[Curve]) -> Vec<CurveKey> {
        use rayon::prelude::*;
        curves.par_iter().map(CurveKey::of).collect()
    }
}

/// The curves shown, as places in `curves`: newest found first (by their newest place), then by name. With them, the
/// Found in filter as its chips show it: each way curves are found, with how many of them the search and Show hidden
/// let through. Both come from one look at each curve, as this runs with each key typed in the search. `keys` are
/// [`CurveKey::all`] of `curves`.
pub fn shown_curves(curves: &[Curve], keys: &[CurveKey], f: &CurveFilters) -> (Vec<usize>, Filter) {
    let shown = shown_curves_all(curves, keys, f);
    (shown.lines, shown.found_in)
}

/// Whether a curve played at `speed` goes at the note length `r` (each note length of it, the parts of a Mixed one).
fn goes_at_speed(g: &Groups, r: Rhythm, speed: f64) -> bool {
    g.rhythms.iter().any(|x| x.at_speed(speed) == Some(r))
}

/// The curves shown and every filter's chips: [`shown_curves`], with the shape, rhythm and feel filters too.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShownCurves {
    pub lines: Vec<usize>,
    /// The speed each line is shown at, beside [`ShownCurves::lines`]: 1, or half or double with "Other speeds too".
    pub speeds: Vec<f64>,
    pub found_in: Filter,
    pub shape: Filter,
    pub rhythm: Filter,
    pub feel: Filter,
}

/// [`shown_curves`] with the shape, rhythm and feel chips: each choice with how many curves it would show with every
/// other filter as it is (Solomon's rule for every filter); a choice nothing has isn't shown, unless it's picked.
pub fn shown_curves_all(curves: &[Curve], keys: &[CurveKey], f: &CurveFilters) -> ShownCurves {
    let words: Vec<String> = f.search.split_whitespace().map(str::to_lowercase).collect();
    let passes =
        |c: &Curve, k: &CurveKey| (f.hidden || !c.hidden) && words.iter().all(|w| k.words.contains(w.as_str()));
    let mut found = [0usize; KINDS.len()];
    let mut shapes = [0usize; Shape::ALL.len()];
    let mut rhythms = [0usize; Rhythm::ALL.len()];
    let mut feels = [0usize; Feel::ALL.len()];
    let mut out = Vec::new();
    for (i, (c, k)) in curves.iter().zip(keys).enumerate().filter(|(_, (c, k))| passes(c, k)) {
        let g = &k.groups;
        let found_in = f.found_in(c);
        if f.groups_pass(g, None) {
            for (n, kind) in found.iter_mut().zip(KINDS) {
                if c.sources.iter().any(|s| s.kind == kind) {
                    *n += 1;
                }
            }
        }
        if found_in && f.groups_pass(g, Some(CURVE_SHAPE)) {
            for (n, s) in shapes.iter_mut().zip(Shape::ALL) {
                *n += usize::from(g.shape == s);
            }
        }
        if found_in && f.groups_pass(g, Some(CURVE_RHYTHM)) {
            for (n, r) in rhythms.iter_mut().zip(Rhythm::ALL) {
                let other = || f.other_speeds && curve_groups::OTHER_SPEEDS.iter().any(|&s| goes_at_speed(g, r, s));
                *n += usize::from(g.goes_at(r) || other());
            }
        }
        if found_in && f.groups_pass(g, Some(CURVE_FEEL)) {
            for (n, x) in feels.iter_mut().zip(Feel::ALL) {
                *n += usize::from(g.feel == x);
            }
        }
        if found_in && f.groups_pass(g, None) {
            out.push((i, f.speed(g).unwrap_or(1.0)));
        }
    }
    out.sort_by(|&(a, _), &(b, _)| keys[b].newest.cmp(&keys[a].newest).then_with(|| keys[a].name.cmp(&keys[b].name)));
    let (out, speeds) = out.into_iter().unzip();
    let choices: Vec<(String, String)> =
        KINDS.iter().zip(found).map(|(&k, n)| (kind_label(k).to_owned(), thousands(n))).collect();
    let picked: Vec<String> = f.kinds.iter().map(|&k| kind_label(k).to_owned()).collect();
    ShownCurves {
        lines: out,
        speeds,
        found_in: chips::show(&choices, &picked),
        shape: group_chips(&Shape::ALL, &shapes, &f.shapes, |s| s.label()),
        rhythm: group_chips(&Rhythm::ALL, &rhythms, &f.rhythms, |r| r.label()),
        feel: group_chips(&Feel::ALL, &feels, &f.feels, |x| x.label()),
    }
}

/// A kind filter's chips: its choices that some curve has (or that are picked), with their counts.
fn group_chips<T: Copy + PartialEq>(all: &[T], counts: &[usize], picked: &[T], label: fn(T) -> &'static str) -> Filter {
    let choices: Vec<(String, String)> = all
        .iter()
        .zip(counts)
        .filter(|(t, n)| **n > 0 || picked.contains(t))
        .map(|(t, n)| (label(*t).to_owned(), thousands(*n)))
        .collect();
    let picked: Vec<String> = picked.iter().map(|t| label(*t).to_owned()).collect();
    chips::show(&choices, &picked)
}

/// One line of the curves list, in words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CurveLine {
    pub name: String,
    /// What it moved: "Serum · Cutoff", or where it came from for a library curve; the speed first when it's shown at
    /// another than its own, "Half speed · Serum · Cutoff".
    pub under: String,
    /// "In 3 songs", "In Bitwig's library".
    pub found: String,
    /// How long it was: "4 bars", "3 beats".
    pub length: String,
    pub hidden: bool,
    /// Its shape as path commands in a box three times as wide as high, 300 by 100 (see [`curve_path`], [`SHAPE_BOX`]).
    pub shape: String,
}

/// How long, in bars of four beats where it's whole bars, else in beats.
pub fn beats_words(beats: f64) -> String {
    if beats <= 0.0 {
        return String::new();
    }
    let bars = beats / 4.0;
    let one = |n: f64, what: &str| {
        let text = if (n - n.round()).abs() < 0.01 { format!("{}", n.round() as i64) } else { format!("{n:.1}") };
        format!("{text} {what}{}", if text == "1" { "" } else { "s" })
    };
    if beats >= 4.0 && (bars - bars.round()).abs() < 0.01 { one(bars, "bar") } else { one(beats, "beat") }
}

/// Where a curve was found, in a few words.
pub fn found_words(c: &Curve) -> String {
    let songs: HashSet<&str> = c.sources.iter().filter(|s| s.kind.is_song()).map(|s| s.song.as_str()).collect();
    let has = |k: SourceKind| c.sources.iter().any(|s| s.kind == k);
    let libraries: Vec<&str> =
        [(SourceKind::BitwigCurve, "Bitwig's library"), (SourceKind::PluginShape, "plugin shapes")]
            .into_iter()
            .filter(|(k, _)| has(*k))
            .map(|(_, l)| l)
            .collect();
    let libraries = libraries.join(" and ");
    // A curve saved from the editor is a curve of its own, found in no file.
    if songs.is_empty() && libraries.is_empty() && has(SourceKind::Made) {
        return kind_label(SourceKind::Made).to_owned();
    }
    match songs.len() {
        0 if libraries.is_empty() => String::new(),
        0 => format!("In {libraries}"),
        n => format!(
            "In {} song{}{}",
            thousands(n),
            if n == 1 { "" } else { "s" },
            if libraries.is_empty() { String::new() } else { format!(" and {libraries}") }
        ),
    }
}

fn under_words(c: &Curve) -> String {
    let Some(s) = c.sources.first() else { return String::new() };
    let what = [s.device.as_str(), s.setting.as_str()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>();
    if what.is_empty() { kind_label(s.kind).to_owned() } else { what.join(" · ") }
}

pub fn curve_line(c: &Curve) -> CurveLine {
    curve_line_at(c, 1.0)
}

/// [`curve_line`] for a curve shown at `speed` ([`ShownCurves::speeds`]): its length as it's sent, and the speed at
/// the start of its second row (beside the length there was no room for it).
pub fn curve_line_at(c: &Curve, speed: f64) -> CurveLine {
    let (length, under) = match curve_groups::speed_words(speed) {
        "" => (beats_words(c.length_beats), under_words(c)),
        words => (beats_words(c.length_beats / speed), format!("{} · {}", said(words), under_words(c))),
    };
    CurveLine {
        name: c.name.clone(),
        under,
        found: found_words(c),
        length,
        hidden: c.hidden,
        shape: curve_path(&c.points, SHAPE_BOX.0, SHAPE_BOX.1),
    }
}

/// The box the page draws curves in: a Slint path keeps its shape when it's fitted to its place, so the page's
/// boxes for curves are this shape too (three wide to one high).
pub const SHAPE_BOX: (f64, f64) = (300.0, 100.0);

/// A curve's shape as path commands (for a Slint `Path` with a `w` by `h` viewbox, 0,0 at the top left), value 1 at
/// the top. A bent line between two points is drawn as a quadratic curve leaning toward one corner of the box the
/// two points make: toward the low-then-high corner for a bend above 0, the other way below. Bitwig's own bend maths
/// isn't known, so a bend looks right in direction and strength, not to the pixel.
pub fn curve_path(points: &[CurvePoint], w: f64, h: f64) -> String {
    let at = |p: &CurvePoint| (p.x.clamp(0.0, 1.0) * w, (1.0 - p.y.clamp(0.0, 1.0)) * h);
    let mut out = String::new();
    let Some(first) = points.first() else { return out };
    let (x0, y0) = at(first);
    // A curve whose first point is past the start holds that value from the start.
    out += &format!("M 0 {} L {} {}", num(y0), num(x0), num(y0));
    for pair in points.windows(2) {
        let [a, b] = pair else { continue };
        let (from, (bx, by)) = (at(a), at(b));
        match bend_handle(from, (bx, by), a.bend) {
            None => out += &format!(" L {} {}", num(bx), num(by)),
            Some((cx, cy)) => out += &format!(" Q {} {} {} {}", num(cx), num(cy), num(bx), num(by)),
        }
    }
    if let Some(last) = points.last() {
        let (_, y) = at(last);
        out += &format!(" L {} {}", num(w), num(y));
    }
    out
}

/// Where a bent line from `a` to `b` (in the box's points) leans: the handle of the quadratic curve [`curve_path`]
/// draws it as. None when it's drawn straight: no bend to speak of (or a broken one), or no rise.
fn bend_handle(a: (f64, f64), b: (f64, f64), bend: f64) -> Option<(f64, f64)> {
    // A broken bend (not a number) is straight.
    let bend = if bend.is_finite() { bend.clamp(-1.0, 1.0) } else { 0.0 };
    if bend.abs() < 0.01 || (a.1 - b.1).abs() < 0.01 {
        return None;
    }
    let (mx, my) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    // Above 0: late (stays near the first value, then moves); below: early.
    let (cx, cy) = if bend > 0.0 { (b.0, a.1) } else { (a.0, b.1) };
    let t = bend.abs();
    Some((mx + (cx - mx) * t, my + (cy - my) * t))
}

/// A curve's shape as points across (0 to 1) and up (0 to 1, 1 at the top), joined by straight lines: the line
/// [`curve_path`] draws, each bend in short steps. For a drag's card, which draws it small.
pub fn curve_line_points(points: &[CurvePoint]) -> Vec<(f32, f32)> {
    /// The steps a bend is drawn in: smooth at the card's size.
    const STEPS: u32 = 8;
    let (w, h) = SHAPE_BOX;
    // In the page's box, so a bend is straight where the page draws it straight; up from the bottom.
    let at = |p: &CurvePoint| (p.x.clamp(0.0, 1.0) * w, p.y.clamp(0.0, 1.0) * h);
    let Some(first) = points.first() else { return Vec::new() };
    let (x0, y0) = at(first);
    // Held from the start, as on the page.
    let mut out = vec![(0.0, y0), (x0, y0)];
    for pair in points.windows(2) {
        let [a, b] = pair else { continue };
        let (from, to) = (at(a), at(b));
        match bend_handle(from, to, a.bend) {
            None => out.push(to),
            Some(c) => out.extend((1..=STEPS).map(|i| {
                let t = f64::from(i) / f64::from(STEPS);
                let u = 1.0 - t;
                (u * u * from.0 + 2.0 * u * t * c.0 + t * t * to.0, u * u * from.1 + 2.0 * u * t * c.1 + t * t * to.1)
            })),
        }
    }
    if let Some(last) = points.last() {
        out.push((w, at(last).1));
    }
    out.into_iter().map(|(x, y)| ((x / w) as f32, (y / h) as f32)).collect()
}

fn num(v: f64) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r == r.trunc() { format!("{}", r as i64) } else { format!("{r}") }
}

/// The beat a curve starts at in its song, as "bar 17".
fn bar_words(at: f64) -> String {
    format!("bar {}", (at / 4.0).floor() as i64 + 1)
}

/// How many places a curve's card lists, newest first.
pub const PLACES_UP_TO: usize = 20;

/// A curve's newest places, and how many more there are: a common shape (any ramp) can be found in hundreds, and
/// neither the card nor a menu is a list (H-7).
fn newest_sources(c: &Curve) -> (Vec<&mo_presets::curves::CurveSource>, usize) {
    let mut sources: Vec<&mo_presets::curves::CurveSource> = c.sources.iter().collect();
    sources.sort_by_key(|s| std::cmp::Reverse(s.modified));
    let more = sources.len().saturating_sub(PLACES_UP_TO);
    sources.truncate(PLACES_UP_TO);
    (sources, more)
}

/// The words "N more places" for the places a card or menu leaves out.
fn more_places(more: usize) -> String {
    format!("And {} more {}", thousands(more), if more == 1 { "place" } else { "places" })
}

/// The editor card's line of facts about the picked curve, as found: its length and points ("1 bar · 9 points"),
/// then where it was found ("In 2 songs"; empty for one found nowhere).
pub fn curve_facts_line(c: &Curve) -> (String, String) {
    let points = format!("{} point{}", thousands(c.points.len()), if c.points.len() == 1 { "" } else { "s" });
    let length = beats_words(c.length_beats);
    let facts = if length.is_empty() { points } else { format!("{length} · {points}") };
    (facts, found_words(c))
}

/// One line of the menu under the editor card's "In 2 songs": a place the curve was found, and its save when it's a
/// song's (the line then shows that song on the Songs page).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundLine {
    pub text: String,
    pub save: Option<String>,
}

/// The places a curve was found, newest first, for the menu under the editor card's "In 2 songs": each song with
/// the clip's name and its bar, a library's by what kind it is, and a last line counting the ones left out.
pub fn curve_found_lines(c: &Curve) -> Vec<FoundLine> {
    let (sources, more) = newest_sources(c);
    let mut lines: Vec<FoundLine> = sources
        .into_iter()
        .map(|s| {
            let mut words = vec![s.song.clone()];
            if !s.name.is_empty() && s.name != s.song {
                words.push(s.name.clone());
            }
            if !s.kind.is_song() {
                words.push(kind_label(s.kind).to_owned());
            }
            // What it moved: two places in one song at one bar are told apart by it.
            words.extend([&s.device, &s.setting].into_iter().filter(|t| !t.is_empty()).cloned());
            if s.kind.is_song() {
                words.push(bar_words(s.at));
            }
            FoundLine { text: words.join(" · "), save: s.kind.is_song().then(|| s.path.clone()) }
        })
        .collect();
    if more > 0 {
        lines.push(FoundLine { text: more_places(more), save: None });
    }
    lines
}

/// What the picked curve offers, in the card's order.
/// `edited`: the curve has changes in the editor that aren't saved. These act on the curve as it was found, so
/// saving to Bitwig waits until the edits are saved as a curve of their own (it would save the old shape).
pub fn curve_offers(c: &Curve, has_bitwig: bool, edited: bool) -> Vec<Offer> {
    let in_song = c.sources.iter().any(|s| s.kind.is_song());
    vec![
        offer("Save to Bitwig's curves", curve_act::TO_BITWIG, has_bitwig && !edited),
        offer("Hear it on a tone", curve_act::HEAR, !c.points.is_empty()),
        offer("Show curve file", curve_act::REVEAL, true),
        offer("Rename", curve_act::RENAME, true),
        offer(if c.hidden { "Show again" } else { "Hide" }, curve_act::HIDE, true),
        offer("Show in Songs", curve_act::SHOW_IN_SONGS, in_song),
        offer("Show the song's file", curve_act::OPEN_SONG, in_song),
    ]
}

/// The Curves section's line under the title.
pub fn curves_summary(total: usize, shown: usize, hidden: usize) -> String {
    if total == 0 {
        return String::new();
    }
    let what = format!("{} curve{}", thousands(total - hidden), if total - hidden == 1 { "" } else { "s" });
    let hid = if hidden > 0 { format!(", {} hidden", thousands(hidden)) } else { String::new() };
    if shown == total - hidden || shown == total {
        format!("{what}{hid}")
    } else {
        format!("Showing {} of {what}{hid}", thousands(shown))
    }
}

/// The curves list's words when it shows nothing.
pub fn curves_empty(
    total: usize,
    shown: usize,
    reading: bool,
    failed: Option<&str>,
    filtered: bool,
) -> (String, String) {
    if shown > 0 {
        return (String::new(), String::new());
    }
    // Only in place of an empty list: what's kept still shows when the look for new ones fails.
    if total == 0
        && let Some(why) = failed
    {
        return ("Couldn't read the curves".into(), why.to_owned());
    }
    if total == 0 {
        return if reading {
            ("Looking for curves".into(), "Each song is read once; after that the curves show at once.".into())
        } else {
            (
                "No curves yet".into(),
                "Curves are the shapes your settings moved in: FL Studio knob moves recorded into patterns, Bitwig \
                 automation clips, and the curves in Bitwig's library."
                    .into(),
            )
        };
    }
    if filtered {
        return ("No curves match".into(), "Try fewer filters or other words, or show the hidden ones.".into());
    }
    ("No curves match".into(), "Try other words, or show the hidden ones.".into())
}

/// The scan's progress line: "Looking for curves: 120 of 800 songs".
pub fn curves_busy(done: usize, total: usize) -> String {
    if total == 0 {
        "Looking for curves…".into()
    } else {
        format!("Looking for curves: {} of {} saves", thousands(done), thousands(total))
    }
}

/// The Sounds section's reading line.
pub fn sounds_busy(done: usize, total: usize) -> String {
    if total == 0 {
        "Reading your songs…".into()
    } else {
        format!("Reading the sounds in your songs: {} of {}", thousands(done), thousands(total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mo_presets::curves::CurveSource;
    use mo_presets::role::Guess;

    fn row(name: &str, plugin: &str, role: Option<Role>, save: &str) -> PresetRow {
        PresetRow {
            source: Source::Song {
                save: save.into(),
                key: format!("{}|{}", name.to_lowercase(), plugin.to_lowercase()),
            },
            name: name.into(),
            plugin: plugin.into(),
            kind: PluginKind::Instrument,
            native: false,
            place: name.into(),
            extension: ".fxp".into(),
            guess: Guess {
                role,
                basis: mo_presets::role::Basis::Notes,
                reason: "low notes".into(),
                octave_checked: true,
                weak: false,
            },
            plays_nothing: false,
            hash: format!("h-{name}-{plugin}"),
            fixed: None,
        }
    }

    fn file(name: &str, path: &str) -> PresetRow {
        PresetRow {
            source: Source::File { path: path.into() },
            hash: String::new(),
            extension: ".bwpreset".into(),
            place: "Presets".into(),
            ..row(name, "Polysynth", None, "")
        }
    }

    fn items() -> Vec<Item> {
        vec![
            Item::new(row("Sub", "Serum", Some(Role::Bass), "/s/Didums_77.flp"), "Didums".into(), Some(2026)),
            Item::new(row("Hook", "Serum", Some(Role::Lead), "/s/Didums_77.flp"), "Didums".into(), Some(2026)),
            Item::new(
                PresetRow {
                    native: true,
                    kind: PluginKind::Effect,
                    ..row("Limiter", "Fruity Limiter", None, "/s/Old.flp")
                },
                "Old".into(),
                Some(2019),
            ),
            Item::new(file("Warm Pad", "/b/Presets/Warm Pad.bwpreset"), String::new(), Some(2024)),
        ]
    }

    #[test]
    fn what_the_library_knows_of_a_plugin_tells_a_synth_from_an_effect() {
        let mut known = KnownPlugins::default();
        known.by_id.insert(id_key("XfsX"), ("Serum".into(), PluginKind::Instrument));
        known.scanned.insert(mo_formats::plugins::name_key("bx_roomMS"), PluginKind::Effect);
        known.in_songs.insert(mo_formats::plugins::name_key("Vital"), PluginKind::Instrument);
        // A VST2 file names its plugin by its id only: it gets the name and the kind.
        let mut fxp = PresetRow { kind: PluginKind::Unknown, plugin: "XfsX".into(), ..file("Wobble", "/p/Wobble.fxp") };
        known.fill(&mut fxp);
        assert_eq!((fxp.plugin.as_str(), fxp.kind), ("Serum", PluginKind::Instrument));
        // A VST2 id is matched to the letter, and a song's plugin isn't looked up by id at all (PR-5).
        let mut lower = PresetRow { kind: PluginKind::Unknown, plugin: "xfsx".into(), ..file("W", "/p/W.fxp") };
        known.fill(&mut lower);
        assert_eq!(lower.plugin, "xfsx");
        let mut named = PresetRow { kind: PluginKind::Effect, ..row("Q", "XfsX", None, "/s/A.flp") };
        known.fill(&mut named);
        assert_eq!(named.plugin, "XfsX");
        assert_eq!(id_key("{01234567-89AB-CDEF-0123-456789ABCDEF}"), id_key("0123456789abcdef0123456789abcdef"));
        // The installed plugin's own file wins over what a preset file says.
        let mut room = PresetRow { plugin: "bx_roomMS".into(), ..file("Hall", "/p/Hall.vstpreset") };
        known.fill(&mut room);
        assert_eq!(room.kind, PluginKind::Effect);
        // A song's plugin keeps what its save says; one it doesn't say gets what your songs say.
        let mut song = PresetRow { plugin: "bx_roomMS".into(), ..row("Verb", "x", None, "/s/A.flp") };
        known.fill(&mut song);
        assert_eq!(song.kind, PluginKind::Instrument);
        let mut bitwig = PresetRow { kind: PluginKind::Unknown, ..row("Keys", "Vital", None, "/s/A.bwproject") };
        known.fill(&mut bitwig);
        assert_eq!(bitwig.kind, PluginKind::Instrument);
        // Nothing known: as it was.
        let mut other = PresetRow { kind: PluginKind::Unknown, ..file("X", "/p/X.fxp") };
        known.fill(&mut other);
        assert_eq!(other.kind, PluginKind::Unknown);
    }

    #[test]
    fn a_sounds_format_comes_from_its_file_and_the_daws_own_are_native() {
        let with = |ext: &str, native: bool| {
            Format::of(&PresetRow { extension: ext.into(), native, ..row("a", "b", None, "") })
        };
        assert_eq!(with(".fxp", false), Format::Vst2);
        assert_eq!(with(".FXB", false), Format::Vst2);
        assert_eq!(with(".vstpreset", false), Format::Vst3);
        assert_eq!(with(".vst3state", false), Format::Vst3);
        assert_eq!(with(".clap-preset", false), Format::Clap);
        assert_eq!(with(".aupreset", false), Format::Au);
        assert_eq!(with(".flstate", true), Format::Native);
        assert_eq!(with(".bwpreset", true), Format::Native);
        assert_eq!(with(".bwpreset", false), Format::Other);
    }

    #[test]
    fn no_sounds_match_only_once_reading_and_filtering_are_done() {
        let words = |reading, filtering| empty_words(100, 0, reading, filtering, true, None).0;
        assert_eq!(words(true, false), "Reading your songs");
        assert_eq!(words(true, true), "Reading your songs");
        assert_eq!(words(false, true), "");
        assert_eq!(words(false, false), "No sounds match");
        assert_eq!(empty_words(100, 3, true, true, true, None).0, "");
    }

    #[test]
    fn the_format_filter_picks_any_of_its_formats() {
        let all = items();
        let mut f = Filters::default();
        f.toggle(FORMAT, "VST2");
        assert_eq!(shown(&all, &f), [0, 1]);
        f.toggle(FORMAT, "Native");
        assert_eq!(f.formats, [Format::Vst2, Format::Native]);
        assert_eq!(shown(&all, &f), [0, 1, 2]);
        assert!(f.any());
        // The chips: VST2, VST3, CLAP and Native always; Other because a line has it; AU not, as none has it.
        let chips = filter_chips(&counts(&all, &f), &plugins(&all), &f);
        let words: Vec<(&str, &str, bool)> =
            chips.format.chips.iter().map(|c| (c.text.as_str(), c.count.as_str(), c.on)).collect();
        assert_eq!(
            words,
            [
                ("VST2", "2", true),
                ("VST3", "0", false),
                ("CLAP", "0", false),
                ("Native", "1", true),
                ("Other", "1", false)
            ]
        );
        f.clear_chip(FORMAT);
        assert_eq!(shown(&all, &f), [0, 1, 2, 3]);
    }

    #[test]
    fn filters_and_counts_go_together() {
        let all = items();
        let f = Filters::default();
        assert_eq!(shown(&all, &f), [0, 1, 2, 3]);
        let c = counts(&all, &f);
        assert_eq!((c.formats, c.synths, c.effects), ([2, 0, 0, 0, 1, 1], 3, 1));
        let synths = Filters { choice: Choice { kind: Type::Synths, ..Choice::default() }, ..f.clone() };
        assert_eq!(shown(&all, &synths), [0, 1, 3]);
        // The type counts beside the chip keep the maker as it is, and ignore the type itself.
        assert_eq!(counts(&all, &synths).effects, 1);
        // Every filter's counts keep the others as they are: with Bass picked, the part counts ignore it, and the
        // rest count only the bass line.
        let bass = Filters { parts: vec![PartPick::Role(Role::Bass)], ..f.clone() };
        let c = counts(&all, &bass);
        let at = |r: Role| Role::ALL.iter().position(|&x| x == r).unwrap();
        assert_eq!((c.parts[at(Role::Bass)], c.parts[at(Role::Lead)], c.parts[Role::ALL.len()]), (1, 1, 2));
        assert_eq!((c.formats[0], c.formats[4], c.songs, c.files), (1, 0, 1, 0));
        assert_eq!(c.plugins.get("serum"), Some(&1));
        assert_eq!(c.plugins.get("fruity limiter"), None);
        // A line two filters leave out counts beside neither.
        let two = Filters { from: From::Files, ..bass.clone() };
        assert_eq!(counts(&all, &two).parts[Role::ALL.len()], 1);
        assert_eq!(counts(&all, &two).formats.iter().sum::<usize>(), 0);
        assert_eq!(shown(&all, &Filters { parts: vec![PartPick::Role(Role::Bass)], ..f.clone() }), [0]);
        assert_eq!(shown(&all, &Filters { parts: vec![PartPick::NoGuess], ..f.clone() }), [2, 3]);
        // More than one part: any of them.
        let bass_or_none = vec![PartPick::Role(Role::Bass), PartPick::NoGuess];
        assert_eq!(shown(&all, &Filters { parts: bass_or_none, ..f.clone() }), [0, 2, 3]);
        assert_eq!(shown(&all, &Filters { from: From::Files, ..f.clone() }), [3]);
        assert_eq!(shown(&all, &Filters { plugins: vec!["serum".into()], ..f.clone() }), [0, 1]);
        let serum_or_limiter = vec!["Serum".into(), "fruity limiter".into()];
        assert_eq!(shown(&all, &Filters { plugins: serum_or_limiter, ..f.clone() }), [0, 1, 2]);
        assert_eq!(shown(&all, &Filters { song: Some("/s/Old.flp".into()), ..f.clone() }), [2]);
        assert_eq!(shown(&all, &Filters { years: Some((2024, 2026)), ..f.clone() }), [0, 1, 3]);
        assert_eq!(shown(&all, &Filters { search: "didums hook".into(), ..f.clone() }), [1]);
        // The part is searched too.
        assert_eq!(shown(&all, &Filters { search: "bass".into(), ..f.clone() }), [0]);
        assert!(!f.any() && Filters { from: From::Songs, ..f.clone() }.any());
        // Words in the search box narrow it too, and Clear filters takes them off with the chips.
        let searched = Filters { search: "bass".into(), unused: true, ..f.clone() };
        assert!(searched.any() && !Filters { search: " ".into(), ..f.clone() }.any());
        assert_eq!(searched.cleared(), Filters { unused: true, ..f.clone() });

        // A click on a heading: A to Z by its column, lines the same there as they were found; a second click turns
        // it round; a third puts the list back. The order isn't a filter, and Clear keeps it.
        let names = |f: &Filters| shown(&all, f).iter().map(|&n| all[n].row.name.to_lowercase()).collect::<Vec<_>>();
        let mut by = f.clone();
        by.order_by(Order::Name);
        assert!(!by.any() && names(&by).is_sorted());
        assert_eq!(by.cleared().order, Order::Name);
        by.order_by(Order::Name);
        assert!(by.reversed && names(&by).iter().rev().is_sorted());
        by.order_by(Order::Name);
        assert_eq!((by.order, by.reversed), (Order::Found, false));
        assert_eq!(shown(&all, &by), shown(&all, &f));
        // By part, the sounds with no part guessed come last either way round.
        let last_two = |f: &Filters| shown(&all, f)[2..].to_vec();
        by.order_by(Order::Part);
        assert_eq!(last_two(&by), [2, 3]);
        by.order_by(Order::Part);
        assert_eq!(last_two(&by), [3, 2]);
        assert!(Order::COLUMNS.into_iter().all(|o| Order::from_column(o.column()) == Some(o)));
    }

    #[test]
    fn the_chips_pick_one_and_the_menus_more() {
        let all = items();
        let mut f = Filters::default();
        // Two choices each: chips of their own, picking one or none.
        f.toggle(TYPE, "Synths");
        assert_eq!(f.choice.kind, Type::Synths);
        f.toggle(TYPE, "Effects");
        assert_eq!(f.choice.kind, Type::Effects);
        f.toggle(TYPE, "Effects");
        assert_eq!(f.choice.kind, Type::All);
        f.toggle(FROM, From::Files.label());
        assert_eq!(f.from, From::Files);
        // The part and the plugin: more than one.
        f.toggle(PART, Role::Bass.label());
        f.toggle(PART, NO_PART);
        assert_eq!(f.parts, [PartPick::Role(Role::Bass), PartPick::NoGuess]);
        f.toggle(PLUGIN, "Serum");
        f.toggle(PLUGIN, "Vital");
        f.toggle(PLUGIN, "serum");
        assert_eq!(f.plugins, ["Vital"]);
        let shown = filter_chips(&counts(&all, &f), &plugins(&all), &f);
        assert_eq!(shown.kind.chips.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["Synths", "Effects"]);
        assert_eq!(shown.from.chips.iter().map(|c| c.on).collect::<Vec<_>>(), [false, true]);
        // Each choice says how many lines it would show with the other filters as they are. No line is Vital's, so
        // with it picked no other filter's choice shows any; the plugin's own count without it: of the preset files
        // with Bass or no guess, Polysynth's Warm Pad.
        let counted = |c: &Filter| -> Vec<(String, String, bool)> {
            c.chips.iter().chain(&c.more).map(|s| (s.text.clone(), s.count.clone(), s.on)).collect()
        };
        assert!(counted(&shown.from).iter().all(|(_, n, _)| n == "0"));
        // The most used first (Serum), whatever the counts say now.
        let plugin = counted(&shown.plugin);
        assert_eq!(plugin[0], ("Serum".to_owned(), "0".to_owned(), false));
        assert!(plugin.contains(&("Polysynth".to_owned(), "1".to_owned(), false)));
        // A picked plugin that no line has (after a new look at the songs) stays on show, picked, to be unpicked.
        assert!(counted(&shown.plugin).contains(&("Vital".to_owned(), "0".to_owned(), true)));
        // The parts fit as chips of their own (there's room for them all), the two picked ones lit.
        assert!(shown.part.more.is_empty() && shown.part.chips.len() == Role::ALL.len() + 1);
        let lit: Vec<&str> = shown.part.chips.iter().filter(|c| c.on).map(|c| c.text.as_str()).collect();
        assert_eq!(lit, [Role::Bass.label(), NO_PART]);
        f.clear_chip(PART);
        assert!(f.parts.is_empty() && f.any());
        f.clear_chip(PLUGIN);
        f.clear_chip(FROM);
        assert!(!f.any());
    }

    #[test]
    fn unused_synths_are_tucked_away_until_asked_for() {
        let mut all = items();
        all[0].row.plays_nothing = true;
        assert_eq!(shown(&all, &Filters::default()), [1, 2, 3]);
        assert_eq!(shown(&all, &Filters { unused: true, ..Filters::default() }), [0, 1, 2, 3]);
    }

    #[test]
    fn files_go_after_the_songs() {
        let mut all = items();
        all.rotate_right(1);
        assert_eq!(shown(&all, &Filters::default()), [1, 2, 3, 0]);
    }

    #[test]
    fn years_count_without_the_year_filter() {
        let all = items();
        let f = Filters { years: Some((2019, 2019)), ..Filters::default() };
        assert_eq!(year_counts(&all, &f), [(2026, 2), (2024, 1), (2019, 1)]);
    }

    #[test]
    fn a_fix_is_laid_over_every_copy_of_the_sound() {
        let mut all = items();
        all.push(Item::new(row("Sub", "Serum", Some(Role::Bass), "/s/Other.flp"), "Other".into(), None));
        let mut fixes = Fixes::new();
        fixes.insert("h-Sub-Serum".into(), Some(Role::Lead));
        assert_eq!(all[0].role_with(&fixes), Some(Role::Lead));
        assert_eq!(all[4].role_with(&fixes), Some(Role::Lead));
        // The shared line itself is left as it was.
        assert_eq!(all[0].role(), Some(Role::Bass));
        assert!(part_reason(&all[0].as_fixed(&fixes)).starts_with("You set this to Lead. The guess was bass"));
        fixes.insert("h-Sub-Serum".into(), None);
        assert_eq!(all[0].role_with(&fixes), Some(Role::Bass));
        assert!(matches!(all[0].as_fixed(&fixes), Cow::Borrowed(_)));
    }

    #[test]
    fn lines_and_cards_say_what_each_sound_is() {
        let all = items();
        let l = line(&all[0]);
        assert_eq!(
            (l.name.as_str(), l.under.as_str(), l.part.as_str(), l.from.as_str()),
            ("Sub", "Serum", "Bass", "Didums")
        );
        assert_eq!(l.colour, 8);
        let mut weak = all[1].clone();
        weak.row.guess.weak = true;
        assert_eq!(line(&weak).part, "Lead?");
        let c = card(&all[2]);
        assert_eq!(c.about, "Fruity Limiter · effect · FL Studio plugin · in a song");
        // Named as its plugin is: the plugin isn't said twice.
        let mut same = all[2].clone();
        same.row.name = "fruity limiter".into();
        assert_eq!(card(&same).about, "Effect · FL Studio plugin · in a song");
        assert_eq!((c.part.as_str(), c.picked_part.as_str()), ("", ""));
        assert_eq!(c.hint, "Load into the VST2 version of the plugin.");
        let f = card(&all[3]);
        assert!(!f.fixable && f.facts[0] == ("Folder".into(), "Presets".into()));
        let sub = card(&all[0]);
        assert_eq!((sub.about.as_str(), sub.part.as_str(), sub.yours), ("Serum · synth · in a song", "Bass", false));
        let lead = card(&weak);
        assert_eq!((lead.part.as_str(), lead.picked_part.as_str()), ("Lead?", "Lead"));
    }

    #[test]
    fn a_card_lists_the_others_from_its_song_and_of_its_plugin() {
        let mut all = items();
        let didums = all[0].path().to_owned();
        all.push(Item::new(row("Air", "serum", Some(Role::Pad), &didums), "Didums".into(), None));
        all.push(Item::new(row("Far", "Serum", None, "/s/Other.flp"), "Other".into(), None));
        let mut unused = Item::new(row("Idle", "Serum", None, &didums), "Didums".into(), None);
        unused.row.plays_nothing = true;
        all.push(unused);
        let mut fixes = Fixes::new();
        fixes.insert(all[4].row.hash.clone(), Some(Role::Bass));
        let lists = related(&all, &fixes, 0);
        assert_eq!((lists[0].head.as_str(), lists[1].head.as_str()), ("More from Didums", "More Serum"));
        for list in &lists {
            assert_eq!(list.count, list.lines.len());
            assert!(list.lines.iter().all(|l| l.at != 0 && l.name != "Idle"), "{list:?}");
        }
        let air = lists[0].lines.iter().find(|l| l.at == 4).unwrap();
        assert_eq!((air.side.as_str(), air.colour), ("serum", role_colour(Some(Role::Bass))), "your part for it");
        assert!(lists[0].lines.iter().all(|l| l.at != 5));
        let far = lists[1].lines.iter().find(|l| l.at == 5).unwrap();
        assert_eq!((far.name.as_str(), far.side.as_str()), ("Far", "Other"));
        // A sound on its own has no lists, and a place that's gone none either.
        assert!(related(&all[..1], &fixes, 0).is_empty() && related(&all, &fixes, 99).is_empty());
        // Hundreds of them are counted, not all shown; a long name is cut to fit its tab.
        let song = "A song with a very long name indeed";
        let many: Vec<_> = (0..200)
            .map(|i| Item::new(row(&format!("S{i}"), "Vital", None, "/s/Long.flp"), song.into(), None))
            .collect();
        let lists = related(&many, &fixes, 0);
        assert_eq!((lists[0].count, lists[0].lines.len()), (199, RELATED_UP_TO));
        assert_eq!(lists[0].head, "More from A song with a very long…");
    }

    #[test]
    fn the_part_menu_sets_a_part_or_goes_back_to_the_guess() {
        assert!(part_choices().contains(&"Pad"));
        assert_eq!(part_pick_id("Pad").and_then(|id| part_of(&id)), Some(Role::Pad));
        assert_eq!(part_pick_id("").as_deref(), Some(act::USE_GUESS));
        assert_eq!(part_pick_id("Kazoo"), None);
    }

    #[test]
    fn offers_fit_the_line() {
        let all = items();
        let ids = |i: &Item| {
            offers(i, false, Hearing::Off).into_iter().filter(|o| o.enabled).map(|o| o.id).collect::<Vec<_>>()
        };
        assert_eq!(
            ids(&all[0]),
            [
                act::AUDITION,
                act::TO_BITWIG,
                act::EXPORT,
                act::TO_SERUM2,
                act::SHOW_IN_SONGS,
                act::REVEAL,
                act::COPY_PATH
            ]
        );
        // Only a song's Serum 1 sound goes into Serum 2: not another plugin's, nor a preset file.
        assert!(!ids(&all[2]).contains(&act::TO_SERUM2));
        let mut serum_2 = all[0].clone();
        serum_2.row.plugin = "Serum 2".into();
        assert!(!ids(&serum_2).contains(&act::TO_SERUM2));
        assert!(!offers(&all[0], true, Hearing::Off).iter().any(|o| o.id == act::TO_SERUM2 && o.enabled));
        assert_eq!(serum_1_count(&all, &[0, 1, 2, 3]), 2);
        // To Serum 2's plan: one save, both Serum sounds, each with its part (a fix wins over the guess).
        let mut fixes = Fixes::new();
        fixes.insert(all[1].row.hash.clone(), Some(Role::Pad));
        let (plan, n) = serum2_plan(&all, &[3, 2, 1, 0], &fixes);
        assert_eq!(n, 2);
        assert_eq!(plan.len(), 1);
        assert_eq!((plan[0].0.as_str(), plan[0].1.as_str()), ("/s/Didums_77.flp", "Didums"));
        let parts: Vec<_> = plan[0].2.iter().map(|p| p.part).collect();
        assert_eq!(parts, [Some(Role::Pad), Some(Role::Bass)]);
        assert_eq!(serum_1_count(&all, &[2, 3, 9]), 0);
        let mut fl_own = all[2].clone();
        fl_own.row.extension = ".flstate".into();
        assert!(!ids(&fl_own).contains(&act::TO_BITWIG), "an FL plugin's own state can't go into Bitwig");
        assert!(!ids(&fl_own).contains(&act::AUDITION), "nor be auditioned there");
        assert_eq!(ids(&all[3]), [act::AUDITION, act::TO_BITWIG, act::REVEAL, act::COPY_PATH]);
        // A plugin's own preset file goes into Bitwig too, as a Bitwig preset made from it (PR-3).
        let fxp = Item::new(PresetRow { extension: ".fxp".into(), ..file("Lead", "/p/Lead.fxp") }, String::new(), None);
        assert_eq!(ids(&fxp), [act::AUDITION, act::TO_BITWIG, act::REVEAL, act::COPY_PATH]);
        // While a preset file is auditioned: Stop in Bitwig, then Keep in Bitwig once it plays, even mid-export.
        let texts = |h| offers(&all[3], true, h).into_iter().filter(|o| o.enabled).map(|o| o.text).collect::<Vec<_>>();
        assert_eq!(texts(Hearing::Starting), ["Stop in Bitwig", "Show in folder", "Copy path"]);
        assert_eq!(texts(Hearing::Playing), ["Stop in Bitwig", "Keep in Bitwig", "Show in folder", "Copy path"]);
        // A sound in a song waits for an export to finish, as Send to Bitwig does.
        assert!(!offers(&all[0], true, Hearing::Off).iter().any(|o| o.id == act::AUDITION && o.enabled));
        assert_ne!(audition_id(&all[0]), audition_id(&all[3]));
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                assert_eq!(has_audition_id(a, &audition_id(b)), audition_id(a) == audition_id(b), "{i} {j}");
            }
        }
        assert_eq!(part_of("presets.part.bass"), Some(Role::Bass));
        assert_eq!(part_of("presets.export"), None);
        let mut fixed = all[0].clone();
        fixed.row.fixed = Some(Role::Pad);
        let parts = part_offers(&fixed);
        assert!(parts.iter().any(|p| p.0 == "Pad" && p.2));
        assert_eq!(parts.last().map(|p| p.1.as_str()), Some(act::USE_GUESS));
    }

    #[test]
    fn export_plan_groups_by_save() {
        let all = items();
        let (plan, files) = export_plan(&all, &[0, 2, 1, 3]);
        assert_eq!(files, 1);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].0, "/s/Didums_77.flp");
        assert_eq!(plan[0].1.len(), 2);
    }

    #[test]
    fn the_plugin_menu_goes_in_the_order_picked_and_keeps_it_through_clear_filters() {
        let mut all = items();
        // Vital's song is newer than Serum's; Fruity Limiter's newest.
        all[0].when = 100;
        all[1].when = 300;
        all[2].when = 900;
        let mut vital = all[0].clone();
        vital.row.plugin = "Vital".into();
        vital.when = 500;
        all.push(vital);
        let used = plugins(&all);
        assert_eq!(used[0], PluginUse { name: "Serum".into(), lines: 2, newest: 300 });
        let names = |o| in_order(&used, o).iter().map(|u| u.name.clone()).collect::<Vec<_>>();
        // The preset file (Polysynth) says no time: last in Last used.
        assert_eq!(names(PluginOrder::MostUsed), ["Serum", "Fruity Limiter", "Polysynth", "Vital"]);
        assert_eq!(names(PluginOrder::Name), ["Fruity Limiter", "Polysynth", "Serum", "Vital"]);
        assert_eq!(names(PluginOrder::LastUsed), ["Fruity Limiter", "Vital", "Serum", "Polysynth"]);
        let mut f = Filters { plugin_order: PluginOrder::Name, ..Filters::default() };
        f.toggle(PLUGIN, "Serum");
        assert_eq!(f.cleared().plugin_order, PluginOrder::Name);
        assert_eq!(PluginOrder::from_label("Last used"), Some(PluginOrder::LastUsed));
        assert_eq!(PluginOrder::labels(), ["Most used", "A-Z", "Last used"]);
        // A song's lines take their save's time.
        let song = SongSave { path: "/s/a.flp".into(), song: "A".into(), modified: 1_700_000_000 };
        let lines = song_items(vec![all[0].row.clone()], &song);
        assert_eq!(lines[0].when, 1_700_000_000);
    }

    #[test]
    fn serum2_summary_says_where_to_find_them() {
        let e = |files: &[&str], failed: &[&str]| Exported {
            folder: PathBuf::from("/x"),
            files: files.iter().map(|f| f.to_string()).collect(),
            failed: failed.iter().map(|f| f.to_string()).collect(),
            warning: None,
            beside: None,
        };
        assert_eq!(
            serum2_summary(&[e(&["Sub.fxp"], &[])], &[], 1),
            "1 Serum 1 sound is in Serum 2's presets, under User › From my songs, a folder for each part: load it from \
             Serum 2's browser."
        );
        assert_eq!(
            serum2_summary(
                &[e(&["Sub.fxp", "Hook.fxp"], &["Pad: its Serum 1 settings don't unpack"])],
                &["Old: gone".to_owned()],
                4
            ),
            "2 Serum 1 sounds are in Serum 2's presets, under User › From my songs, a folder for each part: load them \
             from Serum 2's browser. \
             2 couldn't go: Pad: its Serum 1 settings don't unpack; Old: gone."
        );
        assert_eq!(serum2_summary(&[], &[], 0), "No Serum 1 sounds went into Serum 2.");
        // PZ-5 (26 Nov): one line of trouble can stand for many sounds, so the sounds are counted, not the lines: a
        // save where none of its 4 could go is one line.
        assert_eq!(
            serum2_summary(&[], &["Night Bus: Lead: its Serum 1 settings don't unpack; Bass: the same".to_owned()], 4),
            "No Serum 1 sounds went into Serum 2. 4 couldn't go: Night Bus: Lead: its Serum 1 settings don't unpack; \
             Bass: the same."
        );
        assert!(
            serum2_summary(&[e(&["Sub.fxp"], &["5 of the sounds picked aren't in the save any more"])], &[], 6)
                .contains(" 5 couldn't go: ")
        );
    }

    #[test]
    fn export_summary_reads_like_the_old_one() {
        let e = |files: &[&str]| Exported {
            folder: PathBuf::from("/x"),
            files: files.iter().map(|f| f.to_string()).collect(),
            failed: Vec::new(),
            warning: None,
            beside: None,
        };
        assert_eq!(export_summary(&[e(&["Sub.fxp"])], &[], &[], 1), "Exported Sub.fxp.");
        assert_eq!(
            export_summary(&[e(&["Sub.fxp", "Sub.bwpreset"])], &[], &[], 1),
            "Exported 1 preset, all also as Bitwig presets (.bwpreset) that load in Bitwig with their settings."
        );
        // A Bitwig device's own sound is a .bwpreset, not an extra.
        assert_eq!(export_summary(&[e(&["Polysynth.bwpreset"])], &[], &[], 1), "Exported Polysynth.bwpreset.");
        assert_eq!(
            export_summary(&[e(&["Polysynth.bwpreset", "Sub.fxp", "Sub.bwpreset"])], &[], &[], 2),
            "Exported 2 presets, 1 also as Bitwig presets (.bwpreset) that load in Bitwig with their settings."
        );
        let s = export_summary(&[e(&["A.fxp", "B.fxp"])], &["Serum".into()], &[], 2);
        assert_eq!(
            s,
            "Exported 2 presets. For a Bitwig preset of Serum, save a preset of any plugin of the same kind (VST2 or \
             VST3) once in Bitwig, then export again."
        );
        // The 21 Dec review's ZN#7: a save of 12 sounds that couldn't be read is 12 sounds missing, not 1. Their Bitwig
        // presets aren't counted as sounds that came out.
        let away = ["Demo: the drive isn't there".to_owned()];
        let s = export_summary(&[e(&["Sub.fxp", "Sub.bwpreset"])], &[], &away, 13);
        assert!(s.ends_with(" 12 couldn't be: Demo: the drive isn't there."), "{s}");
        // One whose Bitwig preset alone couldn't be made is still one line.
        let trouble = Exported { failed: vec!["Sub.bwpreset: no".into()], ..e(&["Sub.fxp"]) };
        assert_eq!(export_summary(&[trouble], &[], &[], 1), "Exported Sub.fxp. 1 couldn't be: Sub.bwpreset: no.");
    }

    /// The 22 Dec review's LISTS#1: nothing said that a song's presets went to another folder than last time.
    #[test]
    fn an_export_says_which_numbered_folder_it_went_to_and_why() {
        let e = |song: &str, beside: Option<&str>, files: &[&str]| Exported {
            folder: Path::new("/x").join(song).join("Presets"),
            files: files.iter().map(|f| f.to_string()).collect(),
            failed: Vec::new(),
            warning: None,
            beside: beside.map(str::to_owned),
        };
        let demo = || e("Demo (2)", Some("Demo"), &["Sub.fxp", "Sub.bwpreset", "Pad.fxp"]);
        let usual = || e("Night (2)", None, &["Hook.fxp"]);
        let said = |done: &[Exported]| (export_summary(done, &[], &[], 0), export_why(done));
        // A song really called "Night (2)" is in the folder of its name: nothing to say.
        assert_eq!(said(&[usual()]), ("Exported Hook.fxp.".to_owned(), String::new()));
        let (text, why) = said(&[demo()]);
        assert_eq!(
            text,
            "Exported 2 presets into \"Demo (2)\", 1 also as Bitwig presets (.bwpreset) that load in Bitwig with their \
             settings."
        );
        assert!(why.starts_with("\"Demo\" had another song's presets or an older export in it"), "{why}");
        let one = e("Demo (3)", Some("Demo"), &["Sub.fxp"]);
        assert_eq!(said(std::slice::from_ref(&one)).0, "Exported Sub.fxp into \"Demo (3)\".");
        // Among many songs, how many.
        assert_eq!(said(&[usual(), one.clone()]).0, "Exported 2 presets. One song's are in \"Demo (3)\".");
        let (text, why) = said(&[usual(), one.clone(), e("Rain (2)", Some("Rain"), &["Keys.fxp"])]);
        assert_eq!(text, "Exported 3 presets. 2 songs' are in numbered folders, like \"Demo (3)\".");
        assert!(why.starts_with("The folders with just the songs' names"), "{why}");
        // Nothing went into it.
        assert_eq!(said(&[Exported { files: Vec::new(), ..one }]).1, "");
    }

    #[test]
    fn every_part_fix_is_on_the_shortcut_list() {
        // Rule 15: each menu line's action has a key that can be changed.
        for r in Role::ALL {
            let id = format!("{}{}", act::PART, r.key());
            assert!(crate::shortcuts::PRESETS_ACTIONS.iter().any(|a| a.id == id), "{id}");
        }
        for id in [
            act::EXPORT,
            act::TO_BITWIG,
            act::EXPORT_SHOWN,
            act::REVEAL,
            act::SHOW_IN_SONGS,
            act::COPY_PATH,
            act::USE_GUESS,
        ] {
            assert!(crate::shortcuts::PRESETS_ACTIONS.iter().any(|a| a.id == id), "{id}");
        }
        for id in [
            curve_act::TO_BITWIG,
            curve_act::REVEAL,
            curve_act::RENAME,
            curve_act::HIDE,
            curve_act::OPEN_SONG,
            curve_act::SHOW_IN_SONGS,
            curve_act::HEAR,
        ] {
            assert!(crate::shortcuts::CURVES_ACTIONS.iter().any(|a| a.id == id), "{id}");
        }
    }

    #[test]
    fn an_export_keeps_room_free() {
        // PS-3: under the headroom it stops (or never starts), saying how far it got; unknown room doesn't stop it.
        assert!(export_room(Some(EXPORT_HEADROOM), "C:\\Exports", 0).is_ok());
        assert!(export_room(None, "C:\\Exports", 0).is_ok());
        let none = export_room(Some(EXPORT_HEADROOM - 1), "C:\\Exports", 0).unwrap_err();
        assert!(none.starts_with("Nothing was exported: only "), "{none}");
        let some = export_room(Some(1 << 20), "C:\\Exports", 12).unwrap_err();
        assert!(some.starts_with("It stopped after 12 saves: only "), "{some}");
        // PZ-4 (26 Nov): To Serum 2 keeps the same room on the Documents drive, and says where to make room.
        assert!(serum2_room(Some(EXPORT_HEADROOM), "C:\\Users\\S\\Documents", 0).is_ok());
        assert!(serum2_room(None, "C:\\Users\\S\\Documents", 0).is_ok());
        let none = serum2_room(Some(EXPORT_HEADROOM - 1), "C:\\Users\\S\\Documents", 0).unwrap_err();
        assert!(none.starts_with("No sounds went into Serum 2: only "), "{none}");
        assert!(!none.contains("Settings"), "the folder can't be picked: {none}");
        let some = serum2_room(Some(1 << 20), "C:\\Users\\S\\Documents", 3).unwrap_err();
        assert!(some.starts_with("It stopped after 3 saves: only "), "{some}");
    }

    #[test]
    fn send_words() {
        assert_eq!(sent_words("Sub"), "Sub is in Bitwig, on a new track.");
        assert_eq!(
            send_failed("bitwig isn't open."),
            "Couldn't put it into Bitwig: Bitwig isn't open. The Bitwig preset is shown in its folder: drag it onto a \
             track."
        );
        // PS-2: the Temp name never shows; with nothing kept, it doesn't point at a file Bitwig won't take.
        assert_eq!(
            made_send_failed(
                "bitwig didn't load MO Play 12-3.bwpreset",
                "MO Play 12-3.bwpreset",
                Some("Serum Pad.bwpreset")
            ),
            "Couldn't put it into Bitwig: Bitwig didn't load Serum Pad.bwpreset. The Bitwig preset is shown in its \
             folder: drag it onto a track."
        );
        let none = made_send_failed("bitwig didn't load MO Play 12-3.bwpreset", "MO Play 12-3.bwpreset", None);
        assert!(!none.contains("MO Play") && !none.contains("shown in its folder"), "{none}");
    }

    #[test]
    fn bitwig_folders_are_found_from_its_saves() {
        let found = bitwig_folders(None, &[], [r"K:\Bitwig Studio\Projects\Song\Song.bwproject", "/x/a.flp"]);
        let found: Vec<String> = found.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect();
        // On Linux the Windows path is one name, so check with forward slashes.
        let unix = bitwig_folders(
            None,
            &[],
            ["/k/Bitwig Studio/Projects/Song/Song.bwproject", "/k/Bitwig Studio/Projects/B.bwproject"],
        );
        assert_eq!(unix, [PathBuf::from("/k/Bitwig Studio")]);
        // The folder in Documents is often a leftover beside the real one: the one a save sits in comes before it,
        // and the one chosen in Settings before both. Curves are saved into the first.
        let documents = [PathBuf::from("/c/Documents/Bitwig Studio")];
        let saves = ["/k/Bitwig Studio/Projects/Song/Song.bwproject"];
        let both = bitwig_folders(None, &documents, saves);
        assert_eq!(both, [PathBuf::from("/k/Bitwig Studio"), documents[0].clone()]);
        let chosen = bitwig_folders(Some(Path::new("/m/Music/Bitwig")), &documents, saves);
        assert_eq!(chosen[0], PathBuf::from("/m/Music/Bitwig"));
        assert_eq!(chosen.len(), 3);
        assert_eq!(bitwig_curves_folder(&chosen, |_| true), Some(PathBuf::from("/m/Music/Bitwig/Library/Curves")));
        // A folder with no Library in it isn't the one Bitwig uses: the next one that has one gets the curve.
        assert_eq!(
            bitwig_curves_folder(&chosen, |l| l.starts_with("/c")),
            Some(PathBuf::from("/c/Documents/Bitwig Studio/Library/Curves"))
        );
        assert_eq!(bitwig_folders(Some(Path::new("/k/Bitwig Studio")), &documents, saves), both, "each once");
        assert_eq!(bitwig_folders(Some(Path::new("")), &documents, [""; 0]), documents);
        assert!(found.len() <= 1);
        assert_eq!(bitwig_curves_folder(&unix, |_| true), Some(PathBuf::from("/k/Bitwig Studio/Library/Curves")));
        assert_eq!(bitwig_curves_folder(&unix, |_| false), None, "no Library folder is made");
        let folders = preset_folders(&[PathBuf::from("/h/VST3 Presets")], &[PathBuf::from("/k/Bitwig Studio")]);
        assert_eq!(folders.len(), 2);
        // A folder inside one already there isn't walked twice.
        let folders =
            preset_folders(&[PathBuf::from("/k/Bitwig Studio/Library")], &[PathBuf::from("/k/Bitwig Studio")]);
        assert_eq!(folders, [PathBuf::from("/k/Bitwig Studio")]);
    }

    fn curve(name: &str, kind: SourceKind, song: &str, modified: i64) -> Curve {
        Curve {
            id: format!("id-{name}"),
            name: name.into(),
            points: vec![
                CurvePoint { x: 0.0, y: 0.0, bend: 0.5 },
                CurvePoint { x: 0.5, y: 1.0, bend: 0.0 },
                CurvePoint { x: 1.0, y: 0.25, bend: 0.0 },
            ],
            length_beats: 16.0,
            hidden: false,
            sources: vec![CurveSource {
                kind,
                path: format!("/s/{song}.flp"),
                song: song.into(),
                name: String::new(),
                device: "Serum".into(),
                setting: "Cutoff".into(),
                at: 64.0,
                modified,
            }],
        }
    }

    #[test]
    fn curves_filter_and_sort_newest_first() {
        let mut list = vec![
            curve("Rise", SourceKind::FlKnobMoves, "A", 10),
            curve("Fall", SourceKind::BitwigClip, "B", 20),
            curve("Wobble", SourceKind::BitwigCurve, "Wobble", 5),
        ];
        list[2].hidden = true;
        let f = CurveFilters::default();
        let keys = CurveKey::all(&list);
        let shown = |f: &CurveFilters| shown_curves(&list, &keys, f).0;
        assert_eq!(shown(&f), [1, 0]);
        assert_eq!(shown(&CurveFilters { hidden: true, ..f.clone() }), [1, 0, 2]);
        assert_eq!(shown(&CurveFilters { kinds: vec![SourceKind::FlKnobMoves], ..f.clone() }), [0]);
        assert_eq!(shown(&CurveFilters { search: "cutoff b".into(), ..f.clone() }), [1]);
        // Found in picks more than one way, and its chips count what the other filters let through.
        let mut both = CurveFilters { hidden: true, ..f.clone() };
        both.toggle_kind("FL knob moves");
        both.toggle_kind("Bitwig's library");
        let (two, chips) = shown_curves(&list, &keys, &both);
        assert_eq!(two, [0, 2]);
        let words: Vec<(&str, &str, bool)> =
            chips.chips.iter().map(|c| (c.text.as_str(), c.count.as_str(), c.on)).collect();
        assert_eq!(
            words,
            [
                ("FL knob moves", "1", true),
                ("Bitwig clips", "1", false),
                ("Bitwig's library", "1", true),
                ("Plugin shapes", "0", false),
                ("Made in the editor", "0", false)
            ]
        );
        both.toggle_kind("FL knob moves");
        assert_eq!(both.kinds, [SourceKind::BitwigCurve]);
        assert!(shown_curves(&list, &keys, &f).1.chips.iter().all(|c| !c.on));
        assert_eq!(curves_summary(3, 2, 1), "2 curves, 1 hidden");
        // What's shown is set against every line, preset files too (5 sounds from 2 songs and 3 preset files).
        assert_eq!(summary(8, 8, 2, 3, false), "5 sounds from 2 songs, 3 preset files");
        assert_eq!(summary(8, 6, 2, 3, false), "Showing 6 of 8: 5 sounds from 2 songs, 3 preset files");
    }

    #[test]
    fn other_speeds_show_curves_at_half_and_double_speed() {
        // Saws 2 beats long, at 1/16, 1/8 and 1/4: 8, 4 and 2 repeats.
        let saws = |name: &str, times: usize, modified: i64| {
            let mut c = curve(name, SourceKind::BitwigClip, name, modified);
            c.points = (0..times)
                .flat_map(|k| {
                    let (from, to) = (k as f64 / times as f64, (k + 1) as f64 / times as f64);
                    [CurvePoint { x: from, y: 0.0, bend: 0.0 }, CurvePoint { x: to, y: 1.0, bend: 0.0 }]
                })
                .collect();
            c.length_beats = 2.0;
            c
        };
        let list = vec![saws("Sixteenths", 8, 3), saws("Eighths", 4, 2), saws("Quarters", 2, 1)];
        let keys = CurveKey::all(&list);
        let rhythms: Vec<Rhythm> = keys.iter().map(|k| k.groups.rhythm).collect();
        assert_eq!(rhythms, [Rhythm::Sixteenth, Rhythm::Eighth, Rhythm::Quarter]);
        let mut f = CurveFilters::default();
        f.toggle_group(CURVE_RHYTHM, "1/8");
        let shown = shown_curves_all(&list, &keys, &f);
        assert_eq!((shown.lines, shown.speeds), (vec![1], vec![1.0]));
        f.other_speeds = true;
        let shown = shown_curves_all(&list, &keys, &f);
        assert_eq!(shown.lines, [0, 1, 2]);
        assert_eq!(shown.speeds, [0.5, 1.0, 2.0], "1/16 at half speed and 1/4 at double are 1/8s");
        let count = |label: &str| shown.rhythm.chips.iter().find(|c| c.text == label).map(|c| c.count.clone());
        assert_eq!(count("1/8").as_deref(), Some("3"));
        // The length fits its narrow place; the speed leads the second row, where it's never what's cut off.
        let half = curve_line_at(&list[0], 0.5);
        assert_eq!((half.length.as_str(), half.under.as_str()), ("1 bar", "Half speed · Serum · Cutoff"));
        let double = curve_line_at(&list[2], 2.0);
        assert_eq!((double.length.as_str(), double.under.as_str()), ("1 beat", "Double speed · Serum · Cutoff"));
        assert_eq!(curve_line_at(&list[1], 1.0).under, "Serum · Cutoff");
        assert_eq!(Rhythm::EighthTriplet.at_speed(0.5), Some(Rhythm::QuarterTriplet), "triplets stay triplets");
        assert_eq!(Rhythm::DottedEighth.at_speed(0.5), None);
    }

    #[test]
    fn the_editor_card_says_what_a_curve_is_and_where_it_was_found() {
        let c = curve("Rise", SourceKind::FlKnobMoves, "Didums", 10);
        assert_eq!(curve_facts_line(&c), ("4 bars · 3 points".to_owned(), "In 1 song".to_owned()));
        let lines = curve_found_lines(&c);
        assert_eq!(
            lines,
            [FoundLine { text: "Didums · Serum · Cutoff · bar 17".into(), save: Some("/s/Didums.flp".into()) }]
        );
        // A library's curve leads to no song; a clip's own name is said after its song's.
        let mut lib = curve("Wobble", SourceKind::BitwigCurve, "Wobble", 5);
        assert_eq!(
            curve_found_lines(&lib),
            [FoundLine { text: "Wobble · Bitwig's library · Serum · Cutoff".into(), save: None }]
        );
        lib.sources[0].kind = SourceKind::BitwigClip;
        lib.sources[0].name = "Pump".into();
        assert_eq!(curve_found_lines(&lib)[0].text, "Wobble · Pump · Serum · Cutoff · bar 17");
        // The newest places only, then how many more; one point is "1 point", and no length says none.
        let mut many = c.clone();
        many.sources =
            (0..25).map(|n| CurveSource { song: format!("Song {n}"), modified: n, ..c.sources[0].clone() }).collect();
        // With edits not saved, saving to Bitwig waits (it would save the old shape); a saved one is named once.
        assert!(curve_offers(&c, true, false).iter().any(|o| o.id == curve_act::TO_BITWIG && o.enabled));
        assert!(curve_offers(&c, true, true).iter().any(|o| o.id == curve_act::TO_BITWIG && !o.enabled));
        assert_eq!(edited_name("Riser"), "Riser (edited)");
        assert_eq!(edited_name("Riser (edited) "), "Riser (edited)");
        assert_eq!(edited_name(" "), "New curve");
        // One saved from the editor says so, and leads to no song.
        let made = curve("Random gate", SourceKind::Made, "Random gate", 9);
        assert_eq!(found_words(&made), "Made in the editor");
        assert_eq!(curve_found_lines(&made)[0].save, None);
        many.points.truncate(1);
        many.length_beats = 0.0;
        let lines = curve_found_lines(&many);
        assert_eq!(lines.len(), PLACES_UP_TO + 1);
        assert!(lines[0].text.starts_with("Song 24 · "), "{}", lines[0].text);
        assert_eq!(lines[PLACES_UP_TO], FoundLine { text: "And 5 more places".into(), save: None });
        assert_eq!(curve_facts_line(&many).0, "1 point");
    }

    /// The 21 Dec review's ZO#7: a good list of curves was hidden behind "Couldn't read the curves".
    #[test]
    fn a_failed_look_for_new_curves_leaves_the_ones_there_on_show() {
        let why = Some("Couldn't open your library");
        assert_eq!(curves_empty(12, 12, false, why, false), (String::new(), String::new()));
        assert_eq!(curves_empty(12, 0, false, why, true).0, "No curves match");
        assert_eq!(curves_empty(0, 0, false, why, false).0, "Couldn't read the curves");
        assert_eq!(curves_empty(0, 0, false, None, false).0, "No curves yet");
    }

    /// The 21 Dec review's ZN#6: Alt+1 then Alt+2, and the first one's write fails after the second was asked for.
    #[test]
    fn a_part_fix_that_couldnt_be_kept_puts_back_what_the_file_has() {
        let (bass, lead) = (Some(Role::Bass), Some(Role::Lead));
        let mut way = FixesOnTheirWay::default();
        let first = way.ask("a", None);
        let second = way.ask("a", bass);
        assert_eq!(way.failed("a", first), None, "a newer one is on its way: it stays on show");
        assert_eq!(way.failed("a", second), Some(None), "neither was kept: back to before both");
        assert_eq!(way.failed("a", second), None, "once");
        // The first was kept: a second that fails goes back to the first.
        let (first, second) = (way.ask("a", None), way.ask("a", bass));
        way.kept("a", first, bass);
        assert_eq!(way.failed("a", second), Some(bass));
        // Both kept, then a third that fails, and another sound's meanwhile.
        let (first, second, other) = (way.ask("a", None), way.ask("a", bass), way.ask("b", lead));
        way.kept("a", first, bass);
        way.kept("a", second, lead);
        let third = way.ask("a", lead);
        assert_eq!((way.failed("a", third), way.failed("b", other)), (Some(lead), Some(lead)));
    }

    #[test]
    fn curves_are_worded() {
        let c = curve("Rise", SourceKind::FlKnobMoves, "Didums", 10);
        let l = curve_line(&c);
        assert_eq!((l.under.as_str(), l.found.as_str(), l.length.as_str()), ("Serum · Cutoff", "In 1 song", "4 bars"));
        assert_eq!(beats_words(3.0), "3 beats");
        assert_eq!(beats_words(4.0), "1 bar");
        assert_eq!(beats_words(6.0), "6 beats");
        let lib = curve("Wobble", SourceKind::BitwigCurve, "Wobble", 5);
        assert_eq!(found_words(&lib), "In Bitwig's library");
        assert!(!curve_offers(&lib, true, false).iter().any(|o| o.id == curve_act::OPEN_SONG && o.enabled));
        // A plugin's shape is found in no song either, and a shape in a song too says both.
        let shape = curve("SC1", SourceKind::PluginShape, "SC1", 5);
        assert_eq!(found_words(&shape), "In plugin shapes");
        assert!(!curve_offers(&shape, true, false).iter().any(|o| o.id == curve_act::SHOW_IN_SONGS && o.enabled));
        assert_eq!(curve_found_lines(&shape)[0].text, "SC1 · Plugin shapes · Serum · Cutoff");
        let mut both = c.clone();
        both.sources.extend(lib.sources.iter().chain(&shape.sources).cloned());
        assert_eq!(found_words(&both), "In 1 song and Bitwig's library and plugin shapes");
        let mut libraries = lib.clone();
        libraries.sources.extend(shape.sources.iter().cloned());
        assert_eq!(found_words(&libraries), "In Bitwig's library and plugin shapes");
        assert!(!curve_offers(&c, false, false)[0].enabled, "no Bitwig folder, nowhere to save it");
    }

    #[test]
    fn ducks_folders_are_its_two_in_program_data_and_only_its_files_are_listed() {
        let root = std::env::temp_dir().join(format!("mo-duck-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let machines = root.join("DeviousMachines");
        let (duck, duck2) = (machines.join("Duck"), machines.join("Duck 2"));
        for d in [duck.join("shapes"), duck2.join("Library").join("Presets").join("main"), duck2.join("languages")] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in [
            duck.join("shapes").join("0.dmlfo"),
            duck2.join("Library").join("Presets").join("main").join("Default.preset"),
            duck2.join("languages").join("de.json"),
        ] {
            std::fs::write(f, b"").unwrap();
        }
        let folders = duck_folders(Some(&root), None);
        assert_eq!(folders, [duck.clone(), duck2.clone()]);
        let mut names: Vec<String> = shape_files(&folders)
            .files
            .iter()
            .map(|p| Path::new(p).file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["0.dmlfo", "Default.preset"]);
        // Another plugin's .preset, outside Duck's folder, isn't a shape file.
        let other = root.join("Other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("Lead.preset"), b"").unwrap();
        assert_eq!(shape_files(std::slice::from_ref(&other)).files, Vec::<String>::new());
        // A folder that was listed counts as looked through, files or none. One that has gone away by the time it's
        // looked through (here: never there) doesn't, and is named: the curves found in it before are kept.
        let away = root.join("Away");
        let both = [other.clone(), away.clone()];
        let looked = shape_files(&both);
        assert_eq!(looked.listed, std::slice::from_ref(&other));
        assert_eq!(looked.unlisted.iter().map(|(f, _)| f).collect::<Vec<_>>(), [&away]);
        // The same folder as two roots (one inside the other too) is looked through once, and both count.
        let inside = other.join("Shapes");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(inside.join("a.bwcurve"), b"").unwrap();
        let twice = curve_files(&[other.clone(), inside.clone(), other.clone()]);
        assert_eq!(twice.files.len(), 1);
        assert_eq!(twice.listed.len(), 2);
        assert!(twice.listed.contains(&other) && twice.listed.contains(&inside) && twice.unlisted.is_empty());
        // A folder under a root that is a link leading nowhere (its drive away) is named, under its own root only;
        // the roots themselves were listed. Where links can be made without asking.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("drive-away"), inside.join("Pack")).unwrap();
            let looked = curve_files(&[other.clone(), root.join("DeviousMachines")]);
            assert_eq!(looked.listed.len(), 2);
            assert_eq!(looked.unlisted.iter().map(|(f, _)| f.clone()).collect::<Vec<_>>(), [inside.join("Pack")]);
            assert_eq!(looked.files.len(), 1);
        }
        assert_eq!(duck_folders(None, None).iter().filter(|f| f.starts_with(&root)).count(), 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn vitals_folders_are_its_settings_data_folder_and_its_own_start() {
        let root = std::env::temp_dir().join(format!("mo-vital-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (docs, app_data, moved) =
            (root.join("Documents"), root.join("AppData"), root.join("Plugin Data").join("Vital"));
        let start = docs.join("Vital");
        for d in [&start, &moved, &app_data.join("vital")] {
            std::fs::create_dir_all(d).unwrap();
        }
        assert_eq!(vital_folders(Some(&docs), None, Some(&app_data)), std::slice::from_ref(&start), "no settings yet");
        let config = serde_json::json!({ "data_directory": moved.to_string_lossy() }).to_string();
        std::fs::write(app_data.join("vital").join("Vital.config"), config).unwrap();
        assert_eq!(
            vital_folders(Some(&docs), None, Some(&app_data)),
            std::slice::from_ref(&moved),
            "moved: the old folder isn't read"
        );
        std::fs::write(moved.join("Wob.vital"), b"").unwrap();
        std::fs::write(moved.join("Saw.vitallfo"), b"").unwrap();
        std::fs::write(moved.join("Pad.wav"), b"").unwrap();
        let mut names: Vec<String> = shape_files(std::slice::from_ref(&moved))
            .files
            .iter()
            .map(|p| Path::new(p).file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["Saw.vitallfo", "Wob.vital"]);
        assert_eq!(vital_data_directory(br#"{"data_directory":"  "}"#), None);
        assert_eq!(vital_data_directory(b"not json"), None);
        assert_eq!(vital_folders(None, None, None), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_shape_folders_are_xfers_and_only_the_plugins_shape_files_are_listed() {
        let docs = std::env::temp_dir().join(format!("mo-shape-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&docs);
        let serum2 = docs.join("Xfer").join("Serum 2 Presets").join("LFO Shapes");
        let lfotool = docs.join("Xfer").join("LFOTool Presets");
        for d in [
            serum2.join("Rhythmic"),
            lfotool.join("Sidechain"),
            docs.join("Xfer").join("Serum 2 Presets").join("Presets"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in [
            serum2.join("Rhythmic").join("Bar Backbeat.XferShape"),
            serum2.join("SC1.shp"),
            serum2.join("readme.txt"),
            lfotool.join("Sidechain").join("Sidechain-1.fxp"),
            docs.join("Xfer").join("Serum 2 Presets").join("Presets").join("Lead.SerumPreset"),
        ] {
            std::fs::write(f, b"").unwrap();
        }
        let folders = shape_folders(Some(&docs), None);
        assert_eq!(folders, [serum2.clone(), lfotool.clone()], "Serum 1's folder isn't there, so isn't listed");
        // A Mac's audio presets folder, and the same folder given twice.
        let mac = docs.join("Library").join("Audio").join("Presets").join("Xfer Records");
        let mac = mac.join("Serum Presets").join("LFO Shapes");
        std::fs::create_dir_all(&mac).unwrap();
        assert_eq!(shape_folders(Some(&docs), Some(&docs)), [serum2.clone(), lfotool.clone(), mac]);
        assert_eq!(shape_folders(None, None), Vec::<PathBuf>::new());
        let names: Vec<String> = shape_files(&folders)
            .files
            .iter()
            .map(|p| Path::new(p).file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let mut names = names;
        names.sort();
        assert_eq!(names, ["Bar Backbeat.XferShape", "SC1.shp", "Sidechain-1.fxp"]);
        std::fs::remove_dir_all(&docs).unwrap();
    }

    #[test]
    fn a_curve_draws_from_edge_to_edge() {
        let c = curve("Rise", SourceKind::FlKnobMoves, "A", 1);
        let p = curve_path(&c.points, 100.0, 100.0);
        // Bent up to the top (late, so its middle leans to the low corner), straight down, then held to the end.
        assert_eq!(p, "M 0 100 L 0 100 Q 37.5 75 50 0 L 100 75 L 100 75");
        assert_eq!(curve_path(&[], 100.0, 100.0), "");
    }

    #[test]
    fn a_drag_card_draws_the_curve_the_page_draws() {
        let c = curve("Rise", SourceKind::FlKnobMoves, "A", 1);
        let line = curve_line_points(&c.points);
        // Held from the start, the bend in 8 steps, straight down, then held to the end: up from the bottom.
        assert_eq!(line.len(), 2 + 8 + 1 + 1);
        assert_eq!((line[0], line[1]), ((0.0, 0.0), (0.0, 0.0)));
        assert_eq!(line[9], (0.5, 1.0));
        assert_eq!(line[10..], [(1.0, 0.25), (1.0, 0.25)]);
        // Halfway through the bend it's late, as on the page: below the straight line, leaning to the low corner.
        let (x, y) = line[5];
        assert!((x - 0.3125).abs() < 1e-6 && (y - 0.375).abs() < 1e-6, "{x} {y}");
        assert!(y < x / 0.5);
        // A broken bend is drawn straight, here as on the page.
        let mut broken = c.points.clone();
        broken[0].bend = f64::NAN;
        assert_eq!(curve_line_points(&broken).len(), 2 + 1 + 1 + 1);
        assert!(!curve_path(&broken, 100.0, 100.0).contains("NaN"));
        assert!(curve_line_points(&[]).is_empty());
    }

    #[test]
    fn newest_save_of_each_song_that_keeps_settings() {
        assert!(keeps_settings("/a/B.FLP") && keeps_settings("/a/b.bwproject") && !keeps_settings("/a/b.song"));
        assert_eq!(year_of(1_767_225_600), Some(2026));
        assert_eq!(year_of(0), None);
    }

    #[test]
    fn the_saves_and_presets_made_for_trying_the_app_out_are_left_out() {
        // Solomon's F12 note, 25 Nov 2026: "anything with mo recipe shouldnt turn up in the app".
        let save = |path: &str, mtime: i64| Save {
            path: path.to_owned(),
            name: mo_formats::paths::stem(path).to_owned(),
            folder: "C:\\Songs".to_owned(),
            mtime,
            ..Save::default()
        };
        let saves = [
            save("C:\\Songs\\Night_2.flp", 100),
            save("C:\\Songs\\MO Recipe 03 automation.flp", 300),
            save("C:\\Songs\\MO Live Test.bwproject", 200),
        ];
        let songs = mo_library::songs::group_songs(
            &saves,
            &mo_library::SongChoices::default(),
            &mo_formats::dates::RealDates::now(),
        );
        assert_eq!(songs.len(), 3);
        let newest: Vec<String> = newest_saves(&songs, None).into_iter().map(|s| s.path).collect();
        assert_eq!(newest, ["C:\\Songs\\Night_2.flp"]);
        assert_eq!(curve_saves(&saves, None), ["C:\\Songs\\Night_2.flp"]);
        // A preset file, by its file's name or the name it keeps.
        let preset = |path: &str, name: &str| mo_presets::library::FoundPreset {
            path: path.to_owned(),
            file: Ok(mo_presets::files::PresetFile { name: name.to_owned(), programs: 1, ..Default::default() }),
        };
        let found = [
            preset("C:\\Presets\\Lead.fxp", "Lead"),
            preset("C:\\Presets\\MO Recipe Polysynth.bwpreset", "MO Recipe Polysynth"),
            preset("C:\\Presets\\Init.bwpreset", "MO Recipe Polysynth"),
        ];
        let items = file_items(&found, &[None, None, None]);
        let names: Vec<&str> = items.iter().map(|i| i.row.name.as_str()).collect();
        assert_eq!(names, ["Lead"]);
    }
}
