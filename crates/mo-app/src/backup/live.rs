//! How far a run is, live (BK-9): bytes and files done of those that are new, the file it's on, each folder's line, and
//! about how long is left. The copying threads tell [`Meter`] every piece they write and read back; it passes on at
//! most ten updates a second.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use mo_backup::copy::{Outcome, Step};

use super::{Choices, Count, News, Prepared, Progress};

/// How far a run is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Live {
    /// Of the files that are new since the last backup.
    pub files_done: usize,
    pub files_of: usize,
    /// Of their bytes: half counts when they're written, half when they're read back and checked.
    pub bytes_done: u64,
    pub bytes_of: u64,
    /// The file being copied, or the song being packed: its name. Empty while nothing is.
    pub now: String,
    /// "about 12 min left"; empty until it can be told.
    pub left: String,
    /// By line: the folders on the list in order, then the folders outside it.
    pub rows: Vec<RowDone>,
}

impl Live {
    /// How far along, 0 to 1.
    pub fn done(&self) -> f32 {
        // The files count a little too, so a thousand tiny ones move it as well.
        let work = |files: usize, bytes: u64| bytes as f64 + files as f64 * PER_FILE;
        let of = work(self.files_of, self.bytes_of);
        if of <= 0.0 { 0.0 } else { (work(self.files_done, self.bytes_done) / of).clamp(0.0, 1.0) as f32 }
    }
}

/// How far one line's folder is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowDone {
    pub files_done: usize,
    pub files_of: usize,
    pub bytes_done: u64,
    pub bytes_of: u64,
}

/// What a line shows while a backup runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowState {
    /// Nothing new in it.
    #[default]
    Nothing,
    Waiting,
    Copying,
    Done,
}

impl RowDone {
    pub fn state(&self) -> RowState {
        match (self.files_done, self.files_of) {
            (_, 0) => RowState::Nothing,
            (done, of) if done >= of => RowState::Done,
            (0, _) if self.bytes_done == 0 => RowState::Waiting,
            _ => RowState::Copying,
        }
    }
}

/// The time a small file takes beyond its bytes, in bytes: a drive opens, checks and names each one.
const PER_FILE: f64 = 128.0 * 1024.0;

/// The most often the page is told: ten times a second.
const TELL_EVERY: Duration = Duration::from_millis(100);

/// What a run tells its progress to, from any of its threads.
pub type Telling<'a> = &'a (dyn Fn(Progress) + Sync);

/// Counts a run's work as it's done.
pub(super) struct Meter<'a> {
    prepared: &'a Prepared,
    news: &'a News,
    tell: Telling<'a>,
    began: Instant,
    inner: Mutex<Inner>,
}

struct Inner {
    live: Live,
    /// The files under way, by place in the plan: how many of their bytes' halves are counted.
    under_way: HashMap<usize, u64>,
    /// Halves counted that don't make whole bytes yet, in all and by line.
    halves: u64,
    row_halves: Vec<u64>,
    told: Option<Instant>,
    left: Left,
}

impl<'a> Meter<'a> {
    pub fn new(prepared: &'a Prepared, news: &'a News, choices: &Choices, tell: Telling<'a>) -> Meter<'a> {
        let Count { total, rows } = news.count(prepared, choices);
        let rows: Vec<RowDone> = rows
            .iter()
            .map(|n| RowDone { files_of: n.new_files, bytes_of: n.new_bytes, ..RowDone::default() })
            .collect();
        let live = Live { files_of: total.new_files, bytes_of: total.new_bytes, rows, ..Live::default() };
        let inner = Inner {
            row_halves: vec![0; live.rows.len()],
            live,
            under_way: HashMap::new(),
            halves: 0,
            told: None,
            left: Left::default(),
        };
        Meter { prepared, news, tell, began: Instant::now(), inner: Mutex::new(inner) }
    }

    /// A step of the copy of the file at place `i` in the plan.
    pub fn step(&self, i: usize, step: Step<'_>) {
        match step {
            Step::Started => self.with(|m, inner| inner.live.now = m.name(i)),
            Step::Wrote(n) | Step::Checked(n) => self.with(|m, inner| m.count(inner, i, n)),
            Step::Done(line) if line.outcome != Outcome::NotReached => self.done(i),
            Step::Done(_) => {}
        }
    }

    /// The song called `title`, whose files are at these places, is packed as far as `done` of `of`.
    pub fn packing(&self, title: &str, files: &[usize], done: u64, of: u64) {
        self.with(|m, inner| {
            if inner.live.now != title {
                title.clone_into(&mut inner.live.now);
            }
            for &i in files {
                let halves = m.halves_of(i);
                // As far as the song is; what's counted never goes back.
                let to = (u128::from(halves) * u128::from(done.min(of)) / u128::from(of.max(1))) as u64;
                let had = inner.under_way.get(&i).copied().unwrap_or(0);
                m.count(inner, i, to.saturating_sub(had));
            }
        });
    }

    /// The file at this place is finished with, however it went.
    pub fn done(&self, i: usize) {
        self.with(|m, inner| {
            let had = inner.under_way.get(&i).copied().unwrap_or(0);
            m.count(inner, i, m.halves_of(i).saturating_sub(had));
            inner.under_way.remove(&i);
            if m.news.is_new(i) {
                inner.live.files_done = (inner.live.files_done + 1).min(inner.live.files_of);
                for r in m.prepared.rows_of(i) {
                    if let Some(row) = inner.live.rows.get_mut(r) {
                        row.files_done = (row.files_done + 1).min(row.files_of);
                    }
                }
            }
        });
    }

    /// Says how far it is now, whenever that was last said.
    pub fn say(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.pass_on(&mut inner, Instant::now());
    }

    fn halves_of(&self, i: usize) -> u64 {
        self.news.new_bytes(i, self.prepared.plan.copy[i].size).saturating_mul(2)
    }

    fn name(&self, i: usize) -> String {
        self.prepared.plan.copy[i].path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Counts halves of a file's bytes, up to all of them.
    fn count(&self, inner: &mut Inner, i: usize, halves: u64) {
        let had = inner.under_way.entry(i).or_default();
        let more = halves.min(self.halves_of(i).saturating_sub(*had));
        *had += more;
        inner.halves += more;
        inner.live.bytes_done = (inner.halves / 2).min(inner.live.bytes_of);
        for r in self.prepared.rows_of(i) {
            if let (Some(row), Some(halves)) = (inner.live.rows.get_mut(r), inner.row_halves.get_mut(r)) {
                *halves += more;
                row.bytes_done = (*halves / 2).min(row.bytes_of);
            }
        }
    }

    fn with(&self, change: impl FnOnce(&Self, &mut Inner)) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        change(self, &mut inner);
        let now = Instant::now();
        if inner.told.is_none_or(|t| now.duration_since(t) >= TELL_EVERY) {
            self.pass_on(&mut inner, now);
        }
    }

    /// Told while it's locked, so an older word never comes after a newer one.
    fn pass_on(&self, inner: &mut Inner, now: Instant) {
        inner.told = Some(now);
        let work = |files: usize, bytes: u64| bytes as f64 + files as f64 * PER_FILE;
        let live = &inner.live;
        let (done, of) = (work(live.files_done, live.bytes_done), work(live.files_of, live.bytes_of));
        inner.live.left = inner.left.words(now.duration_since(self.began), done, of);
        (self.tell)(Progress::Going(inner.live.clone()));
    }
}

/// Before this long, a run's speed says nothing yet.
const FIRST: f64 = 4.0;

/// How long a change of speed takes to show, in seconds: a USB drive slows down and speeds up all the time.
const SMOOTH: f64 = 25.0;

/// Works out how long is left without jumping about: the speed is smoothed, and the words only go up when it's clearly
/// longer than was said.
#[derive(Clone, Debug, Default)]
pub(super) struct Left {
    /// When it was last asked, and the work done then.
    last: Option<(f64, f64)>,
    /// Work a second, smoothed, and how much of it is known yet (0 to 1): divided by that, it's the plain average at
    /// first, not whatever the first second happened to be.
    speed: f64,
    known: f64,
    /// The minutes last said.
    said: Option<u64>,
}

impl Left {
    /// How long is left, in words, `at` this long after the start with `done` of `of` work done.
    pub fn words(&mut self, at: Duration, done: f64, of: f64) -> String {
        let at = at.as_secs_f64();
        let (then, before) = *self.last.get_or_insert((0.0, 0.0));
        let passed = at - then;
        // A second at a time: less is mostly chance.
        if passed >= 1.0 {
            let now = (done - before).max(0.0) / passed;
            let weight = 1.0 - (-passed / SMOOTH).exp();
            self.speed += (now - self.speed) * weight;
            self.known += (1.0 - self.known) * weight;
            self.last = Some((at, done));
        }
        if at < FIRST || self.speed <= 0.0 || self.known <= 0.0 {
            return String::new();
        }
        let speed = self.speed / self.known;
        let minutes = ((of - done).max(0.0) / speed / 60.0).min(1e6);
        let whole = (minutes.round() as u64).max(1);
        // Down as it comes, up only when it's a fifth longer than said (and a whole minute).
        let say = match self.said {
            Some(said) if whole > said && minutes < said as f64 * 1.2 + 0.7 => said,
            _ => whole,
        };
        self.said = Some(say);
        match say {
            0..=59 => format!("about {say} min left"),
            _ => format!("about {} h left", (say as f64 / 60.0).round()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: f64) -> Duration {
        Duration::from_secs_f64(secs)
    }

    #[test]
    fn the_time_left_goes_down_and_doesnt_jump() {
        let mut left = Left::default();
        assert_eq!(left.words(at(0.5), 1.0, 600.0), "", "too soon to say");
        let mut said: Vec<String> = Vec::new();
        // One a second, but each second twice as fast or twice as slow as it should be.
        let mut done = 0.0;
        for s in 1..=590 {
            done += if s % 2 == 0 { 1.6 } else { 0.4 };
            let words = left.words(at(f64::from(s)), done, 600.0);
            if !words.is_empty() && said.last() != Some(&words) {
                said.push(words);
            }
        }
        let minutes: Vec<u64> = said.iter().map(|w| w.split(' ').nth(1).unwrap().parse().unwrap()).collect();
        assert!(minutes.len() <= 16, "{minutes:?}");
        assert_eq!(minutes.last(), Some(&1));
        // After it has settled it only goes down.
        assert!(minutes.iter().skip(3).is_sorted_by(|a, b| a > b), "{minutes:?}");
    }

    #[test]
    fn a_drive_that_slows_down_for_good_is_told() {
        let mut left = Left::default();
        for s in 1..=60 {
            left.words(at(f64::from(s)), f64::from(s) * 10.0, 6000.0);
        }
        assert_eq!(left.words(at(61.0), 610.0, 6000.0), "about 9 min left");
        for s in 62..=300 {
            left.words(at(f64::from(s)), 610.0 + f64::from(s - 61), 6000.0);
        }
        assert_eq!(left.words(at(301.0), 850.0, 6000.0), "about 1 h left");
        // Stuck for good: it doesn't end up dividing by nothing.
        for s in 302..=9000 {
            left.words(at(f64::from(s)), 850.0, 6000.0);
        }
        assert!(left.words(at(9001.0), 850.0, 6000.0).ends_with("left"));
    }

    #[test]
    fn a_line_says_where_it_is() {
        let row = |files_done, files_of, bytes_done| RowDone { files_done, files_of, bytes_done, bytes_of: 100 };
        assert_eq!(row(0, 0, 0).state(), RowState::Nothing);
        assert_eq!(row(0, 2, 0).state(), RowState::Waiting);
        assert_eq!(row(0, 2, 10).state(), RowState::Copying);
        assert_eq!(row(1, 2, 50).state(), RowState::Copying);
        assert_eq!(row(2, 2, 100).state(), RowState::Done);
    }
}
