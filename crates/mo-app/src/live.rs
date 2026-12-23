//! Keeping the Songs list up to date while the app is open, as the C# app's folder watch does: a project saved, added,
//! moved or deleted in your project folders is read (or marked missing) a moment later, without walking every folder
//! again. When the folder watch can't name every file, the folders it names are walked with the scanner instead.
//!
//! Once the library is the app's own `songs.db`, what's read here is kept there too ([`Live::keep`], in
//! [`mo_library::song_writes`]), so the next start lists it without reading the files again. Before that (the app
//! still reading the C# app's `library.db`, which it never writes) it's held in memory only. A save read again keeps
//! its id; a new one gets an id after the library's. The song panel takes the details of either from here rather than
//! from the library.
//!
//! At the start, once the list is up, every project folder is walked once ([`Live::catch_up`]): saves made or changed
//! while the app was closed are read, and ones gone are marked missing, as the C# app's scan at its start did.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use mo_formats::dates::RealDates;
use mo_formats::{PluginRef, case, paths};
use mo_library::dust_off::PutOff;
use mo_library::read::{Installed, read_save};
use mo_library::samples::SampleLocator;
use mo_library::scan::{self, Found, KnownFile, Walked};
use mo_library::song_fields::{self, Change, KeepCopy, SaveRow};
use mo_library::song_writes::{self, Batch, Missing, Put, Written};
use mo_library::songs::{self, ChoiceRows, Say};
use mo_library::watch::Changes;
use mo_library::{Library, LibraryError, Save, SaveDetail, SongChoices};
use mo_library::{plugin_writes, sample_writes};
use rayon::prelude::*;

use crate::background::{on_bulk_pool, on_pool};
use crate::songs::{ASK_DOUBTS, DOUBTS_ACROSS_FOLDERS, RUN_GAP, Songs, run_gap, shown_tags, shown_todos};
use crate::space_bitwig::STILL_LOOKING;
use crate::space_fix_note;

/// The details of the saves read here, by their ids, shared with the song panel's reader.
pub type LiveDetails = Arc<Mutex<HashMap<i64, SaveDetail>>>;

/// How long the folders a sample locator has read are trusted: saves a minute apart share them, later ones look again.
const SAMPLES_FRESH: Duration = Duration::from_secs(60);

/// How many times a save that couldn't be read (still being written, or locked) is tried again.
const TRIES: u8 = 3;

/// How long after songs.db refused something for longer than a moment it's tried again (review SG-12): a look again at
/// which plugins are installed, or the note that the muted samples are mended. Not at every pass of the folder watch.
const REFUSED_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// How long a folder found away (on a drive that isn't plugged in, a network place that can't be reached, or busy or
/// denied) isn't looked in again for the saves in it waiting to be read again (review SG-6): a network place that's
/// gone can take seconds to answer each look.
const AWAY_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// Everything the Songs list is made from, kept so it can be made again when a save changes.
pub struct Live {
    saves: Vec<Save>,
    choices: SongChoices,
    tags: Vec<String>,
    gap_months: u32,
    /// Whether to ask which songs may be saves of one ([`Songs::from_saves`]), and across folders: on the song's card,
    /// where each is answered ([`Live::say`]), unless a library from the C# app has the questions turned off
    /// ([`crate::songs::ASK_DOUBTS`]).
    asking: Option<bool>,
    roots: Vec<String>,
    /// The export folder Open in Bitwig writes its copies into, as it was when the list was loaded: never listed, even
    /// inside a project folder, as Presets leaves them out (review finding A-7).
    export: Option<String>,
    installed: Installed,
    next_id: i64,
    details: LiveDetails,
    /// The folders read for the last saves' samples, and when.
    samples: Option<(Instant, Arc<SampleLocator>)>,
    /// The Sounds page's database, where missing samples are looked for last; none in tests.
    sounds_db: Option<PathBuf>,
    /// Saves whose read failed, to try again, with how many tries are left.
    retry: HashMap<String, u8>,
    /// Where the list came from when it was loaded, for the log (`Library::saves_and_source`).
    source: Option<String>,
    /// The app's own `songs.db`, where what's read is kept ([`Live::with_writes`]); none while it's held here only.
    writes: Option<PathBuf>,
    /// What's still to be kept there: saves read, and saves gone missing (by id).
    to_put: BTreeSet<i64>,
    to_mark: BTreeSet<i64>,
    /// The path the library keeps each listed save under, by id ([`Put::known_as`]): not the list's while a save that
    /// moved isn't kept yet (the library refused it, say). One the library has never had isn't in it.
    kept_as: HashMap<i64, String>,
    /// Reading again the saves whose "muted" sample marks were lost ([`song_writes::to_mend`]).
    mend: Mend,
    /// How many plugin measures had been kept when the installed plugins were last read
    /// ([`plugin_writes::measures_kept`]).
    measures_seen: u64,
    /// When a look again at which plugins are installed that failed may be tried again ([`REFUSED_AGAIN_AFTER`]).
    recheck_after: Option<Instant>,
    /// How many scans had changed the Sounds library when the samples marked missing were last looked for
    /// ([`crate::sound_scan::sounds_changed`]), and when a look that failed may be tried again.
    sounds_seen: u64,
    samples_after: Option<Instant>,
    /// The songs put off the Dust off card, by key and newest save, with when they may come back
    /// ([`mo_library::dust_off`]).
    later: Vec<PutOff>,
    /// The saves whose time in FL Studio has been looked for in the library ([`Live::learn_minutes`]).
    minutes_asked: HashSet<i64>,
    /// Each song's bounces, by its key, as last looked for ([`Live::set_all_bounces`]).
    bounces: HashMap<String, Vec<crate::bounces::Bounce>>,
    /// Each song's newest save's shape, by the save's id, as read ([`Live::learn_shapes`], [`Live::set_shapes`]).
    shapes: HashMap<i64, crate::board::KeptShape>,
    /// The saves whose kept shape has been looked for in the library ([`Live::learn_shapes`]).
    shapes_asked: HashSet<i64>,
    /// The saves whose stage guess you put away, as `(id, time)` ([`mo_library::stage::not_now`]).
    not_now: HashSet<(i64, i64)>,
    /// The saves handed out to be read for their shape, as `(id, time, size)` ([`Live::shapes_to_read`]): one whose
    /// file couldn't be read isn't asked for again until it changes, or the app starts again.
    shapes_tried: HashSet<(i64, i64, i64)>,
    /// When the note that the muted samples are mended, refused, may be tried again ([`REFUSED_AGAIN_AFTER`]).
    note_after: Option<Instant>,
    /// Folders found away as saves in them waited to be read again, by key, and when ([`AWAY_AGAIN_AFTER`]).
    away: HashMap<String, Instant>,
    /// Whether the log has said that songs.db has some saves under other ids by now ([`Live::give`]): once a run.
    said_renumbered: bool,
    /// Unchanged saves to read again because a plugin marked installed in them isn't found now
    /// ([`plugin_writes::Rechecked::to_read`], review P-2): their own read says whether it's missing.
    reread: HashSet<i64>,
    /// Those read again, to take off the library's note once they're kept ([`plugin_writes::read_again_kept`]).
    reread_put: HashSet<i64>,
    /// Notes that a song is shown from a save that moved before the library had it ([`Batch::moved_notes`], review
    /// SS-1): kept with the next batch.
    moved_notes: Vec<(String, String)>,
    /// What you said of which saves are one song, gone with saves that moved ([`Batch::choices`]): kept with the next
    /// batch.
    moved_choices: ChoiceRows,
    /// The saves that moved to a song's key from one you've said something of, by the key they have now: a folder's
    /// files can move in several batches, and what you said goes with the last.
    moved_in: HashMap<String, HashSet<i64>>,
    /// The old C# app's fixed copies its Keep or Delete never answered ([`Listed`]): the library has them, and the list
    /// leaves them out, however they're found.
    pending: mo_library::PathSet,
    /// The app's note of the "(fixed)" projects Space's Fix wrote ([`Live::with_fix_note`]); none in tests.
    fix_note: Option<PathBuf>,
    /// The "(fixed)" projects found that are still as Fix left them, by key ([`case::key`]): left out until you save in
    /// one, or Free the space sends its song's copies away ([`Live::still_as_fixed`]).
    as_fixed: HashMap<String, String>,
    /// How many times Free the space had marked a fixed project when those were last looked at
    /// ([`space_fix_note::marks_made`]).
    marks_seen: u64,
    /// Whether this run's walk of every project folder ended ([`Live::catch_up`]).
    walked: bool,
    /// The listed saves songs.db hasn't got as they are now, by key ([`case::key`]) ([`caught_up`]).
    lacks: HashMap<String, Lacks>,
    /// Whether songs.db was found damaged as something was kept in it ([`Live::keep`]).
    damaged: bool,
    /// Set as the app closes ([`Live::stopper`]): a walk of the project folders, or a batch of saves being read, stops
    /// part way (review SS-3).
    stop: Arc<AtomicBool>,
    /// The folder links in the project folders, as the walks found them ([`Live::links`]).
    links: Vec<String>,
    /// Where each project folder and folder link really is, by its path, as the last walk of it found it
    /// ([`Found::places`]).
    places: HashMap<String, String>,
}

/// Why songs.db hasn't got a save as it is now ([`Live::lacks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lacks {
    /// The library wouldn't take it ([`Kept::not_kept`]).
    Refused,
    /// Its file couldn't be opened, each time it was tried: another program holds it, or the app may not read it.
    Unread,
}

/// Where reading again the saves whose "muted" sample marks were lost is (review finding A-1): looked for once a start,
/// at the catch-up, read with it, and noted in the library once they're all read again and kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Mend {
    /// Not looked for yet this time.
    #[default]
    NotLooked,
    /// The saves still to be read again (by id, unchanged or not); those that couldn't be read this time (in a folder
    /// that couldn't be read, on a drive that's away): noted as owed, and only they are read again at the next start
    /// (review finding G-1; for the Bitwig saves, the whole-app review of 19 Nov: one not read again can't say which
    /// projects' samples it uses); and those read again: one of them the library then won't take is owed too, not every
    /// save read again at the next start. One that's only not on the list, or in no project folder now, isn't owed for
    /// it ([`Live::settle_owed`]).
    Reading { ids: HashSet<i64>, owed: HashSet<i64>, read: HashSet<i64> },
    /// Nothing (more) to do this time.
    Done,
}

impl Mend {
    fn has(&self, id: i64) -> bool {
        matches!(self, Mend::Reading { ids, .. } if ids.contains(&id))
    }

    /// `id` was read again (`read`), or couldn't be.
    fn tried(&mut self, id: i64, read: bool) {
        if let Mend::Reading { ids, owed, read: done } = self
            && ids.remove(&id)
        {
            if read {
                done.insert(id)
            } else {
                owed.insert(id)
            };
        }
    }

    /// Every save has been read again and kept, or couldn't be read: to be noted with the next batch, with those owed
    /// ([`Mend::owed`]).
    fn to_note(&self) -> bool {
        matches!(self, Mend::Reading { ids, .. } if ids.is_empty())
    }

    /// The saves that couldn't be read this time, by id, in order.
    fn owed(&self) -> Vec<i64> {
        let Mend::Reading { owed, .. } = self else { return Vec::new() };
        let mut owed: Vec<i64> = owed.iter().copied().collect();
        owed.sort_unstable();
        owed
    }
}

/// What [`Live::update`] did, for its card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Updated {
    /// The saves read again or for the first time, by name.
    pub read: Vec<String>,
    /// How many of [`Updated::read`] were new to the list.
    pub new: usize,
    /// Whether this was the first look at a folder (one just added, or a new library's): saves it found are "found",
    /// not "updated". A new save the watch sees later (Save new version) is still an update.
    pub first_look: bool,
    /// The saves found in a new folder, or under a new name in their own, by name.
    pub moved: Vec<String>,
    /// How many of [`Updated::moved`] are in the folder they were in: their file was renamed.
    pub renamed: usize,
    /// How many saves' files have gone (moved somewhere the app doesn't watch, or deleted).
    pub gone: usize,
    /// How many unchanged saves were read again for their "muted" sample marks ([`song_writes::to_mend`]): kept, but
    /// not on the card.
    pub mended: usize,
    /// How many saves' count of missing plugins changed when their plugins were looked at again
    /// ([`plugin_writes::recheck_installed`]): kept already, not on the card.
    pub rechecked: usize,
    /// How many saves made for trying the app out were read, found moved or found gone ([`Listed::follows`]): kept,
    /// but never on the card, as the list doesn't show them.
    pub quiet: usize,
    /// Whether it stopped part way as the app closed ([`Live::stopper`]): what's left is read at the next start.
    pub stopped: bool,
}

impl Updated {
    /// This and `more` together.
    pub fn and(mut self, more: Updated) -> Updated {
        self.read.extend(more.read);
        self.new += more.new;
        self.first_look |= more.first_look;
        self.moved.extend(more.moved);
        self.renamed += more.renamed;
        self.gone += more.gone;
        self.mended += more.mended;
        self.rechecked += more.rechecked;
        self.quiet += more.quiet;
        self.stopped |= more.stopped;
        self
    }

    pub fn is_empty(&self) -> bool {
        !self.for_card() && self.mended == 0 && self.rechecked == 0 && self.quiet == 0
    }

    /// Whether there's anything to say on the card: a save read, moved or gone.
    pub fn for_card(&self) -> bool {
        !self.read.is_empty() || !self.moved.is_empty() || self.gone > 0
    }

    /// The card's title and line, as the C# app words them: "Updated Night Drive_15", "Saved in its folder, so the
    /// app read it again".
    pub fn card(&self) -> (String, String) {
        let (r, m, g) = (self.read.len(), self.moved.len(), self.gone);
        // A first look at a folder that only found saves new to the list: found, not "updated".
        if self.first_look && r > 0 && self.new == r && m == 0 && g == 0 {
            let title = match (r, self.read.first()) {
                (1, Some(name)) => format!("Found {name}"),
                (n, _) => format!("Found {} projects", mo_library::songs::thousands(n)),
            };
            let line = if r == 1 { "New in your project folders" } else { "New in your project folders, now listed" };
            return (title, line.to_owned());
        }
        let title = match (r + m + g, self.read.first().or(self.moved.first())) {
            (1, Some(name)) => format!("Updated {name}"),
            (1, None) => "Updated 1 project".to_owned(),
            (n, _) => format!("Updated {n} projects"),
        };
        let line = match (r, m, g) {
            (1, 0, 0) => "Saved in its folder, so the app read it again".to_owned(),
            (_, 0, 0) => "Saved in their folders, so the app read them again".to_owned(),
            (0, 1, 0) if self.renamed == 1 => "Found under its new name".to_owned(),
            (0, 1, 0) => "Found in its new folder".to_owned(),
            (0, 0, 1) => "Missing: moved or deleted".to_owned(),
            _ => [(r, "saved"), (m - self.renamed.min(m), "moved"), (self.renamed, "renamed"), (g, "missing")]
                .iter()
                .filter(|(n, _)| *n > 0)
                .map(|(n, what)| format!("{n} {what}"))
                .collect::<Vec<_>>()
                .join(", "),
        };
        (title, line)
    }
}

/// Whether `path` is in the export folder `export` (Open in Bitwig's copies): the Songs list leaves them out, even when
/// the folder is inside a project folder. A folder changed in Settings counts from the next start.
fn in_export(path: &str, export: Option<&str>) -> bool {
    export.is_some_and(|e| scan::is_inside(path, e))
}

/// Whether the list follows a save at `path` by where it is: not in a folder the scan leaves out, and not one of Open
/// in Bitwig's copies in the export folder (`export`). The list as it's loaded ([`Listed::follows`]) and every save
/// found later ([`Live::update`]) go by it, so neither lets in what the other leaves out.
fn followed(path: &str, roots: &[String], export: Option<&str>) -> bool {
    !scan::is_ignored(path, roots) && !in_export(path, export)
}

/// Whether a save at `path` was made for trying the app out ([`songs::made_for_tests`]: "MO Recipe 02 notes"), by its
/// name as the library has it: the file's name without its extension.
fn made_for_tests(path: &str) -> bool {
    songs::made_for_tests(paths::stem(paths::file_name(path)))
}

/// Whether the app's own songs.db has every save there is as it is now, so it can say which saves use a file or a
/// plugin: every project folder has been walked this run, and what was found is kept there. A save made while the app
/// was closed isn't in it before then. If not, why, for a card (no capital, no full stop): Free the space and Clean up
/// send nothing to the Recycle Bin then (rule 2). Ask it before the library is opened, as it may get there meanwhile.
pub fn caught_up() -> Result<(), String> {
    let now = CAUGHT_UP.lock().unwrap_or_else(PoisonError::into_inner);
    now.clone().unwrap_or_else(|| Err(STILL_LOOKING.to_owned()))
}

/// How many of the saves being read now have been, and of how many: none while none are. For the quick start guide's
/// last screen, as a new library's first look takes a while.
pub fn reading_now() -> Option<(usize, usize)> {
    let of = READING_OF.load(Ordering::Relaxed);
    (of > 0).then(|| (READ_SO_FAR.load(Ordering::Relaxed).min(of), of))
}

static READ_SO_FAR: AtomicUsize = AtomicUsize::new(0);
/// 0 while no saves are being read.
static READING_OF: AtomicUsize = AtomicUsize::new(0);

/// The list couldn't be made this run, as the library couldn't be read: [`caught_up`] says so from now on, rather than
/// that the app is still looking.
pub fn cant_catch_up() {
    set_caught_up(Err("the song library couldn't be read: close the app and open it again".to_owned()));
}

fn set_caught_up(now: Result<(), String>) {
    *CAUGHT_UP.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
}

/// What the page's list last said ([`Live::note_caught_up`]); none before it was made.
static CAUGHT_UP: Mutex<Option<Result<(), String>>> = Mutex::new(None);

/// Which of the saves the library keeps the Songs page lists: not the copies the old C# app's own Fix made and never
/// had an answer for (its Keep or Delete; Space's "(fixed)" projects are another thing, [`Live::still_as_fixed`]), not
/// a DAW's autosave copies the C# app's scan let in ("sly_17 (autosaved at 4h10).flp") or saves in a folder the scan
/// leaves out (a project folder inside one was taken off, FL's Backup), not Open in Bitwig's copies in the export
/// folder, and not the saves made for trying the app out ("MO Recipe…", "MO Live Test…"). The Sounds page counts the
/// songs a sound is used in from the same saves.
pub struct Listed {
    pending: mo_library::PathSet,
    roots: Vec<String>,
    export: Option<String>,
}

impl Listed {
    /// Reads what decides it. Reads `library`, so never on the window's thread.
    pub fn read(library: &Library) -> Result<Listed, LibraryError> {
        let pending = library.pending_fixes()?;
        let roots = library.roots()?;
        let export = crate::bitwig_convert::export_left_out(library)?.map(|e| e.display().to_string());
        Ok(Listed { pending, roots, export })
    }

    /// Whether the Songs page lists the save at `path`.
    pub fn has(&self, path: &str) -> bool {
        self.follows(path) && !made_for_tests(path)
    }

    /// Whether the list follows the save at `path`: [`Listed::has`], and the saves made for trying the app out too.
    /// The list reads those as they change and keeps them in the library, so what looks at what's safe to free still
    /// counts them, but never shows them ([`Songs::from_saves`]).
    pub fn follows(&self, path: &str) -> bool {
        (self.pending.is_empty() || !self.pending.contains(path)) && followed(path, &self.roots, self.export.as_deref())
    }
}

/// What a change given to a song goes to ([`Live::given_to`]).
struct Given {
    /// The saves, by id: the song's, its copies too.
    ids: Vec<i64>,
    /// The changes, in order.
    changes: Vec<Change>,
    /// The copies the song is shown from, to keep with them (review SS-1).
    keep: Vec<KeepCopy>,
}

/// The saves of `song` that `change` goes to: all of them, its copies too. Those of a song you joined to it only when
/// the change leaves its own with nothing (its stars taken off, its last tag or to-do), as theirs would show then:
/// else theirs don't show, and stay as they are for when that song is taken out again.
fn given_ids(song: &songs::Song, change: &Change, real: &RealDates) -> Vec<i64> {
    let gives = match change {
        Change::Status(status) => status != mo_library::STATUSES[0],
        Change::Rating(stars) => *stars > 0,
        Change::Favourite(on) => *on,
        Change::Key(text) | Change::Notes(text) => !text.trim().is_empty(),
        Change::AddTag(_) | Change::AddTodo(_) | Change::TickTodo { .. } => true,
        Change::RemoveTag(tag) => {
            shown_tags(song, real).iter().any(|t| song_fields::same_tag(t) != song_fields::same_tag(tag))
        }
        Change::Todos(todos) => !todos.is_empty(),
        Change::RemoveTodo { .. } => shown_todos(song, real).len() > 1,
    };
    let all = || song.saves().chain(&song.copies).map(|s| s.id);
    let own: Vec<i64> = all().filter(|id| !song.joined.contains(id)).collect();
    if gives && !own.is_empty() { own } else { all().collect() }
}

/// Of `song`'s files found in other folders too, the copy it's shown from and the file's other places, for each that
/// another of its copies would take over from once `changes` are made to them all ([`songs::shown_over`]), unless
/// `choices` notes it already ([`SongChoices::is_kept`], review SS-1). Most songs have no copies, and none; nor does a
/// copy that stays shown anyway, so nothing is kept that can be worked out (rule 23).
fn copies_to_keep(song: &songs::Song, choices: &SongChoices, changes: &[Change]) -> Vec<KeepCopy> {
    if song.copies.is_empty() {
        return Vec::new();
    }
    let after = |s: &Save| {
        let mut s = s.clone();
        for change in changes {
            change.apply(&mut s);
        }
        s
    };
    let mut keep = Vec::new();
    let all: Vec<&Save> = song.saves().chain(&song.copies).collect();
    let files = songs::file_ids(&all);
    let (of_saves, of_copies) = files.split_at(song.save_count());
    for (shown, file) in song.saves().zip(of_saves) {
        let copies: Vec<&Save> =
            song.copies.iter().zip(of_copies).filter(|(_, f)| f.is_some() && *f == file).map(|(c, _)| c).collect();
        if copies.is_empty() {
            continue;
        }
        let copy_noted = copies.iter().any(|c| choices.is_kept(&c.path));
        if !copy_noted && choices.is_kept(&shown.path) {
            continue;
        }
        let shown_after = after(shown);
        if !copy_noted && copies.iter().all(|c| songs::shown_over(&shown_after, &after(c))) {
            continue;
        }
        keep.push(KeepCopy { shown: shown.path.clone(), copies: copies.iter().map(|c| c.path.clone()).collect() });
    }
    keep
}

impl Live {
    /// Reads what the list is made from, leaving out what [`Listed`] does. Runs of saves split at the gap picked in
    /// Settings (`version_gap_months`, shared with the C# app), or at `gap_months` when none is picked.
    pub fn load(library: &Library, gap_months: u32, details: LiveDetails) -> Result<Live, LibraryError> {
        let listed = Listed::read(library)?;
        let (mut saves, source) = library.saves_and_source()?;
        // After every row of the library, the ones left out below included, so no two saves share an id.
        let next_id = saves.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        // The saves the list leaves out stay in the library.
        saves.retain(|s| listed.follows(&s.path));
        let Listed { pending, roots, export } = listed;
        let gap_months = run_gap(library.setting(RUN_GAP)?.as_deref(), gap_months);
        let is = |key: &str, value: &str| library.setting(key).map(|v| v.as_deref().map(str::trim) == Some(value));
        let asking = if is(ASK_DOUBTS, "0")? { None } else { Some(is(DOUBTS_ACROSS_FOLDERS, "1")?) };
        let kept_as = saves.iter().map(|s| (s.id, s.path.clone())).collect();
        Ok(Live {
            saves,
            choices: library.song_choices()?,
            tags: library.all_tags()?.into_iter().map(|(t, _)| t).collect(),
            gap_months,
            asking,
            roots,
            export,
            installed: library.installed()?,
            next_id,
            details,
            samples: None,
            sounds_db: None,
            retry: HashMap::new(),
            source,
            writes: None,
            to_put: BTreeSet::new(),
            to_mark: BTreeSet::new(),
            kept_as,
            mend: Mend::NotLooked,
            measures_seen: plugin_writes::measures_kept(),
            recheck_after: None,
            sounds_seen: 0,
            samples_after: None,
            note_after: None,
            away: HashMap::new(),
            said_renumbered: false,
            reread: HashSet::new(),
            reread_put: HashSet::new(),
            moved_notes: Vec::new(),
            moved_choices: ChoiceRows::default(),
            moved_in: HashMap::new(),
            pending,
            fix_note: None,
            as_fixed: HashMap::new(),
            marks_seen: space_fix_note::marks_made(),
            walked: false,
            stop: Arc::default(),
            later: mo_library::dust_off::read(library)?,
            minutes_asked: HashSet::new(),
            bounces: HashMap::new(),
            shapes: HashMap::new(),
            shapes_asked: HashSet::new(),
            not_now: mo_library::stage::not_now(library)?,
            shapes_tried: HashSet::new(),
            links: Vec::new(),
            places: HashMap::new(),
            lacks: HashMap::new(),
            damaged: false,
        })
    }

    /// Keeps what's read in `songs_db`, the library it was loaded from, once that's the app's own ([`Live::keep`]).
    pub fn with_writes(mut self, songs_db: PathBuf) -> Live {
        self.writes = Some(songs_db);
        self
    }

    /// Whether what's read is kept in the library ([`Live::with_writes`]).
    pub fn writes(&self) -> bool {
        self.writes.is_some()
    }

    /// Looks for missing samples in the Sounds library at `sounds_db` too (rule 13).
    pub fn with_sounds(mut self, sounds_db: PathBuf) -> Live {
        self.sounds_db = Some(sounds_db);
        self
    }

    /// Goes by the app's note at `note` of the "(fixed)" projects Space's Fix wrote ([`space_fix_note::file`]) to leave
    /// out the ones nothing has come of yet. Without it every "(fixed)" save is listed.
    pub fn with_fix_note(mut self, note: PathBuf) -> Live {
        self.fix_note = Some(note);
        self.let_go_of_fixed();
        self
    }

    /// Takes off the list the "(fixed)" projects that have gone as Fix wrote them: ones that were listed once Free the
    /// space marked them, then had all its copies put back, and went with Space's button for every fixed project.
    /// Nothing of yours went with one, so its song isn't left with a save that's missing. The library keeps it, marked
    /// missing; back on the disk, it's left out like any other ([`Live::still_as_fixed`]).
    fn let_go_of_fixed(&mut self) {
        let went = |s: &Save| s.file_missing && songs::is_fixed_copy(&s.name);
        let Some(note) = self.fix_note.as_ref().filter(|_| self.saves.iter().any(went)) else { return };
        let note = space_fix_note::Check::new(note);
        let mut details = self.details.lock().unwrap_or_else(PoisonError::into_inner);
        self.saves.retain(|s| {
            let goes = went(s) && note.was_as_fix_wrote(Path::new(&s.path), s.size, s.mtime);
            if goes {
                details.remove(&s.id);
            }
            !goes
        });
    }

    /// Where the list came from when it was loaded ("from the app's copy"...), for the log.
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    /// The project folders, for the folder watch.
    pub fn roots(&self) -> &[String] {
        &self.roots
    }

    /// The project folders as Settings › Folders has them now, once one was added or taken off: the next
    /// [`Live::catch_up`] walks them, so a folder added is listed this run, not from the next start. A save in a folder
    /// taken off stays on the list, as at the next start.
    pub fn set_roots(&mut self, roots: Vec<String>) {
        self.links.retain(|l| roots.iter().any(|r| scan::is_inside(l, r)));
        self.roots = roots;
    }

    /// Whether the list has no saves at all (a new library before its first look at the folders).
    pub fn is_empty(&self) -> bool {
        self.saves.is_empty()
    }

    /// Gives the song `key` `change`, as you gave it on its card (rule 14: every save of it gets it, its copies in other
    /// folders too): kept in the library ([`mo_library::song_fields::set_all_keeping`]: all of it or none) and then
    /// made to the saves held here, so the list shows what's kept. Call it on the thread that owns this list, as
    /// [`Live::update`] and [`Live::keep`] are: then no save can be read, or kept, between the two. It waits for another
    /// write to the library, up to five seconds.
    ///
    /// The song's saves are those held here now (review SG-8): a save read since the card was shown is the song's too,
    /// and one the library numbered anew is found by its new id. `save_ids`, the saves the card was shown with, are
    /// given it only when no song has that key now. A tag put on goes with the tags the card showed (review SG-1), and
    /// one taken off leaves the others the card showed on every save (review SS-2). Of a file also found in another
    /// folder, the copy the song is shown from is kept with the change (review SS-1), so the change, which goes to the
    /// copies too, can't make another copy take over.
    ///
    /// A save the library hasn't taken yet (just read, or refused) is changed here only, and is kept with the change
    /// when the library takes it. While the list isn't kept in a library of the app's own ([`Live::writes`]) the change
    /// is made here only, and lasts until the app closes.
    ///
    /// If the library can't keep it nothing is changed, here or there. What it did ([`ChangeMade`]): whether anything
    /// held here is different for it, and whether it's held here only.
    pub fn give(&mut self, key: &str, save_ids: &[i64], change: &Change) -> Result<ChangeMade, LibraryError> {
        let given = self.given_to(key, save_ids, change);
        let Given { ids: save_ids, changes, keep } =
            given.map_err(|why| LibraryError::Write { path: self.writes.clone().unwrap_or_default(), why })?;
        let held_only = if let Some(songs_db) = &self.writes {
            // By id and the path the library keeps each under: an id alone may be another save's there by now.
            let rows: Vec<SaveRow> = save_ids
                .iter()
                .filter_map(|id| self.kept_as.get(id).map(|path| SaveRow { id: *id, path: path.clone() }))
                .collect();
            let kept = song_fields::set_all_keeping(songs_db, &rows, &changes, &keep)?;
            // Saves the library has under other ids by now (another copy of the app kept them anew): changed here only,
            // and said, once a run (review SG-2). One it hasn't taken yet is kept with the change when it does.
            if !kept.unknown.is_empty() && !std::mem::replace(&mut self.said_renumbered, true) {
                crate::log::warning(
                    "Songs",
                    &format!(
                        "{} saves of the song aren't in songs.db as the list has them (another copy of the app may have \
                         kept them anew): what you gave them is shown until the app closes",
                        kept.unknown.len()
                    ),
                );
            }
            !kept.unknown.is_empty()
        } else if let Some(why) = changes.iter().find_map(|c| c.checked().err()) {
            return Err(LibraryError::Write { path: PathBuf::new(), why });
        } else {
            true
        };
        // The copy the song is shown from stays so, here too (kept in the library with the change, or, while it's held
        // here only, until the app closes).
        for k in &keep {
            self.choices.keep(&k.shown, k.copies.iter().map(String::as_str));
        }
        let mut differs = false;
        for change in &changes {
            differs |= self.gave(&save_ids, change);
        }
        // Nothing different is nothing held.
        Ok(ChangeMade { differs, held_only: held_only && differs })
    }

    /// The saves a change given to the song `key` goes to ([`Live::give`]), the changes it makes, and the copies the
    /// song is shown from: the song's saves and copies as they group now, else `save_ids`.
    ///
    /// A tag put on comes after the tags the song shows: while its newest save has none it shows an older save's, and
    /// the newest holding the new tag alone would hide them (review SG-1). A tag taken off leaves every save the other
    /// tags the song shows, so none of an older save's that it never showed can show through (review SS-2); when it
    /// was the last one shown, every tag the song's saves hold goes with it.
    ///
    /// Why it can't be given: a to-do added to a song that shows the most it can have ([`Change::has_room`]).
    fn given_to(&self, key: &str, save_ids: &[i64], change: &Change) -> Result<Given, String> {
        let real = RealDates::now();
        let grouped = songs::group_songs(&self.saves, &self.choices, &real);
        let Some(song) = grouped.iter().find(|s| s.key == key) else {
            return Ok(Given { ids: save_ids.to_vec(), changes: vec![change.clone()], keep: Vec::new() });
        };
        let ids = given_ids(song, change, &real);
        // The tags the song shows, to put on every save: not the hardware tags the newest save holds for hardware it
        // uses, which stay on it by themselves, so a save that doesn't use that hardware isn't tagged with it. One the
        // song shows from an older save goes on the newest too, or it would stop showing. One an older library holds
        // that couldn't be put on now (too long, say) stays on the save it's on.
        let held: HashSet<String> = song.latest.tags.iter().map(|t| song_fields::same_tag(t)).collect();
        let own_hardware: HashSet<String> =
            song.latest.hardware.iter().map(|h| song_fields::same_tag(h)).filter(|t| held.contains(t)).collect();
        let put_on = |tags: Vec<String>| {
            tags.into_iter()
                .filter(|t| !own_hardware.contains(&song_fields::same_tag(t)))
                .map(Change::AddTag)
                .filter(|c| c.checked().is_ok())
                .collect::<Vec<_>>()
        };
        let mut changes = Vec::new();
        match change.checked() {
            Ok(Change::AddTag(_)) => changes.extend(put_on(shown_tags(song, &real))),
            Ok(Change::RemoveTag(tag)) => {
                let others: Vec<String> =
                    shown_tags(song, &real).into_iter().filter(|t| song_fields::same_tag(t) != tag).collect();
                if others.is_empty() {
                    // Hardware tags too: one taken off isn't put back when its save is read again
                    // ([`keep_your_fields`]).
                    let held: BTreeSet<String> = song
                        .saves()
                        .chain(&song.copies)
                        .flat_map(|s| s.tags.iter().map(|t| song_fields::same_tag(t)))
                        .filter(|t| *t != tag && !t.is_empty())
                        .collect();
                    changes.extend(held.into_iter().map(Change::RemoveTag));
                } else {
                    changes.extend(put_on(others));
                }
            }
            // The list the song shows goes to every save first: one added, ticked or taken off then changes the same
            // list everywhere, whatever list the card had when it was clicked. One added only while there's room in
            // it (review SZ-2).
            Ok(todo @ (Change::AddTodo(_) | Change::TickTodo { .. } | Change::RemoveTodo { .. })) => {
                let shown = shown_todos(song, &real);
                todo.has_room(&shown)?;
                changes.push(Change::Todos(shown));
            }
            _ => {}
        }
        changes.push(change.clone());
        let keep = copies_to_keep(song, &self.choices, &changes);
        Ok(Given { ids, changes, keep })
    }

    /// Makes `change` to the saves held here, the panel's copies of them too ([`Live::give`]).
    fn gave(&mut self, save_ids: &[i64], change: &Change) -> bool {
        let mut differs = false;
        for save in self.saves.iter_mut().filter(|s| save_ids.contains(&s.id)) {
            differs |= change.apply(save);
        }
        let mut details = self.details.lock().unwrap_or_else(PoisonError::into_inner);
        for id in save_ids {
            if let Some(detail) = details.get_mut(id) {
                differs |= change.apply(&mut detail.save);
            }
        }
        // The list of every tag gains a new one at its end (the least used). One taken off stays in it until the app
        // next starts: a save the list leaves out may still have it.
        if let Ok(Change::AddTag(tag)) = change.checked()
            && !self.tags.iter().any(|t| song_fields::same_tag(t) == tag)
        {
            self.tags.push(tag);
        }
        differs
    }

    /// Keeps what you say on a song's card of which saves are one song: in the library first, then here, so the list
    /// shows what's kept. No file changes, and nothing you gave a song is lost: each save keeps its own, shown again
    /// if it's taken out. Call it as [`Live::give`] is.
    pub fn say(&mut self, say: &Say) -> Result<Said, LibraryError> {
        let rows = self.rows_for(say);
        let undo = self.choices.undo_of(&rows);
        let held_only = self.change_choices(&rows)?;
        let show = match say {
            Say::Join { into, .. } => Some(self.choices.follow(into)),
            Say::Back { save } => {
                let at = self.saves.iter().find(|s| case::eq_ignore_case(&s.path, save));
                at.map(|s| self.choices.key_of(&s.path, &s.folder, &s.daw, &s.name))
            }
            _ => None,
        };
        Ok(Said { undo, show, held_only })
    }

    /// Puts back what `undo` ([`Said::undo`]) says. Whether it's held here only, till the app closes.
    pub fn take_back(&mut self, undo: &ChoiceRows) -> Result<bool, LibraryError> {
        self.change_choices(undo)
    }

    fn change_choices(&mut self, rows: &ChoiceRows) -> Result<bool, LibraryError> {
        if rows.is_empty() {
            return Ok(false);
        }
        if let Some(songs_db) = &self.writes {
            song_fields::keep_choices(songs_db, rows)?;
        }
        self.choices.change(rows);
        // What went with saves that moved is still to be kept: this comes after it, not before.
        if !self.moved_choices.is_empty() {
            self.moved_choices.and(rows.clone());
        }
        Ok(self.writes.is_none())
    }

    /// The rows that keep what you say of the songs as they group now ([`SongChoices::rows_for`]). A song found in
    /// several folders (a copied project folder) goes by several keys, and is joined, or taken out, by all of them:
    /// its copies left behind would pull it back.
    fn rows_for(&self, say: &Say) -> ChoiceRows {
        let mut choices = self.choices.clone();
        let mut rows = ChoiceRows::default();
        let mut add = |choices: &mut SongChoices, say: &Say| {
            let more = choices.rows_for(say);
            choices.change(&more);
            rows.and(more);
        };
        let grouped = songs::group_songs(&self.saves, &self.choices, &RealDates::now());
        let of = |key: &str| grouped.iter().find(|g| g.key == key);
        match say {
            Say::Join { song, into } => {
                let from = of(song);
                // A save split off that song goes back into it, rather than being joined to it.
                let own = from.and_then(|g| g.saves().find(|s| songs::split_key(&s.path) == *song));
                if let Some(s) = own.filter(|s| choices.follow(&songs::key(&s.folder, &s.daw, &s.name)) == *into)
                    && from.is_some_and(|g| g.save_count() == 1)
                {
                    add(&mut choices, &Say::Back { save: s.path.clone() });
                } else {
                    let mut keys = vec![song.clone()];
                    let all: Vec<&Save> = from.iter().flat_map(|g| g.saves().chain(&g.copies)).collect();
                    let files = songs::file_ids(&all);
                    // A copy of a save split off goes with it by itself: its own key is the whole song's it's from.
                    let split = |s: &Save| choices.is_split(&s.path);
                    let goes =
                        |file: &Option<_>| file.is_some() && all.iter().zip(&files).any(|(s, f)| f == file && split(s));
                    let named: Vec<&Save> =
                        (all.iter().zip(&files)).filter(|(s, file)| split(s) || !goes(file)).map(|(s, _)| *s).collect();
                    for s in named {
                        let key = choices.follow(&choices.first_key(s));
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                    for song in keys {
                        add(&mut choices, &Say::Join { song, into: into.clone() });
                    }
                }
            }
            Say::Leave { song } => {
                let mut keys = vec![song.clone()];
                let with = |s: &Save| self.choices.joined_with(s);
                if let Some(g) = grouped.iter().find(|g| g.saves().any(|s| with(s).as_deref() == Some(song.as_str()))) {
                    let all: Vec<&Save> = g.saves().chain(&g.copies).collect();
                    let files = songs::file_ids(&all);
                    let came: Vec<Option<String>> = all.iter().map(|s| with(s)).collect();
                    // Until no more of its copies' songs turn up.
                    while let Some(more) = came.iter().zip(&files).find_map(|(key, file)| {
                        let key = key.as_ref().filter(|k| !keys.contains(k))?;
                        file.as_ref()?;
                        let same = |(k, f): (&Option<String>, &Option<_>)| {
                            f == file && k.as_ref().is_some_and(|k| keys.contains(k))
                        };
                        came.iter().zip(&files).any(same).then(|| key.clone())
                    }) {
                        keys.push(more);
                    }
                }
                for song in keys {
                    add(&mut choices, &Say::Leave { song });
                }
            }
            _ => add(&mut choices, say),
        }
        rows
    }

    /// The list, grouped into songs.
    pub fn songs(&self) -> Songs {
        let mut songs = Songs::from_saves(&self.saves, &self.choices, self.tags.clone(), self.gap_months, self.asking);
        songs.set_later(&self.later);
        songs.set_bounces(&self.bounces);
        songs.set_shapes(&self.shapes);
        songs.not_now.clone_from(&self.not_now);
        songs
    }

    /// Each song's newest save by its file's time, for the stage guess and the song's sketch.
    fn newest_with_shape(&self) -> Vec<&Save> {
        let real = RealDates::now();
        let newest: HashSet<i64> = songs::group_songs(&self.saves, &self.choices, &real)
            .iter()
            .map(|song| crate::board::newest(song).id)
            .collect();
        self.saves
            .iter()
            .filter(|s| newest.contains(&s.id) && crate::board::has_shape(&s.daw) && !s.file_missing)
            .collect()
    }

    /// Finds in `library` the shapes kept for each song's newest save not looked for yet ([`mo_library::stage`]), so
    /// they aren't read from their files again. Call it on the page's thread, after the list is on show. Whether any
    /// was found.
    pub fn learn_shapes(&mut self, library: &Library) -> Result<bool, LibraryError> {
        let asking: Vec<(i64, i64, i64)> = self
            .newest_with_shape()
            .into_iter()
            .filter(|s| !self.shapes.contains_key(&s.id) && !self.shapes_asked.contains(&s.id))
            .map(|s| (s.id, s.mtime, s.size))
            .collect();
        let ids: Vec<i64> = asking.iter().map(|a| a.0).collect();
        self.shapes_asked.extend(&ids);
        let mut found = library.shapes(&ids)?;
        let any = !found.is_empty();
        // The library only gives a shape that's of the save's file as it has it, and the list is the library's as
        // it was loaded: the same file.
        for (id, mtime, size) in asking {
            if let Some(found) = found.remove(&id) {
                self.shapes.insert(id, crate::board::KeptShape { mtime, size, found });
            }
        }
        Ok(any)
    }

    /// The songs' newest saves whose shape is still to be read from their files: none read yet, or only from the file
    /// as it was before. Each is handed out once while its file stays the same (one that can't be read waits for the
    /// next start), and none in a folder found away just now (a drive or network place gone can take seconds a look).
    pub fn shapes_to_read(&mut self) -> Vec<crate::board::ToRead> {
        let list: Vec<crate::board::ToRead> = self
            .newest_with_shape()
            .into_iter()
            .filter(|s| self.shapes.get(&s.id).is_none_or(|k| k.mtime != s.mtime || k.size != s.size))
            .filter(|s| !self.shapes_tried.contains(&(s.id, s.mtime, s.size)))
            .filter(|s| !self.away.contains_key(&folder_key(&s.path)))
            .map(|s| crate::board::ToRead { id: s.id, path: s.path.clone(), mtime: s.mtime, size: s.size })
            .collect();
        self.shapes_tried.extend(list.iter().map(|t| (t.id, t.mtime, t.size)));
        list
    }

    /// Shapes just read from their files ([`crate::board::read_shapes`]): kept for the lists made from here, and in
    /// the library when it's the app's own. Says whether the songs' guesses may have changed.
    pub fn set_shapes(&mut self, read: Vec<mo_library::song_writes::ShapeRead>) -> Result<bool, LibraryError> {
        let kept = match &self.writes {
            Some(songs_db) => mo_library::song_writes::keep_shapes(songs_db, &read).map(|_| ()),
            None => Ok(()),
        };
        let changed = !read.is_empty();
        for r in read {
            self.shapes.insert(r.id, crate::board::KeptShape { mtime: r.mtime, size: r.size, found: r.found });
        }
        kept.map(|()| changed)
    }

    /// The shape kept for save `id`, while the save's file is still as it was read (`mtime`, `size`).
    pub fn shape_of(&self, id: i64, mtime: i64, size: i64) -> Option<mo_formats::shape::Shape> {
        self.shapes.get(&id).filter(|k| k.mtime == mtime && k.size == size)?.found.shape.clone()
    }

    /// Puts away the stage guess made from save `id` as it is at `mtime` ("not for this save"): kept in the library
    /// when it's the app's own, else until the app closes.
    /// Whether it's held here only, till the app closes.
    pub fn put_away(&mut self, id: i64, mtime: i64) -> Result<bool, LibraryError> {
        if let Some(songs_db) = &self.writes {
            mo_library::stage::put_away(songs_db, id, mtime)?;
        }
        self.not_now.retain(|(i, _)| *i != id);
        self.not_now.insert((id, mtime));
        Ok(self.writes.is_none())
    }

    /// Finds in `library` how long FL Studio has had each song's newest FL save open (its kept details), for those
    /// not looked for yet: a save read since has it from its file. Reads each one's details, so call it on the page's
    /// thread, after the list is on show. Whether any was found.
    pub fn learn_minutes(&mut self, library: &Library) -> Result<bool, LibraryError> {
        let real = RealDates::now();
        let ids: Vec<i64> = songs::group_songs(&self.saves, &self.choices, &real)
            .iter()
            .filter_map(|song| song.saves().filter(|s| s.daw == "FL Studio").max_by_key(|s| s.mtime))
            .filter(|s| s.minutes_spent.is_none() && !self.minutes_asked.contains(&s.id))
            .map(|s| s.id)
            .collect();
        self.minutes_asked.extend(&ids);
        let found = library.minutes_spent(&ids)?;
        for save in &mut self.saves {
            if let Some(m) = found.get(&save.id) {
                save.minutes_spent = Some(*m);
            }
        }
        Ok(!found.is_empty())
    }

    /// Every song's bounces, as [`crate::bounces::find`] found them (on a thread of its own: it lists folders). Whether
    /// what was found changed.
    pub fn set_all_bounces(&mut self, found: HashMap<String, Vec<crate::bounces::Bounce>>) -> bool {
        let changed = found != self.bounces;
        self.bounces = found;
        changed
    }

    /// The bounces of the song `key` as they were found just now (its card opened): kept for the lists made from here.
    pub fn set_bounces(&mut self, key: &str, found: Vec<crate::bounces::Bounce>) {
        if found.is_empty() {
            self.bounces.remove(key);
        } else {
            self.bounces.insert(key.to_owned(), found);
        }
    }

    /// Puts the song `key` off the Dust off card for about three months ([`crate::songs::NOT_NOW_DAYS`]): kept in the
    /// library when it's the app's own, else until the app closes. Its newest save is kept with it, so it stays off
    /// when its key changes (the 26 Nov review's SZ-4). Whether it's held here only, till the app closes.
    pub fn put_off(&mut self, key: &str) -> Result<bool, LibraryError> {
        let now = chrono::Local::now().timestamp();
        let until = now + crate::songs::NOT_NOW_DAYS * 86_400;
        let real = RealDates::now();
        let save =
            songs::group_songs(&self.saves, &self.choices, &real).iter().find(|s| s.key == key).map(|s| s.latest.id);
        let off = PutOff { key: key.to_owned(), save, until };
        if let Some(songs_db) = &self.writes {
            mo_library::dust_off::put_off(songs_db, &off, now)?;
        }
        self.later.retain(|o| o.until > now && o.key != off.key && (off.save.is_none() || o.save != off.save));
        self.later.push(off);
        Ok(self.writes.is_none())
    }

    /// The saves whose read failed last time, to read again a moment later; None when there are none.
    /// Also Some (with nothing in it) when the Plugins page measured your plugins since the last look, so
    /// [`Live::update`] looks again at which are installed while no project file changes (review G-3); and when Free
    /// the space marked a fixed project, which is then the one that plays, though its file didn't change.
    pub fn retries(&mut self) -> Option<Changes> {
        let files: Vec<String> = self.retry.keys().cloned().collect();
        (!files.is_empty()
            || (self.measures_seen != plugin_writes::measures_kept() && !self.recheck_waits())
            || self.samples_due()
            || self.fixed_due())
        .then_some(Changes { files, ..Changes::default() })
    }

    /// Whether a Sounds scan changed the library since the samples marked missing were last looked for, and a look
    /// that failed isn't waiting.
    fn samples_due(&self) -> bool {
        self.sounds_seen != crate::sound_scan::sounds_changed()
            && self.samples_after.is_none_or(|at| Instant::now() >= at)
    }

    /// Whether Free the space marked a fixed project since the ones left out were last looked at.
    fn fixed_due(&self) -> bool {
        !self.as_fixed.is_empty() && self.marks_seen != space_fix_note::marks_made()
    }

    /// Whether the save at `path` is a "(fixed)" project just as Space's Fix wrote it, its save beside it: exactly what
    /// Space's button for every fixed project would send to the Recycle Bin. The list leaves such a one out, so the
    /// song still opens the save you know, and clearing them away leaves no missing saves behind; what it uses, its
    /// save uses too, or it's an original outside every project. It's a save like any other from the moment you save in
    /// it, or Free the space sends its song's copies away and it's the one that plays. So is one the note can't answer
    /// for (its save gone, the note damaged): listed, never lost sight of (rule 2).
    fn still_as_fixed(path: &str, note: &space_fix_note::Check) -> bool {
        mo_space::bitwig::still_as_fixed(Path::new(path), &|p, meta| note.as_fix_left(p, meta))
    }

    /// Notes whether the library has every save there is ([`caught_up`]): after each batch taken in, and once it's kept.
    fn note_caught_up(&mut self) {
        // One that has gone, or isn't listed any more, uses nothing.
        if !self.lacks.is_empty() {
            let there: HashSet<String> =
                self.saves.iter().filter(|s| !s.file_missing).map(|s| case::key(&s.path)).collect();
            self.lacks.retain(|path, _| there.contains(path));
        }
        set_caught_up(self.library_has_all());
    }

    /// [`caught_up`], of this list.
    fn library_has_all(&self) -> Result<(), String> {
        if !self.walked {
            return Err(STILL_LOOKING.to_owned());
        }
        if self.writes.is_none() {
            return Err(
                "the app isn't keeping your songs in a song library of its own this time, so what your newest \
                        saves use isn't known"
                    .to_owned(),
            );
        }
        if self.damaged {
            return Err("the song library is damaged: close the app and open it again".to_owned());
        }
        // Found and not kept yet, or tried again in a moment (still being written, or locked).
        if !self.to_put.is_empty() || !self.to_mark.is_empty() || !self.retry.is_empty() {
            return Err(STILL_LOOKING.to_owned());
        }
        if self.lacks.is_empty() {
            return Ok(());
        }
        let Some(one) = self.saves.iter().find(|s| self.lacks.contains_key(&case::key(&s.path))) else {
            return Ok(());
        };
        let one = paths::file_name(&one.path);
        Err(match self.lacks.len() {
            1 => format!(
                "the song library doesn't have {one} as it is now: the log says why, and it's tried again when the app \
                 next starts"
            ),
            n => format!(
                "the song library doesn't have {n} of your saves as they are now, {one} among them: the log says why, \
                 and they're tried again when the app next starts"
            ),
        })
    }

    /// Whether a look again at which plugins are installed failed a moment ago, so it waits a while.
    fn recheck_waits(&self) -> bool {
        self.recheck_after.is_some_and(|at| Instant::now() < at)
    }

    /// The switch that stops [`Live::catch_up`] and [`Live::update`] part way, set as the app closes: what you gave
    /// songs on their cards waits behind them, and would be lost if the app ended first (review SS-3). A folder or a
    /// save being read is finished first; nothing more is read, and what's left is read at the next start. Never set
    /// back.
    pub fn stopper(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Walks every project folder once, as the C# app's scan did at its start: saves made or changed while the app was
    /// closed are read, and ones whose file has gone are marked missing. Only what differs from the library (by size
    /// and date) is read. Asks the disk, so never on the window's thread.
    ///
    /// The first time, saves whose "muted" sample marks the app lost are read again too, unchanged or not
    /// ([`song_writes::to_mend`]); once they're kept, the library notes it ([`Live::keep`]) and they aren't read again.
    ///
    /// As the app closes it stops part way ([`Live::stopper`]), and the next start's catch-up does it all again.
    pub fn catch_up(&mut self) -> Updated {
        if self.stopping() {
            return Updated { stopped: true, ..Updated::default() };
        }
        self.look_for_mends();
        let rechecked = self.recheck_installed();
        let roots = self.roots.clone();
        if roots.is_empty() && !matches!(self.mend, Mend::Reading { .. }) {
            self.walked = true;
            self.note_caught_up();
            return Updated { rechecked: rechecked + self.recheck_samples(), ..Updated::default() };
        }
        let files = self.mends_outside();
        let mut done = self.update(&Changes { files, overflowed: roots, ..Changes::default() });
        done.rechecked += rechecked;
        // The saves still to mend that it didn't get to aren't taken off.
        if done.stopped {
            return done;
        }
        self.walked = true;
        self.note_caught_up();
        // Samples marked missing, looked for again when the Sounds library changed since the last look (a folder
        // added and scanned, in this run or an earlier one): after the walk, so new and changed saves list first.
        done.rechecked += self.recheck_samples();
        // One the walk didn't find (gone, so marked missing, or outside the project folders now) can't be read again
        // now: owed, until it's looked for on its own below. Only those waiting to be tried again are still to come.
        // One in a folder that couldn't be read is owed already ([`Live::walk`]).
        if let Mend::Reading { ids, owed, .. } = &mut self.mend {
            let waiting: HashSet<String> = self.retry.keys().map(|p| case::key(p)).collect();
            let waiting: HashSet<i64> =
                self.saves.iter().filter(|s| waiting.contains(&case::key(&s.path))).map(|s| s.id).collect();
            owed.extend(ids.iter().filter(|id| !waiting.contains(id)));
            ids.retain(|id| waiting.contains(id));
        }
        done.mended += self.settle_owed();
        done
    }

    /// The listed saves to mend that are in no project folder now (its folder was taken off, say) and whose file is
    /// still there: the walk passes them by, so they're handed over by name, and read like any other.
    fn mends_outside(&self) -> Vec<String> {
        let Mend::Reading { ids, .. } = &self.mend else { return Vec::new() };
        let inside = scan::Inside::new(&self.roots);
        let mut look = Whereabouts::default();
        self.saves
            .iter()
            .filter(|s| ids.contains(&s.id) && !inside.holds(&s.path))
            .filter(|s| !self.stopping() && look.at(&s.path) == Whereabout::There)
            .map(|s| s.path.clone())
            .collect()
    }

    /// Looks for each save still owed a read ([`Mend::Reading`]) by its own path, and takes it off when there's nothing
    /// to wait for, so one that never can be read again isn't owed for ever, keeping Free the space from what it may
    /// use (the Dec 2026 review's second look, FLBW#0): one that's gone from a drive that's here (as Free the space
    /// takes it), one the list leaves out (an autosave copy, one in the export folder), read here and kept, and one on
    /// a drive that's away when the list has the same file under another drive letter, read again. Any other stays
    /// owed. Says how many were read.
    fn settle_owed(&mut self) -> usize {
        let Mend::Reading { ids, owed, .. } = &self.mend else { return 0 };
        let Some(songs_db) = self.writes.clone() else { return 0 };
        if owed.is_empty() || self.stopping() {
            return 0;
        }
        let listed: HashMap<i64, &Save> = self.saves.iter().map(|s| (s.id, s)).collect();
        let left_out: HashMap<i64, Save> = if owed.iter().all(|id| listed.contains_key(id)) {
            HashMap::new()
        } else {
            match Library::open_read_only(&songs_db).and_then(|l| l.saves()) {
                Ok(all) => all.into_iter().filter(|s| owed.contains(&s.id)).map(|s| (s.id, s)).collect(),
                Err(e) => {
                    crate::log::warning("Songs", &format!("{e}; some saves to read again are read at the next start"));
                    return 0;
                }
            }
        };
        // The saves read again already, by their file's path without its drive letter, its size and its time.
        let same = |s: &Save| (mo_library::plugins::sample_key(&s.path), s.size, s.mtime);
        let read_again: HashSet<(String, i64, i64)> = self
            .saves
            .iter()
            .filter(|s| !s.file_missing && s.error.is_none() && !ids.contains(&s.id) && !owed.contains(&s.id))
            .map(same)
            .collect();
        // A project folder that isn't there now is waited for, as in the walk.
        let away: Vec<&String> = self.roots.iter().filter(|r| !Path::new(r.as_str()).is_dir()).collect();
        let mut look = Whereabouts::default();
        let (mut settled, mut to_read) = (Vec::new(), Vec::new());
        for id in owed {
            if self.stopping() {
                return 0;
            }
            let Some(save) = listed.get(id).copied().or_else(|| left_out.get(id)) else { continue };
            if away.iter().any(|r| scan::is_inside(&save.path, r)) {
                continue;
            }
            match look.at(&save.path) {
                Whereabout::Gone => settled.push(*id),
                Whereabout::Away if read_again.contains(&same(save)) => settled.push(*id),
                Whereabout::There if !listed.contains_key(id) => to_read.push(save.clone()),
                Whereabout::There | Whereabout::Away => {}
            }
        }
        let read = self.read_left_out(&songs_db, &to_read);
        if let Mend::Reading { owed, .. } = &mut self.mend {
            for id in settled.iter().chain(&read) {
                owed.remove(id);
            }
        }
        read.len()
    }

    /// Reads again `saves`, which the library has and the list leaves out, and keeps them as they are in the library:
    /// they stay off the list. Says which were kept, by id.
    fn read_left_out(&mut self, songs_db: &Path, saves: &[Save]) -> Vec<i64> {
        let mut read = Vec::new();
        if saves.is_empty() {
            return read;
        }
        let samples = self.sample_locator();
        let (installed, stop) = (&self.installed, &*self.stop);
        // A few at a time: their details are only held until they're kept.
        for some in saves.chunks(64) {
            let put: Vec<Put> = on_pool(|| {
                some.par_iter()
                    .filter_map(|old| {
                        if stop.load(Ordering::Relaxed) {
                            return None;
                        }
                        let mut detail = read_save(&old.path, installed, &samples)?;
                        if detail.save.error.is_some() {
                            return None;
                        }
                        keep_your_fields(&mut detail.save, old);
                        detail.save.id = old.id;
                        Some(Put { detail, known_as: Some(old.path.clone()) })
                    })
                    .collect()
            });
            if put.is_empty() {
                continue;
            }
            let ids: Vec<(i64, String)> = put.iter().map(|p| (p.detail.save.id, p.detail.save.path.clone())).collect();
            match one_by_one(songs_db, Batch { put, ..Batch::default() }) {
                Ok(kept) => {
                    let refused: HashSet<&String> = kept.not_kept.iter().map(|(path, _)| path).collect();
                    read.extend(ids.iter().filter(|(_, path)| !refused.contains(path)).map(|(id, _)| *id));
                }
                Err(e) => {
                    crate::log::warning("Songs", &format!("{e}; some saves to read again are read at the next start"));
                    break;
                }
            }
        }
        read
    }

    /// Looks again at whether every save's plugins are installed, when the installed plugins or the rules changed
    /// since the last look ([`plugin_writes::recheck_installed`]), and shows the new counts; says how many saves
    /// changed. Saves read from now on use the installed plugins as they are now. A look that fails is tried again a
    /// minute later ([`REFUSED_AGAIN_AFTER`]), or at the next start.
    fn recheck_installed(&mut self) -> usize {
        // Taken before the look, so a measure kept meanwhile is looked at next time; only kept once the look worked,
        // so one that failed is tried again.
        let measures = plugin_writes::measures_kept();
        let Some(songs_db) = &self.writes else {
            self.measures_seen = measures;
            return 0;
        };
        if self.recheck_waits() {
            return 0;
        }
        let r = match plugin_writes::recheck_installed(songs_db) {
            Ok(r) => {
                self.measures_seen = measures;
                self.recheck_after = None;
                r
            }
            Err(e) => {
                crate::log::warning(
                    "Songs",
                    &format!("{e}; which plugins are installed is looked at again in a minute"),
                );
                self.recheck_after = Some(Instant::now() + REFUSED_AGAIN_AFTER);
                return 0;
            }
        };
        if r.looked {
            crate::log::info(
                "Songs",
                &format!(
                    "Looked again at which plugins are installed: {} saves' missing plugins changed",
                    r.missing.len()
                ),
            );
        }
        self.installed = r.installed;
        if !r.to_read.is_empty() {
            let listed: HashSet<i64> = self.saves.iter().map(|s| s.id).collect();
            let before = self.reread.len();
            self.reread.extend(r.to_read.into_iter().filter(|id| listed.contains(id)));
            crate::log::info(
                "Songs",
                &format!(
                    "{} saves name a plugin that isn't found by its name or file now: read again to see if it's missing",
                    self.reread.len() - before
                ),
            );
        }
        let mut missing: HashMap<i64, u32> = r.missing.into_iter().collect();
        if r.looked {
            // Saves read but not kept yet were read against the installed plugins as they were: judged again too, so
            // keeping them doesn't put the old marks back.
            let mut held = self.details.lock().unwrap_or_else(PoisonError::into_inner);
            for d in held.values_mut() {
                let mut read_again = false;
                for p in d.plugins.iter_mut() {
                    let named = PluginRef {
                        name: p.name.clone(),
                        vendor: p.vendor.clone(),
                        kind: p.kind,
                        format: p.format.clone(),
                        path: p.path.clone(),
                        ..PluginRef::default()
                    };
                    let has = self.installed.has(&named);
                    if !p.installed {
                        p.installed = has;
                    } else if !has {
                        // Found by an id it no longer has, perhaps: its own read judges it again (review P-2).
                        read_again = true;
                    }
                }
                if read_again {
                    self.reread.insert(d.save.id);
                }
                let now = u32::try_from(d.plugins.iter().filter(|p| !p.installed).count()).unwrap_or(u32::MAX);
                if now != d.save.missing_plugins {
                    d.save.missing_plugins = now;
                    missing.insert(d.save.id, now);
                }
            }
        }
        let mut changed = 0;
        for s in &mut self.saves {
            if let Some(&n) = missing.get(&s.id) {
                s.missing_plugins = n;
                changed += 1;
            }
        }
        changed
    }

    /// Looks again for the samples marked missing, when the Sounds library has changed since the last look
    /// ([`sample_writes::recheck_found`]): a sample folder added in Settings and scanned may hold them, and a save is
    /// only read again when its file changes. Only the Sounds library is asked (it's all that changed since each
    /// sample was looked for), read only when there's a change and something missing. Shows the new counts; says how
    /// many saves changed. A look that fails (a library busy just then) is tried again a minute later, or at the next
    /// start.
    fn recheck_samples(&mut self) -> usize {
        // Taken before the look, so a scan that ends meanwhile is looked at next time.
        let seen = crate::sound_scan::sounds_changed();
        let (Some(songs_db), Some(sounds_db)) = (self.writes.clone(), self.sounds_db.clone()) else {
            self.sounds_seen = seen;
            return 0;
        };
        // The app's own sound library, whichever file the list was given when it loaded (the old app's, before the
        // app's own was made): its stamp and its sounds come from the same file.
        let own = mo_sounds::compact::copy_of(&sounds_db);
        let own = if sounds_db.file_name() == own.file_name() { sounds_db } else { own };
        let refused = |this: &mut Live, why: String| {
            crate::log::warning("Songs", &format!("{why}; the missing samples are looked for again in a minute"));
            this.samples_after = Some(Instant::now() + REFUSED_AGAIN_AFTER);
            0
        };
        let stamp = match mo_sounds::compact::grow::sounds_stamp(&own) {
            Ok(Some(stamp)) => stamp,
            // No sound library of the app's own: the old app's has nothing new to add.
            Ok(None) => {
                self.sounds_seen = seen;
                return 0;
            }
            Err(e) => return refused(self, format!("Couldn't read the Sounds library: {e}")),
        };
        let began = Instant::now();
        let stop = self.stop.clone();
        // Read only when it's needed, and fresh: the read [`crate::sound_library::shared`] keeps for a minute may be
        // from before the scan. One that couldn't read every sound isn't taken as the answer.
        let judge = || {
            let library = crate::sound_library::read_now(&own);
            if library.is_complete() {
                Ok(move |sample: &str, _project: &str| library.has_sample(sample))
            } else {
                Err("the Sounds library couldn't be read whole just now".to_owned())
            }
        };
        let r =
            on_bulk_pool(|| sample_writes::recheck_found(&songs_db, &stamp, judge, || stop.load(Ordering::Relaxed)));
        let r = match r {
            Ok(r) => r,
            Err(e) => return refused(self, e.to_string()),
        };
        self.sounds_seen = seen;
        self.samples_after = None;
        if !r.looked {
            return 0;
        }
        // The locator read before has the Sounds library as it was: the next save read takes a new one.
        self.samples = None;
        crate::log::info(
            "Songs",
            &format!(
                "Looked again for {} samples marked missing, as the Sounds library changed: {} found now, in {} saves, \
                 in {:.1} s{}",
                r.looked_for,
                r.found,
                r.missing.len(),
                began.elapsed().as_secs_f32(),
                if r.stopped { "; stopped as the app closed, so it looks again next time" } else { "" }
            ),
        );
        let mut missing: HashMap<i64, u32> = r.missing.into_iter().collect();
        // Saves read but not kept yet hold samples of their own (songs.db may have older ones for them), read against
        // the Sounds library as it was: looked at again too, so keeping them doesn't put the old marks back, and their
        // own count is the one shown. Judged away from the lock the song panel's reader shares.
        let held: Vec<(i64, Vec<String>)> = {
            let held = self.details.lock().unwrap_or_else(PoisonError::into_inner);
            held.values()
                .map(|d| (d.save.id, d.samples.iter().filter(|s| !s.found).map(|s| s.path.clone()).collect()))
                .collect()
        };
        if !held.is_empty() {
            let library = crate::sound_library::shared(&own);
            let found: HashMap<i64, HashSet<String>> = on_bulk_pool(|| {
                held.into_par_iter()
                    .map(|(id, samples)| (id, samples.into_iter().filter(|s| library.has_sample(s)).collect()))
                    .collect()
            });
            let mut details = self.details.lock().unwrap_or_else(PoisonError::into_inner);
            for d in details.values_mut() {
                if let Some(now) = found.get(&d.save.id).filter(|f| !f.is_empty()) {
                    for s in d.samples.iter_mut().filter(|s| now.contains(&s.path)) {
                        s.found = true;
                    }
                    // Missing ones first, then by path, as a save's read sorts them.
                    d.samples.sort_by_cached_key(|s| (s.found, case::to_lower(&s.path)));
                }
                let now = u32::try_from(d.samples.iter().filter(|s| !s.found).count()).unwrap_or(u32::MAX);
                d.save.missing_samples = now;
                missing.insert(d.save.id, now);
            }
        }
        let mut changed = 0;
        for s in &mut self.saves {
            if let Some(&n) = missing.get(&s.id)
                && s.missing_samples != n
            {
                s.missing_samples = n;
                changed += 1;
            }
        }
        changed
    }

    /// Asks the library once a start which saves to read again for their "muted" sample marks. One it can't tell is
    /// asked again at the next start.
    fn look_for_mends(&mut self) {
        if self.mend != Mend::NotLooked {
            return;
        }
        self.mend = Mend::Done;
        let Some(songs_db) = &self.writes else { return };
        match song_writes::to_mend(songs_db) {
            Ok(Some(ids)) => {
                // One not on the list (an autosave copy, one in the export folder) isn't read with the rest: owed,
                // until [`Live::settle_owed`] reads it on its own.
                let listed: HashSet<i64> = self.saves.iter().map(|s| s.id).collect();
                let (ids, owed) = ids.into_iter().partition(|id| listed.contains(id));
                self.mend = Mend::Reading { ids, owed, read: HashSet::new() };
            }
            Ok(None) => {}
            Err(e) => {
                crate::log::warning("Songs", &format!("{e}; the saves to read again once are read at the next start"))
            }
        }
    }

    /// Whether the note that the muted samples were mended is still to be kept, though nothing else may be
    /// ([`Live::keep`]): not for a minute after songs.db refused it (review SG-12).
    pub fn note_to_keep(&self) -> bool {
        self.mend.to_note() && self.note_after.is_none_or(|at| Instant::now() >= at)
    }

    /// Keeps what's been read since the last time in the app's own `songs.db` ([`Live::with_writes`]): `None` when
    /// there's nothing to keep, or nowhere to keep it. If the library is busy (another copy of the app holding it), it's
    /// all kept the next time, and meanwhile the list shows it as before. So too if it's damaged
    /// ([`LibraryError::is_damaged`]), which the next start puts right. A save the library refuses is kept on its own,
    /// so it can't hold up the rest; one that can't be kept at all is held here only this time ([`Kept::not_kept`]).
    /// Writes to the disk, so never on the window's thread.
    pub fn keep(&mut self) -> Option<Result<Kept, LibraryError>> {
        let songs_db = self.writes.clone()?;
        let mut batch = self.batch();
        batch.mended = self.note_to_keep();
        batch.owed = if batch.mended { self.mend.owed() } else { Vec::new() };
        let put: Vec<(i64, String)> =
            batch.put.iter().map(|p| (p.detail.save.id, p.detail.save.path.clone())).collect();
        if batch.is_empty() {
            self.to_put.clear();
            self.to_mark.clear();
            self.note_caught_up();
            return None;
        }
        let written = match song_writes::write(&songs_db, &batch) {
            Ok(written) => Ok(Kept { written, ..Kept::default() }),
            Err(e) if e.is_busy() || e.is_damaged() => Err(e),
            Err(_) => one_by_one(&songs_db, batch),
        };
        let kept = match written {
            Ok(kept) => kept,
            Err(e) => {
                self.damaged |= e.is_damaged();
                self.note_caught_up();
                return Some(Err(e));
            }
        };
        self.renumber(&kept.written.ids);
        // In the library now, where the song panel reads them; ones that couldn't be kept stay here.
        let held: HashSet<String> = kept.not_kept.iter().map(|(path, _)| case::key(path)).collect();
        self.note_kept(&put, &kept.written.ids, &held);
        for path in put.iter().map(|(_, path)| case::key(path)) {
            if held.contains(&path) {
                self.lacks.entry(path).or_insert(Lacks::Refused);
            } else if self.lacks.get(&path) == Some(&Lacks::Refused) {
                self.lacks.remove(&path);
            }
        }
        let done: Vec<i64> = self
            .saves
            .iter()
            .filter(|s| !held.contains(&case::key(&s.path)))
            .map(|s| s.id)
            .filter(|id| self.to_put.contains(id) || kept.written.ids.iter().any(|&(_, k)| k == *id))
            .collect();
        let mut details = self.details.lock().unwrap_or_else(PoisonError::into_inner);
        for id in done {
            details.remove(&id);
        }
        drop(details);
        self.to_put.clear();
        self.to_mark.clear();
        self.moved_notes.clear();
        self.moved_choices = ChoiceRows::default();
        self.note_caught_up();
        // Saves read again for a plugin that isn't found now, kept: off the library's note of them (review P-2). One
        // not taken off is only read again at the next start.
        let read_again: Vec<i64> = self
            .saves
            .iter()
            .filter(|s| self.reread_put.contains(&s.id) && !held.contains(&case::key(&s.path)))
            .map(|s| s.id)
            .collect();
        if !read_again.is_empty() {
            for id in &read_again {
                self.reread_put.remove(id);
            }
            if let Err(e) = plugin_writes::read_again_kept(&songs_db, &read_again) {
                crate::log::warning(
                    "Songs",
                    &format!("{e}; the saves read again for their plugins are read again next start"),
                );
            }
        }
        // A save read again that the library wouldn't take is owed, to be read again at the next start: in the batch
        // that noted the rest, added to the note's list.
        if let Mend::Reading { owed, read, .. } = &mut self.mend
            && !held.is_empty()
        {
            let refused: Vec<i64> = self
                .saves
                .iter()
                .filter(|s| read.contains(&s.id) && held.contains(&case::key(&s.path)))
                .map(|s| s.id)
                .collect();
            if kept.written.mended {
                if let Err(e) = song_writes::owe(&songs_db, &refused) {
                    crate::log::warning(
                        "Songs",
                        &format!("{e}; {} saves read again once that weren't kept aren't read again", refused.len()),
                    );
                }
            } else {
                for id in refused {
                    read.remove(&id);
                    owed.insert(id);
                }
            }
        }
        if kept.written.mended {
            self.mend = Mend::Done;
        } else if let Some(why) = &kept.not_noted {
            // Not a library busy for a moment: tried again at every pass it might fail at every pass, as long as the
            // app runs (review SG-12). So in a minute; if the app closes first, they're read again next start.
            crate::log::warning(
                "Songs",
                &format!("Couldn't note in songs.db that the muted samples are mended: {why}; tried again in a minute"),
            );
            self.note_after = Some(Instant::now() + REFUSED_AGAIN_AFTER);
        }
        // Once the library has them marked missing: at the next start they're left out by it.
        self.let_go_of_fixed();
        Some(Ok(kept))
    }

    /// What's to be kept, each save as the list has it now, by the path the library keeps it under
    /// ([`Live::kept_as`]). A save the library has never had that's gone again is kept as it is now (missing), not
    /// marked.
    fn batch(&self) -> Batch {
        let details = self.details.lock().unwrap_or_else(PoisonError::into_inner);
        let mut batch = Batch::default();
        for s in &self.saves {
            let known_as = self.kept_as.get(&s.id);
            if self.to_put.contains(&s.id)
                && let Some(detail) = details.get(&s.id)
            {
                batch.put.push(Put {
                    detail: SaveDetail { save: s.clone(), ..detail.clone() },
                    known_as: known_as.cloned(),
                });
            }
            if self.to_mark.contains(&s.id)
                && let Some(path) = known_as
            {
                batch.missing.push(Missing { id: s.id, path: path.clone() });
            }
        }
        batch.moved_notes = self.moved_notes.clone();
        batch.choices = self.moved_choices.clone();
        batch
    }

    /// Notes the paths the library keeps the saves just `put` under, as (id given, path), each by the id it kept it
    /// under (`ids`, as (given, kept)): the ones it wouldn't take (`held`, by [`case::key`]) apart. All at once, as one
    /// save's new id may be another's old one.
    fn note_kept(&mut self, put: &[(i64, String)], ids: &[(i64, i64)], held: &HashSet<String>) {
        let to: HashMap<i64, i64> = ids.iter().copied().collect();
        let kept: Vec<(i64, String)> = put
            .iter()
            .filter(|(_, path)| !held.contains(&case::key(path)))
            .map(|(given, path)| (to.get(given).copied().unwrap_or(*given), path.clone()))
            .collect();
        for given in put.iter().map(|(given, _)| given).filter(|given| to.contains_key(given)) {
            self.kept_as.remove(given);
        }
        self.kept_as.extend(kept);
    }

    /// Saves the library kept under another id than the one given here, as (given, kept): they go by it from now on.
    /// All at once, as one save's new id may be another's old one.
    fn renumber(&mut self, ids: &[(i64, i64)]) {
        if ids.is_empty() {
            return;
        }
        let to: HashMap<i64, i64> = ids.iter().copied().collect();
        for s in &mut self.saves {
            if let Some(&kept) = to.get(&s.id) {
                s.id = kept;
            }
        }
        let mut details = self.details.lock().unwrap_or_else(PoisonError::into_inner);
        let moved: Vec<(i64, SaveDetail)> = ids
            .iter()
            .filter_map(|&(given, kept)| {
                let mut detail = details.remove(&given)?;
                detail.save.id = kept;
                Some((kept, detail))
            })
            .collect();
        details.extend(moved);
        drop(details);
        // The board's shapes and guesses put away go by the save's id too.
        for &(given, kept) in ids {
            if let Some(shape) = self.shapes.remove(&given) {
                self.shapes.insert(kept, shape);
            }
            if self.shapes_asked.remove(&given) {
                self.shapes_asked.insert(kept);
            }
        }
        let moved: Vec<(i64, i64)> = self.not_now.iter().filter(|(id, _)| to.contains_key(id)).copied().collect();
        for (given, mtime) in moved {
            self.not_now.remove(&(given, mtime));
            if let Some(&kept) = to.get(&given) {
                self.not_now.insert((kept, mtime));
                // Kept under its new id too; if that can't be written it's back at the next start, no more.
                if let Some(songs_db) = &self.writes {
                    let _ = mo_library::stage::put_away(songs_db, kept, mtime);
                }
            }
        }
        let highest = ids.iter().map(|&(_, kept)| kept).max().unwrap_or(0);
        self.next_id = self.next_id.max(highest + 1);
    }

    /// Takes in what the folder watch saw: new and changed project files are read, gone ones marked missing, and
    /// folders it couldn't name each file in are walked with the scanner. Asks the disk, so never on the window's
    /// thread; the walking and reading are spread over the app's low-priority threads.
    ///
    /// The folders to look through just in case ([`Changes::again`]) aren't walked here: the caller looks through them
    /// on another thread ([`Live::look`]) and brings back what was found ([`Live::looked`]).
    pub fn update(&mut self, changes: &Changes) -> Updated {
        if !(changes.files.is_empty() && changes.went.is_empty() && changes.overflowed.is_empty()) {
            // Until it's all read, the library may lack what a save uses (a project folder just added takes minutes).
            set_caught_up(Err(STILL_LOOKING.to_owned()));
        }
        let done = self.take_in(changes, None);
        self.note_caught_up();
        done
    }

    /// The folder links in the project folders, as the last walk of each found them, for the folder watch
    /// ([`mo_library::watch::FolderWatch::follow`]).
    pub fn links(&self) -> &[String] {
        &self.links
    }

    /// A look through `folders` (project folders, or folder links in them) to be made on a thread of its own, so what
    /// you give songs meanwhile doesn't wait for it: [`Live::looked`] takes in what it found.
    pub fn look(&self, folders: &[String]) -> Look {
        // Links watched on their own are looked through on their own: the drive one leads to may be asleep.
        let pass_over = if mo_library::watch::LINKS_APART { self.links.clone() } else { Vec::new() };
        // Where the others are, so a link from these into one of them isn't followed, as it isn't at the start: every
        // song there was listed a second time, for good.
        let others = |paths: &[String]| -> Vec<String> {
            let apart = paths.iter().filter(|p| !folders.iter().any(|f| scan::is_inside(p, f)));
            apart.filter_map(|p| self.places.get(p).cloned()).collect()
        };
        let walked = Walked { folders: others(&self.roots), links: others(&self.links) };
        Look { folders: folders.to_vec(), roots: self.roots.clone(), pass_over, walked, stop: self.stop.clone() }
    }

    /// Takes in what a look through some folders found, as [`Live::update`] takes in a folder it walks: only saves that
    /// differ from the list are read. One that changed since is looked at as it is now.
    pub fn looked(&mut self, mut looked: Looked) -> Updated {
        self.links.retain(|l| !looked.leads_back.iter().any(|b| scan::is_inside(l, b)));
        // Not in a folder taken off on Settings while it was looked through.
        let asked = looked.folders.len();
        looked.folders.retain(|f| self.roots.iter().any(|r| scan::is_inside(f, r)));
        if looked.folders.is_empty() {
            return Updated::default();
        }
        if looked.folders.len() < asked {
            looked.found.files.retain(|f| looked.folders.iter().any(|folder| scan::is_inside(&f.path, folder)));
        }
        set_caught_up(Err(STILL_LOOKING.to_owned()));
        let done = self.take_in(&Changes::default(), Some(&looked));
        self.note_caught_up();
        done
    }

    fn take_in(&mut self, changes: &Changes, looked: Option<&Looked>) -> Updated {
        // The app is closing: nothing more is read ([`Live::stopper`]). A save to mend that isn't read stays to mend.
        if self.stopping() {
            return Updated { stopped: true, ..Updated::default() };
        }
        let mut done = Updated::default();
        // The Plugins page measured your plugins since: saves are judged against what it found from now on (review G-3).
        if self.measures_seen != plugin_writes::measures_kept() {
            done.rechecked += self.recheck_installed();
        }
        // A Sounds scan kept new sounds (a sample folder added, say): samples marked missing may be found now.
        if self.samples_due() {
            done.rechecked += self.recheck_samples();
        }
        let mut paths: Vec<String> = changes.files.clone();
        // Free the space marked a fixed project left out so far: it's its song's one that plays now.
        if self.fixed_due() {
            self.marks_seen = space_fix_note::marks_made();
            paths.extend(self.as_fixed.values().cloned());
        }
        // Saves naming a plugin that isn't found now are read again, changed or not (review P-2). One in a folder
        // walked now is the walk's, which holds back one whose folder can't be read. Any other only once its folder
        // can be looked at (review SG-6): one on a drive that's away, or in a folder busy or denied, isn't marked
        // missing for it, and is read again when its folder is back. Each folder is looked at once a batch, and one
        // found away not again for a minute.
        if !self.reread.is_empty() {
            let folders = changes.overflowed.iter().chain(looked.iter().flat_map(|l| &l.folders));
            let walked = |path: &str| folders.clone().any(|o| scan::is_inside(path, o));
            let now = Instant::now();
            self.away.retain(|_, since| now.duration_since(*since) < AWAY_AGAIN_AFTER);
            let mut folders: HashMap<String, bool> = HashMap::new();
            for s in &self.saves {
                // A folder that's away can take seconds to answer.
                if self.stopping() {
                    break;
                }
                if s.file_missing || !self.reread.contains(&s.id) || walked(&s.path) {
                    continue;
                }
                let folder = folder_key(&s.path);
                if self.away.contains_key(&folder) {
                    continue;
                }
                if *folders.entry(folder.clone()).or_insert_with(|| can_look_in(&s.path)) {
                    paths.push(s.path.clone());
                } else {
                    self.away.insert(folder, now);
                }
            }
            if self.stopping() {
                done.stopped = true;
                return done;
            }
        }
        // A path that went and may have been a folder: the saves listed inside it are looked at (the ones that went
        // are marked missing below), with no walk.
        if !changes.went.is_empty() {
            paths.extend(
                self.saves
                    .iter()
                    .filter(|s| !s.file_missing && changes.went.iter().any(|w| scan::is_inside(&s.path, w)))
                    .map(|s| s.path.clone()),
            );
        }
        if !changes.overflowed.is_empty() {
            self.walk(&changes.overflowed, &mut paths, &mut done);
            if self.stopping() {
                done.stopped = true;
                return done;
            }
        }
        if let Some(looked) = looked {
            self.walked(&looked.folders, &looked.found, &mut paths, &mut done);
        }
        let mut seen = HashSet::new();
        paths.retain(|p| {
            seen.insert(case::key(p)) && scan::is_project_file(p) && followed(p, &self.roots, self.export.as_deref())
        });
        // Nor is one tried again whose folder was taken off meanwhile: Free the space waits for these.
        self.retry.retain(|p, _| followed(p, &self.roots, self.export.as_deref()));
        let mut index: HashMap<String, usize> =
            self.saves.iter().enumerate().map(|(i, s)| (case::key(&s.path), i)).collect();

        // Gone files first, so a file moved in the same moment is found below as the save it was.
        let mut here = Vec::new();
        let mut marked = HashSet::new();
        let mut gone_from = HashSet::new();
        let roots = self.roots.clone();
        // Project folders found away in this batch, and whether each file's folder could be looked in.
        let mut away: Vec<&String> = Vec::new();
        let mut folders: HashMap<String, bool> = HashMap::new();
        for path in paths {
            // A file on a drive that's away can take seconds to answer.
            if self.stopping() {
                break;
            }
            if away.iter().any(|root| scan::is_inside(&path, root)) {
                // Not tried again either: each would be asked for on a pass of its own, waiting for the drive again.
                self.retry.remove(&path);
                continue;
            }
            let at = index.get(&case::key(&path)).copied();
            match std::fs::metadata(&path) {
                Ok(meta) => here.push((path, at, meta)),
                Err(e) => {
                    // Its project folder isn't there (a drive pulled out, a network place that dropped): nothing in it
                    // is taken for gone, as at the start. The folder watch waits for the folder, and then it's looked
                    // through (the whole-app review of 22 Dec, ZD-4).
                    let root_away =
                        roots.iter().find(|r| scan::is_inside(&path, r) && !std::path::Path::new(r.as_str()).is_dir());
                    if let Some(root) = root_away {
                        self.retry.remove(&path);
                        away.push(root);
                        continue;
                    }
                    let not_found =
                        matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory);
                    if !not_found || !*folders.entry(folder_key(&path)).or_insert_with(|| can_look_in(&path)) {
                        // It can't be told whether it's there (its folder busy or denied, or behind a link to a drive
                        // that's away): it stays as it was, and is asked for a few times more.
                        let tries = self.retry.entry(path.clone()).or_insert(TRIES);
                        *tries = tries.saturating_sub(1);
                        if *tries == 0 {
                            self.retry.remove(&path);
                        }
                        continue;
                    }
                    self.retry.remove(&path);
                    self.as_fixed.remove(&case::key(&path));
                    gone_from.insert(folder_key(&path));
                    // It stays listed, marked missing, as in the C# app.
                    if let Some(i) = at
                        && let Some(s) = self.saves.get_mut(i).filter(|s| !s.file_missing)
                    {
                        s.file_missing = true;
                        self.to_mark.insert(s.id);
                        if songs::made_for_tests(&s.name) {
                            done.quiet += 1;
                        } else {
                            marked.insert(i);
                            done.gone += 1;
                        }
                    }
                }
            }
        }
        if self.stopping() {
            done.stopped = true;
            return done;
        }
        // A "(fixed)" project left out so far beside a save that went may be all there is of its song now.
        if !gone_from.is_empty() {
            for (key, path) in &self.as_fixed {
                if gone_from.contains(&folder_key(path))
                    && !seen.contains(key)
                    && let Ok(meta) = std::fs::metadata(path)
                {
                    here.push((path.clone(), None, meta));
                }
            }
        }
        // Unchanged saves read again only to mend their muted samples, by path: not on the card.
        let mut mends = HashSet::new();
        let new_fixed = |path: &str, at: &Option<usize>| at.is_none() && songs::is_fixed_copy(paths::stem(path));
        // Read once, and only when a "(fixed)" save the list hasn't got is among them.
        let fix_note = self
            .fix_note
            .as_ref()
            .filter(|_| here.iter().any(|(path, at, _)| new_fixed(path, at)))
            .map(|note| space_fix_note::Check::new(note));
        here.retain(|(path, at, meta)| {
            let listed = at.and_then(|i| self.saves.get(i));
            let unchanged = listed.is_some_and(|s| {
                !s.file_missing
                    && s.error.is_none()
                    && s.mtime == scan::mtime(meta)
                    && s.size == i64::try_from(meta.len()).unwrap_or(i64::MAX)
            });
            if unchanged && listed.is_some_and(|s| self.mend.has(s.id) || self.reread.contains(&s.id)) {
                mends.insert(path.clone());
                return true;
            }
            // Left out as when the list is loaded.
            if unchanged || (at.is_none() && self.pending.contains(path)) {
                self.retry.remove(path.as_str());
                return false;
            }
            if new_fixed(path, at) {
                let key = case::key(path);
                if fix_note.as_ref().is_some_and(|note| Self::still_as_fixed(path, note)) {
                    self.as_fixed.insert(key, path.clone());
                    self.retry.remove(path.as_str());
                    return false;
                }
                self.as_fixed.remove(&key);
            }
            true
        });
        if here.is_empty() {
            return done;
        }

        let samples = self.sample_locator();
        let installed = &self.installed;
        let stop = &*self.stop;
        READ_SO_FAR.store(0, Ordering::Relaxed);
        READING_OF.store(here.len(), Ordering::Relaxed);
        let read: Vec<(String, Option<usize>, Option<SaveDetail>)> = on_pool(|| {
            here.into_par_iter()
                .map(|(path, at, _)| {
                    // As the app closes, the saves not read yet are left for the next start; those read are kept.
                    let detail =
                        if stop.load(Ordering::Relaxed) { None } else { read_save(&path, installed, &samples) };
                    READ_SO_FAR.fetch_add(1, Ordering::Relaxed);
                    (path, at, detail)
                })
                .collect()
        });
        READING_OF.store(0, Ordering::Relaxed);
        done.stopped = self.stopping();
        let mut renamed = HashSet::new();
        // Songs whose saves moved, by the keys they had and have, that you've said something of ([`SongChoices`]).
        let mut moved_songs: Vec<(String, String)> = Vec::new();
        let first_new = self.next_id;
        for (path, at, detail) in read {
            let Some(mut detail) = detail else { continue };
            let mut unopened = false;
            // Still being written, or locked: tried again in a moment, and a good save read before stays meanwhile.
            if detail.save.error.is_some() {
                let tries = self.retry.entry(path.clone()).or_insert(TRIES);
                *tries = tries.saturating_sub(1);
                if *tries > 0 && at.is_none() {
                    continue;
                }
                let opened = opens(&path);
                unopened = opened.is_err();
                if *tries == 0 {
                    self.retry.remove(&path);
                    let old = at.and_then(|i| self.saves.get(i));
                    // Not opened even now, so what it uses isn't known; one whose reader stopped on what's in it can't
                    // say more another time. The library has all of one that's as it was, unless it calls it missing.
                    let same = old.is_some_and(|s| {
                        s.error.is_none()
                            && !s.file_missing
                            && (s.mtime, s.size) == (detail.save.mtime, detail.save.size)
                    });
                    let key = case::key(&path);
                    match opened {
                        Err(e) if !same => {
                            crate::log::warning("Songs", &format!("Couldn't read {path}: {e}"));
                            self.lacks.insert(key, Lacks::Unread);
                        }
                        Ok(()) if self.lacks.get(&key) == Some(&Lacks::Unread) => {
                            self.lacks.remove(&key);
                        }
                        _ => {}
                    }
                    // Can't be read: it keeps what the library has.
                    if let Some(s) = old {
                        self.mend.tried(s.id, false);
                        self.reread.remove(&s.id);
                    }
                }
                if at.and_then(|i| self.saves.get(i)).is_some_and(|s| s.error.is_none() && !s.file_missing) {
                    continue;
                }
            } else {
                self.retry.remove(&path);
                self.lacks.remove(&case::key(&path));
            }
            // One that couldn't be opened is on the list with its error for this run, and the library keeps what it had
            // of it (or nothing): put there with this size and time, the next start would take it for read, and Free
            // the space would never know what it uses.
            let moved = at.is_none().then(|| self.moved_from(&detail.save, &renamed)).flatten();
            match at.or(moved) {
                Some(i) => {
                    // Read again, or the same file moved here: it carries on as that save, with what you gave it.
                    let old = &self.saves[i];
                    keep_your_fields(&mut detail.save, old);
                    detail.save.id = old.id;
                    if moved.is_some() {
                        // Its song is still shown from it, if it was (review SS-1): `song_writes` moves the note in the
                        // library with its row, or with the next batch while the library hasn't got the save.
                        if self.writes.is_some()
                            && !self.kept_as.contains_key(&old.id)
                            && self.choices.is_kept(&old.path)
                        {
                            self.moved_notes.push((old.path.clone(), detail.save.path.clone()));
                        }
                        self.moved_choices.and(self.choices.moved(&old.path, &detail.save.path));
                        let song = |s: &Save| songs::key(&s.folder, &s.daw, &s.name);
                        let (from, to) = (song(old), song(&detail.save));
                        if from != to && self.choices.speaks_of(&from) {
                            self.moved_in.entry(to.clone()).or_default().insert(old.id);
                            if !moved_songs.contains(&(from.clone(), to.clone())) {
                                moved_songs.push((from, to));
                            }
                        }
                        index.remove(&case::key(&old.path));
                        index.insert(case::key(&detail.save.path), i);
                        // Marked gone a moment ago: it moved, so it's counted once, as moved.
                        if marked.remove(&i) {
                            done.gone -= 1;
                        }
                        let in_place = case::eq_ignore_case(&old.folder, &detail.save.folder);
                        if in_place {
                            renamed.insert(i);
                        }
                        if songs::made_for_tests(&detail.save.name) {
                            done.quiet += 1;
                        } else {
                            done.renamed += usize::from(in_place);
                            done.moved.push(detail.save.name.clone());
                        }
                    } else if mends.contains(&path) {
                        done.mended += 1;
                    } else if songs::made_for_tests(&detail.save.name) {
                        done.quiet += 1;
                    } else {
                        done.read.push(detail.save.name.clone());
                    }
                    self.mend.tried(old.id, true);
                    if self.reread.remove(&old.id) {
                        self.reread_put.insert(old.id);
                    }
                    if !unopened {
                        self.to_put.insert(old.id);
                    }
                    self.to_mark.remove(&old.id);
                    self.saves[i] = detail.save.clone();
                }
                None => {
                    detail.save.id = self.next_id;
                    self.next_id += 1;
                    let taken_off = self.inherit(&mut detail.save);
                    add_hardware_tags(&mut detail.save, &taken_off);
                    index.insert(case::key(&detail.save.path), self.saves.len());
                    if !unopened {
                        self.to_put.insert(detail.save.id);
                    }
                    self.saves.push(detail.save.clone());
                    if songs::made_for_tests(&detail.save.name) {
                        done.quiet += 1;
                    } else {
                        done.read.push(detail.save.name.clone());
                        done.new += 1;
                    }
                }
            }
            if let Ok(mut d) = self.details.lock() {
                d.insert(detail.save.id, detail);
            }
        }
        // A song whose saves all moved (its folder was moved or renamed): what you said of it goes with it. One that
        // still has a save where it was stays that song.
        for (from, to) in moved_songs {
            let song = |s: &Save| songs::key(&s.folder, &s.daw, &s.name);
            if self.saves.iter().any(|s| !s.file_missing && song(s) == from) {
                continue;
            }
            // Moved in with another song of that name, it's that song's: what you said of it isn't said of the other.
            let came = self.moved_in.remove(&to).unwrap_or_default();
            if !self.saves.iter().any(|s| s.id < first_new && !came.contains(&s.id) && song(s) == to) {
                self.moved_choices.and(self.choices.moved_song(&from, &to));
            }
        }
        done
    }

    /// Walks the watched folders where too much changed to name each file, adding the files to read (new, changed,
    /// back again, or gone) to `paths`. Saves the scan now leaves out (an autosave, or in a folder it skips) go, as
    /// the C# scan drops them.
    fn walk(&mut self, overflowed: &[String], paths: &mut Vec<String>, done: &mut Updated) {
        let whole = Look { pass_over: Vec::new(), ..self.look(overflowed) };
        let found = whole.run().found;
        // Stopped part way as the app closes: nothing is taken from a walk that didn't finish, so no save is marked
        // missing or dropped for it ([`Live::stopper`]).
        if self.stopping() {
            return;
        }
        self.walked(overflowed, &found, paths, done);
    }

    /// Takes in what a walk of the folders `overflowed` found ([`Live::walk`], [`Live::looked`]).
    fn walked(&mut self, overflowed: &[String], found: &Found, paths: &mut Vec<String>, done: &mut Updated) {
        // The links in them are those found now, but for any in a folder that couldn't be read this time.
        // A link looked through itself isn't in what it leads to.
        self.links.retain(|l| {
            !overflowed.iter().any(|o| o != l && scan::is_inside(l, o))
                || found.unreadable.iter().any(|u| scan::is_inside(l, u))
        });
        for link in &found.links {
            if !self.links.contains(link) {
                self.links.push(link.clone());
            }
        }
        self.places.extend(found.places.iter().cloned());
        self.places.retain(|path, _| self.links.contains(path) || self.roots.contains(path));
        let known: Vec<KnownFile> = self
            .saves
            .iter()
            .filter(|s| overflowed.iter().any(|o| scan::is_inside(&s.path, o)))
            .map(|s| KnownFile {
                id: s.id,
                path: s.path.clone(),
                size: s.size,
                mtime: s.mtime,
                missing: s.file_missing,
                // A missing save whose file is back is read again, even unchanged, as is one to mend.
                reread: s.file_missing || self.mend.has(s.id) || self.reread.contains(&s.id),
            })
            .collect();
        let plan = scan::plan(found, &known, &self.roots, &|_| false, false);
        // A save to mend in a folder that couldn't be read (a drive that's away, a folder busy or denied) isn't read
        // this time, nor marked missing: it's owed, and mended at a later start (review finding G-1).
        for id in &plan.held {
            self.mend.tried(*id, false);
        }
        paths.extend(plan.read.into_iter().map(|f| f.path));
        let gone: HashSet<i64> = plan.gone.into_iter().collect();
        paths.extend(self.saves.iter().filter(|s| gone.contains(&s.id)).map(|s| s.path.clone()));
        if !plan.dropped.is_empty() {
            let dropped: HashSet<i64> = plan.dropped.into_iter().collect();
            // Off the list only: the library keeps them, with what you gave them (they're left off it at the next
            // start too).
            for id in &dropped {
                self.to_put.remove(id);
                self.to_mark.remove(id);
            }
            self.saves.retain(|s| !dropped.contains(&s.id));
            if let Ok(mut d) = self.details.lock() {
                d.retain(|id, _| !dropped.contains(id));
            }
            done.gone += dropped.len();
        }
    }

    /// The sample locator for this batch: the last one while its folders are fresh, so saving every minute doesn't
    /// read the project's and the DAW's folders every time.
    fn sample_locator(&mut self) -> Arc<SampleLocator> {
        match &self.samples {
            Some((at, locator)) if at.elapsed() < SAMPLES_FRESH => locator.clone(),
            _ => {
                let locator = Arc::new(crate::sound_library::locator(self.sounds_db.as_deref()));
                self.samples = Some((Instant::now(), locator.clone()));
                locator
            }
        }
    }

    /// The save marked missing that this new file is, moved: the one missing save of the same DAW with the same file
    /// name, size and modified time (a move keeps those), as the C# library's MovedFrom. When none has its name, the
    /// file was renamed where it is: the one missing save in its folder that's the same in the rest (the whole-app
    /// review of 19 Dec, ZD-5: a song renamed in Explorer lost its stars, notes and to-dos). None when there's none, or
    /// more than one to choose from.
    ///
    /// Nor when the new name makes it a save of another song the list has: it takes that song's fields then, as any new
    /// save of it does ([`Live::inherit`]), rather than putting its old song's over them. The saves `renamed` in this
    /// batch don't count, as they're the same song's, renamed with it.
    fn moved_from(&self, new: &Save, renamed: &HashSet<usize>) -> Option<usize> {
        let alike: Vec<(usize, &Save)> = self
            .saves
            .iter()
            .enumerate()
            .filter(|(_, s)| s.file_missing && s.daw == new.daw && s.size == new.size && s.mtime == new.mtime)
            .collect();
        let named: Vec<usize> =
            alike.iter().filter(|(_, s)| case::eq_ignore_case(&s.name, &new.name)).map(|&(i, _)| i).collect();
        if !named.is_empty() {
            return if let [i] = named[..] { Some(i) } else { None };
        }
        let here: Vec<_> = alike.iter().filter(|(_, s)| case::eq_ignore_case(&s.folder, &new.folder)).collect();
        let [&(i, old)] = here[..] else { return None };
        let song = |s: &Save| self.choices.key_of(&s.path, &s.folder, &s.daw, &s.name);
        let to = song(new);
        let anothers = || self.saves.iter().enumerate().any(|(n, s)| !renamed.contains(&n) && song(s) == to);
        // One you split off its song, renamed to another name of that song, is still the one you split off.
        let named = |s: &Save| songs::key(&s.folder, &s.daw, &s.name);
        let split_off = || self.choices.is_split(&old.path) && named(old) == named(new);
        (song(old) == to || split_off() || !anothers()).then_some(i)
    }

    /// A new save of a song (Song_12 next to Song_11) takes over the status, rating, notes and tags you gave the song,
    /// from the save just before it: the highest number below its own, else the last one saved. A "(fixed)" save takes
    /// them from the save it was made from. Tags the scan put on
    /// for that save's hardware aren't carried over. As the C# library's InheritFromEarlierSave, but a save dated still
    /// to come, or with no date, isn't taken for the last one saved (mo_formats::dates): one with a real date is.
    ///
    /// Gives the hardware that save uses whose tag you took off it, so the new save isn't tagged for it either
    /// ([`add_hardware_tags`], review SS-2).
    fn inherit(&self, new: &mut Save) -> Vec<String> {
        let song = self.choices.key_of(&new.path, &new.folder, &new.daw, &new.name);
        let root = case::key(&songs::song_folder(&new.folder, &new.name));
        let number = songs::split(&new.name).1;
        let inside = |folder: &str| {
            let f = case::key(folder);
            f == root || f.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with(['\\', '/']))
        };
        let candidates: Vec<&Save> = self
            .saves
            .iter()
            .filter(|s| s.daw == new.daw && s.id != new.id && inside(&s.folder))
            .filter(|s| self.choices.key_of(&s.path, &s.folder, &s.daw, &s.name) == song)
            .collect();
        // From the song its name says before one you joined to that, whose numbers have nothing to do with its own: what
        // you gave this song stays.
        let first = self.choices.first_key(new);
        let own: Vec<&Save> = candidates.iter().copied().filter(|s| self.choices.first_key(s) == first).collect();
        let candidates = if own.is_empty() { candidates } else { own };
        let real = RealDates::now();
        let saved = |s: &Save| (real.seconds(s.mtime), s.mtime);
        let made_from = songs::is_fixed_copy(&new.name).then(|| case::key(&songs::without_fixed(&new.name)));
        let made_from = candidates.iter().filter(|s| made_from.as_ref() == Some(&case::key(&s.name)));
        let before = made_from.max_by_key(|s| saved(s)).or_else(|| {
            candidates
                .iter()
                .filter(|s| songs::split(&s.name).1 < number)
                .max_by_key(|s| (songs::split(&s.name).1, saved(s)))
        });
        let Some(from) = before.or_else(|| candidates.iter().max_by_key(|s| saved(s))) else { return Vec::new() };
        copy_song_fields(new, from);
        let hardware: HashSet<String> = from.hardware.iter().map(|h| case::to_lower(h)).collect();
        for tag in from.tags.iter().filter(|t| !hardware.contains(t.as_str())) {
            if !new.tags.contains(tag) {
                new.tags.push(tag.clone());
            }
        }
        let tagged: HashSet<String> = from.tags.iter().map(|t| case::to_lower(t)).collect();
        hardware.into_iter().filter(|h| !tagged.contains(h)).collect()
    }
}

/// A look through some of the project folders, to be made away from the page's thread ([`Live::look`]).
pub struct Look {
    folders: Vec<String>,
    roots: Vec<String>,
    /// The folder links in them that aren't followed.
    pass_over: Vec<String>,
    /// Where the other project folders and folder links are.
    walked: Walked,
    stop: Arc<AtomicBool>,
}

/// What a [`Look`] found, for [`Live::looked`].
pub struct Looked {
    pub folders: Vec<String>,
    found: Found,
    /// The folder links among those asked for that lead to what's walked elsewhere: not looked through, nor to be
    /// watched any more.
    leads_back: Vec<String>,
}

impl Look {
    /// Looks through the folders. Asks the disk for each folder in them (rule 12: never on the window's thread).
    pub fn run(self) -> Looked {
        let Look { folders, roots, pass_over, mut walked, stop } = self;
        // A link looked through on its own may lead into another project folder, or where another link does, once the
        // drive that's on is back: left then, as the walk of them all leaves one.
        let (mut leads_back, mut led_to) = (Vec::new(), Vec::new());
        let (whole, links): (Vec<String>, Vec<String>) = folders.into_iter().partition(|f| roots.contains(f));
        let mut folders = whole;
        if !links.is_empty() {
            walked.folders.extend(folders.iter().filter_map(|f| scan::really_at(f)));
        }
        for link in links {
            let real = scan::really_at(&link);
            if real.as_ref().is_some_and(|r| walked.has(r) || led_to.contains(r)) {
                leads_back.push(link);
            } else {
                led_to.extend(real);
                folders.push(link);
            }
        }
        // The watch folds a project folder inside another into the outer one: walk the inner ones too (one inside a
        // folder the outer walk skips is only found that way), and judge what's left out by the innermost.
        let mut walk = folders.clone();
        walk.extend(roots.into_iter().filter(|r| folders.iter().any(|o| scan::is_inside(r, o))));
        // Not one to be looked through itself.
        let pass_over: Vec<String> =
            pass_over.into_iter().filter(|l| !walk.iter().any(|w| scan::is_inside(w, l))).collect();
        // A walk waits on the disk (a cold drive takes seconds a level): on the bulk pool, so the pages' quick jobs on
        // the shared pool (search, filters, the galaxy's pictures) don't queue behind it (F-4, 2026-11-06 review).
        let found =
            on_bulk_pool(|| scan::find_projects_until(&walk, &pass_over, &walked, &|| stop.load(Ordering::Relaxed)));
        Looked { folders, found, leads_back }
    }
}

/// What saying which saves are one song did ([`Live::say`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    /// What puts it back ([`Live::take_back`]); nothing when it changed nothing.
    pub undo: ChoiceRows,
    /// The song the card shows now, by its key, when it's another than the one it was said on.
    pub show: Option<String>,
    /// Held here only, until the app closes ([`ChangeMade::held_only`]).
    pub held_only: bool,
}

/// What a change given to a song did ([`Live::give`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChangeMade {
    /// Whether anything held here is different for it: then [`Live::songs`] gives the list anew.
    pub differs: bool,
    /// Whether it's held here only, until the app closes, for some or all of the song's saves (review SG-2): the
    /// list isn't kept in a library of the app's own this time ([`Live::writes`]), or the library has some of the
    /// saves under other ids by now (another copy of the app kept them anew).
    pub held_only: bool,
}

/// What [`Live::keep`] kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub written: Written,
    /// Saves the library wouldn't take, by path, with why: the list shows them this time, as read, and they're tried
    /// again when they're next read.
    pub not_kept: Vec<(String, String)>,
    /// Why the note that the muted samples are mended couldn't be kept, when the library refused it for longer than a
    /// moment (busy is tried again with the next batch): it's tried again in a minute ([`REFUSED_AGAIN_AFTER`]).
    pub not_noted: Option<String>,
}

/// Keeps a batch the library refused as a whole a save at a time, so one it won't take doesn't hold up the rest. Busy
/// stops it: everything is tried again the next time (what's written already is the same written again). So does a
/// library found damaged, which is what's wrong then, not the save.
fn one_by_one(songs_db: &std::path::Path, batch: Batch) -> Result<Kept, LibraryError> {
    let mut kept = Kept::default();
    let Batch { put, missing, mended, owed, moved_notes, choices } = batch;
    let alone = put
        .into_iter()
        .map(|p| (p.detail.save.path.clone(), Batch { put: vec![p], ..Batch::default() }))
        .chain(missing.into_iter().map(|m| (m.path.clone(), Batch { missing: vec![m], ..Batch::default() })));
    for (path, one) in alone {
        match song_writes::write(songs_db, &one) {
            Ok(w) => {
                kept.written.put += w.put;
                kept.written.missing += w.missing;
                kept.written.ids.extend(w.ids);
            }
            Err(e) if e.is_busy() || e.is_damaged() => return Err(e),
            Err(e) => kept.not_kept.push((path, e.to_string())),
        }
    }
    // The notes that moved with saves the library hadn't got, for the saves it took, on their own: one that isn't kept
    // stays where it was.
    let moved_notes: Vec<(String, String)> = moved_notes
        .into_iter()
        .filter(|(_, to)| !kept.not_kept.iter().any(|(path, _)| case::eq_ignore_case(path, to)))
        .collect();
    let notes = Batch { moved_notes, choices, ..Batch::default() };
    if !notes.is_empty()
        && let Err(e) = song_writes::write(songs_db, &notes)
    {
        if e.is_busy() {
            return Err(e);
        }
        crate::log::warning("Songs", &format!("Couldn't move in songs.db what was said of saves that moved: {e}"));
    }
    // The note that the muted samples were mended goes last, on its own, and only if the library took every save (a
    // save it refused may be one of them): if it isn't kept, they're mended again at the next start.
    if mended && kept.not_kept.is_empty() {
        match song_writes::write(songs_db, &Batch { mended: true, owed, ..Batch::default() }) {
            Ok(w) => kept.written.mended = w.mended,
            Err(e) if e.is_busy() => return Err(e),
            Err(e) => kept.not_noted = Some(e.to_string()),
        }
    }
    Ok(kept)
}

/// Whether the folder of the file at `path` can be looked at now, to tell whether the file is there: it can be looked
/// in, or it has gone from a drive that's there. Not while its drive is away (not plugged in, a network place that
/// can't be reached) or the folder is busy or denied: a file that isn't found then may be back when they are.
pub(crate) fn can_look_in(path: &str) -> bool {
    let Some(folder) = std::path::Path::new(path).parent() else { return true };
    match std::fs::read_dir(folder) {
        Ok(_) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound && crate::plugins::folder_fixes::drive_there(folder),
    }
}

/// Whether the file at `path` can be opened and read at all: its first byte is.
fn opens(path: &str) -> std::io::Result<()> {
    use std::io::Read as _;
    std::fs::File::open(path)?.read(&mut [0; 1]).map(|_| ())
}

/// Where a save's file is ([`Whereabouts::at`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Whereabout {
    There,
    /// Its folder can be looked in and it isn't there, or its folder is gone from a drive that's here.
    Gone,
    /// It can't be told: its drive is away, or its folder is busy or denied.
    Away,
}

/// Looks for saves by their paths, asking each drive and each folder once: one that's away can take seconds to answer.
#[derive(Default)]
struct Whereabouts {
    drives: HashMap<Option<PathBuf>, bool>,
    folders: HashMap<String, bool>,
}

impl Whereabouts {
    fn at(&mut self, path: &str) -> Whereabout {
        use crate::plugins::folder_fixes::{drive_root, drive_there};
        let file = Path::new(path);
        if !*self.drives.entry(drive_root(file)).or_insert_with(|| drive_there(file)) {
            return Whereabout::Away;
        }
        match std::fs::metadata(file) {
            Ok(_) => Whereabout::There,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                // Behind a link whose own drive is away, the link is there and what it leads to isn't.
                let look = || can_look_in(path) && !file.ancestors().any(|a| a.is_symlink() && !a.exists());
                let looked = *self.folders.entry(folder_key(path)).or_insert_with(look);
                if looked { Whereabout::Gone } else { Whereabout::Away }
            }
            Err(_) => Whereabout::Away,
        }
    }
}

/// The folder of the file at `path`, as a key ([`case::key`]).
fn folder_key(path: &str) -> String {
    case::key(&std::path::Path::new(path).parent().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default())
}

/// A save read again keeps what you gave it: that belongs to the save, not to the file's bytes. What the old C# app
/// worked out from its notes (its key, its counts of notes and bars), which isn't read here yet, it keeps only while
/// the file is the one they were worked out from: saved again since, they'd be wrong for good.
fn keep_your_fields(new: &mut Save, old: &Save) {
    copy_song_fields(new, old);
    new.tags = old.tags.clone();
    add_hardware_tags(new, &old.hardware);
    new.last_opened = old.last_opened;
    if new.size == old.size && new.mtime == old.mtime {
        new.detected_key = old.detected_key.clone();
        new.note_count = old.note_count;
        new.length_bars = old.length_bars;
    }
    new.created = new.created.or(old.created);
}

/// Tags for the hardware a save uses, put on as it's read, as the C# library does; the app never takes one off. Not for
/// hardware in `before`: what a save read again used before, or what the save before a new one used with its tag
/// taken off ([`Live::inherit`]). So a tag you took off stays off (review SS-2), where the C# library put it back at
/// the next read.
fn add_hardware_tags(save: &mut Save, before: &[String]) {
    let before: HashSet<String> = before.iter().map(|h| case::to_lower(h)).collect();
    for hw in save.hardware.iter().map(|h| case::to_lower(h)) {
        if !before.contains(&hw) && !save.tags.contains(&hw) {
            save.tags.push(hw);
        }
    }
}

/// What you gave a song: its status, rating, favourite, key, notes and to-dos.
fn copy_song_fields(new: &mut Save, from: &Save) {
    new.todos.clone_from(&from.todos);
    new.status = from.status.clone();
    new.rating = from.rating;
    new.favourite = from.favourite;
    new.musical_key = from.musical_key.clone();
    new.notes = from.notes.clone();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(saves: Vec<Save>) -> Live {
        Live {
            saves,
            choices: SongChoices::default(),
            tags: Vec::new(),
            gap_months: 6,
            asking: None,
            roots: Vec::new(),
            export: None,
            installed: Installed::default(),
            next_id: 100,
            details: LiveDetails::default(),
            samples: None,
            sounds_db: None,
            retry: HashMap::new(),
            source: None,
            writes: None,
            to_put: BTreeSet::new(),
            to_mark: BTreeSet::new(),
            kept_as: HashMap::new(),
            mend: Mend::NotLooked,
            measures_seen: plugin_writes::measures_kept(),
            recheck_after: None,
            sounds_seen: 0,
            samples_after: None,
            note_after: None,
            away: HashMap::new(),
            said_renumbered: false,
            reread: HashSet::new(),
            reread_put: HashSet::new(),
            moved_notes: Vec::new(),
            moved_choices: ChoiceRows::default(),
            moved_in: HashMap::new(),
            pending: mo_library::PathSet::default(),
            fix_note: None,
            as_fixed: HashMap::new(),
            marks_seen: space_fix_note::marks_made(),
            walked: false,
            stop: Arc::default(),
            later: Vec::new(),
            minutes_asked: HashSet::new(),
            bounces: HashMap::new(),
            shapes: HashMap::new(),
            shapes_asked: HashSet::new(),
            not_now: HashSet::new(),
            shapes_tried: HashSet::new(),
            links: Vec::new(),
            places: HashMap::new(),
            lacks: HashMap::new(),
            damaged: false,
        }
    }

    #[test]
    fn the_list_leaves_out_fix_copies_autosaves_skipped_folders_exports_and_test_saves() {
        let dir = std::env::temp_dir().join(format!("mo-live-listed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT, name TEXT, daw TEXT);
                 INSERT INTO roots VALUES ('C:\\Music');
                 INSERT INTO settings VALUES ('fix_check:1', 'C:\\Music\\Night_2 (fixed).flp'),
                     ('{}', 'D:\\Exports');",
                crate::bitwig_convert::EXPORT_FOLDER_KEY
            ))
            .unwrap();
        let listed = Listed::read(&Library::open_read_only(&path).unwrap()).unwrap();
        assert!(listed.has(r"C:\Music\Night_2.flp"));
        // Fix's copy waiting for Keep (whatever the letters' case), an FL backup copy, a save in FL's Backup folder,
        // and Open in Bitwig's copy in the export folder.
        assert!(!listed.has(r"c:\music\night_2 (FIXED).flp"));
        assert!(!listed.has(r"C:\Music\Night_2 (overwritten at 4h10).flp"));
        assert!(!listed.has(r"C:\Music\Backup\Night_2.flp"));
        assert!(!listed.has(r"D:\Exports\Night (Bitwig)\Night.bwproject"));
        assert!(!listed.follows(r"D:\Exports\Night (Bitwig)\Night.bwproject"));
        // The saves made for trying the app out (Solomon's F12 note, 25 Nov 2026), whatever the DAW: followed, so the
        // library keeps up with them, but not listed.
        for test in [
            r"C:\Music\MO Recipe 02 notes.flp",
            r"C:\Music\MO Recipe 02 notes\MO Recipe 02 notes.bwproject",
            r"C:\Music\Tests\mo recipe 06 mixer.song",
            r"C:\Music\MO Live Test automation.flp",
        ] {
            assert!(listed.follows(test) && !listed.has(test), "{test}");
        }
        // Only by its own name: a folder named so doesn't hide a song of yours in it.
        assert!(listed.has(r"C:\Music\MO Recipe\Night_3.flp"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_kept_in_the_library_is_made_to_the_saves_held_here_too() {
        let mut eleven = save(1, "C:\\Music\\Night", "Night_11");
        eleven.tags = vec!["dark".into()];
        let mut live = live(vec![eleven, save(2, "C:\\Music\\Night", "Night_12"), save(3, "C:\\Music\\Day", "Day_1")]);
        live.tags = vec!["dark".into()];
        assert!(live.gave(&[1, 2], &Change::Rating(4)));
        assert!(!live.gave(&[1, 2], &Change::Rating(4)), "the same again changes nothing");
        assert!(live.gave(&[1, 2], &Change::AddTag("Techno".into())));
        assert_eq!(live.saves.iter().map(|s| s.rating).collect::<Vec<_>>(), [4, 4, 0]);
        assert_eq!(live.saves[1].tags, ["techno"]);
        assert_eq!(live.tags, ["dark", "techno"]);
        // Stars and hearts leave the list of every tag alone; so does a tag taken off (a hidden save may have it).
        assert!(live.gave(&[1, 2], &Change::RemoveTag("dark".into())));
        assert!(live.saves[0].tags == ["techno"] && live.tags == ["dark", "techno"]);
        // The panel's copy of a save changes with it.
        let panel = SaveDetail { save: live.saves[0].clone(), ..SaveDetail::default() };
        live.details.lock().unwrap().insert(1, panel);
        assert!(live.gave(&[1], &Change::Status("Finished".into())));
        assert_eq!(live.details.lock().unwrap()[&1].save.status, "Finished");
        // A save that isn't held here (hidden, or gone from the list) is no trouble.
        assert!(!live.gave(&[77], &Change::Favourite(true)));
        // With no library of the app's own to keep it in, a change is made here only; one that can't be kept, nowhere.
        let day = live.songs().rows.into_iter().find(|r| r.song.latest.id == 3).unwrap().song.key;
        assert_eq!(live.give(&day, &[3], &Change::Rating(2)).unwrap(), ChangeMade { differs: true, held_only: true });
        assert!(live.give(&day, &[3], &Change::Rating(9)).is_err());
        assert_eq!(live.saves[2].rating, 2);
    }

    #[test]
    fn what_you_give_a_song_goes_to_its_saves_as_they_are_now_with_the_tags_it_shows() {
        let mut eleven = save(1, "C:\\Music\\Night", "Night_11");
        eleven.tags = vec!["dark".into(), "vocal".into()];
        let mut live = live(vec![save(2, "C:\\Music\\Night", "Night_12"), eleven, save(3, "C:\\Music\\Day", "Day_1")]);
        let night = live.songs().rows.into_iter().find(|r| r.song.latest.id == 2).unwrap().song.key;
        let card = |live: &Live| live.songs().rows.into_iter().find(|r| r.song.key == night).unwrap();
        // The newest save has no tags, so the card shows the older save's.
        assert_eq!(card(&live).tags, ["dark", "vocal"]);
        // A tag put on keeps them on the card, the new one after them (review SG-1); the same tag again changes nothing.
        assert!(live.give(&night, &[2, 1], &Change::AddTag("Mix".into())).unwrap().differs);
        assert_eq!(card(&live).tags, ["dark", "vocal", "mix"]);
        // Nothing different is nothing held, though there's no library of the app's own here (review SG-2).
        assert_eq!(live.give(&night, &[2, 1], &Change::AddTag("DARK".into())).unwrap(), ChangeMade::default());
        assert!(live.saves.iter().all(|s| s.id == 3 || s.tags == ["dark", "vocal", "mix"]));
        // A save read since the card was shown (Night_13, with the song's status as it was), and one the library
        // numbered anew, get what's given too: the song's saves are those held now (review SG-8).
        live.saves.push(save(4, "C:\\Music\\Night", "Night_13"));
        live.saves[0].id = 22;
        assert!(live.give(&night, &[2, 1], &Change::Status("Finished".into())).unwrap().differs);
        assert_eq!(card(&live).status, "Finished");
        let night_saves: Vec<(i64, &str)> =
            live.saves.iter().filter(|s| s.id != 3).map(|s| (s.id, s.status.as_str())).collect();
        assert_eq!(night_saves, [(22, "Finished"), (1, "Finished"), (4, "Finished")]);
        // Another song is left alone; a song no longer found by its key gets it on the saves the card named.
        assert_eq!(live.saves[2].status, mo_library::STATUSES[0]);
        assert!(live.give("a song that's gone", &[3], &Change::Rating(2)).unwrap().differs);
        assert_eq!(live.saves[2].rating, 2);
    }

    /// Review SS-1: a song whose file the library also found in another folder first keeps showing the copy it shows,
    /// with what only that copy held, after a change given to it, which goes to both.
    #[test]
    fn a_change_given_to_a_song_with_a_copy_keeps_the_copy_it_shows() {
        let counted = |s: Save| Save { note_count: 50, track_count: 4, ..s };
        let found_first = counted(save(1, "D:\\Old\\dub", "Didums_3"));
        let used = Save { rating: 4, notes: "the bass".into(), ..counted(save(9, "E:\\Music\\dub", "Didums_3")) };
        let mut live = live(vec![found_first, used]);
        let shown = |live: &Live| {
            let rows = live.songs().rows;
            assert_eq!(rows.len(), 1, "one song, its file in two folders");
            let song = &rows[0].song;
            (
                song.latest.id,
                song.latest.rating,
                song.latest.notes.clone(),
                song.latest.status.clone(),
                song.copies.len(),
            )
        };
        let key = live.songs().rows[0].song.key.clone();
        assert_eq!(shown(&live), (9, 4, "the bass".to_owned(), mo_library::STATUSES[0].to_owned(), 1));
        // Both copies get the status, so both are organised: the one shown stays.
        assert!(live.give(&key, &[9], &Change::Status("Mixing".into())).unwrap().differs);
        assert!(live.saves.iter().all(|s| s.status == "Mixing"), "rule 14: the copy gets it too");
        assert_eq!(shown(&live), (9, 4, "the bass".to_owned(), "Mixing".to_owned(), 1));
        assert!(live.choices.is_kept("E:\\Music\\dub\\Didums_3.flp"));
        // And so it does when the stars it was shown for go.
        assert!(live.give(&key, &[9], &Change::Rating(0)).unwrap().differs);
        assert_eq!(shown(&live).0, 9);
        // Noted once: a change finds it noted already.
        assert!(live.given_to(&key, &[9], &Change::Rating(2)).unwrap().keep.is_empty());
        // The song's copy found first, organised, stays shown after a change anyway: nothing is noted for it (rule 23).
        let first = Save { rating: 2, ..counted(save(1, "D:\\Old\\dub", "Didums_3")) };
        let mut live = super::tests::live(vec![first, counted(save(9, "E:\\Music\\dub", "Didums_3"))]);
        assert_eq!(shown(&live).0, 1);
        assert!(live.give(&key, &[1], &Change::Status("Mixing".into())).unwrap().differs);
        assert_eq!(shown(&live).0, 1);
        assert!(!live.choices.is_kept("D:\\Old\\dub\\Didums_3.flp"));
        // Unless the change takes away what kept it shown, and the copy has something of its own (a status the C# app
        // gave it): then it's noted.
        let first = Save { rating: 2, ..counted(save(1, "D:\\Old\\dub", "Didums_3")) };
        let later = Save { status: "Arranging".into(), ..counted(save(9, "E:\\Music\\dub", "Didums_3")) };
        let mut live = super::tests::live(vec![first, later]);
        assert_eq!(shown(&live).0, 1);
        let given = live.given_to(&key, &[1], &Change::Rating(0)).unwrap();
        assert_eq!(
            given.keep,
            [KeepCopy {
                shown: "D:\\Old\\dub\\Didums_3.flp".into(),
                copies: vec!["E:\\Music\\dub\\Didums_3.flp".into()]
            }]
        );
        assert!(live.give(&key, &[1], &Change::Rating(0)).unwrap().differs);
        assert_eq!(shown(&live).0, 1);
    }

    /// Review SS-2: a tag you took off a save for hardware it uses isn't put back when the save is read again; one for
    /// hardware it starts using is put on.
    #[test]
    fn a_hardware_tag_taken_off_stays_off_when_its_save_is_read_again() {
        let old = Save { hardware: vec!["Digitakt".into()], tags: vec!["dark".into()], ..Save::default() };
        let mut again = Save { hardware: vec!["Digitakt".into()], ..Save::default() };
        keep_your_fields(&mut again, &old);
        assert_eq!(again.tags, ["dark"]);
        let mut more = Save { hardware: vec!["Digitakt".into(), "Analog Rytm".into()], ..Save::default() };
        keep_your_fields(&mut more, &old);
        assert_eq!(more.tags, ["dark", "analog rytm"]);
        // A save read for the first time gets one for each.
        let mut new = Save { hardware: vec!["Digitakt".into()], ..Save::default() };
        add_hardware_tags(&mut new, &[]);
        assert_eq!(new.tags, ["digitakt"]);
        // The song's next save, using the same hardware: not for one taken off the save before it, and one for each
        // other.
        let before =
            Save { hardware: vec!["Digitakt".into()], tags: vec!["dark".into()], ..save(1, "C:\\M", "Night_1") };
        let next = || Save { hardware: vec!["Digitakt".into(), "Analog Rytm".into()], ..save(2, "C:\\M", "Night_2") };
        let mut new = next();
        let taken_off = live(vec![before.clone()]).inherit(&mut new);
        add_hardware_tags(&mut new, &taken_off);
        assert_eq!(new.tags, ["dark", "analog rytm"]);
        // Still on the save before it, it goes on the next.
        let before = Save { tags: vec!["dark".into(), "digitakt".into()], ..before };
        let mut new = next();
        let taken_off = live(vec![before]).inherit(&mut new);
        add_hardware_tags(&mut new, &taken_off);
        assert_eq!(new.tags, ["dark", "digitakt", "analog rytm"]);
    }

    /// Review SS-2: a tag put on a song goes on every save with the tags the song shows, but not the newest save's own
    /// hardware tags, which stay on it by themselves.
    #[test]
    fn a_tag_put_on_doesnt_tag_older_saves_with_the_newest_s_hardware() {
        let newest = Save {
            hardware: vec!["Digitakt".into()],
            tags: vec!["dark".into(), "digitakt".into()],
            ..save(2, "C:\\Music\\Night", "Night_2")
        };
        let mut live = live(vec![newest, save(1, "C:\\Music\\Night", "Night_1")]);
        let key = live.songs().rows[0].song.key.clone();
        assert!(live.give(&key, &[2], &Change::AddTag("live".into())).unwrap().differs);
        assert_eq!(live.saves[0].tags, ["dark", "digitakt", "live"]);
        assert_eq!(live.saves[1].tags, ["dark", "live"]);
        assert_eq!(live.songs().rows[0].tags, ["dark", "digitakt", "live"]);
        // A hardware tag the song shows from an older save (the newest has none) goes on the newest too: it would
        // stop showing otherwise.
        let older = || Save { tags: vec!["digitakt".into(), "dark".into()], ..save(1, "C:\\Music\\Day", "Day_1") };
        let newest = || Save { hardware: vec!["Digitakt".into()], ..save(2, "C:\\Music\\Day", "Day_2") };
        let mut put_on = self::live(vec![newest(), older()]);
        let key = put_on.songs().rows[0].song.key.clone();
        assert_eq!(put_on.songs().rows[0].tags, ["digitakt", "dark"]);
        assert!(put_on.give(&key, &[2], &Change::AddTag("live".into())).unwrap().differs);
        assert_eq!(put_on.songs().rows[0].tags, ["digitakt", "dark", "live"]);
        let mut taken_off = self::live(vec![newest(), older()]);
        assert!(taken_off.give(&key, &[2], &Change::RemoveTag("dark".into())).unwrap().differs);
        assert_eq!(taken_off.songs().rows[0].tags, ["digitakt"]);
    }

    /// Review of #748: a to-do added, ticked or taken off changes the list the song shows on every save, whatever
    /// list the card had (one made before the last change kept), and a save that hadn't got the list gets it.
    #[test]
    fn a_to_do_change_goes_to_the_list_the_song_shows_on_every_save() {
        let todo = |text: &str, added: i64| mo_library::Todo { text: text.into(), done: false, added };
        let older = Save { todos: vec![todo("A", 1)], ..save(1, "C:\\Music\\Night", "Night_1") };
        let mut live = live(vec![save(2, "C:\\Music\\Night", "Night_2"), older]);
        let key = live.songs().rows[0].song.key.clone();
        assert!(live.give(&key, &[2], &Change::AddTodo(todo("B", 2))).unwrap().differs);
        assert_eq!(live.saves[0].todos, [todo("A", 1), todo("B", 2)], "the newest gets the list the song showed");
        assert_eq!(live.saves[1].todos, live.saves[0].todos);
        // A tick from a card that never saw B still leaves B.
        let tick = Change::TickTodo { text: "A".into(), added: 1, done: true };
        assert!(live.give(&key, &[2], &tick).unwrap().differs);
        assert_eq!(live.songs().rows[0].todos, [mo_library::Todo { done: true, ..todo("A", 1) }, todo("B", 2)]);
        assert!(live.give(&key, &[2], &Change::RemoveTodo { text: "A".into(), added: 1 }).unwrap().differs);
        assert_eq!(live.songs().rows[0].todos, [todo("B", 2)]);
        assert!(!live.give(&key, &[2], &Change::RemoveTodo { text: "A".into(), added: 1 }).unwrap().differs);
    }

    /// Review SZ-2: a song that shows the most to-dos it can have takes no more, and one that has more (from before
    /// the limit was kept) can still be ticked and made shorter.
    #[test]
    fn a_full_to_do_list_takes_no_more_but_can_be_ticked_and_shortened() {
        let todo = |text: &str, added: i64| mo_library::Todo { text: text.into(), done: false, added };
        let most = mo_library::song_fields::MOST_TODOS as i64;
        let full = Save { todos: (0..most).map(|n| todo("x", n)).collect(), ..save(1, "C:\\Music\\Night", "Night_1") };
        let mut live = live(vec![full]);
        let key = live.songs().rows[0].song.key.clone();
        let why = live.give(&key, &[1], &Change::AddTodo(todo("one more", 999))).unwrap_err();
        assert!(why.to_string().contains("to-dos at most"), "{why}");
        assert_eq!(live.saves[0].todos.len(), most as usize, "nothing changed");
        // Over the most: ticked, taken off, and with room again, added to.
        live.saves[0].todos.push(todo("x", most));
        let tick = Change::TickTodo { text: "x".into(), added: 3, done: true };
        assert!(live.give(&key, &[1], &tick).unwrap().differs);
        for added in [0, 1] {
            assert!(live.give(&key, &[1], &Change::RemoveTodo { text: "x".into(), added }).unwrap().differs);
        }
        assert_eq!(live.saves[0].todos.len(), most as usize - 1);
        assert!(live.give(&key, &[1], &Change::AddTodo(todo("one more", 999))).unwrap().differs);
        assert!(live.give(&key, &[1], &Change::AddTodo(todo("and another", 1000))).is_err());
    }

    /// Review SS-2: taking off the last tag a song shows leaves it with none, rather than an older save's it never
    /// showed; taking one off of several leaves the others.
    #[test]
    fn a_tag_taken_off_leaves_the_tags_the_song_showed() {
        let tagged = |id: i64, name: &str, tags: &[&str]| Save {
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            ..save(id, "C:\\Music\\Didums", name)
        };
        let saves =
            || vec![tagged(3, "Didums_3", &[]), tagged(2, "Didums_2", &["techno"]), tagged(1, "Didums_1", &["dub"])];
        let mut more = saves();
        more[1].tags.push("house".into());
        let (mut one, mut two) = (live(saves()), live(more));
        let card = |live: &Live| live.songs().rows.remove(0).tags;
        let key = one.songs().rows[0].song.key.clone();
        // The newest save has none, so the card shows Didums_2's.
        assert_eq!(card(&one), ["techno"]);
        assert!(one.give(&key, &[3], &Change::RemoveTag("Techno".into())).unwrap().differs);
        assert!(card(&one).is_empty(), "Didums_1's tag doesn't show through");
        assert!(one.saves.iter().all(|s| s.tags.is_empty()));
        // With two shown, the other stays on the card (on every save, so nothing older shows through either).
        assert_eq!(card(&two), ["techno", "house"]);
        assert!(two.give(&key, &[3], &Change::RemoveTag("techno".into())).unwrap().differs);
        assert_eq!(card(&two), ["house"]);
        assert_eq!(two.saves[0].tags, ["house"]);
    }

    /// Review SG-6: a save named to read again for its plugins, on a drive that's away, stays as it was, walked or not,
    /// and is read again once its drive is back; its folder isn't looked in again for a minute. One whose folder is
    /// there and file isn't has gone, and so has one whose folder has gone from a drive that's there.
    #[test]
    fn a_save_to_read_again_on_a_drive_thats_away_isnt_marked_missing() {
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        // A drive that isn't plugged in.
        let away = if cfg!(windows) {
            let free = ('D'..='Z').rev().find(|l| !std::path::Path::new(&format!("{l}:\\")).exists()).unwrap();
            PathBuf::from(format!("{free}:\\Songs"))
        } else {
            PathBuf::from("/mnt/no drive plugged in for the test/Songs")
        };
        let at = |folder: &std::path::Path, name: &str| folder.join(format!("{name}.flp")).display().to_string();
        let mut away_save = save(1, "x", "Night_1");
        away_save.path = at(&away, "Night_1");
        let mut gone_save = save(2, "x", "Day_1");
        gone_save.path = at(here, "Day_1 is no file here");
        let mut folder_gone_save = save(3, "x", "Dusk_1");
        folder_gone_save.path = at(&here.join("no such folder"), "Dusk_1");
        let mut live = live(vec![away_save, gone_save, folder_gone_save]);
        live.roots = vec![away.display().to_string()];
        live.reread.insert(1);
        // Walked (the catch-up at the start): the walk holds it back, and it's left to the walk.
        assert_eq!(live.catch_up().gone, 0);
        assert!(!live.saves[0].file_missing);
        assert!(live.away.is_empty(), "its folder isn't looked in twice");
        // Not walked (a batch from the folder watch): left for later too; the other two have gone.
        live.reread.extend([2, 3]);
        assert_eq!(live.update(&Changes::default()).gone, 2);
        assert!(!live.saves[0].file_missing && live.saves[1].file_missing && live.saves[2].file_missing);
        assert!(live.reread.contains(&1), "read again once its drive is back");
        assert!(live.to_mark.contains(&2) && live.to_mark.contains(&3) && !live.to_mark.contains(&1));
        assert_eq!(
            live.away.keys().collect::<Vec<_>>(),
            [&folder_key(&live.saves[0].path)],
            "not looked in for a minute"
        );
        // A folder found away a moment ago isn't looked in again, so a save there that has gone isn't marked yet;
        // once the minute has passed it's looked in, and the save is marked.
        let mut dawn = save(4, "x", "Dawn_1");
        dawn.path = at(here, "Dawn_1 is no file here");
        let dawn_folder = folder_key(&dawn.path);
        live.saves.push(dawn);
        live.reread.insert(4);
        live.away.insert(dawn_folder.clone(), Instant::now());
        assert_eq!(live.update(&Changes::default()).gone, 0);
        assert!(!live.saves[3].file_missing);
        let a_minute_ago = Instant::now().checked_sub(AWAY_AGAIN_AFTER).expect("the clock has run a minute");
        live.away.insert(dawn_folder, a_minute_ago);
        assert_eq!(live.update(&Changes::default()).gone, 1);
        assert!(live.saves[3].file_missing);
    }

    /// ZD-4 of the 22 Dec review: anything that stopped a file being looked at was taken for the file having gone, so a
    /// drive that dropped out as its saves were looked at had them marked missing.
    #[test]
    fn a_save_on_a_drive_that_dropped_out_isnt_marked_missing() {
        let dir = std::env::temp_dir().join(format!("mo-live-dropped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (here, dropped) = (dir.join("here"), dir.join("dropped"));
        std::fs::create_dir_all(&here).unwrap();
        let at = |folder: &std::path::Path, name: &str| folder.join(format!("{name}.flp")).display().to_string();
        let paths = [at(&dropped, "Night_1"), at(&here, "Day_1")];
        let mut saves = vec![save(1, "x", "Night_1"), save(2, "x", "Day_1")];
        for (s, path) in saves.iter_mut().zip(&paths) {
            s.path.clone_from(path);
        }
        let mut live = live(saves);
        live.roots = vec![dropped.display().to_string(), here.display().to_string()];
        // More saves there waiting to be tried again: none is asked for on its own, each waiting for the dead drive.
        let waiting: Vec<String> = (2..12).map(|n| at(&dropped, &format!("Night_{n}"))).collect();
        live.retry.extend(waiting.iter().map(|w| (w.clone(), TRIES)));
        let updated = live.update(&Changes { files: [&paths[..], &waiting[..]].concat(), ..Changes::default() });
        assert_eq!(updated.gone, 1);
        assert!(!live.saves[0].file_missing, "its project folder isn't there");
        assert!(live.saves[1].file_missing, "its folder is there and it isn't");
        assert!(live.retry.is_empty(), "the folder watch waits for the drive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same for a file that can't be looked at though its project folder is there: asked for a few times more, then
    /// left as it was.
    #[cfg(unix)]
    #[test]
    fn a_save_that_cant_be_looked_at_just_now_stays_as_it_was() {
        let dir = std::env::temp_dir().join(format!("mo-live-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A link that goes round in a circle: there, and it can't be looked at.
        let night = dir.join("Night_1.flp");
        std::os::unix::fs::symlink(&night, &night).unwrap();
        let mut held = save(1, "x", "Night_1");
        held.path = night.display().to_string();
        let mut live = live(vec![held]);
        live.roots = vec![dir.display().to_string()];
        let mut changes = Changes { files: vec![night.display().to_string()], ..Changes::default() };
        for _ in 0..TRIES {
            assert_eq!(live.update(&changes).gone, 0);
            match live.retries() {
                Some(again) => changes = again,
                None => break,
            }
        }
        assert!(live.retry.is_empty() && !live.saves[0].file_missing);
        // Looked at again after one try, and as it was: it isn't waited for any more.
        live.update(&changes);
        assert_eq!(live.retry.len(), 1);
        std::fs::remove_file(&night).unwrap();
        std::fs::write(&night, tiny_flp()).unwrap();
        let meta = std::fs::metadata(&night).unwrap();
        live.saves[0].mtime = scan::mtime(&meta);
        live.saves[0].size = i64::try_from(meta.len()).unwrap();
        let again = live.retries().unwrap();
        live.update(&again);
        assert!(live.retry.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ZD-3 and ZD-7 of the 22 Dec review: folders are looked through again away from the page's thread, and what that
    /// finds is taken in as a walk's is; the folder links are kept for the watch, and one on its own is looked through
    /// on its own.
    #[cfg(unix)]
    #[test]
    fn what_a_look_away_from_the_page_finds_is_taken_in() {
        let dir = std::env::temp_dir().join(format!("mo-live-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (songs, other) = (dir.join("Songs"), dir.join("Other drive"));
        std::fs::create_dir_all(&songs).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let link = songs.join("Old");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let link = link.display().to_string();
        std::fs::write(songs.join("Day_1.flp"), tiny_flp()).unwrap();
        std::fs::write(other.join("Night_1.flp"), tiny_flp()).unwrap();
        let root = songs.display().to_string();
        let mut live = live(Vec::new());
        live.roots = vec![root.clone()];
        assert_eq!(live.catch_up().new, 2);
        assert_eq!(live.links(), std::slice::from_ref(&link));
        // A burst Windows said nothing of: a new save, and one gone.
        // (Saved at another time than the one gone: the same time, size and folder would be that one renamed.)
        write_at(&songs.join("Dusk_1.flp"), &tiny_flp(), 7);
        std::fs::remove_file(songs.join("Day_1.flp")).unwrap();
        std::fs::write(other.join("Night_2.flp"), tiny_flp()).unwrap();
        // The link is watched on its own, so it's passed over: nothing in it is read, nor taken for gone.
        let apart = Look { pass_over: live.links().to_vec(), ..live.look(std::slice::from_ref(&root)) };
        let looked = live.looked(apart.run());
        assert_eq!((looked.read.as_slice(), looked.gone), (["Dusk_1".to_owned()].as_slice(), 1));
        assert_eq!(live.links(), std::slice::from_ref(&link));
        let behind = live.looked(live.look(std::slice::from_ref(&link)).run());
        assert_eq!((behind.read.as_slice(), behind.gone), (["Night_2".to_owned()].as_slice(), 0));
        assert_eq!(live.links(), std::slice::from_ref(&link), "still a link to watch");
        // Nothing changed: nothing read. One taken off on Settings meanwhile: nothing taken in.
        assert!(live.looked(live.look(std::slice::from_ref(&root)).run()).is_empty());
        std::fs::write(songs.join("Dawn_1.flp"), tiny_flp()).unwrap();
        let late = live.look(std::slice::from_ref(&root)).run();
        live.set_roots(vec![other.display().to_string()]);
        assert!(live.looked(late).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The review of the 22 Dec fixes: a look through one project folder, or a walk of one just added, followed a link
    /// into another one, and every song there was listed a second time for good.
    #[cfg(unix)]
    #[test]
    fn a_link_into_another_project_folder_isnt_followed_when_one_is_looked_through() {
        let dir = std::env::temp_dir().join(format!("mo-live-link-into-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let at = |name: &str| dir.join(name).display().to_string();
        for (folder, song) in [("Bitwig", "Day_1"), ("FL", "Night_1"), ("Studio One", "Dusk_1")] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(dir.join(folder).join(format!("{song}.flp")), tiny_flp()).unwrap();
        }
        std::os::unix::fs::symlink(dir.join("FL"), dir.join("Bitwig/FL")).unwrap();
        std::os::unix::fs::symlink(dir.join("FL"), dir.join("Studio One/FL")).unwrap();
        let mut live = live(Vec::new());
        live.roots = vec![at("Bitwig"), at("FL")];
        assert_eq!(live.catch_up().new, 2);
        assert!(live.links().is_empty());
        // Ten minutes on, one of them alone; then when too much changed in it to say what; then one added on Settings.
        assert!(live.looked(live.look(&[at("Bitwig")]).run()).is_empty());
        assert!(live.update(&Changes { overflowed: vec![at("Bitwig")], ..Changes::default() }).is_empty());
        live.set_roots(vec![at("Bitwig"), at("FL"), at("Studio One")]);
        let added = live.update(&Changes { overflowed: vec![at("Studio One")], ..Changes::default() });
        assert_eq!(added.read, ["Dusk_1"]);
        assert!(live.links().is_empty(), "nor is the link watched");
        // Links that led to a drive that was away, back now, where a project folder is and another link leads: let go.
        live.links = vec![at("Bitwig/FL"), at("Studio One/FL")];
        assert!(live.looked(live.look(&[at("Bitwig/FL"), at("Studio One/FL")]).run()).is_empty());
        assert!(live.links().is_empty());
        assert_eq!(names(&live), ["Day_1", "Dusk_1", "Night_1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn save(id: i64, folder: &str, name: &str) -> Save {
        Save {
            id,
            path: format!("{folder}\\{name}.flp"),
            name: name.into(),
            daw: "FL Studio".into(),
            folder: folder.into(),
            size: 1000,
            mtime: 1_700_000_000 + id,
            ..Save::default()
        }
    }

    #[test]
    fn a_songs_newest_save_is_read_for_its_shape_once_and_its_guess_can_be_put_away() {
        use mo_formats::shape::Shape;
        use mo_library::song_writes::ShapeRead;
        let mut live =
            super::tests::live(vec![save(1, "E:\\Music\\Kite", "Kite_1"), save(2, "E:\\Music\\Kite", "Kite_2")]);
        let to_read = live.shapes_to_read();
        assert_eq!(to_read.iter().map(|t| t.id).collect::<Vec<_>>(), [2], "only the newest save");
        let shape = Shape { seconds: 200.0, bars: 100.0, markers: 4, tracks: 2, ..Shape::default() };
        let found = mo_formats::shape::Found { shape: Some(shape), sketch: None };
        assert!(live.set_shapes(vec![ShapeRead { id: 2, mtime: 1_700_000_002, size: 1000, found }]).unwrap());
        assert!(live.shapes_to_read().is_empty(), "read once");
        let songs = live.songs();
        assert_eq!(songs.rows[0].guess.as_ref().map(|g| g.stage), Some("Arranging"));
        assert_eq!(songs.suggestion(0).map(|g| g.stage), Some("Arranging"));
        assert!(live.put_away(2, 1_700_000_002).unwrap(), "held here only: no songs.db");
        assert_eq!(live.songs().suggestion(0), None, "not for this save");
        // Saved again: read again, and guessed afresh; handed out once.
        live.saves[1].mtime += 60;
        assert_eq!(live.shapes_to_read().len(), 1);
        assert!(live.shapes_to_read().is_empty(), "not again while it's being read, or couldn't be");
        assert_eq!(live.songs().rows[0].guess, None, "the old shape is of another file");
    }

    #[test]
    fn a_plugin_measure_wakes_the_watch_with_no_file_changed() {
        // Review G-3 (and of #406): the Songs watch only calls update when it has something, so a measure kept while
        // no project file changes is one too; looked at once, then not again.
        let mut l = live(Vec::new());
        assert!(l.retries().is_none());
        l.measures_seen = plugin_writes::measures_kept().wrapping_add(1);
        let woke = l.retries().expect("a measure to look at");
        assert!(woke.files.is_empty());
        l.update(&woke);
        assert!(l.retries().is_none());
    }

    /// Review SG-12: what songs.db refuses (not busy for a moment, which is tried again soon), the note that the
    /// muted samples are mended or a look again at which plugins are installed, isn't asked again at every pass.
    #[test]
    fn what_songs_db_refuses_isnt_asked_again_at_every_pass() {
        let mut l = live(Vec::new());
        l.writes = Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("no such songs.db"));
        // The note alone to keep, refused: tried again in a minute, not at every pass.
        l.mend = Mend::Reading { ids: HashSet::new(), owed: HashSet::new(), read: HashSet::new() };
        assert!(l.note_to_keep());
        let kept = l.keep().unwrap().unwrap();
        assert!(kept.not_noted.is_some() && !kept.written.mended, "{kept:?}");
        assert!(!l.note_to_keep());
        assert!(l.keep().is_none());
        l.note_after = Some(Instant::now());
        assert!(l.note_to_keep(), "and then tried again");
        // A measure kept and the look again failing: the watch isn't woken for it again until a minute has passed.
        l.measures_seen = plugin_writes::measures_kept().wrapping_add(1);
        let woke = l.retries().expect("a measure to look at");
        l.update(&woke);
        assert!(l.retries().is_none(), "it waits a minute");
        l.recheck_after = Some(Instant::now());
        assert!(l.retries().is_some(), "and then tries again");
    }

    #[test]
    fn the_card_says_what_changed() {
        let one = Updated { read: vec!["Night Drive_15".into()], ..Updated::default() };
        assert_eq!(
            one.card(),
            ("Updated Night Drive_15".into(), "Saved in its folder, so the app read it again".into())
        );
        let some = Updated {
            read: vec!["a".into(), "b".into()],
            moved: vec!["c".into()],
            gone: 1,
            mended: 7,
            ..Updated::default()
        };
        assert_eq!(some.card(), ("Updated 4 projects".into(), "2 saved, 1 moved, 1 missing".into()));
        let gone = Updated { gone: 1, ..Updated::default() };
        assert_eq!(gone.card(), ("Updated 1 project".into(), "Missing: moved or deleted".into()));
        let moved = Updated { moved: vec!["Night_11".into()], ..Updated::default() };
        assert_eq!(moved.card(), ("Updated Night_11".into(), "Found in its new folder".into()));
        let renamed = Updated { renamed: 1, ..moved };
        assert_eq!(renamed.card(), ("Updated Night_11".into(), "Found under its new name".into()));
        // A first look at a folder: every save read is new, so they're found, not updated.
        let found = Updated { read: vec!["a".into(), "b".into()], new: 2, first_look: true, ..Updated::default() };
        assert_eq!(found.card(), ("Found 2 projects".into(), "New in your project folders, now listed".into()));
        let first = Updated { read: vec!["Night_1".into()], new: 1, first_look: true, ..Updated::default() };
        assert_eq!(first.card(), ("Found Night_1".into(), "New in your project folders".into()));
        // A new save the watch sees (Save new version) is still an update.
        let saved = Updated { read: vec!["Night_2".into()], new: 1, ..Updated::default() };
        assert_eq!(saved.card(), ("Updated Night_2".into(), "Saved in its folder, so the app read it again".into()));
        assert!(Updated::default().is_empty());
        // Saves read again only to mend their muted samples are kept, but not on the card.
        let mended = Updated { mended: 3, ..Updated::default() };
        assert!(!mended.is_empty() && !mended.for_card());
        assert!(some.for_card());
    }

    #[test]
    fn a_save_read_again_keeps_your_fields() {
        let old = Save {
            status: "Mixing".into(),
            rating: 4,
            favourite: true,
            tags: vec!["dark".into()],
            note_count: 512,
            ..Save::default()
        };
        let mut new = Save { tempo: Some(140.0), ..Save::default() };
        keep_your_fields(&mut new, &old);
        assert_eq!((new.status.as_str(), new.rating, new.favourite, new.note_count), ("Mixing", 4, true, 512));
        assert_eq!((new.tags.len(), new.tempo), (1, Some(140.0)));
    }

    /// The whole-app review of 19 Dec, ZD-1: the key and counts of notes and bars the C# app worked out stayed on a
    /// file that had been saved over, wrong for good.
    #[test]
    fn what_was_worked_out_from_the_old_file_goes_once_its_saved_over() {
        let old = Save {
            note_count: 512,
            length_bars: 64,
            detected_key: "F min".into(),
            size: 10,
            mtime: 5,
            ..Save::default()
        };
        let read = |size, mtime| {
            let mut new = Save { size, mtime, ..Save::default() };
            keep_your_fields(&mut new, &old);
            (new.note_count, new.length_bars, new.detected_key)
        };
        assert_eq!(read(10, 5), (512, 64, "F min".to_owned()));
        for changed in [read(11, 5), read(10, 6)] {
            assert_eq!(changed, (-1, -1, String::new()));
        }
    }

    #[test]
    fn a_new_save_takes_over_the_song_s_fields() {
        let mut eleven = save(1, "C:\\Music\\Night", "Night_11");
        eleven.status = "Mixing".into();
        eleven.rating = 3;
        eleven.tags = vec!["dark".into(), "digitakt".into()];
        eleven.hardware = vec!["Digitakt".into()];
        let mut ten = save(2, "C:\\Music\\Night", "Night_10");
        ten.rating = 1;
        let other = Save { rating: 5, ..save(3, "C:\\Music\\Night", "Day_40") };
        let live = live(vec![eleven, ten, other]);
        let mut twelve = save(100, "C:\\Music\\Night", "Night_12");
        live.inherit(&mut twelve);
        assert_eq!((twelve.status.as_str(), twelve.rating), ("Mixing", 3));
        assert_eq!(twelve.tags, vec!["dark".to_owned()]);
    }

    #[test]
    fn a_save_dated_still_to_come_isnt_taken_for_the_last_one_saved() {
        // 1 Jan 2100: no clue to when the save was written (mo_formats::dates).
        const TO_COME: i64 = 4_102_444_800;
        let real = Save { rating: 3, ..save(1, "C:\\Music\\Night", "Night_5") };
        let to_come = Save { rating: 5, mtime: TO_COME, ..save(2, "C:\\Music\\Night", "Night 5") };
        let live = live(vec![real, to_come]);
        // Of the two saves numbered just below Night_6, the one with a real date.
        let mut six = save(100, "C:\\Music\\Night", "Night_6");
        live.inherit(&mut six);
        assert_eq!(six.rating, 3);
        // Night_1 has none numbered below it, so it takes over from the last one saved: the newest with a real date.
        let mut one = save(101, "C:\\Music\\Night", "Night_1");
        live.inherit(&mut one);
        assert_eq!(one.rating, 3);
    }

    #[test]
    fn a_moved_file_is_the_missing_save_it_was() {
        let mut old = save(7, "C:\\Music\\Old", "Night_11");
        old.file_missing = true;
        let live = live(vec![old.clone(), save(8, "C:\\Music\\Old", "Night_10")]);
        let moved = Save { path: "D:\\Night_11.flp".into(), folder: "D:".into(), ..old.clone() };
        assert_eq!(live.moved_from(&moved, &HashSet::new()), Some(0));
        assert_eq!(live.moved_from(&Save { size: 2, ..moved.clone() }, &HashSet::new()), None);
        // Two to choose from: neither.
        let twice = self::live(vec![old.clone(), Save { id: 9, ..old }]);
        assert_eq!(twice.moved_from(&moved, &HashSet::new()), None);
    }

    /// The whole-app review of 19 Dec, ZD-5.
    #[test]
    fn a_file_renamed_in_place_is_the_missing_save_it_was() {
        let none = HashSet::new();
        let old = Save { file_missing: true, ..save(7, "C:\\Music", "Untitled_5") };
        let renamed = Save { mtime: old.mtime, ..save(0, "C:\\Music", "Sunset") };
        let other = save(8, "C:\\Music", "Day_2");
        assert_eq!(live(vec![other.clone(), old.clone()]).moved_from(&renamed, &none), Some(1));
        // In another folder under another name, or changed since: nothing says it's the same.
        let elsewhere = Save { mtime: old.mtime, ..save(0, "D:\\Music", "Sunset") };
        assert_eq!(live(vec![old.clone()]).moved_from(&elsewhere, &none), None);
        assert_eq!(live(vec![old.clone()]).moved_from(&Save { mtime: 1, ..renamed.clone() }, &none), None);
        // Two it could be: neither.
        let twin = Save { mtime: old.mtime, file_missing: true, ..save(9, "C:\\Music", "Untitled_6") };
        assert_eq!(live(vec![old.clone(), twin]).moved_from(&renamed, &none), None);
        // The new name makes it a save of a song that's there: that song's fields stand, not the old one's. A save
        // of the same song renamed with it is no other song.
        let day = Save { mtime: old.mtime, ..save(0, "C:\\Music", "Day_3") };
        let both = live(vec![other, old.clone()]);
        assert_eq!(both.moved_from(&day, &none), None);
        assert_eq!(both.moved_from(&day, &HashSet::from([0])), Some(1));
        // A new number for the same song is the same save.
        let six = Save { mtime: old.mtime, ..save(0, "C:\\Music", "Untitled_6") };
        assert_eq!(live(vec![old, save(3, "C:\\Music", "Untitled_4")]).moved_from(&six, &none), Some(0));
    }

    /// Writes a file, last changed at `at` (Unix seconds, from 1,700,000,000 on).
    fn write_at(path: &Path, bytes: &[u8], at: u64) {
        std::fs::write(path, bytes).unwrap();
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + at);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
    }

    /// A songs.db of a test's own, with one project folder ("Projects", beside it) and these settings.
    fn library_in(name: &str, settings: &[(&str, String)]) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        std::fs::create_dir_all(&projects).unwrap();
        let old = rusqlite::Connection::open(dir.join("library.db")).unwrap();
        old.execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE roots (path TEXT PRIMARY KEY);
             CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                 name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);",
        )
        .unwrap();
        old.execute("INSERT INTO roots VALUES (?1)", [projects.display().to_string()]).unwrap();
        for (key, value) in settings {
            old.execute("INSERT INTO settings VALUES (?1, ?2)", [*key, value]).unwrap();
        }
        drop(old);
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        (dir, projects, songs)
    }

    fn open(songs: &Path) -> Live {
        let lib = Library::open_read_only(songs).unwrap();
        let note = songs.with_file_name(space_fix_note::FILE_NAME);
        Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.to_owned()).with_fix_note(note)
    }

    fn names(live: &Live) -> Vec<&str> {
        let mut names: Vec<&str> = live.saves.iter().map(|s| s.name.as_str()).collect();
        names.sort_unstable();
        names
    }

    /// The whole-app review of 19 Dec, ZD-0 and ZC-1 to ZC-3: a "(fixed)" project never got in the library, so Free the
    /// space could bin a sample it used, Backup left its sounds out and the Songs page kept opening the old save.
    #[test]
    fn a_fixed_project_joins_its_song_once_its_more_than_what_fix_wrote() {
        let (dir, projects, songs) = library_in("mo-live-fixed", &[]);
        let note = dir.join(space_fix_note::FILE_NAME);
        space_fix_note::begin(&note);
        let recipe = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mo-formats/tests/fixtures/recipe/bitwig/MO Recipe 02 notes.bwproject");
        let bitwig = std::fs::read(recipe).unwrap();
        let at = |name: &str| projects.join(name);
        // Three songs, each fixed: "(fixed)" projects just as Fix wrote them, on its note.
        for (n, song) in ["Dawn", "Dusk", "Night"].iter().enumerate() {
            write_at(&at(&format!("{song}_2.bwproject")), &bitwig, n as u64);
            write_at(&at(&format!("{song}_2 (fixed).bwproject")), &bitwig, 100 + n as u64);
            space_fix_note::wrote(&note, &at(&format!("{song}_2 (fixed).bwproject")));
        }
        // One you named so yourself in another DAW, and one the note doesn't have (saved in, or its note lost).
        write_at(&at("Loop (fixed).flp"), &tiny_flp(), 5);
        write_at(&at("Mist.bwproject"), &bitwig, 6);
        write_at(&at("Mist (fixed 2).bwproject"), &bitwig, 7);
        std::fs::File::options()
            .write(true)
            .open(at("Mist (fixed 2).bwproject"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .unwrap();

        // The first start with this: the walk finds them all, and reads the ones that are more than Fix's own.
        let mut live = open(&songs);
        assert_eq!(live.catch_up().new, 6);
        let listed = ["Dawn_2", "Dusk_2", "Loop (fixed)", "Mist", "Mist (fixed 2)", "Night_2"];
        assert_eq!(names(&live), listed);
        live.keep().unwrap().unwrap();
        assert_eq!(live.library_has_all(), Ok(()), "and the library has every save now");
        let key = |live: &Live, song: &str| {
            live.songs().rows.iter().find(|r| r.song.name == song).map(|r| r.song.key.clone()).unwrap()
        };
        let night = key(&live, "Night");
        live.give(&night, &[], &Change::Rating(4)).unwrap();
        assert_eq!(live.songs().rows.len(), 5, "each with its song");

        // Free the space marks Night's before the first copy goes: it isn't listed until Free knows the mark stays, as
        // it comes off again when nothing went.
        let fixed = at("Night_2 (fixed).bwproject");
        space_fix_note::freed(&note, &fixed, 100).unwrap();
        assert!(!live.fixed_due());
        space_fix_note::unfreed(&note, std::slice::from_ref(&fixed), 100);
        space_fix_note::marks_changed();
        assert!(live.fixed_due() && live.update(&Changes::default()).is_empty());
        assert_eq!(names(&live), listed);
        // This time copies went. Nothing changed its file, and it's read, with what you gave its song.
        space_fix_note::freed(&note, &fixed, 100).unwrap();
        space_fix_note::marks_changed();
        let woke = live.retries().expect("the watch is woken for it");
        assert_eq!(live.update(&woke).read, ["Night_2 (fixed)"]);
        // You save in Dusk's.
        let dusk = at("Dusk_2 (fixed).bwproject");
        write_at(&dusk, &bitwig, 500);
        let saved = Changes { files: vec![dusk.to_string_lossy().into_owned()], ..Changes::default() };
        assert_eq!(live.update(&saved).read, ["Dusk_2 (fixed)"]);
        // Dawn's save goes: its fixed project is all there is of it.
        std::fs::remove_file(at("Dawn_2.bwproject")).unwrap();
        let gone = at("Dawn_2.bwproject").to_string_lossy().into_owned();
        let done = live.update(&Changes { files: vec![gone], ..Changes::default() });
        assert_eq!((done.read, done.gone), (vec!["Dawn_2 (fixed)".to_owned()], 1));
        assert!(live.as_fixed.is_empty());
        live.keep().unwrap().unwrap();

        // Each song opens it now, at the next start too, and it's followed like any other save.
        let mut live = open(&songs);
        assert!(live.catch_up().is_empty());
        let rows = live.songs().rows;
        assert_eq!(rows.len(), 5);
        for song in ["Dawn", "Dusk", "Night", "Mist"] {
            let row = rows.iter().find(|r| r.song.name == song).unwrap();
            assert!(row.song.latest.name.contains("(fixed"), "{song} opens {}", row.song.latest.name);
            assert_eq!(row.song.save_count(), 2);
        }
        let row = rows.iter().find(|r| r.song.name == "Night").unwrap();
        assert_eq!(row.song.latest.rating, 4);

        // All Night's copies are put back, and the button for every fixed project takes its fixed project, still as Fix
        // wrote it: its song is left with no missing save, at the next start neither. Dusk's, which you saved in, is one
        // of yours, so it's shown as missing.
        space_fix_note::unfreed(&note, std::slice::from_ref(&fixed), 100);
        let went = [fixed, dusk].map(|f| {
            std::fs::remove_file(&f).unwrap();
            f.to_string_lossy().into_owned()
        });
        assert_eq!(live.update(&Changes { files: went.to_vec(), ..Changes::default() }).gone, 2);
        live.keep().unwrap().unwrap();
        for live in [live, open(&songs)] {
            let rows = live.songs().rows;
            let saves = |song: &str| -> Vec<(String, bool)> {
                let song = &rows.iter().find(|r| r.song.name == song).unwrap().song;
                song.saves().map(|s| (s.name.clone(), s.file_missing)).collect()
            };
            assert_eq!(saves("Night"), [("Night_2".to_owned(), false)]);
            assert_eq!(saves("Dusk"), [("Dusk_2".to_owned(), false), ("Dusk_2 (fixed)".to_owned(), true)]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The old C# app's own fixed copies still waiting for its Keep or Delete stay off the list, as they were, though
    /// the walk finds them again each time.
    #[test]
    fn the_old_apps_unanswered_fixed_copies_stay_out() {
        let dir = std::env::temp_dir().join(format!("mo-live-pending-{}", std::process::id()));
        let copy = dir.join("Projects").join("Night (fixed).flp");
        let (dir, projects, songs) =
            library_in("mo-live-pending", &[("fix_check:1", copy.to_string_lossy().into_owned())]);
        write_at(&projects.join("Night.flp"), &tiny_flp(), 1);
        write_at(&copy, &tiny_flp(), 2);
        let mut live = open(&songs);
        live.catch_up();
        assert_eq!(names(&live), ["Night"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fixed_save_takes_over_from_the_save_it_was_made_from() {
        let two = Save { rating: 2, ..save(1, "C:\\Music", "Night_2") };
        let three = Save { rating: 3, ..save(2, "C:\\Music", "Night_3") };
        let live = live(vec![two, three]);
        for (name, rating) in [("Night_2 (fixed)", 2), ("Night_3 (fixed 2)", 3), ("Night_4 (fixed)", 3)] {
            let mut new = save(9, "C:\\Music", name);
            live.inherit(&mut new);
            assert_eq!(new.rating, rating, "{name}");
        }
    }

    /// Which saves are one song, said on the card (Solomon, 23 Dec 2026): kept in the library, undone, and gone with a
    /// folder that's renamed. A song with a copy of its folder is joined and taken out with it.
    #[test]
    fn songs_are_joined_and_saves_split_off_and_it_stays_so() {
        let (_dir, projects, songs) = library_in("mo-live-say", &[]);
        for folder in ["Songs", "Copy"] {
            std::fs::create_dir_all(projects.join(folder)).unwrap();
        }
        let file = |folder: &str, name: &str| projects.join(folder).join(name);
        // Different sizes, so each is a file of its own.
        let write = |folder: &str, name: &str, n: usize| {
            let mut bytes = tiny_flp();
            bytes.extend(vec![0; n]);
            write_at(&file(folder, name), &bytes, n as u64);
        };
        for (n, name) in ["Night_1.flp", "Night_2.flp", "Night final.flp", "Sketch.flp", "Riff.flp"].iter().enumerate()
        {
            write("Songs", name, n + 1);
        }
        write("Copy", "Sketch.flp", 4);
        let mut live = open(&songs);
        live.catch_up();
        live.keep().unwrap().unwrap();
        let names = |live: &Live| {
            let mut names: Vec<(String, usize)> =
                live.songs().rows.iter().map(|r| (r.song.name.clone(), r.song.save_count())).collect();
            names.sort();
            names
        };
        let row = |live: &Live, name: &str| live.songs().rows.into_iter().find(|r| r.song.name == name).unwrap();
        let said = |live: &mut Live, say: Say| live.say(&say).unwrap();
        let listed = |of: &[(&str, usize)]| of.iter().map(|(n, c)| ((*n).to_owned(), *c)).collect::<Vec<_>>();
        assert_eq!(names(&live), listed(&[("Night", 3), ("Riff", 1), ("Sketch", 1)]));

        // Stars for both, then the sketch is joined to the night, with its copy: the night's stars stay.
        let (night, sketch) = (row(&live, "Night").song.key, row(&live, "Sketch").song.key);
        live.give(&night, &[], &Change::Rating(4)).unwrap();
        live.give(&sketch, &[], &Change::Rating(2)).unwrap();
        let joined = said(&mut live, Say::Join { song: sketch.clone(), into: night.clone() });
        assert_eq!((joined.show.as_deref(), joined.held_only), (Some(night.as_str()), false));
        assert_eq!(names(&live), listed(&[("Night", 4), ("Riff", 1)]));
        assert_eq!(row(&live, "Night").rating, 4, "though the sketch was saved last");
        // The same after a start.
        assert_eq!(names(&open(&songs)), listed(&[("Night", 4), ("Riff", 1)]));
        // Undone: both as they were, stars too.
        assert!(!live.take_back(&joined.undo).unwrap());
        assert_eq!((row(&live, "Night").rating, row(&live, "Sketch").rating), (4, 2));
        // Joined again and taken out by its card: its copy comes with it.
        said(&mut live, Say::Join { song: sketch.clone(), into: night.clone() });
        said(&mut live, Say::Leave { song: sketch.clone() });
        assert_eq!(names(&live), listed(&[("Night", 3), ("Riff", 1), ("Sketch", 1)]));

        // "Night final" split off, joined back to the song it's from: put back, not joined.
        let last = file("Songs", "Night final.flp").to_string_lossy().into_owned();
        let own = songs::split_key(&last);
        said(&mut live, Say::Own { save: last.clone(), song: night.clone() });
        assert_eq!(names(&live), listed(&[("Night", 2), ("Night final", 1), ("Riff", 1), ("Sketch", 1)]));
        said(&mut live, Say::Join { song: own.clone(), into: night.clone() });
        assert_eq!(names(&live), listed(&[("Night", 3), ("Riff", 1), ("Sketch", 1)]));
        assert!(!live.choices.is_split(&last) && live.choices.follow(&own) == own);
        let back = said(&mut live, Say::Own { save: last.clone(), song: night.clone() });
        assert_eq!(back.show, None, "the card stays on the song it was split from");
        assert_eq!(said(&mut live, Say::Back { save: last.clone() }).show, Some(night.clone()));

        // The folder renamed with everything in it, a save split off and a song joined: it holds, now and at the next
        // start.
        said(&mut live, Say::Own { save: last, song: night.clone() });
        let riff = row(&live, "Riff").song.key;
        said(&mut live, Say::Join { song: riff, into: night });
        let before = names(&live);
        assert_eq!(before, listed(&[("Night", 3), ("Night final", 1), ("Sketch", 1)]));
        std::fs::rename(projects.join("Songs"), projects.join("Tunes")).unwrap();
        live.catch_up();
        live.keep().unwrap().unwrap();
        let there = |live: &Live| -> Vec<(String, usize)> {
            let rows = live.songs().rows;
            let mut names: Vec<(String, usize)> = rows
                .iter()
                .filter(|r| !r.song.latest.file_missing)
                .map(|r| (r.song.name.clone(), r.song.saves().filter(|s| !s.file_missing).count()))
                .collect();
            names.sort();
            names
        };
        assert_eq!(there(&live), before);
        assert_eq!(there(&open(&songs)), before);
    }

    /// The names of the songs whose files are there, and how many saves each has.
    fn songs_there(live: &Live) -> Vec<(String, usize)> {
        let there = |r: &crate::songs::SongRow| r.song.saves().filter(|s| !s.file_missing).count();
        let mut names: Vec<(String, usize)> =
            live.songs().rows.iter().map(|r| (r.song.name.clone(), there(r))).filter(|(_, saves)| *saves > 0).collect();
        names.sort();
        names
    }

    /// `n` more bytes than another, so each is a file of its own.
    fn write_song(path: &Path, n: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = tiny_flp();
        bytes.extend(vec![0; n]);
        write_at(path, &bytes, n as u64);
    }

    fn there(of: &[(&str, usize)]) -> Vec<(String, usize)> {
        of.iter().map(|(name, saves)| ((*name).to_owned(), *saves)).collect()
    }

    fn row_of(live: &Live, name: &str) -> crate::songs::SongRow {
        live.songs().rows.into_iter().find(|r| r.song.name == name).unwrap()
    }

    /// The code review of 23 Dec: a save split off a song whose folder has a copy, joined to another song, took the
    /// whole song along by the copy's name.
    #[test]
    fn a_save_split_off_a_copied_song_is_joined_alone() {
        let (dir, projects, songs) = library_in("mo-live-say-copy", &[]);
        for folder in ["Songs", "Copy"] {
            for (n, name) in ["Night_1.flp", "Night_2.flp", "Night final.flp"].iter().enumerate() {
                write_song(&projects.join(folder).join(name), n + 1);
            }
        }
        write_song(&projects.join("Songs").join("Riff.flp"), 9);
        let mut live = open(&songs);
        live.catch_up();
        assert_eq!(songs_there(&live), there(&[("Night", 3), ("Riff", 1)]));
        let night = row_of(&live, "Night").song;
        let last = night.saves().find(|s| s.name == "Night final").unwrap().path.clone();
        live.say(&Say::Own { save: last.clone(), song: night.key }).unwrap();
        assert_eq!(songs_there(&live), there(&[("Night", 2), ("Night final", 1), ("Riff", 1)]));
        let riff = row_of(&live, "Riff").song.key;
        live.say(&Say::Join { song: songs::split_key(&last), into: riff }).unwrap();
        assert_eq!(songs_there(&live), there(&[("Night", 2), ("Riff", 2)]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The code review of 23 Dec: what a song was given is its own while it's joined to another (rule 14). A change to
    /// the one it's in overwrote it, and that one's next save took its stars.
    #[test]
    fn a_joined_song_keeps_what_you_gave_it() {
        let (dir, projects, songs) = library_in("mo-live-say-fields", &[]);
        for (n, name) in ["Night_1.flp", "Night_3.flp", "Demo_7.flp"].iter().enumerate() {
            write_song(&projects.join(name), n + 1);
        }
        let mut live = open(&songs);
        live.catch_up();
        live.keep().unwrap().unwrap();
        let (night, demo) = (row_of(&live, "Night").song.key, row_of(&live, "Demo").song.key);
        let todo = |text: &str| mo_library::Todo { text: text.into(), done: false, added: 5 };
        live.give(&night, &[], &Change::Rating(4)).unwrap();
        live.give(&night, &[], &Change::AddTodo(todo("mix"))).unwrap();
        live.give(&demo, &[], &Change::Rating(2)).unwrap();
        live.give(&demo, &[], &Change::AddTodo(todo("write hook"))).unwrap();
        live.give(&demo, &[], &Change::AddTag("dark".into())).unwrap();
        let undo = live.say(&Say::Join { song: demo, into: night.clone() }).unwrap().undo;
        live.give(&night, &[], &Change::TickTodo { text: "mix".into(), added: 5, done: true }).unwrap();
        live.give(&night, &[], &Change::Rating(5)).unwrap();
        // Shown from the demo until the song has a tag of its own.
        assert_eq!(row_of(&live, "Night").tags, ["dark"]);
        live.give(&night, &[], &Change::AddTag("live".into())).unwrap();
        assert_eq!(row_of(&live, "Night").tags, ["dark", "live"]);
        // Its next save takes the song's own stars, not those of the higher-numbered demo.
        write_song(&projects.join("Night_8.flp"), 20);
        live.catch_up();
        live.keep().unwrap().unwrap();
        assert_eq!(row_of(&live, "Night").rating, 5);

        // Undone, the demo is as it was, here and in the library.
        live.take_back(&undo).unwrap();
        for live in [&live, &open(&songs)] {
            let (night, demo) = (row_of(live, "Night"), row_of(live, "Demo"));
            assert_eq!((night.rating, night.todos[0].done, night.tags.len()), (5, true, 2));
            assert_eq!((demo.rating, demo.todos, demo.tags), (2, vec![todo("write hook")], vec!["dark".to_owned()]));
        }

        // Taken off, it's off the joined song's saves too, or theirs would show.
        let demo = row_of(&live, "Demo").song.key;
        live.say(&Say::Join { song: demo, into: night.clone() }).unwrap();
        live.give(&night, &[], &Change::Rating(0)).unwrap();
        assert_eq!(row_of(&live, "Night").rating, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The code review of 23 Dec: a joined song moved in with another of its name took that one along, and a save split
    /// off and renamed went back in its song.
    #[test]
    fn what_you_said_stays_with_the_files_it_was_said_of() {
        let (dir, projects, songs) = library_in("mo-live-say-moved", &[]);
        let at = |path: &str| path.split('/').fold(projects.clone(), |p, part| p.join(part));
        let saves =
            ["A/Demo_1.flp", "A/Night_1.flp", "A/Night_2.flp", "A/Night final.flp", "B/Demo_5.flp", "B/Demo_6.flp"];
        for (n, name) in saves.iter().enumerate() {
            write_song(&at(name), n + 1);
        }
        let mut live = open(&songs);
        live.catch_up();
        live.keep().unwrap().unwrap();
        let rows = live.songs().rows;
        let key = |name: &str, saves: usize| {
            let row = rows.iter().find(|r| r.song.name == name && r.song.save_count() == saves);
            row.unwrap().song.key.clone()
        };
        live.say(&Say::Join { song: key("Demo", 1), into: key("Night", 3) }).unwrap();
        let last = at("A/Night final.flp").to_string_lossy().into_owned();
        live.say(&Say::Own { save: last.clone(), song: key("Night", 3) }).unwrap();
        assert_eq!(songs_there(&live), there(&[("Demo", 2), ("Night", 3), ("Night final", 1)]));

        std::fs::rename(at("A/Demo_1.flp"), at("B/Demo_1.flp")).unwrap();
        std::fs::rename(at("A/Night final.flp"), at("A/Night v2.flp")).unwrap();
        live.catch_up();
        live.keep().unwrap().unwrap();
        let after = there(&[("Demo", 3), ("Night", 2), ("Night v2", 1)]);
        assert_eq!(songs_there(&live), after);
        assert_eq!(songs_there(&open(&songs)), after);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The code review of 23 Dec: a choice that went with a renamed folder, still to be kept, was kept over what you
    /// said since.
    #[test]
    fn what_you_said_last_is_what_s_kept() {
        let mut live = live(vec![save(1, "C:\\Music", "Night_1"), save(2, "C:\\Music", "Demo_1")]);
        let key = |name: &str| songs::key("C:\\Music", "FL Studio", name);
        let joined = live.choices.rows_for(&Say::Join { song: key("Demo"), into: key("Night") });
        live.choices.change(&joined);
        live.moved_choices = joined;
        live.say(&Say::Leave { song: key("Demo") }).unwrap();
        let kept = |kind| live.moved_choices.put.iter().any(|(k, ..)| *k == kind);
        assert!(!kept(songs::Kind::Join) && kept(songs::Kind::Apart));
    }

    /// The whole-app review of 19 Dec, ZD-1, ZD-2 and ZD-5, with saves as the app reads them.
    #[test]
    fn a_copied_folder_is_one_song_and_a_renamed_one_keeps_what_you_gave_it() {
        let (dir, projects, songs) = library_in("mo-live-copied", &[]);
        for folder in ["Songs", "Copy"] {
            std::fs::create_dir_all(projects.join(folder)).unwrap();
            for (n, name) in ["Dub_1.flp", "Dub_2.flp", "Dubb_1.flp"].iter().enumerate() {
                write_at(&projects.join(folder).join(name), &tiny_flp(), n as u64);
            }
        }
        let mut live = open(&songs);
        live.catch_up();
        live.keep().unwrap().unwrap();
        let list = live.songs();
        assert_eq!(list.rows.len(), 2, "each song once");
        for row in &list.rows {
            assert_eq!(row.song.copies.len(), row.song.save_count());
        }
        // "Dub" and "Dubb" are close, so it's asked, once: the copies are the same songs.
        assert_eq!(list.doubts.len(), 1);

        // Stars for Dub, and both its saves renamed in Explorer (and the copy of the folder removed).
        std::fs::remove_dir_all(projects.join("Copy")).unwrap();
        assert_eq!(live.catch_up().gone, 3);
        // (The folder removed leaves a row of its own, missing.)
        let rows = live.songs().rows;
        let dub = rows.iter().find(|r| r.song.name == "Dub" && !r.song.latest.file_missing).unwrap();
        let key = dub.song.key.clone();
        assert!(live.give(&key, &[], &Change::Rating(5)).unwrap().differs);
        let mut files = Vec::new();
        for n in [1, 2] {
            let (from, to) = (format!("Dub_{n}.flp"), format!("Sunset_{n}.flp"));
            let (from, to) = (projects.join("Songs").join(from), projects.join("Songs").join(to));
            std::fs::rename(&from, &to).unwrap();
            files.extend([to, from].map(|p| p.to_string_lossy().into_owned()));
        }
        let done = live.update(&Changes { files, ..Changes::default() });
        assert_eq!((done.moved.len(), done.renamed, done.gone, done.new), (2, 2, 0, 0), "{done:?}");
        assert_eq!(done.card().1, "2 renamed");
        live.keep().unwrap().unwrap();
        for live in [live, open(&songs)] {
            let rows = live.songs().rows;
            let sunset = rows.iter().find(|r| r.song.name == "Sunset").unwrap();
            assert_eq!((sunset.song.save_count(), sunset.song.latest.rating), (2, 5));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The smallest FL Studio project there is: its header and no events.
    fn tiny_flp() -> Vec<u8> {
        let mut b = b"FLhd".to_vec();
        b.extend(6i32.to_le_bytes());
        b.extend(0i16.to_le_bytes());
        b.extend(3u16.to_le_bytes());
        b.extend(96u16.to_le_bytes());
        b.extend(b"FLdt");
        b.extend(0i32.to_le_bytes());
        b
    }

    #[test]
    fn what_you_give_a_song_is_kept_for_all_its_saves_and_stays_when_they_re_read_again() {
        let dir = std::env::temp_dir().join(format!("mo-live-give-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        std::fs::create_dir_all(&projects).unwrap();
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{}');",
                projects.display()
            ))
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        let open = || {
            let lib = Library::open_read_only(&songs).unwrap();
            Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone())
        };
        std::fs::write(projects.join("Night_1.flp"), tiny_flp()).unwrap();
        let mut live = open();
        live.catch_up();
        live.keep().unwrap().unwrap();
        // A second save, read but not kept in the library yet.
        std::fs::write(projects.join("Night_2.flp"), tiny_flp()).unwrap();
        live.catch_up();
        let ids: Vec<i64> = live.saves.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 2);
        let night = live.songs().rows.remove(0).song.key;
        // Given to both: kept for the one the library has, held for the other, which is kept with it when it's taken.
        let kept_now = ChangeMade { differs: true, held_only: false };
        assert_eq!(live.give(&night, &ids, &Change::Status("Mixing".into())).unwrap(), kept_now);
        assert_eq!(live.give(&night, &ids, &Change::Rating(4)).unwrap(), kept_now);
        assert_eq!(live.give(&night, &ids, &Change::AddTag("Dark".into())).unwrap(), kept_now);
        assert!(!live.give(&night, &ids, &Change::Rating(4)).unwrap().differs, "the same again changes nothing");
        let kept = |songs: &std::path::Path| -> Vec<(String, i32, Vec<String>)> {
            let mut saves = Library::open_read_only(songs).unwrap().saves().unwrap();
            saves.sort_by_key(|s| s.id);
            saves.into_iter().map(|s| (s.status, s.rating, s.tags)).collect()
        };
        let given = ("Mixing".to_owned(), 4, vec!["dark".to_owned()]);
        assert_eq!(kept(&songs), std::slice::from_ref(&given));
        live.keep().unwrap().unwrap();
        assert_eq!(kept(&songs), [given.clone(), given.clone()]);
        // One that can't be kept changes nothing, here or in the library.
        assert!(live.give(&night, &ids, &Change::Rating(9)).is_err());
        assert!(live.saves.iter().all(|s| s.rating == 4));
        // The library busy with another write: said so, and nothing changed here either.
        let holder = rusqlite::Connection::open(&songs).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE;").unwrap();
        assert!(live.give(&night, &ids, &Change::Favourite(true)).unwrap_err().is_busy());
        holder.execute_batch("ROLLBACK;").unwrap();
        drop(holder);
        assert!(live.saves.iter().all(|s| !s.favourite));
        // A save changed on disk and read again keeps it, and a new save of the song starts with it.
        std::fs::write(projects.join("Night_1.flp"), [tiny_flp(), vec![0]].concat()).unwrap();
        std::fs::write(projects.join("Night_3.flp"), tiny_flp()).unwrap();
        live.catch_up();
        live.keep().unwrap().unwrap();
        assert_eq!(kept(&songs), [given.clone(), given.clone(), given.clone()]);
        // And the next start reads it all back.
        let next = open();
        assert!(next.saves.iter().all(|s| (s.status.as_str(), s.rating) == ("Mixing", 4) && s.tags == ["dark"]));
        drop(next);
        // Another copy of the app kept a save anew, under another id: given here only, and said (review SG-2).
        let other = rusqlite::Connection::open(&songs).unwrap();
        let anew = "PRAGMA foreign_keys = OFF; UPDATE projects SET id = id + 100 WHERE path LIKE '%Night_1.flp';";
        other.execute_batch(anew).unwrap();
        assert_eq!(other.changes(), 1);
        let made = live.give(&night, &ids, &Change::Rating(5)).unwrap();
        assert_eq!(made, ChangeMade { differs: true, held_only: true });
        let rating = |name: &str| -> i64 {
            let path = format!("%{name}.flp");
            other.query_row("SELECT rating FROM projects WHERE path LIKE ?1", [path], |r| r.get(0)).unwrap()
        };
        assert_eq!([rating("Night_1"), rating("Night_2"), rating("Night_3")], [4, 5, 5]);
        drop(other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review SS-1, in songs.db: the copy a song was shown from when it was given a change is noted with the change,
    /// and the next start shows it again.
    #[test]
    fn the_copy_a_song_was_shown_from_is_kept_in_songs_db_with_a_change() {
        let dir = std::env::temp_dir().join(format!("mo-live-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        for folder in ["Old", "Music"] {
            std::fs::create_dir_all(projects.join(folder)).unwrap();
        }
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{}');",
                projects.display()
            ))
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        let open = || {
            let lib = Library::open_read_only(&songs).unwrap();
            Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone())
        };
        // The same file in two folders: one song, shown from one of them, the other its copy.
        for folder in ["Old", "Music"] {
            write_at(&projects.join(folder).join("Night.flp"), &tiny_flp(), 100);
        }
        let mut live = open();
        live.catch_up();
        live.keep().unwrap().unwrap();
        let shown = |live: &Live| {
            let rows = live.songs().rows;
            assert_eq!(rows.len(), 1, "one song, its file in two folders");
            assert_eq!(rows[0].song.copies.len(), 1);
            (rows[0].song.latest.id, rows[0].song.latest.path.clone())
        };
        // Stars only the copy the library found second has (given before this app, say): it's the one shown.
        let ids: Vec<i64> = live.saves.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 2);
        let second = *ids.iter().max().unwrap();
        drop(live);
        let db = rusqlite::Connection::open(&songs).unwrap();
        db.execute("UPDATE projects SET rating = 4 WHERE id = ?1", [second]).unwrap();
        let mut live = open();
        let (id, path) = shown(&live);
        assert_eq!(id, second);
        // A status given to the song goes to both copies, which leaves them as organised as each other; the one shown
        // stays, in songs.db too.
        let key = live.songs().rows[0].song.key.clone();
        assert!(live.give(&key, &ids, &Change::Status("Mixing".into())).unwrap().differs);
        assert_eq!(shown(&live).0, second);
        let kept: Vec<(String, String)> = db
            .prepare("SELECT a, b FROM song_choices WHERE kind = 'kept'")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(kept, [(case::to_lower(&path), String::new())]);
        assert_eq!(shown(&open()).0, second, "and at the next start");
        // A second change finds it noted already, and adds nothing.
        assert!(live.given_to(&key, &ids, &Change::Rating(0)).unwrap().keep.is_empty());
        assert!(live.give(&key, &ids, &Change::Rating(0)).unwrap().differs);
        let kept_rows = |db: &rusqlite::Connection| -> Vec<String> {
            let mut st = db.prepare("SELECT a FROM song_choices WHERE kind = 'kept'").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        assert_eq!(kept_rows(&db), [case::to_lower(&path)]);
        // The copy shown moves to another folder: the note goes with it, here and in songs.db.
        let moved = projects.join("Moved").join("Night.flp");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&path, &moved).unwrap();
        let moved = moved.to_string_lossy().into_owned();
        live.catch_up();
        assert_eq!(shown(&live), (second, moved.clone()));
        live.keep().unwrap().unwrap();
        assert_eq!(kept_rows(&db), [case::to_lower(&moved)]);
        assert_eq!(shown(&open()), (second, moved), "and at the next start");
        // Without the note, the copy the library found first would take over.
        db.execute_batch("DELETE FROM song_choices WHERE kind = 'kept';").unwrap();
        assert_ne!(shown(&open()).0, second);
        drop((live, db));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review SS-1: a save noted as the copy its song is shown from that moves before the library has it (refused, or
    /// songs.db busy a moment) takes its note with it when it's kept.
    #[test]
    fn a_noted_save_the_library_hasnt_got_takes_its_note_when_it_moves() {
        let dir = std::env::temp_dir().join(format!("mo-live-kept-later-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        for folder in ["Old", "Music", "Moved"] {
            std::fs::create_dir_all(projects.join(folder)).unwrap();
        }
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{}');",
                projects.display()
            ))
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        let old = projects.join("Old").join("Night.flp").to_string_lossy().into_owned();
        std::fs::write(&old, tiny_flp()).unwrap();
        let lib = Library::open_read_only(&songs).unwrap();
        let mut live = Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone());
        live.catch_up();
        live.keep().unwrap().unwrap();
        // A copy is read, and noted as the one shown, before the library has it.
        let copy = projects.join("Music").join("Night.flp").to_string_lossy().into_owned();
        std::fs::write(&copy, tiny_flp()).unwrap();
        live.catch_up();
        let id = live.saves.iter().find(|s| s.path == copy).unwrap().id;
        assert!(!live.kept_as.contains_key(&id));
        let db = rusqlite::Connection::open(&songs).unwrap();
        db.execute("INSERT INTO song_choices (kind, a, b) VALUES ('kept', ?1, '')", [case::to_lower(&copy)]).unwrap();
        live.choices.keep(&copy, [old.as_str()]);
        // It moves, and then the library takes it.
        let moved = projects.join("Moved").join("Night.flp").to_string_lossy().into_owned();
        std::fs::rename(&copy, &moved).unwrap();
        assert_eq!(live.catch_up().moved.len(), 1);
        assert!(live.choices.is_kept(&moved));
        live.keep().unwrap().unwrap();
        let kept: Vec<String> = db
            .prepare("SELECT a FROM song_choices WHERE kind = 'kept'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(kept, [case::to_lower(&moved)]);
        assert!(live.moved_notes.is_empty(), "kept, so not again");
        drop((live, lib, db));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The saves made for trying the app out (Solomon's F12 note, 25 Nov 2026: "anything with mo recipe shouldnt turn
    /// up in the app"): followed and kept in songs.db like any other, so what looks at what's safe to free still counts
    /// them, but never shown, nor named on the card.
    #[test]
    fn saves_made_for_trying_the_app_out_are_kept_up_with_but_never_shown() {
        let dir = std::env::temp_dir().join(format!("mo-live-made-for-tests-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        std::fs::create_dir_all(&projects).unwrap();
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{}');",
                projects.display()
            ))
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        // The start makes it the app's own, to be written.
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        let open = || {
            let lib = Library::open_read_only(&songs).unwrap();
            Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone())
        };
        let shown = |live: &Live| live.songs().rows.iter().map(|r| r.song.name.clone()).collect::<Vec<_>>();
        std::fs::write(projects.join("Night_1.flp"), tiny_flp()).unwrap();
        let recipe = projects.join("MO Recipe 02 notes.flp");
        std::fs::write(&recipe, tiny_flp()).unwrap();
        let mut live = open();
        let caught = live.catch_up();
        assert_eq!((caught.read.clone(), caught.quiet), (vec!["Night_1".to_owned()], 1));
        assert_eq!(caught.card().0, "Updated Night_1", "the watch's own catch-up, not a first look");
        assert_eq!(shown(&live), ["Night"]);
        let kept = live.keep().unwrap().unwrap();
        assert_eq!(kept.written.put, 2, "{kept:?}");
        // The next start follows it from the library, and still doesn't show it.
        let mut next = open();
        assert_eq!(next.saves.len(), 2);
        assert_eq!(shown(&next), ["Night"]);
        assert!(next.catch_up().is_empty());
        // Saved again: read and kept, quietly. Gone: marked missing, quietly.
        let later = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        std::fs::File::options().write(true).open(&recipe).unwrap().set_modified(later).unwrap();
        let changed = next.update(&Changes { files: vec![recipe.display().to_string()], ..Changes::default() });
        assert_eq!((changed.for_card(), changed.quiet, changed.is_empty()), (false, 1, false));
        std::fs::remove_file(&recipe).unwrap();
        let gone = next.update(&Changes { files: vec![recipe.display().to_string()], ..Changes::default() });
        assert_eq!((gone.for_card(), gone.gone, gone.quiet), (false, 0, 1));
        assert!(next.keep().unwrap().is_ok());
        let lib = Library::open_read_only(&songs).unwrap();
        assert!(lib.saves().unwrap().iter().any(|s| s.name == "MO Recipe 02 notes" && s.file_missing));
        // The Sounds page counts by the same list: the save isn't one of the songs a sound is used in.
        let listed = Listed::read(&lib).unwrap();
        assert!(listed.follows(&recipe.display().to_string()) && !listed.has(&recipe.display().to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_s_read_is_kept_in_songs_db_and_not_read_again_at_the_next_start() {
        let dir = std::env::temp_dir().join(format!("mo-live-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        std::fs::create_dir_all(&projects).unwrap();
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{}');",
                projects.display()
            ))
            .unwrap();
        // Before songs.db is the app's own: read, and held here only.
        let old = Library::open_read_only(&dir.join("library.db")).unwrap();
        std::fs::write(projects.join("Night_1.flp"), tiny_flp()).unwrap();
        let mut held = Live::load(&old, 6, LiveDetails::default()).unwrap();
        assert!(!held.writes());
        assert_eq!(held.catch_up().read, vec!["Night_1".to_owned()]);
        assert!(held.keep().is_none());
        drop(old);
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        let open = || {
            let lib = Library::open_read_only(&songs).unwrap();
            Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone())
        };
        // The app's own: what's read is kept.
        let mut live = open();
        assert_eq!(live.catch_up().read, vec!["Night_1".to_owned()]);
        let kept = live.keep().unwrap().unwrap();
        assert_eq!((kept.written.put, kept.written.missing), (1, 0));
        assert!(live.keep().is_none(), "kept once");
        // The next start lists it, and has nothing to read.
        let mut next = open();
        assert_eq!(next.saves.len(), 1);
        assert!(next.catch_up().is_empty());
        // Named to read again (a plugin marked installed in it isn't found now, review P-2): read unchanged, not on
        // the card, then not again.
        next.reread.insert(next.saves[0].id);
        assert_eq!(next.update(&Changes::default()).mended, 1);
        assert!(next.reread.is_empty());
        assert!(next.update(&Changes::default()).is_empty());
        next.keep();
        // Gone while the app was closed: missing, and kept so.
        std::fs::remove_file(projects.join("Night_1.flp")).unwrap();
        assert_eq!(next.catch_up().gone, 1);
        assert_eq!(next.keep().unwrap().unwrap().written.missing, 1);
        assert!(open().saves[0].file_missing);
        // A save in a folder the scan leaves out (an inner project folder taken off): kept in the library with what you
        // gave it, and left off the list.
        let backup = projects.join("Backup").join("Night_0.flp").display().to_string();
        let save = Save { path: backup, name: "Night_0".into(), rating: 5, ..save(50, "x", "y") };
        let hidden = SaveDetail { save, ..SaveDetail::default() };
        song_writes::write(&songs, &Batch { put: vec![Put { detail: hidden, known_as: None }], ..Batch::default() })
            .unwrap();
        assert_eq!(Library::open_read_only(&songs).unwrap().saves().unwrap().len(), 2);
        assert_eq!(open().saves.len(), 1);
        // The export folder inside the project folder: Open in Bitwig's copies there are never read in as songs, and
        // one the library got before is left off the list.
        let exports = projects.join("Exports");
        std::fs::create_dir_all(exports.join("Night_2")).unwrap();
        // Saved at another moment than Night_1, or it'd be Night_1 renamed.
        write_at(&projects.join("Night_2.flp"), &tiny_flp(), 2);
        std::fs::write(exports.join("Night_2").join("Night_2.flp"), tiny_flp()).unwrap();
        let copy = exports.join("Night_0.flp").display().to_string();
        let exported = Save { path: copy, name: "Night_0".into(), ..self::save(51, "x", "y") };
        let put = Put { detail: SaveDetail { save: exported, ..SaveDetail::default() }, known_as: None };
        song_writes::write(&songs, &Batch { put: vec![put], ..Batch::default() }).unwrap();
        rusqlite::Connection::open(&songs)
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                [crate::bitwig_convert::EXPORT_FOLDER_KEY, &exports.display().to_string()],
            )
            .unwrap();
        let mut with_exports = open();
        assert_eq!(with_exports.saves.len(), 1);
        assert_eq!(with_exports.catch_up().read, vec!["Night_2".to_owned()]);
        let changed = exports.join("Night_2").join("Night_2.flp").display().to_string();
        assert!(with_exports.update(&Changes { files: vec![changed], ..Changes::default() }).is_empty());
        // The export folder set to the project folder itself: the saves there are yours, so none is left out.
        rusqlite::Connection::open(&songs)
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                [crate::bitwig_convert::EXPORT_FOLDER_KEY, &projects.display().to_string()],
            )
            .unwrap();
        assert_eq!(open().saves.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saves_that_lost_their_muted_samples_are_read_again_once() {
        let dir = std::env::temp_dir().join(format!("mo-live-mend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        std::fs::create_dir_all(&projects).unwrap();
        // Three saves, as they are on disk: two FL Studio ones and a Bitwig one.
        let mut rows = Vec::new();
        for (id, file, daw) in
            [(1, "Night_1.flp", "FL Studio"), (2, "Night_2.flp", "FL Studio"), (3, "Day_1.bwproject", "Bitwig Studio")]
        {
            let path = projects.join(file);
            std::fs::write(&path, tiny_flp()).unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            let name = paths::stem(&path.display().to_string()).to_owned();
            rows.push(format!(
                "({id}, '{}', '{name}', '{daw}', '{}', {}, {})",
                path.display(),
                projects.display(),
                meta.len(),
                scan::mtime(&meta)
            ));
        }
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{}');
                 INSERT INTO projects (id, path, name, daw, folder, size, mtime) VALUES {};",
                projects.display(),
                rows.join(", ")
            ))
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        // The C# app read Night_1 and Day_1 before they last changed, and the app kept them since (losing Night_1's
        // muted samples); Night_2 is as the C# app read it.
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch("UPDATE projects SET mtime = mtime - 1000 WHERE id IN (1, 3)")
            .unwrap();
        let open = || {
            let lib = Library::open_read_only(&songs).unwrap();
            Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone())
        };
        // Nothing changed, but the FL Studio save the app kept is read again, and so is every Bitwig save once (to
        // find the samples it uses from outside its folder, reviews FS-5 and ZC#0); that's not on the card.
        let mut live = open();
        assert_eq!(live.saves.len(), 3);
        let caught = live.catch_up();
        assert_eq!((caught.read.len(), caught.moved.len(), caught.gone, caught.mended), (0, 0, 0, 2));
        assert!(!caught.for_card());
        assert!(live.note_to_keep());
        let kept = live.keep().unwrap().unwrap();
        assert_eq!((kept.written.put, kept.written.mended), (2, true));
        assert_eq!(live.mend, Mend::Done);
        assert!(live.keep().is_none(), "kept once");
        // Noted: the next start reads nothing again.
        let mut next = open();
        assert!(next.catch_up().is_empty());
        assert!(next.keep().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review SS-3: as the app closes, the catch-up stops part way, so what you gave songs on their cards doesn't wait
    /// behind it: nothing more is read, no save is taken for gone, and the saves still to mend stay to mend. The next
    /// start's catch-up does it all.
    #[test]
    fn a_catch_up_stopped_as_the_app_closes_leaves_the_rest_for_the_next_start() {
        let dir = std::env::temp_dir().join(format!("mo-live-stopped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        std::fs::create_dir_all(&projects).unwrap();
        // A save that changed since it was read, one whose file has gone, and a new one.
        let night = projects.join("Night_1.flp");
        std::fs::write(&night, tiny_flp()).unwrap();
        std::fs::write(projects.join("Day_1.flp"), tiny_flp()).unwrap();
        let meta = std::fs::metadata(&night).unwrap();
        let (size, mtime) = (meta.len(), scan::mtime(&meta));
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{projects}');
                 INSERT INTO projects (id, path, name, daw, folder, size, mtime) VALUES
                     (1, '{night}', 'Night_1', 'FL Studio', '{projects}', {size}, {old}),
                     (2, '{gone}', 'Gone_1', 'FL Studio', '{projects}', {size}, {old});",
                projects = projects.display(),
                night = night.display(),
                gone = projects.join("Gone_1.flp").display(),
                old = mtime - 1000,
            ))
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        // The C# app's library has them as they were before: so they're read again for their muted samples too.
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch("UPDATE projects SET mtime = mtime - 1")
            .unwrap();
        let open = || {
            let lib = Library::open_read_only(&songs).unwrap();
            Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone())
        };
        let mut live = open();
        live.look_for_mends();
        assert_eq!(live.mend, Mend::Reading { ids: [1, 2].into(), owed: HashSet::new(), read: HashSet::new() });
        live.stopper().store(true, Ordering::SeqCst);
        let caught = live.catch_up();
        assert_eq!((caught.read.len(), caught.moved.len(), caught.gone, caught.mended), (0, 0, 0, 0));
        assert!(caught.stopped);
        assert_eq!(live.mend, Mend::Reading { ids: [1, 2].into(), owed: HashSet::new(), read: HashSet::new() });
        assert!(!live.note_to_keep());
        assert!(live.keep().is_none(), "nothing to keep");
        // A batch from the folder watch reads nothing either.
        let day = projects.join("Day_1.flp").display().to_string();
        let updated = live.update(&Changes { files: vec![day], ..Changes::default() });
        assert!(updated.stopped && updated.read.is_empty());
        // A mend that's done isn't thrown away by a stop: it's still noted, with the saves read for it.
        live.mend = Mend::Reading { ids: HashSet::new(), owed: HashSet::new(), read: HashSet::new() };
        assert!(live.update(&Changes::default()).stopped);
        assert!(live.note_to_keep());
        // The next start catches up with all of it.
        let mut live = open();
        let caught = live.catch_up();
        assert!(!caught.stopped);
        assert_eq!((caught.read, caught.gone), (vec!["Day_1".to_owned(), "Night_1".to_owned()], 1));
        assert!(live.note_to_keep());
        let kept = live.keep().unwrap().unwrap();
        assert_eq!((kept.written.put, kept.written.missing, kept.written.mended), (2, 1, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save to mend on a drive that's away isn't read: it's noted as owed, and only it is read again at a later
    /// start, once the drive is back (review finding G-1). The one read stays read: a drive away for good doesn't
    /// have every save read again at every start.
    #[test]
    fn a_save_to_mend_on_a_drive_thats_away_waits_for_it() {
        let dir = std::env::temp_dir().join(format!("mo-live-mend-away-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let projects = dir.join("Projects");
        let away = dir.join("Away");
        std::fs::create_dir_all(&projects).unwrap();
        // Two FL Studio saves the app kept since the C# app read them (they changed since): one here, one on a
        // drive that's away now.
        let here = projects.join("Night_1.flp");
        std::fs::write(&here, tiny_flp()).unwrap();
        let meta = std::fs::metadata(&here).unwrap();
        let (size, mtime) = (meta.len(), scan::mtime(&meta));
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE roots (path TEXT PRIMARY KEY);
                 CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);
                 INSERT INTO roots VALUES ('{projects}'), ('{away}');
                 INSERT INTO projects (id, path, name, daw, folder, size, mtime) VALUES
                     (1, '{here}', 'Night_1', 'FL Studio', '{projects}', {size}, {mtime}),
                     (2, '{gone}', 'Away_1', 'FL Studio', '{away}', {size}, {mtime});",
                projects = projects.display(),
                away = away.display(),
                here = here.display(),
                gone = away.join("Away_1.flp").display(),
            ))
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch("UPDATE projects SET mtime = mtime - 1000")
            .unwrap();
        let open = || {
            let lib = Library::open_read_only(&songs).unwrap();
            Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone())
        };
        let mut ids = mo_library::song_writes::to_mend(&songs).unwrap().unwrap();
        ids.sort_unstable();
        assert_eq!(ids, [1, 2]);
        // The one here is read again; the one away is neither read nor marked missing, and it's owed.
        let mut live = open();
        let caught = live.catch_up();
        assert_eq!((caught.read.len(), caught.gone, caught.mended), (0, 0, 1));
        assert!(live.note_to_keep());
        let kept = live.keep().unwrap().unwrap();
        assert_eq!((kept.written.put, kept.written.mended), (1, true));
        assert_eq!(mo_library::song_writes::to_mend(&songs).unwrap(), Some(vec![2]));
        // Still away at the next start: still owed, and nothing else read again.
        let mut live = open();
        assert_eq!(live.catch_up().mended, 0);
        assert!(live.note_to_keep());
        assert!(live.keep().unwrap().unwrap().written.mended);
        assert_eq!(mo_library::song_writes::to_mend(&songs).unwrap(), Some(vec![2]));
        // The drive is back, the save as it was: it's read again, and nothing is owed.
        std::fs::create_dir_all(&away).unwrap();
        std::fs::write(away.join("Away_1.flp"), tiny_flp()).unwrap();
        let back = std::fs::File::options().write(true).open(away.join("Away_1.flp")).unwrap();
        back.set_modified(meta.modified().unwrap()).unwrap();
        drop(back);
        let mut live = open();
        let caught = live.catch_up();
        assert_eq!(caught.mended, 1);
        let kept = live.keep().unwrap().unwrap();
        assert_eq!((kept.written.put, kept.written.mended), (1, true));
        assert_eq!(mo_library::song_writes::to_mend(&songs).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FLBW#0 of the Dec 2026 review's second look: a save to mend the walk doesn't come by (its project folder was taken
    /// off, or the list leaves it out) is looked for by its own path, so it isn't owed for ever: read when it's there,
    /// taken off when it's gone. Only one on a drive that's away still waits.
    #[test]
    fn a_save_to_mend_the_walk_doesnt_come_by_isnt_owed_for_good() {
        let dir = std::env::temp_dir().join(format!("mo-live-mend-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let recipe = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mo-formats/tests/fixtures/recipe/bitwig/MO Recipe 04 audio clip.bwproject");
        let bitwig = std::fs::read(recipe).unwrap();
        let no_drive = if cfg!(windows) {
            let free = ('D'..='Z').rev().find(|l| !Path::new(&format!("{l}:\\")).exists()).unwrap();
            format!("{free}:")
        } else {
            "/mnt/no drive plugged in for the test".to_owned()
        };
        let projects = dir.join("Projects");
        let here = projects.join("Song/Song.bwproject");
        // One in the project folder; one in a folder taken off, still there; one gone from there; one on a drive that's
        // away; and Bitwig's own backup of the first, which the list leaves out.
        let mut paths = vec![
            here.clone(),
            dir.join("Taken off/Old/Old.bwproject"),
            dir.join("Taken off/Gone/Gone.bwproject"),
            PathBuf::from(format!("{no_drive}/Songs/Away.bwproject")),
            projects.join("Song/auto-backups/Song-1.bwproject"),
        ];
        for path in [&paths[0], &paths[1], &paths[4]] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, &bitwig).unwrap();
        }
        if cfg!(windows) {
            // And the first as it was listed before its drive got another letter.
            paths.push(PathBuf::from(format!("{no_drive}{}", &here.display().to_string()[2..])));
        }
        let old = rusqlite::Connection::open(dir.join("library.db")).unwrap();
        old.execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE roots (path TEXT PRIMARY KEY);
             CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                 name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);",
        )
        .unwrap();
        old.execute("INSERT INTO roots VALUES (?1)", [projects.display().to_string()]).unwrap();
        for (i, path) in paths.iter().enumerate() {
            let file = std::fs::metadata(if i == 5 { &here } else { path }).ok();
            let folder = path.parent().unwrap().display().to_string();
            let name = path.file_stem().unwrap().to_string_lossy();
            let size = file.as_ref().map_or(1, |m| m.len() as i64);
            old.execute(
                "INSERT INTO projects (id, path, name, daw, folder, size, mtime)
                 VALUES (?1, ?2, ?3, 'Bitwig Studio', ?4, ?5, ?6)",
                (i as i64 + 1, path.display().to_string(), name, folder, size, file.as_ref().map_or(1, scan::mtime)),
            )
            .unwrap();
        }
        drop(old);
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        let change = |sql: &str| rusqlite::Connection::open(&songs).unwrap().execute_batch(sql).unwrap();
        change("UPDATE projects SET notes = 'keep me' WHERE id = 5");
        let run = || {
            let lib = Library::open_read_only(&songs).unwrap();
            let mut live = Live::load(&lib, 6, LiveDetails::default()).unwrap().with_writes(songs.clone());
            let caught = live.catch_up();
            assert!(live.note_to_keep());
            assert!(live.keep().unwrap().unwrap().written.mended);
            (caught.mended, live.saves.iter().any(|s| s.id == 5))
        };
        assert_eq!(run(), (3, false), "three read, Bitwig's backup still off the list");
        assert_eq!(song_writes::to_mend(&songs).unwrap(), Some(vec![4]), "only the one away is owed");
        let detail = |id: i64| Library::open_read_only(&songs).unwrap().detail(id).unwrap().unwrap();
        for id in [1, 2, 5] {
            assert!(!detail(id).samples.is_empty(), "{id} was read again");
        }
        assert_eq!(detail(5).save.notes, "keep me");
        // The same with no project folder at all: it isn't left waiting for a walk that never comes.
        change(
            "DELETE FROM roots; DELETE FROM samples;
             DELETE FROM songs_info WHERE key LIKE '%mended' OR key LIKE '%owed'",
        );
        assert_eq!(song_writes::bitwig_reread(&songs), song_writes::BitwigReread::Waiting);
        run();
        let song_writes::BitwigReread::Owed(owed) = song_writes::bitwig_reread(&songs) else { panic!("one is owed") };
        assert_eq!(owed.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), [paths[3].display().to_string()]);
        assert!(!detail(2).samples.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ids_the_library_changed_go_over_all_at_once() {
        let mut live = live(vec![save(101, "C:\\a", "A_1"), save(102, "C:\\a", "B_1")]);
        for id in [101, 102] {
            let save = live.saves.iter().find(|s| s.id == id).unwrap().clone();
            live.details.lock().unwrap().insert(id, SaveDetail { save, ..SaveDetail::default() });
        }
        // 101 was taken meanwhile: A is kept as 102, so B as 103.
        live.renumber(&[(101, 102), (102, 103)]);
        let ids: Vec<(String, i64)> = live.saves.iter().map(|s| (s.name.clone(), s.id)).collect();
        assert_eq!(ids, vec![("A_1".to_owned(), 102), ("B_1".to_owned(), 103)]);
        let details = live.details.lock().unwrap();
        assert_eq!(details[&102].save.name, "A_1");
        assert_eq!(details[&103].save.name, "B_1");
        assert_eq!(live.next_id, 104);
    }

    #[test]
    fn a_save_the_library_refuses_doesnt_hold_up_the_rest() {
        let dir = std::env::temp_dir().join(format!("mo-live-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);",
            )
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        // Something the library won't take, whatever's tried.
        rusqlite::Connection::open(&songs)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON projects WHEN NEW.name = 'Bad_1'
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();
        let mut live = live(vec![save(1, "C:\\a", "Good_1"), save(2, "C:\\a", "Bad_1")]);
        live.writes = Some(songs.clone());
        for s in live.saves.clone() {
            live.to_put.insert(s.id);
            live.details.lock().unwrap().insert(s.id, SaveDetail { save: s, ..SaveDetail::default() });
        }
        live.walked = true;
        assert_eq!(live.library_has_all(), Err(STILL_LOOKING.to_owned()), "neither is kept yet");
        let kept = live.keep().unwrap().unwrap();
        assert_eq!(kept.written.put, 1);
        assert_eq!(kept.not_kept.len(), 1);
        assert!(kept.not_kept[0].0.ends_with("Bad_1.flp") && kept.not_kept[0].1.contains("refused"), "{kept:?}");
        // The good one is in the library (its details read from there now); the other is held here, and not tried
        // again until it's read again.
        let lib = Library::open_read_only(&songs).unwrap();
        assert_eq!(lib.saves().unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Good_1"]);
        assert!(!live.details.lock().unwrap().contains_key(&1) && live.details.lock().unwrap().contains_key(&2));
        assert!(live.keep().is_none());
        // The review of the 22 Dec fixes: Free the space was told the library has every save, and could have sent away
        // a sample the refused one uses.
        let why = live.library_has_all().unwrap_err();
        assert!(why.contains("doesn't have Bad_1.flp as it is now"), "{why}");
        // Once it's taken, or its file has gone, nothing is lacking.
        let mut gone = live;
        rusqlite::Connection::open(&songs).unwrap().execute_batch("DROP TRIGGER refuse;").unwrap();
        gone.to_put.insert(2);
        gone.keep().unwrap().unwrap();
        assert_eq!(gone.library_has_all(), Ok(()));
        gone.lacks.insert(case::key(&gone.saves[1].path), Lacks::Refused);
        gone.saves[1].file_missing = true;
        gone.note_caught_up();
        assert_eq!(gone.library_has_all(), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The review of the 22 Dec fixes: damage met as something was kept came back as so many saves refused, so it was
    /// never said, nor put right at the next start.
    #[test]
    fn a_library_found_damaged_as_saves_are_kept_is_said() {
        let (dir, _, songs) = library_in("mo-live-damaged", &[]);
        let sql = |sql: &str| rusqlite::Connection::open(&songs).unwrap().execute_batch(sql).unwrap();
        let refuse = |name: &str, why: &str| {
            sql(&format!(
                "CREATE TRIGGER refuse_{name} BEFORE INSERT ON projects WHEN NEW.name = '{name}_1'
                 BEGIN SELECT RAISE(ABORT, '{why}'); END;"
            ));
        };
        let mut live = live(vec![save(1, "C:\\a", "Good_1"), save(2, "C:\\a", "Bad_1"), save(3, "C:\\a", "Worse_1")]);
        live.writes = Some(songs.clone());
        live.walked = true;
        for s in live.saves.clone() {
            live.to_put.insert(s.id);
            live.details.lock().unwrap().insert(s.id, SaveDetail { save: s, ..SaveDetail::default() });
        }
        // Met by the batch, then by a save on its own (another refused the batch before it).
        for (name, why) in [("Worse", "database disk image is malformed"), ("Bad", "refused")] {
            refuse(name, why);
            let e = live.keep().unwrap().unwrap_err();
            assert!(e.is_damaged(), "{e}");
            assert_eq!(live.to_put.len(), 3, "nothing counts as kept");
            assert!(live.library_has_all().unwrap_err().contains("damaged"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The review of the 22 Dec fixes: a new save that couldn't be read yet as the walk ended isn't in the library, nor
    /// is one that stays locked however often it's tried.
    #[cfg(unix)]
    #[test]
    fn a_save_that_cant_be_read_isnt_one_the_library_has() {
        let (dir, projects, songs) = library_in("mo-live-unread", &[]);
        // Named as a save, there, and never read: a folder's bytes can't be.
        let night = projects.join("Night_1.flp");
        std::fs::create_dir_all(&night).unwrap();
        let mut live = open(&songs);
        live.catch_up();
        live.update(&Changes { files: vec![night.display().to_string()], ..Changes::default() });
        let _ = live.keep();
        assert_eq!(live.library_has_all(), Err(STILL_LOOKING.to_owned()));
        while let Some(again) = live.retries().filter(|c| !c.files.is_empty()) {
            live.update(&again);
        }
        let _ = live.keep();
        let why = live.library_has_all().unwrap_err();
        assert!(why.contains("doesn't have Night_1.flp"), "{why}");
        // On the list with its error, and not in the library, so the next start finds it new and reads it.
        assert!(live.saves.iter().any(|s| s.name == "Night_1" && s.error.is_some()));
        assert!(open(&songs).saves.iter().all(|s| s.name != "Night_1"));
        // Let go of, it's read: the library has it.
        std::fs::remove_dir_all(&night).unwrap();
        std::fs::write(&night, tiny_flp()).unwrap();
        live.update(&Changes { files: vec![night.display().to_string()], ..Changes::default() });
        live.keep().unwrap().unwrap();
        assert_eq!(live.library_has_all(), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_that_moves_again_after_the_library_refused_its_move_stays_one_song() {
        let dir = std::env::temp_dir().join(format!("mo-live-moved-twice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(dir.join("library.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL COLLATE NOCASE,
                     name TEXT NOT NULL, daw TEXT NOT NULL, folder TEXT, size INTEGER, mtime INTEGER, info TEXT);",
            )
            .unwrap();
        let songs = dir.join(mo_library::songs_db::FILE_NAME);
        mo_library::songs_db::make(&dir.join("library.db"), &songs, &mut |_| {}).unwrap();
        assert!(mo_library::songs_db::at_start(&dir, "test").is_songs_db());
        let mut live = live(vec![save(1, "C:\\a", "Dusk_1")]);
        live.writes = Some(songs.clone());
        // Read, kept, then moved twice: the library won't take the first move.
        let moved = |live: &mut Live, folder: &str| {
            let s = &mut live.saves[0];
            s.folder = folder.into();
            s.path = format!("{folder}\\Dusk_1.flp");
            live.to_put.insert(s.id);
            live.details.lock().unwrap().insert(s.id, SaveDetail { save: s.clone(), ..SaveDetail::default() });
            live.keep().unwrap().unwrap()
        };
        assert_eq!(moved(&mut live, "C:\\a").written.put, 1);
        rusqlite::Connection::open(&songs)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE UPDATE ON projects WHEN NEW.folder = 'C:\\b'
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();
        assert_eq!(moved(&mut live, "C:\\b").not_kept.len(), 1);
        // Still where it was in the library, which goes on being asked for it there: the same row moves, not a new one.
        let kept = moved(&mut live, "C:\\c");
        assert_eq!((kept.written.put, kept.not_kept.len()), (1, 0), "{kept:?}");
        let rows: Vec<(i64, String)> =
            Library::open_read_only(&songs).unwrap().saves().unwrap().into_iter().map(|s| (s.id, s.path)).collect();
        assert_eq!(rows, [(1, "C:\\c\\Dusk_1.flp".to_owned())]);
        // Gone from there: marked missing in the library, at the path it has there.
        live.saves[0].file_missing = true;
        live.to_mark.insert(1);
        assert_eq!(live.keep().unwrap().unwrap().written.missing, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
