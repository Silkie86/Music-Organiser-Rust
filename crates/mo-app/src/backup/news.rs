//! What's new since the last backup, before anything runs (BK-10): how many files and how many bytes a run would really
//! copy, in all, for each folder's line and each song, and how much room it needs. Told from the backup's own lists
//! (`mo_backup::news`), without reading a file.
//!
//! [`look`] reads the backup drive (slow, on the low-priority pool); what it gives answers for any ticks afterwards
//! without asking the drive again, so a tick shows its numbers at once.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use mo_backup::gone::Holdings;
use mo_backup::news::{self, Way};
use mo_backup::plan::place_on_backup;
use mo_formats::paths::has_extension;
use mo_space::folder_move::Drives;
use mo_space::size::{FileEntry, is_sound};

use super::held::held_songs;
use super::{Choices, Format, HeldSong, Prepared, Settings, SongPick};

/// How the backup has the files of a plan, for the format it was looked at with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct News {
    states: news::News,
    /// The backup could be read: without that, everything counts as new.
    known: bool,
    pub format: Format,
    /// How much the backup holds, without its older versions.
    pub holds: u64,
    /// How much it keeps of each line: the folders on the list in order, then the folders outside it. For one that's
    /// off or isn't plugged in, whose own size isn't known (BK-11).
    pub kept: Vec<u64>,
    /// How big each song's zip is now, by the song's id.
    zips: HashMap<u64, u64>,
    /// The songs it holds that aren't among those that go: they're on the song list too.
    pub songs: Arc<Vec<HeldSong>>,
    /// Neither its lists nor its folders have anything ([`News::nothing_there`]).
    empty: bool,
}

/// Files and bytes, and how many of them a run would copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Numbers {
    pub files: usize,
    pub bytes: u64,
    /// Files not on the backup, or changed since; and those it has as they are, but in the other format.
    pub new_files: usize,
    /// The bytes copied for them (none for one whose bytes the backup has under another name).
    pub new_bytes: u64,
    /// Of `new_files`, those it has in the other format: a run copies them, but nothing's new in them.
    pub other_format: usize,
}

impl Numbers {
    fn add(&mut self, size: u64, new: Option<u64>, is_there: bool) {
        self.files += 1;
        self.bytes = self.bytes.saturating_add(size);
        if let Some(bytes) = new {
            self.new_files += 1;
            self.new_bytes = self.new_bytes.saturating_add(bytes);
            self.other_format += usize::from(is_there);
        }
    }
}

/// What goes by your ticks, and what of it is new.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub total: Numbers,
    /// By line: the folders on the list in order, then the folders outside it ([`Prepared::outside`]).
    pub rows: Vec<Numbers>,
}

/// How a song stands on the backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SongState {
    /// Unticked: it doesn't go.
    Off,
    /// Its newest save isn't on the backup as it is now ("New save").
    NewSave,
    /// Its newest save is on the backup, in either format.
    BackedUp,
    /// The backup hasn't been looked at.
    Unknown,
}

/// Looks up a plan in what the backup holds. `holdings` is kept between looks, so only what changed is read again.
/// Stopped, an `Interrupted` error; a drive that isn't there, or a record that can't be read, an error too.
pub fn look(
    prepared: &Prepared,
    settings: &Settings,
    holdings: &mut Holdings,
    drives: &dyn Drives,
    stop: &AtomicBool,
) -> io::Result<News> {
    let backup = settings.drive.as_deref().filter(|b| b.is_dir());
    let backup = backup.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "The backup drive isn't there"))?;
    holdings.refresh(backup, stop)?;
    let files = &prepared.plan.copy;
    // With a zip per song: the song each file is zipped with (the first one that goes that has it). A song that stays
    // out gets no zip: what still goes of it (a preset in its folder) goes as a plain file, and counted as its zip's it
    // was new for ever. The rest is looked up in its zip, for when it's ticked again.
    let mut zip_of: HashMap<usize, u64> = HashMap::new();
    if settings.format == Format::Zips {
        let choices = Choices::of(prepared, settings);
        let (on, off): (Vec<_>, Vec<_>) = prepared.songs.iter().partition(|s| choices.song_goes(s.id));
        for song in on {
            for &i in &song.files {
                zip_of.entry(i).or_insert(song.id);
            }
        }
        for song in off {
            for &i in song.files.iter().filter(|&&i| !choices.goes(i)) {
                zip_of.entry(i).or_insert(song.id);
            }
        }
    }
    let way = |i: usize| zip_of.get(&i).map_or(Way::Plain, |&song| Way::Zip(song));
    let shares = drives.holds_links(backup);
    let states = news::look(backup, files, &way, holdings, shares, stop)?;
    let rows: Vec<&Path> = settings
        .folders
        .iter()
        .map(|f| f.path.as_path())
        .chain(prepared.outside.iter().map(|f| f.path.as_path()))
        .collect();
    // A backup whose lists were lost still has its files: what's there of the plan is found by itself, and the places of
    // your folders are asked for.
    let has_place = |folder: &&Path| place_on_backup(backup, folder).is_some_and(|at| at.try_exists().unwrap_or(true));
    let empty = holdings.is_empty() && !(0..files.len()).any(|i| states.has(i)) && !rows.iter().any(has_place);
    // Pulled out while it was looked at, it reads as an empty one, and the page would forget the last backup.
    if empty && !backup.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "The backup drive isn't there"));
    }
    let songs = held_songs(prepared, backup, holdings, stop);
    if stop.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(News {
        states,
        known: true,
        format: settings.format,
        holds: if empty { 0 } else { holdings.bytes(shares) },
        kept: if empty { vec![0; rows.len()] } else { news::kept_of(backup, &rows, holdings) },
        zips: holdings.zips().iter().filter_map(|z| Some((z.song?, z.zip_bytes()))).collect(),
        songs: Arc::new(songs),
        empty,
    })
}

impl News {
    /// Whether the file at this place in the plan is one a run would copy.
    pub fn is_new(&self, i: usize) -> bool {
        !self.known || self.states.is_new(i)
    }

    /// The bytes a run copies for the file at this place, `size` big.
    pub fn new_bytes(&self, i: usize, size: u64) -> u64 {
        if self.known { self.states.bytes(i, size) } else { size }
    }

    /// The backup could be read: without that, everything counts as new.
    pub fn known(&self) -> bool {
        self.known
    }

    /// Whether the backup has the file at this place as it is now, in either format.
    pub fn has(&self, i: usize) -> bool {
        self.known && self.states.has(i)
    }

    /// The backup was read, and there's nothing on it: it was never used, or was wiped.
    pub fn nothing_there(&self) -> bool {
        self.known && self.empty
    }

    /// What goes by your ticks and what of it is new, in all and by line.
    pub fn count(&self, prepared: &Prepared, choices: &Choices) -> Count {
        let mut out = Count {
            total: Numbers::default(),
            rows: vec![Numbers::default(); prepared.above.len() + prepared.outside.len()],
        };
        for i in choices.going() {
            let size = prepared.plan.copy[i].size;
            let new = self.is_new(i).then(|| self.new_bytes(i, size));
            let is_there = self.has(i);
            out.total.add(size, new, is_there);
            for r in prepared.rows_of(i) {
                if let Some(row) = out.rows.get_mut(r) {
                    row.add(size, new, is_there);
                }
            }
        }
        out
    }

    /// How a song stands.
    pub fn song(&self, pick: &SongPick, settings: &Settings) -> SongState {
        match pick.newest_at {
            _ if !pick.goes(settings) => SongState::Off,
            Some(i) if self.known => {
                if self.has(i) {
                    SongState::BackedUp
                } else {
                    SongState::NewSave
                }
            }
            _ => SongState::Unknown,
        }
    }

    /// The room a run needs on the backup drive to get all of it there, for saying beforehand how much it's short (the run
    /// goes anyway, what matters most first): the new plain files, what the song zips made again
    /// grow by, and one whole zip beside the one it replaces. None needed: 0. `None`: the backup couldn't be read, so it
    /// can't be told. Reckoned on the low side where it isn't sure (how much a save shrinks in a zip), as saying a
    /// backup that would fit doesn't is worse than a drive that fills up at the very end.
    pub fn room_needed(&self, prepared: &Prepared, choices: &Choices, settings: &Settings) -> Option<u64> {
        if !self.known {
            return None;
        }
        let mut zipped: HashSet<usize> = HashSet::new();
        let (mut grows, mut biggest) = (0u64, 0u64);
        if settings.format == Format::Zips {
            for song in prepared.songs.iter().filter(|s| choices.song_goes(s.id)) {
                let files: Vec<usize> = song.files.iter().copied().filter(|&i| choices.goes(i)).collect();
                zipped.extend(&files);
                if files.iter().any(|&i| self.is_new(i)) {
                    let zip = files.iter().map(|&i| in_zip(&prepared.plan.copy[i])).fold(0, u64::saturating_add);
                    let was = self.zips.get(&song.id).copied().unwrap_or(0);
                    grows = grows.saturating_add(zip.saturating_sub(was));
                    biggest = biggest.max(zip.min(was));
                }
            }
        }
        let plain = choices
            .going()
            .filter(|i| !zipped.contains(i))
            .map(|i| self.new_bytes(i, prepared.plan.copy[i].size))
            .fold(0, u64::saturating_add);
        let needs = plain.saturating_add(grows).saturating_add(biggest);
        Some(if needs == 0 { 0 } else { needs.saturating_add(needs / 100).saturating_add(SPARE) })
    }
}

/// Kept free on the backup drive beside what a run needs: its lists, folders and older versions take some too.
const SPARE: u64 = 64 << 20;

/// About how big a file is in a zip. FL and Bitwig saves shrink to about a third (Solomon's Bitwig saves to 28%); Live's
/// and Studio One's are packed already, and so is most sound.
fn in_zip(file: &FileEntry) -> u64 {
    let path = file.path.to_string_lossy();
    if has_extension(&path, &mo_formats::bitwig::EXTENSIONS) || has_extension(&path, &mo_formats::fl::EXTENSIONS) {
        file.size.saturating_mul(3).div_ceil(10)
    } else if mo_library::scan::daw_of(&path).is_some() || is_sound(&path, file.size) {
        file.size
    } else {
        file.size.div_ceil(2)
    }
}
