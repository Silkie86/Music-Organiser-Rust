//! After a change of format (plain folders, or a zip per song), the other format's copies of the same files would stay
//! on the drive for ever, taking their room twice (BK-7). Once the new ones are safely there, they go to
//! [Older versions](crate::copy::OLDER_VERSIONS), where you can look at them and remove them when you choose to.
//!
//! Only what the app itself put there moves: a plain file its [record](crate::record) names, still just as it was when
//! it was copied, and a song zip whose list names the song. Nothing is removed. A run that's cut off half way leaves
//! each file in one of the two places, and the next run goes on from there.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use zip::ZipArchive;

use crate::copy::{Options, hash_file, keep_time, move_to_older, part_name, remove_part};
use crate::gone::Holdings;
use crate::index::Index;
use crate::pack::{SONGS, TakeOut, ZipList, extract, lists};
use crate::parts::Parts;
use crate::plan::{from_backup, place_on_backup};
use crate::record::{self, Entry, Record, nanos, time_of};
use crate::room::Room;
use crate::stopped;

/// What a switch did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switched {
    /// Files (or song zips) moved to Older versions, and the room they take there.
    pub moved: usize,
    pub bytes: u64,
    /// Those that stay where they are for now: something in the way, or changed by hand.
    pub left: usize,
}

const IGNORES_CASE: bool = cfg!(any(windows, target_os = "macos"));

fn key_of(rel: &str) -> String {
    record::fold(rel, IGNORES_CASE)
}

/// Which of these files (by place in the list) the backup also has as plain ones: what [`plain_to_older`] moves once
/// they're safely in their songs' zips. Asks the drive nothing (`holdings` is what was last read).
pub fn also_plain(backup: &Path, files: &[&Path], holdings: &Holdings) -> Vec<usize> {
    let rels: Vec<Option<String>> =
        files.iter().map(|p| record::rel_path(backup, &place_on_backup(backup, p)?).map(|r| key_of(&r))).collect();
    // The record can name far more files than there are to ask about, so it's the shorter list that's kept.
    let index = Index::new(rels.iter().map(|r| r.clone().unwrap_or_default()));
    let mut both: Vec<usize> = holdings
        .plain()
        .iter()
        .filter_map(|(_, _, rel)| {
            let key = key_of(rel);
            index.find(&key, |i| rels[i].as_deref() == Some(key.as_str()))
        })
        .collect();
    both.sort_unstable();
    both.dedup();
    both
}

/// Whether the plain copy the record names is still the one the app made: the size and the time it had then.
fn as_copied(place: &Path, entry: &Entry) -> bool {
    fs::symlink_metadata(place)
        .is_ok_and(|m| m.is_file() && m.len() == entry.size && m.modified().is_ok_and(|t| nanos(t) == entry.copy_time))
}

/// Moves the plain copies of these files, now safely in their songs' zips, to Older versions. A copy the record doesn't
/// name, or that isn't as the app left it, stays.
pub fn plain_to_older(backup: &Path, files: &[&Path], options: &Options, stop: &AtomicBool) -> io::Result<Switched> {
    let mut done = Switched::default();
    if files.is_empty() {
        return Ok(done);
    }
    let parts = Parts::start(backup);
    let mut record = Record::load(backup, IGNORES_CASE)?;
    let mut emptied: HashSet<PathBuf> = HashSet::new();
    let mut end = Ok(());
    for path in files {
        if stop.load(Ordering::Relaxed) {
            end = Err(stopped());
            break;
        }
        let Some(place) = place_on_backup(backup, path) else { continue };
        let Some(key) = record::rel_path(backup, &place).map(|r| key_of(&r)) else { continue };
        let Some(entry) = record.get(&key) else { continue };
        if fs::symlink_metadata(&place).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            // Moved by a run that was cut off before it wrote the record.
            record.forget(&key);
            continue;
        }
        if !as_copied(&place, entry) {
            done.left += 1;
            continue;
        }
        let size = entry.size;
        match move_to_older(backup, &place, size, &options.stamp, &parts) {
            // The record is written after the moves: one that names a file that has moved is put right by the next
            // run, and a file it had forgotten would stay in the way for good.
            Ok(_) => {
                record.forget(&key);
                done.moved += 1;
                done.bytes = done.bytes.saturating_add(size);
                emptied.extend(place.parent().map(Path::to_path_buf));
            }
            Err(_) if !backup.is_dir() => {
                return Err(io::Error::new(io::ErrorKind::NotFound, "The backup drive went away"));
            }
            Err(_) => done.left += 1,
        }
    }
    record.save(backup)?;
    for folder in emptied {
        remove_empty(&folder, backup);
    }
    end.map(|()| done)
}

/// Takes away a folder on the backup that the moves left empty, and those above it that are empty then (the system
/// refuses for one that isn't).
fn remove_empty(folder: &Path, backup: &Path) {
    for f in folder.ancestors().take_while(|f| *f != backup && f.starts_with(backup)) {
        if fs::remove_dir(f).is_err() {
            return;
        }
    }
}

/// Moves the zips of these songs, whose files now go as plain ones, to Older versions. First, each file only the zip has
/// (gone from your folders, or left out by the level) is taken out of it to its plain place, checked and recorded, so
/// removing the older versions later loses nothing. A zip with something that can't be placed (or that `room` has no
/// room for) stays where it is.
pub fn zips_to_older(
    backup: &Path,
    songs: &HashSet<u64>,
    options: &Options,
    room: Option<&Room<'_>>,
    stop: &AtomicBool,
) -> io::Result<Switched> {
    let mut done = Switched::default();
    let there: Vec<ZipList> =
        lists(backup, stop)?.into_iter().filter(|l| l.song.is_some_and(|id| songs.contains(&id))).collect();
    if there.is_empty() {
        return Ok(done);
    }
    let parts = Parts::start(backup);
    let mut record = Record::load(backup, IGNORES_CASE)?;
    let mut ready: Vec<&ZipList> = Vec::new();
    let to = Placing { backup, options, room, parts: &parts, stop };
    for list in &there {
        match all_plain(&to, list, &mut record) {
            Ok(()) => ready.push(list),
            Err(TakeOut::Failed(e)) if e.kind() == io::ErrorKind::Interrupted => {
                record.save(backup)?;
                return Err(e);
            }
            Err(_) if !backup.is_dir() => {
                return Err(io::Error::new(io::ErrorKind::NotFound, "The backup drive went away"));
            }
            Err(_) => done.left += 1,
        }
    }
    // Before the zips move: what was taken out of them is known by the record from now on.
    record.save(backup)?;
    for list in ready {
        let bytes = fs::symlink_metadata(&list.zip).map_or(0, |m| m.len());
        match move_to_older(backup, &list.zip, bytes, &options.stamp, &parts) {
            Ok(_) => {
                done.moved += 1;
                done.bytes = done.bytes.saturating_add(bytes);
            }
            Err(_) => done.left += 1,
        }
    }
    remove_empty(&backup.join(SONGS), backup);
    Ok(done)
}

/// How the files only a zip has get to their plain places.
#[derive(Clone, Copy)]
struct Placing<'a> {
    backup: &'a Path,
    options: &'a Options,
    room: Option<&'a Room<'a>>,
    parts: &'a Parts,
    stop: &'a AtomicBool,
}

/// Times this close (nanoseconds) count as the same: FAT and exFAT drives keep them in steps of up to 2 seconds.
const SAME_TIME: i128 = 2_000_000_000;

/// Makes sure every file a song's zip lists is on the backup as a plain one too, taking out those that aren't. A plain
/// copy from before the song was zipped, older than the zip's version, makes way for it (it goes to Older versions):
/// the newest version of a file gone from your folders would only be in Older versions otherwise, and lost with them.
fn all_plain(to: &Placing<'_>, list: &ZipList, record: &mut Record) -> Result<(), TakeOut> {
    let mut zip: Option<ZipArchive<File>> = None;
    for (size, time, inside) in &list.files {
        let key = key_of(inside);
        let Some(place) = record::place(to.backup, inside) else { return Err(TakeOut::Damaged) };
        let there = record.get(&key).filter(|e| as_copied(&place, e));
        let outdated = there.is_some_and(|e| *time - e.time >= SAME_TIME && !is_yours(inside, e));
        if there.is_some() && !outdated {
            continue;
        }
        let zip = match &mut zip {
            Some(zip) => zip,
            None => {
                let open = File::open(&list.zip)?;
                zip.insert(ZipArchive::new(open).map_err(|_| TakeOut::Damaged)?)
            }
        };
        let hash = take_to(to, zip, (*size, *time, inside), &place, outdated)?;
        let Ok(copy_time) = fs::metadata(&place).and_then(|m| m.modified()) else { continue };
        record.set(key, Entry { path: inside.clone(), size: *size, time: *time, copy_time: nanos(copy_time), hash });
    }
    Ok(())
}

/// Whether the file in your folders now is the version a plain copy has: one you put back from before, say, however new
/// the zip's is.
fn is_yours(inside: &str, copy: &Entry) -> bool {
    from_backup(inside)
        .and_then(|p| fs::metadata(p).ok())
        .is_some_and(|m| m.len() == copy.size && m.modified().is_ok_and(|t| (nanos(t) - copy.time).abs() < SAME_TIME))
}

/// Takes one file out of a zip to its plain place, unless the same bytes are there already (a run cut off before the
/// record was written). With `outdated`, the copy there goes to Older versions first; anything else there is never
/// replaced.
fn take_to(
    to: &Placing<'_>,
    zip: &mut ZipArchive<File>,
    (size, time, inside): (u64, i128, &str),
    place: &Path,
    outdated: bool,
) -> Result<[u8; 32], TakeOut> {
    let Placing { backup, options, room, parts, stop } = *to;
    let _room = room.map(|r| r.promise(size, 0)).transpose()?;
    if let Some(folder) = place.parent() {
        fs::create_dir_all(folder)?;
    }
    let part = part_name(place);
    if fs::symlink_metadata(&part).is_ok_and(|m| m.is_file()) {
        remove_part(&part);
    }
    parts.part(&part);
    let done = extract(zip, inside, size, &part, &mut |_| {}, stop).and_then(|hash| {
        // Only a help: a drive that won't take the time still has the file.
        let dated = || drop(keep_time(&part, time_of(time)));
        match fs::symlink_metadata(place) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                dated();
                fs::rename(&part, place)?;
            }
            Ok(m) if m.is_file() && m.len() == size && hash_file(place, stop)? == hash => remove_part(&part),
            Ok(m) if m.is_file() && outdated => {
                let kept = move_to_older(backup, place, m.len(), &options.stamp, parts)?;
                dated();
                if let Err(e) = fs::rename(&part, place) {
                    // The old copy goes back where it was.
                    let _ = fs::rename(&kept, place);
                    return Err(e.into());
                }
            }
            Ok(_) => return Err(TakeOut::Failed(io::Error::other("Something else is in its place on the backup"))),
            Err(e) => return Err(TakeOut::Failed(e)),
        }
        Ok(hash)
    });
    if done.is_err() {
        remove_part(&part);
    }
    parts.settled(&part);
    done
}
