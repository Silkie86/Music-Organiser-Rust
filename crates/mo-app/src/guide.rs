//! The quick start guide a new install opens on (Solomon, 23 Dec 2026: "it should look for them ask if they are the
//! correct ones then allow them to change it. it should be a part of a quick start guide"): three questions, one a
//! screen, each already answered with what was found on the computer: your project folders, your sample folders and your
//! MIDI packs. Yes keeps what's ticked in the same folder lists Settings › Folders changes, and the app starts reading
//! it; the last screen says how far that is. Settings opens the guide again, on the folders the app looks in by then.
//!
//! The screens' rules and words are here, tested without a window; the looking is in [`find`], and mo-ui's `guide`
//! runs it on a background thread and shows the rows as they come.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use mo_library::folders::{self, FolderList};
use mo_library::songs::thousands;
use mo_library::{Library, scan};

use crate::help::PageHelp;
use crate::places::Place;
use crate::sound_scan::ScanState;

pub mod find;

use find::{Projects, Sounds, Swept, Where, text_key};

/// The setting that says how the guide stands: [`OPEN`] from a new install's first start until it's finished or
/// skipped, so one closed halfway opens again at the next start; [`DONE`] after that; none for an app from before it.
pub const KEY: &str = "guide";
pub const OPEN: &str = "open";
pub const DONE: &str = "done";

/// The guide's name, as the key sheet, Ctrl+K, an F12 note and the log say it.
pub const NAME: &str = "Quick start guide";

/// The key sheet's help while the guide is open.
pub const HELP: PageHelp = PageHelp {
    what: "Three questions, so the app knows where your songs, samples and MIDI packs are.",
    tips: &[
        "Tick the folders that are yours. Change picks another folder in one's place.",
        "Nothing in a folder is ever moved or changed: the app only reads it.",
        "Settings, Folders changes your answers any time, and opens this guide again.",
    ],
};

/// The guide's own two keys, as the key sheet and their buttons say them.
pub const KEYS: [(&str, &str); 2] = [("Enter", "Yes: the lit button"), ("Esc", "Back to the question before")];

/// The guide's screens, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Projects,
    Samples,
    Midi,
    Ready,
}

impl Step {
    /// The three questions.
    pub const QUESTIONS: [Step; 3] = [Step::Projects, Step::Samples, Step::Midi];

    pub fn index(self) -> usize {
        match self {
            Step::Projects => 0,
            Step::Samples => 1,
            Step::Midi => 2,
            Step::Ready => 3,
        }
    }

    fn next(self) -> Step {
        match self {
            Step::Projects => Step::Samples,
            Step::Samples => Step::Midi,
            Step::Midi | Step::Ready => Step::Ready,
        }
    }

    fn back(self) -> Step {
        match self {
            Step::Projects | Step::Samples => Step::Projects,
            Step::Midi => Step::Samples,
            Step::Ready => Step::Midi,
        }
    }

    /// The folder list its answer is kept in.
    pub fn list(self) -> Option<FolderList> {
        match self {
            Step::Projects => Some(FolderList::Projects),
            Step::Samples => Some(FolderList::Samples),
            Step::Midi => Some(FolderList::Midi),
            Step::Ready => None,
        }
    }

    /// The place on the rail it fills, which lights up while it's asked and is ticked after.
    pub fn place(self) -> Option<Place> {
        match self {
            Step::Projects => Some(Place::Songs),
            Step::Samples => Some(Place::Sounds),
            Step::Midi => Some(Place::Midi),
            Step::Ready => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Step::Projects => "Are these your project folders?",
            Step::Samples => "Are these your sample folders?",
            Step::Midi => "Do you have any MIDI packs?",
            Step::Ready => "You're set up",
        }
    }
}

/// A folder offered on a screen.
#[derive(Clone, Debug)]
struct Row {
    id: i32,
    path: String,
    /// The DAW its projects are from, "" when that isn't known or they're mixed.
    daw: &'static str,
    /// What it's called instead of its folder's name ("Splice"), or "".
    label: &'static str,
    ticked: bool,
    /// Found by the look, and not touched since: it goes again if there's nothing in it.
    guessed: bool,
    count: Count,
    /// How many of its sounds your songs use.
    used: usize,
    /// In one of your sample folders (a MIDI folder).
    inside: bool,
    /// Came with this program (FL Studio's packs), or "".
    came_with: &'static str,
    /// Every DAW with projects in it.
    daws: Vec<&'static str>,
    /// Found once its question was answered, and not looked at since ([`Guide::turned_up`]).
    late: bool,
    /// Some of what's in it is only online, so reading it downloads it.
    online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Count {
    Counting(usize),
    Projects(Projects),
    Sounds(Sounds),
    Midi(usize),
    /// It isn't there, or can't be read.
    Away,
}

/// A row as its screen shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// The folder's own number; for a DAW whose projects weren't found, its place among [`find::DAWS`] below zero.
    pub id: i32,
    pub name: String,
    pub daw: &'static str,
    /// Where it is, or what's wrong ([`Shown::missing`]).
    pub path: String,
    /// A DAW that's installed, with no project folder found: nothing to tick, only to find.
    pub missing: bool,
    pub ticked: bool,
    pub count: String,
    pub note: String,
}

/// What the look found, a piece at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// The DAWs' own project folders, the DAWs that are installed, and FL Studio's packs.
    Usual {
        folders: Vec<(&'static str, PathBuf)>,
        installed: Vec<&'static str>,
        packs: Option<PathBuf>,
    },
    /// What's kept elsewhere on the drives.
    Swept(Swept),
    Projects(String, Projects),
    /// How many sounds were counted in it so far.
    SoFar(String, usize),
    Sounds(String, Sounds),
    Midi(String, usize, bool),
    /// How many samples your songs use from each folder, and the folders they use that weren't offered.
    Used {
        counts: Vec<(String, usize)>,
        more: Vec<PathBuf>,
    },
    /// The look is over.
    Done,
}

/// A change to a folder list: the folder goes on it, or comes off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub list: FolderList,
    pub folder: String,
    pub add: bool,
}

/// The guide, as it stands.
#[derive(Clone, Debug)]
pub struct Guide {
    step: Step,
    /// A new install's: what's found is ticked, as nothing was chosen before.
    first: bool,
    /// The folder lists as they're kept, by step.
    listed: [Vec<String>; 3],
    rows: [Vec<Row>; 3],
    next_id: i32,
    installed: Vec<&'static str>,
    /// Still looking on the drives.
    looking: bool,
    /// Folders went on the step's list since the guide opened, so there's more to read for the last screen to follow.
    more: [bool; 3],
    /// The questions answered: what's found after that is only offered, never ticked.
    answered: [bool; 3],
    /// Folders the look offered that aren't to be offered again: another was picked in their place, or there was
    /// nothing in them.
    gone: [Vec<String>; 3],
}

/// What adding a folder did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Added {
    /// It's on the screen now, and is to be counted.
    New,
    /// It was there already, and is ticked now.
    There,
    /// It's in this ticked folder, so what's in it is read already: nothing changed.
    Inside(String),
}

/// How far the app is with reading your music, for the last screen ([`Guide::rows_read`]).
#[derive(Clone, Debug, Default)]
pub struct Reading {
    /// The project folders were given to Songs, which hasn't finished with them.
    pub songs_busy: bool,
    /// How many saves of how many were read, while they are ([`crate::live::reading_now`]).
    pub songs: Option<(usize, usize)>,
    /// They were all read, and are being put in the list.
    pub songs_were_read: bool,
    /// The sample folders' scan, as it stands.
    pub sounds: Option<ScanState>,
    /// The MIDI folders were given to the MIDI page, which hasn't begun on them.
    pub midi_waits: bool,
    /// How far reading MIDI is, from 0 to 1, while it goes on.
    pub midi: Option<f32>,
}

/// A row of the last screen: how far reading that kind is (0 to 1), in words, and whether it's done.
#[derive(Clone, Debug, PartialEq)]
pub struct Read {
    pub level: f32,
    pub words: String,
    pub done: bool,
}

impl Guide {
    /// The guide at its first question, on the folder lists as they're kept (projects, samples, MIDI). `first` on a new
    /// install.
    pub fn new(first: bool, listed: [Vec<String>; 3]) -> Guide {
        let mut guide = Guide {
            step: Step::Projects,
            first,
            listed: listed.clone(),
            rows: [Vec::new(), Vec::new(), Vec::new()],
            next_id: 0,
            installed: Vec::new(),
            looking: true,
            more: [false; 3],
            answered: [false; 3],
            gone: Default::default(),
        };
        for (step, folders) in Step::QUESTIONS.into_iter().zip(listed) {
            for folder in folders {
                guide.offer(step, folder, true, false);
            }
        }
        guide
    }

    pub fn step(&self) -> Step {
        self.step
    }

    pub fn is_first(&self) -> bool {
        self.first
    }

    fn is_answered(&self, step: Step) -> bool {
        self.answered.get(step.index()).is_some_and(|a| *a)
    }

    /// Whether a folder found for `step` is ticked from the start: on a new install, until there's an answer. After it,
    /// a tick would say a folder is read that no one said yes to.
    fn ticks(&self, step: Step) -> bool {
        self.first && !self.is_answered(step) && self.listed.get(step.index()).is_some_and(Vec::is_empty)
    }

    fn rows(&self, step: Step) -> &[Row] {
        self.rows.get(step.index()).map_or(&[], Vec::as_slice)
    }

    fn rows_mut(&mut self, step: Step) -> Option<&mut Vec<Row>> {
        self.rows.get_mut(step.index())
    }

    fn row_at(&mut self, step: Step, path: &str) -> Option<&mut Row> {
        let own = text_key(path);
        self.rows_mut(step)?.iter_mut().find(|r| text_key(&r.path) == own)
    }

    /// Puts `folder` on `step`'s screen, unless it's there already. Whether it's new.
    fn offer(&mut self, step: Step, folder: String, ticked: bool, guessed: bool) -> bool {
        if folder.trim().is_empty() || self.row_at(step, &folder).is_some() {
            return false;
        }
        self.next_id += 1;
        let row = Row {
            id: self.next_id,
            label: if step == Step::Samples && is_splice(&folder) { "Splice" } else { "" },
            path: folder,
            daw: "",
            ticked,
            guessed,
            count: Count::Counting(0),
            used: 0,
            inside: false,
            came_with: "",
            daws: Vec::new(),
            late: guessed && self.is_answered(step),
            online: false,
        };
        if let Some(rows) = self.rows_mut(step) {
            rows.push(row);
        }
        true
    }

    /// Offers a folder the look found, unless one that's offered holds it or is in it, or it's gone from the screen.
    fn guess(&mut self, step: Step, folder: &Path) -> bool {
        let folder = folder.to_string_lossy().into_owned();
        let near = |r: &Row| scan::is_inside(&r.path, &folder) || scan::is_inside(&folder, &r.path);
        // One that came with a program is no reason to leave out the folder it's in.
        let there = self.rows(step).iter().any(|r| r.came_with.is_empty() && near(r));
        let gone = self.gone.get(step.index()).is_some_and(|g| g.iter().any(|g| scan::is_inside(&folder, g)));
        !there && !gone && self.offer(step, folder, self.ticks(step), true)
    }

    fn isnt_to_come_back(&mut self, step: Step, folder: String) {
        if let Some(gone) = self.gone.get_mut(step.index()) {
            gone.push(folder);
        }
    }

    /// The ticked folder on `step`'s screen that `folder` is in, itself aside.
    fn ticked_around(&self, step: Step, folder: &str) -> Option<&str> {
        let own = text_key(folder);
        let around = |r: &&Row| r.ticked && text_key(&r.path) != own && scan::is_inside(folder, &r.path);
        self.rows(step).iter().find(around).map(|r| r.path.as_str())
    }

    /// Takes in a piece of what the look found.
    pub fn take(&mut self, found: Found) {
        match found {
            Found::Usual { folders, installed, packs } => {
                self.installed = installed;
                for (daw, folder) in folders {
                    let folder = folder.to_string_lossy().into_owned();
                    // Your Documents, say, are read whole.
                    if self.ticked_around(Step::Projects, &folder).is_some() {
                        continue;
                    }
                    self.offer(Step::Projects, folder.clone(), self.ticks(Step::Projects), false);
                    if let Some(row) = self.row_at(Step::Projects, &folder) {
                        row.daw = daw;
                    }
                }
                if let Some(packs) = packs.map(|p| p.to_string_lossy().into_owned()) {
                    // They came with it, and FL Studio finds them itself.
                    self.offer(Step::Samples, packs.clone(), false, true);
                    if let Some(row) = self.row_at(Step::Samples, &packs) {
                        (row.label, row.came_with) = ("FL Studio's own packs", "FL Studio");
                    }
                }
                self.own_packs_last();
            }
            Found::Swept(swept) => {
                for (step, folders) in Step::QUESTIONS.into_iter().zip([swept.projects, swept.samples, swept.midi]) {
                    for folder in folders {
                        self.guess(step, &folder);
                    }
                }
                for folder in swept.online {
                    if let Some(row) = self.row_at(Step::Samples, &folder.to_string_lossy())
                        && row.guessed
                    {
                        // Reading it would download it all: that's for you to say.
                        (row.online, row.ticked) = (true, false);
                    }
                }
                self.own_packs_last();
            }
            Found::Projects(folder, projects) => {
                self.counted(Step::Projects, &folder, projects.count == 0, |row| {
                    if row.daw.is_empty() {
                        row.daw = projects.daw;
                    }
                    row.daws.clone_from(&projects.daws);
                    row.count = if projects.away { Count::Away } else { Count::Projects(projects) };
                });
            }
            Found::SoFar(folder, so_far) => {
                if let Some(row) = self.row_at(Step::Samples, &folder)
                    && matches!(row.count, Count::Counting(_))
                {
                    row.count = Count::Counting(so_far);
                }
            }
            Found::Sounds(folder, sounds) => {
                self.counted(Step::Samples, &folder, sounds.count == 0, |row| {
                    row.count = if sounds.away { Count::Away } else { Count::Sounds(sounds) };
                });
                if self.step >= Step::Midi {
                    self.offer_their_midi();
                }
            }
            Found::Midi(folder, files, away) => {
                self.counted(Step::Midi, &folder, files == 0, |row| {
                    row.count = if away { Count::Away } else { Count::Midi(files) };
                });
            }
            Found::Used { counts, more } => {
                for (folder, used) in counts {
                    if let Some(row) = self.row_at(Step::Samples, &folder) {
                        row.used = used;
                    }
                }
                for folder in more {
                    self.guess(Step::Samples, &folder);
                }
                self.own_packs_last();
            }
            Found::Done => self.looking = false,
        }
    }

    /// A folder was counted: `keep` gives its row what was found. One the look only guessed goes when it's `empty`.
    fn counted(&mut self, step: Step, folder: &str, empty: bool, keep: impl FnOnce(&mut Row)) {
        let own = text_key(folder);
        let Some(rows) = self.rows.get_mut(step.index()) else { return };
        if empty && let Some(at) = rows.iter().position(|r| r.guessed && text_key(&r.path) == own) {
            rows.remove(at);
            self.isnt_to_come_back(step, folder.to_owned());
            return;
        }
        if let Some(row) = rows.iter_mut().find(|r| text_key(&r.path) == own) {
            keep(row);
        }
    }

    /// FL Studio's own packs come after your sample folders, however late those are found.
    fn own_packs_last(&mut self) {
        if let Some(rows) = self.rows_mut(Step::Samples) {
            rows.sort_by_key(|r| !r.came_with.is_empty());
        }
    }

    /// Offers the MIDI in the sample folders you said are yours: the folders it's in, when they're few and hold all of
    /// it, else the sample folder itself.
    fn offer_their_midi(&mut self) {
        let mut found: Vec<(String, usize)> = Vec::new();
        for row in self.rows(Step::Samples).iter().filter(|r| r.ticked) {
            let Count::Sounds(sounds) = &row.count else { continue };
            let theirs: usize = sounds.midi_folders.iter().map(|(_, n)| n).sum();
            if sounds.midi > 0 && theirs == sounds.midi && sounds.midi_folders.len() <= 3 {
                found.extend(sounds.midi_folders.iter().cloned());
            } else if sounds.midi > 0 {
                found.push((row.path.clone(), sounds.midi));
            }
        }
        for (folder, files) in found {
            if self.guess(Step::Midi, Path::new(&folder))
                && let Some(row) = self.row_at(Step::Midi, &folder)
            {
                (row.inside, row.count) = (true, Count::Midi(files));
            }
        }
    }

    /// Ticks a row, or takes its tick off.
    pub fn tick(&mut self, id: i32, on: bool) {
        if let Some(row) = self.rows_mut(self.step).and_then(|rows| rows.iter_mut().find(|r| r.id == id)) {
            (row.ticked, row.guessed) = (on, false);
        }
    }

    /// The folder you picked instead of row `id`'s (or for a DAW whose projects weren't found: [`Shown::id`]).
    pub fn change(&mut self, id: i32, folder: String) -> Added {
        let daw = usize::try_from(-1 - id).ok().and_then(|i| find::DAWS.get(i).copied()).unwrap_or_default();
        let step = self.step;
        let own = text_key(&folder);
        let old = self.rows(step).iter().find(|r| r.id == id).map(|r| r.path.clone());
        if old.as_ref().is_some_and(|old| text_key(old) == own) {
            self.tick(id, true);
            return Added::There;
        }
        // One in the folder it's picked instead of is fine: that one goes.
        if let Some(around) = self.ticked_around(step, &folder).filter(|a| Some(*a) != old.as_deref()) {
            return Added::Inside(around.to_owned());
        }
        let new = self.put(folder);
        let Some(rows) = self.rows.get_mut(step.index()) else { return new };
        if let Some(i) = rows.iter().position(|r| text_key(&r.path) == own) {
            let mut row = rows.remove(i);
            if new == Added::New {
                row.daw = daw;
            }
            // In its place, not at the end.
            if let Some(at) = rows.iter().position(|r| r.id == id) {
                let old = rows.remove(at);
                rows.insert(at, row);
                self.isnt_to_come_back(step, old.path);
            } else {
                rows.insert(i.min(rows.len()), row);
            }
        }
        new
    }

    /// A folder you added yourself, ticked.
    pub fn add(&mut self, folder: String) -> Added {
        match self.ticked_around(self.step, &folder) {
            Some(around) => Added::Inside(around.to_owned()),
            None => self.put(folder),
        }
    }

    fn put(&mut self, folder: String) -> Added {
        let step = self.step;
        let new = self.offer(step, folder.clone(), true, false);
        if let Some(row) = self.row_at(step, &folder) {
            (row.ticked, row.guessed) = (true, false);
        }
        self.own_packs_last();
        if new { Added::New } else { Added::There }
    }

    /// What Yes changes in the step's folder list: the ticked folders that aren't on it go on, and those on it that
    /// aren't ticked any more come off.
    pub fn changes(&self) -> Vec<Change> {
        let (Some(list), Some(listed)) = (self.step.list(), self.listed.get(self.step.index())) else {
            return Vec::new();
        };
        let ticked: Vec<&str> = self.rows(self.step).iter().filter(|r| r.ticked).map(|r| r.path.as_str()).collect();
        let keys = |paths: &[&str]| paths.iter().map(|p| text_key(p)).collect::<HashSet<_>>();
        let on = keys(&ticked);
        let was = keys(&listed.iter().map(String::as_str).collect::<Vec<_>>());
        let off = listed.iter().filter(|f| !on.contains(&text_key(f)));
        let new = ticked.iter().filter(|f| !was.contains(&text_key(f)));
        off.map(|f| Change { list, folder: f.clone(), add: false })
            .chain(new.map(|f| Change { list, folder: (*f).to_owned(), add: true }))
            .collect()
    }

    /// "I don't have any" on the MIDI screen: nothing there stays ticked.
    pub fn none_of_them(&mut self) {
        if let Some(rows) = self.rows_mut(self.step) {
            for row in rows {
                (row.ticked, row.guessed) = (false, false);
            }
        }
    }

    /// Yes: the step's list is what's ticked from now on, and it's on to the next question. What changes in the list,
    /// to be kept.
    pub fn yes_to(&mut self) -> Vec<Change> {
        let changes = self.changes();
        let ticked = self.rows(self.step).iter().filter(|r| r.ticked).map(|r| r.path.clone()).collect();
        if let Some(listed) = self.listed.get_mut(self.step.index()) {
            *listed = ticked;
        }
        if let Some(more) = self.more.get_mut(self.step.index()) {
            *more |= changes.iter().any(|c| c.add);
        }
        if let Some(answered) = self.answered.get_mut(self.step.index()) {
            *answered = true;
        }
        self.step = self.step.next();
        if self.step == Step::Midi {
            self.offer_their_midi();
        }
        changes
    }

    /// `list` is `now` in the library: what a change that couldn't be kept left it as, so another Yes tries again.
    pub fn list_is(&mut self, list: FolderList, now: Vec<String>) {
        if let Some(at) = Step::QUESTIONS.iter().position(|s| s.list() == Some(list))
            && let Some(listed) = self.listed.get_mut(at)
        {
            *listed = now;
        }
    }

    pub fn back(&mut self) {
        self.go_to(self.step.back());
    }

    /// To a question again: from the last screen, to one that more folders turned up for, or to the first.
    pub fn go_to(&mut self, step: Step) {
        self.step = step;
        if step == Step::Midi {
            self.offer_their_midi();
        }
        for row in self.rows_mut(step).into_iter().flatten() {
            row.late = false;
        }
    }

    /// The first question more folders were found for after its answer, and that in words, for the last screen: a
    /// drive can take longer to look through than you do to say yes.
    pub fn turned_up(&self) -> Option<(Step, String)> {
        Step::QUESTIONS.into_iter().find_map(|step| {
            // Once it's sure there's something in it.
            let counted = |r: &Row| !matches!(r.count, Count::Counting(_) | Count::Away);
            let n = self.rows(step).iter().filter(|r| r.late && !r.ticked && counted(r)).count();
            let (one, many) = match step {
                Step::Projects => ("project folder", "project folders"),
                Step::Samples => ("sample folder", "sample folders"),
                Step::Midi | Step::Ready => ("folder with MIDI", "folders with MIDI"),
            };
            (n > 0).then(|| (step, format!("{} more {} turned up", thousands(n), if n == 1 { one } else { many })))
        })
    }

    /// What Skip still keeps: a new install's project folders, as ticked, on the first question. The app looked in the
    /// DAWs' own before there was a guide, and would have nothing to show otherwise.
    pub fn skipped(&self) -> Vec<Change> {
        if self.first && self.step == Step::Projects { self.changes() } else { Vec::new() }
    }

    /// The folders the step's list now holds, for the sample folders' uses.
    pub fn project_folders(&self) -> &[String] {
        self.listed.first().map_or(&[], Vec::as_slice)
    }

    /// The folders offered on `step`'s screen.
    pub fn folders(&self, step: Step) -> Vec<String> {
        self.rows(step).iter().map(|r| r.path.clone()).collect()
    }

    /// The step's rows as they show; `today` is for the newest song's day.
    pub fn shown(&self, today: NaiveDate) -> Vec<Shown> {
        let mut names: HashSet<String> = HashSet::new();
        let mut out: Vec<Shown> = Vec::new();
        for row in self.rows(self.step) {
            let name = row_names(row).into_iter().find(|n| !names.contains(n)).unwrap_or_else(|| row.path.clone());
            names.insert(name.clone());
            let (count, note) = self.count_words(row, today);
            out.push(Shown {
                id: row.id,
                name,
                daw: row.daw,
                path: row.path.clone(),
                missing: false,
                ticked: row.ticked,
                count,
                note,
            });
        }
        if self.step == Step::Projects {
            for (i, daw) in find::DAWS.into_iter().enumerate() {
                let found = |r: &Row| r.daw == daw || r.daws.contains(&daw);
                if self.installed.contains(&daw) && !self.rows(Step::Projects).iter().any(found) {
                    out.push(Shown {
                        id: -1 - i32::try_from(i).unwrap_or(0),
                        name: daw.to_owned(),
                        daw,
                        path: if self.looking {
                            "Installed: looking for its projects\u{2026}".to_owned()
                        } else {
                            "Installed, but its projects weren't in the usual places".to_owned()
                        },
                        missing: true,
                        ..Shown::default()
                    });
                }
            }
        }
        out
    }

    /// A row's two lines on its right: how much is in it, and what else there is to know it by.
    fn count_words(&self, row: &Row, today: NaiveDate) -> (String, String) {
        let listed = self.listed.get(self.step.index()).is_some_and(|l| {
            let own = text_key(&row.path);
            l.iter().any(|f| text_key(f) == own)
        });
        let (count, note) = match &row.count {
            Count::Counting(0) => ("Counting\u{2026}".to_owned(), String::new()),
            Count::Counting(n) => (format!("{} so far\u{2026}", thousands(*n)), String::new()),
            Count::Away => ("Not there now".to_owned(), String::new()),
            Count::Projects(p) => {
                let newest = p.newest.as_ref().and_then(|(name, at)| Some((name, day_words(*at, today)?)));
                let note = newest.map(|(name, day)| format!("Newest: {name}, {day}")).unwrap_or_default();
                (several(p.count, "project", "projects"), note)
            }
            Count::Sounds(s) => {
                let note = match (row.came_with, row.used) {
                    ("", _) if row.online => "Some of it is only online".to_owned(),
                    ("", 0) => String::new(),
                    ("", 1) => "Your songs use 1 of them".to_owned(),
                    ("", n) => format!("Your songs use {} of them", thousands(n)),
                    (program, _) => format!("Came with {program}"),
                };
                (several(s.count, "sound", "sounds"), note)
            }
            Count::Midi(n) => {
                let note = if row.inside { "In your sample folder" } else { "" };
                (several(*n, "file", "files"), note.to_owned())
            }
        };
        if self.step == Step::Projects && listed && !row.ticked {
            return (count, "Songs already listed stay".to_owned());
        }
        (count, note)
    }

    /// The line under the step's title.
    pub fn under(&self) -> String {
        let name = crate::product::NAME;
        let computer = if cfg!(target_os = "macos") { "this Mac" } else { "this PC" };
        match self.step {
            Step::Projects if !self.first => {
                format!("{name} looks for songs in the ticked ones, and in every folder inside them.")
            }
            Step::Projects if self.installed.is_empty() && self.looking => {
                format!("{name} is looking for the DAWs on {computer} and where each one saves its songs.")
            }
            Step::Projects if self.installed.is_empty() && self.rows(Step::Projects).is_empty() => {
                format!("{name} couldn't find a DAW on {computer}. Add the folder your projects are in.")
            }
            Step::Projects if self.installed.is_empty() => {
                format!("{name} looked for folders with projects in them on {computer}.")
            }
            Step::Projects => {
                format!("{name} found the DAWs on {computer} and looked where each one saves its songs.")
            }
            Step::Samples => format!("{name} only reads them. It never moves or deletes a sample."),
            Step::Midi => "The MIDI inside your songs is already in. This is for packs you've downloaded.".to_owned(),
            Step::Ready => format!("{name} is reading your music. You can start using it now."),
        }
    }

    /// Under the rows while more may still come, else "".
    pub fn looking(&self) -> &'static str {
        let counting = |r: &Row| r.ticked && matches!(r.count, Count::Counting(_));
        match self.step {
            Step::Ready => "",
            _ if self.looking => "Looking on your drives too\u{2026}",
            // The MIDI in them is offered once they're counted.
            Step::Midi if self.rows(Step::Samples).iter().any(counting) => "Looking in your sample folders\u{2026}",
            _ => "",
        }
    }

    /// The lit button's words.
    pub fn yes(&self) -> &'static str {
        let ticked = self.rows(self.step).iter().filter(|r| r.ticked).count();
        match (self.step, ticked) {
            (Step::Ready, _) => "Show my songs",
            (_, 0) => "Next",
            (Step::Midi, 1) => "Yes, use this one",
            (Step::Midi, _) => "Yes, use these",
            (_, 1) => "Yes, this is right",
            (_, _) => "Yes, these are right",
        }
    }

    /// The quiet words beside it, which leave without an answer, and their tooltip.
    pub fn otherwise(&self) -> (&'static str, &'static str) {
        match self.step {
            Step::Projects if self.first => (
                "Skip the guide",
                "Uses the project folders ticked here. Settings \u{203a} Folders changes them any time, and opens this \
                 guide again.",
            ),
            Step::Projects | Step::Samples => (
                "Skip the guide",
                "Settings \u{203a} Folders changes your folders any time, and opens this guide again.",
            ),
            Step::Midi => ("I don't have any", "Settings \u{203a} Folders takes some any time"),
            Step::Ready => ("", ""),
        }
    }

    /// The rows of the folders on `step`'s list, as it's kept: each once, those in another of them aside.
    fn kept(&self, step: Step) -> impl Iterator<Item = &Row> {
        let listed = self.listed.get(step.index()).map_or(&[][..], Vec::as_slice);
        let on: HashSet<String> = listed.iter().map(|f| text_key(f)).collect();
        self.rows(step).iter().filter(move |r| {
            let own = text_key(&r.path);
            on.contains(&own) && !listed.iter().any(|f| text_key(f) != own && scan::is_inside(&r.path, f))
        })
    }

    /// What's in the folders on the step's list: projects, sounds or MIDI files.
    pub fn total(&self, step: Step) -> usize {
        let counts = self.kept(step).map(|r| match &r.count {
            Count::Projects(p) => p.count,
            Count::Sounds(s) => s.count,
            Count::Midi(n) => *n,
            Count::Counting(_) | Count::Away => 0,
        });
        counts.sum()
    }

    /// Whether one of them is still being counted.
    fn is_counting(&self, step: Step) -> bool {
        self.kept(step).any(|r| matches!(r.count, Count::Counting(_)))
    }

    /// The last screen's rows, in the questions' order: how far reading each kind is, as `now` says.
    pub fn rows_read(&self, now: &Reading) -> [Read; 3] {
        let [songs_more, sounds_more, _] = self.more;
        let projects = self.total(Step::Projects);
        let songs = match now.songs {
            Some((done, of)) => part_read(done, of),
            None if now.songs_busy && songs_more && now.songs_were_read => {
                Read { level: 0.99, words: "Nearly there\u{2026}".to_owned(), done: false }
            }
            None if now.songs_busy && songs_more => part_read(0, projects),
            None if self.is_counting(Step::Projects) => part_read(0, 0),
            None => all_read(projects, "project", "projects"),
        };
        let sounds = if sounds_more {
            self.sounds_read(now.sounds.as_ref())
        } else if self.is_counting(Step::Samples) {
            part_read(0, 0)
        } else {
            all_read(self.total(Step::Samples), "sound", "sounds")
        };
        let files = self.total(Step::Midi);
        let midi = match now.midi {
            Some(part) => Read { level: part.min(0.99), words: format!("{:.0}% read", part * 100.0), done: false },
            None if now.midi_waits => Read { level: 0.0, words: "Waiting its turn".to_owned(), done: false },
            None if self.is_counting(Step::Midi) => part_read(0, 0),
            None if files > 0 => all_read(files, "file", "files"),
            // No packs: what there is comes from the songs, once they're read.
            None if !songs.done => Read { level: 0.0, words: "After your songs".to_owned(), done: false },
            None if projects > 0 => Read { level: 1.0, words: "From your songs".to_owned(), done: true },
            None => all_read(0, "file", "files"),
        };
        [songs, sounds, midi]
    }

    /// How many of the sounds in the sample folders the app has listened to, and of how many: those of a folder its
    /// scan hasn't come to yet, none.
    fn sounds_read(&self, scan: Option<&ScanState>) -> Read {
        let (mut done, mut of, mut to_come) = (0, 0, false);
        for row in self.kept(Step::Samples).filter(|r| r.count != Count::Away) {
            let own = text_key(&row.path);
            if let Some(f) = scan.and_then(|s| s.folders.iter().find(|f| text_key(&f.folder) == own)) {
                done += f.files.saturating_sub(f.to_listen) + f.listened;
                of += f.files;
            } else {
                to_come = true;
                if let Count::Sounds(s) = &row.count {
                    of += s.count;
                }
            }
        }
        match scan {
            _ if !to_come && done >= of => all_read(of, "sound", "sounds"),
            // It ended before it was done (the drive was unplugged, say); the next scan goes on from there.
            Some(s) if !s.running && s.stopped.is_some() && !to_come => {
                let so_far = part_read(done, of);
                Read { words: format!("Stopped at {}", so_far.words), ..so_far }
            }
            _ => part_read(done, of),
        }
    }

    /// Whether one of the DAWs is here: installed, or with projects in a folder you ticked.
    pub fn has_daw(&self, daw: &str) -> bool {
        let found = |r: &Row| r.ticked && (r.daw == daw || r.daws.contains(&daw));
        self.installed.contains(&daw) || self.rows(Step::Projects).iter().any(found)
    }
}

/// "4,120 of 22,146", and the meter as far along.
fn part_read(done: usize, of: usize) -> Read {
    #[expect(clippy::cast_precision_loss, reason = "a meter's length")]
    let level = if of == 0 { 0.0 } else { (done as f32 / of as f32).min(0.99) };
    let words =
        if of == 0 { "Looking\u{2026}".to_owned() } else { format!("{} of {}", thousands(done), thousands(of)) };
    Read { level, words, done: false }
}

/// "260 projects" and a full meter, or none of them and an empty one.
fn all_read(n: usize, one: &str, many: &str) -> Read {
    Read { level: if n == 0 { 0.0 } else { 1.0 }, words: several(n, one, many), done: true }
}

/// "No projects", "1 project", "1,204 projects".
fn several(n: usize, one: &str, many: &str) -> String {
    match n {
        0 => format!("No {many}"),
        1 => format!("1 {one}"),
        n => format!("{} {many}", thousands(n)),
    }
}

/// What a row may be called, the best first: its DAW, its own label, its folder, its folder and the one it's in.
fn row_names(row: &Row) -> Vec<String> {
    let slashes = row.path.replace('\\', "/");
    let mut parts = slashes.trim_end_matches('/').rsplit('/').filter(|p| !p.is_empty());
    let folder = parts.next().unwrap_or(&row.path).to_owned();
    let above = parts.next().map(|above| format!("{folder} in {above}"));
    [row.daw, row.label].into_iter().filter(|n| !n.is_empty()).map(str::to_owned).chain([folder]).chain(above).collect()
}

/// Splice's own folder, or the Samples folder in it.
fn is_splice(folder: &str) -> bool {
    let folder = text_key(folder);
    ["/Splice", "/Splice/Samples"].iter().any(|end| folder.ends_with(&text_key(end)))
}

/// "today", "yesterday", "18 Dec", "18 Dec 2024"; none for a time that can't be a date.
fn day_words(at: i64, today: NaiveDate) -> Option<String> {
    let day = Local.timestamp_opt(at, 0).single()?.date_naive();
    Some(match today.signed_duration_since(day).num_days() {
        0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        _ if day.year() == today.year() => day.format("%-d %b").to_string(),
        _ => day.format("%-d %b %Y").to_string(),
    })
}

/// Looks for your music at `at`, giving `tell` each piece as it's found: the DAWs' own folders first, then what's
/// elsewhere on the drives, then how much is in each. `listed` are the folder lists as they're kept. Takes seconds to a
/// minute, on the rayon pool it runs in; stops when `stop` says so.
pub fn look(at: &Where, listed: &[Vec<String>; 3], stop: &(dyn Fn() -> bool + Sync), tell: &(dyn Fn(Found) + Sync)) {
    let [projects, samples, midi] = listed;
    let usual = find::usual(at);
    let packs = find::fl_packs(at);
    tell(Found::Usual { folders: usual.clone(), installed: find::installed(at), packs: packs.clone() });
    let text = |p: &PathBuf| p.to_string_lossy().into_owned();
    let count_projects = |folders: Vec<String>, seen: &mut HashSet<String>| {
        for folder in folders {
            if !stop() && seen.insert(text_key(&folder)) {
                let counted = find::count_projects(&folder, stop);
                if !stop() {
                    tell(Found::Projects(folder, counted));
                }
            }
        }
    };
    let known: Vec<String> = projects.iter().cloned().chain(usual.iter().map(|(_, p)| text(p))).collect();
    let mut seen = HashSet::new();
    // Both at once, the drives first: what's kept elsewhere is what the next questions are about.
    let (swept, ()) = rayon::join(
        || {
            let swept = find::sweep(at, &[known.clone(), samples.clone(), midi.clone()], stop);
            tell(Found::Swept(swept.clone()));
            swept
        },
        || count_projects(known.clone(), &mut seen),
    );
    count_projects(swept.projects.iter().map(text).collect(), &mut seen);
    tell(Found::Done);
    let mut seen = HashSet::new();
    for folder in samples.iter().cloned().chain(swept.samples.iter().map(text)).chain(packs.iter().map(text)) {
        if !stop() && seen.insert(text_key(&folder)) {
            count_sounds(&folder, stop, tell);
        }
    }
    let mut seen = HashSet::new();
    for folder in midi.iter().cloned().chain(swept.midi.iter().map(text)) {
        if !stop() && seen.insert(text_key(&folder)) {
            count_midi(&folder, stop, tell);
        }
    }
}

/// How often a big sample folder's row says how many sounds were counted in it so far.
const SAY_EVERY: Duration = Duration::from_millis(250);

/// Counts one sample folder, telling how far it is on the way.
pub fn count_sounds(folder: &str, stop: &(dyn Fn() -> bool + Sync), tell: &(dyn Fn(Found) + Sync)) {
    let so_far = AtomicUsize::new(0);
    let (done, ended) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        let so_far = &so_far;
        s.spawn(move || {
            while ended.recv_timeout(SAY_EVERY) == Err(RecvTimeoutError::Timeout) {
                tell(Found::SoFar(folder.to_owned(), so_far.load(Ordering::Relaxed)));
            }
        });
        let counted = find::count_sounds(folder, so_far, stop);
        drop(done);
        if !stop() {
            tell(Found::Sounds(folder.to_owned(), counted));
        }
    });
}

/// Counts one folder of projects or MIDI you picked yourself.
pub fn count(step: Step, folder: &str, stop: &(dyn Fn() -> bool + Sync), tell: &(dyn Fn(Found) + Sync)) {
    match step {
        Step::Projects => {
            let counted = find::count_projects(folder, stop);
            if !stop() {
                tell(Found::Projects(folder.to_owned(), counted));
            }
        }
        Step::Samples => count_sounds(folder, stop, tell),
        Step::Midi => count_midi(folder, stop, tell),
        Step::Ready => {}
    }
}

fn count_midi(folder: &str, stop: &(dyn Fn() -> bool + Sync), tell: &(dyn Fn(Found) + Sync)) {
    let (files, away) = find::count_midi(folder, stop);
    if !stop() {
        tell(Found::Midi(folder.to_owned(), files, away));
    }
}

/// Which samples the songs read so far use, from the library: how many are in each of `offered`, and the folders most
/// others come from ([`find::from_songs`]). `projects` are your project folders, whose own copies aren't counted.
pub fn used(at: &Where, library: &Path, projects: &[String], offered: &[String]) -> Result<Found, String> {
    let lib = Library::open_read_only(library).map_err(|e| e.to_string())?;
    let all = lib.sample_paths().map_err(|e| e.to_string())?;
    let mut seen: HashSet<String> = HashSet::new();
    let used: Vec<String> = all.into_values().flatten().filter(|p| seen.insert(text_key(p))).collect();
    let counts = offered.iter().cloned().zip(find::used_in(offered, &used)).collect();
    let taken: Vec<String> = offered.iter().chain(projects).cloned().collect();
    Ok(Found::Used { counts, more: find::from_songs(at, &used, &taken) })
}

/// Your folder lists as the library keeps them: project folders, sample folders, MIDI folders.
pub fn read_lists(library: &Path) -> Result<[Vec<String>; 3], String> {
    let lib = Library::open_read_only(library).map_err(|e| e.to_string())?;
    let list = |list: FolderList| match list.setting_key() {
        Some(key) => lib.list_setting(key),
        None => lib.roots(),
    };
    let read = |l: FolderList| list(l).map_err(|e| e.to_string());
    Ok([read(FolderList::Projects)?, read(FolderList::Samples)?, read(FolderList::Midi)?])
}

/// What keeping an answer did.
#[derive(Debug, Default)]
pub struct Kept {
    /// The changes made, for the log and for the pages whose folders they are: one a list had already isn't here.
    pub done: Vec<Change>,
    /// Those that couldn't be, in words.
    pub failed: Vec<String>,
}

impl Kept {
    /// Whether `list` changed, or with `added`, had a folder added.
    pub fn changed(&self, list: FolderList, added: bool) -> bool {
        self.done.iter().any(|c| c.list == list && (c.add || !added))
    }
}

/// Keeps an answer in the library's folder lists, the ones Settings › Folders changes.
pub fn keep(library: &Path, changes: Vec<Change>) -> Kept {
    let mut kept = Kept::default();
    for change in changes {
        let Change { list, folder, add } = &change;
        let done = if *add {
            folders::add_folder(library, *list, folder, &[])
        } else {
            folders::remove_folder(library, *list, folder, &[])
        };
        match done {
            Ok(folders::Changed::Done(_)) => kept.done.push(change),
            Ok(folders::Changed::AsItWas) => {}
            Err(e) => {
                kept.failed.push(format!("{folder} couldn't be {}: {e}", if *add { "added" } else { "taken off" }));
            }
        }
    }
    kept
}
