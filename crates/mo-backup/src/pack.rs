//! The second backup format (Solomon, 31 Oct 2026): one zip per song, holding the song's saves the level keeps and
//! the other files of its own, in `<backup>\Songs\<song>.zip`. Tidy and easy to move or send; saves shrink a lot.
//! The sounds a song uses (samples, multisamples, wavetables: [`crate::plan::goes_plain`]) go as plain files beside
//! the zips (Solomon, 7 Dec 2026), stored once however many songs use them; a sound stored in a zip is kept as it is.
//!
//! Inside, each file keeps its whole path under its drive letter (`I/Fl Studio Data/…/Song.flp`), as the folder
//! backup lays them out, so two samples with the same name never clash, and each keeps its date. A `pack.txt` inside
//! says which song the zip belongs to and lists what went in (size, time, place), so a song whose files haven't
//! changed isn't packed again, and two songs can never take turns writing over one zip.
//!
//! A zip is written under a temporary name, then every entry is read back from the drive itself (the zip's own check
//! of each file's bytes; [`FromDrive`]: not from the system's memory of what it just wrote), and only then does it take
//! its real name. Your music folders are only ever read.
//!
//! A zip holds one version of each file it lists. A save you saved over goes to "Older versions" as a plain file, at the
//! place a plain folder backup would keep it, by the same rule ([`Packer::keeping_older`]: small ones, and any that what
//! replaced it is empty, under half its size or looks spoilt), and so does one the zip no longer lists that you saved
//! over since it was packed.
//!
//! A file the zip holds that's gone from your folders (deleted, moved, or on a drive that isn't plugged in) stays in
//! it when the song is packed again (Solomon, 3 Nov 2026: deleted from your music isn't deleted from the backup;
//! [`crate::gone`] finds them for the page's warning). Its bytes are copied over exactly as they are, never unpacked
//! and packed again, so one damaged in the zip stays as it was (and is named), never dropped. One that's still in your
//! folders as it is in the zip but no longer the song's (a sample swapped for another, a save the level leaves out) goes
//! from the zip: you still have it. One that goes as a plain file now (a sound a zip held from before sounds went plain, a save
//! in a folder you turned to Whole) stays until its plain copy is on the backup ([`Packer::keeping_until_placed`]). So
//! a zip on the backup is only ever packed over when its list can be read and names this song: one that can't be read
//! may keep files gone from your folders, and stays as it is.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{Datelike, Local, TimeZone, Timelike};
use mo_formats::paths::has_extension;
use mo_formats::textscan::{safe_file_name, unsafe_in_file_name};
use mo_space::size::is_sound;
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::broken;
use crate::copy::{
    BUFFER, CantStart, Drive, FAT32_LARGEST, Options, PART, buffer_for, hash_from_drive, keep_time, move_to_older,
    older_place, part_name, put_in_place, read_some, remove_part,
};
use crate::from_drive::FromDrive;
use crate::gone::{Places, Stamp, stamp};
use crate::parts::Parts;
use crate::plan::{Listed, from_backup, goes_plain, place_on_backup};
use crate::record::{nanos, safe_rel, time_of};
use crate::room::{Room, Within, is_no_room};
use crate::stopped;

/// The folder on the backup that holds the song zips.
pub const SONGS: &str = "Songs";
/// The list of what's inside, kept inside each zip.
const LIST: &str = "pack.txt";
/// From this size an entry takes the zip's large-file form. Under 4 GiB by a margin, since a file that doesn't
/// compress grows a little when deflated.
const LARGE: u64 = 0xFFFF_FFFF - (0xFFFF_FFFF >> 4);
/// Times this close (nanoseconds) count as the same: FAT and exFAT drives keep them in steps of up to 2 seconds.
const SAME_TIME: i128 = 2_000_000_000;
/// The longest song title a zip name keeps, so `<name> (12).zip.mo-part` stays under every system's 255.
const LONGEST_TITLE: usize = 200;

/// What happened to one song's zip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packed {
    /// Made (or made again because something in it changed).
    Written {
        bytes: u64,
        /// The files it kept from the zip before that aren't in your folders now.
        kept: usize,
        /// Files kept from the zip before that are damaged in it.
        damaged: Vec<Damaged>,
    },
    /// Nothing in it changed since it was made.
    UpToDate {
        /// The files it keeps that aren't in your folders now.
        kept: usize,
    },
}

/// A kept file found damaged in its song's zip when the song was packed again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damaged {
    /// Its place inside the zip.
    pub inside: String,
    /// Copied over as it was, as its bytes don't read back right (nothing more is lost, but it may not open). `false`:
    /// the zip's list named it, but the zip doesn't have it, so there was nothing to keep.
    pub kept: bool,
}

/// A zip name for each song, in the order given: its title made safe for every system (and cut short), and a
/// number for a song whose name another song already has, letter case aside. Songs are named in the order of their
/// ids, so a song keeps its name when a newer song of the same title comes along. A name a zip on the backup has for
/// another song (one gone from your folders, say) or that isn't one of the app's is never given: `on_backup` is each
/// zip there, by its name in small letters, and the song it belongs to ([`owners`]).
pub fn pack_names(songs: &[(&str, u64)], on_backup: &HashMap<String, Option<u64>>) -> Vec<String> {
    let mut order: Vec<usize> = (0..songs.len()).collect();
    order.sort_by_key(|&i| songs[i].1);
    let mut taken: HashSet<String> = HashSet::new();
    let mut names = vec![String::new(); songs.len()];
    for i in order {
        let (title, song) = songs[i];
        // Cut as the system counts: letters on Windows, bytes elsewhere.
        let mut used = 0;
        let base: String = safe_file_name(title)
            .chars()
            .take_while(|c| {
                used += if cfg!(windows) { c.len_utf16() } else { c.len_utf8() };
                used <= LONGEST_TITLE
            })
            .collect();
        let base = base.trim_end_matches([' ', '.']).to_owned();
        let free = |name: &str| on_backup.get(&name.to_lowercase()).is_none_or(|owner| *owner == Some(song));
        let mut name = format!("{base}.zip");
        let mut n = 2;
        while !free(&name) || !taken.insert(name.to_lowercase()) {
            name = format!("{base} ({n}).zip");
            n += 1;
        }
        names[i] = name;
    }
    names
}

/// Each song zip on the backup by its name in small letters, and the song it belongs to (`None`: it isn't one of the
/// app's, or is damaged, so whose it is can't be told), for [`pack_names`].
pub fn owners(lists: &[ZipList]) -> HashMap<String, Option<u64>> {
    lists.iter().filter_map(|l| Some((l.zip.file_name()?.to_string_lossy().to_lowercase(), l.song))).collect()
}

/// The name each song's zip goes by in this run ([`pack_names`]). A song whose title changed keeps the zip it has, under
/// the new title: it's renamed, so what it keeps (files gone from your folders) stays with the song, and no second zip of
/// the same saves is made beside it. One that can't be renamed now is packed under its old name.
pub fn settle_names(songs: &[(&str, u64)], lists: &[ZipList]) -> Vec<String> {
    let on_backup = owners(lists);
    let mut names = pack_names(songs, &on_backup);
    for ((_, song), name) in songs.iter().zip(&mut names) {
        if on_backup.contains_key(&name.to_lowercase()) {
            continue;
        }
        // The fullest, should it have more than one (from before zips were renamed).
        let Some(has) = lists.iter().filter(|l| l.song == Some(*song)).max_by_key(|l| l.files.len()) else { continue };
        let Some(old) = has.zip.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let to = has.zip.with_file_name(&*name);
        let free = fs::symlink_metadata(&to).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        if !(free && fs::rename(&has.zip, &to).is_ok()) {
            *name = old;
        }
    }
    names
}

/// Whether a zip name is one plain, safe file name (as [`pack_names`] makes them).
fn good_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
        && !name.chars().any(unsafe_in_file_name)
        && name.ends_with(".zip")
        && name.chars().count() <= LONGEST_TITLE + 20
}

/// Where a file goes inside a zip, or `None` for a path that isn't whole.
fn inside(path: &Path) -> Option<String> {
    let rel = place_on_backup(Path::new(""), path)?;
    let parts: Vec<String> = rel.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// An error that says which file it was about.
fn about(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// Where a file in a song's zip comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    /// Your folders.
    File(PathBuf),
    /// The zip that was there before: a file gone from your folders, kept.
    Kept,
    /// The zip that was there before: a file in your folders whose bytes match its copy there, though its time moved.
    Same,
}

/// One file in a song's zip, as it was when listed.
struct Item {
    source: Source,
    inside: String,
    size: u64,
    time: i128,
}

/// Packs songs onto one backup drive, noticing the drive going away between songs (or while one is packed).
pub struct Packer<'a> {
    backup: &'a Path,
    drive: Drive<'a>,
    ignores_case: bool,
    /// Asks whether a kept file is back in your folders, each drive once a run.
    places: Places,
    /// This run's half-done zips, cleared by a later run if this one is cut off.
    parts: Parts,
    /// A zip was checked against the system's memory: it wouldn't read it back from the drive itself.
    from_memory: AtomicBool,
    /// The folder list: what a zip holds from a folder that's turned off stays in it.
    listed: Listed,
    /// Whether a file is on the backup as a plain file ([`Packer::keeping_until_placed`]). `None`: no such rule.
    plain: Option<PlainRule<'a>>,
    /// How the versions a zip loses are kept ([`Packer::keeping_older`]). `None`: they aren't.
    older: Option<Options>,
    /// The room it may use on the drive ([`Packer::within`]). `None`: until the drive says it's full.
    room: Option<&'a Room<'a>>,
}

/// Whether a file a song's zip no longer lists is on the backup as a plain file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plain {
    /// It is, as it is now.
    Placed,
    /// It goes as one in this run, and isn't there yet.
    Waiting,
    /// It doesn't go as one.
    No,
}

/// Says of a file whether it's on the backup as a plain file.
type PlainRule<'a> = Box<dyn Fn(&Path) -> Plain + Sync + 'a>;

/// What packing one song did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackedSong {
    pub packed: Packed,
    /// Files its zip keeps only until their plain copy is on the backup: pack it again once they are.
    pub waiting: usize,
    /// Files of the zip before that went to Older versions.
    pub older: usize,
    /// Saves that look spoilt now (all zeros, or not what their DAW writes), whose version from before was kept.
    pub doubtful: Vec<PathBuf>,
}

/// Told how far a song's packing is: the bytes done and the bytes there are to do (each file counts twice: written,
/// then read back).
pub type TellPacking<'a> = &'a dyn Fn(u64, u64);

/// Bytes done of a song's packing, telling as they grow.
struct Meter<'a> {
    done: u64,
    of: u64,
    tell: TellPacking<'a>,
}

impl Meter<'_> {
    fn add(&mut self, bytes: u64) {
        self.done = self.done.saturating_add(bytes).min(self.of);
        (self.tell)(self.done, self.of);
    }
}

/// What a zip's new version did with the one before.
#[derive(Default)]
struct Olds {
    /// Where the older versions went.
    made: Vec<PathBuf>,
    /// The zip before went to Older versions whole: something in it that had to be kept doesn't read back.
    whole: Option<PathBuf>,
    doubtful: Vec<PathBuf>,
}

/// What [`Packer::write`] gives back.
struct Wrote {
    bytes: u64,
    /// The kept files the zip before doesn't have.
    missing: Vec<String>,
    /// The kept files damaged in it.
    bad: Vec<String>,
    olds: Olds,
}

impl<'a> Packer<'a> {
    /// Ready to pack onto `backup`, which must already be there (nothing is created in its place).
    pub fn new(backup: &'a Path) -> Result<Packer<'a>, CantStart> {
        let drive = Drive::find(backup).ok_or_else(|| CantStart::NoBackupFolder(backup.to_path_buf()))?;
        // Names inside a zip come from your computer, so they're told apart the computer's way.
        let ignores_case = cfg!(any(windows, target_os = "macos"));
        Ok(Packer {
            backup,
            drive,
            ignores_case,
            places: Places::default(),
            parts: Parts::start(backup),
            from_memory: AtomicBool::new(false),
            listed: Listed::default(),
            plain: None,
            older: None,
            room: None,
        })
    }

    /// Keeps a file a zip held before that goes as a plain file now until it's on the backup as one: `plain` says
    /// whether it is. A sound (`plan::goes_plain`) stays unless it's there, even when it doesn't go this run (a song's
    /// zip no longer lists it, and it would otherwise leave the backup altogether).
    pub fn keeping_until_placed(mut self, plain: impl Fn(&Path) -> Plain + Sync + 'a) -> Self {
        self.plain = Some(Box::new(plain));
        self
    }

    /// Keeps the versions a zip loses in [`crate::copy::OLDER_VERSIONS`], by the same rule as [`crate::copy::run`]'s:
    /// one saved over when it's small, or when what replaced it is empty, under half its size or looks spoilt, whether
    /// the zip still lists it or not. One it no longer lists that's still in your folders just as the zip has it isn't
    /// kept: with big saves the level leaves out, that filled the drive with files you have.
    pub fn keeping_older(mut self, options: Options) -> Self {
        self.older = Some(options);
        self
    }

    /// Never fills the drive further than `room` allows: a song that doesn't fit is a [`io::ErrorKind::StorageFull`]
    /// error, and its zip from before stays.
    pub fn within(mut self, room: &'a Room<'a>) -> Self {
        self.room = Some(room);
        self
    }

    /// Keeps what each zip holds from a folder on this list that's turned off, as a file gone from your folders is
    /// kept: turning a folder off backs nothing of it up from then on, but takes nothing away.
    pub fn keeping_off(mut self, listed: Listed) -> Self {
        self.listed = listed;
        self
    }

    /// Whether a zip packed so far couldn't be read back from the drive itself (the drive or share wouldn't: see
    /// [`crate::from_drive`]), so it was checked against the system's memory of what was written, which a drive that
    /// spoils what it's sent can pass.
    pub fn checked_from_memory(&self) -> bool {
        self.from_memory.load(Ordering::Relaxed)
    }

    fn drive_there(&self) -> io::Result<()> {
        if self.drive.still_there() {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "The backup drive isn't there any more"))
        }
    }

    /// Packs one song's files into `<backup>\Songs\<name>` (a name from [`pack_names`]; `song` is the song's id),
    /// unless the zip there already holds them as they are now. A file the zip there holds that isn't among them stays
    /// in it while it isn't in your folders (deleted, moved, or on a drive that isn't plugged in), or is in a folder
    /// that's turned off ([`Packer::keeping_off`]). A file that can't be
    /// read or placed fails the whole zip (a song pack missing a file would look whole and not be), and so does a zip
    /// of that name that belongs to another song, or whose list can't be read; the zip already there stays as it was.
    pub fn pack_song(&self, files: &[PathBuf], name: &str, song: u64, stop: &AtomicBool) -> io::Result<Packed> {
        self.pack_telling(files, name, song, &|_, _| {}, stop).map(|done| done.packed)
    }

    /// As [`Packer::pack_song`], telling `tell` how far it is as it goes, and saying what became of the versions the
    /// zip lost.
    pub fn pack_telling(
        &self,
        files: &[PathBuf],
        name: &str,
        song: u64,
        tell: TellPacking<'_>,
        stop: &AtomicBool,
    ) -> io::Result<PackedSong> {
        if !good_name(name) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("\"{name}\" isn't a zip name")));
        }
        if files.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "No files to pack: the zip there is kept"));
        }
        self.drive_there()?;
        let mut items: Vec<Item> = Vec::with_capacity(files.len());
        let mut seen = HashSet::new();
        for f in files {
            let meta = fs::metadata(f).map_err(|e| about(f, e))?;
            if !meta.is_file() {
                return Err(about(f, io::Error::other("not a file")));
            }
            let at = inside(f).ok_or_else(|| about(f, io::Error::other("can't be placed in a zip")))?;
            if seen.insert(self.fold(&at)) {
                let time = nanos(meta.modified().map_err(|e| about(f, e))?);
                items.push(Item { source: Source::File(f.clone()), inside: at, size: meta.len(), time });
            }
        }

        let folder = self.backup.join(SONGS);
        let dest = folder.join(name);
        let old = match fs::symlink_metadata(&dest) {
            Ok(meta) if meta.is_file() => Some(read_old(&dest, song)?),
            Ok(_) => return Err(io::Error::other(format!("{} isn't a zip, so it's left as it is", dest.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(about(&dest, e)),
        };
        // What the zip before holds that isn't in the list now stays, while it isn't in your folders (the system is
        // only asked about those). One it can't tell about (a drive that isn't plugged in) stays too.
        let mut kept = 0;
        let mut waiting = 0;
        for (size, time, inside) in old.iter().flat_map(|o| &o.lines) {
            let key = self.fold(inside);
            if seen.contains(&key) {
                continue;
            }
            let path = from_backup(inside);
            let gone_or_off = path.as_ref().is_none_or(|p| !self.places.there(p) || self.listed.off(p));
            let waits = !gone_or_off
                && path.as_ref().is_some_and(|p| match self.plain.as_ref().map(|plain| plain(p)) {
                    Some(Plain::Waiting) => true,
                    Some(Plain::No) => goes_plain(p),
                    Some(Plain::Placed) | None => false,
                });
            if gone_or_off || waits {
                seen.insert(key);
                items.push(Item { source: Source::Kept, inside: inside.clone(), size: *size, time: *time });
                kept += 1;
                waiting += usize::from(waits);
            }
        }
        items.sort_by(|a, b| a.inside.cmp(&b.inside));
        let match_before = match &old {
            Some(old) => same(old, &dest, &list_text(song, items.iter()), &items, stop)?,
            None => Match::No,
        };
        let up_to_date = PackedSong { packed: Packed::UpToDate { kept }, waiting, older: 0, doubtful: Vec::new() };
        match match_before {
            Match::List => return Ok(up_to_date),
            Match::Bytes => {
                // Only times moved (a FAT or exFAT drive after the clocks change, a tool that set new times): the zip
                // is made again from its own bytes, not your files, so its list carries the new times and the next run
                // doesn't read every file again to compare them. A drive that's full or can't be written to leaves
                // the zip as it is (it holds the files as they are); anything else (a zip that doesn't read back
                // right) packs the song afresh from your files.
                let quick: Vec<Item> = items
                    .iter()
                    .map(|i| Item {
                        source: match i.source {
                            Source::File(_) => Source::Same,
                            ref other => other.clone(),
                        },
                        inside: i.inside.clone(),
                        size: i.size,
                        time: i.time,
                    })
                    .collect();
                match self.write(&quick, None, name, song, &dest, tell, stop) {
                    Ok(w) if w.missing.is_empty() && w.bad.is_empty() => {
                        return Ok(up_to_date);
                    }
                    Ok(w) => return Ok(written(w, kept, waiting)),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::StorageFull
                                | io::ErrorKind::PermissionDenied
                                | io::ErrorKind::ReadOnlyFilesystem
                        ) =>
                    {
                        self.drive_there()?;
                        return Ok(up_to_date);
                    }
                    Err(_) => self.drive_there()?,
                }
            }
            Match::No => {}
        }
        // A damaged drive can report any size: saturating, never a panic.
        let total = items.iter().map(|i| i.size).fold(0, u64::saturating_add);
        match self.write(&items, old.as_ref(), name, song, &dest, tell, stop) {
            Ok(w) => Ok(written(w, kept, waiting)),
            Err(e) if e.kind() == io::ErrorKind::StorageFull && total > FAT32_LARGEST && !is_no_room(&e) => {
                // On a FAT32 drive a file can't pass 4 GB, and the system calls that a full drive.
                Err(io::Error::other(
                    "This song is over 4 GB, more than one file can hold on a FAT32 drive (or the drive is full)",
                ))
            }
            Err(e) => Err(e),
        }
    }

    /// Writes `items` into the song's zip under its temporary name, reads it back, keeps what the zip before (`old` is
    /// its list) loses in Older versions, and puts the new one in its place (`dest`). On any error the half-made zip is
    /// removed and the zip before stays.
    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        items: &[Item],
        old: Option<&Old>,
        name: &str,
        song: u64,
        dest: &Path,
        tell: TellPacking<'_>,
        stop: &AtomicBool,
    ) -> io::Result<Wrote> {
        let folder = self.backup.join(SONGS);
        fs::create_dir_all(&folder)?;
        let part = folder.join(format!("{name}{PART}"));
        match fs::symlink_metadata(&part) {
            Ok(m) if m.is_file() => remove_part(&part),
            Ok(_) => return Err(io::Error::other("Something that isn't a file is in the way of the zip")),
            Err(_) => {}
        }
        self.parts.part(&part);
        let of = items.iter().map(|i| i.size).fold(0, u64::saturating_add).saturating_mul(2);
        let mut meter = Meter { done: 0, of, tell };
        let room = self.room.and_then(|r| r.left(0));
        let done = write_zip(items, song, dest, &part, room, &mut meter, stop)
            .and_then(|missing| {
                check_zip(&part, items, song, dest, &missing, &self.from_memory, &mut meter, stop)
                    .map(|(bytes, bad)| (bytes, missing, bad))
            })
            .and_then(|done| self.drive_there().map(|()| done))
            .and_then(|(bytes, missing, bad)| {
                let olds = match (old, &self.older) {
                    (Some(old), Some(options)) => self.keep_olds(old, items, &part, dest, options, stop)?,
                    _ => Olds::default(),
                };
                if let Err(e) = put_in_place(&part, dest) {
                    self.undo_olds(&olds, dest);
                    return Err(e);
                }
                Ok(Wrote { bytes, missing, bad, olds })
            })
            // Reading the zip before notices Stop as some other error.
            .map_err(|e| if stop.load(Ordering::Relaxed) { stopped() } else { e })
            .inspect_err(|_| remove_part(&part));
        self.parts.settled(&part);
        done
    }

    /// Puts the zip before back, and removes the copies just taken out of it.
    fn undo_olds(&self, olds: &Olds, dest: &Path) {
        for made in &olds.made {
            remove_part(made);
        }
        if let Some(whole) = &olds.whole {
            let _ = fs::rename(whole, dest);
        }
    }

    /// Keeps what the zip before (`dest`, with the list `old`) loses to its new version (`part`, holding `items`) in
    /// Older versions, each a plain file at the place a plain folder backup would keep it, checked, with its own time.
    /// When something that has to be kept doesn't read back from it, the whole zip goes there instead, so nothing in
    /// it is lost. On an error, what it made is removed again.
    fn keep_olds(
        &self,
        old: &Old,
        items: &[Item],
        part: &Path,
        dest: &Path,
        options: &Options,
        stop: &AtomicBool,
    ) -> io::Result<Olds> {
        let now: HashMap<String, &Item> = items.iter().map(|i| (self.fold(&i.inside), i)).collect();
        let mut before = ZipArchive::new(File::open(dest)?)?;
        let mut after = ZipArchive::new(File::open(part)?)?;
        let mut olds = Olds::default();
        for (size, time, inside) in &old.lines {
            // The file in your folders that takes its place, and how big it is now.
            let now = match now.get(&self.fold(inside)).copied() {
                Some(Item { source: Source::Kept | Source::Same, .. }) => continue,
                Some(item @ Item { source: Source::File(source), .. }) => {
                    let of = |e: &mut ZipArchive<File>, name: &str| e.by_name(name).map(|e| (e.crc32(), e.size())).ok();
                    let was = of(&mut before, inside);
                    if was.is_none() || was == of(&mut after, &item.inside) {
                        continue;
                    }
                    Some((source.clone(), item.size))
                }
                // The zip doesn't list it any more.
                None => {
                    if before.index_for_name(inside).is_none() {
                        continue;
                    }
                    let path = from_backup(inside);
                    let there = path.and_then(|p| Some((fs::metadata(&p).ok().filter(|m| m.is_file())?, p)));
                    let same = there.as_ref().is_some_and(|(m, _)| {
                        m.len() == *size && m.modified().is_ok_and(|t| (nanos(t) - time).abs() < SAME_TIME)
                    });
                    if same {
                        continue;
                    }
                    there.map(|(m, p)| (p, m.len()))
                }
            };
            let keep = match now {
                Some((source, is)) => {
                    // Its beginning, to see whether the new one looks spoilt; damaged there: only the sizes tell.
                    let head = before.by_name(inside).ok().and_then(|e| broken::head(e).ok());
                    let spoilt = match (head, broken::head_of(&source)) {
                        (Some(old), Ok(new)) => broken::looks_spoilt(&source, &new, &old),
                        _ => false,
                    };
                    if spoilt {
                        olds.doubtful.push(source);
                    }
                    *size < options.keep_older_below || is < size / 2 || spoilt
                }
                // Gone from your folders a moment ago.
                None => true,
            };
            if !keep {
                continue;
            }
            match self.take_out(&mut before, inside, *size, *time, options, stop) {
                Ok(at) => olds.made.push(at),
                Err(TakeOut::Damaged) => {
                    self.undo_olds(&olds, dest);
                    olds.made.clear();
                    drop(before);
                    let len = fs::metadata(dest)?.len();
                    olds.whole = Some(move_to_older(self.backup, dest, len, &options.stamp, &self.parts)?);
                    return Ok(olds);
                }
                Err(TakeOut::Failed(e)) => {
                    self.undo_olds(&olds, dest);
                    return Err(e);
                }
            }
        }
        Ok(olds)
    }

    /// Takes one file out of a song's zip into Older versions.
    fn take_out(
        &self,
        zip: &mut ZipArchive<File>,
        inside: &str,
        size: u64,
        time: i128,
        options: &Options,
        stop: &AtomicBool,
    ) -> Result<PathBuf, TakeOut> {
        let _room = self.room.map(|r| r.promise(size, 0)).transpose()?;
        let at = older_place(self.backup, Path::new(inside), size, &options.stamp, &self.parts)?;
        let part = part_name(&at);
        self.parts.part(&part);
        let done = extract(zip, inside, size, &part, &mut |_| {}, stop).and_then(|_| {
            // Only a help: a drive that won't take the time still has the file.
            let _ = keep_time(&part, time_of(time));
            Ok(put_in_place(&part, &at)?)
        });
        if done.is_err() {
            remove_part(&part);
            // The empty placeholder.
            let _ = fs::remove_file(&at);
        }
        self.parts.settled(&part);
        self.parts.settled(&at);
        done.map(|()| at)
    }
}

/// Why a file couldn't be taken out of a zip.
#[derive(Debug)]
pub(crate) enum TakeOut {
    /// It isn't there, or doesn't read back as the zip says it should.
    Damaged,
    /// Anything else (a full drive, stopped).
    Failed(io::Error),
}

impl From<io::Error> for TakeOut {
    fn from(e: io::Error) -> TakeOut {
        TakeOut::Failed(e)
    }
}

/// Copies one file out of a zip to `to`, a new file, and reads it back from the drive to check it. The zip's own check
/// of the bytes must pass, and there must be `size` of them. `done` is told the bytes written, then the bytes read
/// back. Gives their SHA-256. The caller clears `to` away when this fails.
pub(crate) fn extract<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    inside: &str,
    size: u64,
    to: &Path,
    done: &mut dyn FnMut(u64),
    stop: &AtomicBool,
) -> Result<[u8; 32], TakeOut> {
    let mut entry = zip.by_name(inside).map_err(|_| TakeOut::Damaged)?;
    let mut out = File::create_new(to)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; buffer_for(size)];
    let mut total: u64 = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(TakeOut::Failed(stopped()));
        }
        match entry.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.saturating_add(n as u64);
                // A damaged entry can unpack to far more than it should.
                if total > size {
                    return Err(TakeOut::Damaged);
                }
                hash.update(&buf[..n]);
                out.write_all(&buf[..n])?;
                done(n as u64);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(TakeOut::Damaged),
        }
    }
    if total != size {
        return Err(TakeOut::Damaged);
    }
    out.sync_all()?;
    drop(out);
    let wrote: [u8; 32] = hash.finalize().into();
    let read = std::cell::RefCell::new(done);
    let (there, _) = hash_from_drive(to, &|n| (read.borrow_mut())(n), stop)?;
    if there != wrote {
        return Err(TakeOut::Failed(io::Error::other("The copy read back differently: the drive may be failing")));
    }
    Ok(wrote)
}

/// Whether a file is a Bitwig or FL save: mostly an uncompressed document, so it shrinks a lot even when it's big (a
/// 10.5 MB Bitwig save holds 8.5 MB of it, which deflates to 0.6 MB), though a big file otherwise counts as a sound.
fn is_daw_save(inside: &str) -> bool {
    has_extension(inside, &mo_formats::bitwig::EXTENSIONS) || has_extension(inside, &mo_formats::fl::EXTENSIONS)
}

/// What a zip packed again says: the kept files it lost (the zip before didn't have them) and found damaged.
fn written(wrote: Wrote, kept: usize, waiting: usize) -> PackedSong {
    let Wrote { bytes, missing, bad, olds } = wrote;
    let kept = kept.saturating_sub(missing.len());
    let damaged = bad
        .into_iter()
        .map(|inside| Damaged { inside, kept: true })
        .chain(missing.into_iter().map(|inside| Damaged { inside, kept: false }))
        .collect();
    PackedSong {
        packed: Packed::Written { bytes, kept, damaged },
        waiting,
        older: olds.made.len() + usize::from(olds.whole.is_some()),
        doubtful: olds.doubtful,
    }
}

impl Packer<'_> {
    /// A place inside a zip as it's compared: small letters on a system that ignores letter case.
    fn fold(&self, inside: &str) -> String {
        if self.ignores_case { inside.to_lowercase() } else { inside.to_owned() }
    }
}

fn list_text<'a>(song: u64, items: impl Iterator<Item = &'a Item>) -> String {
    let mut text = format!("song\t{song}\n");
    for i in items {
        text.push_str(&format!("{}\t{}\t{}\n", i.size, i.time, i.inside));
    }
    text
}

/// One line of a zip's list (or the backup's record): a file's size, its time (nanoseconds since 1970) and its place
/// inside the zip (or on the backup), with forward slashes.
pub type Line = (u64, i128, String);

/// The list in the zip already on the backup.
struct Old {
    /// As written.
    text: String,
    lines: Vec<Line>,
}

/// Why a zip's list can't be had.
enum Unlisted {
    /// The zip couldn't be read now (a program holding it, a drive problem): tried again next time.
    CantRead(io::Error),
    /// It isn't a whole zip with the app's list in it: damaged, or not one of the app's. Why, in words.
    NotOurs(&'static str),
}

/// The song id and list in a zip.
fn open_list(zip: &Path) -> Result<(u64, String), Unlisted> {
    let damaged = |e: &io::Error| {
        matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof)
    };
    let file = File::open(zip).map_err(Unlisted::CantRead)?;
    let mut archive = ZipArchive::new(file).map_err(|e| match e {
        ZipError::Io(e) if !damaged(&e) => Unlisted::CantRead(e),
        _ => Unlisted::NotOurs("isn't a whole zip"),
    })?;
    let mut entry = archive.by_name(LIST).map_err(|e| match e {
        ZipError::Io(e) if !damaged(&e) => Unlisted::CantRead(e),
        ZipError::FileNotFound => Unlisted::NotOurs("has no list of the app's in it"),
        _ => Unlisted::NotOurs("has a damaged list"),
    })?;
    let mut text = String::new();
    entry.read_to_string(&mut text).map_err(|e| match damaged(&e) {
        true => Unlisted::NotOurs("has a damaged list"),
        false => Unlisted::CantRead(e),
    })?;
    let song = text.lines().next().and_then(|l| l.strip_prefix("song\t")).and_then(|id| id.parse().ok());
    let song = song.ok_or(Unlisted::NotOurs("has a list that isn't the app's"))?;
    Ok((song, text))
}

/// A file's line in a list; `None` for one that doesn't make sense.
fn parse_line(line: &str) -> Option<Line> {
    let mut p = line.splitn(3, '\t');
    let size = p.next()?.parse().ok()?;
    let time = p.next()?.parse().ok()?;
    let inside = p.next()?;
    inside_ok(inside).then(|| (size, time, inside.to_owned()))
}

/// Whether a place inside a zip is plain names under a drive's folder, as [`inside`] makes them.
fn inside_ok(inside: &str) -> bool {
    inside != LIST && safe_rel(inside)
}

/// The list of the zip already at `zip`. An error when it's another song's, or its list can't be read: it may keep files
/// gone from your folders, so it's never packed over.
fn read_old(zip: &Path, song: u64) -> io::Result<Old> {
    let (owner, text) = open_list(zip).map_err(|why| match why {
        Unlisted::CantRead(e) => io::Error::new(
            e.kind(),
            format!("{} couldn't be read ({e}), so it's left as it is: it's tried again next time", zip.display()),
        ),
        Unlisted::NotOurs(why) => io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} {why}, so it's left as it is (it may keep files gone from your folders): move it out of the \
                 Songs folder to pack this song again",
                zip.display()
            ),
        ),
    })?;
    if owner != song {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} belongs to another song", zip.display())));
    }
    let lines = text.lines().skip(1).filter_map(parse_line).collect();
    Ok(Old { text, lines })
}

/// How the zip already there compares with the files as they are now.
#[derive(Debug, PartialEq, Eq)]
enum Match {
    /// Its list is the same.
    List,
    /// The same files at the same sizes, with only some times moved, whose bytes match the zip's own check numbers.
    Bytes,
    /// Something in it changed.
    No,
}

/// Whether the zip already there holds the files as they are now: the same list, or the same files at the same sizes
/// with only some times moved (a FAT or exFAT drive after the clocks change, a copy that took new times), whose bytes
/// match the zip's own check numbers.
fn same(old: &Old, zip: &Path, list: &str, items: &[Item], stop: &AtomicBool) -> io::Result<Match> {
    if old.text == list {
        return Ok(Match::List);
    }
    let old_items: HashMap<&str, u64> = old.lines.iter().map(|(size, _, inside)| (inside.as_str(), *size)).collect();
    if old_items.len() != items.len() || items.iter().any(|i| old_items.get(i.inside.as_str()) != Some(&i.size)) {
        return Ok(Match::No);
    }
    let Ok(file) = File::open(zip) else { return Ok(Match::No) };
    let Ok(mut archive) = ZipArchive::new(file) else { return Ok(Match::No) };
    let mut buf = vec![0u8; BUFFER];
    for item in items {
        // A kept file's line is the zip's own.
        let Source::File(source) = &item.source else { continue };
        let Ok(entry) = archive.by_name(&item.inside) else { return Ok(Match::No) };
        let crc = entry.crc32();
        drop(entry);
        let mut src = File::open(source).map_err(|e| about(source, e))?;
        let mut hasher = crc32fast::Hasher::new();
        while let Some(n) = read_some(&mut src, &mut buf, stop).map_err(|e| about(source, e))? {
            hasher.update(&buf[..n]);
        }
        if hasher.finalize() != crc {
            return Ok(Match::No);
        }
    }
    Ok(Match::Bytes)
}

/// One song zip on the backup: the zip, the song it belongs to, and each file its list names.
#[derive(Clone, Debug)]
pub struct ZipList {
    pub zip: PathBuf,
    /// The song's id; `None` for a zip that isn't one of the app's, or is damaged (it names no files then).
    pub song: Option<u64>,
    pub files: Vec<Line>,
    /// The zip's size and time when its list was read.
    stamp: Option<Stamp>,
}

impl ZipList {
    /// The zip's own size when its list was read.
    pub fn zip_bytes(&self) -> u64 {
        self.stamp.map_or(0, |(size, _)| size)
    }
}

/// One song zip's list, wherever it is (one in Older versions); `None` for one that can't be read or isn't the app's.
pub(crate) fn list_of(zip: &Path) -> Option<ZipList> {
    let (song, text) = open_list(zip).ok()?;
    let files = text.lines().skip(1).filter_map(parse_line).collect();
    Some(ZipList { zip: zip.to_path_buf(), song: Some(song), files, stamp: None })
}

/// The lists of every song zip on the backup, in order of the zips, several read at a time on the current rayon pool.
/// A zip that can't be read now is left out; no Songs folder, none. Stopped, an `Interrupted` error.
pub fn lists(backup: &Path, stop: &AtomicBool) -> io::Result<Vec<ZipList>> {
    let lists = lists_reusing(backup, Vec::new(), stop)?;
    if stop.load(Ordering::Relaxed) {
        return Err(stopped());
    }
    Ok(lists)
}

/// As [`lists`], reusing each list in `before` whose zip is the same size and time as when it was read. Stopped part
/// way, it gives the lists it has (each one whole), and the rest are read next time.
pub(crate) fn lists_reusing(backup: &Path, before: Vec<ZipList>, stop: &AtomicBool) -> io::Result<Vec<ZipList>> {
    let entries = match fs::read_dir(backup.join(SONGS)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut before: HashMap<PathBuf, ZipList> = before.into_iter().map(|l| (l.zip.clone(), l)).collect();
    let zips: Vec<(PathBuf, Option<Stamp>, Option<ZipList>)> = entries
        .filter_map(Result::ok)
        // Not through links: only the zips really in the Songs folder.
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| Path::new(&e.file_name()).extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")))
        .map(|e| {
            let zip = e.path();
            let now = e.metadata().ok().and_then(|m| stamp(&m));
            let had = before.remove(&zip).filter(|l| now.is_some() && l.stamp == now);
            (zip, now, had)
        })
        .collect();
    let mut lists: Vec<ZipList> = zips
        .into_par_iter()
        .filter_map(|(zip, now, had)| {
            if had.is_some() || stop.load(Ordering::Relaxed) {
                return had;
            }
            match open_list(&zip) {
                Ok((song, text)) => {
                    let files = text.lines().skip(1).filter_map(parse_line).collect();
                    Some(ZipList { zip, song: Some(song), files, stamp: now })
                }
                // Looked at again each time, as cheap as it is rare.
                Err(Unlisted::NotOurs(_)) => Some(ZipList { zip, song: None, files: Vec::new(), stamp: None }),
                // Read again next time.
                Err(Unlisted::CantRead(_)) => None,
            }
        })
        .collect();
    lists.sort_by(|a, b| a.zip.cmp(&b.zip));
    Ok(lists)
}

/// A file's time as a zip keeps it (local time, to two seconds), or none for a time a zip can't hold.
fn zip_time(time: i128) -> Option<DateTime> {
    let secs = i64::try_from(time.div_euclid(1_000_000_000)).ok()?;
    let local = Local.timestamp_opt(secs, 0).earliest()?;
    DateTime::from_date_and_time(
        u16::try_from(local.year()).ok()?,
        u8::try_from(local.month()).ok()?,
        u8::try_from(local.day()).ok()?,
        u8::try_from(local.hour()).ok()?,
        u8::try_from(local.minute()).ok()?,
        u8::try_from(local.second()).ok()?,
    )
    .ok()
}

/// The zip before, read for its kept files' bytes. Stop is noticed between reads (a raw copy can't be told), as an
/// error that isn't `Interrupted`, which readers try again on: the packer says it stopped.
struct Stoppable<'a> {
    file: File,
    stop: &'a AtomicBool,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("Stopped"));
        }
        self.file.read(buf)
    }
}

impl Seek for Stoppable<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Writes the zip under its temporary name: each file from your folders, each kept one from the zip before (`old`),
/// then the list. A kept file's bytes are copied as they are in the zip before (not unpacked and packed again), so
/// nothing about them changes, damaged or not. Gives the kept files the zip before's list names but that aren't in it
/// at all, which are left out of the new list; anything else that goes wrong fails the zip, and the zip before stays.
/// `room` is how big it may get, when that's known.
fn write_zip(
    items: &[Item],
    song: u64,
    old: &Path,
    part: &Path,
    room: Option<u64>,
    meter: &mut Meter<'_>,
    stop: &AtomicBool,
) -> io::Result<Vec<String>> {
    let file = File::create_new(part)?;
    let mut zip = ZipWriter::new(io::BufWriter::new(Within::new(file, room)));
    let mut buf = vec![0u8; BUFFER];
    // The zip before, when a file is taken from it.
    let mut before = match items.iter().any(|i| matches!(i.source, Source::Kept | Source::Same)) {
        true => Some(ZipArchive::new(Stoppable { file: File::open(old)?, stop })?),
        false => None,
    };
    let mut missing: Vec<String> = Vec::new();
    for item in items {
        match &item.source {
            Source::File(source) => {
                // Sounds (audio, sample-library files, anything big) barely shrink: stored as they are. Projects
                // (big Bitwig and FL saves too), presets and MIDI shrink a lot.
                let method = match is_sound(&item.inside, item.size) && !is_daw_save(&item.inside) {
                    true => CompressionMethod::Stored,
                    false => CompressionMethod::Deflated,
                };
                let mut options =
                    SimpleFileOptions::default().compression_method(method).large_file(item.size >= LARGE);
                if let Some(when) = zip_time(item.time) {
                    options = options.last_modified_time(when);
                }
                zip.start_file(item.inside.as_str(), options)?;
                copy_file(source, item, &mut zip, &mut buf, meter, stop)?;
            }
            Source::Same => {
                // Its bytes as they are in the zip before (same() matched them), with its new time.
                let archive = before.as_mut().ok_or_else(|| io::Error::other("The zip before couldn't be opened"))?;
                let index = archive
                    .index_for_name(&item.inside)
                    .ok_or_else(|| io::Error::other(format!("{} isn't in the zip before", item.inside)))?;
                let entry = archive.by_index_raw(index)?;
                match zip_time(item.time) {
                    Some(when) => zip.raw_copy_file_touch(entry, when, None)?,
                    None => zip.raw_copy_file(entry)?,
                }
                meter.add(item.size);
            }
            Source::Kept => {
                let Some(archive) = before.as_mut() else {
                    return Err(io::Error::other("The zip before couldn't be opened"));
                };
                let Some(index) = archive.index_for_name(&item.inside) else {
                    missing.push(item.inside.clone());
                    continue;
                };
                // Its place in the zip before can't be found (damage where it starts): it can't be copied, and the
                // zip isn't packed over without it.
                let entry = archive.by_index_raw(index).map_err(|e| match e {
                    ZipError::Io(e) => e,
                    e => io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "{} is damaged where it keeps {} ({e}), a file gone from your folders, so it's left as it \
                             is: move it out of the Songs folder to pack this song again",
                            old.display(),
                            item.inside
                        ),
                    ),
                })?;
                zip.raw_copy_file(entry)?;
                meter.add(item.size);
            }
        }
    }
    zip.start_file(LIST, SimpleFileOptions::default())?;
    zip.write_all(list_text(song, items.iter().filter(|i| !missing.contains(&i.inside))).as_bytes())?;
    let out = zip.finish()?;
    out.into_inner().map_err(io::IntoInnerError::into_error)?.into_inner().sync_all()?;
    Ok(missing)
}

/// Copies a file from your folders into the zip, and checks it didn't change while it was read.
fn copy_file(
    source: &Path,
    item: &Item,
    zip: &mut ZipWriter<io::BufWriter<Within<File>>>,
    buf: &mut [u8],
    meter: &mut Meter<'_>,
    stop: &AtomicBool,
) -> io::Result<()> {
    let mut src = File::open(source).map_err(|e| about(source, e))?;
    let mut total: u64 = 0;
    while let Some(n) = read_some(&mut src, buf, stop).map_err(|e| about(source, e))? {
        zip.write_all(&buf[..n])?;
        total = total.saturating_add(n as u64);
        meter.add(n as u64);
    }
    let after = fs::metadata(source).map_err(|e| about(source, e))?;
    if total != item.size || after.len() != item.size || after.modified().map(nanos).ok() != Some(item.time) {
        return Err(io::Error::other(format!(
            "{} changed while it was being packed (saved again?): it goes next time",
            source.display()
        )));
    }
    Ok(())
}

/// Reads every entry of the new zip back to the end from the drive itself ([`FromDrive`]; the zip checks each one's
/// bytes against the check number it stored) and checks each is the size it should be. A kept file that doesn't read
/// back right is only let through when its bytes are exactly those in the zip before (`old`): it was damaged there
/// already, and is kept as it was. The zip's own list ([`LIST`]) must read back as the one written for song `song`.
/// Gives the zip's size and those files' places. `missing` is the kept files left out because the zip before doesn't
/// have them. `from_memory` is set when the system wouldn't read past its memory.
#[allow(clippy::too_many_arguments)]
fn check_zip(
    part: &Path,
    items: &[Item],
    song: u64,
    old: &Path,
    missing: &[String],
    from_memory: &AtomicBool,
    meter: &mut Meter<'_>,
    stop: &AtomicBool,
) -> io::Result<(u64, Vec<String>)> {
    let mut archive = ZipArchive::new(FromDrive::open(part)?)?;
    let items: Vec<&Item> = items.iter().filter(|i| !missing.contains(&i.inside)).collect();
    if archive.len() != items.len() + 1 {
        return Err(io::Error::other("The zip read back with the wrong number of files"));
    }
    // The list too, written last: one spoilt on the drive made the next run take the zip for one that isn't the
    // app's, and pack the song again beside it with none of the files it kept (the whole-app review of 26 Nov, BD-2).
    // Read to the end, which checks it against its check number, and it must say what was written.
    let mut list = String::new();
    let read = archive.by_name(LIST).map_err(io::Error::from).and_then(|mut l| l.read_to_string(&mut list));
    if let Err(e) = read.and_then(|_| {
        (list == list_text(song, items.iter().copied())).then_some(()).ok_or_else(|| io::Error::other("it differs"))
    }) {
        return Err(io::Error::other(format!(
            "The zip's list read back wrongly ({e}): the backup drive may be failing"
        )));
    }
    let mut buf = vec![0u8; BUFFER];
    let mut before: Option<ZipArchive<File>> = None;
    let mut damaged = Vec::new();
    for item in items {
        let read = read_back(&mut archive, item, &mut buf, stop);
        meter.add(item.size);
        let Err(e) = read else { continue };
        if e.kind() == io::ErrorKind::Interrupted {
            return Err(e);
        }
        if item.source == Source::Kept {
            let before = match &mut before {
                Some(before) => before,
                None => before.insert(ZipArchive::new(File::open(old)?)?),
            };
            if raw_bytes_sum(before, &item.inside, &mut buf, stop)?
                == raw_bytes_sum(&mut archive, &item.inside, &mut buf, stop)?
            {
                damaged.push(item.inside.clone());
                continue;
            }
        }
        return Err(io::Error::other(format!(
            "{} read back wrongly ({e}): the backup drive may be failing",
            item.inside
        )));
    }
    if !archive.into_inner().past_memory() {
        from_memory.store(true, Ordering::Relaxed);
    }
    Ok((fs::metadata(part)?.len(), damaged))
}

/// Reads one entry of a zip to the end, which checks its bytes against its check number, and checks its size.
fn read_back(archive: &mut ZipArchive<FromDrive>, item: &Item, buf: &mut [u8], stop: &AtomicBool) -> io::Result<()> {
    let mut entry = archive.by_name(&item.inside)?;
    let mut total: u64 = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        match entry.read(buf) {
            Ok(0) => break,
            Ok(n) => total = total.saturating_add(n as u64),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    if total != item.size {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{total} bytes, not {}", item.size)));
    }
    Ok(())
}

/// The SHA-256 of an entry's bytes as they're stored in a zip (not unpacked), and how many there are.
fn raw_bytes_sum<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    inside: &str,
    buf: &mut [u8],
    stop: &AtomicBool,
) -> io::Result<([u8; 32], u64)> {
    let index = archive.index_for_name(inside).ok_or_else(|| io::Error::other(format!("{inside} isn't in the zip")))?;
    let mut entry = archive.by_index_raw(index)?;
    let mut hash = Sha256::new();
    let mut total: u64 = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        match entry.read(buf) {
            Ok(0) => break,
            Ok(n) => {
                hash.update(&buf[..n]);
                total = total.saturating_add(n as u64);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok((hash.finalize().into(), total))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole-app review of 26 Nov, BD-2: the check reads the zip's own list back too, so a list spoilt on its way
    /// to the drive, or one that isn't the list written, fails the zip (the zip before stays), as a spoilt file does.
    #[test]
    fn the_read_back_check_reads_the_zips_list_too() {
        let dir = std::env::temp_dir().join(format!("mo-backup-list-read-back-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let save = dir.join("Song.flp");
        fs::write(&save, [7u8; 500]).unwrap();
        let time = fs::metadata(&save).unwrap().modified().map(nanos).unwrap();
        let items = [Item { source: Source::File(save), inside: "Song/Song.flp".into(), size: 500, time }];
        let (stop, from_memory, none) = (AtomicBool::new(false), AtomicBool::new(false), dir.join("none.zip"));
        let mut meter = Meter { done: 0, of: 0, tell: &|_, _| {} };
        let mut check =
            |part: &Path, song: u64| check_zip(part, &items, song, &none, &[], &from_memory, &mut meter, &stop);
        let good = dir.join("good.zip.part");
        let mut quiet = Meter { done: 0, of: 0, tell: &|_, _| {} };
        assert!(write_zip(&items, 7, &none, &good, None, &mut quiet, &stop).unwrap().is_empty());
        assert!(check(&good, 7).is_ok());
        // Not the list written: another song's.
        assert!(check(&good, 8).unwrap_err().to_string().contains("list read back wrongly"));
        // One byte of the list's bytes in the zip spoilt: the list is the last file, so its name's first place is
        // its own header (30 bytes, then its name and extra field, then its bytes).
        let mut bytes = fs::read(&good).unwrap();
        let name = bytes.windows(LIST.len()).position(|w| w == LIST.as_bytes()).unwrap();
        let header = name - 30;
        let field = |at: usize| usize::from(u16::from_le_bytes([bytes[header + at], bytes[header + at + 1]]));
        let packed = u32::from_le_bytes(bytes[header + 18..header + 22].try_into().unwrap()) as usize;
        let data = name + field(26) + field(28);
        assert!(packed > 2, "{packed}");
        bytes[data + packed / 2] ^= 0x5a;
        let spoilt = dir.join("spoilt.zip.part");
        fs::write(&spoilt, &bytes).unwrap();
        let e = check(&spoilt, 7).unwrap_err();
        assert!(e.to_string().contains("list read back wrongly"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }
}
