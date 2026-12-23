//! Looking for your music on this computer, for the quick start guide ([`super::Guide`]): where each DAW keeps its
//! projects unless told otherwise, then a quick look through the first few levels of your drives and your own folders
//! for project folders, sample folders and MIDI packs kept elsewhere. Everything here only lists folders and reads
//! names, sizes and dates: no file is opened, nothing is written. It waits on drives, so never on the window's thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use mo_formats::case;
use mo_library::scan;
use rayon::prelude::*;

use crate::song_library::usual_project_folders_of;

/// Where the guide looks.
#[derive(Clone, Debug, Default)]
pub struct Where {
    pub documents: Option<PathBuf>,
    pub home: Option<PathBuf>,
    /// Your Music, Desktop and Downloads folders, wherever they were moved to.
    pub own: Vec<PathBuf>,
    /// The folders an online drive keeps here (OneDrive, Dropbox): what's in them may be only online.
    pub clouds: Vec<PathBuf>,
    /// The drives, each by its top folder.
    pub drives: Vec<PathBuf>,
    /// Where programs are installed.
    pub programs: Vec<PathBuf>,
}

impl Where {
    /// This computer's own places.
    pub fn here() -> Where {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
        let given = |names: &[&str]| -> Vec<PathBuf> {
            let mut out: Vec<PathBuf> = names.iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
            out.dedup();
            out
        };
        let (drives, programs) = if cfg!(windows) {
            let drives = mo_space::after_move::local_drives().into_iter().map(PathBuf::from).collect();
            (drives, given(&["ProgramFiles", "ProgramFiles(x86)", "ProgramData"]))
        } else if cfg!(target_os = "macos") {
            let own = home.iter().map(|h| h.join("Applications"));
            (subfolders(Path::new("/Volumes")), std::iter::once(PathBuf::from("/Applications")).chain(own).collect())
        } else {
            (Vec::new(), vec![PathBuf::from("/opt")])
        };
        let mut own = mo_space::bitwig::own_folders();
        own.extend(home.iter().flat_map(|h| ["Music", "Desktop", "Downloads"].map(|name| h.join(name))));
        let mut clouds = given(&["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]);
        clouds.extend(home.iter().flat_map(|h| subfolders(h)).filter(|p| is_cloud(&name_of(p))));
        if cfg!(target_os = "macos") {
            clouds.extend(home.iter().flat_map(|h| subfolders(&h.join("Library").join("CloudStorage"))));
        }
        Where { documents: mo_space::bitwig::documents(), home, own, clouds, drives, programs }
    }

    /// The folders of your own that the look starts in, beside the drives.
    fn yours(&self) -> Vec<PathBuf> {
        self.documents.iter().chain(&self.own).chain(&self.clouds).chain(&self.home).cloned().collect()
    }

    /// The folders that hold everything of yours, never one kind of thing: none of them is offered itself.
    fn wide(&self) -> HashSet<String> {
        self.drives.iter().chain(&self.yours()).map(|p| key(p)).collect()
    }
}

/// Whether a folder in your home folder is one an online drive keeps there.
fn is_cloud(name: &str) -> bool {
    let name = case::to_lower(name);
    ["onedrive", "dropbox", "google drive", "googledrive", "iclouddrive", "icloud drive"]
        .iter()
        .any(|w| name.starts_with(w))
}

/// A path to compare: letter case, and a separator at the end, aside.
pub(super) fn key(path: &Path) -> String {
    text_key(&path.to_string_lossy())
}

pub(super) fn text_key(path: &str) -> String {
    let slashes = path.replace('\\', "/");
    case::key(slashes.trim_end_matches('/'))
}

/// The folders in `dir`, none when it can't be read.
fn subfolders(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The DAWs the app reads, in the order the guide lists them, as the library names them.
pub const DAWS: [&str; 4] = ["FL Studio", "Bitwig Studio", "Studio One", mo_formats::ableton::DAW];

/// The start of each DAW's name where programs are installed: in its maker's folder ("" for none), then its own.
const PROGRAMS: [(&str, &str, &str); 8] = [
    ("FL Studio", "Image-Line", "FL Studio"),
    ("FL Studio", "", "FL Studio"),
    ("Bitwig Studio", "", "Bitwig"),
    ("Studio One", "PreSonus", "Studio"),
    ("Studio One", "Fender", "Studio"),
    ("Studio One", "", "Studio One"),
    ("Studio One", "", "Fender Studio"),
    (mo_formats::ableton::DAW, "Ableton", "Live"),
];

/// The DAWs that are installed here, as far as their folders say.
pub fn installed(at: &Where) -> Vec<&'static str> {
    let starts = |path: &Path, with: &str| case::to_lower(&name_of(path)).starts_with(&case::to_lower(with));
    let mut found: Vec<&'static str> = Vec::new();
    for programs in &at.programs {
        let tops = subfolders(programs);
        for daw in DAWS {
            let there = PROGRAMS.iter().filter(|(d, ..)| *d == daw).any(|(_, maker, name)| {
                if maker.is_empty() {
                    tops.iter().any(|t| starts(t, name))
                } else {
                    let own = tops.iter().filter(|t| case::eq_ignore_case(&name_of(t), maker));
                    own.flat_map(|t| subfolders(t)).any(|t| starts(&t, name))
                }
            }) || (daw == mo_formats::ableton::DAW && tops.iter().any(|t| starts(t, "Ableton Live")));
            if there && !found.contains(&daw) {
                found.push(daw);
            }
        }
    }
    found
}

/// Each DAW's own project folder, where it saves unless told otherwise, when that's there.
pub fn usual(at: &Where) -> Vec<(&'static str, PathBuf)> {
    let Some(documents) = &at.documents else { return Vec::new() };
    DAWS.iter().filter_map(|daw| Some((*daw, usual_project_folders_of(daw, documents).into_iter().next()?))).collect()
}

/// FL Studio's own packs, in the newest version that's installed.
pub fn fl_packs(at: &Where) -> Option<PathBuf> {
    let versions = at.programs.iter().flat_map(|p| subfolders(&p.join("Image-Line")));
    versions
        .filter(|p| case::to_lower(&name_of(p)).starts_with("fl studio"))
        .map(|p| ["Data", "Patches", "Packs"].iter().fold(p, |p, part| p.join(part)))
        .filter(|p| p.is_dir())
        .max_by_key(|p| (version_of(p), case::key(&p.to_string_lossy())))
}

/// The version in the name of FL Studio's folder, by what's in it: "FL Studio 21" is 21, and older than "FL Studio
/// 2025"; "FL Studio" is 0.
fn version_of(packs: &Path) -> u64 {
    let name = packs.ancestors().nth(3).map(name_of).unwrap_or_default();
    let digits: String = name.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap_or(0)
}

/// What a look through the first levels of the drives found ([`sweep`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub projects: Vec<PathBuf>,
    pub samples: Vec<PathBuf>,
    pub midi: Vec<PathBuf>,
    /// Those of `samples` with files that are only online: reading them downloads them.
    pub online: Vec<PathBuf>,
    /// It ran out of time, or was stopped: there may be more.
    pub cut_short: bool,
}

/// How many levels of folders are looked in below a drive's top folder, and below your own folders. Deep enough for
/// `D:\Music\Bitwig Studio\Projects\Song\Song.bwproject`.
const LEVELS: usize = 5;
/// The most folders looked in, and the longest it looks: a drive full of small folders, or a slow one.
const MOST_FOLDERS: usize = 40_000;
const LONGEST: Duration = Duration::from_secs(20);

/// Folders that hold no music of yours: the system's, programs', games', and copies kept as backups.
fn passed_over(name: &str, parent: &str, top: bool) -> bool {
    const NEVER: [&str; 12] = [
        "Windows",
        "Windows.old",
        "Program Files",
        "Program Files (x86)",
        "ProgramData",
        "PerfLogs",
        "Recovery",
        "AppData",
        "SteamLibrary",
        "Steam",
        "XboxGames",
        "Epic Games",
    ];
    NEVER.iter().any(|n| case::eq_ignore_case(n, name))
        // A Mac's own, at the top; a Bitwig Studio folder's Library may hold samples.
        || (top && !cfg!(windows) && case::eq_ignore_case(name, "Library"))
        // Your own folder is looked in on its own.
        || (top && case::eq_ignore_case(name, "Users"))
        || name.starts_with(['$', '~'])
        || case::to_lower(name).contains("backup")
        || scan::skip_dir(name, parent)
}

/// Whether a folder's name says it holds samples.
fn says_samples(name: &str) -> bool {
    const WORDS: [&str; 14] = [
        "sample",
        "splice",
        "loopcloud",
        "loopmasters",
        "cymatics",
        "drum kit",
        "drumkit",
        "one shot",
        "one-shot",
        "oneshot",
        "sound pack",
        "soundpack",
        "sound kit",
        "loops",
    ];
    let name = case::to_lower(name);
    WORDS.iter().any(|w| name.contains(w))
}

fn says_midi(name: &str) -> bool {
    case::to_lower(name).contains("midi")
}

/// Whether a folder's name says it's where projects are kept, so it's offered as it is.
fn says_projects(name: &str) -> bool {
    const WORDS: [&str; 9] =
        ["project", "song", "flp", "fl studio", "bitwig", "studio one", "ableton", "live set", "beats"];
    let name = case::to_lower(name);
    WORDS.iter().any(|w| name.contains(w))
}

/// What one folder holds that the look cares about.
#[derive(Default)]
struct Listed {
    projects: Option<PathBuf>,
    samples: Vec<PathBuf>,
    midi: Vec<PathBuf>,
    next: Vec<PathBuf>,
}

/// Looks through the first [`LEVELS`] of the drives and your own folders for project folders, sample folders and MIDI
/// packs, by what's in them and what they're called. `known` are the folders of each kind there are already: those (and
/// all in them) aren't found again as that kind, though a project folder may well have your samples in it. Stops when
/// `stop` says so. On every core of the rayon pool it runs in.
pub fn sweep(at: &Where, known: &[Vec<String>; 3], stop: &(dyn Fn() -> bool + Sync)) -> Swept {
    let began = Instant::now();
    let wide = at.wide();
    let inside = known.each_ref().map(|k| scan::Inside::new(k));
    let any_known = scan::Inside::new(&known.concat());
    let [projects_known, samples_known, midi_known] = known;
    // Neither is a folder one of your project folders is in offered for the songs beside it.
    let not_above = around(&wide, projects_known.iter().map(Path::new));
    let mut seen: HashSet<String> = HashSet::new();
    let mut level: Vec<PathBuf> = Vec::new();
    for start in at.yours().into_iter().chain(at.drives.iter().cloned()) {
        if start.is_dir() && seen.insert(key(&start)) {
            level.push(start);
        }
    }
    let tops: HashSet<String> = at.drives.iter().chain(&at.home).map(|p| key(p)).collect();
    let mut out = Swept::default();
    // Each song's own folder names the one it's in again.
    let (mut projects, mut had): (Vec<PathBuf>, HashSet<String>) = Default::default();
    let mut looked = 0;
    for _ in 0..LEVELS {
        if level.is_empty() {
            break;
        }
        // The folders there are already come last, so a big one leaves room and time for the rest.
        level.sort_by_cached_key(|p| any_known.holds(&p.to_string_lossy()));
        looked += level.len();
        if looked > MOST_FOLDERS {
            out.cut_short = true;
            level.truncate(MOST_FOLDERS.saturating_sub(looked - level.len()));
        }
        let late = || stop() || began.elapsed() > LONGEST;
        let read: Vec<Option<Listed>> = level
            .par_iter()
            .map(|dir| if late() { None } else { Some(list(dir, &wide, &not_above, tops.contains(&key(dir)))) })
            .collect();
        level = Vec::new();
        for listed in read {
            let Some(l) = listed else {
                out.cut_short = true;
                continue;
            };
            projects.extend(l.projects.filter(|p| had.insert(key(p))));
            out.samples.extend(l.samples);
            out.midi.extend(l.midi);
            level.extend(l.next.into_iter().filter(|p| seen.insert(key(p))));
        }
        if out.cut_short {
            break;
        }
    }
    let new = |found: Vec<PathBuf>, known: &scan::Inside| -> Vec<PathBuf> {
        found.into_iter().filter(|p| !known.holds(&p.to_string_lossy())).collect()
    };
    let [projects_in, samples_in, midi_in] = &inside;
    out.projects = gathered(new(projects, projects_in), &not_above);
    // Never the folder your projects are in too.
    let apart = around(&not_above, out.projects.iter().map(PathBuf::as_path));
    let drawn = |found: &mut Vec<PathBuf>, known_in: &scan::Inside, known: &[String]| {
        let found_new = new(std::mem::take(found), known_in);
        *found = drawn_together(found_new, &around(&apart, known.iter().map(Path::new)));
    };
    drawn(&mut out.samples, samples_in, samples_known);
    drawn(&mut out.midi, midi_in, midi_known);
    let clouds: Vec<String> = at.clouds.iter().map(|c| c.to_string_lossy().into_owned()).collect();
    let clouds = scan::Inside::new(&clouds);
    let in_cloud = out.samples.iter().filter(|p| clouds.holds(&p.to_string_lossy()));
    out.online = in_cloud.filter(|p| !stop() && has_online_only(p)).cloned().collect();
    out
}

/// `wide`, and each of `folders` with every folder it's in: none of them is offered for what's beside those.
fn around<'a>(wide: &HashSet<String>, folders: impl Iterator<Item = &'a Path>) -> HashSet<String> {
    folders.flat_map(Path::ancestors).map(key).chain(wide.iter().cloned()).collect()
}

/// Whether some of the files in `folder` are only online: a look at the first few hundred.
fn has_online_only(folder: &Path) -> bool {
    const FILES: usize = 300;
    let (mut folders, mut left) = (std::collections::VecDeque::from([folder.to_path_buf()]), FILES);
    while let Some(dir) = folders.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                folders.push_back(entry.path());
            } else if mo_space::size::is_online_only(&meta) {
                return true;
            }
            left -= 1;
            if left == 0 {
                return false;
            }
        }
    }
    false
}

/// Lists one folder for [`sweep`]: `wide` ones aren't offered themselves, nor those in `not_above` for a song's own
/// folder in them.
fn list(dir: &Path, wide: &HashSet<String>, not_above: &HashSet<String>, top: bool) -> Listed {
    let mut out = Listed::default();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    let parent = name_of(dir);
    let mut folders: Vec<PathBuf> = Vec::new();
    // Whether projects lie in it, and the names of those from a DAW that gives each song a folder of its own.
    let (mut projects, mut songs) = (false, Vec::new());
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        // A link may lead anywhere, round to here too: what it leads to is looked in where it is.
        if kind.is_dir() {
            folders.push(path);
        } else if kind.is_file() && scan::is_project_file(&path.to_string_lossy()) {
            projects = true;
            if scan::daw_of(&path.to_string_lossy()) != Some("FL Studio") {
                songs.push(path);
            }
        }
    }
    if projects && !wide.contains(&key(dir)) {
        let own = is_a_song_s_own(&parent, &songs, &folders);
        let above = dir.parent().filter(|p| own && !not_above.contains(&key(p)));
        out.projects = Some(above.unwrap_or(dir).to_path_buf());
        // What's in a song's own folder is the song's: its samples aren't a sample folder.
        if own {
            return out;
        }
    }
    for folder in folders {
        let name = name_of(&folder);
        if passed_over(&name, &parent, top) {
            continue;
        }
        if says_midi(&name) {
            out.midi.push(folder);
        } else if says_samples(&name) {
            // Splice keeps its samples in a folder of their own, beside its presets.
            let own = folder.join("Samples");
            out.samples.push(if case::to_lower(&name).contains("splice") && own.is_dir() { own } else { folder });
        } else {
            out.next.push(folder);
        }
    }
    out
}

/// Whether a folder with `songs` in it is one song's own, as Bitwig, Studio One and Live make them: called like the
/// song, or with a folder in it that only the DAW makes. Else a project lies loose in a folder of many things.
fn is_a_song_s_own(name: &str, songs: &[PathBuf], folders: &[PathBuf]) -> bool {
    const MADE: [&str; 6] =
        ["Ableton Project Info", "auto-backups", "plugin-states", "master-recordings", "History", "Mixdown"];
    let name = case::to_lower(name);
    let alike = |song: &PathBuf| {
        let song = case::to_lower(&song.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        name.starts_with(&song) || song.starts_with(&name)
    };
    let made = |folder: &PathBuf| MADE.iter().any(|m| case::eq_ignore_case(m, &name_of(folder)));
    songs.iter().any(alike) || (!songs.is_empty() && folders.iter().any(made))
}

/// How many folders of projects in one folder are that folder ([`gathered`]), and how many when their names say
/// they're kept apart on purpose.
const A_FEW: usize = 3;
const MANY: usize = 6;

/// Folders of projects drawn together: three or more in one folder are that folder, unless their names say they're
/// kept apart on purpose ("FL Projects", "Bitwig Projects") and there are only a few; never one of `apart`. One inside
/// another goes with it.
fn gathered(mut found: Vec<PathBuf>, apart: &HashSet<String>) -> Vec<PathBuf> {
    found = outermost(found);
    loop {
        let mut beside: HashMap<String, (PathBuf, usize, usize)> = HashMap::new();
        for folder in &found {
            if let Some(above) = folder.parent().filter(|p| !apart.contains(&key(p)) && p.parent().is_some()) {
                let (_, plain, all) = beside.entry(key(above)).or_insert_with(|| (above.to_path_buf(), 0, 0));
                *plain += usize::from(!says_projects(&name_of(folder)));
                *all += 1;
            }
        }
        let many = beside.into_values().filter(|(_, plain, all)| *plain >= A_FEW || *all >= MANY);
        let mut above: Vec<PathBuf> = many.map(|(p, ..)| p).collect();
        if above.is_empty() {
            return found;
        }
        above.sort();
        found.extend(above);
        found = outermost(found);
    }
}

/// Folders of samples or MIDI drawn together, so thirty kits in one folder aren't thirty questions: [`MANY`] in one
/// folder are that folder, and so are [`MANY`] each in a folder of its own there ("Packs\Kit 1\MIDI"); never one of
/// `apart`.
fn drawn_together(found: Vec<PathBuf>, apart: &HashSet<String>) -> Vec<PathBuf> {
    let mut found = outermost(found);
    for up in [1, 2] {
        let mut under: HashMap<String, (PathBuf, usize)> = HashMap::new();
        for folder in &found {
            if let Some(above) = folder.ancestors().nth(up).filter(|p| !apart.contains(&key(p)) && p.parent().is_some())
            {
                under.entry(key(above)).or_insert_with(|| (above.to_path_buf(), 0)).1 += 1;
            }
        }
        let mut above: Vec<PathBuf> = under.into_values().filter(|(_, n)| *n >= MANY).map(|(p, _)| p).collect();
        above.sort();
        found.extend(above);
        found = outermost(found);
    }
    found
}

/// The folders that aren't inside another of them, each once, in the order they came.
fn outermost(folders: Vec<PathBuf>) -> Vec<PathBuf> {
    let all: HashSet<String> = folders.iter().map(|f| key(f)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let inside = |f: &Path| f.ancestors().skip(1).any(|above| all.contains(&key(above)));
    folders.into_iter().filter(|f| !inside(f) && seen.insert(key(f))).collect()
}

/// A folder's projects, counted ([`count_projects`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Projects {
    pub count: usize,
    /// The DAW nearly all of them are from, "" when they're mixed.
    pub daw: &'static str,
    /// Every DAW some of them are from, in no order that matters.
    pub daws: Vec<&'static str>,
    /// The newest one's name, and when it was saved (Unix seconds).
    pub newest: Option<(String, i64)>,
    /// It isn't there, or can't be read.
    pub away: bool,
}

/// Counts the projects the Songs page would list from `folder`. On the rayon pool it runs in.
pub fn count_projects(folder: &str, stop: &(dyn Fn() -> bool + Sync)) -> Projects {
    let found = scan::find_projects_until(&[folder.to_owned()], &[], &scan::Walked::default(), stop);
    let mut by_daw: HashMap<&'static str, usize> = HashMap::new();
    for f in &found.files {
        if let Some(daw) = scan::daw_of(&f.path) {
            *by_daw.entry(daw).or_default() += 1;
        }
    }
    let count = found.files.len();
    let daws: Vec<&'static str> = by_daw.keys().copied().collect();
    let most = by_daw.into_iter().max_by_key(|&(daw, n)| (n, daw));
    let newest = found.files.iter().max_by_key(|f| f.mtime).map(|f| {
        let stem = Path::new(&f.path.replace('\\', "/")).file_stem().map(|s| s.to_string_lossy().into_owned());
        (mo_library::songs::split(&stem.unwrap_or_default()).0, f.mtime)
    });
    Projects {
        count,
        daw: most.filter(|(_, n)| n * 10 >= count * 9).map_or("", |(daw, _)| daw),
        daws,
        newest,
        away: count == 0 && !Path::new(folder).is_dir(),
    }
}

/// A sample folder's sounds and MIDI files, counted ([`count_sounds`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sounds {
    pub count: usize,
    /// The MIDI files in it: how many, and the folders called something with "midi" in it that hold them (the
    /// outermost, each with how many); those in no such folder count only in the first.
    pub midi: usize,
    pub midi_folders: Vec<(String, usize)>,
    pub away: bool,
}

/// Whether the MIDI page reads this file from a MIDI folder.
fn is_midi(path: &str) -> bool {
    !mo_sounds::scan::is_mac_shadow(path) && mo_formats::midi::is_midi_path(path)
}

/// Counts the sounds the Sounds page would list from `folder`, and the MIDI files in it; `so_far` goes up as they're
/// found. On the rayon pool it runs in.
pub fn count_sounds(folder: &str, so_far: &AtomicUsize, stop: &(dyn Fn() -> bool + Sync)) -> Sounds {
    let (sounds, midi) = (AtomicUsize::new(0), std::sync::Mutex::new(Vec::new()));
    let looked = scan::find_files_until(
        &[folder.to_owned()],
        &|path: &str| {
            if mo_sounds::scan::is_sound_file(path) {
                sounds.fetch_add(1, Ordering::Relaxed);
                so_far.fetch_add(1, Ordering::Relaxed);
            } else if is_midi(path) {
                midi.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(path.to_owned());
            }
            // Counted, not listed: a sample drive's paths would take a hundred megabytes.
            false
        },
        &|name: &str, _: &str| mo_sounds::scan::is_hidden_folder(name),
        stop,
    );
    let midi = midi.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut folders: Vec<(String, usize)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for path in &midi {
        let Some(own) = midi_folder_of(path, folder) else { continue };
        let i = *at.entry(text_key(own)).or_insert_with(|| {
            folders.push((own.to_owned(), 0));
            folders.len() - 1
        });
        if let Some((_, n)) = folders.get_mut(i) {
            *n += 1;
        }
    }
    folders.sort();
    Sounds {
        count: sounds.into_inner(),
        midi: midi.len(),
        midi_folders: folders,
        away: looked.unreadable.iter().any(|u| text_key(u) == text_key(folder)),
    }
}

/// The outermost folder below `root` on the way to `path` that has "midi" in its name.
fn midi_folder_of<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let from = root.trim_end_matches(['\\', '/']).len();
    let rest = path.get(from..)?;
    let mut start = 0;
    for (i, c) in rest.char_indices() {
        if matches!(c, '\\' | '/') {
            if rest.get(start..i).is_some_and(says_midi) {
                return path.get(..from + i);
            }
            start = i + c.len_utf8();
        }
    }
    None
}

/// How many MIDI files the MIDI page would read from `folder`, and whether it isn't there.
pub fn count_midi(folder: &str, stop: &(dyn Fn() -> bool + Sync)) -> (usize, bool) {
    let count = AtomicUsize::new(0);
    let looked = scan::find_files_until(
        &[folder.to_owned()],
        &|path: &str| {
            count.fetch_add(usize::from(is_midi(path)), Ordering::Relaxed);
            false
        },
        &|name: &str, _: &str| mo_sounds::scan::is_hidden_folder(name),
        stop,
    );
    (count.into_inner(), looked.unreadable.iter().any(|u| text_key(u) == text_key(folder)))
}

/// How many samples from a folder make it worth offering ([`from_songs`]).
const USED_ENOUGH: usize = 5;

/// The folders your songs' samples come from that aren't in `taken` (the folders offered already, and your project
/// folders): below your own folders and the drives, the outermost that holds none of `taken`. `used` is each sample's
/// path once.
pub fn from_songs(at: &Where, used: &[String], taken: &[String]) -> Vec<PathBuf> {
    let wide = at.wide();
    // Not the folder yours are in too: it would be left out, as it holds them, and what's beside them with it.
    let above_taken = around(&HashSet::new(), taken.iter().map(Path::new));
    let taken = scan::Inside::new(taken);
    let mut found: HashMap<String, (PathBuf, usize)> = HashMap::new();
    for sample in used.iter().filter(|s| !taken.holds(s) && !s.starts_with('%')) {
        // From the outermost in, the first that's neither yours as a whole nor holds one that's taken.
        let folders: Vec<&Path> = Path::new(sample).ancestors().skip(1).collect();
        let Some(widest) = folders.iter().position(|f| wide.contains(&key(f))) else { continue };
        let inside: Vec<&Path> = folders.get(..widest).unwrap_or_default().to_vec();
        let named = |f: &Path| f.parent().map(name_of).unwrap_or_default();
        if inside
            .iter()
            .any(|f| passed_over(&name_of(f), &named(f), f.parent().is_some_and(|p| wide.contains(&key(p)))))
        {
            continue;
        }
        if let Some(folder) = inside.iter().rev().find(|f| !above_taken.contains(&key(f))) {
            found.entry(key(folder)).or_insert_with(|| (folder.to_path_buf(), 0)).1 += 1;
        }
    }
    let mut found: Vec<(PathBuf, usize)> =
        found.into_values().filter(|(folder, n)| *n >= USED_ENOUGH && folder.is_dir()).collect();
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    found.into_iter().map(|(folder, _)| folder).collect()
}

/// How many of the samples `used` are in each of `folders`.
pub fn used_in(folders: &[String], used: &[String]) -> Vec<usize> {
    folders.iter().map(|f| scan::Inside::new(&[f])).map(|f| used.iter().filter(|s| f.holds(s)).count()).collect()
}
