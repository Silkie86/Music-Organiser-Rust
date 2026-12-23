//! Bitwig's copies of Library multisamples inside a project. When a project uses a multisample, Bitwig keeps a copy in
//! the project's `multi-samples` folder, adding "-2" or "-3" to the name when it's taken ("Kicks 1 Select-3-2-2-3-2-2-
//! 2-2-2.multisample"), so the same sound sits in many projects. The project points at its own copy, so the copy can't
//! simply go: a "(fixed)" project that points at the Library file is written first (by the converter), and only the
//! copies it changed are offered for the Recycle Bin.
//!
//! [`LibraryIndex::copies_in`] finds the copies that are the same as a Library file byte for byte, and changes nothing.
//! [`saves_in`] lists a project folder's saves, each with its "(fixed)" project when it has one. [`remove_copies`]
//! sends the copies a "(fixed)" project no longer uses to the Recycle Bin, once you've opened it. [`fixed_projects`]
//! and [`remove_fixed_projects`] send the "(fixed)" projects themselves there, so the saves can be fixed again (while
//! Solomon tests Fix, 11 Nov 2026), but only those still as Fix left them (Solomon, 15 Nov).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use mo_formats::paths;
use mo_library::songs::{is_fixed_copy, made_for_tests};
use rayon::prelude::*;

use crate::clean::{Bin, Done, Problem, STOPPED, Sending, Sent, What, cant_keep};
use crate::prints::Prints;
use crate::size::{Stopped, file_hash, file_id, is_link, walk};
use crate::{key, real_path, really, text};

/// The folder in a Bitwig project (or template) its multisample copies are kept in.
pub const PROJECT_FOLDER: &str = "multi-samples";

/// The folder in a Bitwig project its single sample copies are kept in (a WAV it copied in from a sample pack, or from
/// another project's copy), named as the multisamples are ("ukg_snr_blaze-2-2-3.wav").
pub const SAMPLES_FOLDER: &str = "samples";

/// Whether a folder's name is one a Bitwig project keeps its own files in (mo-formats' list: samples, recordings,
/// bounces, multisamples and more) or its auto-backups. A sound in one of these (beside a Bitwig project) is the
/// project's, never the original of a copy.
fn own_folder(name: &str) -> bool {
    mo_formats::bitwig::reader::PROJECT_FOLDERS.iter().chain(&["auto-backups"]).any(|o| name.eq_ignore_ascii_case(o))
}

/// A project's copy that's the same as a Library file. It was the same byte for byte when looked at: whatever acts on
/// it (the converter, then the Recycle Bin) compares the two again first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryCopy {
    /// The copy in the project's `multi-samples` folder, or a single sample in its `samples` folder.
    pub in_project: String,
    /// The Library file (or for a single sample, the original sound) it's the same as, byte for byte.
    pub library_file: String,
    /// Its size: the room it takes in the project.
    pub bytes: u64,
}

/// The Library's multisamples, by size, with each one's fingerprints kept once read (and each copy's). Made once and
/// used for every project, so a file is read once, and again only if it changed since (rule 12). Kept for the next
/// look ([`LibraryIndex::list_again`]), a file already read isn't read again then either; and with a store
/// ([`LibraryIndex::remember_in`]), not after a restart either.
pub struct LibraryIndex {
    by_size: HashMap<u64, Vec<PathBuf>>,
    prints: Prints,
    /// What each save read by [`saved_sample_copies_in`] says its copies were copied from, with its size and time
    /// then: read again only once it's saved again (rule 12). Kept while the app runs only.
    saved: std::sync::Mutex<HashMap<PathBuf, SavedFrom>>,
}

/// A save's size and time when it was read, and where it says its copies were copied from.
type SavedFrom = (u64, Option<SystemTime>, std::sync::Arc<Vec<(String, String)>>);

impl LibraryIndex {
    /// Lists the multisamples in the Library folders (Bitwig's Multisamples folder, and any other the app knows). A
    /// project's or template's own copies (anything in a `multi-samples` folder, also when reached through a link)
    /// never count as Library files, even when a folder given holds projects: a copy would be pointed at another
    /// project's copy, or at itself, and then binned.
    pub fn new(folders: &[PathBuf], stop: &AtomicBool) -> Result<Self, Stopped> {
        // Each file with its folder's place in the list: Settings' Library comes first, so where one file is in more
        // than one Library, or one file is reached two ways, the first folder's wins (the whole-app review of 19 Nov,
        // FS-19: sorted by path alone, a Library on C: won over the one on K: Bitwig uses).
        let mut listed: Vec<(u64, usize, PathBuf)> = Vec::new();
        for (rank, folder) in folders.iter().enumerate() {
            // A Library folder moved to another drive with a link in its place (as Space's moves leave one) is read
            // where it really is, and its files keep the paths you know, through the link: they stay right if the
            // folder is moved back.
            let real = really(folder);
            listed.extend(walk(&real, false, stop, |path, meta| {
                if !is_multisample(path) || !meta.is_file() || in_a_project(path) {
                    return None;
                }
                Some((meta.len(), rank, folder.join(path.strip_prefix(&real).ok()?)))
            })?);
        }
        // Where each really is, worked out once here rather than for every copy.
        listed.par_sort_unstable();
        let found: Vec<(u64, PathBuf, String)> = listed
            .into_par_iter()
            .filter_map(|(size, _, path)| {
                let real = real_path(&text(&path))?;
                (!in_a_project(Path::new(&real))).then(|| (size, path, key(&real)))
            })
            .collect();
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        // One file reached two ways (a Library folder given, and a link to it given too) is listed once, so it's read
        // once and one path is picked for it.
        let mut seen = HashSet::new();
        let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        for (size, path, real) in found {
            if seen.insert(real) {
                by_size.entry(size).or_default().push(path);
            }
        }
        Ok(LibraryIndex { by_size, prints: Prints::default(), saved: Default::default() })
    }

    /// Lists the Library folders again for a new look (a multisample may have been added or removed since), keeping
    /// the fingerprints read so far: a file is read again only if its size or time changed. Stopped, it's as it was.
    pub fn list_again(&mut self, folders: &[PathBuf], stop: &AtomicBool) -> Result<(), Stopped> {
        self.by_size = Self::new(folders, stop)?.by_size;
        Ok(())
    }

    /// Keeps the fingerprints between runs in the store at `path` (`prints::FILE_NAME` in the app's data folder),
    /// taking in what it kept: a file read before a restart isn't read again while it's unchanged. Returns how many
    /// files it knew. An error says why there's no store; the fingerprints are then kept while the app runs only.
    pub fn remember_in(&mut self, path: &Path) -> Result<usize, String> {
        self.prints.remember_in(path)
    }

    /// Writes the fingerprints read since the last time to the store. After a whole look (`whole_look`: one that
    /// went through every project folder), the files it didn't ask about are forgotten, so the store holds no more
    /// than one look's files (rule 28). An error says why it couldn't be written.
    pub fn keep(&self, whole_look: bool) -> Result<(), String> {
        self.prints.keep(whole_look)
    }

    /// Where a save says its copies were copied from (`mo_formats::bitwig::copied_from`), read once while it's
    /// unchanged. Nothing for a save that can't be read now (kept from, so it's read again at the next look) or can't be
    /// decoded (kept: it's read again once saved again). A damaged save that trips the decoder is one warning line in
    /// the log (`mo_catch::catch`), never the end of the look.
    fn copied_from(&self, save: &Path) -> std::sync::Arc<Vec<(String, String)>> {
        let Some((len, at)) = fs::metadata(save).ok().map(|m| (m.len(), m.modified().ok())) else {
            return Default::default();
        };
        let known = self.saved.lock().ok().and_then(|s| s.get(save).cloned());
        if let Some((l, t, from)) = known
            && l == len
            && t == at
        {
            return from;
        }
        // Not read now (locked while a virus checker or Bitwig has it, a drive waking up): tried again next look.
        let Ok(raw) = fs::read(save) else { return Default::default() };
        let read = mo_catch::catch(std::panic::AssertUnwindSafe(|| {
            mo_formats::bitwig::decode(raw).ok().map(|doc| mo_formats::bitwig::copied_from(&doc))
        }));
        let from: std::sync::Arc<Vec<(String, String)>> = read.ok().flatten().unwrap_or_default().into();
        if let Ok(mut s) = self.saved.lock() {
            s.insert(save.to_path_buf(), (len, at, from.clone()));
        }
        from
    }

    /// Lets go of the fingerprints held, when their store has every one ([`Prints::let_go`]): the next look takes them
    /// in again with [`LibraryIndex::remember_in`]. What the saves say they were copied from stays, as only this
    /// holds it. Whether it did.
    pub fn let_go_of_prints(&mut self) -> bool {
        self.prints.let_go()
    }

    /// Whether the fingerprints are kept in a store ([`LibraryIndex::remember_in`] worked).
    pub fn remembers(&self) -> bool {
        self.prints.remembers()
    }

    /// The copies in one project folder that are the same as a Library file. A copy that's a link, or that isn't the
    /// same as any, isn't listed. Where more than one Library file is the same, the one with the copy's own name (or
    /// that name with fewer of Bitwig's "-2" endings) is picked, or else the shortest name. Only copies and Library
    /// files of the same size are read, each once. Hand the whole list to the converter in one go: each fix writes a
    /// new "(fixed N)" project, and an earlier one still names the copies it didn't cover, so those would have to stay.
    pub fn copies_in(&self, project: &Path, stop: &AtomicBool) -> Result<Vec<LibraryCopy>, Stopped> {
        let folder = project.join(PROJECT_FOLDER);
        if is_link(&folder) || !folder.is_dir() {
            return Ok(Vec::new());
        }
        // Only the folder's own files, as Bitwig keeps its copies: one in a folder below isn't a copy Fix can point
        // back (the whole-app review of 19 Nov, FS-21: it made every Fix of the project fail).
        let found: Vec<(PathBuf, u64)> = fs::read_dir(&folder)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| {
                        // The entry's own type: a link isn't a copy.
                        let meta = fs::symlink_metadata(e.path()).ok()?;
                        let path = e.path();
                        (is_multisample(&path) && meta.is_file() && self.by_size.contains_key(&meta.len()))
                            .then_some((path, meta.len()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        // First the prints of each file's ends (64 KB at each end): a copy and a Library file whose ends differ aren't
        // the same, and neither is read whole. Each Library file that could match is read once (all at the same
        // time), before any copy is compared.
        let mut wanted: Vec<&PathBuf> =
            found.iter().filter_map(|(_, bytes)| self.by_size.get(bytes)).flatten().collect();
        wanted.sort_unstable();
        wanted.dedup();
        let library_ends: HashMap<&PathBuf, [u8; 32]> =
            wanted.into_par_iter().filter_map(|l| self.prints.ends(l, stop).map(|print| (l, print))).collect();
        let maybe: Vec<(&PathBuf, u64, Vec<&PathBuf>)> = found
            .par_iter()
            .filter_map(|(path, bytes)| {
                let ends = self.prints.ends(path, stop)?;
                let same: Vec<&PathBuf> =
                    self.by_size.get(bytes)?.iter().filter(|l| library_ends.get(l) == Some(&ends)).collect();
                (!same.is_empty()).then_some((path, *bytes, same))
            })
            .collect();
        // Then the whole prints, only where the ends are the same: each Library file once, then the copies.
        let mut wanted: Vec<&PathBuf> = maybe.iter().flat_map(|(_, _, same)| same.iter().copied()).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let library_prints: HashMap<&PathBuf, [u8; 32]> =
            wanted.into_par_iter().filter_map(|l| self.prints.whole(l, stop).map(|print| (l, print))).collect();
        let copies: Vec<Option<LibraryCopy>> = maybe
            .par_iter()
            .map(|(path, bytes, same)| {
                let print = self.prints.whole(path, stop)?;
                let same: Vec<&PathBuf> =
                    same.iter().copied().filter(|l| library_prints.get(l) == Some(&print)).collect();
                let library = best(path, &same)?;
                Some(LibraryCopy { in_project: text(path), library_file: text(library), bytes: *bytes })
            })
            .collect();
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        let mut copies: Vec<LibraryCopy> = copies.into_iter().flatten().collect();
        copies.sort_by(|a, b| a.in_project.cmp(&b.in_project));
        Ok(copies)
    }
}

/// The Sounds library's sounds of a file name (its paths), as [`sample_copies_in`] asks for them.
pub type Named<'a> = dyn Fn(&str) -> Vec<String> + Sync + 'a;

/// The single sample copies in a project's `samples` folder: each file that's the same, byte for byte, as a sound the
/// Sounds library knows outside any Bitwig project (`named` gives the library's sounds of a name), with its own name or
/// that name with Bitwig's "-2" endings taken off ("ukg_snr_blaze-2-2-3.wav" is a copy of "ukg_snr_blaze.wav").
/// Solomon chose this on 15 Nov 2026: each sampler keeps its own sound, played from the original, and the copies can
/// then go. A file whose name matches no sound, or whose sound differs, is the project's own (a recording, say) and
/// isn't listed. Only sounds of the same size are read, with the same prints as the multisamples. The ones the
/// library doesn't know may still be found where the project says they came from ([`saved_sample_copies_in`]).
pub fn sample_copies_in(
    index: &LibraryIndex,
    project: &Path,
    named: &Named<'_>,
    stop: &AtomicBool,
) -> Result<Vec<LibraryCopy>, Stopped> {
    let found = samples_in(project);
    if stop.load(Ordering::Relaxed) {
        return Err(Stopped);
    }
    // Each copy's possible originals: the library's sounds of each of its names, of its size, outside any project.
    let outside = Outside::default();
    let extension = |p: &Path| p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let maybe: Vec<(&PathBuf, u64, Vec<PathBuf>)> = found
        .par_iter()
        .filter_map(|(path, bytes)| {
            let ext = extension(path);
            let mut same_size: Vec<PathBuf> = Vec::new();
            for name in names(path) {
                for sound in named(&format!("{name}{ext}")) {
                    let sound = PathBuf::from(sound);
                    if !same_size.contains(&sound) && outside.could_be_original(&sound, path, *bytes) {
                        same_size.push(sound);
                    }
                }
            }
            (!same_size.is_empty()).then_some((path, *bytes, same_size))
        })
        .collect();
    same_bytes(index, maybe.iter().map(|(p, b, o)| (*p, *b, o.as_slice())).collect(), stop)
}

/// The single sample copies in a project's `samples` folder that aren't in `known` (the ones [`sample_copies_in`]
/// found), each the same, byte for byte, as the file the project's own saves say it was copied from: Bitwig keeps that
/// full path in the copy's file reference (`mo_formats::bitwig::copied_from`). Solomon's Nuero garage 7 (26 Nov 2026)
/// had 336 Loopmasters Khords samples copied in from `C:\ProgramData\Loopmasters\Khords`, a folder the Sounds library
/// doesn't look in, so Fix left them all on the copies. The checks are [`sample_copies_in`]'s: the original is there,
/// of the same size, outside every Bitwig project's own folders, and the same byte for byte. Only each song's newest
/// save beside the project is read (the one Fix writes from; not its auto-backups, nor a "(fixed)" project), each once
/// while it's unchanged, and only while a copy is still unfound: a folder whose copies were all found is never read.
/// `saves` is the folder's [`saves_in`], listed here when it's needed and not given.
pub fn saved_sample_copies_in(
    index: &LibraryIndex,
    project: &Path,
    saves: &mut Option<Vec<Save>>,
    known: &[LibraryCopy],
    stop: &AtomicBool,
) -> Result<Vec<LibraryCopy>, Stopped> {
    let known: HashSet<String> = known.iter().map(|c| key(&c.in_project)).collect();
    let mut left: Vec<(PathBuf, u64)> =
        samples_in(project).into_iter().filter(|(path, _)| !known.contains(&key(&text(path)))).collect();
    if left.is_empty() {
        return Ok(Vec::new());
    }
    let saves = match saves {
        Some(listed) => listed,
        None => saves.insert(saves_in(project, stop)?),
    };
    let outside = Outside::default();
    let mut maybe: Vec<(PathBuf, u64, Vec<PathBuf>)> = Vec::new();
    for save in newest_of_each_song(project, saves) {
        if left.is_empty() {
            break;
        }
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        let from = index.copied_from(&save.path);
        // By the copy's name in the project's samples folder ("samples/Air Trumpets-2.wav"), as Windows compares names.
        let mut saved: HashMap<String, Vec<&str>> = HashMap::new();
        for (inside, original) in from.iter() {
            if let Some(name) = in_samples_folder(inside) {
                saved.entry(key(name)).or_default().push(original);
            }
        }
        left.retain(|(path, bytes)| {
            let name = path.file_name().map(|n| key(&n.to_string_lossy())).unwrap_or_default();
            let originals: Vec<PathBuf> = saved
                .get(&name)
                .into_iter()
                .flatten()
                .map(PathBuf::from)
                .filter(|original| outside.could_be_original(original, path, *bytes))
                .collect();
            if originals.is_empty() {
                return true;
            }
            maybe.push((path.clone(), *bytes, originals));
            false
        });
    }
    same_bytes(index, maybe.iter().map(|(p, b, o)| (p, *b, o.as_slice())).collect(), stop)
}

/// Each song's newest save beside the project (saves newest first, as [`saves_in`] lists them), songs told apart as
/// the Songs page tells them (`mo_library::songs::key`): the saves Fix writes from.
fn newest_of_each_song<'a>(project: &Path, saves: &'a [Save]) -> impl Iterator<Item = &'a Save> {
    let folder = text(project);
    let mut songs = HashSet::new();
    saves.iter().filter(move |s| {
        let stem = paths::stem(&s.path.to_string_lossy()).to_owned();
        !s.below && songs.insert(mo_library::songs::key(&folder, "Bitwig", &stem))
    })
}

/// Marks a save's "(fixed)" project out of date when it still keeps one of `saved` (copies found where the saves say
/// they came from, [`saved_sample_copies_in`]) as a copy in the project's samples folder: it was written before Fix
/// looked there, and Fix can now point it at its original. One that already points them there stays fixed. Each fixed
/// project is read once while it's unchanged.
pub fn fixed_still_keeping(index: &LibraryIndex, saves: &mut [Save], saved: &[LibraryCopy]) {
    let names: HashSet<String> =
        saved.iter().filter_map(|c| Path::new(&c.in_project).file_name().map(|n| key(&n.to_string_lossy()))).collect();
    if names.is_empty() {
        return;
    }
    for save in saves {
        if let Some((fixed, current)) = &mut save.fixed
            && *current
        {
            let from = index.copied_from(fixed);
            let keeps =
                from.iter().any(|(inside, _)| in_samples_folder(inside).is_some_and(|n| names.contains(&key(n))));
            *current = !keeps;
        }
    }
}

/// A copy's name, when a save's place for a file inside the project ("samples/Air Trumpets-2.wav", either slash) is
/// in its `samples` folder itself, where Bitwig keeps its copies.
fn in_samples_folder(inside: &str) -> Option<&str> {
    let (folder, name) = inside.split_once(['/', '\\'])?;
    (folder.eq_ignore_ascii_case(SAMPLES_FOLDER) && !name.is_empty() && !name.contains(['/', '\\'])).then_some(name)
}

/// The files in a project's `samples` folder itself, with their sizes: Bitwig puts its copies there, never in a folder
/// below. Not a link, nor what's in a `samples` folder that is one.
fn samples_in(project: &Path) -> Vec<(PathBuf, u64)> {
    let folder = project.join(SAMPLES_FOLDER);
    if is_link(&folder) || !folder.is_dir() {
        return Vec::new();
    }
    fs::read_dir(&folder)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let meta =
                        e.metadata().ok().filter(|m| m.is_file() && !e.file_type().is_ok_and(|t| t.is_symlink()))?;
                    Some((e.path(), meta.len()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a sound may be the original of a single sample copy, with whether each folder is a project's own asked
/// once.
#[derive(Default)]
struct Outside {
    own: std::sync::Mutex<HashMap<PathBuf, bool>>,
}

impl Outside {
    /// Whether `sound` may be the original of `copy` (of `bytes`): a file of the same size, not the copy itself, and
    /// outside every Bitwig project's own folders and every "(old copy)" folder.
    fn could_be_original(&self, sound: &Path, copy: &Path, bytes: u64) -> bool {
        let size = fs::symlink_metadata(sound).ok().filter(|m| m.is_file()).map(|m| m.len());
        size == Some(bytes) && !crate::half_copy::same_place(&text(sound), &text(copy)) && self.outside(sound)
    }

    fn outside(&self, sound: &Path) -> bool {
        let Some(at) = sound.parent() else { return false };
        if let Some(known) = self.own.lock().ok().and_then(|o| o.get(at).copied()) {
            return !known;
        }
        let real = real_path(&text(at)).map(PathBuf::from);
        let inside = in_old_copy(at)
            || in_bitwig_project(at)
            || in_passing_place(at)
            || real.as_deref().is_some_and(|r| in_old_copy(r) || in_bitwig_project(r) || in_passing_place(r));
        if let Ok(mut o) = self.own.lock() {
            o.insert(at.to_path_buf(), inside);
        }
        !inside
    }
}

/// Of each copy's possible originals (of its size), the ones the same byte for byte, and of those the one it was most
/// likely copied from ([`best`]): each original read once, its ends then (where those match) the whole of it, as for
/// the multisamples.
fn same_bytes(
    index: &LibraryIndex,
    maybe: Vec<(&PathBuf, u64, &[PathBuf])>,
    stop: &AtomicBool,
) -> Result<Vec<LibraryCopy>, Stopped> {
    let mut wanted: Vec<&PathBuf> = maybe.iter().flat_map(|(_, _, same)| same.iter()).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let ends: HashMap<&PathBuf, [u8; 32]> =
        wanted.into_par_iter().filter_map(|s| index.prints.ends(s, stop).map(|print| (s, print))).collect();
    let maybe: Vec<(&PathBuf, u64, Vec<&PathBuf>)> = maybe
        .par_iter()
        .filter_map(|(path, bytes, same_size)| {
            let own_ends = index.prints.ends(path, stop)?;
            let same: Vec<&PathBuf> = same_size.iter().filter(|s| ends.get(s) == Some(&own_ends)).collect();
            (!same.is_empty()).then_some((*path, *bytes, same))
        })
        .collect();
    let mut wanted: Vec<&PathBuf> = maybe.iter().flat_map(|(_, _, same)| same.iter().copied()).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let wholes: HashMap<&PathBuf, [u8; 32]> =
        wanted.into_par_iter().filter_map(|s| index.prints.whole(s, stop).map(|print| (s, print))).collect();
    let copies: Vec<Option<LibraryCopy>> = maybe
        .par_iter()
        .map(|(path, bytes, same)| {
            let print = index.prints.whole(path, stop)?;
            let same: Vec<&PathBuf> = same.iter().copied().filter(|s| wholes.get(s) == Some(&print)).collect();
            let original = best(path, &same)?;
            Some(LibraryCopy { in_project: text(path), library_file: text(original), bytes: *bytes })
        })
        .collect();
    if stop.load(Ordering::Relaxed) {
        return Err(Stopped);
    }
    let mut copies: Vec<LibraryCopy> = copies.into_iter().flatten().collect();
    copies.sort_by(|a, b| a.in_project.cmp(&b.in_project));
    Ok(copies)
}

/// Whether a folder is, or is in, one of a Bitwig project's own folders ([`own_folder`]) beside a Bitwig project (its
/// `.bitwig-project` marker, or a save).
fn in_bitwig_project(path: &Path) -> bool {
    path.ancestors().any(|folder| {
        let own = folder.file_name().is_some_and(|n| own_folder(&n.to_string_lossy()));
        own && folder.parent().is_some_and(|project| {
            project.join(".bitwig-project").exists()
                || fs::read_dir(project).is_ok_and(|entries| {
                    entries.flatten().any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("bwproject")))
                })
        })
    })
}

/// The project folders under `roots` that hold a Bitwig project and a `multi-samples` or `samples` folder, each once,
/// in the order of their paths: the folders [`LibraryIndex::copies_in`] and [`sample_copies_in`] look in. A root
/// moved to another drive with a link in its place is read where it really is, and its folders keep the paths you
/// know, as for the Library. A folder reached two ways (roots inside each other, spelled in another case, or one
/// through a link) is listed once, so its copies count once. Folders in an "… (old copy)" folder that a move left
/// behind are left out: that goes as a whole. So is a folder whose only projects were made for trying the app out
/// ([`made_for_tests`]: "MO Recipe 05 drum machine"; Solomon's F12 note, 25 Nov 2026). Call it off the window's
/// thread.
pub fn project_folders(roots: &[PathBuf], stop: &AtomicBool) -> Result<Vec<PathBuf>, Stopped> {
    let mut found = Vec::new();
    for root in roots {
        let real = really(root);
        found.extend(walk(&real, false, stop, |path, meta| {
            let project = meta.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bwproject"));
            let folder = path.parent()?;
            let for_tests = path.file_stem().is_some_and(|name| made_for_tests(&name.to_string_lossy()));
            if !project || in_a_project(folder) || for_tests {
                return None;
            }
            if !folder.join(PROJECT_FOLDER).is_dir() && !folder.join(SAMPLES_FOLDER).is_dir() {
                return None;
            }
            let inside = folder.strip_prefix(&real).ok()?;
            let shown = if inside.as_os_str().is_empty() { root.clone() } else { root.join(inside) };
            (!in_old_copy(&shown)).then_some(shown)
        })?);
    }
    found.sort_unstable();
    let mut seen = HashSet::new();
    found.retain(|folder| {
        let shown = text(folder);
        seen.insert(key(&real_path(&shown).unwrap_or(shown)))
    });
    Ok(found)
}

/// Documents, where Bitwig keeps its Bitwig Studio folder unless told otherwise: on Windows where Windows says it is
/// (it may have been moved, to OneDrive say), on a Mac the one in your home folder, and on Linux the home folder
/// itself.
pub fn documents() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        known_folders::get_known_folder_path(known_folders::KnownFolder::Documents)
    }
    #[cfg(not(windows))]
    {
        let home = crate::home_folder()?;
        Some(if cfg!(target_os = "macos") { home.join("Documents") } else { home })
    }
}

/// Your Music, Desktop and Downloads folders where Windows says they are (they may have been moved, to OneDrive say);
/// none elsewhere, as they're in your home folder there.
pub fn own_folders() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        use known_folders::{KnownFolder, get_known_folder_path};
        [KnownFolder::Music, KnownFolder::Desktop, KnownFolder::Downloads]
            .into_iter()
            .filter_map(get_known_folder_path)
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// One of the Bitwig projects in a project folder: one of your saves beside the project, or one in a folder below it
/// (Bitwig's auto-backups).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Save {
    pub path: PathBuf,
    /// When it was last saved, when that can be read.
    pub modified: Option<SystemTime>,
    /// In a folder below the project's own (Bitwig's auto-backups).
    pub below: bool,
    /// Its newest "(fixed)" project, beside it ("<name> (fixed).bwproject", or "(fixed 2)" and on), and whether that's
    /// as new as the save or newer. An older one was written before the save was saved again, or by an older Fix
    /// ([`fix_writes_library_files`]).
    pub fixed: Option<(PathBuf, bool)>,
}

impl Save {
    /// Whether it has a "(fixed)" project as new as it.
    pub fn is_fixed(&self) -> bool {
        matches!(self.fixed, Some((_, true)))
    }
}

/// When Fix began writing a copy's sample file the way Bitwig writes a Library file (#462, merged 11 Nov 2026 04:18
/// UTC). A "(fixed)" project written before then has its multisamples missing in Bitwig (Solomon, 15 Nov 2026: he
/// opened neon rmx 40's from 10 Nov), so its save is offered to be fixed again, as one saved again since is.
pub fn fix_writes_library_files() -> SystemTime {
    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_794_370_717)
}

/// When Fix began pointing a project's single sample copies at their originals ([`sample_copies_in`]): #642 merged,
/// 15 Nov 2026 15:33:09 UTC (it was 14:24, before the merge, so a build from that hour counted as the new Fix: the
/// whole-app review of 19 Nov, FS-20). A "(fixed)" project written before then left every sample copy in use.
pub fn fix_relinks_samples() -> SystemTime {
    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_794_756_789)
}

/// Marks the "(fixed)" projects written before [`fix_relinks_samples`] as out of date, for a project with single sample
/// copies: Fix can now point those at their originals too. One whose time can't be read counts as out of date.
pub fn fixed_before_samples(saves: &mut [Save]) {
    fixed_before(saves, fix_relinks_samples());
}

/// Marks the "(fixed)" projects written before `at` as out of date; one whose time can't be read counts as out of date.
fn fixed_before(saves: &mut [Save], at: SystemTime) {
    for save in saves {
        if let Some((fixed, current)) = &mut save.fixed {
            let written = fs::metadata(&*fixed).and_then(|m| m.modified()).ok();
            *current = *current && written.is_some_and(|written| written >= at);
        }
    }
}

/// The Bitwig projects in a project folder and the folders below it, for a fix: your saves beside the project, newest
/// first, then the ones in folders below it (Bitwig's auto-backups), newest first. A "(fixed)" project isn't one of
/// them: it's its save's [`Save::fixed`]. Nor is a "._" file a Mac leaves. Links aren't followed. Call it off the
/// window's thread.
pub fn saves_in(folder: &Path, stop: &AtomicBool) -> Result<Vec<Save>, Stopped> {
    let found = walk(folder, false, stop, |path, meta| {
        let shadow = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("._"));
        let project = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bwproject"));
        (meta.is_file() && project && !shadow).then(|| (path.to_path_buf(), meta.modified().ok()))
    })?;
    let stem = |p: &Path| paths::stem(&p.to_string_lossy()).to_owned();
    let (fixed, mut saves): (Vec<_>, Vec<_>) = found.into_iter().partition(|(p, _)| is_fixed_copy(&stem(p)));
    // Newest first; saves of the same time in the order of their paths, so a folder always lists the same way.
    let newest_first = |a: &(PathBuf, Option<SystemTime>), b: &(PathBuf, Option<SystemTime>)| {
        b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0))
    };
    saves.sort_by(newest_first);
    let mut out: Vec<Save> = saves
        .into_iter()
        .map(|(path, modified)| {
            let name = stem(&path);
            let twin = fixed
                .iter()
                .filter(|(f, _)| f.parent() == path.parent())
                .filter(|(f, _)| fixed_from(&stem(f)).is_some_and(|from| from.eq_ignore_ascii_case(&name)))
                .min_by(|a, b| newest_first(a, b));
            let below = path.parent() != Some(folder);
            let current =
                |at: &Option<SystemTime>| *at >= modified && at.is_some_and(|at| at >= fix_writes_library_files());
            Save { fixed: twin.map(|(f, at)| (f.clone(), current(at))), path, modified, below }
        })
        .collect();
    // Your own saves first; each group stays newest first.
    out.sort_by_key(|s| s.below);
    Ok(out)
}

/// The name of the save a "(fixed)" project was written from, as the converter names them: "Song v2" for
/// "Song v2 (fixed)" and "Song v2 (fixed 3)". None for any other name.
pub fn fixed_from(stem: &str) -> Option<&str> {
    // Lower case keeps every byte where it was, so `at` is a place in `stem` too.
    let at = stem.to_ascii_lowercase().rfind(" (fixed")?;
    let tail = stem[at + " (fixed".len()..].strip_suffix(')')?;
    let numbered = tail.strip_prefix(' ').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    (tail.is_empty() || numbered).then(|| &stem[..at])
}

/// Whether a file is somewhere that isn't kept: a Temp folder (Windows or the system may clear it, and a zip opened
/// in Explorer is unpacked there), the Recycle Bin, a network drive or a drive that can be taken out. Never an
/// original a project's own copy may go to the Recycle Bin for: the fixed song would lose its only sound (the
/// whole-app review of 19 Dec, SF-1; rule 2).
fn in_passing_place(path: &Path) -> bool {
    let k = key(&text(path));
    let mut temps: Vec<PathBuf> = vec![std::env::temp_dir()];
    for var in ["TEMP", "TMP", "LOCALAPPDATA", "WINDIR"] {
        if let Some(v) = std::env::var_os(var) {
            let v = PathBuf::from(v);
            temps.push(if var == "LOCALAPPDATA" || var == "WINDIR" { v.join("Temp") } else { v });
        }
    }
    let under = |folder: &Path| {
        let f = key(&text(folder));
        f.len() > 1 && k.strip_prefix(f.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    if temps.iter().any(|t| under(t) || real_path(&text(t)).is_some_and(|r| under(Path::new(&r)))) {
        return true;
    }
    if path.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("$recycle.bin")) {
        return true;
    }
    let real = real_path(&text(path)).unwrap_or_else(|| text(path));
    crate::clean::on_network(&text(path)) || crate::clean::on_network(&real) || crate::clean::on_removable(&real)
}

/// Whether a folder is in (or is) a folder a move left behind as "… (old copy)".
fn in_old_copy(folder: &Path) -> bool {
    folder.components().any(|c| c.as_os_str().to_string_lossy().ends_with(crate::folder_move::OLD_SUFFIX))
}

/// A "(fixed)" project the converter wrote, and what it changed.
pub struct FixedProject<'a> {
    /// The "(fixed)" project, beside the original in the project folder.
    pub file: &'a Path,
    /// What it changed: each copy in the project's `multi-samples` folder, and the Library file it uses instead.
    pub changed: &'a [(PathBuf, PathBuf)],
    /// Bitwig's Library folders: the file used instead must be in one of them.
    pub library_folders: &'a [PathBuf],
    /// Why a copy (and the Library file used instead) is still named by a Bitwig file in the project folder or below
    /// it (the fixed project, other saves, autosaves, templates), apart from the original project; `None` when nothing
    /// else names it. The app passes the converter's own check (`mo_convert::relink::still_named`), so it's read again
    /// just before the copy goes.
    pub still_named: &'a (dyn Fn(&Path, &Path) -> Option<String> + Sync),
}

/// Sends the copies a "(fixed)" project no longer uses to the Recycle Bin. This is the one place Space removes samples,
/// an exception to rule 2 that Solomon chose (31 Oct 2026): a copy goes only while the same sound stays in the
/// Library. On 17 Nov 2026 he widened it to a project's own sample copies ("Bin them anyway"): one goes only while the
/// sample it was copied from stays where it is, outside every project's own folders. The app calls it only after you've opened the fixed project and checked it plays, and says first that
/// the original project can't find these copies once they've gone.
///
/// Each is checked again just before it goes: the fixed project is there and is a "(fixed)" one; the copy is a
/// multisample file (not a link) in that project's own `multi-samples` folder, or a single sample in its `samples`
/// folder (neither a link), on a drive with a Recycle Bin; the file used instead is in a Library folder (for a sample,
/// anywhere outside a Bitwig project's own folders), isn't a project's copy and isn't the same file on disk;
/// no other Bitwig file in the project folder names the copy ([`FixedProject::still_named`]); and the two are still
/// the same byte for byte (each Library file read once). Any that Windows guards go in one administrator step at the
/// end, checked again just before it asks.
pub fn remove_copies(fixed: &FixedProject<'_>, bin: &dyn Bin, stop: &AtomicBool) -> Done {
    let mut done = Done::default();
    let prints = Prints::default();
    let libraries: Vec<PathBuf> = fixed.library_folders.iter().filter_map(|f| fs::canonicalize(f).ok()).collect();
    let (prints, libraries) = (&prints, &libraries);
    let mut sending = Sending::new(bin, stop);
    // Each file once, by where it really is (worked out before any goes): the first path sent for it, by that place.
    // One whose first path stayed is still checked by the next.
    let reals: Vec<Option<PathBuf>> = fixed.changed.iter().map(|(copy, _)| fs::canonicalize(copy).ok()).collect();
    let mut sent: HashMap<PathBuf, &Path> = HashMap::new();
    for ((copy, library), real_before) in fixed.changed.iter().zip(reals) {
        if let Some(first) = real_before.as_ref().and_then(|r| sent.get(r)) {
            if *first != copy.as_path() {
                let why = format!("It's the same file as {}, given another way, so it's only sent once.", text(first));
                done.problems.push(Problem { path: text(copy), why });
            }
            continue;
        }
        let check = move || still_a_copy(fixed, libraries, prints, copy, library, stop);
        let checked = match check() {
            Ok(checked) => checked,
            Err(why) => {
                done.problems.push(Problem { path: text(copy), why });
                continue;
            }
        };
        // Where it really is, as a plain path (not Windows' long-path form).
        let real = real_path(&text(copy)).unwrap_or_else(|| text(copy));
        // Noted only once it went (or waits for Windows): one whose first path stayed is still tried by the next.
        match sending.send(&text(copy), real, checked.bytes, What::BitwigCopy, &mut done, move || check().map(|_| ())) {
            Sent::Went | Sent::Waits => {
                sent.extend(real_before.into_iter().chain([checked.real]).map(|r| (r, copy.as_path())));
            }
            Sent::Stays => {}
        }
    }
    sending.finish(&mut done);
    done
}

/// The "(fixed)" projects in these project folders: each "<save> (fixed).bwproject" ("(fixed 2)" and on) beside the
/// save it was written from, as Fix names them, by folder in the order given. One whose save isn't beside it isn't
/// listed (the name alone doesn't say Fix wrote it). A folder that can't be listed is left out. Call it off the
/// window's thread.
pub fn fixed_projects(folders: &[PathBuf], stop: &AtomicBool) -> Result<Vec<PathBuf>, Stopped> {
    let mut out = Vec::new();
    for folder in folders {
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        let Ok(entries) = fs::read_dir(folder) else { continue };
        let mut here: Vec<PathBuf> =
            entries.flatten().map(|e| e.path()).filter(|p| written_by_fix(p).is_ok()).collect();
        here.sort();
        out.extend(here);
    }
    Ok(out)
}

/// Whether a file is a "(fixed)" project Fix wrote, as far as its name and place can tell: a plain file (not a link)
/// named as Fix names them, with the save it was written from beside it. Its metadata, or why not in plain words.
fn written_by_fix(path: &Path) -> Result<fs::Metadata, String> {
    let stays = |why: &str| Err(why.to_owned());
    let project = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bwproject"));
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(from) = fixed_from(&stem).filter(|_| project) else {
        return stays("It isn't a \"(fixed)\" Bitwig project, so it stays.");
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return stays("It isn't there any more."),
        Err(_) => return stays("It can't be looked at now, so it stays."),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return stays("It isn't a plain file, so it stays.");
    }
    let save = path.with_file_name(format!("{from}.bwproject"));
    if !fs::metadata(&save).is_ok_and(|m| m.is_file()) {
        return stays("The save it was written from isn't beside it, so it may not be Fix's: it stays.");
    }
    Ok(meta)
}

/// Whether a "(fixed)" project is still as Fix left it, given the file and its metadata: the app's own note of what
/// Fix wrote answers ([`remove_fixed_projects`]). Err says why it stays, in plain words.
pub type AsFixLeft<'a> = &'a dyn Fn(&Path, &fs::Metadata) -> Result<(), String>;

/// Whether a file may go with the "(fixed)" projects: Fix wrote it ([`written_by_fix`]) and it's still as Fix left it
/// (`as_fix_left`). Its size, or why it stays.
fn may_go(path: &Path, as_fix_left: AsFixLeft<'_>) -> Result<u64, String> {
    let meta = written_by_fix(path)?;
    as_fix_left(path, &meta)?;
    Ok(meta.len())
}

/// Whether the file at `path` is a "(fixed)" project nothing has come of yet: one [`remove_fixed_projects`] would send
/// to the Recycle Bin now. The Songs list leaves it out till then, so the song opens the save you know. Reads the disk:
/// call it off the window's thread.
pub fn still_as_fixed(path: &Path, as_fix_left: AsFixLeft<'_>) -> bool {
    may_go(path, as_fix_left).is_ok()
}

/// Sends "(fixed)" projects Fix wrote to the Recycle Bin, so their saves can be fixed again: each one still as Fix left
/// it (`as_fix_left`). One you've saved in Bitwig since is yours (rule 3), so it stays, with why (the whole-app review
/// of 14 Nov, FX-5: Solomon chose this on 15 Nov; before, it went too). Each is checked again just before it goes
/// ([`fixed_projects`]: named as Fix names them, its save beside it, and still as Fix left it); the save, its copies
/// and everything else in the folder stay. Put back brings them back.
pub fn remove_fixed_projects(files: &[PathBuf], as_fix_left: AsFixLeft<'_>, bin: &dyn Bin, stop: &AtomicBool) -> Done {
    let mut done = Done::default();
    let mut sending = Sending::new(bin, stop);
    for file in files {
        if stop.load(Ordering::Relaxed) {
            done.problems.push(Problem { path: text(file), why: STOPPED.to_owned() });
            continue;
        }
        let bytes = match may_go(file, as_fix_left) {
            Ok(bytes) => bytes,
            Err(why) => {
                done.problems.push(Problem { path: text(file), why });
                continue;
            }
        };
        let real = real_path(&text(file)).unwrap_or_else(|| text(file));
        let again = move || may_go(file, as_fix_left).map(|_| ());
        sending.send(&text(file), real, bytes, What::FixedProject, &mut done, again);
    }
    sending.finish(&mut done);
    done
}

/// A copy that may go: where it really is, and its size.
struct Checked {
    real: PathBuf,
    bytes: u64,
}

/// Whether a copy may still go (see [`remove_copies`]). The cheap checks come first, so nothing is read for nothing.
fn still_a_copy(
    fixed: &FixedProject<'_>,
    libraries: &[PathBuf],
    prints: &Prints,
    copy: &Path,
    library: &Path,
    stop: &AtomicBool,
) -> Result<Checked, String> {
    let stays = |why: &str| Err(why.to_owned());
    if stop.load(Ordering::Relaxed) {
        return stays(STOPPED);
    }
    let fixed_name = fixed.file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if !fixed_name.contains("(fixed") || !fixed_name.ends_with(')') {
        return stays("The project given isn't a \"(fixed)\" one, so its copies stay.");
    }
    if !fs::metadata(fixed.file).is_ok_and(|m| m.is_file()) {
        return stays("The fixed project isn't there now, so the copies it was made for stay.");
    }
    // What's checked is what goes: a name that can't be written as text could reach the bin as another name.
    let Some(copy_text) = copy.to_str() else {
        return stays("Its name can't be read as text, so it stays.");
    };
    let meta = match fs::symlink_metadata(copy) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return stays("It isn't there any more."),
        Err(_) => return stays("It can't be looked at now, so it stays."),
    };
    // A multisample in the project's multi-samples folder, or a single sample in its samples folder (15 Nov 2026).
    let in_folder = copy.parent().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned());
    let in_folder = in_folder.as_deref().unwrap_or_default();
    let multisample = is_multisample(copy) && in_folder.eq_ignore_ascii_case(PROJECT_FOLDER);
    let sample = !is_multisample(copy) && in_folder.eq_ignore_ascii_case(SAMPLES_FOLDER);
    if meta.file_type().is_symlink() || !meta.is_file() || !(multisample || sample) {
        return stays("It isn't a multisample or sample file of the project's own, so it stays.");
    }
    // In the fixed project's own folder of that kind, where both really are (letter case as on the drive).
    let own = if multisample { PROJECT_FOLDER } else { SAMPLES_FOLDER };
    let folder = fixed.file.parent().map(|p| p.join(own)).unwrap_or_default();
    let real_folder =
        fs::symlink_metadata(&folder).ok().filter(|m| m.is_dir()).and_then(|_| fs::canonicalize(&folder).ok());
    let real = fs::canonicalize(copy).map_err(|_| "It can't be looked at now, so it stays.".to_owned())?;
    if !real_folder.is_some_and(|f| real.starts_with(f)) {
        return stays("It isn't in the fixed project's own multi-samples or samples folder, so it stays.");
    }
    // As a plain path: Windows' long-path form (`\\?\C:\…`) would read as a server's name.
    let real_text = real_path(copy_text).ok_or_else(|| "It can't be looked at now, so it stays.".to_owned())?;
    if let Some(why) = cant_keep(copy_text, &real_text, stop) {
        return stays(why);
    }
    let Some(real_library) = fs::canonicalize(library).ok().filter(|l| l.is_file()) else {
        return stays("The Library file the fixed project uses isn't there now, so the copy stays.");
    };
    if multisample && !libraries.iter().any(|l| real_library.starts_with(l)) {
        return stays("What the fixed project uses instead isn't in the Library, so the copy stays.");
    }
    // A sample's original may be anywhere (a sample pack), but never one of a Bitwig project's own files or in a
    // folder a move left behind: those can go too.
    let anothers = |p: &Path| in_bitwig_project(p) || in_old_copy(p);
    if in_a_project(&real_library) || (sample && (anothers(library) || anothers(&real_library))) {
        return stays("What the fixed project uses instead is a project's copy too, so this one stays.");
    }
    if in_passing_place(library) || in_passing_place(&real_library) {
        return stays(
            "What the fixed project uses instead is in a Temp folder, the Recycle Bin, or on a network or removable \
             drive, where it may not stay, so this copy stays.",
        );
    }
    let library_meta =
        fs::metadata(&real_library).map_err(|_| "The Library file can't be looked at now.".to_owned())?;
    if same_file(&meta, &library_meta) {
        return stays("It's the Library file itself (a hard link to it), so removing it frees nothing. It stays.");
    }
    if library_meta.len() != meta.len() {
        return stays("It isn't the same as the Library file now, so it stays.");
    }
    if let Some(why) = (fixed.still_named)(copy, library) {
        return Err(why);
    }
    let (copy_print, library_print) = (file_hash(copy, stop), prints.whole(&real_library, stop));
    if stop.load(Ordering::Relaxed) {
        return stays(STOPPED);
    }
    match (copy_print, library_print) {
        (Some(a), Some(b)) if a == b => Ok(Checked { real, bytes: meta.len() }),
        (Some(_), Some(_)) => stays("It isn't the same as the Library file now, so it stays."),
        _ => stays("It or the Library file couldn't be read whole to compare them, so it stays."),
    }
}

/// Whether two looks are at one file on disk (hard links to it). Only a Mac or Linux can tell here: on Windows a hard
/// link counts as a copy (it goes to the bin, and the Library file stays).
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    file_id(a).is_some_and(|id| file_id(b) == Some(id))
}

/// A Bitwig multisample file.
fn is_multisample(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("multisample"))
}

/// Whether a path is in a project's or template's own `multi-samples` folder.
fn in_a_project(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(PROJECT_FOLDER))
}

/// The names a copy may have had in the Library: its own (without the extension) first, then with Bitwig's "-2", "-3"
/// endings (added when a name is taken) taken off one at a time. An ending is 2 to 99, without a leading 0: "Kick-1",
/// "Snare-01" and "Kick-808" end in the name's own number.
fn names(path: &Path) -> Vec<String> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut names = vec![stem.clone()];
    let mut name = stem.as_str();
    while let Some((before, number)) = name.rsplit_once('-') {
        let ending = number.parse::<u8>().is_ok_and(|n| (2..=99).contains(&n)) && !number.starts_with(['0', '+']);
        if !ending || before.is_empty() {
            break;
        }
        name = before;
        names.push(name.to_owned());
    }
    names
}

/// A file's name with all of Bitwig's "-2" endings taken off: "Kicks 1 Select-3-2-2-3-2-2-2-2-2" is "Kicks 1 Select".
pub fn first_name(path: &Path) -> String {
    names(path).pop().unwrap_or_default()
}

/// Of the Library files that are the same as a copy, the one it was most likely copied from: the one with its own
/// name, or that name with the fewest endings taken off, or else the shortest name.
fn best<'a>(copy: &Path, same: &[&'a PathBuf]) -> Option<&'a PathBuf> {
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    for name in names(copy) {
        let name = name.to_lowercase();
        if let Some(found) = same.iter().find(|p| stem(p) == name) {
            return Some(found);
        }
    }
    // By name length alone: of equal ones, the first, from the earliest Library folder (FS-19).
    let name_length = |p: &&&PathBuf| p.file_name().map_or(0, |n| n.to_string_lossy().chars().count());
    same.iter().min_by_key(name_length).copied()
}

#[cfg(test)]
mod tests {
    use super::{first_name, fixed_from, in_passing_place};

    #[test]
    fn an_original_in_temp_or_the_recycle_bin_is_in_passing() {
        // The whole-app review of 19 Dec, SF-1: Free binned a copy whose original was in Temp.
        assert!(in_passing_place(&std::env::temp_dir().join("Temp1_pack.zip").join("Kick.wav")));
        assert!(in_passing_place(std::path::Path::new("/mnt/d/$Recycle.Bin/S-1-5/Kick.wav")));
        assert!(!in_passing_place(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Kick.wav").as_path()));
    }
    use std::path::Path;

    #[test]
    fn a_fixed_projects_name_says_which_save_it_was_written_from() {
        assert_eq!(fixed_from("Song v2 (fixed)"), Some("Song v2"));
        assert_eq!(fixed_from("Song v2 (Fixed 12)"), Some("Song v2"));
        assert_eq!(fixed_from("Café (fixed)"), Some("Café"));
        // Only the names the converter writes.
        assert_eq!(fixed_from("Song v2 (fixed)(fixed)"), None);
        assert_eq!(fixed_from("Song v2 (fixed 2b)"), None);
        assert_eq!(fixed_from("Song v2 (fixed )"), None);
        assert_eq!(fixed_from("Song v2(fixed)"), None);
        assert_eq!(fixed_from("Song v2"), None);
    }

    #[test]
    fn bitwigs_endings_come_off_the_name() {
        let name = |p: &str| first_name(Path::new(p));
        assert_eq!(name("Kicks 1 Select-3-2-2-3-2-2-2-2-2.multisample"), "Kicks 1 Select");
        assert_eq!(name("OHH 1 Select-2-2-2-3-2-2-2.multisample"), "OHH 1 Select");
        assert_eq!(name("Kicks 1 Select.multisample"), "Kicks 1 Select");
        // A name's own dash stays.
        assert_eq!(name("High - BuzzSweep Loop.multisample"), "High - BuzzSweep Loop");
        assert_eq!(name("Stylus Drums - Snare 2.multisample"), "Stylus Drums - Snare 2");
        assert_eq!(name("Kick-808.multisample"), "Kick-808");
        assert_eq!(name("-2.multisample"), "-2");
        // Bitwig's endings start at 2 and have no leading 0.
        assert_eq!(name("Snare-01.multisample"), "Snare-01");
        assert_eq!(name("Kick-1-2.multisample"), "Kick-1");
        assert_eq!(name("Pad-10-2.multisample"), "Pad");
    }
}
