//! The Backup page's top card and folder lines, as plain data and words: where the backup stands ([`Status`], one state
//! at a time), and each folder with what goes of it, what's new and how far a run is with it ([`Row`]). Everything here
//! is worked out from what's already known, without asking a drive, so it's quick enough for the window's thread.

use std::path::PathBuf;

use chrono::NaiveDateTime;
use mo_backup::folders::Mode;
use mo_backup::plan::LeftOut;
use mo_formats::case;
use mo_space::size::{FileEntry, size_text};

use super::{
    Choices, Count, DriveRoom, Format, IN_BACKUP, LeftOutLine, Live, News, Numbers, OutsideFolder, PlanState, Prepared,
    Progress, RowState, Settings, StaysOut, There, bytes_of, drive_label, left_out_count, left_out_lines,
    left_out_title, short_place, thousands, when_text,
};
use crate::songs::plural;

/// What the page knows now.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    pub settings: &'a Settings,
    /// Whether the backup was there when it was last asked; `None` before that.
    pub there: Option<There>,
    /// Its folder was gone, and it's there again: what's kept of the last backup may not be about what's in it now, so
    /// nothing's said of that until it has been looked at.
    pub was_gone: bool,
    pub room: Option<DriveRoom>,
    pub plan: PlanState<'a>,
    /// What's new of that plan ([`super::look`]), when it has been looked at.
    pub news: Option<&'a News>,
    /// Why what's on the backup couldn't be read, when the last look failed: said, not looked for for ever.
    pub look_failed: Option<&'a str>,
    /// Where the run going now is, when one is.
    pub running: Option<&'a Progress>,
    pub now: NaiveDateTime,
}

/// Where the backup stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// No backup drive picked yet.
    NoDrive,
    /// It isn't plugged in.
    NotThere,
    /// The drive is there, but the backup's folder isn't: deleted, renamed, or the drive is another one.
    FolderGone,
    /// Nothing on the folder list, or everything on it off.
    NoFolders,
    /// Working out what goes, or what's new, and until then nothing can be said of it.
    Looking,
    /// That couldn't be worked out, or what's on the backup couldn't be read.
    CantLook,
    /// A run is going.
    Running,
    /// What's new doesn't all fit on the drive. A backup still goes: the songs first, then as much as fits.
    NoRoom,
    /// Something's new since the last backup (or nothing was ever backed up).
    New,
    /// Nothing's new, but not everything is on the backup: a folder couldn't be read, or samples your songs use stay out
    /// ([`StaysOut`]).
    NotAll,
    /// Everything is on the backup.
    AllBackedUp,
}

/// A figure and the words after it: "69.4 GB", "on the backup".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Figure {
    pub number: String,
    pub words: String,
}

/// How the bar is filled, each a part of it from 0 to 1, from its start on; the rest is empty.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bar {
    /// On the backup already (while a run goes: how far it is).
    pub done: f32,
    /// New.
    pub new: f32,
    /// New, and it doesn't fit.
    pub short: f32,
}

/// What the colour of the top card's round light says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Nothing to say yet: grey.
    Quiet,
    /// Green.
    Good,
    /// A backup is going: the accent.
    Working,
    /// Something needs a look: amber.
    Care,
    /// Red.
    Wrong,
}

/// The top card's round light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lamp {
    /// Its sign, by its name in the shared look's `Icons.named`.
    pub sign: &'static str,
    pub tone: Tone,
}

/// The top card.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: State,
    pub lamp: Lamp,
    /// "Backed up yesterday 17:53".
    pub head: String,
    /// Under it: "337 new files since then".
    pub line: String,
    /// What isn't on the backup though nothing's new ([`State::NotAll`]), and what couldn't be read whatever else is
    /// new, in amber under that, or empty: "1,240 samples in J:\\samples stay out (same drive)".
    pub stays_out: String,
    /// What went wrong last, or empty: a try that didn't get to its end ("Today 14:02: Stopped · 12 files checked"),
    /// apart from the last backup in `head` (BK-16), or what that one couldn't do.
    pub trouble: String,
    pub bar: Bar,
    /// Under the bar: "69.4 GB on the backup"; while a run goes, "1.4 of 2.2 GB" and the file it's on.
    pub left: Figure,
    /// At the other end: "2.2 GB new"; while a run goes, no number and "about 1 min left".
    pub right: Figure,
    /// "273 GB free", or empty.
    pub free: String,
    /// Whether Back up now does anything; when it doesn't, `why_not` says why, for its tooltip.
    pub can_run: bool,
    pub why_not: String,
}

/// A mark beside a folder's name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowMark {
    #[default]
    None,
    /// Not plugged in.
    Unplugged,
    /// On the backup's own drive.
    SameDrive,
    /// Inside the backup itself: nothing of it goes.
    InBackup,
}

/// A folder's line: one on the list, or one outside it that songs use samples from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub path: String,
    pub on: bool,
    /// 0 Whole, 1 Slimmed, 2 Off: the order of the switch (a folder outside the list has none: 1 or 2).
    pub mode: usize,
    /// What goes of it; for one that isn't plugged in, what the backup keeps of it. Empty when it's off or not known.
    pub size: String,
    /// What's new in it: "+0.6 GB". While a run goes, "0.6 of 1.4 GB" as it's copied and "0.6 GB" once it's done.
    pub new: String,
    /// Where it is: nothing new (a tick, when it's on the backup), waiting, being copied, or done.
    pub state: RowState,
    /// How far, 0 to 1, while it's being copied.
    pub part: f32,
    /// The backup has all that goes of it.
    pub all_there: bool,
    /// "310 samples", "Off · 1,240 samples", "Off".
    pub note: String,
    pub mark: RowMark,
    /// Why it's marked, what the backup still has of one that's off, or the folder on the list it's in.
    pub tip: String,
    /// It's outside the list and isn't plugged in: should it never be again, it can be forgotten
    /// ([`Settings::forget_outside`]).
    pub can_forget: bool,
}

/// A line of "Left out", and what its list opens with ([`left_out_files`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOutWords {
    pub why: LeftOut,
    /// "2 songs you unticked".
    pub title: String,
    /// Why, and how many files: a tooltip.
    pub note: String,
    pub size: String,
}

/// All of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Overview {
    pub status: Status,
    pub folders: Vec<Row>,
    pub outside: Vec<Row>,
    /// Everything that goes, with what the backup keeps of folders that aren't plugged in: "71.6 GB". Empty until it's
    /// worked out.
    pub total: String,
    pub left_out: Vec<LeftOutWords>,
    /// What's shown is from before your last change, while it's worked out again (BK-13).
    pub updating: bool,
}

/// Works all of it out.
pub fn overview(facts: &Facts<'_>) -> Overview {
    let plan = facts.plan.plan_for(facts.settings);
    let choices = plan.map(|p| Choices::of(p, facts.settings));
    let nothing = News::default();
    let count = plan.zip(choices.as_ref()).map(|(p, c)| facts.news.unwrap_or(&nothing).count(p, c));
    let short = facts.room.zip(facts.news).zip(plan.zip(choices.as_ref())).and_then(|((room, news), (p, c))| {
        news.room_needed(p, c, facts.settings).map(|needs| needs.saturating_sub(room.free)).filter(|&s| s > 0)
    });
    let stays_out = plan.zip(choices.as_ref()).map(|(p, c)| StaysOut::of(p, c)).unwrap_or_default();
    let rows = Rows { facts, plan, count: count.as_ref() };
    let folders = (0..facts.settings.folders.len()).map(|i| rows.folder(i)).collect();
    let outside = plan.into_iter().flat_map(|p| outside_shown(p, facts.settings));
    let left_out = plan.zip(choices.as_ref()).map(|(p, c)| {
        let songs = p.picks.iter().filter(|s| !s.goes(facts.settings)).count();
        left_out_lines(&p.plan, c).iter().map(|l| left_out_words(l, songs)).collect()
    });
    Overview {
        status: status(facts, count.as_ref(), short, &stays_out),
        folders,
        outside: outside.map(|(n, f)| rows.outside(n, f)).collect(),
        // With every folder off, nothing goes: no number for that.
        total: count
            .as_ref()
            .filter(|_| facts.settings.any_on())
            .map(|c| size_text(c.total.bytes.saturating_add(rows.kept_away())))
            .unwrap_or_default(),
        left_out: left_out.unwrap_or_default(),
        updating: matches!(facts.plan, PlanState::Old(_)),
    }
}

impl Overview {
    /// The same, a little further on with the run. Only where the run is changes, so what goes isn't counted again: a run
    /// says how far it is several times a second, and there can be 200,000 files.
    pub fn go_on(&mut self, facts: &Facts<'_>) {
        self.status = status(facts, None, None, &StaysOut::default());
        let (Some(Progress::Going(live)), Some(plan)) = (facts.running, facts.plan.plan_for(facts.settings)) else {
            return;
        };
        let on_list = plan.above.len();
        // A run that started with other folders than are shown: its lines aren't these.
        if live.rows.len() != on_list + plan.outside.len() || self.folders.len() != facts.settings.folders.len() {
            return;
        }
        let rows = Rows { facts, plan: Some(plan), count: None };
        for (i, row) in self.folders.iter_mut().enumerate().filter(|(_, r)| r.on && r.mark == RowMark::None) {
            if let Some(at) = rows.at(i) {
                rows.going(row, live, at);
            }
        }
        let outside = outside_shown(plan, facts.settings).map(|(n, _)| n);
        for (row, n) in self.outside.iter_mut().zip(outside).filter(|(r, _)| r.on && r.mark != RowMark::Unplugged) {
            if let Some(at) = Some(on_list + n).filter(|&at| at < live.rows.len()) {
                rows.going(row, live, at);
            }
        }
    }
}

/// The folders outside the list that have a line, each with its place in [`Prepared::outside`]: not those you said are
/// gone for good.
fn outside_shown<'a>(
    plan: &'a Prepared,
    settings: &'a Settings,
) -> impl Iterator<Item = (usize, &'a OutsideFolder)> + use<'a> {
    plan.outside.iter().enumerate().filter(|(_, f)| !settings.is_forgotten(f))
}

fn status(facts: &Facts<'_>, count: Option<&Count>, short: Option<u64>, stays_out: &StaysOut) -> Status {
    let s = facts.settings;
    let new = count.map(|c| c.total).unwrap_or_default();
    // Only what was looked up on the backup is new, not everything because nothing is known yet. With every folder off
    // there's nothing to be new.
    let known = facts.news.is_some_and(News::known) && count.is_some() && s.any_on();
    let state = match (&s.drive, facts.running) {
        (_, Some(_)) => State::Running,
        (None, _) => State::NoDrive,
        _ if facts.there == Some(There::NoDrive) => State::NotThere,
        _ if facts.there == Some(There::NoFolder) => State::FolderGone,
        _ if !s.any_on() => State::NoFolders,
        _ => match facts.plan {
            PlanState::Failed(_) => State::CantLook,
            _ if !known && facts.look_failed.is_some() => State::CantLook,
            _ if !known => State::Looking,
            _ if short.is_some() => State::NoRoom,
            _ if new.new_files > 0 => State::New,
            // Nothing new in the plan from before a change (a folder added, new saves) says nothing of what changed.
            PlanState::Old(_) => State::Looking,
            // Nor does nothing new in what could be read say anything of what couldn't.
            _ if stays_out.any_away() => State::NotAll,
            _ if s.last_here().is_none() => State::New,
            _ if !stays_out.is_empty() => State::NotAll,
            _ => State::AllBackedUp,
        },
    };
    let drive = s.drive.as_deref();
    let label = drive.map(drive_label).unwrap_or_default();
    let last = s.last_here();
    let backed_up = || match (last, drive) {
        // Whatever the last backup was, nobody knows whether it's in there.
        (_, Some(d)) if facts.was_gone => format!("{} is there again", short_place(d)),
        (Some(l), _) => format!("Backed up {}", when_text(l.when, facts.now)),
        (None, _) => "Not backed up yet".to_owned(),
    };
    let away = |there: There| drive.and_then(|d| there.line(d)).unwrap_or_default();
    let (head, line) = match state {
        State::NoDrive => ("No backup drive yet".to_owned(), "Pick a drive for the copy of your music".to_owned()),
        State::NotThere => (away(There::NoDrive), "Plug it in, or pick another drive".to_owned()),
        // Another drive may have its letter now: then making the folder would start a second backup on the wrong one.
        State::FolderGone => (
            away(There::NoFolder),
            format!("Is {label} the right drive? If so, make the folder again, or pick another"),
        ),
        State::NoFolders if s.folders.is_empty() => (backed_up(), "Add a folder to back up".to_owned()),
        State::NoFolders => (backed_up(), "Every folder is off".to_owned()),
        State::Looking if facts.was_gone => (backed_up(), "Looking for what's on it…".to_owned()),
        State::Looking => (backed_up(), "Looking for what's new…".to_owned()),
        State::CantLook => {
            let line = match facts.plan {
                PlanState::Failed(why) => format!("Couldn't work out what goes: {why}"),
                _ => format!("Couldn't read what's on the backup: {}", facts.look_failed.unwrap_or_default()),
            };
            (backed_up(), line)
        }
        State::Running => match facts.running {
            Some(Progress::Going(live)) => (
                format!("Backing up, {:.0}%", (live.done() * 100.0).floor()),
                format!("{} of {} new files", thousands(live.files_done), thousands(live.files_of)),
            ),
            _ => ("Backing up".to_owned(), Progress::Looking.line()),
        },
        State::NoRoom => {
            let short = size_text(short.unwrap_or_default());
            (format!("Not enough room on {label}"), format!("{short} short · songs go first"))
        }
        State::New => (backed_up(), new_line(&new, s.format, last.is_some())),
        State::NotAll => {
            let what = if stays_out.any_away() {
                "Nothing new in the folders that could be read"
            } else {
                "Everything that goes is on the backup"
            };
            (backed_up(), what.to_owned())
        }
        State::AllBackedUp => (backed_up(), "Everything is on the backup".to_owned()),
    };
    // Nothing's known of what a backup whose folder is gone still holds.
    let out_of_reach = matches!(state, State::NotThere | State::FolderGone);
    let held = facts.news.filter(|n| n.known()).map(|n| n.holds).or(s.held_here());
    let held = held.filter(|_| state != State::FolderGone && !facts.was_gone);
    let on_backup = |held: u64| {
        let when = last.map(|l| when_text(l.when, facts.now)).filter(|_| state == State::NotThere);
        let words = when.map_or_else(|| "on the backup".to_owned(), |w| format!("on the backup, {w}"));
        Figure { number: size_text(held), words }
    };
    let mut left = held.map(on_backup).unwrap_or_default();
    let mut right = match known && new.new_files > 0 && !out_of_reach {
        // What's there in the other format is copied, but isn't new.
        true => {
            let words = if new.other_format > 0 { "to copy" } else { "new" };
            Figure { number: size_text(new.new_bytes), words: words.to_owned() }
        }
        false => Figure::default(),
    };
    let mut bar = Bar::default();
    if let Some(Progress::Going(live)) = facts.running {
        bar.done = live.done();
        left = Figure { number: bytes_of(live.bytes_done, live.bytes_of), words: live.now.clone() };
        right = Figure { number: String::new(), words: live.left.clone() };
    } else if state == State::Running {
        right = Figure::default();
    } else if known && !out_of_reach && state != State::Looking {
        let held = held.unwrap_or(0);
        let all = held.saturating_add(new.new_bytes).max(1) as f64;
        let over = short.unwrap_or(0).min(new.new_bytes);
        bar.done = (held as f64 / all) as f32;
        bar.new = ((new.new_bytes - over) as f64 / all) as f32;
        bar.short = (over as f64 / all) as f32;
    }
    // Whether what isn't plugged in is said by itself, as it is now.
    let says_away = matches!(state, State::NoRoom | State::New | State::NotAll | State::AllBackedUp);
    let trouble = match (state, s.tried_here(), last) {
        // Said by the state itself.
        (State::Running | State::NoDrive, ..) => String::new(),
        _ if facts.was_gone => String::new(),
        (_, Some(tried), _) => {
            let when = when_text(tried.when, facts.now);
            let mut letters = when.chars();
            let when: String = letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect();
            format!("{when}: {}", tried.line)
        }
        (_, None, Some(l)) if !l.ok && !(l.only_away && says_away) => l.line.clone(),
        _ => String::new(),
    };
    // Not for a drive with too little room: a run asks that afresh, as you may have made some. One that isn't plugged in
    // is looked for every few seconds while the page is on show, so the button comes on by itself once it is; a folder
    // that's gone is looked for again when the page is opened or the window comes to the front.
    let why_not = match state {
        State::NoDrive => "Pick a backup drive first".to_owned(),
        State::NoFolders if s.folders.is_empty() => "Add a folder first".to_owned(),
        State::NoFolders => "Turn a folder on first".to_owned(),
        State::Running => "A backup is running".to_owned(),
        State::NotThere => format!("Plug {label} in first"),
        State::FolderGone => "Pick a backup folder first".to_owned(),
        State::Looking | State::CantLook | State::NoRoom | State::New | State::NotAll | State::AllBackedUp => {
            String::new()
        }
    };
    let free = facts.room.filter(|_| state != State::NoDrive && !out_of_reach);
    // With new files too, only when something couldn't be read: what's new in there isn't among them.
    let says_out = state == State::NotAll || says_away && stays_out.any_away();
    let stays_out = if says_out { stays_out.words().join(" · ") } else { String::new() };
    let care = !trouble.is_empty() || !stays_out.is_empty();
    Status {
        state,
        lamp: lamp(state, last.is_some() && !facts.was_gone, care, !s.folders.is_empty()),
        head,
        line,
        stays_out,
        trouble,
        bar,
        left,
        right,
        free: free.map(|r| format!("{} free", size_text(r.free))).unwrap_or_default(),
        can_run: why_not.is_empty(),
        why_not,
    }
}

/// "337 new files since then", or "41 files to back up" when there was no backup yet (`ran`); and what's only copied
/// again as the format was changed: "3,200 files to copy as zips".
fn new_line(new: &Numbers, format: Format, ran: bool) -> String {
    let again = new.other_format.min(new.new_files);
    let really = new.new_files - again;
    let how = match format {
        Format::Folders => "as plain folders",
        Format::Zips => "as zips",
    };
    let what = match (really, ran) {
        // Nothing's new, though no run said so yet.
        (0, _) if again == 0 => return "Nothing new to copy".to_owned(),
        (0, _) => return format!("{} to copy {how}", plural(again, "file")),
        (n, true) => format!("{} since then", plural(n, "new file")),
        (n, false) => format!("{} to back up", plural(n, "file")),
    };
    if again == 0 { what } else { format!("{what} · {} to copy {how}", thousands(again)) }
}

/// The round light for a state. Green only while the last backup went well: one that never ran, one that couldn't take
/// everything, a try that failed since and something that isn't plugged in (`care`) are amber, whatever else there is to
/// say.
fn lamp(state: State, backed_up: bool, care: bool, any_folders: bool) -> Lamp {
    let (sign, tone) = match state {
        State::Running => ("backup", Tone::Working),
        State::NoDrive => ("drive", Tone::Quiet),
        State::NotThere => ("away", Tone::Care),
        State::NoRoom => ("warn", Tone::Wrong),
        State::CantLook | State::NotAll | State::FolderGone => ("warn", Tone::Care),
        State::NoFolders if any_folders => ("backup", Tone::Care),
        State::NoFolders => ("backup", Tone::Quiet),
        State::Looking if backed_up && !care => ("tick", Tone::Quiet),
        State::Looking => ("backup", Tone::Quiet),
        State::New if !backed_up => ("backup", Tone::Care),
        State::New | State::AllBackedUp if care => ("warn", Tone::Care),
        State::New | State::AllBackedUp => ("tick", Tone::Good),
    };
    Lamp { sign, tone }
}

/// What the lines are made from.
struct Rows<'a> {
    facts: &'a Facts<'a>,
    plan: Option<&'a Prepared>,
    count: Option<&'a Count>,
}

impl Rows<'_> {
    /// Where a folder on the list was when the plan was made (an older one may have had others).
    fn at(&self, i: usize) -> Option<usize> {
        let path = case::key(&self.facts.settings.folders[i].path.to_string_lossy());
        let made_for = &self.plan?.made_for.0;
        // Nearly always the same place.
        let is = |f: &mo_backup::folders::Folder| case::key(&f.path.to_string_lossy()) == path;
        made_for.get(i).filter(|f| is(f)).map(|_| i).or_else(|| made_for.iter().position(is))
    }

    fn kept(&self, at: usize) -> u64 {
        self.facts.news.and_then(|n| n.kept.get(at).copied()).unwrap_or(0)
    }

    fn missing(&self, i: usize) -> bool {
        self.plan.is_some_and(|p| p.missing.contains(&self.facts.settings.folders[i].path))
    }

    /// What the backup keeps of the folders that are on but not plugged in, each file once.
    fn kept_away(&self) -> u64 {
        let settings = self.facts.settings;
        let on_list = self.plan.map_or(0, |p| p.above.len());
        let outside = self.plan.into_iter().flat_map(|p| outside_shown(p, settings));
        let outside = outside
            .filter(|(_, f)| !f.away.is_empty() && settings.outside_on(f))
            .map(|(n, _)| self.kept(on_list + n))
            .fold(0, u64::saturating_add);
        let folders = &settings.folders;
        let away: Vec<usize> =
            (0..folders.len()).filter(|&i| folders[i].mode != Mode::Off && self.missing(i)).collect();
        let inside = |i: usize| away.iter().any(|&o| o != i && folders[i].path.starts_with(&folders[o].path));
        away.iter()
            .filter(|&&i| !inside(i))
            .filter_map(|&i| self.at(i))
            .map(|at| self.kept(at))
            .fold(outside, u64::saturating_add)
    }

    /// The marks of a line whose folder is on but not plugged in.
    fn unplugged(row: &mut Row, kept: u64) {
        row.mark = RowMark::Unplugged;
        row.tip = "Not plugged in. What the backup has of it stays".to_owned();
        row.size = if kept > 0 { size_text(kept) } else { String::new() };
    }

    fn folder(&self, i: usize) -> Row {
        let f = &self.facts.settings.folders[i];
        let on = f.mode != Mode::Off;
        let at = self.at(i);
        let mode = match f.mode {
            Mode::Whole => 0,
            Mode::Slimmed => 1,
            Mode::Off => 2,
        };
        let mut row = Row { path: f.path.display().to_string(), on, mode, ..Row::default() };
        let kept = at.map_or(0, |at| self.kept(at));
        if !on {
            row.note = "Off".to_owned();
            row.tip = still_there(kept);
        } else if self.plan.is_some_and(|p| p.in_backup.contains(&f.path)) {
            row.mark = RowMark::InBackup;
            row.tip = IN_BACKUP.to_owned();
        } else if self.missing(i) {
            Rows::unplugged(&mut row, kept);
        } else if let Some(at) = at {
            self.numbers(&mut row, at);
            // Its files count for that one's line too, and its own choice is the one that counts for them.
            let outer = self.plan.and_then(|p| Some(&p.made_for.0.get(usize::from((*p.above.get(at)?)?))?.path));
            if let Some(outer) = outer {
                row.tip = format!("In {}, with its own choice", outer.display());
            }
        }
        row
    }

    fn outside(&self, n: usize, f: &OutsideFolder) -> Row {
        let on = self.facts.settings.outside_on(f);
        let at = self.plan.map_or(0, |p| p.above.len()) + n;
        let samples = plural(f.files, "sample");
        let mut row = Row {
            path: f.path.display().to_string(),
            on,
            mode: if on { 1 } else { 2 },
            note: if on { samples } else { format!("Off · {samples}") },
            can_forget: !f.away.is_empty(),
            ..Row::default()
        };
        if f.on_backup_drive {
            row.mark = RowMark::SameDrive;
            row.tip = "On the same drive as the backup, so a copy there wouldn't protect it".to_owned();
        }
        if on && !f.away.is_empty() {
            Rows::unplugged(&mut row, self.kept(at));
        } else if on {
            self.numbers(&mut row, at);
        } else if row.tip.is_empty() {
            row.tip = still_there(self.kept(at));
        }
        row
    }

    /// The numbers of a line that goes.
    fn numbers(&self, row: &mut Row, at: usize) {
        let Some(n) = self.count.and_then(|c| c.rows.get(at)) else { return };
        row.size = size_text(n.bytes);
        let known = self.facts.news.is_some_and(News::known);
        let live = match self.facts.running {
            // A run that started with other folders than are shown: its lines aren't these.
            Some(Progress::Going(live)) if self.count.is_some_and(|c| c.rows.len() == live.rows.len()) => Some(live),
            _ => None,
        };
        match live {
            Some(live) => self.going(row, live, at),
            None => {
                row.all_there = known && n.files > 0 && n.new_files == 0;
                if known && n.new_files > 0 {
                    row.new = new_words(n);
                    row.state = RowState::Waiting;
                }
            }
        }
    }

    fn going(&self, row: &mut Row, live: &Live, at: usize) {
        let done = live.rows[at];
        row.state = done.state();
        row.all_there = matches!(row.state, RowState::Nothing | RowState::Done);
        row.new = match row.state {
            RowState::Nothing => String::new(),
            RowState::Waiting => {
                new_words(&Numbers { new_files: done.files_of, new_bytes: done.bytes_of, ..Numbers::default() })
            }
            RowState::Copying => bytes_of(done.bytes_done, done.bytes_of),
            RowState::Done => size_text(done.bytes_of),
        };
        row.part = if done.bytes_of > 0 {
            (done.bytes_done as f64 / done.bytes_of as f64) as f32
        } else {
            done.files_done as f32 / done.files_of.max(1) as f32
        };
    }
}

/// "+0.6 GB"; for files whose bytes the backup has already, how many.
fn new_words(n: &Numbers) -> String {
    if n.new_bytes > 0 { format!("+{}", size_text(n.new_bytes)) } else { format!("+{}", plural(n.new_files, "file")) }
}

/// What the backup still has of a folder that's off (BK-11): turning one off takes nothing away.
fn still_there(kept: u64) -> String {
    if kept == 0 { String::new() } else { format!("{} of it is still on the backup from before", size_text(kept)) }
}

fn left_out_words(l: &LeftOutLine, songs: usize) -> LeftOutWords {
    let title = match l.why {
        LeftOut::SongOff => format!("{} you unticked", plural(songs, "song")),
        why => left_out_title(why).to_owned(),
    };
    LeftOutWords {
        why: l.why,
        title,
        note: format!("{} · {}", l.why.note(), left_out_count(l.why, l.files)),
        // A folder that couldn't be opened, or a link: nothing's known of how much it holds.
        size: if l.bytes == 0 { String::new() } else { size_text(l.bytes) },
    }
}

/// One file behind a count (BK-14).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLine {
    pub path: PathBuf,
    pub bytes: u64,
}

/// The files left out for one reason, biggest first, and how many there are in all: the first `most` of them, as there
/// can be 100,000.
pub fn left_out_files(prepared: &Prepared, settings: &Settings, why: LeftOut, most: usize) -> (Vec<FileLine>, usize) {
    let choices = Choices::of(prepared, settings);
    let plan = &prepared.plan;
    let ticked = choices.left_out().filter(|(_, w)| *w == why).map(|(i, _)| &plan.copy[i]);
    biggest(plan.left_out.iter().filter(|s| s.why == why).map(|s| &s.file).chain(ticked), most)
}

/// The files that are new since the last backup, biggest first, and how many there are in all: the first `most`.
pub fn new_files(prepared: &Prepared, settings: &Settings, news: &News, most: usize) -> (Vec<FileLine>, usize) {
    let choices = Choices::of(prepared, settings);
    biggest(choices.going().filter(|&i| news.is_new(i)).map(|i| &prepared.plan.copy[i]), most)
}

fn biggest<'a>(files: impl Iterator<Item = &'a FileEntry>, most: usize) -> (Vec<FileLine>, usize) {
    let mut files: Vec<&FileEntry> = files.collect();
    files.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    let of = files.len();
    (files.into_iter().take(most).map(|f| FileLine { path: f.path.clone(), bytes: f.size }).collect(), of)
}
