//! Finding the sounds in your sample folders and working out what a scan has to do: which files are new or changed
//! and need listening to, which were renamed or moved (they keep everything you gave them), and which are really gone.
//! A port of the C# `SoundOrganiser.Scan` and `Moves`, without the listening itself (that comes with the analyser).
//!
//! Nothing here writes: the plan says what to do, and whatever writes the library carries it out.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use mo_formats::case;
use mo_formats::paths::{file_name, has_extension};
use mo_library::scan::{Found, FoundFile, Inside, find_files, is_inside};
use rayon::prelude::*;

use crate::types::{key_from_name, loop_from_path, says_otherwise, tempo_from_name};
use crate::{HeardSound, KnownSound};

/// The sound files the app reads, on every system.
///
/// The C# app reads WAV and AIFF itself and MP3, FLAC, M4A, OGG, WMA and AAC through Windows only. The Rust app decodes
/// all but WMA itself on every system, so a Mac or Linux lists them too. WMA is decoded by Windows (as in the C# app),
/// so it's listed there only; elsewhere it's left out, and like any file the app can't read, it isn't forgotten
/// either: its sound keeps what you gave it.
pub const AUDIO_EXTENSIONS: [&str; 9] = ["wav", "aif", "aiff", "aifc", "mp3", "flac", "m4a", "ogg", "aac"];

/// Whether the app reads this kind of sound file on this computer (by its extension, ignoring case).
pub fn can_read(path: &str) -> bool {
    let name = file_name(path);
    has_extension(name, &AUDIO_EXTENSIONS) || (cfg!(windows) && has_extension(name, &mo_audio::WMA_EXTENSIONS))
}

/// A Mac's "._" shadow file, which holds no sound.
pub fn is_mac_shadow(path: &str) -> bool {
    file_name(path).starts_with("._")
}

/// A hidden folder (".git"), or the "__MACOSX" folder a zip made on a Mac keeps its shadows in.
pub fn is_hidden_folder(name: &str) -> bool {
    name.starts_with('.') || case::eq_ignore_case(name, "__MACOSX")
}

/// A file a scan lists: one the app reads, not a shadow, and not in a temp folder ([`in_temp_folder`]).
pub fn is_sound_file(path: &str) -> bool {
    can_read(path) && !is_mac_shadow(path) && !in_temp_folder(path)
}

/// Whether `path` (a file or a folder) is in a temp folder, or is one: any user's `AppData\Local\Temp`, or the one this
/// computer gives programs (`TEMP`) when that's a folder called Temp or Tmp ([`temp_named`]). Programs leave their
/// short-lived files there, never a sample of his: FL Studio's renders (`Temp\Image-Line\{…}_U.wav`), blank and soon
/// gone, were listed as closed hats (Solomon, 12 Nov 2026: "shouldnt be looking in temp and they are blank"). So a
/// scan lists none, and a list leaves out the ones an older scan took in. A folder of his own that's only called Temp
/// (`J:\Samples\Temp`) is his. Letter case and the way the slashes lean don't matter.
pub fn in_temp_folder(path: &str) -> bool {
    in_app_data_temp(path) || given_temp().is_some_and(|temp| is_in(path, temp))
}

/// Whether `path` has `AppData\Local\Temp` in it: a Windows user's temp folder, whoever's it is.
fn in_app_data_temp(path: &str) -> bool {
    let (mut before, mut last) = ("", "");
    for name in names(path) {
        if name.eq_ignore_ascii_case("temp")
            && last.eq_ignore_ascii_case("local")
            && before.eq_ignore_ascii_case("appdata")
        {
            return true;
        }
        (before, last) = (last, name);
    }
    false
}

/// The temp folder this computer gives programs, worked out once, when it's one called Temp or Tmp ([`temp_named`]).
/// `None` for the usual one, in `AppData\Local\Temp`, which [`in_app_data_temp`] already finds.
fn given_temp() -> Option<&'static str> {
    static TEMP: OnceLock<Option<String>> = OnceLock::new();
    TEMP.get_or_init(|| temp_named(std::env::temp_dir().to_str()?).filter(|t| !in_app_data_temp(t))).as_deref()
}

/// `folder`, when it's a folder called Temp or Tmp: never the top of a drive, nor a folder of his own that `TEMP` was
/// pointed at (`D:\Samples`), whose sounds would all be left out.
fn temp_named(folder: &str) -> Option<String> {
    let last = names(folder).last()?;
    (last.eq_ignore_ascii_case("temp") || last.eq_ignore_ascii_case("tmp")).then(|| folder.to_owned())
}

/// Whether `path` is `folder` or inside it, name by name: letter case aside, whichever way the slashes lean between
/// names. Both start with the same slash, or neither starts with one (a network share's `\\server` is never `/tmp`).
fn is_in(path: &str, folder: &str) -> bool {
    let root = |p: &str| p.chars().next().filter(|c| matches!(c, '\\' | '/'));
    let mut inside = names(path);
    root(path) == root(folder) && names(folder).all(|f| inside.next().is_some_and(|p| case::eq_ignore_case(p, f)))
}

/// The names in a path, whichever way its slashes lean.
fn names(path: &str) -> impl Iterator<Item = &str> {
    path.split(['\\', '/']).filter(|n| !n.is_empty())
}

/// Every sound file in `folders`, with the size and modified time the folder listing gave, walked on every core of the
/// current rayon pool (the caller runs it on the low-priority pool). Folders that couldn't be read this time are listed
/// in `unreadable`, so their sounds aren't taken for gone. The files in a temp folder aren't sounds ([`is_sound_file`]),
/// so one an older scan took in is taken for gone, and forgotten. Nor is an empty file (0 bytes, with no sound in it):
/// the Sounds list never shows one (Solomon, 24 Nov 2026: "don't show anything empty"). The empty ones come back apart,
/// for [`plan`]: one the library never had a sound of (a copy that never finished) isn't taken in, and once it fills
/// the next scan finds it as a new sound; one that had a sound keeps its row while it's empty.
pub fn find_sounds(folders: &[String]) -> (Found, Vec<FoundFile>) {
    let mut found = find_files(folders, &is_sound_file, &|name, _parent| is_hidden_folder(name));
    let (files, empty) = std::mem::take(&mut found.files).into_iter().partition(|f| f.size > 0);
    found.files = files;
    (found, empty)
}

/// What a scan has to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanPlan {
    /// New and changed files to listen to, in path order (renamed files whose new name says the same are left out).
    pub listen: Vec<FoundFile>,
    /// Files renamed or moved: (old path, new path). Each keeps its row, so its tags, stars, type, plays and galaxy
    /// place stay with it.
    pub moves: Vec<(String, String)>,
    /// Paths of sounds really gone, to forget.
    pub forget: Vec<String>,
}

/// Works out what a scan of `folders` has to do, from what [`find_sounds`] found (the sound files, and the `empty`
/// ones apart) and what the library knows.
///
/// As the C# app: a folder on an unplugged drive, or one that couldn't be read this time, keeps its sounds; so does a
/// file still there that the app can't read. Only files really gone are forgotten.
///
/// Unlike the C# app, a sound outside every listed folder is never forgotten (the C# app forgot it): a folder taken
/// off the list for a while, or a list that failed to load, mustn't wipe the tags, stars and plays you gave its sounds.
/// The page shows only sounds under the listed folders.
///
/// Nor is a sound whose file is empty (0 bytes) just now, when it had a sound before: it's being written again (a
/// render over the same file, a copy) or stopped part way. It's listened to, so its row says the file is empty and no
/// list shows it ([`crate::Sound::is_empty_file`]), keeping its heart, tags, type and plays; once the file fills it's
/// a changed file, listened to again (the whole-app review of 26 Nov, ST-3: it was forgotten). One the library knew
/// only as empty (a copy that never finished, taken in by an older scan) is forgotten.
pub fn plan(found: &Found, empty: &[FoundFile], known: &[KnownSound], folders: &[String]) -> ScanPlan {
    // Each path's key is worked out once: with hundreds of thousands of sounds, every extra pass is that many strings.
    let known_keys: Vec<String> = known.iter().map(|k| case::key(&k.path)).collect();
    let known_by_key: HashMap<&str, &KnownSound> = known_keys.iter().map(String::as_str).zip(known).collect();
    let mut present: HashSet<String> = HashSet::with_capacity(found.files.len());
    let mut listen: Vec<FoundFile> = Vec::new();
    // Files the library has never seen, as (path, size, mtime): some may be gone sounds renamed or moved.
    let mut added: Vec<(&str, i64, i64)> = Vec::new();
    for f in &found.files {
        let key = case::key(&f.path);
        // The folder listing already gave each file's size and time, so unchanged sounds cost no trips to the disk.
        match known_by_key.get(key.as_str()) {
            None => {
                added.push((f.path.as_str(), f.size, f.mtime));
                listen.push(f.clone());
            }
            Some(k) if k.mtime != f.mtime || k.size != f.size => listen.push(f.clone()),
            Some(_) => {}
        }
        present.insert(key);
    }

    let away = away(found, folders);
    let kept = |p: &str| {
        !folders.iter().any(|f| is_inside(p, f))
            || away.iter().any(|a| is_inside(p, a))
            || (!can_read(p) && folders.iter().any(|f| is_inside(p, f)) && Path::new(p).is_file())
    };

    let empty_now: HashMap<String, &FoundFile> = empty.iter().map(|f| (case::key(&f.path), f)).collect();
    let mut emptied: Vec<FoundFile> = Vec::new();
    let mut gone: Vec<&KnownSound> = Vec::new();
    for (k, key) in known.iter().zip(&known_keys) {
        if present.contains(key) || kept(&k.path) {
            continue;
        }
        match empty_now.get(key.as_str()) {
            // Still empty, and its row says so already.
            Some(_) if k.empty => {}
            // Empty now, though it had a sound: its row is kept, and says so once it's listened to.
            Some(f) if k.size > 0 => emptied.push((*f).clone()),
            _ => gone.push(k),
        }
    }
    let moves = moves(gone.iter().map(|k| (k.path.as_str(), k.size, k.mtime)), added);

    // A moved file whose new name says what its old one did isn't listened to again.
    let arrived: HashSet<String> = moves.iter().filter(|(f, t)| same_hints(f, t)).map(|(_, t)| case::key(t)).collect();
    listen.retain(|f| !arrived.contains(&case::key(&f.path)));
    if !emptied.is_empty() {
        listen.extend(emptied);
        listen.sort_by(|a, b| a.path.cmp(&b.path));
    }
    let moved_from: HashSet<String> = moves.iter().map(|(f, _)| case::key(f)).collect();
    let forget = gone.iter().filter(|k| !moved_from.contains(&case::key(&k.path))).map(|k| k.path.clone()).collect();
    ScanPlan { listen, moves, forget }
}

/// The folders of `folders` that aren't there (an unplugged drive), and those that couldn't be read this time: the
/// sounds in them aren't gone.
pub fn away<'a>(found: &'a Found, folders: &'a [String]) -> Vec<&'a String> {
    folders.iter().filter(|f| !Path::new(f.as_str()).is_dir()).chain(found.unreadable.iter()).collect()
}

/// So many sounds gone are forgotten however few there were: a pack deleted, a folder cleared out.
pub const FEW_GONE: usize = 100;

/// The most of a sample folder, and of the whole library, that's forgotten at once, past [`FEW_GONE`] sounds: when
/// more looks gone, something is more likely wrong with the folder than so much deleted.
pub const MOST_GONE: f64 = 0.5;

/// The most of a drive's sounds another drive may be without and still be taken for its copy (a bigger disk it was
/// copied to, less what was left out).
pub const COPY_LACKS: f64 = 0.1;

/// How long sounds stay gone from their drive before they're forgotten, when they aren't at once (seconds, a week):
/// time to add the folder they were moved to, where a scan finds them with all they had.
pub const GONE_FOR: i64 = 7 * 24 * 60 * 60;

/// A drive a sample folder has been on, as the library notes it ([`crate::compact::grow::note_folders`]). The sounds
/// first found there are told by their numbers: from [`OnDrive::from`] up to the next drive's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnDrive {
    /// The name the computer keeps for the drive, whatever its letter; `None` where it says none (a network drive, a
    /// Mac, Linux), and for sounds found before the app noted any.
    pub drive: Option<String>,
    /// The first number a sound found there can have.
    pub from: i64,
    /// Since when some of those sounds have been gone, though it isn't another drive that's there (seconds from
    /// 1970), while they're left ([`LeftFor`]).
    pub gone_since: Option<i64>,
    /// How many of them were, at the last scan that looked: when more are, the week starts again.
    pub gone: usize,
    /// The reader ([`READS`]) all of those sounds have been listened to with, or a newer one; 0 when never noted.
    pub reads: i64,
    /// Since then, the last one listened to again (in path order), when that was stopped part way.
    pub heard_to: Option<String>,
}

impl OnDrive {
    /// Whether this is the drive in the folder's place now (`drive`). Where the computer can't tell drives apart, one
    /// with sounds gone may not be.
    fn is_there(&self, drive: &Option<String>) -> bool {
        self.drive == *drive && (drive.is_some() || self.gone_since.is_none())
    }
}

/// A sample folder that's there now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderNow<'a> {
    pub folder: &'a str,
    /// The drive it's on now, as [`OnDrive::drive`].
    pub drive: Option<String>,
    /// The drives noted for it, in the order of their numbers; none when nothing was noted yet.
    pub noted: Vec<OnDrive>,
}

/// Why the sounds that look gone from a sample folder were left ([`sift_gone`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftFor {
    /// Another drive has their drive's place (a second USB drive given the letter of the first).
    OtherDrive,
    /// Their drive is there without them: they're forgotten once they've been gone for [`GONE_FOR`].
    AWeek,
    /// They're most of what the folder had, and the computer can't say whether it's the same drive.
    Unsure,
}

/// The sounds that look gone from one sample folder but were left ([`sift_gone`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftIn {
    pub folder: String,
    pub sounds: usize,
    pub why: LeftFor,
    /// Whether that's new since the last scan, or more are gone than were then, so worth telling: not at every start
    /// for as long as it lasts, nor each time two drives he uses in turn change places.
    pub news: bool,
}

/// What [`sift_gone`] makes of the sounds that look gone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sifted {
    /// The ones to forget.
    pub forget: Vec<String>,
    /// How many of those were left for a week already ([`LeftFor::AWeek`]).
    pub long_gone: usize,
    /// The sounds that were left, folder by folder.
    pub left: Vec<LeftIn>,
    /// The drives to note for each folder, before the scan keeps any sound it finds there. The last is the one there
    /// now.
    pub notes: Vec<(String, Vec<OnDrive>)>,
}

/// What a sample folder had from one drive: how many sounds, and which of them look gone.
#[derive(Clone, Default)]
struct Had<'k> {
    sounds: usize,
    gone: Vec<&'k str>,
}

/// Which of the sounds that look gone (`gone`, [`ScanPlan::forget`]) are really to be forgotten, with all he gave them,
/// asked of each sample folder that's there (`folders`), at `now` (seconds from 1970):
///
/// 1. While another drive has the place of the one a sound was found on, the sound is left, as for an unplugged drive;
///    but one with nine in ten of that drive's sounds ([`COPY_LACKS`]) is a copy of it, and their drive from now on.
/// 2. A sound gone from its own drive is forgotten once a week ([`GONE_FOR`]) has passed with no more of them going, or
///    at once when no other drive was ever in that place, none are waiting already, and it's one of a few (up to
///    [`FEW_GONE`], or half the folder).
/// 3. A drive the computer can't name is taken for the sounds' own while half of them are there or only [`FEW_GONE`] are
///    gone, and otherwise they're left for as long as that lasts.
///
/// Another drive with the same letter, or the empty folder a drive is mounted in, has none of the folder's sounds, and
/// they were all forgotten (ZH-0, the review of 22 Dec 2026).
pub fn sift_gone(gone: Vec<String>, known: &[KnownSound], folders: &[FolderNow<'_>], now: i64) -> Sifted {
    let mut out = Sifted::default();
    let paths: HashSet<&str> = gone.iter().map(String::as_str).collect();
    let newest = known.iter().map(|k| k.id).max().unwrap_or(0);
    let mut leave: HashSet<&str> = HashSet::new();
    let mut waited: HashSet<&str> = HashSet::new();
    for f in folders {
        let mut drives = if f.noted.is_empty() { vec![OnDrive::default()] } else { f.noted.clone() };
        // One that brought no sound isn't needed any more.
        while drives.len() > 1 && drives.last().is_some_and(|d| d.from > newest && d.drive != f.drive) {
            drives.pop();
        }
        let new_drive = drives.iter().all(|d| d.drive != f.drive);
        // A sound moved onto the second of two drives keeps its number, so it counts as the first one's.
        let shared = drives.iter().any(|d| d.drive.is_some() && d.drive != f.drive);
        let had = had_from(&drives, f.folder, known, &paths);
        let gone_here: usize = had.iter().map(|h| h.gone.len()).sum();
        let theirs: Vec<bool> = drives.iter().zip(&had).map(|(d, h)| is_theirs(d, h, f, gone_here)).collect();
        let of_theirs = || had.iter().zip(&theirs).filter(|(_, theirs)| **theirs).map(|(h, _)| h);
        let few = is_few(of_theirs().map(|h| h.gone.len()).sum(), of_theirs().map(|h| h.sounds).sum());
        for ((d, h), theirs) in drives.iter_mut().zip(&had).zip(&theirs) {
            // The week starts again when more go, when the computer couldn't say till now whether it's their drive (the
            // rest may still be on their way back), and when the clock was set back.
            let more = h.gone.len() > d.gone;
            let unsure_before = *theirs && d.drive.is_none() && !is_few(d.gone, h.sounds);
            let since = d.gone_since.filter(|since| *since <= now && !more && !unsure_before);
            let why = match (theirs, &d.drive) {
                (false, Some(_)) => {
                    leave.extend(&h.gone);
                    let (folder, sounds) = (f.folder.to_owned(), h.gone.len());
                    out.left.push(LeftIn { folder, sounds, why: LeftFor::OtherDrive, news: new_drive });
                    // The week goes on meanwhile, unless this drive has some of them: they weren't gone, then.
                    if h.gone.len() < h.sounds {
                        (d.gone_since, d.gone) = (None, 0);
                    }
                    continue;
                }
                (false, None) => LeftFor::Unsure,
                (true, _) => {
                    let waits = !few || shared || d.gone_since.is_some();
                    d.drive = f.drive.clone();
                    if h.gone.is_empty() || !waits || since.is_some_and(|since| now - since >= GONE_FOR) {
                        waited.extend(h.gone.iter().filter(|_| waits));
                        (d.gone_since, d.gone) = (None, 0);
                        continue;
                    }
                    LeftFor::AWeek
                }
            };
            leave.extend(&h.gone);
            let news = since.is_none();
            out.left.push(LeftIn { folder: f.folder.to_owned(), sounds: h.gone.len(), why, news });
            (d.gone_since, d.gone) = (since.or(Some(now)), h.gone.len());
        }
        found_from_now_on(&mut drives, f, newest);
        out.notes.push((f.folder.to_owned(), drives));
    }
    out.forget = gone.iter().filter(|p| !leave.contains(p.as_str())).cloned().collect();
    out.long_gone = out.forget.iter().filter(|p| waited.contains(p.as_str())).count();
    out
}

/// What `folder` had from each of its `drives`, of the sounds the library knows; nothing when none look gone (`gone`).
fn had_from<'k>(drives: &[OnDrive], folder: &str, known: &'k [KnownSound], gone: &HashSet<&str>) -> Vec<Had<'k>> {
    let mut had = vec![Had::default(); drives.len()];
    if gone.is_empty() {
        return had;
    }
    let inside = Inside::new(&[folder]);
    let there: Vec<&KnownSound> = known.par_iter().filter(|k| inside.holds(&k.path)).collect();
    for k in there {
        if let Some(h) = had.get_mut(drive_of(drives, k.id)) {
            h.sounds += 1;
            if gone.contains(k.path.as_str()) {
                h.gone.push(&k.path);
            }
        }
    }
    had
}

/// Which of a folder's `drives` the sound numbered `id` was found on, by its place among them.
fn drive_of(drives: &[OnDrive], id: i64) -> usize {
    drives.iter().rposition(|d| d.from <= id).unwrap_or(0)
}

/// Whether so many sounds gone (`gone`), of `sounds`, are few enough to have been deleted.
fn is_few(gone: usize, sounds: usize) -> bool {
    gone <= FEW_GONE || gone as f64 <= sounds as f64 * MOST_GONE
}

/// Whether the drive that's in the folder's place now is `d`, or a copy of it, going by what it had (`had`).
/// `gone_here` is how many sounds look gone from the whole folder.
fn is_theirs(d: &OnDrive, had: &Had<'_>, f: &FolderNow<'_>, gone_here: usize) -> bool {
    let lacks = |most: f64| had.gone.len() as f64 <= had.sounds as f64 * most;
    match &d.drive {
        Some(was) => f.drive.as_ref() == Some(was) || lacks(COPY_LACKS),
        // The computer said no name for it, and says one now: that isn't it, unless nothing was noted yet.
        None if f.drive.is_some() && !f.noted.is_empty() => lacks(MOST_GONE),
        None => lacks(MOST_GONE) || gone_here <= FEW_GONE,
    }
}

/// Makes the last of a folder's `drives` the one the sounds a scan finds there from now on belong to: the drive there
/// now, from the number after `newest`, the highest the library has.
fn found_from_now_on(drives: &mut Vec<OnDrive>, f: &FolderNow<'_>, newest: i64) {
    // What a copy brings of its own is told apart: the drive it was copied from hasn't got it, should that be back.
    let was = f.noted.get(drives.len() - 1).and_then(|d| d.drive.as_ref());
    let copied = was.is_some() && was != f.drive.as_ref();
    if copied || !drives.last().is_some_and(|d| d.is_there(&f.drive)) {
        // They're listened to with the reader there is now.
        drives.push(OnDrive { drive: f.drive.clone(), from: newest + 1, reads: READS, ..OnDrive::default() });
    }
}

/// Which files the reader can read, as a number ([`mo_audio::READS`]).
pub const READS: i64 = mo_audio::READS;

/// Sounds of one sample folder to listen to again, once, as the app hears them better now ([`heard_better`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HearAgain {
    pub folder: String,
    /// Which of its drives they're on ([`OnDrive::from`]).
    pub from: i64,
    /// Their files, in path order.
    pub files: Vec<FoundFile>,
}

/// Whether some of the drives in `notes` ([`Sifted::notes`]) that are there now hold sounds not yet listened to with the
/// app's reader ([`OnDrive::reads`]), so [`heard_better`] has something to look for.
pub fn may_hear_better(notes: &[(String, Vec<OnDrive>)]) -> bool {
    notes.iter().any(|(_, drives)| {
        let now = drives.last().and_then(|d| d.drive.clone());
        drives.iter().any(|d| d.reads < READS && d.is_there(&now))
    })
}

/// The files found that the library has listened to, but would hear better now: those whose names and folders say
/// something else than what it has of them ([`says_otherwise`]), and those of the kinds the reader reads differently
/// now ([`mo_audio::read_anew_since`]). Asked of each drive in `notes` that's there now and not done, after where it
/// stopped ([`OnDrive::heard_to`]); one with none is noted as done there. And those that couldn't be reached the last
/// time (`unreached`, in lower case). Not the ones already in `listen`. Paths are matched as [`again`] matches them.
pub fn heard_better(
    found: &Found,
    heard: &[HeardSound],
    listen: &[FoundFile],
    unreached: &HashMap<String, u32>,
    notes: &mut [(String, Vec<OnDrive>)],
) -> Vec<HearAgain> {
    let folders: Vec<Inside> = notes.iter().map(|(folder, _)| Inside::new(&[folder])).collect();
    // Each wanted one's path, and the first folder it's in, with which of its drives.
    let wants = |h: &HeardSound| {
        let key = h.path.to_ascii_lowercase();
        let missed = unreached.contains_key(&key);
        let mut first = None;
        for (folder, (inside, (_, drives))) in folders.iter().zip(notes.iter()).enumerate() {
            let at = drive_of(drives, h.id);
            let Some((d, now)) = drives.get(at).zip(drives.last()) else { continue };
            if !d.is_there(&now.drive) || !inside.holds(&h.path) {
                continue;
            }
            // Listened to already, with another folder it's in (one on the list by itself since).
            if d.reads >= READS && !missed {
                return None;
            }
            first = first.or(Some((folder, at, d.reads)));
        }
        let (folder, at, reads) = first?;
        let better = || {
            has_extension(file_name(&h.path), mo_audio::read_anew_since(reads))
                || says_otherwise(&h.path, h.is_loop, h.key)
        };
        (missed || better()).then_some((key, (folder, at, missed)))
    };
    let wanted: HashMap<String, (usize, usize, bool)> = heard.par_iter().filter_map(wants).collect();
    let mut files: HashMap<(usize, usize), Vec<FoundFile>> = HashMap::new();
    if !wanted.is_empty() {
        let listening: HashSet<String> = listen.iter().map(|f| f.path.to_ascii_lowercase()).collect();
        for f in &found.files {
            let key = f.path.to_ascii_lowercase();
            let Some(&(folder, at, missed)) = wanted.get(&key) else { continue };
            let to = notes.get(folder).and_then(|(_, drives)| drives.get(at)?.heard_to.as_ref());
            if (missed || to.is_none_or(|to| f.path > *to)) && !listening.contains(&key) {
                files.entry((folder, at)).or_default().push(f.clone());
            }
        }
    }
    let mut again = Vec::new();
    for (i, (folder, drives)) in notes.iter_mut().enumerate() {
        let now = drives.last().and_then(|d| d.drive.clone());
        for (at, d) in drives.iter_mut().enumerate() {
            if let Some(mut files) = files.remove(&(i, at)) {
                files.sort_by(|a, b| a.path.cmp(&b.path));
                again.push(HearAgain { folder: folder.clone(), from: d.from, files });
            } else if d.is_there(&now) {
                (d.reads, d.heard_to) = (READS, None);
            }
        }
    }
    again
}

/// What [`again`] added to a scan's plan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Again {
    /// The paths added, in lower case as SQLite compares the library's paths (ASCII letters only).
    pub added: HashSet<String>,
    /// How many unread sounds couldn't be tried this time: their folder is on an unplugged drive, or couldn't be
    /// read. Until they're tried, the library isn't noted as tried with this reader.
    pub waiting: usize,
}

/// Adds to `listen` the files still there that the library couldn't listen to before (`unread`, by path), for when
/// the reader has learnt to read more ([`READS`]). A file already in `listen` (it changed) isn't counted as added.
/// `listen` stays in path order.
///
/// Paths are matched as the library matches them when the sound is kept (SQLite's NOCASE: ASCII letters only), so a
/// file is never tried under a name the library would take for a new sound.
pub fn again(listen: &mut Vec<FoundFile>, found: &Found, unread: &[String], folders: &[String]) -> Again {
    if unread.is_empty() {
        return Again::default();
    }
    let unread_keys: HashSet<String> = unread.iter().map(|p| p.to_ascii_lowercase()).collect();
    let listening: HashSet<String> = listen.iter().map(|f| f.path.to_ascii_lowercase()).collect();
    let mut added = HashSet::new();
    let mut there: HashSet<String> = HashSet::new();
    for f in &found.files {
        let key = f.path.to_ascii_lowercase();
        if !unread_keys.contains(&key) {
            continue;
        }
        if !listening.contains(&key) {
            listen.push(f.clone());
            added.insert(key.clone());
        }
        there.insert(key);
    }
    if !added.is_empty() {
        listen.sort_by(|a, b| a.path.cmp(&b.path));
    }
    let away = away(found, folders);
    let waiting = if away.is_empty() {
        0
    } else {
        unread
            .iter()
            .filter(|p| !there.contains(&p.to_ascii_lowercase()) && away.iter().any(|a| is_inside(p, a)))
            .count()
    };
    Again { added, waiting }
}

/// Whether a renamed or moved file's new path says what its old one did about what listening takes from names: loop
/// or one-shot, tempo and key. When it doesn't ("Pad.wav" renamed "Pad 90bpm Cm.wav", or moved from "One Shots" into
/// "Loops"), the sound is listened to again, keeping everything you gave it.
pub fn same_hints(from: &str, to: &str) -> bool {
    loop_from_path(from) == loop_from_path(to)
        && tempo_from_name(from) == tempo_from_name(to)
        && key_from_name(from) == key_from_name(to)
}

/// Most same-name pairs weighed among files of one size and time; past it they're left unpaired.
const MOST_PAIRS: usize = 200_000;

/// Pairs files gone from the library with new ones that are the same files renamed or moved: a rename or move keeps a
/// file's size and modified time. Among files that share those (a pack's loops often do), each pairs with the one whose
/// path ends the same way (file name, then its folders), when that's the only best match; a single file left on each
/// side is a rename. Anything less sure isn't paired, and is forgotten and listened to as before.
///
/// Items are (path, size, mtime). The result keeps the C# app's order: groups in the order they first appear among
/// `gone`, best matches first.
pub fn moves<'a>(
    gone: impl IntoIterator<Item = (&'a str, i64, i64)>,
    added: impl IntoIterator<Item = (&'a str, i64, i64)>,
) -> Vec<(String, String)> {
    let mut arrived: HashMap<(i64, i64), Vec<&str>> = HashMap::new();
    for (p, size, mtime) in added {
        arrived.entry((size, mtime)).or_default().push(p);
    }
    let mut order: Vec<(i64, i64)> = Vec::new();
    let mut groups: HashMap<(i64, i64), Vec<&str>> = HashMap::new();
    for (p, size, mtime) in gone {
        let olds = groups.entry((size, mtime)).or_default();
        if olds.is_empty() {
            order.push((size, mtime));
        }
        olds.push(p);
    }

    let mut out = Vec::new();
    for key in order {
        let (Some(olds), Some(news)) = (groups.get(&key), arrived.get(&key)) else { continue };
        let mut by_name: HashMap<String, Vec<&str>> = HashMap::new();
        for n in news {
            by_name.entry(case::key(file_name(n))).or_default().push(n);
        }
        let same_name = |o: &str| by_name.get(&case::key(file_name(o))).map_or(&[][..], Vec::as_slice);
        if olds.iter().map(|o| same_name(o).len()).sum::<usize>() > MOST_PAIRS {
            continue; // thousands of copies: too many to tell apart
        }
        // Every same-name pair with how many names its paths end with alike, best first (a stable sort keeps the
        // order pairs were found in within each level, as C#'s GroupBy does).
        let mut alike: Vec<(&str, &str, usize)> =
            olds.iter().flat_map(|o| same_name(o).iter().map(move |n| (*o, *n, same_ending(o, n)))).collect();
        alike.sort_by_key(|a| std::cmp::Reverse(a.2));

        let mut used: HashSet<String> = HashSet::new();
        let mut unsure: HashSet<String> = HashSet::new();
        for level in alike.chunk_by(|a, b| a.2 == b.2) {
            let free = |p: &str| {
                let k = case::key(p);
                !used.contains(&k) && !unsure.contains(&k)
            };
            let open: Vec<&(&str, &str, usize)> = level.iter().filter(|a| free(a.0) && free(a.1)).collect();
            let mut froms: HashMap<String, usize> = HashMap::new();
            let mut tos: HashMap<String, usize> = HashMap::new();
            for a in &open {
                *froms.entry(case::key(a.0)).or_default() += 1;
                *tos.entry(case::key(a.1)).or_default() += 1;
            }
            for a in open {
                let (f, t) = (case::key(a.0), case::key(a.1));
                if froms.get(&f) == Some(&1) && tos.get(&t) == Some(&1) {
                    out.push((a.0.to_owned(), a.1.to_owned()));
                    used.insert(f);
                    used.insert(t);
                } else {
                    // Two equally good matches: neither is sure, now or with a worse match further down.
                    unsure.insert(f);
                    unsure.insert(t);
                }
            }
        }
        let left = |list: &[&'a str]| -> Vec<&'a str> {
            list.iter().copied().filter(|p| !used.contains(&case::key(p))).collect()
        };
        if let ([o], [n]) = (left(olds).as_slice(), left(news).as_slice())
            && !unsure.contains(&case::key(o))
            && !unsure.contains(&case::key(n))
        {
            out.push(((*o).to_owned(), (*n).to_owned()));
        }
    }
    out
}

/// How many names at the end of two paths are the same, ignoring case: 1 for the file name, 2 for it and its folder…
fn same_ending(a: &str, b: &str) -> usize {
    a.split(['\\', '/']).rev().zip(b.split(['\\', '/']).rev()).take_while(|(x, y)| case::eq_ignore_case(x, y)).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readable_files() {
        assert!(can_read(r"D:\s\Kick.WAV"));
        assert!(can_read("D:/s/loop.flac"));
        // Windows decodes WMA; a Mac or Linux can't.
        assert_eq!(can_read(r"D:\s\Song.WMA"), cfg!(windows));
        assert!(!can_read(r"D:\s.wav\readme"));
        assert!(!is_sound_file(r"D:\s\._Kick.wav"));
        assert!(is_hidden_folder("__macosx"));
        assert!(is_hidden_folder(".git"));
        assert!(!is_hidden_folder("Kicks"));
    }

    #[test]
    fn files_in_a_temp_folder_are_no_sounds() {
        // FL Studio's renders, in its user's temp folder (and anyone else's), and that folder itself.
        assert!(in_temp_folder(r"C:\Users\silki\AppData\Local\Temp\Image-Line\{1FD56D3D-62AD}_U.wav"));
        assert!(in_temp_folder("D:/Users/Other/appdata/LOCAL/temp/x.wav"));
        assert!(in_temp_folder(r"C:\Users\silki\AppData\Local\Temp"));
        assert!(!is_sound_file(r"C:\Users\silki\AppData\Local\Temp\Image-Line\a.wav"));
        assert!(is_sound_file(r"J:\Samples\Kick.wav"));
        // A folder of his own that's only called Temp, or only starts like one, is his.
        assert!(!in_temp_folder(r"J:\Samples\Temp\Kick.wav"));
        assert!(!in_temp_folder(r"J:\Samples\Temporary Kicks\Kick.wav"));
        assert!(!in_temp_folder(r"C:\Users\silki\AppData\Local\Templates\x.wav"));
        assert!(!in_temp_folder(r"C:\Users\silki\AppData\Temp\x.wav"));
        // The temp folder programs are given counts when it's called Temp or Tmp, never a drive or a folder of his.
        assert_eq!(temp_named(r"R:\Temp\").as_deref(), Some(r"R:\Temp\"));
        assert_eq!(temp_named("/tmp").as_deref(), Some("/tmp"));
        assert_eq!(temp_named(r"D:\"), None);
        assert_eq!(temp_named(r"D:\Samples"), None);
        assert!(is_in(r"r:\temp\Image-Line\x.wav", r"R:\Temp\"));
        assert!(is_in("/tmp/x.wav", "/tmp"));
        assert!(!is_in(r"R:\Temporary\x.wav", r"R:\Temp"));
        assert!(!is_in("tmp/x.wav", "/tmp"));
        assert!(!is_in(r"\\tmp\share\x.wav", "/tmp"));
        // The usual temp folder is found by its AppData\Local\Temp alone.
        assert_eq!(temp_named(r"C:\Users\silki\AppData\Local\Temp").filter(|t| !in_app_data_temp(t)), None);
        assert!(!is_in(r"D:\x.wav", r"R:\Temp"));
    }

    #[test]
    fn hints() {
        assert!(same_hints(r"D:\a\Pad.wav", r"D:\b\Pad 2.wav"));
        assert!(!same_hints(r"D:\a\Pad.wav", r"D:\a\Pad 90bpm.wav"));
        assert!(!same_hints(r"D:\One Shots\Pad.wav", r"D:\Loops\Pad.wav"));
        assert!(!same_hints(r"D:\a\Pad.wav", r"D:\a\Pad Cm.wav"));
    }

    #[test]
    fn renames_and_moves_pair_up() {
        // A pack's folder renamed: each file pairs with the one of the same name.
        let gone = [(r"D:\Pack\Kick.wav", 10, 1), (r"D:\Pack\Snare.wav", 10, 1)];
        let added = [(r"D:\Pack 2\Snare.wav", 10, 1), (r"D:\Pack 2\Kick.wav", 10, 1)];
        let mut m = moves(gone, added);
        m.sort();
        assert_eq!(
            m,
            [
                (r"D:\Pack\Kick.wav".to_owned(), r"D:\Pack 2\Kick.wav".to_owned()),
                (r"D:\Pack\Snare.wav".to_owned(), r"D:\Pack 2\Snare.wav".to_owned())
            ]
        );
        // One file renamed: a single one left on each side.
        assert_eq!(moves([(r"D:\a\x.wav", 5, 2)], [(r"D:\a\y.wav", 5, 2)]).len(), 1);
        // Different size or time: not the same file.
        assert!(moves([(r"D:\a\x.wav", 5, 2)], [(r"D:\b\x.wav", 6, 2)]).is_empty());
        // Two equally good matches: neither pairs.
        assert!(moves([(r"D:\a\x.wav", 5, 2)], [(r"D:\b\x.wav", 5, 2), (r"D:\c\x.wav", 5, 2)]).is_empty());
        // The longer matching ending wins.
        let m = moves(
            [(r"D:\Old\Kicks\x.wav", 5, 2), (r"D:\Old\Snares\x.wav", 5, 2)],
            [(r"D:\New\Snares\x.wav", 5, 2), (r"D:\New\Kicks\x.wav", 5, 2)],
        );
        assert_eq!(m.len(), 2);
        assert!(m.iter().all(|(f, t)| file_name(&f.replace(r"\x.wav", "")) == file_name(&t.replace(r"\x.wav", ""))));
    }
}
