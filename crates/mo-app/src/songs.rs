//! The Songs page's list: one row per song (its saves grouped as the C# app groups them), newest save first, under
//! "This week", "This month", "Earlier in 2026" and one heading per year, with search and filter chips. Agreed with
//! Solomon on 2026-10-31 (no Elektron box chip).
//!
//! Reading the library and grouping happen once per load, off the window's thread; searching and filtering then only
//! walk the rows already made, so typing in the search box stays quick over 16,000 songs (rule 12).

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{Datelike, Days, NaiveDateTime};
use mo_formats::case;
use mo_formats::dates::RealDates;
use mo_library::songs::{self, SaveRun, Song};
use mo_library::{STATUSES, Save, SongChoices, Todo};

use crate::filters::{self as chips, Filter};

/// The status the Hide archived chip hides.
pub const ARCHIVED: &str = STATUSES[6];

/// The filters' names, as the page calls them when a choice is picked.
pub const DAW: &str = "daw";
pub const STATUS: &str = "status";
pub const TAG: &str = "tag";

/// One song in the list, with the fields that belong to the song (rule 14).
#[derive(Clone, Debug)]
pub struct SongRow {
    pub song: Song,
    /// When it was last saved: its newest save's date. The list is in this order and its headings and dates use it.
    /// It isn't always `song.latest`'s date: the save with the highest number is the song's latest even when an
    /// older-numbered one was saved after it. Only a real date counts ([`RealDates`]: a save dated still to come, or
    /// with no date, is no clue to when it was saved): none when no save has one, and the song comes after every song
    /// that has, under "Date unknown", in no year.
    pub saved: Option<NaiveDateTime>,
    /// When the song was first made: its oldest save, or the date its file keeps, whichever is earlier; real dates
    /// only, as `saved`.
    pub made: Option<NaiveDateTime>,
    /// Its working periods, oldest first: its saves with a real date only, so a song with none has none.
    pub runs: Vec<SaveRun>,
    // Your fields are the song's, but the C# app stores them on the save you set them on, and a newer save starts
    // blank: each one the newest save hasn't got comes from the newest older save that has it.
    pub status: String,
    pub rating: i32,
    pub favourite: bool,
    pub musical_key: String,
    pub notes: String,
    pub tags: Vec<String>,
    /// What's still to do on it, and what's done, in your order: its newest save's, or while that has none, the
    /// newest older save's that has some (a new save takes them over, as it does the rest: mo-app's live.rs).
    pub todos: Vec<Todo>,
    /// How long FL Studio has had it open, in minutes, by FL's own count: the most any of its saves holds (each save
    /// carries the count on). None for a song not made in FL, or until it's been worked out
    /// (`mo_app::live::Live::learn_minutes`).
    pub minutes: Option<u32>,
    /// The sound files exported of it, newest first ([`crate::bounces`]): none until they've been looked for.
    pub bounces: Vec<crate::bounces::Bounce>,
    /// How far along its newest save looks ([`mo_library::stage::guess`]), once that save's shape is read
    /// ([`Songs::set_shapes`]); and that save, as `(id, time)`, for "not for this save".
    pub guess: Option<mo_library::stage::Guess>,
    pub guessed_from: Option<(i64, i64)>,
    /// Its arrangement as a tiny picture, from the same read.
    pub sketch: Option<mo_formats::sketch::Sketch>,
    /// Everything the search box looks in, upper case, one field after another.
    find: String,
}

impl SongRow {
    /// The song's row, its dates as `real` says ([`RealDates`]: one for the whole list).
    pub fn new(song: Song, gap_months: u32, real: &RealDates) -> SongRow {
        let saved = song.saves().map(|s| s.modified).filter(|m| real.local(*m)).max();
        let made = songs::first_made(song.saves(), real);
        let runs = songs::runs(song.saves(), gap_months, real);
        let yours = saves_for_fields(&song, real);
        let latest = &song.latest;
        let pick = |of: fn(&mo_library::Save) -> &str| -> String {
            yours.iter().map(|s| of(s)).find(|v| !v.trim().is_empty()).unwrap_or_default().to_owned()
        };
        let status =
            yours.iter().find(|s| s.status != STATUSES[0]).map_or_else(|| latest.status.clone(), |s| s.status.clone());
        let rating = yours.iter().find(|s| s.rating > 0).map_or(0, |s| s.rating);
        let mut row = SongRow {
            saved,
            made,
            runs,
            status,
            rating,
            favourite: yours.iter().any(|s| s.favourite),
            musical_key: pick(|s| &s.musical_key),
            notes: pick(|s| &s.notes),
            tags: tags_of(&yours),
            todos: todos_of(&yours),
            minutes: song.saves().filter_map(|s| s.minutes_spent).max(),
            bounces: Vec::new(),
            guess: None,
            guessed_from: None,
            sketch: None,
            find: String::new(),
            song,
        };
        row.find = row.search_text();
        row
    }

    fn search_text(&self) -> String {
        let l = &self.song.latest;
        let mut fields = vec![self.song.name.as_str(), &l.name, &l.folder, &self.notes, &l.daw];
        fields.extend(self.tags.iter().map(String::as_str));
        fields.extend(l.plugin_names.iter().map(String::as_str));
        fields.extend(self.todos.iter().map(|t| t.text.as_str()));
        case::key(&fields.join("\u{1f}"))
    }

    /// The time FL Studio has had it open, short, for its line: "41h", "40m"; "" when it isn't known.
    pub fn time_text(&self) -> String {
        match self.minutes {
            None | Some(0) => String::new(),
            Some(m) if m < 60 => format!("{m}m"),
            Some(m) => format!("{}h", (m + 30) / 60),
        }
    }

    /// The same said in full, for its card and the tooltip: "FL Studio has had it open 41 h 12 min".
    pub fn time_words(&self) -> String {
        match self.minutes {
            None | Some(0) => String::new(),
            Some(m) if m < 60 => format!("FL Studio has had it open {m} min"),
            Some(m) => format!("FL Studio has had it open {} h {} min", m / 60, m % 60),
        }
    }

    /// Whether it's one to dust off: real time put into it (an hour or more, by FL's count), not finished, released
    /// or archived, and not saved for six months (Solomon's 1.1 plan, 24 Nov 2026).
    pub fn dusty(&self, now: NaiveDateTime) -> bool {
        let done = [STATUSES[4], STATUSES[5], STATUSES[6]].iter().any(|s| s.eq_ignore_ascii_case(&self.status));
        self.minutes.is_some_and(|m| m >= DUSTY_MINUTES)
            && !done
            && self.saved.is_some_and(|saved| now - saved >= chrono::Duration::days(DUSTY_DAYS))
    }

    /// How many of its to-dos aren't done yet.
    pub fn todos_left(&self) -> usize {
        self.todos.iter().filter(|t| !t.done).count()
    }

    /// The key: the one typed in, or else the one its notes point to.
    pub fn key(&self) -> &str {
        let typed = self.musical_key.trim();
        if typed.is_empty() { &self.song.latest.detected_key } else { typed }
    }

    /// The newest run, when it's a rework: quite different from how the song first ended up.
    pub fn rework(&self) -> Option<&SaveRun> {
        self.runs.last().filter(|r| r.reworked)
    }

    /// When it was last saved: "3 Aug" this year, "3 Aug 2019" before; nothing when that isn't known.
    pub fn short_date(&self, now: NaiveDateTime) -> String {
        let Some(saved) = self.saved else { return String::new() };
        if saved.year() == now.year() {
            saved.format("%-d %b").to_string()
        } else {
            saved.format("%-d %b %Y").to_string()
        }
    }

    /// The date on its line of a list in the order `by`. By date the headings say the year ("3 Aug"); in any other order an
    /// earlier year's gives its month and year ("Aug 2019"), as the column is narrow and the tooltip has the whole of it.
    pub fn line_date(&self, by: Order, now: NaiveDateTime) -> String {
        let Some(saved) = self.saved else { return String::new() };
        let day = by == Order::Saved || saved.year() == now.year();
        saved.format(if day { "%-d %b" } else { "%b %Y" }).to_string()
    }

    /// The date's tooltip: when it was last saved, and when it was first made if that's another day.
    pub fn date_tip(&self) -> String {
        let day = |d: NaiveDateTime| d.format("%-d %b %Y").to_string();
        match (self.saved, self.made) {
            (Some(saved), Some(made)) if made.date() != saved.date() => {
                format!("Last saved {}. First made {}.", day(saved), day(made))
            }
            (Some(saved), _) => format!("Made {}", day(saved)),
            (None, Some(made)) => format!("First made {}. When it was last saved is unknown.", day(made)),
            (None, None) => "Date unknown: its saves are dated still to come, or not at all".to_owned(),
        }
    }

    /// When its newest save was written, by the backup's rule for a song's newest save (`mo_backup::plan::newest_save`:
    /// the newest real date, or the newest of all when none is real), over the saves the backup goes by: all of them,
    /// moved ones too (when only copies of the song are in the backup's folders, the backup goes by the copies). For the
    /// song's "Backed up" line, which compares it with the newest save the backup took.
    pub fn newest_time(&self) -> NaiveDateTime {
        self.saved.unwrap_or_else(|| self.song.saves().map(|s| s.modified).max().unwrap_or(self.song.latest.modified))
    }

    /// The list line's second row: "FL Studio · 140 BPM", leaving out what isn't known (Bitwig by its short name). Its key
    /// follows where there's room; how many saves it has and when it was reworked are in the date's tooltip
    /// ([`SongRow::line_tip`]).
    pub fn about_line(&self) -> String {
        let l = &self.song.latest;
        let daw = if l.daw == "Bitwig Studio" { "Bitwig" } else { &l.daw };
        match l.tempo {
            Some(t) => format!("{daw} · {} BPM", tempo_text(t)),
            None => daw.to_owned(),
        }
    }

    /// The date's tooltip on the song's line: [`SongRow::date_tip`], then how many saves it has and when it was reworked.
    pub fn line_tip(&self) -> String {
        let mut tip = self.date_tip();
        if self.song.save_count() > 1 {
            tip.push_str(&format!("\n{} saves", self.song.save_count()));
            if let Some(r) = self.rework() {
                tip.push_str(&format!(", reworked {}", r.end.year()));
            }
        }
        tip
    }

    /// All of it on one line, for Ctrl+K: "FL Studio · 140 BPM · G minor · 77 saves · reworked 2024".
    pub fn details_line(&self) -> String {
        let l = &self.song.latest;
        let mut parts = vec![l.daw.clone()];
        if let Some(t) = l.tempo {
            parts.push(format!("{} BPM", tempo_text(t)));
        }
        if !self.key().is_empty() {
            parts.push(self.key().to_owned());
        }
        if self.song.save_count() > 1 {
            parts.push(format!("{} saves", self.song.save_count()));
        }
        if let Some(r) = self.rework() {
            parts.push(format!("reworked {}", r.end.year()));
        }
        parts.join(" · ")
    }

    /// What's missing, in words: "2 plugins, 1 sample missing, file moved", or "" when nothing is. The tooltip of the
    /// amber sign on the song's line (Solomon, 15 Nov 2026: "should be able to see if a song has something missing without
    /// seeing its card").
    pub fn missing_words(&self) -> String {
        let counts = self.missing_counts();
        let mut parts = Vec::new();
        if !counts.is_empty() {
            parts.push(format!("{} missing", counts.join(", ")));
        }
        if self.song.latest.file_missing {
            parts.push("file moved".to_owned());
        }
        parts.join(", ")
    }

    /// "2 plugins", "1 sample": the plugins and samples its newest save can't find.
    fn missing_counts(&self) -> Vec<String> {
        let l = &self.song.latest;
        let mut counts = Vec::new();
        if l.missing_plugins > 0 {
            counts.push(plural(l.missing_plugins as usize, "plugin"));
        }
        if l.missing_samples > 0 {
            counts.push(plural(l.missing_samples as usize, "sample"));
        }
        counts
    }

    pub fn has_missing(&self) -> bool {
        let l = &self.song.latest;
        l.missing_plugins + l.missing_samples > 0 || l.file_missing
    }

    /// Whether the search finds this song. Several words must each match something, in any order, so "serum dark"
    /// finds a song using Serum with "dark" in its name or notes; a year such as 2019 also finds songs saved or made
    /// that year; a key ("G minor") must match whole.
    pub fn matches(&self, search: &Search) -> bool {
        let Some(whole) = &search.whole else { return true };
        self.matches_word(whole) || (search.words.len() > 1 && search.words.iter().all(|w| self.matches_word(w)))
    }

    fn matches_word(&self, word: &Word) -> bool {
        self.find.contains(&word.key)
            || case::eq_ignore_case(self.key(), &word.text)
            || word.year.is_some_and(|y| [self.saved, self.made].into_iter().flatten().any(|d| d.year() == y))
    }
}

/// The time a song needs, by FL's count, to be one to dust off ([`SongRow::dusty`]).
pub const DUSTY_MINUTES: u32 = 60;
/// How long since it was last saved, in days.
pub const DUSTY_DAYS: i64 = 183;
/// How many songs the Dust off card shows a week.
pub const DUST_OFF_CARD: usize = 3;
/// How long "Not now" puts a song off the card, in days (about three months).
pub const NOT_NOW_DAYS: i64 = 91;

/// The saves a song's fields (its status, stars, tags…) come from, the first that has one giving it: the save it opens,
/// then the older ones, newest first, a save with no real date after the rest, as the fields a new save takes over
/// (live.rs). The saves of a song you joined to it come after all its own, so what you gave this song stays, and theirs
/// shows only where it has nothing.
fn saves_for_fields<'a>(song: &'a Song, real: &RealDates) -> Vec<&'a Save> {
    let mut saves: Vec<&Save> = song.saves().collect();
    if let Some(older) = saves.get_mut(1..) {
        older.sort_by_key(|s| std::cmp::Reverse((real.local(s.modified), s.modified)));
    }
    if !song.joined.is_empty() {
        saves.sort_by_key(|s| song.joined.contains(&s.id));
    }
    saves
}

/// The tags a song shows: its newest save's, or while that has none, the newest older save's that has some. The row
/// shows them ([`SongRow::new`]), and a tag put on goes to every save with them ([`crate::live::Live::give`], review
/// SG-1), or the newest save would hold the new tag alone and hide the rest.
pub(crate) fn shown_tags(song: &Song, real: &RealDates) -> Vec<String> {
    tags_of(&saves_for_fields(song, real))
}

/// The to-dos a song shows: its newest save's, or while that has none, the newest older save's that has some. A to-do
/// added, ticked or taken off goes with them to every save ([`crate::live::Live::give`]), so a save that hasn't got the
/// list yet can't keep an older one.
pub(crate) fn shown_todos(song: &Song, real: &RealDates) -> Vec<Todo> {
    todos_of(&saves_for_fields(song, real))
}

/// [`shown_todos`], with the saves already in order ([`saves_for_fields`]).
fn todos_of(saves: &[&Save]) -> Vec<Todo> {
    saves.iter().find(|s| !s.todos.is_empty()).map_or_else(Vec::new, |s| s.todos.clone())
}

/// [`shown_tags`], with the saves already in order ([`saves_for_fields`]).
fn tags_of(saves: &[&Save]) -> Vec<String> {
    saves.iter().find(|s| !s.tags.is_empty()).map_or_else(Vec::new, |s| s.tags.clone())
}

/// The search box's text, made ready once for every row it is tried on.
#[derive(Clone, Debug, Default)]
pub struct Search {
    /// All of it, when there is any.
    whole: Option<Word>,
    /// Each word on its own.
    words: Vec<Word>,
}

#[derive(Clone, Debug)]
struct Word {
    text: String,
    /// Upper case, as the rows' search text is.
    key: String,
    /// The year it names, when it's four digits.
    year: Option<i32>,
}

impl Word {
    fn new(text: &str) -> Word {
        let year = if text.len() == 4 { text.parse().ok() } else { None };
        Word { text: text.to_owned(), key: case::key(text), year }
    }
}

impl Search {
    pub fn new(text: &str) -> Search {
        let text = text.trim();
        if text.is_empty() {
            return Search::default();
        }
        Search {
            whole: Some(Word::new(text)),
            words: text.split(' ').filter(|w| !w.is_empty()).map(Word::new).collect(),
        }
    }
}

/// "140", "92.5", "128.25": a tempo with at most two decimals and none it doesn't need.
pub fn tempo_text(t: f64) -> String {
    let s = format!("{t:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// "1 song", "16,000 songs".
pub fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{} {what}s", thousands(n)) }
}

pub use mo_library::songs::thousands;

/// The list's time headings: "This week", "This month", "Earlier in 2026", then one per year, and last "Date unknown".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    ThisWeek,
    ThisMonth,
    EarlierIn(i32),
    Year(i32),
    /// No save of the song has a real date ([`SongRow::saved`]).
    Unknown,
}

impl When {
    /// The heading a song last saved on `saved` goes under.
    pub fn of(saved: Option<NaiveDateTime>, now: NaiveDateTime) -> When {
        let Some(saved) = saved else { return When::Unknown };
        let week_ago = now.date().checked_sub_days(Days::new(7)).unwrap_or(now.date());
        if saved.date() > week_ago {
            When::ThisWeek
        } else if saved.year() == now.year() && saved.month() == now.month() {
            When::ThisMonth
        } else if saved.year() == now.year() {
            When::EarlierIn(now.year())
        } else {
            When::Year(saved.year())
        }
    }
}

impl std::fmt::Display for When {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            When::ThisWeek => f.write_str("This week"),
            When::ThisMonth => f.write_str("This month"),
            When::EarlierIn(y) => write!(f, "Earlier in {y}"),
            When::Year(y) => write!(f, "{y}"),
            When::Unknown => f.write_str("Date unknown"),
        }
    }
}

/// Everything the page reads from the library in one go, on a background thread.
#[derive(Clone, Debug, Default)]
pub struct Songs {
    /// Last saved first.
    pub rows: Vec<SongRow>,
    /// How many saves the rows hold, leaving out the same file found again elsewhere.
    pub saves: usize,
    /// How many saves are the same file found again elsewhere (a copied project folder): hidden, never deleted.
    pub copies: usize,
    /// The tags in use, for the Tag chips.
    pub tags: Vec<String>,
    /// The DAWs the songs were last saved in, A to Z, for the DAW chips: worked out once with the list, not each time
    /// the filters change.
    pub daws: Vec<String>,
    /// Songs that may be saves of one, for the Health strip, newest first.
    pub doubts: Vec<Doubt>,
    /// What you've said of which saves are one song, as the rows are grouped by it.
    pub choices: SongChoices,
    /// The songs put off the Dust off card ("Not now"), by key, with when they may come back (Unix seconds).
    pub later: HashMap<String, i64>,
    /// The saves whose stage guess you put away ("not for this save"), as `(id, time)` ([`mo_library::stage::not_now`]).
    pub not_now: HashSet<(i64, i64)>,
    /// Which dates are real, as of when the list was made ([`RealDates`]): the save each song opens, the list's order,
    /// its dates and years, and each song's card go by these, so they agree for as long as the list lasts.
    pub real: RealDates,
    /// The live tests' projects ("MO Live Test…", rule 10: [`Song::made_for_live_tests`]), left out of `rows` as every
    /// song made for trying the app out is. Only the MIDI page's Fits my song offers them, so the beta checklist's
    /// live steps can fit a part to that project and play it there (the 26 Nov review's SZ-1).
    pub live_tests: Vec<Song>,
}

/// Two songs that may be saves of one: the app asks rather than guessing (the C# app's question).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Doubt {
    /// The song asked about, by its place in [`Songs::rows`].
    pub a: usize,
    pub other: Other,
    pub why: String,
}

/// What a [`Doubt`] asks `a` about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Other {
    /// Another song, by its place in [`Songs::rows`].
    Song(usize),
    /// One save inside `a` that a mark put there ("final", "v2", a date): its name, and where it is.
    Save { name: String, path: String },
}

/// The settings that turn the questions off, or on across folders: the C# app's.
pub const ASK_DOUBTS: &str = "ask_song_doubts";
pub const DOUBTS_ACROSS_FOLDERS: &str = "song_doubts_across_folders";
/// The months between two saves that start a new run (the C# app's Settings choice: 1, 2, 3, 6 or 12).
pub const RUN_GAP: &str = "version_gap_months";

/// The run gap the library's settings give, as the C# app reads it: a whole number above 0, else `fallback`.
pub fn run_gap(setting: Option<&str>, fallback: u32) -> u32 {
    setting.and_then(|v| v.trim().parse::<u32>().ok()).filter(|&g| g > 0).unwrap_or(fallback)
}

/// At most this many questions. The C# app stopped at 200, which in a big library left songs with no question; the
/// questions are only places and a line each, so far more fit without a cost.
const MOST_DOUBTS: usize = 5000;

impl Songs {
    /// Groups the saves into songs and puts them in order, last saved first, leaving out the songs made for trying the
    /// app out (Solomon's F12 note, 25 Nov 2026: [`mo_library::Song::made_for_tests`]); of those, the live tests'
    /// projects are kept aside for Fits my song ([`Songs::live_tests`]). `asking` is whether to look for songs that
    /// may be saves of one (`Some`), and then whether also across folders.
    pub fn from_saves(
        saves: &[Save],
        choices: &SongChoices,
        tags: Vec<String>,
        gap_months: u32,
        asking: Option<bool>,
    ) -> Songs {
        // One set of real dates for the whole list ([`Songs::real`]).
        let real = RealDates::now();
        let (tests, groups): (Vec<Song>, Vec<Song>) =
            songs::group_songs(saves, choices, &real).into_iter().partition(Song::made_for_tests);
        let live_tests = tests.into_iter().filter(Song::made_for_live_tests).collect();
        let found = asking.map(|across| songs::doubt_pairs(&groups, choices, across, MOST_DOUBTS)).unwrap_or_default();
        let mut rows: Vec<(usize, SongRow)> =
            groups.into_iter().map(|g| SongRow::new(g, gap_months, &real)).enumerate().collect();
        // Stable, so songs saved at the same moment keep the order they were grouped in. A song with no real date
        // (none) comes after the rest.
        rows.sort_by_key(|(_, r)| std::cmp::Reverse(r.saved));
        // Where each group ended up in the list.
        let mut at = vec![0; rows.len()];
        for (place, (group, _)) in rows.iter().enumerate() {
            if let Some(a) = at.get_mut(*group) {
                *a = place;
            }
        }
        let rows: Vec<SongRow> = rows.into_iter().map(|(_, r)| r).collect();
        let doubts = found
            .into_iter()
            .filter_map(|(pair, why)| match pair {
                songs::Pair::Songs(a, b) => {
                    let (a, b) = (*at.get(a)?, *at.get(b)?);
                    // One whose files are gone can't be looked at to say.
                    let there = |row: usize| rows.get(row).is_some_and(|r| r.song.saves().any(|s| !s.file_missing));
                    (there(a) && there(b)).then_some(Doubt { a, other: Other::Song(b), why })
                }
                songs::Pair::Save(a, save) => {
                    let row = rows.get(*at.get(a)?)?;
                    let save = row.song.saves().nth(save).filter(|s| !s.file_missing)?;
                    let other = Other::Save { name: save.name.clone(), path: save.path.clone() };
                    Some(Doubt { a: *at.get(a)?, other, why })
                }
            })
            .collect();
        let saves = rows.iter().map(|r| r.song.save_count()).sum();
        let copies = rows.iter().map(|r| r.song.copies.len()).sum();
        let daws: BTreeSet<&str> = rows.iter().map(|r| r.song.latest.daw.as_str()).collect();
        let daws = daws.into_iter().map(str::to_owned).collect();
        Songs {
            rows,
            saves,
            copies,
            tags,
            daws,
            doubts,
            choices: choices.clone(),
            later: HashMap::new(),
            not_now: HashSet::new(),
            real,
            live_tests,
        }
    }

    /// The questions about the song at `row`.
    pub fn doubts_of(&self, row: usize) -> impl Iterator<Item = &Doubt> {
        self.doubts.iter().filter(move |d| d.a == row || d.other == Other::Song(row))
    }

    /// How many songs were last saved in each year, newest first, for the year strip (every song, whatever the
    /// filters, so the strip doesn't shrink to the years picked). A song with no real date is in no year.
    pub fn year_counts(&self) -> Vec<(i32, usize)> {
        let mut counts: std::collections::BTreeMap<i32, usize> = std::collections::BTreeMap::new();
        for saved in self.rows.iter().filter_map(|r| r.saved) {
            *counts.entry(saved.year()).or_default() += 1;
        }
        crate::year_strip::strip(counts)
    }

    /// The rows the filters let through, under their headings, with where each year starts; and how many songs each
    /// DAW, status and tag would show with the other filters as they are, counted in the same pass (a song counts
    /// beside every chip when all three let it through, and beside the one that doesn't when only one doesn't).
    pub fn view(&self, filters: &Filters, now: NaiveDateTime) -> View {
        let mut view = View::default();
        let mut heading = None;
        let mut shown = 0;
        let search = Search::new(&filters.search);
        let mut daws: HashMap<&str, usize> = HashMap::new();
        let mut tags: HashMap<&str, usize> = HashMap::new();
        for (i, row) in self.rows.iter().enumerate() {
            // The chips first, as they're quick: a song two of them leave out is neither shown nor counted, so the
            // search (the slow part) isn't run for it.
            let ok = filters.chips_pass(row);
            let fails = ok.iter().filter(|&&o| !o).count();
            if fails > 1 || !filters.passes_others(row, &search) {
                continue;
            }
            let counts_on = |chip: usize| fails == 0 || !ok[chip];
            if counts_on(0) {
                *daws.entry(row.song.latest.daw.as_str()).or_default() += 1;
            }
            // Matched as the filter matches it, without minding capitals.
            if counts_on(1)
                && let Some(at) = STATUSES.iter().position(|s| s.eq_ignore_ascii_case(&row.status))
            {
                view.counts.statuses[at] += 1;
            }
            if counts_on(2) {
                for (k, t) in row.tags.iter().enumerate() {
                    // A tag the song has twice (in other capitals) counts it once: picking it shows the song once.
                    if !row.tags[..k].iter().any(|other| other.eq_ignore_ascii_case(t)) {
                        *tags.entry(t.as_str()).or_default() += 1;
                    }
                }
            }
            if fails > 0 {
                continue;
            }
            let h = When::of(row.saved, now);
            if heading != Some(h) {
                view.entries.push(Entry::Heading(h));
                heading = Some(h);
            }
            view.entries.push(Entry::Song(i));
            shown += 1;
        }
        for (daw, n) in daws {
            *view.counts.daws.entry(daw.to_ascii_lowercase()).or_default() += n;
        }
        for (tag, n) in tags {
            *view.counts.tags.entry(tag.to_ascii_lowercase()).or_default() += n;
        }
        let all = self.rows.len();
        let mut count =
            if shown == all { plural(all, "song") } else { format!("{} of {}", thousands(shown), plural(all, "song")) };
        // The C# app counts a copied folder's files again: saying how many are hidden keeps the two counts adding up.
        match (self.saves > all, self.copies) {
            (true, 0) => count.push_str(&format!(" ({} saves)", thousands(self.saves))),
            (true, c) => {
                count.push_str(&format!(" ({} saves, {} hidden as copies)", thousands(self.saves), thousands(c)))
            }
            (false, 0) => {}
            (false, c) => count.push_str(&format!(" ({} hidden as copies)", thousands(c))),
        }
        view.count = count;
        view.shown = shown;
        view
    }
}

/// One line of the list: a heading, or a song (its place in [`Songs::rows`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Heading(When),
    Song(usize),
}

/// What the list shows.
#[derive(Clone, Debug, Default)]
pub struct View {
    pub entries: Vec<Entry>,
    /// How many songs are shown.
    pub shown: usize,
    /// "1,234 of 16,000 songs (52,000 saves)".
    pub count: String,
    /// The numbers beside the filters' choices.
    pub counts: SongCounts,
}

/// The column the list goes by, picked by a click on the column's heading (the UX review of 10 Nov, B5): when each
/// song was last saved (newest first, under the time headings), its name, or its status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Saved,
    Name,
    Status,
    /// The most stars first.
    Stars,
    /// The most time in FL Studio first ("Most time").
    Time,
    /// The songs to dust off first, most time first; then the rest, newest first.
    DustOff,
}

impl Order {
    pub const ALL: [Order; 6] = [Order::Saved, Order::Name, Order::Status, Order::Stars, Order::Time, Order::DustOff];

    /// The column's heading.
    pub fn column(self) -> &'static str {
        match self {
            Order::Saved => "Last saved",
            Order::Name => "Song",
            Order::Status => "Status",
            Order::Stars => "Stars",
            Order::Time => "Time",
            Order::DustOff => "Dust off",
        }
    }

    pub fn from_column(column: &str) -> Option<Order> {
        Order::ALL.into_iter().find(|o| o.column() == column)
    }
}

/// A sketch just read from a save's file, as the file was then ([`Songs::set_sketches`]).
#[derive(Clone, Debug)]
pub struct SketchRead {
    pub mtime: i64,
    pub size: i64,
    pub sketch: Option<mo_formats::sketch::Sketch>,
}

/// The list's order: a column, and whether it's turned round (oldest first, Z to A).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub by: Order,
    pub reversed: bool,
}

impl Listed {
    /// A click on a column's heading: the list goes by it, and a second click turns it round.
    pub fn order_by(&mut self, by: Order) {
        self.reversed = self.by == by && !self.reversed;
        self.by = by;
    }
}

impl View {
    /// Puts the songs shown in `listed`'s order. By the date they keep their time headings (turned round, the oldest
    /// year's comes first); by the others there are none, songs the same there stay newest first, and a song with
    /// no status, stars or time, or by the date one with no real date, comes last either way round.
    pub fn put_in_order(&mut self, songs: &Songs, listed: Listed, now: NaiveDateTime) {
        if listed == Listed::default() {
            return;
        }
        let mut rows: Vec<usize> =
            self.entries.iter().filter_map(|e| if let Entry::Song(row) = e { Some(*row) } else { None }).collect();
        let status = |&i: &usize| {
            let s = &songs.rows[i].status;
            STATUSES.iter().position(|known| known.eq_ignore_ascii_case(s)).unwrap_or(STATUSES.len())
        };
        // The songs to dust off, by their place among them (put off ones aren't): worked out once, both ways round.
        let dusty: HashMap<usize, usize> = if listed.by == Order::DustOff {
            songs.dusty(now).into_iter().enumerate().map(|(k, i)| (i, k)).collect()
        } else {
            HashMap::new()
        };
        // Stable sorts, so songs the same in the column keep the order they came in.
        match listed.by {
            Order::Saved => {}
            Order::Name => rows.sort_by_cached_key(|&i| songs.rows[i].song.name.to_lowercase()),
            Order::Status => rows.sort_by_key(status),
            Order::Stars => rows.sort_by_key(|&i| std::cmp::Reverse(songs.rows[i].rating)),
            Order::Time => rows.sort_by_key(|&i| std::cmp::Reverse(songs.rows[i].minutes)),
            Order::DustOff => rows.sort_by_key(|i| dusty.get(i).copied().unwrap_or(usize::MAX)),
        }
        if listed.reversed {
            rows.reverse();
            match listed.by {
                Order::Saved => rows.sort_by_key(|&i| songs.rows[i].saved.is_none()),
                Order::Status => rows.sort_by_key(|i| status(i) == STATUSES.len()),
                Order::Stars => rows.sort_by_key(|&i| songs.rows[i].rating == 0),
                Order::Time => rows.sort_by_key(|&i| songs.rows[i].minutes.is_none()),
                Order::DustOff => rows.sort_by_key(|i| !dusty.contains_key(i)),
                Order::Name => {}
            }
        }
        self.entries.clear();
        let mut heading = None;
        for i in rows {
            let h = When::of(songs.rows[i].saved, now);
            if listed.by == Order::Saved && heading != Some(h) {
                self.entries.push(Entry::Heading(h));
                heading = Some(h);
            }
            self.entries.push(Entry::Song(i));
        }
    }

    /// Next up: each song shown that has something still to do, in the list's order, with those to-dos under it (by
    /// their place in its list). One list of everything waiting, across songs.
    pub fn next_up(&self, songs: &Songs) -> Vec<NextUp> {
        let mut lines = Vec::new();
        for entry in &self.entries {
            let Entry::Song(row) = entry else { continue };
            let Some(r) = songs.rows.get(*row) else { continue };
            let left = r.todos.iter().enumerate().filter(|(_, t)| !t.done).map(|(n, _)| NextUp::Todo(*row, n));
            let at = lines.len();
            lines.extend(left);
            if lines.len() > at {
                lines.insert(at, NextUp::Song(*row));
            }
        }
        lines
    }

    /// The song `by` lines on from `from` (Up is -1, Down 1), stepping over the headings and stopping at the first and
    /// the last; the first song shown when none is picked or the picked one isn't shown. Its place in
    /// [`Songs::rows`]; none when nothing is shown (review X3-8).
    pub fn step(&self, from: Option<usize>, by: i32) -> Option<usize> {
        let songs = || self.entries.iter().filter_map(|e| if let Entry::Song(row) = e { Some(*row) } else { None });
        let at = from.and_then(|row| songs().position(|r| r == row));
        let last = self.shown.checked_sub(1)?;
        let to = match at {
            Some(at) => at.saturating_add_signed(by as isize).min(last),
            None => 0,
        };
        songs().nth(to)
    }
}

/// One line of Next up ([`View::next_up`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextUp {
    /// A song, by its place in [`Songs::rows`].
    Song(usize),
    /// One of its to-dos not done yet: the song's place, and the to-do's in its list.
    Todo(usize, usize),
}

/// How many songs each DAW, status and tag would show, with the other filters as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SongCounts {
    /// By DAW, its name in lower case (ASCII letters only, as the filter matches).
    pub daws: HashMap<String, usize>,
    /// By status, in [`STATUSES`]' order.
    pub statuses: [usize; STATUSES.len()],
    /// By tag, in lower case (ASCII letters only).
    pub tags: HashMap<String, usize>,
}

/// The page's filters as their chips and menus show them: the DAW, the status and the tag, each choice with how many
/// songs it would show. More than one of each can be picked; a short list is chips of its own, a long one (the tags,
/// often) a menu that scrolls.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SongChips {
    pub daw: Filter,
    pub status: Filter,
    pub tag: Filter,
}

impl Songs {
    /// Sets which songs are put off the Dust off card ([`Songs::later`]) from what was put off (`put_off`): each song
    /// by the key it had then, or by the save that was its newest then, wherever that save is now (its folder moved or
    /// renamed, or the song joined to another: the 26 Nov review's SZ-4).
    pub fn set_later(&mut self, put_off: &[mo_library::dust_off::PutOff]) {
        // Put off twice (by its key and by its save): the later day.
        fn keep<K: std::hash::Hash + Eq>(map: &mut HashMap<K, i64>, key: K, until: i64) {
            let at = map.entry(key).or_insert(until);
            *at = (*at).max(until);
        }
        let mut later: HashMap<String, i64> = HashMap::new();
        let mut by_save: HashMap<i64, i64> = HashMap::new();
        for off in put_off {
            keep(&mut later, off.key.clone(), off.until);
            if let Some(save) = off.save {
                keep(&mut by_save, save, off.until);
            }
        }
        if !by_save.is_empty() {
            for row in &self.rows {
                for save in row.song.saves().chain(&row.song.copies) {
                    if let Some(&until) = by_save.get(&save.id) {
                        keep(&mut later, row.song.key.clone(), until);
                    }
                }
            }
        }
        self.later = later;
    }

    /// Gives each song its bounces, by its key ([`crate::bounces::find`]): a song not in `found` has none.
    pub fn set_bounces(&mut self, found: &HashMap<String, Vec<crate::bounces::Bounce>>) {
        for row in &mut self.rows {
            row.bounces = found.get(&row.song.key).cloned().unwrap_or_default();
        }
    }

    /// Gives each song its sketch, and the guess at how far along it looks, from its newest save's shape in `shapes` (by save id) as
    /// long as that's of the save's file as it is now, and its bounces (so call it after [`Songs::set_bounces`]): a
    /// song whose newest save hasn't been read for its shape, or has none, has no guess.
    pub fn set_shapes(&mut self, shapes: &HashMap<i64, crate::board::KeptShape>) {
        for row in &mut self.rows {
            let save = crate::board::newest(&row.song);
            let shape = shapes.get(&save.id).filter(|k| k.mtime == save.mtime && k.size == save.size);
            row.guessed_from = Some((save.id, save.mtime));
            row.sketch = shape.and_then(|k| k.found.sketch.clone());
            row.guess = shape.and_then(|k| k.found.shape.as_ref()).map(|shape| {
                let bounced_since = row.bounces.iter().any(|b| b.mtime > save.mtime);
                mo_library::stage::guess(shape, bounced_since)
            });
        }
    }

    /// Gives the songs whose newest save, as it is now, is one of these the sketch read from it ([`Songs::set_shapes`] for
    /// a few of them, without making the list again). The rows it changed.
    pub fn set_sketches(&mut self, read: &HashMap<i64, SketchRead>) -> Vec<usize> {
        let mut changed = Vec::new();
        for (i, row) in self.rows.iter_mut().enumerate() {
            let save = crate::board::newest(&row.song);
            if let Some(r) = read.get(&save.id).filter(|r| r.mtime == save.mtime && r.size == save.size)
                && row.sketch != r.sketch
            {
                row.sketch.clone_from(&r.sketch);
                changed.push(i);
            }
        }
        changed
    }

    /// The stage to suggest moving the song at `row` to, with why: its guess, when that's later than its status
    /// ([`mo_library::stage::suggest`]) and you haven't put it away for this save.
    pub fn suggestion(&self, row: usize) -> Option<&mo_library::stage::Guess> {
        let r = self.rows.get(row)?;
        let guess = r.guess.as_ref()?;
        if r.guessed_from.is_some_and(|from| self.not_now.contains(&from)) {
            return None;
        }
        mo_library::stage::suggest(&r.status, guess).map(|_| guess)
    }

    /// The songs to dust off ([`SongRow::dusty`]) that aren't put off now, most time first: their places in
    /// [`Songs::rows`].
    pub fn dusty(&self, now: NaiveDateTime) -> Vec<usize> {
        // "Not now" keeps when a song may come back as a moment in time: `now` is the clock on the wall.
        let now_secs = chrono::TimeZone::from_local_datetime(&chrono::Local, &now)
            .earliest()
            .map_or_else(|| now.and_utc().timestamp(), |t| t.timestamp());
        let mut rows: Vec<usize> = (0..self.rows.len())
            .filter(|&i| {
                let r = &self.rows[i];
                r.dusty(now) && self.later.get(&r.song.key).is_none_or(|&until| until <= now_secs)
            })
            .collect();
        rows.sort_by_key(|&i| std::cmp::Reverse(self.rows[i].minutes));
        rows
    }

    /// The Dust off card's songs this week: [`DUST_OFF_CARD`] of [`Songs::dusty`], a new few each week and the same all
    /// week. Each song's place in the week's draw comes from its key and the week alone, so a song leaving the card
    /// ("Not now", a new save) leaves the others where they are, and the next one along takes its place.
    pub fn dust_off_card(&self, now: NaiveDateTime) -> Vec<usize> {
        use std::hash::{Hash, Hasher};
        let mut dusty = self.dusty(now);
        if dusty.len() > DUST_OFF_CARD {
            let week = now.and_utc().timestamp().div_euclid(7 * 86_400);
            // SipHash with its fixed keys: the same draw on every run.
            let draw = |i: &usize| {
                let mut h = std::hash::DefaultHasher::new();
                (week, &self.rows[*i].song.key).hash(&mut h);
                h.finish()
            };
            dusty.sort_by_cached_key(draw);
            dusty.truncate(DUST_OFF_CARD);
            // Most time first on the card, as in the list.
            dusty.sort_by_key(|&i| std::cmp::Reverse(self.rows[i].minutes));
        }
        dusty
    }

    pub fn chips(&self, f: &Filters, counts: &SongCounts) -> SongChips {
        let n = |map: &HashMap<String, usize>, name: &str| {
            thousands(map.get(&name.to_ascii_lowercase()).copied().unwrap_or(0))
        };
        let daws: Vec<(String, String)> = self.daws.iter().map(|d| (d.clone(), n(&counts.daws, d))).collect();
        let statuses: Vec<(String, String)> =
            STATUSES.iter().zip(counts.statuses).map(|(s, c)| ((*s).to_owned(), thousands(c))).collect();
        let tags: Vec<(String, String)> = self.tags.iter().map(|t| (t.clone(), n(&counts.tags, t))).collect();
        SongChips {
            daw: chips::show(&daws, &f.daws),
            status: chips::show(&statuses, &f.statuses),
            tag: chips::show(&tags, &f.tags),
        }
    }
}

/// The search box and filter chips. They start empty each time the app opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub search: String,
    /// Only songs last saved in one of these DAWs; every DAW when none is picked.
    pub daws: Vec<String>,
    /// Only songs with one of these statuses; when none is picked, every status (but archived ones when Hide archived
    /// is on).
    pub statuses: Vec<String>,
    /// Only songs with one of these tags.
    pub tags: Vec<String>,
    pub favourites: bool,
    /// Only songs missing a plugin, a sample or their file.
    pub missing: bool,
    /// Only songs with something still to do.
    pub todos: bool,
    /// Only songs with a bounce, or only those without one yet (both: every song).
    pub has_sound: bool,
    pub no_sound: bool,
    /// Archived songs are left out unless their status is picked.
    pub hide_archived: bool,
    /// Only songs last saved in these years, first to last (the year strip); a song with no real date is in none.
    pub years: Option<(i32, i32)>,
    /// Only the songs with a save among these, and what the chip calls them ("Using Serum"): the Plugins page's
    /// Show in Songs.
    pub only: Option<(String, HashSet<i64>)>,
}

impl Filters {
    /// Whether the song gets through; `search` is [`Search::new`] of this `search` text, made once for every row.
    pub fn allows(&self, r: &SongRow, search: &Search) -> bool {
        self.chips_pass(r) == [true; 3] && self.passes_others(r, search)
    }

    /// Which of the three chips let the song through: its DAW, its status (or Hide archived, when no status is
    /// picked) and its tags.
    fn chips_pass(&self, r: &SongRow) -> [bool; 3] {
        let daw = &r.song.latest.daw;
        [
            self.daws.is_empty() || self.daws.iter().any(|d| d.eq_ignore_ascii_case(daw)),
            if self.statuses.is_empty() {
                !(self.hide_archived && r.status.eq_ignore_ascii_case(ARCHIVED))
            } else {
                self.statuses.iter().any(|s| s.eq_ignore_ascii_case(&r.status))
            },
            self.tags.is_empty() || self.tags.iter().any(|t| r.tags.iter().any(|own| own.eq_ignore_ascii_case(t))),
        ]
    }

    /// Picks or unpicks `choice` (as its chip or menu line says it) on the filter `chip` ([`DAW`], [`STATUS`],
    /// [`TAG`]): more than one of each can be picked.
    pub fn toggle(&mut self, chip: &str, choice: &str) {
        match chip {
            DAW => chips::toggle(&mut self.daws, choice, true),
            STATUS => chips::toggle(&mut self.statuses, choice, true),
            TAG => chips::toggle(&mut self.tags, choice, true),
            _ => {}
        }
    }

    /// Picks nothing on the filter `chip`: its menu's Any.
    pub fn clear_chip(&mut self, chip: &str) {
        match chip {
            DAW => self.daws.clear(),
            STATUS => self.statuses.clear(),
            TAG => self.tags.clear(),
            _ => {}
        }
    }

    /// Everything but the three chips lets the song through: favourites, missing, the years, the Plugins page's
    /// songs and the search (last, as it's the slow one).
    fn passes_others(&self, r: &SongRow, search: &Search) -> bool {
        if self.favourites && !r.favourite {
            return false;
        }
        if self.missing && !r.has_missing() {
            return false;
        }
        if self.todos && r.todos_left() == 0 {
            return false;
        }
        if self.has_sound != self.no_sound && self.has_sound == r.bounces.is_empty() {
            return false;
        }
        if let Some((first, last)) = self.years
            && !r.saved.is_some_and(|saved| (first..=last).contains(&saved.year()))
        {
            return false;
        }
        if let Some((_, saves)) = &self.only
            && !r.song.saves().chain(&r.song.copies).any(|s| saves.contains(&s.id))
        {
            return false;
        }
        r.matches(search)
    }

    /// Whether any filter is set (the Clear button shows).
    pub fn any(&self) -> bool {
        *self != Filters { hide_archived: self.hide_archived, ..Filters::default() }
    }

    /// The filters that show `row` when these hide it (a song picked on another page or with Ctrl+K): every filter
    /// goes but Hide archived, which is a choice the user keeps (as Clear keeps it), unless the song is archived
    /// itself (review A-5).
    pub fn to_show(&self, row: &SongRow) -> Filters {
        let hide_archived = self.hide_archived && !row.status.eq_ignore_ascii_case(ARCHIVED);
        Filters { hide_archived, ..Filters::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn day(y: i32, m: u32, d: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(12, 0, 0).unwrap()
    }

    fn save(name: &str, saved: NaiveDateTime) -> Save {
        Save {
            name: name.into(),
            path: format!(r"C:\beats\{name}.flp"),
            daw: "FL Studio".into(),
            folder: r"C:\beats".into(),
            modified: saved,
            ..Save::default()
        }
    }

    fn songs(saves: &[Save]) -> Songs {
        Songs::from_saves(saves, &SongChoices::default(), Vec::new(), 3, Some(false))
    }

    #[test]
    fn the_run_gap_is_read_as_the_c_sharp_app_reads_it() {
        assert_eq!(run_gap(Some("6"), 3), 6);
        assert_eq!(run_gap(Some(" 12 "), 3), 12);
        for odd in [None, Some(""), Some("0"), Some("-2"), Some("six")] {
            assert_eq!(run_gap(odd, 3), 3, "{odd:?}");
        }
    }

    #[test]
    fn headings_follow_the_newest_save() {
        let now = day(2026, 10, 31);
        assert_eq!(When::of(Some(day(2026, 10, 28)), now).to_string(), "This week");
        assert_eq!(When::of(Some(day(2026, 10, 2)), now).to_string(), "This month");
        assert_eq!(When::of(Some(day(2026, 3, 1)), now).to_string(), "Earlier in 2026");
        assert_eq!(When::of(Some(day(2019, 3, 1)), now).to_string(), "2019");
        assert_eq!(When::of(None, now).to_string(), "Date unknown");

        let s = songs(&[
            save("Didums_77", day(2026, 10, 30)),
            save("Night", day(2026, 3, 1)),
            save("Didums", day(2019, 1, 1)),
            save("Old", day(2019, 1, 1)),
            save("Older", day(2017, 1, 1)),
        ]);
        let v = s.view(&Filters::default(), now);
        let lines: Vec<String> = v
            .entries
            .iter()
            .map(|e| match e {
                Entry::Heading(h) => format!("# {h}"),
                Entry::Song(i) => s.rows[*i].song.name.clone(),
            })
            .collect();
        assert_eq!(lines, ["# This week", "Didums", "# Earlier in 2026", "Night", "# 2019", "Old", "# 2017", "Older"]);
        assert_eq!(v.count, "4 songs (5 saves)");
        let copied = Songs { copies: 2, ..s.clone() };
        assert_eq!(copied.view(&Filters::default(), now).count, "4 songs (5 saves, 2 hidden as copies)");
    }

    #[test]
    fn the_year_strip_counts_every_song_and_picks_a_span() {
        let now = day(2026, 10, 31);
        let s = songs(&[
            save("Alpha", day(2026, 6, 1)),
            save("Bravo", day(2024, 5, 1)),
            save("Charlie", day(2023, 4, 1)),
            save("Delta", day(2023, 1, 1)),
            save("Echo", day(2019, 1, 1)),
        ]);
        assert_eq!(s.year_counts(), [(2026, 1), (2024, 1), (2023, 2), (2019, 1)]);
        let picked = Filters { years: Some((2023, 2024)), ..Filters::default() };
        assert!(picked.any());
        let v = s.view(&picked, now);
        let names: Vec<&str> = v
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Song(i) => Some(s.rows[*i].song.name.as_str()),
                Entry::Heading(_) => None,
            })
            .collect();
        assert_eq!(names, ["Bravo", "Charlie", "Delta"]);
    }

    #[test]
    fn show_in_songs_keeps_the_songs_with_one_of_its_saves() {
        let now = day(2026, 10, 31);
        let mut saves =
            [save("Alpha", day(2026, 6, 1)), save("Bravo_2", day(2024, 5, 1)), save("Bravo", day(2023, 4, 1))];
        for (i, s) in saves.iter_mut().enumerate() {
            s.id = i as i64 + 1;
        }
        let s = songs(&saves);
        // Only Bravo's older save uses the plugin: the song shows.
        let only = Filters { only: Some(("Using Serum".into(), HashSet::from([3]))), ..Filters::default() };
        assert!(only.any());
        let v = s.view(&only, now);
        let names: Vec<&str> = v
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Song(i) => Some(s.rows[*i].song.name.as_str()),
                Entry::Heading(_) => None,
            })
            .collect();
        assert_eq!(names, ["Bravo"]);
    }

    #[test]
    fn a_song_goes_by_its_last_saved_date_whichever_save_that_is() {
        let now = day(2026, 10, 31);
        // Didums_5 was opened and saved again this year, after Didums_77 was last touched.
        let s = songs(&[
            save("Alpha", day(2026, 6, 1)),
            save("Didums_5", day(2026, 5, 1)),
            save("Charlie", day(2026, 4, 1)),
            save("Didums_77", day(2019, 1, 1)),
        ]);
        let v = s.view(&Filters::default(), now);
        let names: Vec<String> = v
            .entries
            .iter()
            .map(|e| match e {
                Entry::Heading(h) => format!("# {h}"),
                Entry::Song(i) => s.rows[*i].song.name.clone(),
            })
            .collect();
        assert_eq!(names, ["# Earlier in 2026", "Alpha", "Didums", "Charlie"]);
        assert_eq!(s.rows[1].short_date(now), "1 May");

        // A click on a heading: by name there are no time headings; a second click turns the order round; back by
        // the date, turned round, the headings are back with the oldest first.
        let names = |listed: Listed| {
            let mut v = s.view(&Filters::default(), now);
            v.put_in_order(&s, listed, now);
            v.entries
                .iter()
                .map(|e| match e {
                    Entry::Heading(h) => format!("# {h}"),
                    Entry::Song(i) => s.rows[*i].song.name.clone(),
                })
                .collect::<Vec<_>>()
        };
        let mut listed = Listed::default();
        listed.order_by(Order::Name);
        assert_eq!(names(listed), ["Alpha", "Charlie", "Didums"]);
        listed.order_by(Order::Name);
        assert_eq!(names(listed), ["Didums", "Charlie", "Alpha"]);
        listed.order_by(Order::Saved);
        assert_eq!(names(listed), ["# Earlier in 2026", "Alpha", "Didums", "Charlie"]);
        listed.order_by(Order::Saved);
        assert_eq!(names(listed), ["# Earlier in 2026", "Charlie", "Didums", "Alpha"]);
        assert!(Order::ALL.into_iter().all(|o| Order::from_column(o.column()) == Some(o)));
    }

    #[test]
    fn tags_come_from_the_newest_save_that_has_them() {
        let older = Save { tags: vec!["dark".into()], ..save("Didums_76", day(2025, 1, 1)) };
        let s = songs(&[save("Didums_77", day(2025, 2, 1)), older]);
        let f = Filters { tags: vec!["dark".into()], ..Filters::default() };
        assert_eq!(s.view(&f, day(2026, 1, 1)).shown, 1);
        assert_eq!(s.view(&Filters { search: "dark".into(), ..Filters::default() }, day(2026, 1, 1)).shown, 1);
    }

    #[test]
    fn search_finds_words_in_any_order_a_year_and_a_whole_key() {
        let mut dark = save("Dark Matter", day(2019, 5, 1));
        dark.plugin_names = vec!["Serum".into()];
        dark.musical_key = "G minor".into();
        let s = songs(&[dark, save("Sunrise", day(2024, 1, 1))]);
        let found = |text: &str| -> Vec<String> {
            let f = Filters { search: text.into(), ..Filters::default() };
            s.rows.iter().filter(|r| f.allows(r, &Search::new(text))).map(|r| r.song.name.clone()).collect()
        };
        assert_eq!(found("serum dark"), ["Dark Matter"]);
        assert_eq!(found("MATTER"), ["Dark Matter"]);
        assert_eq!(found("2019"), ["Dark Matter"]);
        assert_eq!(found("g minor"), ["Dark Matter"]);
        assert!(found("minor").is_empty());
        assert_eq!(found("").len(), 2);
        assert_eq!(found("beats").len(), 2);
    }

    #[test]
    fn song_fields_come_from_the_newest_save_that_has_them() {
        let newest = save("Didums_3", day(2025, 3, 1));
        let older = Save {
            rating: 4,
            notes: "needs a drop".into(),
            status: "Mixing".into(),
            ..save("Didums_2", day(2025, 2, 1))
        };
        let oldest = Save { rating: 2, favourite: true, ..save("Didums", day(2025, 1, 1)) };
        let s = songs(&[newest, older, oldest]);
        let r = &s.rows[0];
        assert_eq!((r.rating, r.notes.as_str(), r.status.as_str(), r.favourite), (4, "needs a drop", "Mixing", true));
    }

    #[test]
    fn a_song_shown_from_another_page_keeps_hide_archived_unless_it_is_archived() {
        let a = save("Alpha", day(2025, 1, 1));
        let b = Save { status: "Archived".into(), ..save("Bravo", day(2025, 1, 2)) };
        let s = songs(&[b, a]);
        let row = |name: &str| s.rows.iter().find(|r| r.song.name == name).unwrap();
        let shown = |f: &Filters, name: &str| {
            s.view(f, day(2026, 1, 1))
                .entries
                .iter()
                .any(|e| matches!(e, Entry::Song(i) if s.rows[*i].song.name == name))
        };
        let hiding =
            Filters { search: "nothing like it".into(), favourites: true, hide_archived: true, ..Filters::default() };
        assert!(!shown(&hiding, "Alpha"));
        let for_alpha = hiding.to_show(row("Alpha"));
        assert_eq!(for_alpha, Filters { hide_archived: true, ..Filters::default() });
        assert!(shown(&for_alpha, "Alpha"));
        // Kept on, an archived song would stay hidden: the toggle goes for it alone.
        let for_bravo = hiding.to_show(row("Bravo"));
        assert_eq!(for_bravo, Filters::default());
        assert!(shown(&for_bravo, "Bravo"));
        // Off stays off.
        assert_eq!(Filters { search: "x".into(), ..Filters::default() }.to_show(row("Alpha")), Filters::default());
    }

    #[test]
    fn up_and_down_step_over_the_headings_and_stop_at_the_ends() {
        let now = day(2026, 10, 31);
        let s =
            songs(&[save("Didums", day(2026, 10, 30)), save("Night", day(2026, 3, 1)), save("Old", day(2019, 1, 1))]);
        let v = s.view(&Filters::default(), now);
        let name = |row: Option<usize>| row.map(|r| s.rows[r].song.name.clone());
        let row = |n: &str| s.rows.iter().position(|r| r.song.name == n);
        // Nothing picked: the first song, either way.
        assert_eq!(name(v.step(None, 1)).as_deref(), Some("Didums"));
        assert_eq!(name(v.step(None, -1)).as_deref(), Some("Didums"));
        // Over the "Earlier in 2026" heading, and back.
        assert_eq!(name(v.step(row("Didums"), 1)).as_deref(), Some("Night"));
        assert_eq!(name(v.step(row("Night"), -1)).as_deref(), Some("Didums"));
        // The first and the last hold.
        assert_eq!(name(v.step(row("Didums"), -1)).as_deref(), Some("Didums"));
        assert_eq!(name(v.step(row("Old"), 1)).as_deref(), Some("Old"));
        // A picked song the filters hide: the first one shown.
        let only_old = s.view(&Filters { search: "Old".into(), ..Filters::default() }, now);
        assert_eq!(name(only_old.step(row("Didums"), 1)).as_deref(), Some("Old"));
        // Nothing shown: nothing to step to.
        let none = s.view(&Filters { search: "no such song".into(), ..Filters::default() }, now);
        assert_eq!(none.step(None, 1), None);
    }

    #[test]
    fn filters_narrow_the_list() {
        let a = Save { favourite: true, ..save("Alpha", day(2025, 1, 1)) };
        let b = Save { status: "Archived".into(), missing_samples: 2, ..save("Bravo", day(2025, 1, 2)) };
        let c = Save { daw: "Bitwig Studio".into(), tags: vec!["dark".into()], ..save("Charlie", day(2025, 1, 3)) };
        let s = songs(&[c, b, a]);
        let names = |f: Filters| -> Vec<String> {
            s.view(&f, day(2026, 1, 1))
                .entries
                .iter()
                .filter_map(|e| if let Entry::Song(i) = e { Some(s.rows[*i].song.name.clone()) } else { None })
                .collect()
        };
        assert_eq!(names(Filters { favourites: true, ..Filters::default() }), ["Alpha"]);
        assert_eq!(names(Filters { missing: true, ..Filters::default() }), ["Bravo"]);
        assert_eq!(names(Filters { daws: vec!["Bitwig Studio".into()], ..Filters::default() }), ["Charlie"]);
        assert_eq!(names(Filters { tags: vec!["dark".into()], ..Filters::default() }), ["Charlie"]);
        assert_eq!(names(Filters { hide_archived: true, ..Filters::default() }), ["Charlie", "Alpha"]);
        assert_eq!(
            names(Filters { hide_archived: true, statuses: vec!["Archived".into()], ..Filters::default() }),
            ["Bravo"]
        );
        assert_eq!(s.view(&Filters { favourites: true, ..Filters::default() }, day(2026, 1, 1)).count, "1 of 3 songs");
        assert!(!Filters { hide_archived: true, ..Filters::default() }.any());
        assert!(Filters { search: "x".into(), ..Filters::default() }.any());
        assert_eq!(s.daws, ["Bitwig Studio", "FL Studio"]);

        // More than one of a chip: any of them. Picking a chip again unpicks it.
        let mut f = Filters::default();
        f.toggle(STATUS, "Archived");
        f.toggle(STATUS, "Idea");
        assert_eq!(names(f.clone()), ["Charlie", "Bravo", "Alpha"]);
        f.toggle(STATUS, "idea");
        assert_eq!(names(f.clone()), ["Bravo"]);
        f.clear_chip(STATUS);
        f.toggle(DAW, "FL Studio");
        f.toggle(DAW, "Bitwig Studio");
        assert_eq!(names(f.clone()).len(), 3);
        // Each choice counts the songs it would show with the other filters as they are: with FL Studio picked, the
        // DAW counts leave it out, and the statuses count only FL songs.
        let fl = Filters { daws: vec!["FL Studio".into()], hide_archived: true, ..Filters::default() };
        let view = s.view(&fl, day(2026, 1, 1));
        assert_eq!(view.shown, 1);
        assert_eq!((view.counts.daws.get("fl studio"), view.counts.daws.get("bitwig studio")), (Some(&1), Some(&1)));
        let at = |status: &str| STATUSES.iter().position(|s| *s == status).unwrap();
        // Archived counts beside its own chip although Hide archived hides it: picking it would show it.
        assert_eq!((view.counts.statuses[at("Idea")], view.counts.statuses[at("Archived")]), (1, 1));
        assert!(view.counts.tags.is_empty());
        let chips = s.chips(&fl, &view.counts);
        let daws: Vec<(&str, &str, bool)> =
            chips.daw.chips.iter().map(|c| (c.text.as_str(), c.count.as_str(), c.on)).collect();
        assert_eq!(daws, [("Bitwig Studio", "1", false), ("FL Studio", "1", true)]);
        assert_eq!(chips.status.chips.len(), STATUSES.len());
        // Charlie's tag: none of the FL songs has it, and it counts once with no DAW picked.
        let tagged = Songs { tags: vec!["dark".into()], ..s.clone() };
        let tag_count =
            |f: &Filters| tagged.chips(f, &tagged.view(f, day(2026, 1, 1)).counts).tag.chips[0].count.clone();
        assert_eq!((tag_count(&fl), tag_count(&Filters::default())), ("0".to_owned(), "1".to_owned()));
        // A status or tag in other capitals counts as the filter matches it, and a tag a song has twice counts once.
        let mut odd = tagged.clone();
        odd.rows[0].status = "idea".into();
        odd.rows[0].tags = vec!["Dark".into(), "dark".into()];
        let view = odd.view(&Filters::default(), day(2026, 1, 1));
        assert_eq!(view.counts.statuses[at("Idea")], 2);
        let shown = odd.view(&Filters { tags: vec!["dark".into()], ..Filters::default() }, day(2026, 1, 1)).shown;
        assert_eq!((view.counts.tags.get("dark"), shown), (Some(&1), 1));
    }

    #[test]
    fn a_song_with_no_real_date_comes_last_in_no_year() {
        // Saved in 2099 (a clock or a copy that can't be right), or with no date at all: no clue to when, so neither
        // song is newer than the rest, nor in a year. Didums goes by its saves with a real date, and takes its rating
        // from the newest of them that has one, not from the one dated 2099.
        let now = day(2026, 10, 31);
        let s = songs(&[
            save("Future", day(2099, 12, 31)),
            save("Alpha", day(2026, 6, 1)),
            save("Undated", NaiveDateTime::default()),
            Save { rating: 5, ..save("Didums_8", day(2099, 1, 1)) },
            Save { rating: 3, ..save("Didums_7", day(2019, 1, 1)) },
            save("Didums_9", day(2019, 2, 1)),
        ]);
        let lines = |listed: Listed, filters: &Filters| {
            let mut v = s.view(filters, now);
            v.put_in_order(&s, listed, now);
            v.entries
                .iter()
                .map(|e| match e {
                    Entry::Heading(h) => format!("# {h}"),
                    Entry::Song(i) => s.rows[*i].song.name.clone(),
                })
                .collect::<Vec<_>>()
        };
        let all = Filters::default();
        assert_eq!(
            lines(Listed::default(), &all),
            ["# Earlier in 2026", "Alpha", "# 2019", "Didums", "# Date unknown", "Future", "Undated"]
        );
        // Turned round, they still come last.
        let oldest_first = Listed { by: Order::Saved, reversed: true };
        assert_eq!(
            lines(oldest_first, &all),
            ["# 2019", "Didums", "# Earlier in 2026", "Alpha", "# Date unknown", "Undated", "Future"]
        );
        assert_eq!(s.year_counts(), [(2026, 1), (2019, 1)]);
        let years = Filters { years: Some((1970, 2099)), ..Filters::default() };
        assert_eq!(lines(Listed::default(), &years), ["# Earlier in 2026", "Alpha", "# 2019", "Didums"]);

        let row = |name: &str| s.rows.iter().find(|r| r.song.name == name).unwrap();
        let (future, didums) = (row("Future"), row("Didums"));
        assert_eq!((future.saved, future.made, future.short_date(now)), (None, None, String::new()));
        assert_eq!(future.date_tip(), "Date unknown: its saves are dated still to come, or not at all");
        // The backup line compares the newest save as the backup picks it: of all of them, when none is real.
        assert_eq!(future.newest_time(), day(2099, 12, 31));
        assert_eq!(
            (didums.saved, didums.made, didums.newest_time()),
            (Some(day(2019, 2, 1)), Some(day(2019, 1, 1)), day(2019, 2, 1))
        );
        assert_eq!(didums.date_tip(), "Last saved 1 Feb 2019. First made 1 Jan 2019.");
        assert_eq!(didums.rating, 3);
        // Its versions too: the save dated 2099 is in none, and a song with no real date has none.
        assert_eq!(didums.runs.iter().map(|r| r.label()).collect::<Vec<_>>(), ["2019 original"]);
        assert!(future.runs.is_empty() && future.rework().is_none());
        // A year only finds a song by a real date.
        let search = |text: &str| Filters { search: text.into(), ..Filters::default() };
        assert_eq!(lines(Listed::default(), &search("2099")), Vec::<String>::new());
        assert_eq!(lines(Listed::default(), &search("2019")), ["# 2019", "Didums"]);
    }

    #[test]
    fn row_text() {
        let mut d = save("Didums_77", day(2024, 8, 3));
        d.tempo = Some(140.0);
        d.detected_key = "G minor".into();
        d.missing_plugins = 1;
        d.missing_samples = 3;
        let s = songs(&[d, save("Didums", day(2019, 1, 10))]);
        let r = &s.rows[0];
        assert_eq!(r.details_line(), "FL Studio · 140 BPM · G minor · 2 saves");
        assert_eq!(r.about_line(), "FL Studio · 140 BPM");
        assert_eq!(r.line_tip(), format!("{}\n2 saves", r.date_tip()));
        // It says they're missing: "3 samples" alone would read as how many it has.
        assert_eq!(r.missing_words(), "1 plugin, 3 samples missing");
        let said = |plugins: u32, samples: u32, file_missing: bool| {
            let mut one = save("Didums", day(2024, 8, 3));
            (one.missing_plugins, one.missing_samples, one.file_missing) = (plugins, samples, file_missing);
            let listed = songs(&[one]);
            listed.rows[0].missing_words()
        };
        assert_eq!(said(0, 1, true), "1 sample missing, file moved");
        assert_eq!(said(2, 0, false), "2 plugins missing");
        assert_eq!(said(0, 0, true), "file moved");
        assert_eq!(said(0, 0, false), "");
        assert_eq!(r.short_date(day(2024, 12, 1)), "3 Aug");
        assert_eq!(r.short_date(day(2026, 1, 1)), "3 Aug 2024");
        let later = day(2026, 1, 1);
        assert_eq!(
            (r.line_date(Order::Saved, later), r.line_date(Order::Name, later)),
            ("3 Aug".into(), "Aug 2024".into())
        );
        assert_eq!(r.line_date(Order::Name, day(2024, 12, 1)), "3 Aug");
        assert_eq!(r.date_tip(), "Last saved 3 Aug 2024. First made 10 Jan 2019.");
        assert_eq!(
            (tempo_text(92.5), tempo_text(128.25), thousands(16000), thousands(999)),
            ("92.5".into(), "128.25".into(), "16,000".into(), "999".into())
        );
    }

    #[test]
    fn a_songs_to_dos_come_from_its_newest_save_with_any_and_next_up_lists_those_left() {
        let todo = |text: &str, done: bool| Todo { text: text.into(), done, added: 1 };
        let mut eleven = save("Night_11", day(2026, 3, 1));
        eleven.todos = vec![todo("Redo the bass", false), todo("Clap", true)];
        let twelve = save("Night_12", day(2026, 3, 2));
        let mut other = save("Glass", day(2026, 2, 1));
        other.todos = vec![todo("Master clips", false)];
        let done = Save { todos: vec![todo("All done", true)], ..save("Paper", day(2026, 1, 1)) };
        let s = songs(&[eleven, twelve, other, done]);
        let night = s.rows.iter().position(|r| r.song.name == "Night").unwrap();
        assert_eq!(s.rows[night].todos.len(), 2, "the newest save has none: the one before's show");
        assert_eq!(s.rows[night].todos_left(), 1);
        let glass = s.rows.iter().position(|r| r.song.name == "Glass").unwrap();
        let view = s.view(&Filters::default(), day(2026, 6, 1));
        assert_eq!(
            view.next_up(&s),
            [NextUp::Song(night), NextUp::Todo(night, 0), NextUp::Song(glass), NextUp::Todo(glass, 0)],
            "songs with nothing left to do aren't in it"
        );
        let names = |f: Filters| {
            let v = s.view(&f, day(2026, 6, 1));
            v.entries
                .iter()
                .filter_map(|e| if let Entry::Song(i) = e { Some(s.rows[*i].song.name.clone()) } else { None })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Filters { todos: true, ..Filters::default() }), ["Night", "Glass"]);
        assert_eq!(names(Filters { search: "master clips".into(), ..Filters::default() }), ["Glass"]);
    }

    #[test]
    fn a_sketch_just_read_goes_to_the_song_whose_newest_save_its_of() {
        // The first the newest, by its file's time.
        let with_id = |id: i64, s: Save| Save { id, mtime: 100 - id, ..s };
        let mut s = songs(&[
            with_id(1, save("Night_3", day(2025, 1, 1))),
            with_id(2, save("Night_2", day(2024, 12, 1))),
            with_id(3, save("Tape", day(2024, 1, 1))),
        ]);
        let night = s.rows.iter().position(|r| r.song.name == "Night").unwrap();
        let newest = crate::board::newest(&s.rows[night].song).clone();
        assert_eq!(newest.id, 1);
        let sketch =
            mo_formats::sketch::Sketch { bars: 8.0, rows: vec![mo_formats::sketch::Row { colour: 0, blocks: 1 }] };
        let read = |id: i64, mtime: i64| {
            HashMap::from([(id, SketchRead { mtime, size: newest.size, sketch: Some(sketch.clone()) })])
        };
        let none = Vec::<usize>::new();
        assert_eq!(s.set_sketches(&read(2, newest.mtime)), none, "an older save's");
        assert_eq!(s.set_sketches(&read(1, newest.mtime - 1)), none, "saved again since");
        assert_eq!(s.set_sketches(&read(1, newest.mtime)), [night]);
        assert_eq!(s.rows[night].sketch.as_ref(), Some(&sketch));
        assert_eq!(s.set_sketches(&read(1, newest.mtime)), none, "the same again");
    }

    #[test]
    fn songs_with_hours_in_them_left_for_six_months_are_to_dust_off_most_time_first() {
        let now = day(2026, 6, 1);
        let spent =
            |minutes: u32, status: &str, s: Save| Save { minutes_spent: Some(minutes), status: status.into(), ..s };
        let s = songs(&[
            // A newer save still counts on from the older one: the song has the most either holds.
            spent(40 * 60, "Idea", save("Night_3", day(2025, 1, 1))),
            spent(41 * 60 + 12, "Idea", save("Night_2", day(2024, 12, 1))),
            spent(10 * 60, "Mixing", save("Tape", day(2024, 1, 1))),
            spent(3 * 60, "Idea", save("Kite", day(2026, 5, 1))),
            spent(20 * 60, "Finished", save("Paper", day(2023, 1, 1))),
            spent(30, "Idea", save("Short", day(2023, 1, 1))),
            Save { daw: "Bitwig Studio".into(), ..save("Low", day(2022, 1, 1)) },
        ]);
        let row = |name: &str| s.rows.iter().position(|r| r.song.name == name).unwrap();
        let night = &s.rows[row("Night")];
        assert_eq!(night.minutes, Some(41 * 60 + 12));
        assert_eq!(night.time_text(), "41h");
        assert_eq!(night.time_words(), "FL Studio has had it open 41 h 12 min");
        assert_eq!(s.rows[row("Short")].time_text(), "30m");
        assert_eq!(s.rows[row("Low")].time_text(), "");
        // Kite was saved a month ago, Paper is finished, Short was only open half an hour, Low has no time.
        assert_eq!(s.dusty(now), [row("Night"), row("Tape")]);
        assert_eq!(s.dust_off_card(now), [row("Night"), row("Tape")]);
        // "Not now": off the card until the day it comes back.
        let mut later = s.clone();
        let key = s.rows[row("Night")].song.key.clone();
        later.later.insert(key, day(2026, 9, 1).and_utc().timestamp());
        assert_eq!(later.dusty(now), [row("Tape")]);
        assert_eq!(later.dusty(day(2026, 9, 2)), [row("Night"), row("Tape")]);

        let names = |by: Order, reversed: bool| {
            let mut v = s.view(&Filters::default(), now);
            v.put_in_order(&s, Listed { by, reversed }, now);
            v.entries
                .iter()
                .filter_map(|e| if let Entry::Song(i) = e { Some(s.rows[*i].song.name.clone()) } else { None })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Order::Time, false), ["Night", "Paper", "Tape", "Kite", "Short", "Low"]);
        assert_eq!(names(Order::Time, true), ["Short", "Kite", "Tape", "Paper", "Night", "Low"], "no time stays last");
        // By stars, most first; one with none stays last, turned round too.
        let mut starred = s.clone();
        for (name, stars) in [("Paper", 2), ("Low", 5)] {
            let at = row(name);
            starred.rows[at].rating = stars;
        }
        let stars = |reversed: bool| {
            let mut v = starred.view(&Filters::default(), now);
            v.put_in_order(&starred, Listed { by: Order::Stars, reversed }, now);
            v.entries
                .iter()
                .take(2)
                .filter_map(|e| if let Entry::Song(i) = e { Some(*i) } else { None })
                .collect::<Vec<_>>()
        };
        assert_eq!((stars(false), stars(true)), (vec![row("Low"), row("Paper")], vec![row("Paper"), row("Low")]));
        assert_eq!(names(Order::DustOff, false)[..2], ["Night", "Tape"]);
        // Turned round, the songs put off stay with the rest.
        let names_later = |reversed: bool| {
            let mut v = later.view(&Filters::default(), now);
            v.put_in_order(&later, Listed { by: Order::DustOff, reversed }, now);
            v.entries
                .iter()
                .filter_map(|e| if let Entry::Song(i) = e { Some(later.rows[*i].song.name.clone()) } else { None })
                .collect::<Vec<_>>()
        };
        assert_eq!(names_later(false)[0], "Tape");
        assert_eq!(names_later(true)[0], "Tape", "Night is put off: not first either way");
    }

    /// Review SZ-4: a song put off stays off when its key changes (its folder moved or renamed, or it was joined to
    /// another), found by the save that was its newest when it was put off.
    #[test]
    fn a_song_put_off_stays_off_when_its_folder_moves() {
        use mo_library::dust_off::PutOff;
        let now = day(2026, 6, 1);
        let night = |folder: &str| Save {
            id: 7,
            minutes_spent: Some(41 * 60),
            status: "Idea".into(),
            folder: folder.into(),
            path: format!(r"{folder}\Night.flp"),
            ..save("Night", day(2025, 1, 1))
        };
        let tape = Save { id: 8, minutes_spent: Some(10 * 60), status: "Idea".into(), ..save("Tape", day(2024, 1, 1)) };
        let key_of = |s: &Songs| s.rows.iter().find(|r| r.song.name == "Night").unwrap().song.key.clone();
        let old_key = key_of(&songs(&[night(r"C:\beats"), tape.clone()]));
        let until = day(2026, 9, 1).and_utc().timestamp();
        // Moved to another folder: another key, the same save.
        let mut moved = songs(&[night(r"D:\beats"), tape]);
        assert_ne!(key_of(&moved), old_key);
        let tape_row = moved.rows.iter().position(|r| r.song.name == "Tape").unwrap();
        assert_eq!(moved.dusty(now).len(), 2);
        moved.set_later(&[PutOff { key: old_key.clone(), save: Some(7), until }]);
        assert_eq!(moved.dusty(now), [tape_row]);
        assert_eq!(moved.dusty(day(2026, 9, 2)).len(), 2, "back when its day comes");
        // One put off before its save was kept with it: by its key alone, so a moved song comes back.
        moved.set_later(&[PutOff { key: old_key, save: None, until }]);
        assert_eq!(moved.dusty(now).len(), 2);
    }

    #[test]
    fn the_dust_off_card_shows_a_new_few_each_week_going_round_them_all() {
        let now = day(2026, 6, 1);
        let s = songs(
            &(1u32..)
                .zip(["Alder", "Birch", "Cedar", "Damson", "Elder", "Fir", "Gorse"])
                .map(|(n, name)| Save { minutes_spent: Some(60 * n), ..save(name, day(2024, 1, n)) })
                .collect::<Vec<_>>(),
        );
        let mut seen = std::collections::HashSet::new();
        for week in 0..30 {
            let card = s.dust_off_card(now + chrono::Duration::days(7 * week));
            assert_eq!(card.len(), DUST_OFF_CARD);
            seen.extend(card);
        }
        assert_eq!(seen.len(), 7, "every song comes round");
        // "Not now" on one: the other two stay, and one more takes its place.
        let card = s.dust_off_card(now);
        let mut later = s.clone();
        later.later.insert(s.rows[card[0]].song.key.clone(), i64::MAX);
        let after = later.dust_off_card(now);
        assert_eq!(after.len(), DUST_OFF_CARD);
        assert!(!after.contains(&card[0]));
        assert!(after.contains(&card[1]) && after.contains(&card[2]), "{card:?} became {after:?}");
    }

    #[test]
    fn the_sound_filters_show_songs_with_a_bounce_or_those_without_one_yet() {
        let mut s = songs(&[save("Night", day(2026, 3, 1)), save("Glass", day(2026, 2, 1))]);
        let night = s.rows.iter().position(|r| r.song.name == "Night").unwrap();
        let bounce = crate::bounces::Bounce { path: "Night.wav".into(), name: "Night.wav".into(), mtime: 1 };
        s.set_bounces(&HashMap::from([(s.rows[night].song.key.clone(), vec![bounce])]));
        let names = |f: Filters| {
            let v = s.view(&f, day(2026, 6, 1));
            v.entries
                .iter()
                .filter_map(|e| if let Entry::Song(i) = e { Some(s.rows[*i].song.name.clone()) } else { None })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Filters { has_sound: true, ..Filters::default() }), ["Night"]);
        assert_eq!(names(Filters { no_sound: true, ..Filters::default() }), ["Glass"]);
        assert_eq!(names(Filters { has_sound: true, no_sound: true, ..Filters::default() }), ["Night", "Glass"]);
    }
}
