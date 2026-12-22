//! Made-up data for the screenshots (`mo-screens`), in every state the page has. No drive is asked.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Local;
use mo_app::backup::{
    Bar, Figure, FileRow, FilesCard, Format, Lamp, LastRun, LeftOutWords, Overview, Row, RowMark, RowState, SaveLine,
    Settings, SongList, SongRow, SongState, State, Status, There, Tone,
};
use mo_app::backup_gone::{self, Warning};
use mo_app::backup_older::{self, KeptState};
use mo_backup::folders::{Folder, Mode};
use mo_backup::older::{self, Kept, Run, Version};
use mo_backup::plan::LeftOut;

use super::{OlderCard, SongPanel};

/// The states the page is drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    /// Backed up, with new saves since.
    AtRest,
    /// Nothing new.
    AllBackedUp,
    /// Nothing new, but not everything goes.
    NotAll,
    Running,
    /// What's new is being looked for, after new saves say: what's shown is from before them.
    Looking,
    /// The backup drive isn't plugged in.
    Away,
    /// It is, but the backup's folder on it is gone.
    FolderGone,
    /// Nothing new, but samples your songs use are on a drive that isn't plugged in.
    SamplesAway,
    /// The last backup couldn't take everything, in a long line.
    Trouble,
    /// What's new doesn't fit.
    NoRoom,
    /// The first time: no drive picked, no folders.
    First,
}

/// The settings and the top card, folders and left-out lines of a state.
pub fn sample(of: Sample) -> (Settings, Overview) {
    let status = status(of);
    if of == Sample::First {
        let nothing = Overview {
            status,
            folders: Vec::new(),
            outside: Vec::new(),
            total: String::new(),
            left_out: Vec::new(),
            updating: false,
        };
        return (Settings::default(), nothing);
    }
    let folder = |p: &str, mode| Folder { path: PathBuf::from(p), mode };
    let settings = Settings {
        drive: Some(PathBuf::from(r"J:\Backup")),
        format: Format::Zips,
        folders: vec![
            folder(r"I:\FL Studio Data\Projects", Mode::Slimmed),
            folder(r"K:\Bitwig Studio\Library", Mode::Whole),
            folder(r"K:\Bitwig Studio\Projects", Mode::Slimmed),
            folder(r"F:\Old Projects 2019", Mode::Slimmed),
            folder(r"G:\Sample packs", Mode::Off),
        ],
        last_run: Some(LastRun { when: Local::now().naive_local(), ok: true, line: String::new() }),
        ..Settings::default()
    };
    let new = matches!(of, Sample::AtRest | Sample::NoRoom | Sample::Trouble);
    // A folder that goes: its size, and what's new in it (while a run goes: done, or how far it is).
    let goes = |path: &str, mode, size: &str, fresh: &str| Row {
        path: path.to_owned(),
        on: true,
        mode,
        size: size.to_owned(),
        new: if new { format!("+{fresh}") } else { String::new() },
        state: if new { RowState::Waiting } else { RowState::Nothing },
        all_there: !new,
        ..Row::default()
    };
    let mut folders = vec![
        goes(r"I:\FL Studio Data\Projects", 1, "18.6 GB", "0.6 GB"),
        goes(r"K:\Bitwig Studio\Library", 0, "14.2 GB", "0.2 GB"),
        goes(r"K:\Bitwig Studio\Projects", 1, "31.4 GB", "1.4 GB"),
        Row {
            path: r"F:\Old Projects 2019".to_owned(),
            on: true,
            mode: 1,
            size: "6.3 GB".to_owned(),
            mark: RowMark::Unplugged,
            tip: "Not plugged in. What the backup has of it stays".to_owned(),
            ..Row::default()
        },
        Row { path: r"G:\Sample packs".to_owned(), mode: 2, note: "Off".to_owned(), ..Row::default() },
    ];
    if matches!(of, Sample::AllBackedUp | Sample::NotAll | Sample::Looking) {
        // Nothing new could be said of a folder that isn't there.
        folders[3] = goes(r"F:\Old Projects 2019", 1, "6.3 GB", "");
    }
    if of == Sample::Running {
        for (row, done) in folders.iter_mut().zip(["0.6 GB", "0.2 GB"]) {
            (row.new, row.state) = (done.to_owned(), RowState::Done);
        }
        let now = &mut folders[2];
        (now.new, now.state, now.part, now.all_there) = ("0.6 of 1.4 GB".to_owned(), RowState::Copying, 0.43, false);
    }
    let mut outside = vec![
        Row {
            path: r"I:\Splice\Samples".to_owned(),
            on: true,
            mode: 1,
            size: "1.1 GB".to_owned(),
            all_there: true,
            note: "310 samples".to_owned(),
            ..Row::default()
        },
        Row {
            path: r"J:\samples".to_owned(),
            mode: 2,
            note: "Off · 1,240 samples".to_owned(),
            mark: RowMark::SameDrive,
            tip: "On the same drive as the backup, so a copy there wouldn't protect it".to_owned(),
            ..Row::default()
        },
    ];
    if of == Sample::AllBackedUp {
        // Samples that stay out make it "not everything".
        outside.truncate(1);
    }
    if of == Sample::SamplesAway {
        let away = &mut outside[0];
        (away.path, away.size, away.all_there) = (r"N:\Splice".to_owned(), String::new(), false);
        (away.mark, away.tip) = (RowMark::Unplugged, folders[3].tip.clone());
        outside.rotate_left(1);
    }
    let left = |why: LeftOut, title: &str, files: &str, size: &str| LeftOutWords {
        why,
        title: title.to_owned(),
        note: format!("{} · {files}", why.note()),
        size: size.to_owned(),
    };
    let mut left_out = vec![
        left(LeftOut::FolderOff, "Samples in folders that are off", "1,240 files", "8.6 GB"),
        left(LeftOut::UnusedSound, "Big unused sounds", "214 files", "3.1 GB"),
        left(LeftOut::MidSittingSave, "Mid-sitting saves", "388 files", "2.4 GB"),
        left(LeftOut::OldAutosave, "Old autosaves", "1,902 files", "1.2 GB"),
        left(LeftOut::Cache, "Caches", "640 files", "640 MB"),
        left(LeftOut::SongOff, "2 songs you unticked", "14 files", "59.3 MB"),
    ];
    if of == Sample::AllBackedUp {
        left_out.remove(0);
    }
    let updating = of == Sample::Looking;
    (settings, Overview { status, folders, outside, total: "71.6 GB".to_owned(), left_out, updating })
}

fn status(of: Sample) -> Status {
    let figure = |number: &str, words: &str| Figure { number: number.to_owned(), words: words.to_owned() };
    let lamp = |sign, tone| Lamp { sign, tone };
    let rest = Status {
        state: State::New,
        lamp: lamp("tick", Tone::Good),
        head: "Backed up yesterday 17:53".to_owned(),
        line: "337 new files since then".to_owned(),
        stays_out: String::new(),
        trouble: String::new(),
        bar: Bar { done: 0.969, new: 0.031, short: 0.0 },
        left: figure("69.4 GB", "on the backup"),
        right: figure("2.2 GB", "new"),
        free: "273 GB free".to_owned(),
        can_run: true,
        why_not: String::new(),
    };
    let whole = Bar { done: 1.0, ..Bar::default() };
    match of {
        Sample::AtRest => rest,
        Sample::AllBackedUp => Status {
            state: State::AllBackedUp,
            head: "Backed up today 14:02".to_owned(),
            line: "Everything is on the backup".to_owned(),
            bar: whole,
            left: figure("71.6 GB", "on the backup"),
            right: Figure::default(),
            free: "271 GB free".to_owned(),
            ..rest
        },
        Sample::NotAll => Status {
            state: State::NotAll,
            lamp: lamp("warn", Tone::Care),
            head: "Backed up today 14:02".to_owned(),
            line: "Everything that goes is on the backup".to_owned(),
            stays_out: r"1,240 samples in J:\samples stay out (same drive)".to_owned(),
            bar: whole,
            left: figure("71.6 GB", "on the backup"),
            right: Figure::default(),
            free: "271 GB free".to_owned(),
            ..rest
        },
        Sample::Running => Status {
            state: State::Running,
            lamp: lamp("backup", Tone::Working),
            head: "Backing up, 64%".to_owned(),
            line: "221 of 337 new files".to_owned(),
            bar: Bar { done: 0.64, ..Bar::default() },
            left: figure("1.4 of 2.2 GB", "Night Drive_13.bwproject"),
            right: figure("", "about 1 min left"),
            free: "272 GB free".to_owned(),
            can_run: false,
            why_not: "A backup is running".to_owned(),
            ..rest
        },
        Sample::Away => Status {
            state: State::NotThere,
            lamp: lamp("away", Tone::Care),
            head: "J: isn't plugged in".to_owned(),
            line: "Plug it in, or pick another drive".to_owned(),
            bar: Bar::default(),
            left: figure("69.4 GB", "on the backup, yesterday 17:53"),
            right: Figure::default(),
            free: String::new(),
            can_run: false,
            why_not: "Plug J: in first".to_owned(),
            ..rest
        },
        Sample::Looking => Status {
            state: State::Looking,
            lamp: lamp("tick", Tone::Quiet),
            head: "Backed up today 14:02".to_owned(),
            line: "Looking for what's new…".to_owned(),
            bar: Bar::default(),
            left: figure("71.6 GB", "on the backup"),
            right: Figure::default(),
            free: "271 GB free".to_owned(),
            ..rest
        },
        Sample::FolderGone => Status {
            state: State::FolderGone,
            lamp: lamp("warn", Tone::Care),
            head: r"J:\Backup isn't there any more".to_owned(),
            line: "Make it again, or pick another folder".to_owned(),
            bar: Bar::default(),
            left: Figure::default(),
            right: Figure::default(),
            free: String::new(),
            can_run: false,
            why_not: "Pick a backup folder first".to_owned(),
            ..rest
        },
        Sample::SamplesAway => Status {
            state: State::NotAll,
            lamp: lamp("warn", Tone::Care),
            head: "Backed up today 14:02".to_owned(),
            line: "Nothing new in the folders that could be read".to_owned(),
            stays_out: r"1 folder not plugged in · 310 samples in N:\Splice not plugged in · 1,240 samples in J:\samples stay out (same drive)".to_owned(),
            bar: whole,
            left: figure("71.6 GB", "on the backup"),
            right: Figure::default(),
            free: "271 GB free".to_owned(),
            ..rest
        },
        Sample::Trouble => Status {
            lamp: lamp("warn", Tone::Care),
            trouble: "3,881 checked · 12 new or changed · 3 couldn't go · 2 saves look broken (the log says which): the \
                      copies are in Older versions"
                .to_owned(),
            ..rest
        },
        Sample::NoRoom => Status {
            state: State::NoRoom,
            lamp: lamp("warn", Tone::Wrong),
            head: "Not enough room on J:".to_owned(),
            line: "0.6 GB short · songs go first".to_owned(),
            bar: Bar { done: 0.969, new: 0.0225, short: 0.0085 },
            free: "1.6 GB free".to_owned(),
            ..rest
        },
        Sample::First => Status {
            state: State::NoDrive,
            lamp: lamp("drive", Tone::Quiet),
            head: "No backup drive yet".to_owned(),
            line: "Pick a drive for the copy of your music".to_owned(),
            bar: Bar::default(),
            left: Figure::default(),
            right: Figure::default(),
            free: String::new(),
            can_run: false,
            why_not: "Pick a backup drive first".to_owned(),
            ..rest
        },
    }
}

/// The song list of the same backup: 214 songs, five with a new save, two left out.
pub fn sample_songs() -> SongList {
    let named = [
        ("Night Drive", "today 02:14", "48.2 MB", SongState::NewSave),
        ("Copper Lines", "today 00:37", "12.6 MB", SongState::NewSave),
        ("Paper Moons", "yesterday 23:05", "31 MB", SongState::NewSave),
        ("Low Tide", "yesterday 21:48", "6.25 MB", SongState::NewSave),
        ("Sketch 41", "yesterday 19:20", "3.03 MB", SongState::NewSave),
        ("Glass Harbour", "yesterday 16:02", "96.4 MB", SongState::BackedUp),
        ("Ember Loop", "19 Dec", "8.71 MB", SongState::BackedUp),
        ("Slow Orbit", "18 Dec", "22.9 MB", SongState::BackedUp),
        ("Garage Project", "14 Dec", "6.25 MB", SongState::BackedUp),
        ("Untitled 14", "11 Dec", "19.3 MB", SongState::Off),
        ("Saltwater", "9 Dec", "54.1 MB", SongState::BackedUp),
        ("Blue Static", "2 Dec", "10.3 MB", SongState::BackedUp),
        ("Rain on Glass", "29 Nov", "5.47 MB", SongState::BackedUp),
        ("Sunday Keys", "22 Nov", "820 KB", SongState::BackedUp),
        ("Test Loop 3", "14 Nov", "40 MB", SongState::Off),
        ("Late Bus", "3 Nov", "2.2 MB", SongState::BackedUp),
        ("Jazzy Garage 14", "10 Aug", "12 MB", SongState::BackedUp),
    ];
    const SONGS: usize = 214;
    let rest = (0..SONGS - named.len()).map(|n| {
        let (day, month) = (28 - n % 28, ["Jul", "Jun", "May", "Apr", "Mar", "Feb", "Jan"][(n / 29).min(6)]);
        (format!("Sketch {}", 40 - n.min(39)), format!("{day} {month}"), format!("{}.{} MB", 2 + n % 23, n % 10))
    });
    let rows = named
        .iter()
        .map(|&(title, saved, size, state)| (title.to_owned(), saved.to_owned(), size.to_owned(), state))
        .chain(rest.map(|(title, saved, size)| (title, saved, size, SongState::BackedUp)))
        .enumerate()
        .map(|(i, (title, saved, size, state))| SongRow {
            id: i as u64 + 1,
            title,
            saved,
            size,
            on: state != SongState::Off,
            always: false,
            state,
        })
        .collect();
    SongList { rows, line: String::new(), all_on: false, some_on: true, of: SONGS, new_saves: 5, left_out: 2 }
}

/// Night Drive's saves on that backup. With `back`, just got back.
pub fn sample_song(back: bool) -> SongPanel {
    let save = |name: &str, when: &str, older: bool| SaveLine {
        name: name.to_owned(),
        when: when.to_owned(),
        size: "1.2 MB".to_owned(),
        older,
        was: format!(r"K:\Bitwig Studio\Projects\Night Drive\{name}.bwproject"),
        on_backup: r"J:\Backup\Songs\Night Drive.zip".to_owned(),
    };
    let folder = PathBuf::from(r"K:\Bitwig Studio\Projects");
    let name = if back { "Night Drive (from backup) 2" } else { "Night Drive (from backup)" };
    SongPanel {
        title: "Night Drive".to_owned(),
        line: "Bitwig Studio · 42 samples".to_owned(),
        saves: vec![
            save("Night Drive_12", "yesterday 16:20", false),
            save("Night Drive_11", "16 Dec 22:10", false),
            save("Night Drive_11", "16 Dec 20:02", true),
            save("Night Drive_9", "28 Nov 01:44", false),
            save("Night Drive_4", "14 Nov 19:03", false),
        ],
        goes: Some((folder, PathBuf::from(name))),
        got: back.then(|| ("Night Drive_12 is back, with 42 samples".to_owned(), true)),
        ..SongPanel::default()
    }
}

/// The files behind "Big unused sounds".
pub fn sample_files() -> FilesCard {
    let names = ["Forest field recording", "Pad stack bounce", "Long vinyl side A", "Choir take 3", "Rain, one hour"];
    let sizes = ["612 MB", "430 MB", "388 MB", "291 MB", "240 MB"];
    let rows = (0..40)
        .map(|n| FileRow {
            name: format!("{}{}.wav", names[n % 5], if n < 5 { String::new() } else { format!(" {}", n / 5 + 1) }),
            note: r"I:\FL Studio Data\Projects\Recordings".to_owned(),
            size: if n < 5 { sizes[n].to_owned() } else { format!("{} MB", 236 - 4 * n) },
            path: PathBuf::new(),
        })
        .collect();
    FilesCard {
        title: "Big unused sounds".to_owned(),
        line: format!("{} · 214 files · 3.1 GB", LeftOut::UnusedSound.note()),
        rows,
        more: "and 174 more".to_owned(),
    }
}

/// Older versions: 38 backups' worth over the past year, and (with `asking`) the question asked before the ones more
/// than 6 months old go.
pub fn sample_older(asking: bool) -> OlderCard {
    let now = Local::now().naive_local();
    let runs: Vec<Run> = (0..38u32)
        .rev()
        .map(|i| {
            let when = now - chrono::Duration::days(i64::from(10 * i + 1));
            let versions = (0..20 + i)
                .map(|n| Version { path: PathBuf::from(format!("x{n}")), size: 700_000, modified: None, shared: None })
                .collect();
            Run { stamp: older::stamp(when), when, versions }
        })
        .collect();
    let kept = Arc::new(Kept { runs, others: 0 });
    let ask = if asking { backup_older::ask(&kept, "older-6", now).map(|a| a.question) } else { None };
    OlderCard {
        lines: backup_older::lines(true, KeptState::Ready(&kept), now),
        ask: ask.unwrap_or_default(),
        done: String::new(),
        ready: true,
        removing: None,
    }
}

/// The Older versions card while the backup isn't `there`, and before one is picked.
pub fn sample_no_older(drive: Option<(&str, There)>) -> OlderCard {
    let now = Local::now().naive_local();
    let why = drive.map(|(d, there)| backup_older::away(std::path::Path::new(d), there)).unwrap_or_default();
    OlderCard {
        lines: backup_older::lines(drive.is_some(), KeptState::Failed(&why), now),
        ask: String::new(),
        done: String::new(),
        ready: true,
        removing: None,
    }
}

/// Files gone from your folders: three of yours (one kept in a song zip too) and two autosaves FL Studio cleared away.
pub fn sample_gone() -> Warning {
    use mo_backup::gone::{Gone, Kept};
    let now = Local::now();
    let saved = |days: i64| i128::from((now - chrono::Duration::days(days)).timestamp()) * 1_000_000_000;
    let on_backup = |path: &str| PathBuf::from(format!(r"J:\Backup\{}", path.replacen(":", "", 1)));
    let gone = |was: &str, size: u64, days: i64, zip: Option<&str>| {
        let mut kept = vec![Kept::Copy(on_backup(was))];
        kept.extend(zip.map(|z| Kept::InZip(PathBuf::from(format!(r"J:\Backup\Songs\{z}")))));
        Gone { was: PathBuf::from(was), size, time: saved(days), kept }
    };
    let autosave =
        |at: &str| format!(r"I:\FL Studio Data\Projects\Night Drive\Backup\Night Drive (overwritten at {at}).flp");
    backup_gone::warning(&[
        gone(r"I:\FL Studio Data\Projects\Night Drive\Night Drive_3.flp", 412_000, 40, Some("Night Drive.zip")),
        gone(r"I:\Samples\Drums\Kicks\Kick Deep 04.wav", 1_180_000, 120, None),
        gone(r"I:\Samples\Vocals\Chop Ah.wav", 2_640_000, 200, None),
        gone(&autosave("2213h05"), 400_000, 3, None),
        gone(&autosave("2240h11"), 401_000, 3, None),
    ])
}
