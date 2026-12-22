//! Getting a song back from the backup: its saves there, newest first ([`saves_of`]), and copying one, with the samples
//! it uses that the backup holds, into a new folder ([`get_back`]).
//!
//! Nothing on the backup is changed, and nothing of yours is written over: everything goes into a folder of its own,
//! "<song> (from backup)", or with a number when that's taken. It's put together under a temporary name beside it, each
//! file checked after it's written, and only a whole one gets its real name. Stopped, or when something goes wrong,
//! what was made of it is removed again; when the app itself is cut off, its notes in the app's folder ([`is_notes`])
//! say what to clear, and [`sweep`] does at the next start.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use mo_formats::case;
use mo_formats::textscan::{is_device_name, safe_file_name, unsafe_in_file_name};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::broken::is_save;
use crate::copy::{
    Drive, OLDER_VERSIONS, PART, buffer_for, hash_from_drive, keep_time, name_with, numbered, read_some, remove_part,
};
use crate::gone::Holdings;
use crate::index::Index;
use crate::older::Kept;
use crate::pack::{SONGS, TakeOut, ZipList, extract, list_of};
use crate::plan::{from_backup, place_on_backup};
use crate::record::{self, Checked, nanos, time_of};

/// Where the backup has a file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum At {
    /// A plain file, and how it was when the app copied it there, for telling a damaged one (`None` in Older versions,
    /// which the backup's record doesn't name).
    Plain { file: PathBuf, checked: Option<Checked> },
    /// In a song's zip, at this place in it.
    Zip { zip: PathBuf, inside: String },
}

impl At {
    /// The file to show in Explorer: the copy, or the zip it's in.
    pub fn file(&self) -> &Path {
        match self {
            At::Plain { file: p, .. } | At::Zip { zip: p, .. } => p,
        }
    }
}

/// One save of a song on the backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub at: At,
    /// Where it was in your folders.
    pub was: PathBuf,
    pub size: u64,
    /// When it was saved, in nanoseconds since 1970.
    pub time: i128,
    /// It's from Older versions: a save since saved over, or one the backup left out later.
    pub older: bool,
}

const IGNORES_CASE: bool = cfg!(any(windows, target_os = "macos"));

fn key_of(rel: &str) -> String {
    record::fold(rel, IGNORES_CASE)
}

/// Every save of one song the backup at `backup` holds, newest first, each once: plain files, song zips, and Older
/// versions. `is_its` says of a save, by where it was in your folders, whether it's this song's (`None`: nobody knows
/// whose it is), and `its_zip` whether a zip is: what nobody knows in there is this song's too. `holdings` and `older`
/// are what was last read of the backup.
pub fn saves_of(
    backup: &Path,
    is_its: &dyn Fn(&Path) -> Option<bool>,
    its_zip: &dyn Fn(&ZipList) -> bool,
    holdings: &Holdings,
    older: &Kept,
) -> Vec<Saved> {
    let its = |was: &Path| is_its(was) == Some(true);
    let mut found: Vec<Saved> = Vec::new();
    for (n, (size, time, rel)) in holdings.plain().iter().enumerate() {
        // The cheap question first: a backup holds far more samples than saves.
        if !is_save(Path::new(rel)) {
            continue;
        }
        if let (Some(was), Some(at)) = (from_backup(rel), record::place(backup, rel))
            && its(&was)
            && at.is_file()
        {
            let at = At::Plain { file: at, checked: holdings.checked(n) };
            found.push(Saved { at, was, size: *size, time: *time, older: false });
        }
    }
    let mut from_zip = |list: &ZipList, older: bool| {
        // Every zip is looked in, not only the one that names the song: a save can have been taken out of its song
        // since, and a library made anew numbers its songs afresh.
        let its_zip = its_zip(list);
        for (size, time, inside) in list.files.iter().filter(|(_, _, i)| is_save(Path::new(i))) {
            if let Some(was) = from_backup(inside)
                && is_its(&was).unwrap_or(its_zip)
            {
                let at = At::Zip { zip: list.zip.clone(), inside: inside.clone() };
                found.push(Saved { at, was, size: *size, time: *time, older });
            }
        }
    };
    for list in holdings.zips() {
        from_zip(list, false);
    }
    let mut plain_older = Vec::new();
    for run in &older.runs {
        let top = backup.join(OLDER_VERSIONS).join(&run.stamp);
        for v in &run.versions {
            let Ok(rel) = v.path.strip_prefix(&top) else { continue };
            if rel.starts_with(SONGS) && rel.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
                if let Some(list) = list_of(&v.path) {
                    from_zip(&list, true);
                }
                continue;
            }
            if !is_save(rel) {
                continue;
            }
            let was = record::rel_path(&top, &v.path).and_then(|rel| from_backup(&rel));
            // One kept twice in a run has a number after its name there.
            let found_as =
                was.into_iter().flat_map(|w| [Some(w.clone()), without_number(&w)]).flatten().find(|w| its(w));
            if let (Some(was), Some(time)) = (found_as, v.modified) {
                let at = At::Plain { file: v.path.clone(), checked: None };
                plain_older.push(Saved { at, was, size: v.size, time: nanos(time), older: true });
            }
        }
    }
    found.append(&mut plain_older);
    // The one kept in the backup's own places before the same one in Older versions.
    found.sort_by(|a, b| b.time.cmp(&a.time).then(a.older.cmp(&b.older)).then_with(|| a.was.cmp(&b.was)));
    let mut seen = HashSet::new();
    // To the second: a zip's file and a FAT drive's keep their times in steps.
    found.retain(|s| seen.insert((case::key(&s.was.to_string_lossy()), s.size, s.time.div_euclid(2_000_000_000))));
    found
}

/// The bytes of a file on the backup, `size` big by the backup's lists: to look in a save without putting it anywhere.
/// One that has more is damaged, or was written since: an error.
pub fn bytes_of(at: &At, size: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let most = size.saturating_add(1);
    match at {
        At::Plain { file, .. } => {
            File::open(file)?.take(most).read_to_end(&mut bytes)?;
        }
        At::Zip { zip, inside } => {
            let mut zip = ZipArchive::new(File::open(zip)?).map_err(io::Error::other)?;
            let entry = zip.by_name(inside).map_err(io::Error::other)?;
            entry.take(most).read_to_end(&mut bytes)?;
        }
    }
    if bytes.len() as u64 > size {
        return Err(io::Error::other("It isn't as big as the backup's list says"));
    }
    Ok(bytes)
}

/// "Song (2).flp" as "Song.flp"; `None` when there's no number.
fn without_number(path: &Path) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let (name, number) = stem.strip_suffix(')')?.rsplit_once(" (")?;
    if name.is_empty() || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut file = OsString::from(name);
    if let Some(e) = path.extension() {
        file.push(".");
        file.push(e);
    }
    Some(path.with_file_name(file))
}

/// Where the backup has each of these files of yours, by place in the list; `None` for one it doesn't have. Looked up
/// by its own place, then in the song zips (`song`'s first), and then, for a project that still names an old drive
/// letter or folder, by its name and the folder it's in, when only one file on the backup fits.
pub fn find_files(backup: &Path, song: u64, files: &[PathBuf], holdings: &Holdings) -> Vec<Option<(At, u64, i128)>> {
    let keys: Vec<Option<String>> =
        files.iter().map(|f| record::rel_path(backup, &place_on_backup(backup, f)?).map(|r| key_of(&r))).collect();
    let by_key = Index::new(keys.iter().map(|k| k.clone().unwrap_or_default()));
    let tails: Vec<Option<String>> =
        files.iter().map(|f| tail(&key_of(&f.to_string_lossy().replace('\\', "/")))).collect();
    let by_tail = Index::new(tails.iter().map(|t| t.clone().unwrap_or_default()));
    let mut found: Vec<Option<(At, u64, i128)>> = vec![None; files.len()];
    // By name: the first that fits and how big it is, or that more than one size fits.
    let mut alike: Vec<Option<(At, u64, i128)>> = vec![None; files.len()];
    let mut unsure = vec![false; files.len()];
    let mut look = |rel: &str, at: &dyn Fn() -> Option<At>, size: u64, time: i128| {
        let key = key_of(rel);
        // A place can be asked for twice in the list, under one key: the first has the answer (below).
        if let Some(i) = by_key.find(&key, |i| keys[i].as_deref() == Some(key.as_str())) {
            if found[i].is_none() {
                found[i] = at().map(|at| (at, size, time));
            }
        } else if let Some(t) = tail(&key)
            && let Some(i) = by_tail.find(&t, |i| tails[i].as_deref() == Some(t.as_str()))
        {
            match &alike[i] {
                None => alike[i] = at().map(|at| (at, size, time)),
                Some((_, s, _)) if *s != size => unsure[i] = true,
                Some(_) => {}
            }
        }
    };
    for (n, (size, time, rel)) in holdings.plain().iter().enumerate() {
        let at = || {
            let file = record::place(backup, rel).filter(|p| p.is_file())?;
            Some(At::Plain { file, checked: holdings.checked(n) })
        };
        look(rel, &at, *size, *time);
    }
    let own = holdings.zips().iter().filter(|z| z.song == Some(song));
    let others = holdings.zips().iter().filter(|z| z.song.is_some() && z.song != Some(song));
    for z in own.chain(others) {
        for (size, time, inside) in &z.files {
            let at = || Some(At::Zip { zip: z.zip.clone(), inside: inside.clone() });
            look(inside, &at, *size, *time);
        }
    }
    let first = |index: &Index, list: &[Option<String>], i: usize| {
        let k = list[i].as_deref()?;
        index.find(k, |j| list[j].as_deref() == Some(k))
    };
    (0..files.len())
        .map(|i| {
            let exact = first(&by_key, &keys, i).and_then(|j| found[j].clone());
            exact.or_else(|| first(&by_tail, &tails, i).filter(|&j| !unsure[j]).and_then(|j| alike[j].clone()))
        })
        .collect()
}

/// A path's last two names ("kicks/kick 01.wav").
fn tail(key: &str) -> Option<String> {
    let mut names = key.rsplit('/').filter(|n| !n.is_empty());
    let (name, folder) = (names.next()?, names.next()?);
    Some(format!("{folder}/{name}"))
}

/// What to get back.
#[derive(Clone, Copy, Debug)]
pub struct Wanted<'a> {
    /// The song's name, which the new folder takes.
    pub title: &'a str,
    pub save: &'a Saved,
    /// The files it uses, where they were in your folders and where the backup has them ([`find_files`]).
    pub files: &'a [(PathBuf, At, u64, i128)],
    /// The folder the new one goes in.
    pub to: &'a Path,
}

/// What was got back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GotBack {
    /// The new folder, and the save in it.
    pub folder: PathBuf,
    pub save: PathBuf,
    /// The samples in it, and how many bytes it is in all.
    pub samples: usize,
    pub bytes: u64,
    /// Files the backup named but couldn't give (where they were): damaged there, or gone from it since.
    pub lost: Vec<PathBuf>,
    /// Files that came, but aren't as the backup's record has them (where they were): a newer copy that a run cut off
    /// before its end didn't note, or one changed there by hand.
    pub unsure: Vec<PathBuf>,
}

/// Why nothing was got back.
#[derive(Debug)]
pub enum CantGetBack {
    /// The folder to put it in isn't there.
    NoFolder,
    /// That folder is inside the backup: what's got back mustn't look like a part of it.
    InsideBackup,
    /// Not enough room: this many bytes short.
    NoRoom {
        short: u64,
    },
    /// The backup drive isn't there (any more).
    BackupGone,
    /// The save itself can't be read from the backup (damaged there, or gone from it).
    SaveDamaged,
    Stopped,
    /// Anything else, in the system's words.
    Failed(io::Error),
}

impl From<io::Error> for CantGetBack {
    fn from(e: io::Error) -> CantGetBack {
        if e.kind() == io::ErrorKind::Interrupted { CantGetBack::Stopped } else { CantGetBack::Failed(e) }
    }
}

/// Left free on the drive after getting something back: a drive filled to the last byte makes the system stumble.
const SPARE: u64 = 64 << 20;

/// Copies a save and the files it uses from the backup into a new folder in `wanted.to`. The save goes at its top; a
/// file that was in the save's own folder keeps its place under it (so a project that names its samples from there
/// finds them), and any other goes in "Samples". `free` is the room on that drive (`None`: not known). `notes` is the
/// app's own folder, where what's under way is noted until it's done. `tell` hears the bytes done and to do. Slow:
/// never on the window's thread.
pub fn get_back(
    wanted: Wanted<'_>,
    backup: &Path,
    notes: &Path,
    free: Option<u64>,
    tell: &dyn Fn(u64, u64),
    stop: &AtomicBool,
) -> Result<GotBack, CantGetBack> {
    let to = fs::canonicalize(wanted.to).map_err(|_| CantGetBack::NoFolder)?;
    if !to.is_dir() {
        return Err(CantGetBack::NoFolder);
    }
    if fs::canonicalize(backup).is_ok_and(|b| to.starts_with(b)) {
        return Err(CantGetBack::InsideBackup);
    }
    let bytes = wanted.files.iter().map(|f| f.2).fold(wanted.save.size, u64::saturating_add);
    if let Some(free) = free {
        let needs = bytes.saturating_add(SPARE);
        if needs > free {
            return Err(CantGetBack::NoRoom { short: needs - free });
        }
    }
    let drive = Drive::find(backup).ok_or(CantGetBack::BackupGone)?;
    let places = layout(wanted);
    // Named from the folder as picked, not its real place: the paths shown are the ones you know.
    let name = folder_name(wanted.title);
    let half = HalfDone::start(wanted.to, &name, notes, &places)?;
    let mut meter = Done { done: 0, of: bytes.saturating_mul(2), tell };
    let mut zips: HashMap<PathBuf, ZipArchive<File>> = HashMap::new();
    let mut got = GotBack::default();
    let first = (&wanted.save.was, &wanted.save.at, wanted.save.size, wanted.save.time);
    let rest = wanted.files.iter().map(|(was, at, size, time)| (was, at, *size, *time));
    for (n, ((was, at, size, time), rel)) in std::iter::once(first).chain(rest).zip(&places).enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Err(CantGetBack::Stopped);
        }
        let to = half.folder.join(rel);
        if let Some(folder) = to.parent() {
            fs::create_dir_all(folder)?;
        }
        let from = meter.done;
        match copy_one(at, size, time, &to, &mut zips, &mut meter, stop) {
            Ok(came) => {
                got.samples += usize::from(n > 0);
                got.bytes = got.bytes.saturating_add(came.bytes);
                if !came.sure {
                    got.unsure.push(was.clone());
                }
            }
            Err(TakeOut::Failed(e)) => return Err(e.into()),
            Err(TakeOut::Damaged) if !drive.still_there() => return Err(CantGetBack::BackupGone),
            Err(TakeOut::Damaged) => {
                remove_part(&to);
                if n == 0 {
                    return Err(CantGetBack::SaveDamaged);
                }
                got.lost.push(was.clone());
            }
        }
        meter.reach(from.saturating_add(size.saturating_mul(2)));
        half.still_going();
    }
    drop(zips);
    got.folder = half.finish(&name)?;
    got.save = got.folder.join(&places[0]);
    Ok(got)
}

/// Bytes done, each counted when it's written and when it's read back.
struct Done<'a> {
    done: u64,
    of: u64,
    tell: &'a dyn Fn(u64, u64),
}

impl Done<'_> {
    fn add(&mut self, bytes: u64) {
        self.reach(self.done.saturating_add(bytes));
    }

    fn reach(&mut self, done: u64) {
        self.done = done.min(self.of);
        (self.tell)(self.done, self.of);
    }
}

/// A file that came back: how big it is, and whether it's as the backup's record has it.
struct Came {
    bytes: u64,
    sure: bool,
}

/// Copies one file from the backup to `to`, a new file, reads it back to check it, and gives it its own time. A plain
/// copy whose bytes aren't those the app put there is damaged (a drive that's failing is just when this is used), as one
/// in a zip that fails its check is.
fn copy_one(
    at: &At,
    size: u64,
    time: i128,
    to: &Path,
    zips: &mut HashMap<PathBuf, ZipArchive<File>>,
    meter: &mut Done<'_>,
    stop: &AtomicBool,
) -> Result<Came, TakeOut> {
    let mut came = Came { bytes: size, sure: true };
    let mut when = time_of(time);
    match at {
        At::Zip { zip, inside } => {
            if !zips.contains_key(zip) {
                let open = File::open(zip).map_err(|_| TakeOut::Damaged)?;
                zips.insert(zip.clone(), ZipArchive::new(open).map_err(|_| TakeOut::Damaged)?);
            }
            let archive = zips.get_mut(zip).ok_or(TakeOut::Damaged)?;
            extract(archive, inside, size, to, &mut |n| meter.add(n), stop)?;
        }
        At::Plain { file, checked } => {
            // Reading it is where the backup lets you down; writing it is where your drive does.
            let mut src = File::open(file).map_err(|_| TakeOut::Damaged)?;
            let own_time = src.metadata().and_then(|m| m.modified()).map_err(|_| TakeOut::Damaged)?;
            came.bytes = 0;
            let mut out = File::create_new(to)?;
            let mut hash = Sha256::new();
            let mut buf = vec![0u8; buffer_for(size)];
            loop {
                match read_some(&mut src, &mut buf, stop) {
                    Ok(None) => break,
                    Ok(Some(n)) => {
                        hash.update(&buf[..n]);
                        out.write_all(&buf[..n])?;
                        came.bytes = came.bytes.saturating_add(n as u64);
                        meter.add(n as u64);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e.into()),
                    Err(_) => return Err(TakeOut::Damaged),
                }
            }
            let wrote: [u8; 32] = hash.finalize().into();
            came.sure = came.bytes == size && checked.is_none_or(|c| c.hash == wrote);
            if !came.sure {
                // Still the copy the app made, by its time: its bytes went bad, or it was cut short. One written since
                // is another matter: it's given back as it is, and named.
                if checked.is_none_or(|c| c.copy_time == nanos(own_time)) {
                    return Err(TakeOut::Damaged);
                }
                when = own_time;
            }
            out.sync_all()?;
            drop(out);
            let cell = std::cell::RefCell::new(meter);
            let (there, _) = hash_from_drive(to, &|n| cell.borrow_mut().add(n), stop)?;
            if there != wrote {
                let why = "The copy read back differently: the drive may be failing";
                return Err(TakeOut::Failed(io::Error::other(why)));
            }
        }
    }
    // Only a help: a drive that won't take the time still has the file.
    let _ = keep_time(to, when);
    Ok(came)
}

/// Where everything goes in the new folder: the save first, then each file, in order. Only plain names, each once
/// (letter case aside, as Windows and a Mac see them), so nothing can lead out of the folder or meet another file.
fn layout(wanted: Wanted<'_>) -> Vec<PathBuf> {
    let home = wanted.save.was.parent().map(|p| mo_space::key(&p.to_string_lossy()));
    let mut taken: HashSet<String> = HashSet::new();
    let mut take = |rel: PathBuf| -> PathBuf {
        for n in 1.. {
            let one = numbered(&rel, n);
            if taken.insert(case::key(&one.to_string_lossy().replace('\\', "/"))) {
                return one;
            }
        }
        rel
    };
    let name = |p: &Path| safe_name(&p.file_name().unwrap_or_default().to_string_lossy());
    let mut out = vec![take(PathBuf::from(name(&wanted.save.was)))];
    for (was, ..) in wanted.files {
        // How deep in the save's folder it was: the save's folder itself, one in it, or further.
        let deep = was.ancestors().skip(1).position(|a| Some(mo_space::key(&a.to_string_lossy())) == home);
        let rel = match deep {
            Some(deep) => {
                let names: Vec<_> = was.components().rev().take(deep + 1).collect();
                names.iter().rev().map(|c| safe_name(&c.as_os_str().to_string_lossy())).collect()
            }
            None => Path::new("Samples").join(name(was)),
        };
        out.push(take(rel));
    }
    out
}

/// A name as it is, unless it couldn't be a file's name on every system.
fn safe_name(name: &str) -> String {
    let odd = name.chars().any(unsafe_in_file_name) || name.ends_with([' ', '.']) || is_device_name(name);
    if odd || name.is_empty() { safe_file_name(name) } else { name.to_owned() }
}

/// What the notes of one under way are called: `backup-get-back-<process>-<number>.txt`.
const NOTES: &str = "backup-get-back-";

/// Whether a name is one this gives its notes in the app's folder (for the app's start-up sweep: [`sweep`]).
pub fn is_notes(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(NOTES)
        .and_then(|rest| rest.strip_suffix(".txt"))
        .and_then(|middle| middle.split_once('-'))
        .is_some_and(|(process, count)| digits(process) && digits(count))
}

/// The folder being put together, removed again (only what was put in it) when it's dropped before it's whole.
struct HalfDone {
    folder: PathBuf,
    files: Vec<PathBuf>,
    notes: PathBuf,
    whole: bool,
}

impl HalfDone {
    /// Makes the folder under a temporary name in `to`, after noting what will be in it.
    fn start(to: &Path, name: &str, notes: &Path, places: &[PathBuf]) -> io::Result<HalfDone> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let mut tries = 0;
        let (mut file, notes) = loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let path = notes.join(format!("{NOTES}{}-{count}.txt", std::process::id()));
            match File::create_new(&path) {
                Ok(f) => break (f, path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 1000 => tries += 1,
                Err(e) => return Err(e),
            }
        };
        let mut half = HalfDone { folder: PathBuf::new(), files: places.to_vec(), notes: notes.clone(), whole: false };
        for n in 1..1000u32 {
            let folder = to.join(name_with(name, &format!("{}{PART}", number(n))));
            if fs::symlink_metadata(&folder).is_ok() {
                continue;
            }
            // Noted before it's made, and safely on the disk: what a crash leaves is known.
            let mut text = format!("folder\t{}\n", folder.display());
            for p in places {
                text.push_str(&format!("file\t{}\n", p.to_string_lossy().replace('\\', "/")));
            }
            file.set_len(0)?;
            io::Seek::rewind(&mut file)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            match fs::create_dir(&folder) {
                Ok(()) => {
                    half.folder = folder;
                    return Ok(half);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("Too many half-done folders of this song there"))
    }

    /// Touches the notes, so another copy of the app starting up knows this one is still at it.
    fn still_going(&self) {
        if let Ok(f) = File::options().append(true).open(&self.notes) {
            let _ = f.set_modified(SystemTime::now());
        }
    }

    /// Gives the whole folder its real name, or that with a number when it's taken.
    fn finish(mut self, name: &str) -> io::Result<PathBuf> {
        let to = self.folder.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut tries = 0;
        let mut n = 1;
        loop {
            let real = to.join(name_with(name, &number(n)));
            if !is_free(&real) {
                n += 1;
                if n > MOST {
                    return Err(io::Error::other("Too many folders of this song there"));
                }
                continue;
            }
            match fs::rename(&self.folder, &real) {
                Ok(()) => {
                    self.whole = true;
                    return Ok(real);
                }
                // A virus checker looks into new files and holds the folder a moment.
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied && tries < 15 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

fn folder_name(title: &str) -> String {
    format!("{} (from backup)", safe_file_name(title))
}

/// The most folders of one song in one place.
const MOST: u32 = 10_000;

/// The folder a song called `title`, got back into `to`, would be given now. Asks the drive.
pub fn new_folder(to: &Path, title: &str) -> PathBuf {
    let name = folder_name(title);
    let free = (1..=MOST).map(|n| to.join(name_with(&name, &number(n)))).find(|p| is_free(p));
    free.unwrap_or_else(|| to.join(&name))
}

/// Nothing has this name (one that can't be looked at counts as taken).
fn is_free(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// "", " (2)", " (3)"…
fn number(n: u32) -> String {
    if n <= 1 { String::new() } else { format!(" ({n})") }
}

impl Drop for HalfDone {
    fn drop(&mut self) {
        // The notes stay when something couldn't be cleared: the next start tries again.
        let none = || self.whole || self.folder.as_os_str().is_empty();
        if none() || clear(&self.folder, &self.files, &mut Swept::default()) {
            let _ = fs::remove_file(&self.notes);
        }
    }
}

/// Removes the files a half-done folder was given and the folders that are empty then; anything else in it stays, and
/// so does the folder. Never through a link. Whether it's gone.
fn clear(folder: &Path, files: &[PathBuf], swept: &mut Swept) -> bool {
    let real = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !real(folder) {
        return fs::symlink_metadata(folder).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    }
    let mut folders: HashSet<PathBuf> = HashSet::new();
    for rel in files {
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            continue;
        }
        let above: Vec<PathBuf> =
            rel.ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()).map(|a| folder.join(a)).collect();
        if above.iter().all(|a| real(a)) {
            let file = folder.join(rel);
            if let Ok(m) = fs::symlink_metadata(&file)
                && m.is_file()
            {
                remove_part(&file);
                if fs::symlink_metadata(&file).is_err() {
                    swept.files += 1;
                    swept.bytes = swept.bytes.saturating_add(m.len());
                } else {
                    swept.failed += 1;
                }
            }
            folders.extend(above);
        }
    }
    let mut folders: Vec<PathBuf> = folders.into_iter().collect();
    folders.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
    for f in folders {
        let _ = fs::remove_dir(f);
    }
    let _ = fs::remove_dir(folder);
    fs::symlink_metadata(folder).is_err()
}

/// What [`sweep`] cleared, and how many files it couldn't.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub files: usize,
    pub bytes: u64,
    pub failed: usize,
}

/// Clears what a cut-off [`get_back`] left, by its notes in the app's folder (`notes`), then the notes. Only the
/// files they name, in a folder with this module's own temporary name, and only once the notes are untouched for
/// `quiet`: while one is under way, they're touched after every file. A folder on a drive that isn't plugged in keeps
/// its notes until it is.
pub fn sweep(notes: &Path, quiet: Duration) -> Swept {
    let mut swept = Swept::default();
    let Ok(dir) = fs::read_dir(notes) else { return swept };
    for entry in dir.flatten() {
        let path = entry.path();
        if !is_notes(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let old = meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= quiet);
        if !meta.is_file() || !old {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let named = |kind: &str| -> Vec<PathBuf> {
            text.lines().filter_map(|l| l.split_once('\t')).filter(|(k, _)| *k == kind).map(|(_, v)| v.into()).collect()
        };
        let folder = named("folder").into_iter().next().filter(|f| {
            let name = f.file_name().unwrap_or_default().to_string_lossy();
            name.ends_with(PART) && f.is_absolute()
        });
        let done = match folder {
            // Cut off before its first line was whole: nothing was made yet.
            None => true,
            Some(f) if !f.parent().is_some_and(Path::is_dir) => false,
            Some(f) => clear(&f, &named("file"), &mut swept),
        };
        if done && fs::remove_file(&path).is_ok() {
            swept.files += 1;
            swept.bytes = swept.bytes.saturating_add(meta.len());
        }
    }
    swept
}
